import { expect, test } from "@playwright/test";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { parse } from "lossless-json";
import { boardOf, problemsUnder, type Figure, type Query } from "../src/dash/document";
import { health, read, share, type Answer, type Reading } from "../src/dash/figures";
import { added, linesOf, valueAt } from "../src/dash/lines";
import { parseTree, sameTree, setAt, viewOf, writeTree, type Tree } from "../src/dash/lossless";
import { placeOf } from "../src/dash/positions";
import { bindingOf, filled, requestOf, type Asking } from "../src/dash/request";
import { clock } from "../src/time";
import { big, readNumber } from "../src/numbers";

// Reading a document as the server reads it: the figure reader and the request builder pass the
// same case files as the Rust code (schema/examples), and the rest is what the board, the editor
// and the JSON pane stand on. These run in Node, with no page: none of these modules touches a
// window.

const UI = resolve(import.meta.dirname, "..");
const EXAMPLES = resolve(UI, "../schema/examples");
const VERSION = "infrensic.dashboard/1";
/** A file of numbers read exactly, as the page's transport reads an answer. */
const exact = (text: string): unknown => parse(text, undefined, readNumber);
const example = (name: string): unknown => exact(readFileSync(resolve(EXAMPLES, name), "utf8"));
const S = 1_000_000_000n;
const T = 1_800_000_000_000_000_000n;

interface Case {
  name: string;
  does: "read" | "share" | "health";
  figure?: Figure;
  of?: Figure | number;
  readings?: Reading[];
  workload?: string | null;
  answers?: Record<string, { kind: string; fn?: string | null; json: unknown }>;
  v?: number | bigint;
  expect: { value: number | null; state: string; incomplete: boolean; why: string | null };
}

test("every shared figure case reads as the server's reader does", () => {
  const cases = example("figures.cases.json") as Case[];
  expect(cases.length).toBeGreaterThanOrEqual(32);
  const ran: Record<string, number> = { read: 0, share: 0, health: 0 };
  for (const c of cases) {
    const answers: Record<string, Answer> = Object.fromEntries(Object.entries(c.answers ?? {}).map(([id, a]) => [id, { kind: a.kind, fn: a.fn ?? null, json: a.json }]));
    const v = big(c.v ?? 0);
    let got: Reading;
    if (c.does === "read") got = read(c.figure!, answers, v);
    else if (c.does === "share") got = share(c.figure!, c.of!, answers, v);
    else if (c.does === "health") got = { value: null, state: health(c.readings!, c.workload ?? null), incomplete: false, why: null };
    else throw new Error(`${c.name}: does ${String(c.does)}`);
    ran[c.does] += 1;
    if (c.expect.value === null) expect(got.value, c.name).toBeNull();
    else expect(Math.abs((got.value ?? Number.NaN) - Number(c.expect.value)), `${c.name}: ${JSON.stringify(got)}`).toBeLessThanOrEqual(1e-9);
    expect(got.state, c.name).toBe(c.expect.state);
    expect(got.incomplete, c.name).toBe(c.expect.incomplete);
    if (c.expect.why === null) expect(got.why, c.name).toBeNull();
    else expect(got.why ?? "", c.name).toContain(c.expect.why);
  }
  expect(ran.read + ran.share + ran.health).toBe(cases.length);
  expect(ran.share).toBeGreaterThanOrEqual(4);
  expect(ran.health).toBeGreaterThanOrEqual(4);
});

interface RequestCases {
  page: { from: string; to: string; v: string; k: string; step_s: number; project: string; project_version: string };
  cases: { kind: string; query: Record<string, unknown>; want: string }[];
  over_time: { kind: string; query: Record<string, unknown>; ends_with: string };
  left: { kind: string; query: Record<string, unknown>; why: string };
}

function askingOf(page: RequestCases["page"], overTime: boolean): Asking {
  return { from: BigInt(page.from), to: BigInt(page.to), v: BigInt(page.v), k: BigInt(page.k), stepS: page.step_s, overTime, project: page.project, projectVersion: BigInt(page.project_version) };
}

const ASKING: Asking = { from: T, to: T + 3600n * S, v: T + 1800n * S, k: 7n, stepS: 60, overTime: false, project: "standin", projectVersion: 2n };

function bound(kind: string, query: Record<string, unknown>, asking: Asking = ASKING) {
  const binding = bindingOf(VERSION, kind);
  if (!binding) throw new Error(`${kind} has no binding`);
  return requestOf(binding, { id: "q", kind, ...query } as Query, asking);
}

test("every kind asks its route as the server builds it", () => {
  const file = example("requests.cases.json") as RequestCases;
  expect(askingOf(file.page, false)).toEqual(ASKING);
  expect(file.cases).toHaveLength(14);
  expect(new Set(file.cases.map((c) => c.kind)).size).toBe(11);
  for (const c of file.cases) expect(bound(c.kind, c.query, askingOf(file.page, false)), c.kind).toEqual({ url: c.want });
  const overTime = bound(file.over_time.kind, file.over_time.query, askingOf(file.page, true));
  expect("url" in overTime && overTime.url.endsWith(file.over_time.ends_with), JSON.stringify(overTime)).toBe(true);
  const once = bound(file.over_time.kind, file.over_time.query, askingOf(file.page, false));
  expect("url" in once && !once.url.includes("step_s"), JSON.stringify(once)).toBe(true);
  const left = bound(file.left.kind, file.left.query, askingOf(file.page, false));
  expect("why" in left ? left.why : "", JSON.stringify(left)).toContain(file.left.why);
  // With no project, a question is asked of everything: no project and no version of one.
  expect(bound("app-logs", { limit: 5 }, { ...ASKING, project: null })).toEqual({ url: "/v1/app/logs?limit=5&from=1800000000000000000&to=1800003600000000000&k=7" });
  // A time or a K past 2^53 is written exactly.
  const far = bound("map", {}, { ...ASKING, v: 1_800_003_600_123_456_789n, k: 9_007_199_254_740_993n });
  expect(far).toEqual({ url: "/v1/graph?k=9007199254740993&project=standin&project_version=2&at=1800003600123456789" });
  expect(bindingOf("infrensic.dashboard/2", "app-series")).toBeNull();
  expect(bindingOf(VERSION, "promql")).toBeNull();
});

test("a variable is put in where its name is", () => {
  /** A query with its variables put in, then built: the address asked, or why not. */
  const asks = (kind: string, query: Record<string, unknown>, values: Record<string, string>, anys: string[] = []): string => {
    const binding = bindingOf(VERSION, kind)!;
    const put = filled({ id: "q", kind, ...query } as Query, binding, values, new Set(anys));
    if ("why" in put) return put.why;
    const built = requestOf(binding, put.query, ASKING);
    return "why" in built ? built.why : built.url;
  };
  const series = (query: Record<string, unknown>, values: Record<string, string>, anys: string[] = []) => asks("app-series", { name: "http_requests_total", ...query }, values, anys);
  const wheres = (url: string) => new URL(url, "http://x").searchParams.getAll("where");

  expect(series({ where: ["label.route=$route"] }, { route: "/a b" })).toContain("&where=label.route%3D%2Fa+b&");
  // Any leaves out each condition that names the variable, and no other.
  const any = series({ where: ["label.a=1", "label.route=$route"], or: ["label.route=$route", "label.b=2"] }, {}, ["route"]);
  expect(any).toContain("&where=label.a%3D1&");
  expect(wheres(any)).toEqual(["label.a=1"]);
  expect(new URL(any, "http://x").searchParams.getAll("or")).toEqual(["label.b=2"]);
  // With every condition left out, the question is the one with none.
  expect(series({ where: ["label.route=$route"] }, {}, ["route"])).toBe(series({}, {}));
  // Any is a condition left out: anywhere else one value is needed.
  expect(series({ name: "$m" }, {}, ["m"])).toBe("m is any, and this needs one value");
  expect(series({ by: ["label.$m"] }, {}, ["m"])).toBe("m is any, and this needs one value");
  // A dollar written twice is a dollar, and a value's own dollar stays one.
  expect(series({ where: ["label.price=$$5"] }, {})).toContain("&where=label.price%3D%245&");
  expect(wheres(series({ where: ["label.price=$price"] }, { price: "$5 and $route" }))).toEqual(["label.price=$5 and $route"]);
  // A name is read whole: $route2 is not $route followed by 2.
  expect(series({ where: ["label.route=$route2"] }, { route: "/a" })).toBe("$route2 is not given a value");
  expect(asks("trace", { trace_id: "$trace" }, { trace: "0af7651916cd43dd8448eb211c80319c" })).toMatch(/^\/v1\/app\/traces\/0af7651916cd43dd8448eb211c80319c\?k=7&/);
  expect(asks("trace", { trace_id: "$trace" }, {})).toBe("$trace is not given a value");
  // A number field takes a variable, and a number is written as it is.
  expect(series({ fn: "quantile", q: "$q", window_s: 60 }, { q: "0.95" })).toContain("&fn=quantile&q=0.95&window_s=60&");
  // The server's bounds, in its words: 4 KiB a string and 16 KiB a query, in UTF-8 bytes.
  expect(series({ where: ["label.route=$route"] }, { route: "é".repeat(2049) })).toBe("with its variables put in, this is longer than 4 KiB");
  expect(series({ where: ["label.route=$route"] }, { route: "é".repeat(2040) })).toContain("/v1/app/series?");
  const long = "a".repeat(4000);
  expect(series({ where: [1, 2, 3, 4, 5].map((i) => `label.r${i}=$long`) }, { long })).toBe("with its variables put in, the query is longer than 16 KiB");
  // What the binding does not name is left as it was.
  const binding = bindingOf(VERSION, "app-series")!;
  // The bounds are refused when the values are put in, before any request is built.
  const one = (where: string[], values: Record<string, string>) => filled({ id: "q", kind: "app-series", name: "n", where }, binding, values, new Set());
  expect(one(["label.route=$route"], { route: "é".repeat(2049) })).toEqual({ why: "with its variables put in, this is longer than 4 KiB" });
  expect(one([1, 2, 3, 4, 5].map((i) => `label.r${i}=$long`), { long })).toEqual({ why: "with its variables put in, the query is longer than 16 KiB" });
  // A dollar written twice counts as the one dollar it is sent as.
  expect("query" in one([`label.a=${"$$".repeat(2040)}`], {})).toBe(true);
  const put = filled({ id: "$id", kind: "app-series", name: "n", where: ["label.route=$route"] }, binding, { route: "/a" }, new Set());
  expect(put).toEqual({ query: { id: "$id", kind: "app-series", name: "n", where: ["label.route=/a"] } });
});

const answer = (kind: string, json: unknown, fn: string | null = null): Answer => ({ kind, fn, json });

test("lines are read by their kind", () => {
  // An app series: one line a series, at the answer's steps.
  const far = 1_800_000_000_123_456_789n;
  const series = answer("app-series", { k: 7, from: far, to: far + 120n * S, step_s: 60, available_from: 0, steps: [far, far + 60n * S, far + 120n * S], series: [{ labels: { route: "/a", status: "200" }, values: [1, null, 3] }, { labels: { status: "500", route: "/a" }, values: [0.5, 0.5, null] }], refused: [], ties: [] }, "rate");
  const read = linesOf(series, null);
  if ("why" in read) throw new Error(read.why);
  expect(read.notes).toEqual([]);
  expect(read.lines.map((l) => [l.key, l.labels, l.grid, l.width, l.values, l.whole])).toEqual([
    ['[["route","/a"],["status","200"]]', { route: "/a", status: "200" }, "instant", 60n * S, [1, null, 3], null],
    ['[["route","/a"],["status","500"]]', { route: "/a", status: "500" }, "instant", 60n * S, [0.5, 0.5, null], null],
  ]);
  // A time past 2^53 is itself, to the nanosecond.
  expect(read.lines[0].times).toEqual([1_800_000_000_123_456_789n, 1_800_000_060_123_456_789n, 1_800_000_120_123_456_789n]);
  expect(valueAt(read.lines[0], far + 120n * S)).toBe(3);
  expect(valueAt(read.lines[0], far + 119_999_999_999n)).toBeNull();
  expect(valueAt(read.lines[0], far + 180n * S - 1n)).toBe(3);
  expect(valueAt(read.lines[0], far + 180n * S)).toEqual({ why: "V is outside the times this line has" });
  expect(valueAt(read.lines[0], far - 1n)).toEqual({ why: "V is outside the times this line has" });
  // Added: at each time, the sum where every line has a value.
  const sum = added(read.lines);
  expect([sum.times, sum.values, sum.grid, sum.width]).toEqual([read.lines[0].times, [1.5, null, null], "instant", 60n * S]);
  expect(linesOf(series, "count")).toEqual({ why: "an app-series answer is one value a series, with no field count" });
  // What the answer could not give is said beside its lines.
  const short = linesOf(answer("app-series", { ...(series.json as object), refused: [{ labels: { route: "/b" }, why: "this series may go down" }], available_from: far + 60n * S }, "rate"), null);
  // The time is the page's own clock time, in the reader's time zone.
  expect("notes" in short && short.notes).toEqual(["a stream of the answer was refused: this series may go down", `rows begin at ${clock(far + 60n * S)}: earlier ones are past retention`]);
  expect(clock(far + 60n * S)).toMatch(/^\d\d:\d\d:\d\d$/);

  // Log stats: one line a group, of the aggregate named.
  const P95 = "quantile:attr.duration_ms:0.95";
  const cell = (count: number, p95: number | null, left = 0) => ({ values: { count, [P95]: p95 }, left_out: { count: 0, [P95]: left } });
  const stats = answer("log-stats", {
    k: 7, from: T, to: T + 45n * S, step_s: 15, available_from: 0, steps: [T, T + 15n * S, T + 30n * S, T + 45n * S], aggs: ["count", P95], truncated: false, ties: [],
    groups: [
      { by: { "attr.route": "/a" }, ...cell(12, 80, 5), buckets: [cell(4, 70, 2), null, cell(8, 90, 3), null] },
      { by: { "attr.route": "/b" }, ...cell(3, 40, 7), buckets: [null, cell(3, 40, 7), null, null] },
    ],
  });
  expect(linesOf(stats, null)).toEqual({ why: `name the aggregate the lines read with field: one of count, ${P95}` });
  expect(linesOf(stats, "avg:attr.x")).toEqual({ why: "the answer has no aggregate avg:attr.x" });
  const counts = linesOf(stats, "count");
  if ("why" in counts) throw new Error(counts.why);
  // A bucket with no line is 0 lines: a count of none.
  expect(counts.lines.map((l) => [l.key, l.labels, l.grid, l.width, l.times, l.values, l.whole])).toEqual([
    ['[["attr.route","/a"]]', { "attr.route": "/a" }, "bucket", 15n * S, [T, T + 15n * S, T + 30n * S, T + 45n * S], [4, 0, 8, 0], 12],
    ['[["attr.route","/b"]]', { "attr.route": "/b" }, "bucket", 15n * S, [T, T + 15n * S, T + 30n * S, T + 45n * S], [0, 3, 0, 0], 3],
  ]);
  expect(counts.notes).toEqual([]);
  // And no value for anything else: a p95 of no lines is not 0.
  const p95 = linesOf(stats, P95);
  if ("why" in p95) throw new Error(p95.why);
  expect(p95.lines.map((l) => [l.values, l.whole])).toEqual([[[70, null, 90, null], 80], [[null, 40, null, null], 40]]);
  expect(p95.notes).toEqual(["12 lines left out: their field was not a number"]);
  expect(valueAt(p95.lines[0], T + 44n * S)).toBe(90);
  expect(valueAt(p95.lines[0], T + 20n * S)).toBeNull();
  // Not drawn over time, the answer is one bucket: the range.
  const once = linesOf(answer("log-stats", { k: 7, from: T, to: T + 60n * S, step_s: null, available_from: 0, steps: [T], aggs: ["count"], truncated: true, ties: [], groups: [{ by: {}, values: { count: 9 }, left_out: {}, buckets: [{ values: { count: 9 }, left_out: {} }] }] }), null);
  if ("why" in once) throw new Error(once.why);
  expect(once.lines.map((l) => [l.key, l.times, l.width, l.values, l.whole])).toEqual([["[]", [T], 60n * S, [9], 9]]);
  expect(once.notes).toEqual(["the answer was cut short"]);

  // A workload: its field, added over its contributors only where every one has a value.
  const point = (i: number, value: number | null) => ({ t: T + BigInt(i) * 60n * S, value, covered: 1, changed: false });
  const chart = (label: string, values: (number | null)[]) => ({ producer: "0123456789abcdef0123456789abcdef", kind: "pod", label, path: `/kubepods/${label}`, made_again: 0, state: "ok", incarnations: [{ subject: `/${label}`, first: T, cpu_from_processes: false, series: { cpu_cores: values.map((v, i) => point(i, v)) } }] });
  const workload = answer("workload-metrics", { at: T, members_at: T, k: 7, from: T, to: T + 240n * S, interval_ns: 60n * S, charts: [chart("backend-0", [0.4, 0.4, 0.4, 0.4]), chart("backend-1", [0.2, 0.2, null, 0.2])], hosts: [] });
  expect(linesOf(workload, null)).toEqual({ why: "name the series the lines read with field, such as cpu_cores" });
  const cpu = linesOf(workload, "cpu_cores");
  if ("why" in cpu) throw new Error(cpu.why);
  expect(cpu.lines).toHaveLength(1);
  expect([cpu.lines[0].key, cpu.lines[0].grid, cpu.lines[0].width, cpu.lines[0].times.length]).toEqual(["cpu_cores", "bucket", 60n * S, 4]);
  expect(cpu.lines[0].values.map((v) => (v === null ? null : Math.round(v * 1000) / 1000))).toEqual([0.6, 0.6, null, 0.6]);
  expect(cpu.notes).toEqual(["1 of 2 contributors had no value"]);
  expect(linesOf(workload, "memory_working_set_bytes")).toEqual({ why: "the answer has no series memory_working_set_bytes" });

  // A host: its field, which must be named.
  const host = answer("host-metrics", { k: 7, from: T, to: T + 120n * S, interval_ns: 60n * S, producer: "0123456789abcdef0123456789abcdef", series: { cpu_busy_cores: [point(0, 0.8), point(1, null)], cpus: [point(0, 4), point(1, 4)] }, state: "ok", could_not_read: null });
  expect(linesOf(host, null)).toEqual({ why: "name the series the lines read with field, such as cpu_busy_cores" });
  const busy = linesOf(host, "cpu_busy_cores");
  if ("why" in busy) throw new Error(busy.why);
  expect(busy.lines.map((l) => [l.key, l.grid, l.width, l.times, l.values])).toEqual([["cpu_busy_cores", "bucket", 60n * S, [T, T + 60n * S], [0.8, null]]]);
  // A kind no line is read from says so.
  expect(linesOf(answer("traces", { traces: [] }), null)).toEqual({ why: "lines are read from an app-series, log-stats, workload-metrics or host-metrics query, not traces" });
});

test("a number the schema takes is a number to every option that reads it, however it is written", async () => {
  const { figureOf, stated } = await import("../src/dash/readings");
  const view = (text: string) => viewOf((parseTree(text) as { tree: Tree }).tree) as Record<string, unknown>;
  // A whole number past 2^53 is read exactly, as a BigInt: a threshold all the same.
  const raw = view('{ "value": { "query": "q" }, "slow_above": 9007199254740993, "failing_above": 1e17 }');
  expect(typeof raw.slow_above).toBe("bigint");
  const figure = figureOf(raw, "its figure");
  if (typeof figure === "string") throw new Error(figure);
  const at = (value: number) => read(figure, { q: answer("app-series", { k: 7, from: T, to: T + 60n * S, step_s: 60, available_from: 0, steps: [T], series: [{ labels: {}, values: [value] }], refused: [], ties: [] }, "rate") }, T);
  expect([at(1).state, at(2e16).state, at(2e17).state]).toEqual(["fine", "slow", "failing"]);
  expect(stated(at(2e16), figure)).toMatch(/^slow, over /);
  // The document keeps its text: the view given to the reader is not the tree.
  expect(writeTree((parseTree('{"slow_above": 9007199254740993}') as { tree: Tree }).tree)).toContain("9007199254740993");
});

test("every key given twice is refused as the server refuses it", () => {
  // schema/examples/keys.cases.json, which the server's reader passes too.
  const cases = JSON.parse(readFileSync(resolve(EXAMPLES, "keys.cases.json"), "utf8")) as { name: string; text: string; twice: string | null }[];
  expect(cases.length).toBeGreaterThanOrEqual(5);
  for (const c of cases) {
    const read = parseTree(c.text);
    if (c.twice === null) expect("tree" in read, `${c.name}: ${JSON.stringify(read)}`).toBe(true);
    else expect(read, c.name).toEqual({ problem: { at: "/", why: `the key ${JSON.stringify(c.twice)} is given twice: give each key once` } });
  }
});

test("a resource line's buckets are the server's grid, not its sampling, and the last holds the range's end", () => {
  // Read every second over an hour: the server cuts the hour into its 360 buckets of 10 s.
  const [from, to] = [T, T + 3600n * S];
  const points = Array.from({ length: 360 }, (_, i) => ({ t: from + BigInt(i) * 10n * S, value: i, covered: 1, changed: false }));
  const chart = { producer: "0123456789abcdef0123456789abcdef", kind: "pod", label: "backend-0", path: "/kubepods/backend-0", made_again: 0, state: "ok", incarnations: [{ subject: "/backend-0", first: from, cpu_from_processes: false, series: { cpu_cores: points } }] };
  const workload = linesOf(answer("workload-metrics", { at: to, members_at: to, k: 7, from, to, interval_ns: S, charts: [chart], hosts: [] }), "cpu_cores");
  const host = linesOf(answer("host-metrics", { k: 7, from, to, interval_ns: S, producer: chart.producer, series: { cpu_busy_cores: points }, state: "ok", could_not_read: null }), "cpu_busy_cores");
  for (const read of [workload, host]) {
    if ("why" in read) throw new Error(read.why);
    const [line] = read.lines;
    expect(line.width).toBe(10n * S);
    // A reading five seconds into its bucket is that bucket's, as the figure reader finds it.
    expect(valueAt(line, from + 5n * S)).toBe(0);
    expect(valueAt(line, from + 1805n * S)).toBe(180);
    // The range's end is in the last bucket, as the server puts a reading at its end there.
    expect(valueAt(line, to)).toBe(359);
    expect(valueAt(line, to + 1n)).toEqual({ why: "V is outside the times this line has" });
  }
});

test("a count the answer cannot give is no value, never 0", () => {
  // Stepped every 15 s; the server holds rows from the third bucket on.
  const steps = [T, T + 15n * S, T + 30n * S, T + 45n * S, T + 60n * S];
  const json = { k: 7, from: T, to: T + 60n * S, step_s: 15, available_from: T + 30n * S, steps, aggs: ["count"], truncated: false, ties: [], groups: [{ by: {}, values: { count: 7 }, left_out: {}, buckets: [null, null, { values: { count: 4 }, left_out: {} }, null, { values: { count: 3 }, left_out: {} }] }] };
  const read = linesOf(answer("log-stats", json), "count");
  if ("why" in read) throw new Error(read.why);
  // Before the rows begin, a bucket with no line is not 0 lines: what was there is gone.
  expect(read.lines.map((l) => [l.values, l.whole])).toEqual([[[null, null, 4, 0, 3], null]]);
  // An answer that gives no groups counts nothing: it is not a count of none.
  const { groups: _, ...none } = { ...json, available_from: 0 };
  expect(linesOf(answer("log-stats", none), "count")).toEqual({ why: "the answer gives no groups: what it counts is not known" });
  expect(read.notes).toEqual([`rows begin at ${clock(T + 30n * S)}: earlier ones are past retention`]);
});

test("a stepped count whose group gives no buckets is no value, never a measured 0", () => {
  const steps = [T, T + 15n * S, T + 30n * S];
  const json = { k: 7, from: T, to: T + 30n * S, step_s: 15, available_from: 0, steps, aggs: ["count"], truncated: false, ties: [], groups: [{ by: { "attr.route": "/a" }, values: { count: 7 }, left_out: {} }, { by: { "attr.route": "/b" }, values: { count: 2 }, left_out: {}, buckets: [null, { values: { count: 2 }, left_out: {} }] }] };
  const read = linesOf(answer("log-stats", json), "count");
  if ("why" in read) throw new Error(read.why);
  // No buckets at all, or fewer than the steps: what is not given is not known. A bucket given as null holds no line: 0.
  expect(read.lines.map((l) => l.values)).toEqual([
    [null, null, null],
    [0, 2, null],
  ]);
});

test("a number is kept as it was written", () => {
  const text = `{\n\t"schema": "infrensic.dashboard/1",\n\t"title": "Où",\n\t"project": "p",\n\t"panels": [\n\t\t{ "type": "ring", "id": "r", "grid": { "x": 0.0, "y": 1e0, "w": 6, "h": 4 }, "options": { "of": 9007199254740993, "figure": { "value": { "query": "q" }, "slow_above": 0.10 } } },\n\t\t{ "id": "t", "type": "table", "grid": { "x": 6, "y": 0, "w": 6, "h": 4 }, "options": { "columns": [] } }\n\t]\n}`;
  const parsed = parseTree(text);
  if ("problem" in parsed) throw new Error(parsed.problem.why);
  const written = writeTree(parsed.tree);
  for (const kept of ['"x": 0.0,', '"y": 1e0,', '"of": 9007199254740993,', '"slow_above": 0.10', '"title": "Où"']) expect(written).toContain(kept);
  // Two spaces, a final newline, and the keys in the order they were written.
  expect(written.startsWith('{\n  "schema": "infrensic.dashboard/1",\n  "title": "Où",\n  "project": "p",\n  "panels": [\n    {\n      "type": "ring",\n      "id": "r",\n')).toBe(true);
  expect(written.endsWith("\n}\n")).toBe(true);
  // Written and read again, it is the same document.
  const again = parseTree(written);
  expect("tree" in again && sameTree(again.tree, parsed.tree)).toBe(true);

  // One value set: that number changes, and every other node is the same object.
  const moved = setAt(parsed.tree, "/panels/1/grid/x", 12) as { [k: string]: Tree };
  const before = parsed.tree as { [k: string]: Tree };
  const [p0, p1] = [(before.panels as Tree[])[0], (before.panels as Tree[])[1]] as { [k: string]: Tree }[];
  const [m0, m1] = [(moved.panels as Tree[])[0], (moved.panels as Tree[])[1]] as { [k: string]: Tree }[];
  expect(m0).toBe(p0);
  expect(m1).not.toBe(p1);
  expect(m1.options).toBe(p1.options);
  expect((m1.grid as { [k: string]: Tree }).y).toBe((p1.grid as { [k: string]: Tree }).y);
  expect(writeTree(moved)).toBe(written.replace('"x": 6,', '"x": 12,'));
  // The tree it was made from is not changed.
  expect(writeTree(parsed.tree)).toBe(written);
  // Removing, adding a key and adding to a list.
  expect(writeTree(setAt(parsed.tree, "/panels/0/options/figure/slow_above", undefined))).toBe(written.replace(',\n          "slow_above": 0.10', ""));
  const titled = viewOf(setAt(setAt(parsed.tree, "/panels/1/title", "Rows"), "/panels/2", { id: "n", grid: {} })) as { panels: { id: string; title?: string }[] };
  expect(titled.panels.map((p) => [p.id, p.title])).toEqual([["r", undefined], ["t", "Rows"], ["n", undefined]]);
  expect(Object.keys((viewOf(setAt(parsed.tree, "/panels/1/title", "Rows")) as { panels: object[] }).panels[1])).toEqual(["id", "type", "grid", "options", "title"]);
  expect(viewOf(setAt(parsed.tree, "/panels/1", undefined))).toEqual({ ...(viewOf(parsed.tree) as object), panels: [(viewOf(parsed.tree) as { panels: unknown[] }).panels[0]] });
  expect(() => setAt(parsed.tree, "/panels/5/grid/x", 1)).toThrow("/panels/5");
  // A key with a slash or a tilde, as a pointer writes it.
  const odd = setAt(parsed.tree, "/panels/0/options/a~1b~0c", true);
  expect((viewOf(odd) as { panels: { options: Record<string, unknown> }[] }).panels[0].options["a/b~c"]).toBe(true);

  // The same value, whatever way it was written; never the same when it is not.
  const tree = (t: string) => (parseTree(t) as { tree: Tree }).tree;
  expect(sameTree(tree("0.0"), tree("0"))).toBe(true);
  expect(sameTree(tree("1e0"), tree("1"))).toBe(true);
  expect(sameTree(tree("-0"), tree("0.00"))).toBe(true);
  expect(sameTree(tree("120"), tree("1.2e2"))).toBe(true);
  expect(sameTree(tree("9007199254740993"), tree("9007199254740992"))).toBe(false);
  expect(sameTree(tree("0.1"), tree("0.10000000000000001"))).toBe(false);
  expect(sameTree(tree('{"a": 1, "b": [1, 2]}'), tree('{"b": [1.0, 2], "a": 1}'))).toBe(true);
  expect(sameTree(tree('{"a": [1, 2]}'), tree('{"a": [2, 1]}'))).toBe(false);
  expect(sameTree(tree('{"a": 1}'), tree('{"a": 1, "b": null}'))).toBe(false);
  expect(sameTree(tree('"1"'), tree("1"))).toBe(false);

  // What a renderer reads: numbers as numbers, and a whole number past 2^53 as itself.
  const view = viewOf(parsed.tree) as { panels: { grid: Record<string, unknown>; options: { of: unknown } }[] };
  expect(view.panels[0].options.of).toBe(9007199254740993n);
  expect(view.panels[0].grid).toEqual({ x: 0, y: 1, w: 6, h: 4 });

  // What is not JSON, or gives a key twice, is said, not read.
  for (const bad of ["{", "", "nul", '{"a": 1,}']) {
    const read = parseTree(bad);
    expect("problem" in read && read.problem.at === "/" && read.problem.why.startsWith("not JSON: "), bad).toBe(true);
  }
  expect(parseTree('{"b": {"a/b": 1, "c": 2, "a/b": 3}}')).toEqual({ problem: { at: "/", why: 'the key "a/b" is given twice: give each key once' } });
  // readNumber: whole numbers exactly, everything else as a number.
  expect([readNumber("7"), readNumber("9007199254740993"), readNumber("-9007199254740993"), readNumber("0.5"), readNumber("1e3")]).toEqual([7, 9007199254740993n, -9007199254740993n, 0.5, 1000]);
  expect([big(7), big(7n)]).toEqual([7n, 7n]);
});

test("a text is read by its schema first", () => {
  const view = (text: string) => {
    const read = parseTree(text);
    if ("problem" in read) throw new Error(read.problem.why);
    return viewOf(read.tree);
  };
  for (const text of ["null", "[]", "{}", '"infrensic.dashboard/1"', '{ "schema": 1 }']) expect(boardOf(view(text)), text).toEqual({ is: "none", why: "This is not a dashboard document." });
  // Another version: its name, and nothing else of it is read.
  const touched: string[] = [];
  const two = new Proxy(view('{ "schema": "infrensic.dashboard/2", "heading": "x", "panels": 5 }') as object, {
    get(target, key, receiver) {
      touched.push(String(key));
      return Reflect.get(target, key, receiver);
    },
  });
  expect(boardOf(two)).toEqual({ is: "other", schema: "infrensic.dashboard/2" });
  expect(touched).toEqual(["schema"]);
  // Version 1: only the shapes a renderer stands on.
  const panel = '{ "id": "a", "type": "stat", "grid": { "x": 0, "y": 0.0, "w": 6, "h": 4 } }';
  const one = boardOf(view(`{ "schema": "infrensic.dashboard/1", "title": "T", "project": "p", "panels": [${panel}, { "id": "h", "type": "hologram", "grid": { "x": 6, "y": 0, "w": 6, "h": 4 }, "options": 7 }] }`));
  expect(one.is).toBe("v1");
  expect(one.is === "v1" && one.doc.panels.map((p) => [p.id, p.type, p.grid])).toEqual([["a", "stat", { x: 0, y: 0, w: 6, h: 4 }], ["h", "hologram", { x: 6, y: 0, w: 6, h: 4 }]]);
  const none = (panels: string) => boardOf(view(`{ "schema": "infrensic.dashboard/1", "title": "T", "project": "p", "panels": ${panels} }`));
  expect(none('{ "a": 1 }')).toEqual({ is: "none", why: "This dashboard's panels are not a list." });
  expect(boardOf(view('{ "schema": "infrensic.dashboard/1" }'))).toEqual({ is: "none", why: "This dashboard's panels are not a list." });
  expect(none('[{ "id": "a", "type": "stat" }]')).toEqual({ is: "none", why: "Panel a has no grid of four whole numbers: x, y, w and h." });
  expect(none(`[${panel}, { "id": "b", "type": "stat", "grid": { "x": 0.5, "y": 0, "w": 6, "h": 4 } }]`)).toEqual({ is: "none", why: "Panel b has no grid of four whole numbers: x, y, w and h." });
  expect(none(`[${panel}, { "id": "b", "type": "stat", "grid": { "x": 9007199254740993, "y": 0, "w": 6, "h": 4 } }]`)).toEqual({ is: "none", why: "Panel b has no grid of four whole numbers: x, y, w and h." });
  expect(none(`[${panel}, { "type": "stat", "grid": { "x": 0, "y": 0, "w": 6, "h": 4 } }]`)).toEqual({ is: "none", why: "Panel 2 of this dashboard has no id." });
  expect(none('[{ "id": "a", "grid": { "x": 0, "y": 0, "w": 6, "h": 4 } }]')).toEqual({ is: "none", why: "Panel a has no type." });
  expect(none("[7]")).toEqual({ is: "none", why: "Panel 1 of this dashboard has no id." });

  // A problem is its panel's when it is at the panel or under it.
  const problems = [{ at: "/panels/1/queries/0/name", why: "a" }, { at: "/panels/1", why: "b" }, { at: "/panels/10/grid", why: "c" }, { at: "/title", why: "d" }, { at: "/", why: "e" }];
  expect(problemsUnder(problems, "/panels/1").map((p) => p.why)).toEqual(["a", "b"]);
  expect(problemsUnder(problems, "/panels/1/queries").map((p) => p.why)).toEqual(["a"]);
  expect(problemsUnder(problems, "/").map((p) => p.why)).toEqual(["a", "b", "c", "d", "e"]);
});

test("a problem is found in the text it was said of", () => {
  const lines = [
    "{",
    '\t"schema": "infrensic.dashboard/1",',
    '\t"panels": [',
    '\t\t{ "id": "é\\"x", "title":\t"Où \\u00e9", "options": { "a/b": [1, { "c~d": null }], "e": 2.50 } },',
    '\t\t{ "grid": { "x": 1 }, "id": "b", "grid": { "x": 2, "y": 0 } }',
    "\t]",
    "}",
    "",
  ];
  const text = lines.join("\n");
  const at = (pointer: string) => {
    const place = placeOf(text, pointer);
    return place && { text: text.slice(place.start, place.end), line: place.line, column: place.column };
  };
  expect(at("/panels/0/options/a~1b")).toEqual({ text: '[1, { "c~d": null }]', line: 4, column: 61 });
  expect(at("/panels/0/options/a~1b/1/c~0d")).toEqual({ text: "null", line: 4, column: 74 });
  expect(at("/panels/0/options/e")).toEqual({ text: "2.50", line: 4, column: 88 });
  // A key given twice: the second, as every JSON reader keeps it.
  expect(at("/panels/1/grid")).toEqual({ text: '{ "x": 2, "y": 0 }', line: 5, column: 44 });
  expect(at("/panels/1/grid/x")?.text).toBe("2");
  // A member that is not there: its parent's place.
  expect(at("/landing")).toEqual({ text: text.trimEnd(), line: 1, column: 1 });
  expect(at("/panels/0/grid/w")?.text).toBe(lines[3].trim().replace(/,$/, ""));
  expect(at("/panels/7/id")?.text.startsWith('[\n\t\t{ "id"')).toBe(true);
  expect(at("/panels/1/grid/w")?.text).toBe('{ "x": 2, "y": 0 }');
  // The root is the whole text.
  expect(placeOf(text, "/")).toEqual({ start: 0, end: text.length, line: 1, column: 1 });
  expect(placeOf(text, "")).toEqual({ start: 0, end: text.length, line: 1, column: 1 });
  // A value's line and column are its first character's, from 1, a tab one column, é one column.
  expect(at("/panels/0/title")).toEqual({ text: '"Où \\u00e9"', line: 4, column: 28 });
  expect(at("/panels/0/id")).toEqual({ text: '"é\\"x"', line: 4, column: 11 });
  expect(at("/schema")).toEqual({ text: '"infrensic.dashboard/1"', line: 2, column: 12 });
  // Text that is not JSON has no places.
  expect(placeOf('{ "a": ', "/a")).toBeNull();
  expect(placeOf("", "/")).toEqual({ start: 0, end: 0, line: 1, column: 1 });
});

test("the schemas reach the page generated, and the dev server reads nothing else", async () => {
  const script = resolve(UI, "scripts/schemas.mjs");
  const generated = resolve(UI, "src/dash/schemas.gen.ts");
  const check = () => spawnSync(process.execPath, [script, "--check"], { cwd: UI, encoding: "utf8" });
  expect(check().status).toBe(0);
  // One binding changed in the module: the check fails until it is put back.
  const text = readFileSync(generated, "utf8");
  expect(text).toContain('"route": "/v1/app/series"');
  try {
    writeFileSync(generated, text.replace('"route": "/v1/app/series"', '"route": "/v1/app/other"'));
    const changed = check();
    expect(changed.status).toBe(1);
    expect(changed.stderr).toContain("src/dash/schemas.gen.ts is not what schema/dashboard gives");
  } finally {
    writeFileSync(generated, text);
  }
  expect(check().status).toBe(0);
  // Written again, it is the file that is committed.
  execFileSync(process.execPath, [script], { cwd: UI });
  expect(readFileSync(generated, "utf8")).toBe(text);

  const kinds = ["app-series", "app-logs", "log-stats", "log-values", "label-values", "traces", "trace", "workload-metrics", "host-metrics", "map", "sources"];
  for (const kind of kinds) {
    const binding = bindingOf(VERSION, kind);
    const published = JSON.parse(readFileSync(resolve(UI, `../schema/dashboard/1/queries/${kind}.schema.json`), "utf8"));
    expect(binding, kind).toEqual(published["x-binding"]);
  }
  const { SCHEMAS } = await import("../src/dash/schemas.gen");
  const one = SCHEMAS[VERSION];
  expect(Object.keys(one.queries).sort()).toEqual([...kinds].sort());
  expect(Object.keys(one.panels).sort()).toEqual(["bars", "geo", "health", "heatmap", "html", "living-drawing", "logs", "ring", "stat", "table", "timeseries", "trace"]);
  expect([one.panels.stat.title, one.panels.stat.description]).toEqual(["A stat", "One figure, large, with an area chart under it."]);
  expect((one.panels.stat.options as { properties: Record<string, unknown> }).properties.also).toBeTruthy();
  expect((one.queries["app-series"].properties.window_s as { description: string }).description).toContain("The window each step reads");
  expect(one.queries["app-series"].required).toEqual(["name"]);
  expect((one.defs.figure as { properties: Record<string, unknown> }).properties.per_second).toBeTruthy();

  // The dev server, as vite.config.ts makes it, serves the page's own files and no other of the repository.
  const { createServer } = await import("vite");
  const outside = resolve(UI, "../target/ui-test/outside-the-page.txt");
  mkdirSync(resolve(outside, ".."), { recursive: true });
  writeFileSync(outside, "a file the page must not be given");
  const server = await createServer({ root: UI, configFile: resolve(UI, "vite.config.ts"), logLevel: "silent", server: { host: "127.0.0.1", port: 7491, strictPort: true } });
  try {
    await server.listen();
    const get = (path: string) => fetch(`http://127.0.0.1:7491${path}`);
    const refused = await get(`/@fs${outside}`);
    expect(refused.status).toBe(403);
    expect(await refused.text()).not.toContain("a file the page must not be given");
    expect((await get(`/@fs${resolve(UI, "../schema/dashboard/1/dashboard.schema.json")}`)).status).toBe(403);
    // And the server was really serving: the page's own module is given.
    const own = await get("/src/dash/schemas.gen.ts");
    expect(own.status).toBe(200);
    expect(await own.text()).toContain("/v1/app/series");
  } finally {
    await server.close();
    rmSync(outside, { force: true });
  }
});
