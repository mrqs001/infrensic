// `heatmap`: histogram buckets over the range from an app-series query with fn=bucket_rate.
//
// - x is the answer's steps, each cell from its step's time to the next, as the board reads a
//   value at V; V's line, the pointer and the readout all read that one interval. y its buckets in the order of their bounds, each labelled by its
//   range in the panel's unit: "≤ 5 ms", "5–10 ms", "over 10 s" for +Inf.
// - A cell's colour is its bucket's observations a second at its step, from 0 to the answer's
//   largest cell, linear, on HEAT_RAMP; the scale under the chart gives 0 and that largest.
// - A measured zero is the ramp's first step. A cell with no value is not drawn: the panel's face
//   shows there, and the cells are counted in a note. Rows past retention are not drawn either.
// - An answer that leaves something out draws nothing, and says why in words: a refused stream, a
//   cut answer, a topk, several groups. Its other buckets would read too low.
// - V's line is drawn, the board's crosshair is shared, a click sets V and a drag the range.
// - Under the chart, V's column in words: each bucket with its rate.
// - The chart takes the body less the scale, the readout and the notes.

import { useContext, useEffect, useMemo } from "react";
import { TextField } from "../board/fields";
import { BOARD_GROUP, V_LINE, setCrosshair, useBox, useChart, useCrosshair, type EChartsOption } from "../dash/echarts";
import { at, u64 } from "../dash/figures";
import { linesOf, type Line } from "../dash/lines";
import { HEAT_RAMP, SURFACE } from "../dash/palette";
import { saidOf } from "../dash/readings";
import type { OptionsProps, PanelType, RenderProps, Snapshot } from "../dash/registry";
import { SCHEMAS } from "../dash/schemas.gen";
import { FrameContext } from "../dash/snapshots";
import { perSecond } from "../format";
import { drawnFrame, moveV, zoomTo } from "../state";
import { clock, tickLabel, timeTicks } from "../time";
import "./heatmap.css";

export interface HeatmapOptions {
  unit?: string;
}

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);

function options(raw: unknown): { options: HeatmapOptions } | { why: string } {
  const o = raw === undefined ? {} : raw;
  if (!isObject(o)) return { why: "a heatmap's options are an object" };
  if (o.unit !== undefined && typeof o.unit !== "string") return { why: "its unit is not text" };
  return { options: { unit: o.unit as string | undefined } };
}

/** What the server's check says of a heatmap's query of another kind or fn: this page says the same. */
export const READS = "a heatmap reads fn=bucket_rate: one series a bucket, of each bucket's observations a second";
const EMPTY = "No observations in this range.";
const LEFT_OUT = "so nothing is drawn.";

// ---- Bounds, as the panel's unit writes them. ----

/** A number as it is, without the float's noise: 0.1 * 1000 is 100, not 100.00000000000001. */
const exact = (n: number) => String(Number(n.toPrecision(12)));

/** A bound in the unit: seconds under one as milliseconds, milliseconds from a thousand as seconds. */
function boundOf(n: number, unit: string | undefined): { number: string; unit: string } {
  switch (unit) {
    case "s":
      return n !== 0 && Math.abs(n) < 1 ? { number: exact(n * 1000), unit: "ms" } : { number: exact(n), unit: "s" };
    case "ms":
      return Math.abs(n) >= 1000 ? { number: exact(n / 1000), unit: "s" } : { number: exact(n), unit: "ms" };
    case undefined:
    case "":
      return { number: exact(n), unit: "" };
    default:
      return { number: exact(n), unit };
  }
}
const written = (b: { number: string; unit: string }) => (b.unit === "" ? b.number : `${b.number} ${b.unit}`);

/** Each bucket's range, from its bound and the one below it: "≤ 5 ms", "5–10 ms", "500 ms–1 s", "over 10 s". */
export function rangeOf(lower: number | null, upper: number, unit: string | undefined): string {
  if (upper === Infinity) return lower === null ? "every observation" : `over ${written(boundOf(lower, unit))}`;
  const hi = boundOf(upper, unit);
  if (lower === null) return `≤ ${written(hi)}`;
  const lo = boundOf(lower, unit);
  return lo.unit === hi.unit ? `${lo.number}–${written(hi)}` : `${written(lo)}–${written(hi)}`;
}

/** Observations a second, never rounded to a zero it is not: "0/s", "0.0040/s", "1.20/s". */
export function rateOf(v: number): string {
  if (v === 0) return "0/s";
  return Math.abs(v) < 0.01 ? `${v.toPrecision(2)}/s` : `${perSecond(v)}/s`;
}

// ---- Reading the answer. ----

interface Bucket {
  le: number;
  label: string;
  line: Line;
}

interface Heat {
  buckets: Bucket[];
  times: bigint[];
  width: bigint;
  top: number;
  missing: number;
  notes: string[];
}

/** The bound of a series, from its `le` label: a number, or +Inf; null when it has none. */
function leOf(labels: Readonly<Record<string, string>>): number | null {
  const le = labels.le;
  if (le === undefined) return null;
  if (le === "+Inf" || le === "Inf" || le === "inf") return Infinity;
  const n = Number(le);
  return le.trim() !== "" && Number.isFinite(n) ? n : null;
}

const plural = (n: number, one: string, more: string) => `${n.toLocaleString("en-US")} ${n === 1 ? one : more}`;

/** The heatmap a snapshot's answer makes, or why it draws nothing. */
function readHeat(snapshot: Snapshot, unit: string | undefined): Heat | { why: string } {
  const queries = snapshot.panel.queries ?? [];
  if (queries.length === 0) return { why: "This panel has no query: a heatmap reads one app-series query with fn=bucket_rate." };
  if (queries.length > 1) return { why: `This panel has ${queries.length} queries: a heatmap draws one.` };
  const query = snapshot.requests.find((r) => r.query === queries[0].id)?.effective ?? queries[0];
  const answered = snapshot.answers[query.id];
  if (answered === undefined) return { why: "This panel's query was not asked." };
  const said = saidOf(answered);
  if (said !== null || !("answer" in answered)) return { why: said ?? "" };
  if (query.kind !== "app-series" || query.fn !== "bucket_rate") return { why: READS };
  const json = answered.answer.json;
  // What leaves buckets out: their others would read too low, so nothing is drawn.
  const refused = Array.isArray(at(json, "refused")) ? (at(json, "refused") as unknown[]) : [];
  if (refused.length > 0) {
    const why = String(at(refused[0], "why") ?? "no reason given");
    const which = refused.length === 1 ? "A stream of this answer was refused" : `${refused.length} streams of this answer were refused, the first because`;
    return { why: `${which}: ${why}. A heatmap without ${refused.length === 1 ? "it" : "them"} would draw its other buckets too low, ${LEFT_OUT}` };
  }
  if (at(json, "truncated") === true) return { why: `The answer was cut short: a heatmap of part of it would draw its buckets too low, ${LEFT_OUT}` };
  if (query.topk !== undefined) return { why: `This answer keeps the ${String(query.topk)} busiest buckets at each step (topk): a heatmap of part of it would draw the others too low, ${LEFT_OUT}` };
  const read = linesOf(answered.answer, null);
  if ("why" in read) return { why: read.why };
  // What the server no longer keeps is said, never drawn as no observations.
  const kept = read.notes.map((n) => `${n[0].toUpperCase()}${n.slice(1)}.`);
  if (read.lines.length === 0) return { why: kept.length > 0 ? `${kept.join(" ")} No bucket of this range is held.` : EMPTY };
  // One group: the series' labels less their bound. Two streams of one bound are two groups.
  const groups = new Map<string, Map<number, Line[]>>();
  for (const line of read.lines) {
    const le = leOf(line.labels);
    if (le === null) return { why: `A series of this answer has no bucket bound, le: ${READS}.` };
    const rest = Object.entries(line.labels)
      .filter(([k]) => k !== "le")
      .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
    const key = JSON.stringify(rest);
    const group = groups.get(key) ?? new Map<number, Line[]>();
    group.set(le, [...(group.get(le) ?? []), line]);
    groups.set(key, group);
  }
  const count = [...groups.values()].reduce((n, g) => n + Math.max(...[...g.values()].map((l) => l.length)), 0);
  if (count > 1) return { why: `This answer has ${count} groups: a heatmap draws one. Pick one with where, or ask without by.` };
  const [group] = groups.values();
  const bounds = [...group.keys()].sort((a, b) => a - b);
  // Rows the server no longer holds are not drawn.
  const held = u64(at(json, "available_from"));
  const buckets: Bucket[] = bounds.map((le, i) => {
    const line = group.get(le)![0];
    const values = held === null ? line.values : line.values.map((v, j) => (line.times[j] < held ? null : v));
    return { le, label: rangeOf(i === 0 ? null : bounds[i - 1], le, unit), line: { ...line, values } };
  });
  const times = buckets[0].line.times;
  let top = 0;
  let present = 0;
  let missing = 0;
  for (const b of buckets)
    for (const v of b.line.values) {
      if (v === null) missing += 1;
      else {
        present += 1;
        top = Math.max(top, v);
      }
    }
  if (present === 0) {
    // Values the server sent, all before what it keeps: retention is why.
    if ([...group.values()].some((ls) => ls.some((l) => l.values.some((v) => v !== null)))) return { why: `${kept.join(" ")} No cell of this range is held.` };
    // Buckets sent with no rate at any step: a rate needs two samples, which is not a count of none.
    return { why: `${[...kept, ""].join(" ")}The answer has ${plural(buckets.length, "bucket", "buckets")} and no rate at any step: a rate needs two samples of a bucket in its window, and this range holds fewer. That is not a count of no observations.` };
  }
  const notes = [...read.notes];
  if (missing > 0) notes.push(`${plural(missing, "cell has", "cells have")} no value`);
  return { buckets, times, width: buckets[0].line.width, top, missing, notes };
}

// ---- Drawing it. ----

/** The plot's place on its canvas: the buckets' labels at its left, the times under it. */
const PAD = { right: 8, top: 4, bottom: 20 } as const;
/** About how wide a label's character is, at 11 px. */
const CHAR_PX = 6.2;

function Heatmap({ snapshot, options: given, drew }: RenderProps) {
  const o = given as HeatmapOptions;
  const heat = useMemo(() => readHeat(snapshot, o.unit), [snapshot, o.unit]);
  const said = "why" in heat ? [heat.why] : heat.notes;
  const values = "why" in heat ? 0 : heat.buckets.length * heat.times.length - heat.missing;
  const saying = JSON.stringify(said);
  useEffect(() => drew({ values, said: JSON.parse(saying) as string[] }), [values, saying, drew]);
  if ("why" in heat)
    return (
      <div className="heat-said">
        <p className="panel-said">{heat.why}</p>
      </div>
    );
  return <Drawn snapshot={snapshot} heat={heat} />;
}

function Drawn({ snapshot, heat }: { snapshot: Snapshot; heat: Heat }) {
  const frame = useContext(FrameContext);
  const { from, to, v } = snapshot;
  const { buckets, times, top } = heat;
  // One interval of a step serves the cells' edges, the pointer and the readout: the board's, a
  // step's time to the next (dash/lines.ts's valueAt). Each cell begins at its step's time.
  const width = heat.width > 0n ? heat.width : 1_000_000_000n;
  const stepS = Number(width) / 1e9;
  const seconds = (t: bigint) => Number(t - from) / 1e9;
  const [low, high] = [seconds(times[0]), seconds(times[times.length - 1]) + stepS];
  const labels = useMemo(() => buckets.map((b) => b.label), [buckets]);
  const left = Math.ceil(Math.max(...labels.map((l) => l.length)) * CHAR_PX) + 10;

  const [plotBox, box] = useBox();
  const geometry = box && { left, top: PAD.top, right: Math.max(left + 1, box.width - PAD.right), bottom: Math.max(PAD.top + 1, box.height - PAD.bottom) };
  const xOf = (t: bigint) => (geometry ? geometry.left + ((seconds(t) - low) / (high - low)) * (geometry.right - geometry.left) : 0);

  const option = useMemo<EChartsOption | null>(() => {
    if (!box || !geometry) return null;
    const ticks = timeTicks(from, to, geometry.right - geometry.left).filter((t) => xOf(t) >= geometry.left + 14 && xOf(t) <= geometry.right - 14);
    // Each cell is stroked in its own colour too: at a fractional width, two cells' soft edges would
    // otherwise let the panel show through between them, a seam of a colour no rate has.
    const data: { value: [number, number, number | string]; itemStyle?: { borderColor: string } }[] = [];
    buckets.forEach((b, j) => b.line.values.forEach((value, i) => data.push(value === null ? { value: [i, j, "-"] } : { value: [i, j, value], itemStyle: { borderColor: ramp(top > 0 ? value / top : 0) } })));
    const graphic: unknown[] = [];
    if (v >= from && v <= to) graphic.push({ id: "v", type: "rect", silent: true, z: 10, shape: { x: Math.round(xOf(v)), y: geometry.top, width: 1, height: geometry.bottom - geometry.top }, style: { fill: V_LINE } });
    return {
      // The canvas is clear: where a cell has no value, the panel's own face shows.
      backgroundColor: "transparent",
      grid: { left: geometry.left, right: PAD.right, top: geometry.top, bottom: PAD.bottom, outerBoundsMode: "none" },
      // The first axes read time and are what the pointer is read on; the second place the cells.
      xAxis: [
        {
          type: "value",
          min: low,
          max: high,
          axisLine: { lineStyle: { color: SURFACE.rule } },
          axisTick: { customValues: ticks.map(seconds), lineStyle: { color: SURFACE.rule } },
          axisLabel: { customValues: ticks.map(seconds), color: SURFACE.ink3, fontSize: 11, formatter: (s: number) => tickLabel(from + BigInt(Math.round(s * 1e9)), ticks) },
          splitLine: { show: false },
        },
        { type: "category", data: times.map((_, i) => i), show: false, boundaryGap: true },
      ],
      yAxis: [
        { type: "value", show: false, min: 0, max: 1 },
        {
          type: "category",
          data: labels,
          boundaryGap: true,
          axisLine: { show: false },
          axisTick: { show: false },
          splitLine: { show: false },
          position: "left",
          axisLabel: { color: SURFACE.ink3, fontSize: 11, margin: 6 },
        },
      ],
      // Linear from 0 to the largest cell; a cell with no value is not drawn.
      visualMap: { type: "continuous", show: false, seriesIndex: 0, dimension: 2, min: 0, max: top > 0 ? top : 1, inRange: { color: [...HEAT_RAMP] } },
      series: [{ type: "heatmap", xAxisIndex: 1, yAxisIndex: 1, data, silent: true, progressive: 0, emphasis: { disabled: true }, itemStyle: { borderWidth: 1 } }],
      graphic,
    };
  }, [box?.width, box?.height, buckets, labels, times, from, to, v, top, low, high]); // eslint-disable-line react-hooks/exhaustive-deps

  // The pointer is read as the cell it is over: the nearest cell's middle, then that cell's step.
  const half = width / 2n;
  const steps = useMemo(() => ({ from, times: times.map((t) => t + half) }), [from, times, half]);
  const chartRef = useChart(option ?? {}, {
    group: BOARD_GROUP,
    steps,
    band: geometry ? { top: geometry.top, bottom: geometry.bottom } : undefined,
    onHover: (t) => setCrosshair(t === null ? null : t - half),
    // Of the board, project version, revision and time this chart drew.
    onClick: (t) => {
      const f = frame && drawnFrame(frame, snapshot);
      if (f) moveV(f, t - half);
    },
    // From the first cell's beginning to the last one's end, inside the range.
    onBrush: (a, b) => {
      const f = frame && drawnFrame(frame, snapshot);
      if (f) zoomTo(f, a - half, b + half > to ? to : b + half, "drag");
    },
  });
  const crosshair = useCrosshair();
  const hovered = crosshair !== null && crosshair >= from && crosshair <= to ? crosshair : null;

  // V's column: the cell that holds V, the step at or before it; the last holds the range's end.
  const column = (() => {
    let i = -1;
    for (let j = 0; j < times.length && times[j] <= v; j++) i = j;
    if (i < 0) return null;
    return v < times[i] + width || (i === times.length - 1 && v <= to) ? i : null;
  })();
  // Each bucket of V's column in words, with its cell's colour.
  const said = buckets.map((b) => {
    const x = column === null ? undefined : b.line.values[column];
    return { name: b.label, value: typeof x === "number" ? rateOf(x) : x === null ? "no value" : "not at V", colour: typeof x === "number" ? ramp(top > 0 ? x / top : 0) : null };
  });

  return (
    <figure className="chart heatmap" data-plot={geometry ? `${geometry.left},${geometry.top},${geometry.right},${geometry.bottom}` : undefined} data-steps={times.length} data-buckets={buckets.length} data-labels={JSON.stringify(labels)} data-top={String(top)}>
      <div className="heat-plot" ref={plotBox} role="img" aria-label={`${snapshot.panel.title || snapshot.panel.id}: ${buckets.length} buckets over ${times.length} steps, from 0 to ${rateOf(top)}`}>
        <div className="chart-canvas" ref={chartRef} aria-hidden="true" />
        {hovered !== null && geometry && <div className="crosshair" style={{ left: Math.round(xOf(hovered)), top: geometry.top, height: geometry.bottom - geometry.top }} />}
      </div>
      <div className="heat-foot">
        <p className="heat-at">{column === null ? "V is outside the times this answer has" : `At V, ${clock(times[column])}`}</p>
        {heat.notes.length > 0 && (
          <ul className="notes">
            {heat.notes.map((n) => (
              <li key={n}>{n}</li>
            ))}
          </ul>
        )}
        <p className="heat-scale">
          <span className="heat-end">0</span>
          <span className="heat-ramp" aria-hidden="true" style={{ backgroundImage: `linear-gradient(to right, ${HEAT_RAMP.join(", ")})` }} />
          <span className="sr-only"> to </span>
          <span className="heat-end">{rateOf(top)}</span> <span className="heat-what">observations a second</span>
        </p>
      </div>
      {/* Each entry as wide as the longest name and value: a bucket's range is never cut. */}
      <ol className="heat-readout" aria-label="V's column: each bucket with its observations a second" style={{ gridTemplateColumns: `repeat(auto-fill, minmax(min(100%, ${Math.max(...said.map((s) => s.name.length)) + Math.max(...said.map((s) => s.value.length)) + 3}ch), 1fr))` }}>
        {said.map((s) => (
          <li key={s.name}>
            <span className={`heat-swatch${s.colour === null ? " none" : ""}`} aria-hidden="true" style={s.colour === null ? undefined : { backgroundColor: s.colour }} />
            <span className="name">{s.name}</span> <span className="value">{s.value}</span>
          </li>
        ))}
      </ol>
    </figure>
  );
}

/** The ramp's colour at a share of its length, in a straight line between its stops, as the chart's own. */
function ramp(share: number): string {
  const s = Math.min(1, Math.max(0, share)) * (HEAT_RAMP.length - 1);
  const i = Math.min(HEAT_RAMP.length - 2, Math.floor(s));
  const f = s - i;
  const rgb = (hex: string) => [1, 3, 5].map((k) => parseInt(hex.slice(k, k + 2), 16));
  const [a, b] = [rgb(HEAT_RAMP[i]), rgb(HEAT_RAMP[i + 1])];
  return `#${a.map((x, k) => Math.round(x + (b[k] - x) * f).toString(16).padStart(2, "0")).join("")}`;
}

/** The side editor's form: the unit the buckets' bounds are in. */
function HeatmapForm({ panel, onPanel }: OptionsProps) {
  const raw = (isObject(panel.options) ? panel.options : {}) as Record<string, unknown>;
  return <TextField label="Unit" at="/options/unit" value={raw.unit} onSet={onPanel} help="The unit of the buckets' bounds: s or ms for a duration." suggest={["s", "ms", "bytes"]} />;
}

const schema = SCHEMAS["infrensic.dashboard/1"].panels.heatmap;

export const heatmap: PanelType = {
  name: "heatmap",
  schema: { title: schema.title, description: schema.description },
  reads: ["app-series"],
  options,
  overTime: () => true,
  needsParts: false,
  starter: () => ({ queries: [{ id: "a", kind: "app-series", name: "", fn: "bucket_rate" }], w: 12, h: 6 }),
  Render: Heatmap,
  Options: HeatmapForm,
};
