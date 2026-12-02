// An answer as lines over time, one adapter a query kind:
//
// | Kind             | A line is                                   | Its times                              | Its values |
// |------------------|---------------------------------------------|----------------------------------------|------------|
// | app-series       | one series, by its labels                   | the answer's steps, instants a step apart | its values, by index |
// | log-stats        | one group and one aggregate: the field named, or the only one | the answer's steps, buckets a step wide | each bucket's cell; a bucket with no line is 0 for count and no value for any other |
// | workload-metrics | the workload's field, which must be named   | the answer's own buckets               | the contributors added, only where every one has a value |
// | host-metrics     | the host's field, which must be named       | the answer's own buckets               | its points |
//
// Times stay BigInt to the nanosecond, from the answer to a click. What an answer cannot support
// is said beside what it draws, as notes in words: a refused stream, a cut-short answer, rows
// left out, rows past retention, and a contributor with no value.

import { clock } from "../time";
import type { Query } from "./document";
import { at, f64, incarnationsOf, joined, list, nanos, stepsOf, text, u64, type Answer } from "./figures";

export interface Line {
  /** What tells this line from the others of its answer: its labels, or its field. */
  key: string;
  labels: Readonly<Record<string, string>>;
  /** Instants a step apart, each a reading at its time; or buckets, each a reading of `width` from its time. */
  grid: "instant" | "bucket";
  times: bigint[];
  width: bigint;
  values: (number | null)[];
  /** The line's value over the whole range, where its answer gives one: a log-stats group's. */
  whole: number | null;
  /**
   * Where the last time's interval holds the range's end too: a workload's or a host's `to`,
   * which the server puts in its last bucket. Null where the last time holds one width alone.
   */
  end: bigint | null;
}

type Json = unknown;

/** Labels as a record of strings, and the key they make: the same labels in any order are one key. */
function labelled(json: Json): { key: string; labels: Record<string, string> } {
  const labels: Record<string, string> = {};
  if (typeof json === "object" && json !== null && !Array.isArray(json)) {
    for (const [k, v] of Object.entries(json)) Object.defineProperty(labels, k, { value: typeof v === "string" ? v : String(v), enumerable: true, writable: true, configurable: true });
  }
  return { key: JSON.stringify(Object.entries(labels).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))), labels };
}

/** "rows begin at hh:mm:ss: earlier ones are past retention", when the answer begins after its range does. */
function retention(json: Json): string[] {
  const [held, from] = [u64(at(json, "available_from")), u64(at(json, "from"))];
  return held !== null && from !== null && held > from ? [`rows begin at ${clock(held)}: earlier ones are past retention`] : [];
}

/**
 * A log-stats query's sort as the server reads it (questions.rs): `AGG:desc` is the most first,
 * `AGG:asc` and a bare `AGG` the least first, as LogsQL sorts. Null where it gives none.
 */
export function sortOf(query: Query): { agg: string; desc: boolean } | null {
  const sort = query.sort;
  if (typeof sort !== "string") return null;
  if (sort.endsWith(":desc")) return { agg: sort.slice(0, -":desc".length), desc: true };
  if (sort.endsWith(":asc")) return { agg: sort.slice(0, -":asc".length), desc: false };
  return { agg: sort, desc: false };
}

/** An answer's lines, and what it could not give, in words. */
export interface Lines {
  lines: Line[];
  notes: string[];
  /**
   * Those of the notes that say lines are missing: a stream refused, groups past a cut. Each
   * line drawn is whole, but a total over them is not known while there is one.
   */
  short: string[];
  /**
   * The answer says there is no line: a log count, not cut, of no groups. Its lines are none, and
   * this line, never drawn, is what a total over others takes for them, bucket by bucket: 0 in a
   * bucket over rows the server holds whole, no value in one that begins before them.
   */
  none?: Line;
}

/** An answer's lines, with what it could not give said in words; or why it has none to read. */
export function linesOf(answer: Answer, field: string | null): Lines | { why: string } {
  switch (answer.kind) {
    case "app-series":
      return seriesLines(answer.json, field);
    case "log-stats":
      return statsLines(answer.json, field);
    case "workload-metrics":
      return workloadLines(answer.json, field);
    case "host-metrics":
      return hostLines(answer.json, field);
    default:
      return { why: `lines are read from an app-series, log-stats, workload-metrics or host-metrics query, not ${answer.kind}` };
  }
}

function seriesLines(json: Json, field: string | null): Lines | { why: string } {
  if (field !== null) return { why: `an app-series answer is one value a series, with no field ${field}` };
  const times = stepsOf(json);
  const width = nanos(f64(at(json, "step_s")) ?? 0);
  // With agg=none, two senders' streams of the same labels are two series: the second of the
  // same labels is keyed `KEY#2`, the third `KEY#3`, so that no two lines share a key.
  const seen = new Map<string, number>();
  const lines = list(at(json, "series")).map((s): Line => {
    const { key, labels } = labelled(at(s, "labels"));
    const n = (seen.get(key) ?? 0) + 1;
    seen.set(key, n);
    return { key: n === 1 ? key : `${key}#${n}`, labels, grid: "instant", times, width, values: times.map((_, i) => f64(at(s, "values", i))), whole: null, end: null };
  });
  const notes = list(at(json, "refused")).map((r) => `a stream of the answer was refused: ${text(at(r, "why")) ?? "no reason given"}`);
  return { lines, notes: [...notes, ...retention(json)], short: notes };
}

function statsLines(json: Json, field: string | null): Lines | { why: string } {
  const aggs = list(at(json, "aggs"))
    .map(text)
    .filter((x): x is string => x !== null);
  if (field === null && aggs.length !== 1) return { why: `name the aggregate the lines read with field: one of ${aggs.join(", ")}` };
  const agg = field ?? aggs[0];
  if (!aggs.includes(agg)) return { why: `the answer has no aggregate ${agg}` };
  const times = stepsOf(json);
  const stepS = f64(at(json, "step_s"));
  const [from, to] = [u64(at(json, "from")), u64(at(json, "to"))];
  // Not stepped, the answer is one bucket: the whole range.
  const width = stepS !== null ? nanos(stepS) : from !== null && to !== null && to > from ? to - from : 0n;
  // An answer that gives no groups says nothing of its lines: that is not a count of none.
  const groups = at(json, "groups");
  if (!Array.isArray(groups)) return { why: "the answer gives no groups: what it counts is not known" };
  // A bucket with no line holds none: that is 0 lines, and no value of anything measured on lines.
  const empty = agg === "count" ? 0 : null;
  // A bucket that begins before the rows the server holds is not whole: it has no value, as the
  // figure reader says, and neither has the range.
  const held = u64(at(json, "available_from"));
  const gone = (t: bigint) => held !== null && t < held;
  let leftOut = 0n;
  const lines = groups.map((g): Line => {
    leftOut += u64(at(g, "left_out", agg)) ?? 0n;
    // A bucket given as null holds no line; one not given at all says nothing.
    const buckets = at(g, "buckets");
    const given = (i: number) => Array.isArray(buckets) && i < buckets.length;
    const values = stepS !== null ? times.map((t, i) => (gone(t) || !given(i) ? null : at(g, "buckets", i) === null ? empty : f64(at(g, "buckets", i, "values", agg)))) : times.map(() => (from !== null && gone(from) ? null : f64(at(g, "values", agg))));
    return { ...labelled(at(g, "by")), grid: "bucket", times, width, values, whole: from !== null && gone(from) ? null : f64(at(g, "values", agg)), end: null };
  });
  const notes: string[] = [];
  if (at(json, "truncated") === true) notes.push("the answer was cut short");
  if (leftOut > 0n) notes.push(`${leftOut} ${leftOut === 1n ? "line" : "lines"} left out: their field was not a number`);
  const cut = at(json, "truncated") === true;
  // No groups, whole: a measured 0 in each bucket it holds whole, decided bucket by bucket, as each line's are.
  const none: Line | null = groups.length === 0 && agg === "count" && !cut ? { key: "none", labels: {}, grid: "bucket", times, width, values: stepS !== null ? times.map((t) => (gone(t) ? null : 0)) : times.map(() => (from !== null && gone(from) ? null : 0)), whole: from !== null && gone(from) ? null : 0, end: null } : null;
  return { lines, notes: [...notes, ...retention(json)], short: cut ? ["the answer was cut short"] : [], ...(none !== null ? { none } : {}) };
}

/** One series' points by their bucket's time: its value, and how much of the bucket it covers. */
function pointsOf(series: Json): Map<bigint, [number, number]> {
  const out = new Map<bigint, [number, number]>();
  for (const p of list(series)) {
    const [t, value] = [u64(at(p, "t")), f64(at(p, "value"))];
    if (t !== null && value !== null) out.set(t, [value, f64(at(p, "covered")) ?? 1]);
  }
  return out;
}

/** Every bucket's time the series have, in order. */
function bucketsOf(series: Json[]): bigint[] {
  const times = new Set<bigint>();
  for (const s of series) for (const p of list(s)) if (u64(at(p, "t")) !== null) times.add(u64(at(p, "t"))!);
  return [...times].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
}

function workloadLines(json: Json, field: string | null): Lines | { why: string } {
  if (field === null) return { why: "name the series the lines read with field, such as cpu_cores" };
  const charts = list(at(json, "charts"));
  if (charts.length === 0) return { why: "the workload has no contributors in the answer" };
  // Each contributor's incarnations, in the order the server joins them.
  const contributors = charts.map((c) => (incarnationsOf(c) ?? []).map((i) => at(i, "series", field)));
  if (!contributors.some((incarnations) => incarnations.some((s) => Array.isArray(s)))) return { why: `the answer has no series ${field}` };
  const times = bucketsOf(contributors.flat());
  const points = contributors.map((incarnations) => incarnations.map(pointsOf));
  let short = 0;
  const values = times.map((t) => {
    // One contributor's value in a bucket: its incarnations joined, never added.
    const each = points.map((incarnations) => joined(incarnations.map((p) => p.get(t)).filter((p): p is [number, number] => p !== undefined), field));
    const missing = each.filter((x) => x === null).length;
    // Added only when every contributor has a value: a total from fewer is a gap.
    if (missing > 0 && missing < each.length) short = Math.max(short, missing);
    return missing > 0 ? null : each.reduce<number>((sum, x) => sum + (x ?? 0), 0);
  });
  const notes = short > 0 ? [`${short} of ${charts.length} contributors had no value`] : [];
  return { lines: [{ key: field, labels: {}, grid: "bucket", times, ...gridOf(json, times), values, whole: null }], notes, short: [] };
}

function hostLines(json: Json, field: string | null): Lines | { why: string } {
  if (field === null) return { why: "name the series the lines read with field, such as cpu_busy_cores" };
  const series = at(json, "series", field);
  if (!Array.isArray(series)) return { why: `the answer has no series ${field}` };
  const times = bucketsOf([series]);
  const points = pointsOf(series);
  return { lines: [{ key: field, labels: {}, grid: "bucket", times, ...gridOf(json, times), values: times.map((t) => points.get(t)?.[0] ?? null), whole: null }], notes: [], short: [] };
}

/** The buckets' width where the answer does not say it: what the first two are apart. */
function spacing(times: bigint[]): bigint {
  return times.length > 1 ? times[1] - times[0] : 0n;
}

/** The most buckets the server cuts a workload's or a host's window into (api.rs's `POINTS`). */
const POINTS = 360n;

/**
 * A workload's or a host's buckets as the server cut them (rates.rs's `buckets`): the window in
 * at most 360 buckets of at least one sampling interval each, `interval_ns`, which is not their
 * width. The last holds the window's end. With no window or interval, the first two apart.
 */
function gridOf(json: Json, times: bigint[]): { width: bigint; end: bigint | null } {
  const [from, to, interval] = [u64(at(json, "from")), u64(at(json, "to")), u64(at(json, "interval_ns"))];
  if (from === null || to === null || interval === null) return { width: spacing(times), end: null };
  const span = to > from ? to - from : 1n;
  const up = (a: bigint, b: bigint) => (a + b - 1n) / b;
  const n = up(span, interval > 0n ? interval : 1n);
  return { width: up(span, n < 1n ? 1n : n > POINTS ? POINTS : n), end: to };
}

/**
 * Lines added: at each time, the sum where every line has a value, and no value otherwise. The
 * lines are of one answer, so they share their times; a time one of them lacks has no sum.
 */
export function added(lines: Line[]): Line {
  if (lines.length === 0) return { key: "added", labels: {}, grid: "instant", times: [], width: 0n, values: [], whole: null, end: null };
  const first = lines[0];
  const at = lines.map((l) => new Map(l.times.map((t, i) => [t, l.values[i]])));
  const values = first.times.map((t) => {
    let sum = 0;
    for (const values of at) {
      const value = values.get(t);
      if (value === null || value === undefined) return null;
      sum += value;
    }
    return sum;
  });
  const whole = lines.every((l) => l.whole !== null) ? lines.reduce((sum, l) => sum + (l.whole ?? 0), 0) : null;
  return { key: "added", labels: {}, grid: first.grid, times: first.times, width: first.width, values, whole, end: first.end };
}

/**
 * A line's value at V: that of the latest time at or before V, whose interval, one width long,
 * holds V; the last time's holds the line's `end` too. Null where that time has no value; why,
 * where V is at none of the line's times.
 */
export function valueAt(line: Line, v: bigint): number | null | { why: string } {
  let i = -1;
  for (let j = 0; j < line.times.length && line.times[j] <= v; j++) i = j;
  const last = i === line.times.length - 1 && line.end !== null && v <= line.end;
  // A line of one time and no width, such as a count over a range of nothing, holds its own time.
  if (i < 0 || (v >= line.times[i] + (line.width > 0n ? line.width : 1n) && !last)) return { why: "V is outside the times this line has" };
  return line.values[i];
}
