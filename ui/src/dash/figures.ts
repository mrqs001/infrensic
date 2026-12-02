// What a figure is, and how one is read: a single value at V from the answers to a panel's
// queries, with its state. This is crates/infr-server/src/figures.rs, line for line: the page
// and the server read a figure alike, and both pass schema/examples/figures.cases.json. A
// figure is shown only for the time it answers, and only when its answer is complete. Where
// either is not so, it has no value, and says why.
//
// Times are BigInt, to the nanosecond. An answer's numbers are as the page's transport read
// them (numbers.ts): a number, or a BigInt for a whole number past 2^53.

import type { Figure } from "./document";

export type State = "fine" | "slow" | "failing" | "unknown";

export interface Reading {
  value: number | null;
  state: State;
  /** The answer was cut short, refused a stream, missed a contributor at V, or begins after rows that are gone. */
  incomplete: boolean;
  why: string | null;
}

/** An answer by query id, with the kind and `fn` it was asked with. */
export interface Answer {
  kind: string;
  fn: string | null;
  json: unknown;
}

type Answers = Readonly<Record<string, Answer>>;
type Reduce = "sum" | "one";

/** Why there is no value, and whether it is because the answer is incomplete. */
class No {
  constructor(public incomplete: boolean, public why: string) {}
}
const no = (why: string) => new No(false, why);
const short = (why: string) => new No(true, why);
type Got = number | No;

// ---- Reading JSON as serde_json's Value is read: a missing key is null. ----

type Json = unknown;
/** A member of an object or an item of a list, or null. */
export function at(json: Json, ...path: (string | number)[]): Json {
  let here = json;
  for (const key of path) {
    if (typeof key === "number") here = Array.isArray(here) ? (here[key] ?? null) : null;
    else here = typeof here === "object" && here !== null && !Array.isArray(here) && Object.prototype.hasOwnProperty.call(here, key) ? (here as Record<string, Json>)[key] : null;
  }
  return here ?? null;
}
/** A number as f64, or null: `as_f64`. */
export function f64(json: Json): number | null {
  return typeof json === "number" ? json : typeof json === "bigint" ? Number(json) : null;
}
/** A whole number that is not negative, exactly, or null: `as_u64`. */
export function u64(json: Json): bigint | null {
  if (typeof json === "bigint") return json >= 0n ? json : null;
  return typeof json === "number" && Number.isInteger(json) && json >= 0 ? BigInt(json) : null;
}
export const text = (json: Json): string | null => (typeof json === "string" ? json : null);
export const list = (json: Json): Json[] => (Array.isArray(json) ? json : []);
/** Seconds as nanoseconds, truncated, as `(s * 1e9) as u64` gives them. */
export function nanos(seconds: number): bigint {
  const ns = Math.trunc(seconds * 1e9);
  return Number.isFinite(ns) && ns > 0 ? BigInt(ns) : 0n;
}

// ---- Reading a figure. ----

/** What `per_second` is, in a refusal: what follows says what the figure reads instead. */
export const PER_SECOND = "per_second divides a count of log lines by the seconds it was counted over";
const BEFORE_HELD = "V is before what the server still holds";
const ROWS_GONE = "rows before the server's retention are gone";

/**
 * A figure's value at V, and its state: `failing` above `failing_above`, `slow` above
 * `slow_above`, otherwise `fine`, and `unknown` with no value.
 */
export function read(figure: Figure, answers: Answers, v: bigint): Reading {
  const perSecond = figure.per_second === true;
  let got: Got;
  if ("query" in figure.value) {
    got = valueOf(answers, figure.value.query, figure.value.reduce ?? null, figure.value.field ?? null, perSecond, v);
  } else if (perSecond) {
    got = no(`${PER_SECOND}: this figure reads a ratio`);
  } else {
    const [numerator, denominator] = figure.value.ratio;
    const side = (s: string) => {
      const [id, field] = sideOf(s);
      return valueOf(answers, id, null, field, false, v);
    };
    // A ratio needs both sides complete at V, of one K, and of the same contributors.
    const [n, d] = [side(numerator), side(denominator)];
    if (n instanceof No) got = n;
    else if (d instanceof No) got = d;
    else {
      const basis = oneBasis(answers, sideOf(numerator)[0], sideOf(denominator)[0], "the ratio's sides");
      got = basis ?? (d === 0 ? no("the denominator is 0 at V") : n / d);
    }
  }
  if (got instanceof No) return { value: null, state: "unknown", incomplete: got.incomplete, why: got.why };
  return { value: got, state: stateOf(figure, got), incomplete: false, why: null };
}

/**
 * A ring's share: the figure over its whole, on one basis, with the figure's state. The state is
 * the figure's own, by its thresholds on its own value.
 * - Either with no value has no share, and says whose value is missing.
 * - A figure and a whole that are both read from answers divide only on one basis, as a ratio's
 *   sides do: one K, and the same contributors for two workload or two host answers.
 * - A whole of 0 has no share.
 */
export function share(figure: Figure, of: Figure | number | bigint, answers: Answers, v: bigint): Reading {
  const part = read(figure, answers, v);
  if (part.value === null) return part;
  const none = (incomplete: boolean, why: string): Reading => ({ value: null, state: "unknown", incomplete, why });
  let whole: number;
  if (typeof of === "number" || typeof of === "bigint") {
    // A bigint is a whole number past 2^53, as the document's view gives it.
    whole = Number(of);
  } else {
    const readWhole = read(of, answers, v);
    if (readWhole.value === null) return none(readWhole.incomplete, `the whole has no value: ${readWhole.why ?? ""}`);
    for (const a of queriesOf(figure)) {
      for (const b of queriesOf(of)) {
        const basis = oneBasis(answers, a, b, "the figure and its whole");
        if (basis) return none(basis.incomplete, basis.why);
      }
    }
    whole = readWhole.value;
  }
  if (whole === 0) return none(false, "the whole is 0 at V");
  return { value: part.value / whole, state: part.state, incomplete: false, why: null };
}

/** The ids of the queries a figure reads: its one, or its ratio's two. */
function queriesOf(figure: Figure): string[] {
  return "query" in figure.value ? [figure.value.query] : figure.value.ratio.map((s) => sideOf(s)[0]);
}

/** A ratio's side: a query's id, and the field of `ID.FIELD`. */
function sideOf(side: string): [string, string | null] {
  const dot = side.indexOf(".");
  return dot < 0 ? [side, null] : [side.slice(0, dot), side.slice(dot + 1)];
}

/**
 * Whether two answers can be divided, as a ratio's sides or a share's figure and whole (`what`
 * names them): answered at one K, and, for two workload or two host answers, of the same
 * contributors. Null when they can.
 */
function oneBasis(answers: Answers, a: string, b: string, what: string): No | null {
  if (!Object.prototype.hasOwnProperty.call(answers, a) || !Object.prototype.hasOwnProperty.call(answers, b)) return null;
  if (a === b) return null;
  const [x, y] = [answers[a], answers[b]];
  const [kx, ky] = [u64(at(x.json, "k")), u64(at(y.json, "k"))];
  if (kx !== null && ky !== null && kx !== ky) return short(`${what} were answered at different K, ${kx} and ${ky}: ask them with one K`);
  const contributors = (answer: Answer): Set<string> | null => {
    if (answer.kind === "workload-metrics") return new Set(list(at(answer.json, "charts")).map((c) => JSON.stringify([text(at(c, "producer")) ?? "", text(at(c, "path")) ?? text(at(c, "label")) ?? ""])));
    if (answer.kind === "host-metrics") return new Set([JSON.stringify([text(at(answer.json, "producer")) ?? "", ""])]);
    return null;
  };
  if (x.kind !== y.kind) return null;
  const [cx, cy] = [contributors(x), contributors(y)];
  if (cx && cy && (cx.size !== cy.size || [...cx].some((c) => !cy.has(c)))) return short(`${what} have different contributors: ${cx.size} of ${a} and ${cy.size} of ${b}, not the same ones`);
  return null;
}

function stateOf(figure: Figure, value: number): State {
  const [failing, slow] = [f64(figure.failing_above), f64(figure.slow_above)];
  if (failing !== null && value > failing) return "failing";
  if (slow !== null && value > slow) return "slow";
  return "fine";
}

/**
 * A part's or a tile's health: the worst of its figures and its workload's state. `gone` counts
 * as failing; `maybe running` and `not covered` as unknown. Unknown is the least of them, so it
 * never hides a failure, and it is the health only when nothing else is known.
 */
export function health(readings: Reading[], workload: string | null): State {
  const rank: Record<State, number> = { unknown: 0, fine: 1, slow: 2, failing: 3 };
  const states: State[] = readings.map((r) => r.state);
  if (workload !== null) states.push(workload === "running" ? "fine" : workload === "gone" ? "failing" : "unknown");
  // The last of the worst, as `max_by_key` gives it: they are the same state.
  return states.reduce<State>((worst, s) => (rank[s] >= rank[worst] ? s : worst), "unknown");
}

/**
 * Refused: a reduction the kind and `fn` do not allow, and `per_second` on anything but a count
 * of log lines. Null when it is allowed. `q` names a quantile where it is known: a p95.
 */
function allowed(kind: string, func: string | null, q: number | null, reduce: Reduce | null, perSecond: boolean): string | null {
  if (perSecond) {
    let reads: string | null;
    if (kind === "log-stats") reads = (func ?? "count") === "count" ? null : article(aggWord(func ?? "count"));
    else if (kind === "app-series") reads = name(func ?? "rate", q);
    else reads = `a ${kind} answer`;
    if (reads !== null) return `${PER_SECOND}: this figure reads ${reads}`;
  }
  if (kind === "app-series") {
    const f = func ?? "rate";
    if (f === "rate" || f === "increase" || f === "count_rate") return null;
    if (f === "quantile" || f === "avg" || f === "min" || f === "max" || f === "last") return reduce === "sum" ? `${name(f, q)} of several series cannot be added: group them into one, or pick one with where` : null;
    if (f === "bucket_rate") return "fn=bucket_rate gives a heatmap its buckets, not one value: a figure reads rate, increase, count_rate, quantile, avg, min, max or last";
    return `a figure cannot read fn ${f}`;
  }
  if (kind === "log-stats") {
    const agg = func ?? "count";
    if (agg === "count") return null;
    return reduce === "sum" ? `${article(aggWord(agg))} of several groups cannot be added: group them into one, or pick one with where` : null;
  }
  if (kind === "workload-metrics" || kind === "host-metrics") return null;
  return `a figure reads an app-series, log-stats, workload-metrics or host-metrics query, not ${kind}`;
}

/** What a series' function is called in a refusal: a p95, an avg. */
function name(func: string, q: number | null): string {
  if (func === "quantile" && q !== null) return `a p${Math.round(q * 100 * 1e6) / 1e6}`;
  if (func === "last") return "a last value";
  return article(func);
}

function article(word: string): string {
  return "aeiou".includes(word.charAt(0)) && word !== "" ? `an ${word}` : `a ${word}`;
}

/** A log aggregate's kind: `avg` for `avg:attr.duration_ms`. */
function aggWord(agg: string): string {
  return agg.split(":")[0];
}

function valueOf(answers: Answers, id: string, reduce: Reduce | null, field: string | null, perSecond: boolean, v: bigint): Got {
  if (!Object.prototype.hasOwnProperty.call(answers, id)) return no(`no answer to query ${id}`);
  const a = answers[id];
  switch (a.kind) {
    case "app-series":
      return seriesValue(a, reduce, perSecond, v);
    case "log-stats":
      return statsValue(a, reduce, field, perSecond, v);
    case "workload-metrics":
      return perSecond ? no(allowed(a.kind, a.fn, null, reduce, true) ?? "") : workloadValue(a, reduce, field, v);
    case "host-metrics":
      return perSecond ? no(allowed(a.kind, a.fn, null, reduce, true) ?? "") : hostValue(a, field, v);
    default:
      return no(allowed(a.kind, a.fn, null, reduce, perSecond) ?? "");
  }
}

/** The answer's steps, each a whole number of nanoseconds. */
export function stepsOf(json: Json): bigint[] {
  return list(at(json, "steps"))
    .map(u64)
    .filter((t): t is bigint => t !== null);
}

/**
 * The index of V's step: the latest step at or before V, whose interval, one step long, holds
 * it, within the answer's window: an answer that ended before V has nothing of V.
 */
function stepAt(json: Json, v: bigint): number | No {
  const steps = stepsOf(json);
  const stepS = f64(at(json, "step_s"));
  const stepNs = stepS === null ? null : nanos(stepS);
  // The steps are in order: those at or before V are the first `i`.
  let i = 0;
  while (i < steps.length && steps[i] <= v) i += 1;
  const outside = () => no("V is outside the times this answer has");
  const [from, to] = [u64(at(json, "from")), u64(at(json, "to"))];
  if (i === 0 || (from !== null && v < from) || (to !== null && v > to)) return outside();
  // No step: one bucket, the whole window.
  const ends = stepNs !== null ? steps[i - 1] + stepNs : to !== null ? to + 1n : null;
  return ends !== null && v >= ends ? outside() : i - 1;
}

function seriesValue(a: Answer, reduce: Reduce | null, perSecond: boolean, v: bigint): Got {
  const func = a.fn ?? "rate";
  const q = f64(at(a.json, "q"));
  const refusal = allowed(a.kind, func, q, reduce, perSecond);
  if (refusal !== null) return no(refusal);
  const refused = list(at(a.json, "refused"));
  if (refused.length > 0) return short(`a stream of the answer was refused: ${text(at(refused[0], "why")) ?? "no reason given"}`);
  const i = stepAt(a.json, v);
  if (i instanceof No) return i;
  const held = u64(at(a.json, "available_from"));
  if (held !== null && v < held) return short(BEFORE_HELD);
  const values = list(at(a.json, "series")).map((s) => f64(at(s, "values", i)));
  const adds = func === "rate" || func === "increase" || func === "count_rate";
  const how = reduce ?? (adds ? "sum" : "one");
  if (values.length === 0) return no("no series in the answer");
  if (how === "one") {
    if (values.length === 1) return values[0] ?? no("no value at V's step");
    return no(`${name(func, q)} reads one series; this answer has ${values.length}`);
  }
  // Added only when every series has a value: a total from fewer is that much short.
  const present = values.filter((x): x is number => x !== null);
  const missing = values.length - present.length;
  if (present.length === 0) return no("no value at V's step");
  if (missing === 0) return present.reduce((sum, x) => sum + x, 0);
  return short(`${missing} of ${values.length} series had no value at V's step`);
}

function statsValue(a: Answer, reduce: Reduce | null, field: string | null, perSecond: boolean, v: bigint): Got {
  const aggs = list(at(a.json, "aggs"))
    .map(text)
    .filter((x): x is string => x !== null);
  let agg: string;
  if (field !== null) agg = field;
  else if (aggs.length === 1) agg = aggs[0];
  else return no(`name the aggregate the figure reads with field: one of ${aggs.join(", ")}`);
  if (!aggs.includes(agg)) return no(`the answer has no aggregate ${agg}`);
  const refusal = allowed(a.kind, agg, null, reduce, perSecond);
  if (refusal !== null) return no(refusal);
  if (at(a.json, "truncated") === true) return short("the answer was cut short: its total is not known");
  const stepS = f64(at(a.json, "step_s"));
  const stepNs = stepS === null ? null : nanos(stepS);
  const stepped = stepNs !== null;
  const i = stepAt(a.json, v);
  if (i instanceof No) return i;
  // What the reading is of: V's bucket when the answer is stepped, the whole range when it is
  // not. The range holds its end, and a bucket ends there too.
  const [from, to] = [u64(at(a.json, "from")), u64(at(a.json, "to"))];
  const begins = stepped ? u64(at(a.json, "steps", i)) : from;
  let ends: bigint | null;
  if (stepNs !== null) ends = begins === null ? null : to !== null && begins + stepNs > to ? to : begins + stepNs;
  else ends = to;
  // Rows the server no longer holds would have been counted here: the reading is short of them.
  const held = u64(at(a.json, "available_from"));
  if (held !== null && begins !== null && held > begins) {
    if (!stepped) return short(`${ROWS_GONE}: the range's total is not known`);
    return short(v < held ? BEFORE_HELD : `${ROWS_GONE}: V's bucket is not whole`);
  }
  // An answer that gives no groups says nothing of its lines: that is not a count of none.
  const groups = at(a.json, "groups");
  if (!Array.isArray(groups)) return no("the answer gives no groups: what it counts is not known");
  // A group that gives no bucket of V's step says nothing of it: that is not a count of none.
  if (stepped && groups.some((g) => !Array.isArray(at(g, "buckets")) || i >= list(at(g, "buckets")).length)) return no("the answer gives no bucket of V's step for a group: what it counts there is not known");
  // A group with no line in V's bucket has none there: LogsQL gives no row, and the server a null
  // bucket. A bucket or a group given, but without the aggregate, says nothing of it: that is
  // not a count of none.
  const given = (g: Json) => {
    if (stepped && at(g, "buckets", i) === null) return true;
    const values = stepped ? at(g, "buckets", i, "values") : at(g, "values");
    return typeof values === "object" && values !== null && !Array.isArray(values) && Object.prototype.hasOwnProperty.call(values, agg);
  };
  if (!groups.every(given)) return no(`the answer gives no ${agg} for a group${stepped ? " in V's bucket" : ""}: what it counts there is not known`);
  const cells = groups.map((g) => f64(stepped ? at(g, "buckets", i, "values", agg) : at(g, "values", agg)));
  // Lines whose field was not a number are not in an avg or a quantile: it is of fewer lines.
  const left = groups.reduce<bigint>((sum, g) => sum + (u64(stepped ? at(g, "buckets", i, "left_out", agg) : at(g, "left_out", agg)) ?? 0n), 0n);
  const how = reduce ?? (agg === "count" ? "sum" : "one");
  // Lines left out make the reading short, whether or not the rest give a value.
  if (left > 0n && (how === "sum" || cells.length === 1)) return short(`${left} ${left === 1n ? "line" : "lines"} left out: their field was not a number`);
  let value: number;
  if (how === "sum") {
    // A count over no groups is no line at all.
    value = cells.reduce<number>((sum, c) => sum + (c ?? 0), 0);
  } else if (cells.length === 1) {
    if (cells[0] === null) return no("no value at V's step");
    value = cells[0];
  } else if (cells.length === 0) {
    return no("no group in the answer");
  } else {
    return no(`a figure of ${aggWord(agg)} reads one group; this answer has ${cells.length}`);
  }
  if (!perSecond) return value;
  // A rate of lines: the count over the seconds it was counted in. A bucket the range's end
  // cuts short was counted over less than a step, and one that begins at the end over none.
  if (begins !== null && ends !== null && ends > begins) return value / (Number(ends - begins) / 1e9);
  if (begins !== null && ends !== null && stepped) return no("V's bucket covers no time: it begins where the range ends");
  return no("the range covers no time");
}

/**
 * One series' value in the bucket that holds V: the latest bucket starting at or before it,
 * within the answer's window. Its value, and how much of the bucket it covers.
 */
function inBucket(points: Json, json: Json, v: bigint): [number, number] | null {
  const [from, to] = [u64(at(json, "from")), u64(at(json, "to"))];
  if (from === null || to === null || v < from || v > to) return null;
  let found: Json = null;
  for (const p of list(points)) {
    const t = u64(at(p, "t"));
    if (t !== null && t <= v) found = p;
  }
  if (found === null) return null;
  const value = f64(at(found, "value"));
  return value === null ? null : [value, f64(at(found, "covered")) ?? 1];
}

/** The fields `rates::kind` calls a limit: the latest incarnation's value is the contributor's. */
export const LIMITS: ReadonlySet<string> = new Set(["memory_limit_bytes", "memory_effective_limit_bytes", "cpu_limit_cores", "cpus", "file_descriptors_max", "memory_total_bytes", "swap_total_bytes", "size_bytes", "inodes"]);

/** A contributor's incarnations, in the order each was first seen, as the server joins them. */
export function incarnationsOf(chart: Json): Json[] | null {
  const incarnations = at(chart, "incarnations");
  if (!Array.isArray(incarnations)) return null;
  // Those with no first time come first, as serde's None sorts; the sort is stable.
  const first = (i: Json) => u64(at(i, "first"));
  return [...incarnations].sort((x, y) => {
    const [a, b] = [first(x), first(y)];
    return a === b ? 0 : a === null ? -1 : b === null ? 1 : a < b ? -1 : 1;
  });
}

/** Several incarnations' readings of one bucket as one: a limit is the latest one's, anything else is weighted by what each covers. */
export function joined(points: [number, number][], field: string): number | null {
  if (points.length === 0) return null;
  if (points.length === 1) return points[0][0];
  if (LIMITS.has(field)) return points[points.length - 1][0];
  const weight = points.reduce((sum, [, c]) => sum + Math.max(c, 1e-9), 0);
  return points.reduce((sum, [value, c]) => sum + value * Math.max(c, 1e-9), 0) / weight;
}

/**
 * One contributor's value at V: its incarnations joined over the bucket as `/v1/metrics` joins
 * them, never added; a limit is the latest one's, by when each incarnation was first seen.
 */
function contributorAt(chart: Json, field: string, json: Json, v: bigint): number | null {
  const incarnations = incarnationsOf(chart);
  if (incarnations === null) return null;
  const points = incarnations.map((i) => inBucket(at(i, "series", field), json, v)).filter((p): p is [number, number] => p !== null);
  return joined(points, field);
}

function workloadValue(a: Answer, reduce: Reduce | null, field: string | null, v: bigint): Got {
  if (field === null) return no("name the series the figure reads with field, such as cpu_cores");
  const values = list(at(a.json, "charts")).map((c) => contributorAt(c, field, a.json, v));
  const how = reduce ?? "sum";
  if (values.length === 0) return no("the workload has no contributors in the answer");
  if (how === "one") {
    if (values.length === 1) return values[0] ?? no("no value at V's bucket");
    return no(`reduce one reads one contributor; this answer has ${values.length}`);
  }
  // Added only when every contributor has a value: a total from fewer is that much short.
  const missing = values.filter((x) => x === null).length;
  if (missing > 0) return short(`${missing} of ${values.length} contributors had no value at V`);
  return values.reduce<number>((sum, x) => sum + (x ?? 0), 0);
}

function hostValue(a: Answer, field: string | null, v: bigint): Got {
  if (field === null) return no("name the series the figure reads with field, such as cpu_busy_cores");
  const found = inBucket(at(a.json, "series", field), a.json, v);
  return found === null ? no("no value at V's bucket") : found[0];
}
