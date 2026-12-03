// `timeseries`: lines over the range, on one y axis in the panel's unit.
//
// - Each line is read by its answer's own shape (dash/lines.ts), and has its colour, its dash,
//   and a legend entry with its value at V, or "no value". One line needs no swatch: its entry
//   gives its name and its value.
// - A line is named by its series entry's label, else by its labels' values in the order of its
//   query's `by`. With two queries or more, its query's label (the entry's, else the query's id)
//   follows its labels' values: "404, client". Long routes keep their full name in the tooltip and table.
// - Beside the chart, the legend takes at most 40% of the panel's width; in a panel narrower than
//   about 420 px it goes under the plot.
// - A series entry with a state wears that state's colour; then a line with none is the unknown
//   grey: state colours and the series palette are never mixed. Lines of one colour differ by
//   their dash.
// - Past five lines, group the rest into Others. The table keeps every original series.
// - Slots: a line keeps its colour and dash while it is drawn in the panel's snapshots; a line not
//   drawn in a snapshot gives its slot back, so the five slots are never more.
// - V is a line on the chart. A click sets V to the time of the step under it, a drag sets the
//   range; the board's charts share one crosshair; the arrow keys read the chart step by step.
// - The table of its values pages 100 rows and 20 series at a time.
// - `stacked` draws stacked areas; its total at a step is given only where every series has a
//   value there, drawn or not.
// - What an answer cannot support is said beside the chart, and rows the server no longer
//   holds are not drawn: a wash marks where its rows begin.

import { CheckField, NumberField, SelectField, TextField } from "../board/fields";
import { useContext, useEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { StateIcon } from "../board/StateIcon";
import type { Query } from "../dash/document";
import { BOARD_GROUP, V_LINE, alpha, getCrosshair, setCrosshair, subscribeCrosshair, useBox, useChart, type EChartsOption } from "../dash/echarts";
import { at, u64, type State } from "../dash/figures";
import { linesOf, valueAt, type Line } from "../dash/lines";
import { DASHES, SERIES, STATE, SURFACE, WORD } from "../dash/palette";
import { numberOf, saidOf } from "../dash/readings";
import type { OptionsProps, PanelType, RenderProps, Snapshot } from "../dash/registry";
import { SCHEMAS } from "../dash/schemas.gen";
import { FrameContext } from "../dash/snapshots";
import { byUnit } from "../format";
import { drawnFrame, moveV, zoomTo } from "../state";
import { clock, tickLabel, timeTicks } from "../time";

type Marked = "fine" | "slow" | "failing";

export interface Entry {
  query: string;
  field?: string;
  label?: string;
  state?: Marked;
}

export interface DerivedExpr {
  op: "ratio" | "percent" | "sum" | "diff";
  left: string;
  right: string;
  label?: string;
  state?: Marked;
}

export interface TimeseriesOptions {
  unit?: string;
  stacked: boolean;
  min?: number;
  max?: number;
  series: Entry[];
  expressions: DerivedExpr[];
}

/** The board's bounds for a chart: five named lines plus Others, and a table of 100 rows and 20 series a page. */
export const LINES = { drawn: 5, rows: 100, columns: 20 } as const;

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);

function options(raw: unknown): { options: TimeseriesOptions } | { why: string } {
  const o = raw === undefined ? {} : raw;
  if (!isObject(o)) return { why: "a time series' options are an object" };
  if (o.unit !== undefined && typeof o.unit !== "string") return { why: "its unit is not text" };
  for (const key of ["min", "max"]) if (o[key] !== undefined && numberOf(o[key]) === null) return { why: `its ${key} is not a number` };
  if (o.stacked !== undefined && typeof o.stacked !== "boolean") return { why: "its stacked is neither true nor false" };
  const series: Entry[] = [];
  if (o.series !== undefined) {
    if (!Array.isArray(o.series)) return { why: "its series are not a list" };
    for (const [i, e] of o.series.entries()) {
      if (!isObject(e) || typeof e.query !== "string") return { why: `series entry ${i + 1} names no query` };
      if (e.state !== undefined && e.state !== "fine" && e.state !== "slow" && e.state !== "failing") return { why: `series entry ${i + 1}'s state is not fine, slow or failing` };
      for (const key of ["field", "label"]) if (e[key] !== undefined && typeof e[key] !== "string") return { why: `series entry ${i + 1}'s ${key} is not text` };
      series.push(e as unknown as Entry);
    }
  }
  const expressions: DerivedExpr[] = [];
  if (o.expressions !== undefined) {
    if (!Array.isArray(o.expressions)) return { why: "its expressions are not a list" };
    for (const [i, ex] of o.expressions.entries()) {
      if (!isObject(ex) || typeof ex.left !== "string" || typeof ex.right !== "string") return { why: `expression ${i + 1} needs left and right query ids` };
      if (!["ratio", "percent", "sum", "diff"].includes(String(ex.op))) return { why: `expression ${i + 1}'s op must be ratio, percent, sum or diff` };
      if (ex.state !== undefined && ex.state !== "fine" && ex.state !== "slow" && ex.state !== "failing") return { why: `expression ${i + 1}'s state is not fine, slow or failing` };
      if (ex.label !== undefined && typeof ex.label !== "string") return { why: `expression ${i + 1}'s label is not text` };
      expressions.push(ex as unknown as DerivedExpr);
    }
  }
  return { options: { unit: o.unit as string | undefined, stacked: o.stacked === true, min: numberOf(o.min) ?? undefined, max: numberOf(o.max) ?? undefined, series, expressions } };
}

/** A line as the panel shows it. */
interface Shown {
  key: string;
  name: string;
  line: Line;
  state: Marked | null;
  /** Its mean over the range: the five highest are drawn. */
  rank: number;
}

const ORDER = new Intl.Collator("en", { numeric: true });

/** A line's name: its entry's label or its query's, then its labels' values in the order of its query's `by`. */
function nameOf(line: Line, query: Query, entry: Entry | undefined, many: boolean): string {
  const by = Array.isArray(query.by) ? (query.by as unknown[]).filter((b): b is string => typeof b === "string") : [];
  const values = by.length > 0 ? by.map((b) => line.labels[b]).filter((v): v is string => v !== undefined) : Object.keys(line.labels).sort().map((k) => line.labels[k]);
  const prefix = entry?.label ?? (many ? query.id : null);
  // What tells the lines of one entry apart comes first, then what they share: "404, client".
  // A name cut short at its end still says which line it is.
  const own = values.filter((v) => v !== "").join(" ");
  if (prefix !== null && prefix !== "" && own !== "") return `${own}, ${prefix}`;
  const parts = [prefix, own].filter((p): p is string => p !== null && p !== "");
  if (parts.length > 0) return parts.join(" ");
  return typeof query.name === "string" && query.name !== "" ? query.name : (entry?.field ?? query.id);
}

/**
 * Every line of the snapshot's answers, and what they could not give; and `short`, why a total
 * over them is not known: a query with no answer or no lines, a stream refused, groups cut.
 */
function readLines(snapshot: Snapshot, o: TimeseriesOptions): { lines: Shown[]; notes: string[]; short: string[]; zeros: Zero[] } {
  // Each query as it was sent, its variables put in.
  const queries = (snapshot.panel.queries ?? []).map((q) => snapshot.requests.find((r) => r.query === q.id)?.effective ?? q);
  const many = queries.length > 1;
  const lines: Shown[] = [];
  const notes: string[] = [];
  const short: string[] = [];
  const zeros: Zero[] = [];
  for (const query of queries) {
    const answered = snapshot.answers[query.id];
    if (answered === undefined) continue;
    const said = saidOf(answered);
    if (said !== null || !("answer" in answered)) {
      notes.push(many ? `${query.id}: ${said}` : (said ?? ""));
      short.push(notes[notes.length - 1]);
      continue;
    }
    // Every entry of the query is its lines: two fields of one host are two lines.
    const entries = o.series.filter((e) => e.query === query.id);
    for (const given of entries.length > 0 ? entries : [undefined]) {
      // An entry of several with no label is named by its field.
      const entry = given && entries.length > 1 && given.label === undefined && given.field !== undefined ? { ...given, label: [many ? query.id : null, given.field].filter(Boolean).join(" ") } : given;
      const read = linesOf(answered.answer, entry?.field ?? null);
      if ("why" in read) {
        notes.push(many ? `${query.id}: ${read.why}` : read.why);
        short.push(notes[notes.length - 1]);
        continue;
      }
      notes.push(...read.notes);
      short.push(...read.short.map((n) => (many ? `${query.id}: ${n}` : n)));
      // A query with no lines adds nothing that is known to the total: it is not a total of the rest.
      // A count of no groups is known bucket by bucket: a measured 0 where the server holds the bucket whole.
      if (read.lines.length === 0 && read.none === undefined) short.push(many ? `${query.id}: its answer has no lines` : "its answer has no lines");
      if (read.lines.length === 0 && read.none !== undefined) zeros.push({ line: read.none, why: `${many ? `${query.id}: ` : ""}its answer has no lines, and the rows of this time are not all held: what it counts here is not known` });
      // Rows the server no longer holds are not drawn.
      const held = u64(at(answered.answer.json, "available_from"));
      for (const line of read.lines) {
        const values = held === null ? line.values : line.values.map((v, i) => (line.times[i] < held ? null : v));
        const present = values.filter((v): v is number => v !== null);
        lines.push({
          key: `${query.id}\u0000${entry?.field ?? ""}\u0000${line.key}`,
          name: nameOf(line, query, entry, many),
          line: { ...line, values },
          state: entry?.state ?? null,
          rank: present.length === 0 ? -Infinity : present.reduce((a, b) => a + b, 0) / present.length,
        });
      }
    }
  }
  // Derived cross-query expressions (e.g., error rate % = errors / total * 100).
  if (o.expressions.length > 0) {
    const byQuery = new Map<string, Shown[]>();
    for (const s of lines) {
      const qid = s.key.split("\u0000")[0];
      byQuery.set(qid, [...(byQuery.get(qid) ?? []), s]);
    }
    const sumQuery = (qid: string): Line | null => {
      const list = byQuery.get(qid);
      if (!list || list.length === 0) return null;
      if (list.length === 1) return list[0].line;
      const times = [...new Set(list.flatMap((s) => s.line.times))].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
      const values = times.map((t) => {
        let sum = 0;
        let any = false;
        for (const s of list) {
          const v = valueAt(s.line, t);
          if (typeof v === "number") {
            sum += v;
            any = true;
          }
        }
        return any ? sum : null;
      });
      return { ...list[0].line, times, values, whole: null };
    };
    const derived: Shown[] = [];
    for (const [idx, ex] of o.expressions.entries()) {
      const l = sumQuery(ex.left);
      const r = sumQuery(ex.right);
      if (!l || !r) continue;
      const times = [...new Set([...l.times, ...r.times])].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
      const values = times.map((t) => {
        const lv = valueAt(l, t);
        const rv = valueAt(r, t);
        if (typeof lv !== "number" || typeof rv !== "number") return null;
        if (ex.op === "ratio") return rv === 0 ? null : lv / rv;
        if (ex.op === "percent") return rv === 0 ? null : (lv / rv) * 100;
        if (ex.op === "sum") return lv + rv;
        return lv - rv;
      });
      const present = values.filter((v): v is number => v !== null);
      const line: Line = { ...l, key: `expr:${idx}`, labels: {}, times, values, whole: null };
      derived.push({
        key: `expr\u0000${idx}\u0000${ex.op}:${ex.left}:${ex.right}`,
        name: ex.label || `${ex.left} ${ex.op} ${ex.right}`,
        line,
        state: ex.state ?? null,
        rank: present.length === 0 ? -Infinity : present.reduce((a, b) => a + b, 0) / present.length,
      });
    }
    if (derived.length > 0) {
      lines.splice(0, lines.length, ...derived);
    }
  }
  // Lines of one name, such as two senders' streams of the same labels, are told apart in words.
  const named = new Map<string, Shown[]>();
  for (const s of lines) named.set(s.name, [...(named.get(s.name) ?? []), s]);
  for (const same of named.values()) if (same.length > 1) same.forEach((s, i) => (s.name = `${s.name}, stream ${i + 1}`));
  return { lines, notes: [...new Set(notes)], short, zeros };
}

/** A query's count of no groups, as a total takes it: its zero line, and why at a time it has none. */
interface Zero {
  line: Line;
  why: string;
}

const COUNT_UNITS = new Set(["requests", "request", "errors", "error", "lines", "line", "spans", "span", "count", "events", "event"]);

function isCountUnit(unit: string | undefined): boolean {
  return unit !== undefined && COUNT_UNITS.has(unit.trim().toLowerCase());
}

/** Clean axis top and tick interval for `min..max` in `unit` (binary steps for bytes, whole integers for counts). */
function niceScale(min: number, rawMax: number, targetTicks: number, unit: string | undefined): { yMax: number; yStep: number } {
  const ticks = Math.max(2, targetTicks);
  const span = rawMax - min;
  if (!(span > 0)) {
    const step = isCountUnit(unit) ? 1 : 0.25;
    return { yMax: min + step * ticks, yStep: step };
  }
  const rough = span / ticks;
  if (unit === "bytes") {
    let base = 1;
    while (base * 1024 <= rough && base < 1024 ** 4) base *= 1024;
    const scaled = rough / base;
    const mult = [1, 2, 2.5, 5, 10, 20, 25, 50, 100, 200, 250, 500, 1024].find((m) => m >= scaled) ?? 1024;
    const step = mult * base;
    const yMax = Math.ceil(rawMax / step - 1e-9) * step;
    return { yMax: Math.max(yMax, min + step), yStep: step };
  }
  const power = 10 ** Math.floor(Math.log10(rough));
  const factors = isCountUnit(unit) ? [1, 2, 5, 10] : [1, 2, 2.5, 5, 10];
  let step = (factors.find((f) => f * power >= rough - 1e-12) ?? 10) * power;
  if (isCountUnit(unit)) step = Math.max(1, Math.ceil(step));
  step = Number(step.toPrecision(6));
  const yMax = Number((Math.ceil(rawMax / step - 1e-9) * step).toPrecision(6));
  return { yMax: yMax <= min ? min + step : yMax, yStep: step };
}

/** A value at a time, in words: its value in the unit, "no value", or why V is not one of its times. */
function said(v: number | null | { why: string }, unit: string | undefined): string {
  if (v === null) return "no value";
  if (typeof v === "object") return "V is outside the times this answer has";
  return byUnit(v, unit);
}

/**
 * The total of every line at a time: the sum when each has a value, else how many had none. A
 * total is not known while lines are missing from it, as `short` says, nor at a time where a count
 * of no groups is not a measured 0 (`zeros`).
 */
function totalAt(all: Shown[], t: bigint, unit: string | undefined, short: string[], zeros: Zero[]): string {
  if (short.length > 0) return `total: not known: ${short[0]}`;
  const unknown = zeros.find((z) => valueAt(z.line, t) !== 0);
  if (unknown !== undefined) return `total: not known: ${unknown.why}`;
  const values = all.map((s) => valueAt(s.line, t));
  const present = values.filter((v): v is number => typeof v === "number");
  if (present.length === all.length) return `total ${byUnit(present.reduce((a, b) => a + b, 0), unit)}`;
  return `total: ${present.length} of ${all.length} series: ${all.length - present.length} had no value`;
}

/** An axis's tick, short: "6/s", "1.5 s", "500 ms", "40%". */
function tick(x: number, unit: string | undefined): string {
  if (x === 0) return "0";
  const short = (n: number) => String(Number(n.toPrecision(3)));
  switch (unit) {
    case "req/s":
      return `${short(x)}/s`;
    case "s":
      return x < 1 ? `${short(x * 1000)} ms` : `${short(x)} s`;
    case "ms":
      return x >= 1000 ? `${short(x / 1000)} s` : `${short(x)} ms`;
    case "%":
      return `${short(x * 100)}%`;
    case "bytes":
    case "cores":
      return byUnit(x, unit).replace(/\.0+ /, " ");
    case undefined:
    case "":
      return short(x);
    default:
      return `${short(x)} ${unit}`;
  }
}

/** The plot's place on its canvas: room for the y axis's labels at the left and the times under it. */
const PAD = { left: 46, right: 10, top: 8, bottom: 20 } as const;

/** How wide an axis label is drawn, at the axis's 11 px: measured once a text, on a canvas of its own. */
const widths = new Map<string, number>();
let measurer: CanvasRenderingContext2D | null | undefined;
function labelWidth(text: string): number {
  const known = widths.get(text);
  if (known !== undefined) return known;
  if (measurer === undefined) measurer = document.createElement("canvas").getContext("2d");
  if (measurer) measurer.font = `11px ${getComputedStyle(document.body).fontFamily || "sans-serif"}`;
  const width = measurer ? measurer.measureText(text).width : text.length * 6.5;
  if (widths.size > 500) widths.clear();
  widths.set(text, width);
  return width;
}

interface Drawn extends Shown {
  colour: string;
  dash: readonly number[] | null;
}

function Timeseries({ snapshot, options: given, drew }: RenderProps) {
  const o = given as TimeseriesOptions;
  const frame = useContext(FrameContext);
  const read = useMemo(() => readLines(snapshot, o), [snapshot, o]);
  // Rank by the mean of the observed values in the range.
  const ranked = useMemo(() => read.lines.filter((s) => Number.isFinite(s.rank)).sort((a, b) => b.rank - a.rank || ORDER.compare(a.name, b.name)), [read]);
  const queryOrder = useMemo(() => new Map((snapshot.panel.queries ?? []).map((q, i) => [q.id, i])), [snapshot]);
  // In the legend: by query, then by name, as their labels sort.
  const chosen = useMemo(() => {
    const query = (s: Shown) => queryOrder.get(s.key.split("\u0000")[0]) ?? 0;
    const top = ranked.slice(0, LINES.drawn).sort((a, b) => query(a) - query(b) || ORDER.compare(a.name, b.name));
    const rest = ranked.slice(LINES.drawn);
    if (!rest.length) return top;
    // Counts and rates add. For other measures show the highest remaining value, explicitly:
    // adding percentiles would give a duration no request experienced.
    const additive = o.stacked || (snapshot.panel.queries ?? []).every((q) =>
      ["rate", "increase", "count_rate"].includes(String(q.fn)) || (q.kind === "log-stats" && String(q.agg) === "count") || q.kind === "workload-metrics");
    const times = [...new Set(rest.flatMap((s) => s.line.times))].sort((a, b) => a < b ? -1 : a > b ? 1 : 0);
    const values = times.map((t, i) => {
      let result = additive ? 0 : -Infinity;
      for (const s of rest) {
        const value = s.line.times[i] === t ? s.line.values[i] : valueAt(s.line, t);
        if (typeof value !== "number") return null;
        result = additive ? result + value : Math.max(result, value);
      }
      return Number.isFinite(result) ? result : null;
    });
    const line = { ...rest[0].line, times, values, whole: null };
    top.push({ key: "others", name: additive ? "Others" : "Others (highest)", state: null, line, rank: 0 });
    return top;
  }, [ranked, queryOrder, o.stacked, snapshot.panel.queries]);
  // The table holds every line, by query, then by name.
  const inTable = useMemo(() => {
    const query = (s: Shown) => queryOrder.get(s.key.split("\u0000")[0]) ?? 0;
    return [...read.lines].sort((a, b) => query(a) - query(b) || ORDER.compare(a.name, b.name));
  }, [read, queryOrder]);

  // Slots: kept by a line while it is drawn, given back when it is not.
  const slots = useRef<{ id: string; slots: Map<string, number> } | null>(null);
  if (slots.current?.id !== snapshot.id) {
    const before = slots.current?.slots ?? new Map<string, number>();
    const next = new Map<string, number>();
    for (const s of chosen) if (before.has(s.key)) next.set(s.key, before.get(s.key)!);
    const used = new Set(next.values());
    for (const s of chosen) {
      if (next.has(s.key) || s.key === "others") continue;
      let slot = 0;
      while (used.has(slot)) slot += 1;
      next.set(s.key, slot);
      used.add(slot);
    }
    slots.current = { id: snapshot.id, slots: next };
  }
  const slotOf = slots.current.slots;
  // State colours, or the series palette, never both; lines of one colour differ by their dash.
  const drawn = useMemo<Drawn[]>(() => {
    const marked = chosen.some((s) => s.state !== null);
    const seen = new Map<string, number>();
    return chosen.map((s) => {
      const slot = slotOf.get(s.key) ?? 0;
      if (s.key === "others") return { ...s, colour: STATE.unknown, dash: [3, 3] };
      if (!marked) return { ...s, colour: SERIES[slot], dash: DASHES[slot] };
      const colour = s.state === null ? STATE.unknown : STATE[s.state];
      const n = seen.get(colour) ?? 0;
      seen.set(colour, n + 1);
      return { ...s, colour, dash: DASHES[n % DASHES.length] };
    });
  }, [chosen, slotOf]);

  // Interactive legend filter: click to solo a series, Shift/Ctrl/Meta-click to toggle one.
  const [hidden, setHidden] = useState<ReadonlySet<string>>(() => new Set());
  const toggleSeries = (key: string, multi: boolean) => {
    setHidden((prev) => {
      const keys = drawn.map((s) => s.key);
      if (multi) {
        const next = new Set(prev);
        if (next.has(key)) next.delete(key);
        else if (next.size + 1 < keys.length) next.add(key);
        return next;
      }
      const others = keys.filter((k) => k !== key);
      const alreadySolo = !prev.has(key) && others.length > 0 && others.every((k) => prev.has(k));
      return alreadySolo ? new Set() : new Set(others);
    });
  };
  const visible = useMemo(() => {
    const kept = drawn.filter((s) => !hidden.has(s.key));
    return kept.length > 0 ? kept : drawn;
  }, [drawn, hidden]);

  const { from, to, v } = snapshot;
  // The steps the chart is read at: those of its lines, in order.
  const times = useMemo(() => {
    const all = new Set<bigint>();
    for (const s of read.lines) for (const t of s.line.times) all.add(t);
    return [...all].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
  }, [read]);

  // A stack is drawn on one grid, every time of its lines, each line at each time read where its
  // own reading covers it: ECharts adds a stack by index, so lines of other times must share them.
  const stack = useMemo(() => {
    if (!o.stacked) return null;
    const all = new Set<bigint>();
    for (const s of visible) for (const t of s.line.times) all.add(t);
    const grid = [...all].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
    const at = new Map(visible.map((s) => [s.key, grid.map((t) => ((x) => (typeof x === "number" ? x : null))(valueAt(s.line, t)))]));
    return { grid, at };
  }, [o.stacked, visible]);

  const [plotBox, box] = useBox();
  const targetTicks = box && box.height - PAD.top - PAD.bottom < 90 ? 2 : 4;

  // The axis: the panel's min and max where given; otherwise from 0 to a clean multiple of a nice step.
  const { yMin, yMax, yStep } = useMemo(() => {
    let top = -Infinity;
    let bottom = Infinity;
    if (stack) {
      // The stack's top at each time: the drawn lines added, a line with no value adding nothing.
      stack.grid.forEach((_, i) => (top = Math.max(top, visible.reduce((sum, s) => sum + (stack.at.get(s.key)?.[i] ?? 0), 0))));
      bottom = 0;
    } else {
      for (const s of visible)
        for (const x of s.line.values)
          if (x !== null) {
            top = Math.max(top, x);
            bottom = Math.min(bottom, x);
          }
    }
    const min = o.min ?? Math.min(0, Number.isFinite(bottom) ? bottom : 0);
    if (o.max !== undefined) {
      const max = o.max <= min ? min + 1 : o.max;
      return { yMin: min, yMax: max, yStep: (max - min) / targetTicks };
    }
    const rawTop = Number.isFinite(top) ? Math.max(top, min) * (isCountUnit(o.unit) ? 1.0 : 1.08) : 1;
    const scaled = niceScale(min, rawTop, targetTicks, o.unit);
    return { yMin: min, yMax: scaled.yMax, yStep: scaled.yStep };
  }, [visible, stack, o, targetTicks]);

  // Room at the left for the widest of the y axis's labels ("0.50 cores", "186 MiB"), never cut.
  const left = useMemo(() => {
    const labels: string[] = [];
    for (let val = yMin; val <= yMax + yStep * 0.01 && labels.length < 10; val += yStep) labels.push(tick(val, o.unit));
    return Math.max(PAD.left, Math.ceil(Math.max(0, ...labels.map(labelWidth))) + 10);
  }, [yMin, yMax, yStep, o.unit]);
  const geometry = box && { left, top: PAD.top, right: Math.max(left + 1, box.width - PAD.right), bottom: Math.max(PAD.top + 1, box.height - PAD.bottom) };
  const xOf = (t: bigint) => (geometry ? geometry.left + (Number(t - from) / Number(to - from || 1n)) * (geometry.right - geometry.left) : 0);

  const asBars = !stack && isCountUnit(o.unit);

  const option = useMemo<EChartsOption | null>(() => {
    if (!box || !geometry) return null;
    const seconds = (t: bigint) => Number(t - from) / 1e9;
    // Clean times, less any whose label would be cut at the plot's ends.
    const ticks = timeTicks(from, to, geometry.right - geometry.left).filter((t) => xOf(t) >= geometry.left + 14 && xOf(t) <= geometry.right - 14);
    const data = (s: Drawn) => s.line.times.map((t, i) => [seconds(t), s.line.values[i] ?? "-"]);
    const series: unknown[] = [];
    if (stack) {
      for (const s of visible)
        series.push({
          type: "line",
          stack: "total",
          data: stack.grid.map((t, i) => [seconds(t), stack.at.get(s.key)?.[i] ?? "-"]),
          silent: true,
          showSymbol: false,
          connectNulls: false,
          z: 3,
          lineStyle: { width: 2, color: s.colour, type: s.dash ? [...s.dash] : "solid", cap: "butt", join: "round" },
          areaStyle: { color: { type: "linear", x: 0, y: 0, x2: 0, y2: 1, colorStops: [{ offset: 0, color: alpha(s.colour, 0.36) }, { offset: 1, color: alpha(s.colour, 0.08) }] } },
        });
    } else if (asBars) {
      for (const s of visible)
        series.push({
          type: "bar",
          data: s.line.times.map((t, i) => [seconds(t), s.line.values[i] && s.line.values[i]! > 0 ? s.line.values[i] : "-"]),
          silent: true,
          barMaxWidth: 10,
          barMinWidth: 3,
          z: 3,
          itemStyle: { color: s.colour, borderRadius: [2, 2, 0, 0] },
        });
    } else {
      // Each line's wash under every line: the areas first, then the lines over them.
      for (const s of visible)
        series.push({
          type: "line",
          data: data(s),
          silent: true,
          showSymbol: false,
          connectNulls: false,
          smooth: 0.14,
          z: 1,
          lineStyle: { width: 0, opacity: 0 },
          areaStyle: { origin: "start", color: { type: "linear", x: 0, y: 0, x2: 0, y2: 1, colorStops: [{ offset: 0, color: alpha(s.colour, visible.length > 2 ? 0.1 : 0.26) }, { offset: 0.85, color: alpha(s.colour, 0.02) }, { offset: 1, color: alpha(s.colour, 0) }] } },
        });
      for (const s of visible) series.push({ type: "line", data: data(s), silent: true, showSymbol: false, connectNulls: false, smooth: 0.14, z: 3, lineStyle: { width: 2, color: s.colour, type: s.dash ? [...s.dash] : "solid", cap: "round", join: "round" } });
    }
    const graphic: unknown[] = [];
    // Where an answer's rows begin, after the range does: a wash over what is not held.
    for (const query of snapshot.panel.queries ?? []) {
      const a = snapshot.answers[query.id];
      const held = a && "answer" in a ? u64(at(a.answer.json, "available_from")) : null;
      if (held !== null && held > from) {
        const x = Math.min(geometry.right, xOf(held < to ? held : to));
        graphic.push({ type: "rect", silent: true, z: 0, shape: { x: geometry.left, y: geometry.top, width: Math.max(0, x - geometry.left), height: geometry.bottom - geometry.top }, style: { fill: alpha(STATE.unknown, 0.1) } });
      }
    }
    if (v >= from && v <= to) graphic.push({ id: "v", type: "rect", silent: true, z: 0, shape: { x: Math.round(xOf(v)), y: geometry.top, width: 1, height: geometry.bottom - geometry.top }, style: { fill: V_LINE } });
    return {
      // The canvas is clear, so that the panel's own face shows round the lines: what is drawn is opaque.
      backgroundColor: "transparent",
      // Exactly where it is put: ECharts 6 would otherwise move the plot in to fit its labels.
      grid: { left: geometry.left, right: PAD.right, top: geometry.top, bottom: PAD.bottom, outerBoundsMode: "none" },
      xAxis: {
        type: "value",
        min: 0,
        max: seconds(to),
        axisLine: { lineStyle: { color: SURFACE.rule } },
        axisTick: { customValues: ticks.map(seconds), lineStyle: { color: SURFACE.rule } },
        axisLabel: { customValues: ticks.map(seconds), color: SURFACE.ink2, fontSize: 11, formatter: (s: number) => tickLabel(from + BigInt(Math.round(s * 1e9)), ticks) },
        splitLine: { show: false },
      },
      yAxis: {
        type: "value",
        min: yMin,
        max: yMax,
        interval: yStep,
        axisLine: { show: false },
        axisTick: { show: false },
        axisLabel: { color: SURFACE.ink2, fontSize: 11, formatter: (x: number) => tick(x, o.unit) },
        splitLine: { lineStyle: { color: SURFACE.grid, width: 1, type: [3, 3] } },
      },
      series,
      graphic,
    };
  }, [box?.width, box?.height, visible, from, to, v, yMin, yMax, yStep, o, snapshot, stack, asBars]); // eslint-disable-line react-hooks/exhaustive-deps

  const steps = useMemo(() => ({ from, times }), [from, times]);
  const chartRef = useChart(option ?? {}, {
    group: BOARD_GROUP,
    steps,
    band: geometry ? { top: geometry.top, bottom: geometry.bottom } : undefined,
    onHover: setCrosshair,
    // Of the board, project version, revision and time this chart drew: a chart kept from another board while this one opens changes nothing.
    onClick: (t) => {
      const f = frame && drawnFrame(frame, snapshot);
      if (f) moveV(f, t);
    },
    onBrush: (a, b) => {
      const f = frame && drawnFrame(frame, snapshot);
      if (f) zoomTo(f, a, b, "drag");
    },
  });

  // Keyboard step cursor and pointer hover state (isolated so hovers only pop the tooltip on the active chart).
  const [cursor, setCursor] = useState<number | null>(null);
  const [hovered, setHovered] = useState(false);
  const stepIndex = (t: bigint) => {
    let i = -1;
    for (let j = 0; j < times.length && times[j] <= t; j++) i = j;
    return i;
  };
  const onKey = (e: KeyboardEvent<HTMLDivElement>) => {
    if (times.length === 0) return;
    const start = cursor ?? Math.max(0, stepIndex(v));
    let next: number | null = null;
    if (e.key === "ArrowRight") next = Math.min(times.length - 1, start + 1);
    else if (e.key === "ArrowLeft") next = Math.max(0, start - 1);
    else if (e.key === "Home") next = 0;
    else if (e.key === "End") next = times.length - 1;
    else return;
    e.preventDefault();
    setCursor(next);
  };

  const [table, setTable] = useState(false);
  const values = read.lines.length;
  const saying = JSON.stringify(read.notes);
  useEffect(() => drew({ values, said: JSON.parse(saying) as string[] }), [values, saying, drew]);

  const one = drawn.length === 1;
  // Two lines or fewer: the legend over the chart. More: beside it on wide panels, under it on narrow/medium panels.
  const side = drawn.length > 2;
  // At the right edge, a sparse series can have observations earlier in the range.
  // Show the time with that value. A held cursor still reads just its own step.
  const legendValue = (line: Line) => {
    const value = valueAt(line, v);
    if (value === null && v === snapshot.to) {
      for (let i = line.values.length - 1; i >= 0; i--) {
        if (line.values[i] !== null) return `${said(line.values[i], o.unit)} at ${clock(line.times[i])}`;
      }
    }
    return said(value, o.unit);
  };
  const legend = (
    <ul className="legend" aria-label="Lines and their measured values">
      {drawn.map((s) => {
        const isHidden = hidden.has(s.key);
        return (
          <li
            key={s.key}
            data-line={s.key}
            className={isHidden ? "legend-hidden" : undefined}
            tabIndex={0}
            title={`${s.name} — click to solo, Shift+click to toggle`}
            onClick={(e) => drawn.length > 1 && toggleSeries(s.key, e.shiftKey || e.metaKey || e.ctrlKey)}
            onKeyDown={(e) => {
              if (drawn.length > 1 && (e.key === "Enter" || e.key === " ")) {
                e.preventDefault();
                toggleSeries(s.key, e.shiftKey || e.metaKey || e.ctrlKey);
              }
            }}
          >
            {!one && <Swatch colour={s.colour} dash={s.dash} />}
            {s.state !== null && <StateIcon state={s.state as State} />}
            <span className="name" title={s.name}>{s.name.includes("/") && s.name.length > 30 ? s.name.slice(0, 13) + "…" + s.name.slice(-14) : s.name}</span>
            {/* The line's state, which its colour and icon show, in words a screen reader reads. */}
            {s.state !== null && <span className="sr-only">{`, ${WORD[s.state]}`}</span>} <span className="value">{legendValue(s.line)}</span>
          </li>
        );
      })}
      {o.stacked && read.lines.length > 0 && <li className="total">{totalAt(read.lines, v, o.unit, read.short, read.zeros)}</li>}
    </ul>
  );
  return (
    <figure className={`chart${side ? " side" : ""}`} data-plot={geometry ? `${geometry.left},${geometry.top},${geometry.right},${geometry.bottom}` : undefined} data-y-max={String(yMax)} data-y-min={String(yMin)}>
      {!side && legend}
      {ranked.length === 0 && <p className="chart-none">{read.notes.length > 0 ? "No line to draw." : "The answer has no line in this range."}</p>}
      <div className="chart-body" hidden={table}>
        <div
          className="chart-plot"
          ref={plotBox}
          tabIndex={0}
          role="group"
          aria-roledescription="chart"
          aria-label={`${snapshot.panel.title || snapshot.panel.id}: the arrow keys read it step by step`}
          onKeyDown={onKey}
          onBlur={() => setCursor(null)}
          onPointerEnter={() => setHovered(true)}
          onPointerLeave={() => setHovered(false)}
        >
          <div className="chart-canvas" ref={chartRef} aria-hidden="true" />
          <ChartHoverOverlay times={times} from={from} to={to} geometry={geometry} boxWidth={box?.width ?? 0} showTooltip={hovered || cursor !== null} cursor={cursor} drawn={visible} allLines={read.lines} unit={o.unit} stacked={o.stacked} short={read.short} zeros={read.zeros} />
        </div>
        {side && <div className="chart-side">{legend}</div>}
      </div>
      {table && <Table lines={inTable} times={times} unit={o.unit} />}
      <div className="chart-foot">
        <ChartReadout times={times} from={from} to={to} cursor={cursor} drawn={visible} allLines={read.lines} unit={o.unit} stacked={o.stacked} short={read.short} zeros={read.zeros} />
        <button type="button" className="chart-table" aria-pressed={table} onClick={() => setTable((t) => !t)}>
          Table
        </button>
      </div>
      {read.notes.length > 0 && (
        <ul className="notes">
          {read.notes.map((n) => (
            <li key={n}>{n}</li>
          ))}
        </ul>
      )}
    </figure>
  );
}

function resolveStep(times: readonly bigint[], t: bigint): bigint | null {
  let lo = 0;
  let hi = times.length - 1;
  let found = -1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if (times[mid] <= t) {
      found = mid;
      lo = mid + 1;
    } else hi = mid - 1;
  }
  return found >= 0 ? times[found] : null;
}

/** Isolated crosshair + floating Grafana-style tooltip: updates on hover without re-rendering ECharts. */
function ChartHoverOverlay({
  times,
  from,
  to,
  geometry,
  boxWidth,
  showTooltip,
  cursor,
  drawn,
  allLines,
  unit,
  stacked,
  short,
  zeros,
}: {
  times: readonly bigint[];
  from: bigint;
  to: bigint;
  geometry: { left: number; top: number; right: number; bottom: number } | null;
  boxWidth: number;
  showTooltip: boolean;
  cursor: number | null;
  drawn: readonly Drawn[];
  allLines: Shown[];
  unit: string | undefined;
  stacked: boolean;
  short: string[];
  zeros: Zero[];
}) {
  const [hoverAt, setHoverAt] = useState<bigint | null>(() => getCrosshair());
  useEffect(() => subscribeCrosshair(setHoverAt), []);
  if (!geometry) return null;
  const readAt = cursor !== null ? (times[cursor] ?? null) : hoverAt !== null && hoverAt >= from && hoverAt <= to ? resolveStep(times, hoverAt) : null;
  if (readAt === null) return null;
  const x = Math.round(geometry.left + (Number(readAt - from) / Number(to - from || 1n)) * (geometry.right - geometry.left));
  const flipLeft = x > (geometry.left + geometry.right) / 2;
  const rows = showTooltip
    ? drawn
        .map((s) => {
          const val = valueAt(s.line, readAt);
          return { key: s.key, name: s.name, colour: s.colour, num: typeof val === "number" ? val : -Infinity, text: said(val, unit) };
        })
        .sort((a, b) => b.num - a.num)
    : [];
  const tipPos = flipLeft
    ? { right: Math.max(8, Math.round((boxWidth || geometry.right + 10) - x + 12)), top: Math.max(4, geometry.top + 4) }
    : { left: Math.max(8, x + 12), top: Math.max(4, geometry.top + 4) };
  return (
    <>
      <div className="crosshair" style={{ left: x, top: geometry.top, height: geometry.bottom - geometry.top }} />
      {showTooltip && (
        <div className="chart-tooltip" style={tipPos} aria-hidden="true">
          <div className="chart-tooltip-time">{clock(readAt)}</div>
          <ul>
            {rows.map((r) => (
              <li key={r.key}>
                <span className="chart-tooltip-dot" style={{ backgroundColor: r.colour }} />
                <span className="chart-tooltip-name">{r.name}</span>
                <span className="chart-tooltip-val">{r.text}</span>
              </li>
            ))}
            {stacked && allLines.length > 0 && <li className="chart-tooltip-total">{totalAt(allLines, readAt, unit, short, zeros)}</li>}
          </ul>
        </div>
      )}
    </>
  );
}

/** Accessible footer readout isolated from parent chart re-renders. */
function ChartReadout({
  times,
  from,
  to,
  cursor,
  drawn,
  allLines,
  unit,
  stacked,
  short,
  zeros,
}: {
  times: readonly bigint[];
  from: bigint;
  to: bigint;
  cursor: number | null;
  drawn: readonly Drawn[];
  allLines: Shown[];
  unit: string | undefined;
  stacked: boolean;
  short: string[];
  zeros: Zero[];
}) {
  const [hoverAt, setHoverAt] = useState<bigint | null>(() => getCrosshair());
  useEffect(() => subscribeCrosshair(setHoverAt), []);
  const readAt = cursor !== null ? (times[cursor] ?? null) : hoverAt !== null && hoverAt >= from && hoverAt <= to ? resolveStep(times, hoverAt) : null;
  const readout =
    readAt === null
      ? ""
      : `${clock(readAt)}: ${[...drawn.map((s) => `${s.name} ${said(valueAt(s.line, readAt), unit)}`), ...(stacked ? [totalAt(allLines, readAt, unit, short, zeros)] : [])].join(", ")}`;
  return (
    <p className="readout" aria-live="polite">
      {readout}
    </p>
  );
}

/** A line's swatch: a short stroke of its colour and its dash, with presentation attributes only. */
function Swatch({ colour, dash }: { colour: string; dash: readonly number[] | null }) {
  return (
    <svg className="swatch" width="18" height="8" viewBox="0 0 18 8" aria-hidden="true" focusable="false">
      <line x1="0" y1="4" x2="18" y2="4" stroke={colour} strokeWidth="2" strokeDasharray={dash ? dash.join(" ") : undefined} />
    </svg>
  );
}

/** Every line's values, a page of 100 rows and 20 series at a time. */
function Table({ lines, times, unit }: { lines: Shown[]; times: bigint[]; unit: string | undefined }) {
  const [row, setRow] = useState(0);
  const [column, setColumn] = useState(0);
  const rows = times.slice(row, row + LINES.rows);
  const columns = lines.slice(column, column + LINES.columns);
  const at = useMemo(() => lines.map((s) => new Map(s.line.times.map((t, i) => [t, s.line.values[i]]))), [lines]);
  const range = (first: number, shown: number, of: number) => `${(first + 1).toLocaleString("en-US")} to ${(first + shown).toLocaleString("en-US")} of ${of.toLocaleString("en-US")}`;
  return (
    <div className="chart-table-view">
      <div className="pager">
        <span>Rows {range(row, rows.length, times.length)}</span>
        <button type="button" disabled={row === 0} onClick={() => setRow(Math.max(0, row - LINES.rows))}>
          Earlier rows
        </button>
        <button type="button" disabled={row + LINES.rows >= times.length} onClick={() => setRow(row + LINES.rows)}>
          Later rows
        </button>
        <span>Series {range(column, columns.length, lines.length)}</span>
        <button type="button" disabled={column === 0} onClick={() => setColumn(Math.max(0, column - LINES.columns))}>
          Earlier series
        </button>
        <button type="button" disabled={column + LINES.columns >= lines.length} onClick={() => setColumn(column + LINES.columns)}>
          More series
        </button>
      </div>
      <div className="table-scroll" tabIndex={0} role="region" aria-label="The chart's values">
        <table>
          <thead>
            <tr>
              <th scope="col">Time</th>
              {columns.map((s) => (
                <th key={s.key} scope="col" title={s.name}>
                  {s.name}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {rows.map((t) => (
              <tr key={String(t)}>
                <th scope="row">{clock(t)}</th>
                {columns.map((s, j) => {
                  const value = at[column + j].get(t);
                  return <td key={s.key}>{value === null || value === undefined ? "no value" : byUnit(value, unit)}</td>;
                })}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}

/** The side editor's form: the unit and the axis, stacking, and how each query's lines are named and coloured. */
function TimeseriesForm({ panel, onPanel }: OptionsProps) {
  const raw = (isObject(panel.options) ? panel.options : {}) as Record<string, unknown>;
  const queries = (panel.queries ?? []).map((q) => q.id);
  const series = Array.isArray(raw.series) ? raw.series.map((s) => (isObject(s) ? s : {})) : [];
  const expressions = Array.isArray(raw.expressions) ? raw.expressions.map((e) => (isObject(e) ? e : {})) : [];
  return (
    <>
      <TextField label="Unit" at="/options/unit" value={raw.unit} onSet={onPanel} help="The unit values are shown in." />
      <CheckField label="Stacked" at="/options/stacked" checked={raw.stacked === true} on={true} onSet={onPanel} help="Stacked areas, with their total where every series has a value." />
      <NumberField label="Axis from" at="/options/min" value={raw.min} onSet={onPanel} help="The y axis's lowest value; the lines' own when empty." />
      <NumberField label="Axis to" at="/options/max" value={raw.max} onSet={onPanel} help="The y axis's highest value." />
      {series.map((s, i) => (
        <fieldset key={i} className="field-group">
          <legend>Lines {i + 1}</legend>
          <SelectField label="Of query" at={`/options/series/${i}/query`} value={s.query} choices={queries.map((q) => [q, `Query ${q}`] as const)} onSet={onPanel} help="The query of this panel whose lines these are." />
          <TextField label="Lines' name" at={`/options/series/${i}/label`} value={s.label} onSet={onPanel} help="The name the query's lines are given, alone or before their own labels." />
          <TextField label="Field read" at={`/options/series/${i}/field`} value={s.field} onSet={onPanel} help="One aggregate of a log-stats query, or one series of a workload or host answer." />
          <SelectField label="State" at={`/options/series/${i}/state`} value={s.state} blank="None: the series palette" choices={[["fine", "Fine"], ["slow", "Slow"], ["failing", "Failing"]]} onSet={onPanel} help="The state whose colour the lines wear: answered as fine, failed as failing." />
          <button type="button" className="quiet-button" onClick={() => onPanel(series.length === 1 ? "/options/series" : `/options/series/${i}`, undefined)}>
            Remove lines {i + 1}
          </button>
        </fieldset>
      ))}
      {series.length < 16 && (
        <button type="button" className="quiet-button" onClick={() => onPanel(`/options/series/${series.length}`, { query: queries.find((q) => !series.some((s) => s.query === q)) ?? queries[0] ?? "" })}>
          Name a query's lines
        </button>
      )}
      {expressions.map((ex, i) => (
        <fieldset key={`expr-${i}`} className="field-group">
          <legend>Expression {i + 1}</legend>
          <SelectField label="Operation" at={`/options/expressions/${i}/op`} value={ex.op} choices={[["ratio", "Ratio (left / right)"], ["percent", "Percent (100 × left / right)"], ["sum", "Sum (left + right)"], ["diff", "Difference (left − right)"]]} onSet={onPanel} help="Computed step-by-step from two queries." />
          <SelectField label="Left query" at={`/options/expressions/${i}/left`} value={ex.left} choices={queries.map((q) => [q, `Query ${q}`] as const)} onSet={onPanel} />
          <SelectField label="Right query" at={`/options/expressions/${i}/right`} value={ex.right} choices={queries.map((q) => [q, `Query ${q}`] as const)} onSet={onPanel} />
          <TextField label="Label" at={`/options/expressions/${i}/label`} value={ex.label} onSet={onPanel} help="Display name (e.g. Error rate %)." />
          <SelectField label="State" at={`/options/expressions/${i}/state`} value={ex.state} blank="None: the series palette" choices={[["fine", "Fine"], ["slow", "Slow"], ["failing", "Failing"]]} onSet={onPanel} />
          <button type="button" className="quiet-button" onClick={() => onPanel(expressions.length === 1 ? "/options/expressions" : `/options/expressions/${i}`, undefined)}>
            Remove expression {i + 1}
          </button>
        </fieldset>
      ))}
      {queries.length >= 2 && expressions.length < 8 && (
        <button type="button" className="quiet-button" onClick={() => onPanel(`/options/expressions/${expressions.length}`, { op: "percent", left: queries[0], right: queries[1], label: "Rate %" })}>
          Add derived expression
        </button>
      )}
    </>
  );
}

const schema = SCHEMAS["infrensic.dashboard/1"].panels.timeseries;

export const timeseries: PanelType = {
  name: "timeseries",
  schema: { title: schema.title, description: schema.description },
  reads: ["app-series", "log-stats", "workload-metrics", "host-metrics"],
  options,
  overTime: () => true,
  needsParts: false,
  starter: () => ({ options: { unit: "req/s" }, queries: [{ id: "a", kind: "app-series", name: "", fn: "rate" }], w: 12, h: 6 }),
  Render: Timeseries,
  Options: TimeseriesForm,
};
