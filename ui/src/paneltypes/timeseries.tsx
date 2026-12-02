// `timeseries`: lines over the range, on one y axis in the panel's unit.
//
// - Each line is read by its answer's own shape (dash/lines.ts), and has its colour, its dash,
//   and a legend entry with its value at V, or "no value". One line needs no swatch: its entry
//   gives its name and its value.
// - A line is named by its series entry's label, else by its labels' values in the order of its
//   query's `by`. With two queries or more, its query's label (the entry's, else the query's id)
//   follows its labels' values: "404, client". Beside the chart a name wraps, never cut.
// - Beside the chart, the legend takes at most 40% of the panel's width; in a panel narrower than
//   about 420 px it goes under the plot.
// - A series entry with a state wears that state's colour; then a line with none is the unknown
//   grey: state colours and the series palette are never mixed. Lines of one colour differ by
//   their dash.
// - Past five lines, the five highest over the range are drawn, and the rest are listed beside
//   the chart with their values at V, 50 at most, then "and 30 more, in the table".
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
import { BOARD_GROUP, V_LINE, alpha, setCrosshair, useBox, useChart, useCrosshair, type EChartsOption } from "../dash/echarts";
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

export interface TimeseriesOptions {
  unit?: string;
  stacked: boolean;
  min?: number;
  max?: number;
  series: Entry[];
}

/** The board's bounds for a chart: five lines drawn, 50 listed, and a table of 100 rows and 20 series a page. */
export const LINES = { drawn: 5, listed: 50, rows: 100, columns: 20 } as const;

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
  return { options: { unit: o.unit as string | undefined, stacked: o.stacked === true, min: numberOf(o.min) ?? undefined, max: numberOf(o.max) ?? undefined, series } };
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

/** A clean top for an axis over `x`: 1, 1.2, 1.5, 2, 2.5, 3, 4, 5, 6 or 8 of its power of ten. */
function nice(x: number): number {
  if (!(x > 0)) return 1;
  const power = 10 ** Math.floor(Math.log10(x));
  for (const f of [1, 1.2, 1.5, 2, 2.5, 3, 4, 5, 6, 8, 10]) if (x <= f * power * (1 + 1e-9)) return Number((f * power).toPrecision(6));
  return 10 * power;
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
  // The five highest over the range are drawn; the rest are listed, highest first.
  const ranked = useMemo(() => [...read.lines].sort((a, b) => b.rank - a.rank), [read]);
  const queryOrder = useMemo(() => new Map((snapshot.panel.queries ?? []).map((q, i) => [q.id, i])), [snapshot]);
  // In the legend: by query, then by name, as their labels sort.
  const chosen = useMemo(() => {
    const query = (s: Shown) => queryOrder.get(s.key.split("\u0000")[0]) ?? 0;
    return ranked.slice(0, LINES.drawn).sort((a, b) => query(a) - query(b) || ORDER.compare(a.name, b.name));
  }, [ranked, queryOrder]);
  const rest = useMemo(() => ranked.slice(LINES.drawn), [ranked]);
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
      if (next.has(s.key)) continue;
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
      if (!marked) return { ...s, colour: SERIES[slot], dash: DASHES[slot] };
      const colour = s.state === null ? STATE.unknown : STATE[s.state];
      const n = seen.get(colour) ?? 0;
      seen.set(colour, n + 1);
      return { ...s, colour, dash: DASHES[n % DASHES.length] };
    });
  }, [chosen, slotOf]);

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
    for (const s of drawn) for (const t of s.line.times) all.add(t);
    const grid = [...all].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
    const at = new Map(drawn.map((s) => [s.key, grid.map((t) => ((x) => (typeof x === "number" ? x : null))(valueAt(s.line, t)))]));
    return { grid, at };
  }, [o.stacked, drawn]);

  // The axis: the panel's min and max where given; otherwise from 0 to a clean top over the lines.
  const { yMin, yMax } = useMemo(() => {
    let top = -Infinity;
    let bottom = Infinity;
    if (stack) {
      // The stack's top at each time: the drawn lines added, a line with no value adding nothing.
      stack.grid.forEach((_, i) => (top = Math.max(top, drawn.reduce((sum, s) => sum + (stack.at.get(s.key)?.[i] ?? 0), 0))));
      bottom = 0;
    } else {
      for (const s of drawn)
        for (const x of s.line.values)
          if (x !== null) {
            top = Math.max(top, x);
            bottom = Math.min(bottom, x);
          }
    }
    const min = o.min ?? Math.min(0, Number.isFinite(bottom) ? bottom : 0);
    let max = o.max ?? nice(Number.isFinite(top) ? Math.max(top, min) * 1.08 : 1);
    if (max <= min) max = min + 1;
    return { yMin: min, yMax: max };
  }, [drawn, stack, o]);

  const [plotBox, box] = useBox();
  // Room at the left for the widest of the y axis's labels ("0.50 cores", "186 MiB"), never cut.
  const left = useMemo(() => Math.max(PAD.left, Math.ceil(Math.max(...[0, 1, 2, 3, 4].map((i) => labelWidth(tick(yMin + ((yMax - yMin) * i) / 4, o.unit))))) + 8), [yMin, yMax, o.unit]);
  const geometry = box && { left, top: PAD.top, right: Math.max(left + 1, box.width - PAD.right), bottom: Math.max(PAD.top + 1, box.height - PAD.bottom) };
  const xOf = (t: bigint) => (geometry ? geometry.left + (Number(t - from) / Number(to - from || 1n)) * (geometry.right - geometry.left) : 0);

  const option = useMemo<EChartsOption | null>(() => {
    if (!box || !geometry) return null;
    const seconds = (t: bigint) => Number(t - from) / 1e9;
    // Clean times, less any whose label would be cut at the plot's ends.
    const ticks = timeTicks(from, to, geometry.right - geometry.left).filter((t) => xOf(t) >= geometry.left + 14 && xOf(t) <= geometry.right - 14);
    const data = (s: Drawn) => s.line.times.map((t, i) => [seconds(t), s.line.values[i] ?? "-"]);
    const series: unknown[] = [];
    if (stack) {
      for (const s of drawn)
        series.push({
          type: "line",
          stack: "total",
          data: stack.grid.map((t, i) => [seconds(t), stack.at.get(s.key)?.[i] ?? "-"]),
          silent: true,
          showSymbol: false,
          connectNulls: false,
          z: 3,
          lineStyle: { width: 2, color: s.colour, type: s.dash ? [...s.dash] : "solid", cap: "butt", join: "round" },
          areaStyle: { color: { type: "linear", x: 0, y: 0, x2: 0, y2: 1, colorStops: [{ offset: 0, color: alpha(s.colour, 0.38) }, { offset: 1, color: alpha(s.colour, 0.12) }] } },
        });
    } else {
      // Each line's wash under every line: the areas first, then the lines over them.
      for (const s of drawn)
        series.push({
          type: "line",
          data: data(s),
          silent: true,
          showSymbol: false,
          connectNulls: false,
          z: 1,
          lineStyle: { width: 0, opacity: 0 },
          areaStyle: { origin: "start", color: { type: "linear", x: 0, y: 0, x2: 0, y2: 1, colorStops: [{ offset: 0, color: alpha(s.colour, drawn.length > 2 ? 0.1 : 0.2) }, { offset: 0.85, color: alpha(s.colour, 0) }, { offset: 1, color: alpha(s.colour, 0) }] } },
        });
      for (const s of drawn) series.push({ type: "line", data: data(s), silent: true, showSymbol: false, connectNulls: false, z: 3, lineStyle: { width: 2, color: s.colour, type: s.dash ? [...s.dash] : "solid", cap: "butt", join: "round" } });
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
        axisLabel: { customValues: ticks.map(seconds), color: SURFACE.ink3, fontSize: 11, formatter: (s: number) => tickLabel(from + BigInt(Math.round(s * 1e9)), ticks) },
        splitLine: { show: false },
      },
      yAxis: {
        type: "value",
        min: yMin,
        max: yMax,
        interval: (yMax - yMin) / (geometry.bottom - geometry.top < 90 ? 2 : 4),
        axisLine: { show: false },
        axisTick: { show: false },
        axisLabel: { color: SURFACE.ink3, fontSize: 11, formatter: (x: number) => tick(x, o.unit) },
        splitLine: { lineStyle: { color: SURFACE.grid, width: 1 } },
      },
      series,
      graphic,
    };
  }, [box?.width, box?.height, drawn, from, to, v, yMin, yMax, o, snapshot, stack]); // eslint-disable-line react-hooks/exhaustive-deps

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

  // The reading: the keys' step while the chart has focus, else the board's crosshair.
  const crosshair = useCrosshair();
  const [cursor, setCursor] = useState<number | null>(null);
  const stepIndex = (t: bigint) => {
    let i = -1;
    for (let j = 0; j < times.length && times[j] <= t; j++) i = j;
    return i;
  };
  const readAt = cursor !== null ? (times[cursor] ?? null) : crosshair !== null && crosshair >= from && crosshair <= to ? (times[stepIndex(crosshair)] ?? null) : null;
  const readout =
    readAt === null
      ? ""
      : `${clock(readAt)}: ${[...drawn.map((s) => `${s.name} ${said(valueAt(s.line, readAt), o.unit)}`), ...(o.stacked ? [totalAt(read.lines, readAt, o.unit, read.short, read.zeros)] : [])].join(", ")}`;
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
  const listed = rest.slice(0, LINES.listed);
  // Two lines or fewer: the legend over the chart. More: beside it, with the rest under it.
  const side = drawn.length > 2 || rest.length > 0;
  const legend = (
    <ul className="legend" aria-label="Lines, each with its value at V">
      {drawn.map((s) => (
        <li key={s.key} data-line={s.key} tabIndex={0}>
          {!one && <Swatch colour={s.colour} dash={s.dash} />}
          {s.state !== null && <StateIcon state={s.state as State} />}
          <span className="name">{s.name}</span>
          {/* The line's state, which its colour and icon show, in words a screen reader reads. */}
          {s.state !== null && <span className="sr-only">{`, ${WORD[s.state]}`}</span>} <span className="value">{said(valueAt(s.line, v), o.unit)}</span>
        </li>
      ))}
      {rest.length > 0 && <li className="more">{`${rest.length.toLocaleString("en-US")} more, listed beside the chart`}</li>}
      {o.stacked && read.lines.length > 0 && <li className="total">{totalAt(read.lines, v, o.unit, read.short, read.zeros)}</li>}
    </ul>
  );
  return (
    <figure className={`chart${side ? " side" : ""}`} data-plot={geometry ? `${geometry.left},${geometry.top},${geometry.right},${geometry.bottom}` : undefined} data-y-max={String(yMax)} data-y-min={String(yMin)}>
      {!side && legend}
      {read.lines.length === 0 && <p className="chart-none">{read.notes.length > 0 ? "No line to draw." : "The answer has no line in this range."}</p>}
      <div className="chart-body" hidden={table}>
        <div className="chart-plot" ref={plotBox} tabIndex={0} role="group" aria-roledescription="chart" aria-label={`${snapshot.panel.title || snapshot.panel.id}: the arrow keys read it step by step`} onKeyDown={onKey} onBlur={() => setCursor(null)}>
          <div className="chart-canvas" ref={chartRef} aria-hidden="true" />
          {readAt !== null && geometry && <div className="crosshair" style={{ left: Math.round(xOf(readAt)), top: geometry.top, height: geometry.bottom - geometry.top }} />}
        </div>
        {side && (
          <div className="chart-side">
            {legend}
            {rest.length > 0 && (
              <ol className="rest" aria-label="The other lines, each with its value at V">
                {listed.map((s) => (
                  <li key={s.key} data-line={s.key} tabIndex={0}>
                    <span className="name">{s.name}</span> <span className="value">{said(valueAt(s.line, v), o.unit)}</span>
                  </li>
                ))}
                {rest.length > listed.length && <li className="beyond">{`and ${(rest.length - listed.length).toLocaleString("en-US")} more, in the table`}</li>}
              </ol>
            )}
          </div>
        )}
      </div>
      {table && <Table lines={inTable} times={times} unit={o.unit} />}
      <div className="chart-foot">
        <p className="readout" aria-live="polite">
          {readout}
        </p>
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
