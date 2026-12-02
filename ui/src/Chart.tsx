// A time chart over the page's range: lines, areas or stacked areas, one unit to a plot.
//
// What it says is what the data supports. A value is read by its time and interval: a resource
// point is a bucket that begins at its time and is drawn at its middle; an app point is an
// instant, which stands for one step. A time with no value is a gap in the line and the words
// "no value", never zero; a series with a gap is drawn as two paths. The headline reads V: where
// V's own bucket or step has nothing, the last reading before it is given with its own time. An
// answer the server refused, cut short or cut at retention says so beside the chart.
//
// Identity is never colour alone: each series has its own dash and marker, up to four are
// labelled where they end, and two or more have a legend. Text is in the ink colours, never a
// series colour. The crosshair is shared by the charts of a view, a drag across a chart sets the
// page's range, and every value is in the table and reachable by keyboard.

import { createContext, useContext, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent, type PointerEvent, type ReactNode } from "react";
import { big } from "./api";
import { DASHES as PALETTE_DASHES, SERIES as PALETTE_SERIES } from "./dash/palette";
import { clock, span, tickLabel, timeTicks } from "./time";
import type { MetricPoint } from "./types";

// The series colours, in their fixed order: the page's one palette (dash/palette.ts), five of them.
export const SERIES = PALETTE_SERIES;
// Each series' own dash, in the same order, as an SVG path takes it: solid, dashed, dotted, dash-dot, short dash.
export const DASHES: (string | undefined)[] = PALETTE_DASHES.map((d) => d?.join(" "));
type Shape = "circle" | "square" | "triangle" | "diamond" | "down";
const SHAPES: Shape[] = ["circle", "square", "triangle", "diamond", "down"];
const MOST_DRAWN = SERIES.length;
const MOST_LABELLED = 4;

export interface Point {
  t: bigint;
  value: number | null;
}

export interface Series {
  key: string;
  label: string;
  points: Point[];
  /** A resource point is a bucket that begins at its time; an app point is an instant. */
  grid: "bucket" | "instant";
  /** The bucket's width, or the instant's step. */
  width: bigint;
  /** Drawn as steps: a limit holds until it changes. */
  steps?: boolean;
}

export interface Rule {
  label: string;
  value: number;
}

/** Something that happened at a time: a kill, a limit changed. */
export interface Mark {
  t: bigint;
  label: string;
}

/** What the server did not answer in full. */
export interface Incomplete {
  refused?: string[];
  truncated?: boolean;
  /** Where the server's data begins: before it, rows are past retention. */
  availableFrom?: bigint | null;
  /** A total built from fewer contributors than expected, in words. */
  missing?: string | null;
}

/** A resource series of the API's buckets. */
export function buckets(points: MetricPoint[] | undefined): Point[] {
  return (points ?? []).map((p) => ({ t: big(p.t), value: p.value }));
}

// ---- The charts of a view share one crosshair, and a drag on any sets the page's range. ----

interface Group {
  at: bigint | null;
  owner: string | null;
  point: (at: bigint | null, owner: string | null) => void;
  zoom: ((from: bigint, to: bigint) => void) | null;
}

const GroupContext = createContext<Group>({ at: null, owner: null, point: () => {}, zoom: null });

export function ChartGroup({ onZoom, children }: { onZoom?: (from: bigint, to: bigint) => void; children: ReactNode }) {
  const [state, setState] = useState<{ at: bigint | null; owner: string | null }>({ at: null, owner: null });
  const value = useMemo<Group>(
    () => ({
      ...state,
      point: (at, owner) => setState((s) => (s.at === at && s.owner === owner ? s : { at, owner })),
      zoom: onZoom ?? null,
    }),
    [state, onZoom],
  );
  return <GroupContext.Provider value={value}>{children}</GroupContext.Provider>;
}

// ---- Reading a series by time and interval. ----

/** The point a series reads at t: the bucket t falls in, or the latest instant less than a step before it. */
export function pointAt(s: Series, t: bigint): Point | null {
  const pts = s.points;
  let lo = 0;
  let hi = pts.length - 1;
  let found = -1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if (pts[mid].t <= t) {
      found = mid;
      lo = mid + 1;
    } else hi = mid - 1;
  }
  if (found < 0) return null;
  const p = pts[found];
  if (s.grid === "instant") return t - p.t < s.width ? p : null;
  const end = p.t + s.width;
  // The last bucket holds its own end: the range's end, where V usually is.
  return t < end || (t === end && found === pts.length - 1) ? p : null;
}

const drawnAt = (s: Series, p: Point) => (s.grid === "bucket" ? p.t + s.width / 2n : p.t);
const pointLabel = (s: Series, p: Point) => (s.grid === "bucket" ? `${clock(p.t)} to ${clock(p.t + s.width)}` : clock(p.t));

/** The headline's reading at V: the value there, else the last before it, with its own time. */
function readingAt(s: Series, v: bigint, format: (v: number) => string): string {
  const here = pointAt(s, v);
  if (here && here.value !== null) return `${format(here.value)} at V`;
  let last: Point | null = null;
  for (let i = s.points.length - 1; i >= 0; i--) {
    const p = s.points[i];
    if (p.value !== null && p.t <= v) {
      last = p;
      break;
    }
  }
  if (!last) return "no value at V";
  const end = s.grid === "bucket" ? last.t + s.width : last.t;
  const own = s.grid === "bucket" ? `from ${clock(last.t)} to ${clock(end)}` : `at ${clock(last.t)}`;
  return `${format(last.value!)} ${own}, ${span(v - end)} before V`;
}

/** Clean ticks from `min` to at least `max`, in steps of 1, 2, 2.5 or 5 of a power of ten. */
function ticks(min: number, max: number): number[] {
  if (max <= min) return [min, min + 1];
  const raw = (max - min) / 4;
  const pow = 10 ** Math.floor(Math.log10(raw));
  const step = [1, 2, 2.5, 5, 10].map((m) => m * pow).find((s) => s >= raw) ?? 10 * pow;
  const out = [];
  for (let v = Math.floor(min / step) * step; v <= max + step * 0.5 + 1e-12; v += step) out.push(Math.round(v / step) * step);
  if (out[out.length - 1] < max) out.push(out[out.length - 1] + step);
  return out;
}

function Marker({ shape, x, y, colour, size = 4 }: { shape: Shape; x: number; y: number; colour: string; size?: number }) {
  const s = size;
  const common = { fill: colour, stroke: "var(--panel)", strokeWidth: 1.5 };
  switch (shape) {
    case "circle":
      return <circle cx={x} cy={y} r={s} {...common} />;
    case "square":
      return <rect x={x - s} y={y - s} width={2 * s} height={2 * s} {...common} />;
    case "triangle":
      return <path d={`M${x},${y - s - 1}L${x + s + 1},${y + s}L${x - s - 1},${y + s}Z`} {...common} />;
    case "down":
      return <path d={`M${x},${y + s + 1}L${x + s + 1},${y - s}L${x - s - 1},${y - s}Z`} {...common} />;
    case "diamond":
      return <path d={`M${x},${y - s - 1}L${x + s + 1},${y}L${x},${y + s + 1}L${x - s - 1},${y}Z`} {...common} />;
    default:
      return <rect x={x - s - 1} y={y - s / 2} width={2 * s + 2} height={s} {...common} />;
  }
}

/** A series' key: its line with its dash, and its marker. */
function Key({ slot, width = 28 }: { slot: number; width?: number }) {
  return (
    <svg width={width} height="12" aria-hidden="true" className="key">
      <line x1="1" y1="6" x2={width - 1} y2="6" stroke={SERIES[slot]} strokeWidth="2" strokeDasharray={DASHES[slot]} strokeLinecap="round" />
      <Marker shape={SHAPES[slot]} x={width / 2} y={6} colour={SERIES[slot]} size={3} />
    </svg>
  );
}

interface Props {
  id: string;
  title: string;
  /** The page's range. */
  from: bigint;
  to: bigint;
  /** V, which the headline reads; the range's end when not given. */
  v?: bigint | null;
  series: Series[];
  form?: "line" | "area" | "stacked";
  format: (v: number) => string;
  /** The unit ticks are round in: a MiB for memory, so they read 0, 100, 200 MiB and not in bytes. */
  unit?: number;
  rules?: Rule[];
  marks?: Mark[];
  /** Said in place of the plot when there is nothing to draw, and under it when some series have nothing. */
  note?: string | null;
  caption?: string | null;
  incomplete?: Incomplete;
  /** A newer question is being answered: the chart is kept, dimmed, until it is. */
  waiting?: boolean;
  height?: number;
}

const PAD_TOP = 14;
const PAD_BOTTOM = 26;
const LABEL_ROOM = 118;

export function Chart({ id, title, from, to, v, series, form = "line", format, unit = 1, rules = [], marks = [], note, caption, incomplete, waiting, height = 190 }: Props) {
  const group = useContext(GroupContext);
  const wrap = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(640);
  const [drag, setDrag] = useState<{ x0: number; x1: number; moved: boolean } | null>(null);
  useLayoutEffect(() => {
    const el = wrap.current;
    if (!el) return;
    const measure = () => setWidth(Math.max(240, Math.round(el.getBoundingClientRect().width)));
    measure();
    const seen = new ResizeObserver(measure);
    seen.observe(el);
    return () => seen.disconnect();
    // Measured again when the plot appears: a chart with nothing to draw has none.
  }, [series.some((s) => s.points.some((p) => p.value !== null))]);

  const atV = v ?? to;
  // Past five, the five largest are drawn, in their own order; the rest are listed beside the chart.
  // The limit is the drawing's alone: the rows, the tooltip, its total and the table hold every
  // series with a value, the drawn first, and say which are not drawn.
  const { drawn, rest, all } = useMemo(() => {
    const some = series.filter((s) => s.points.some((p) => p.value !== null));
    if (some.length <= MOST_DRAWN) return { drawn: some, rest: [] as Series[], all: some };
    const size = (s: Series) => s.points.reduce((a, p) => a + Math.abs(p.value ?? 0), 0);
    const largest = new Set([...some].sort((a, b) => size(b) - size(a)).slice(0, MOST_DRAWN));
    const drawn = some.filter((s) => largest.has(s));
    const rest = some.filter((s) => !largest.has(s));
    return { drawn, rest, all: [...drawn, ...rest] };
  }, [series]);
  const named = (s: Series) => (rest.includes(s) ? `${s.label}, not drawn` : s.label);
  // One series is named by the title; two to four are also labelled where they end.
  const labelled = drawn.length >= 2 && drawn.length <= MOST_LABELLED;
  const span_ns = Number(to - from);

  // Every time a value is drawn at, with its label: the rows of the table and where the crosshair stops.
  const rows = useMemo(() => {
    const at = new Map<bigint, string>();
    for (const s of all) {
      for (const p of s.points) {
        const t = drawnAt(s, p);
        if (t < from || t > to) continue;
        if (!at.has(t) || s.grid === "bucket") at.set(t, pointLabel(s, p));
      }
    }
    return [...at.entries()].sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0)).map(([t, label]) => ({ t, label }));
  }, [all, from, to]);

  // Stacked: each layer's top, where it and every layer under it have a value.
  const stack = useMemo(() => {
    if (form !== "stacked" || drawn.length === 0) return null;
    const base = drawn[0].points.map((p) => p.t);
    let under: (number | null)[] = base.map(() => 0);
    return drawn.map((s) => {
      const top = base.map((t, i) => {
        const own = pointAt(s, t)?.value ?? null;
        return own === null || under[i] === null ? null : under[i]! + own;
      });
      const layer = { base, under, top };
      under = top;
      return layer;
    });
  }, [form, drawn]);

  const values = stack ? stack.flatMap((l) => l.top.filter((x): x is number => x !== null)) : drawn.flatMap((s) => s.points.flatMap((p) => (p.value === null ? [] : [p.value])));
  const top = Math.max(0, ...values, ...rules.map((r) => r.value));
  const bottom = Math.min(0, ...values);
  const yTicks = ticks(bottom / unit, (top * 1.06) / unit).map((t) => t * unit);
  const yMin = yTicks[0];
  const yMax = yTicks[yTicks.length - 1] || 1;
  const longest = Math.max(...yTicks.map((t) => format(t).length));
  const left = Math.max(40, Math.round(longest * 6.6 + 12));
  const right = labelled ? LABEL_ROOM : 14;
  const plotW = Math.max(40, width - left - right);
  const x = (t: bigint) => left + (Number(t - from) / span_ns) * plotW;
  const y = (value: number) => PAD_TOP + (1 - (value - yMin) / (yMax - yMin)) * (height - PAD_TOP - PAD_BOTTOM);
  const timeAt = (px: number) => from + BigInt(Math.round(((Math.min(Math.max(px, left), left + plotW) - left) / plotW) * span_ns));

  const nearest = (t: bigint) => {
    let best = -1;
    let gap = Infinity;
    rows.forEach((r, i) => {
      const d = Math.abs(Number(r.t - t));
      if (d < gap) {
        gap = d;
        best = i;
      }
    });
    return best;
  };

  // The marks, drawn once for a range, size and set of series.
  const plotted = useMemo(() => {
    const out: ReactNode[] = [];
    drawn.forEach((s, slot) => {
      const colour = SERIES[slot];
      const parts: ReactNode[] = [];
      if (stack) {
        const { base, under, top } = stack[slot];
        let run: number[] = [];
        const runs: number[][] = [];
        base.forEach((_, i) => {
          if (top[i] === null) {
            if (run.length) runs.push(run);
            run = [];
          } else run.push(i);
        });
        if (run.length) runs.push(run);
        const at = (i: number) => x(base[i] + (s.grid === "bucket" ? s.width / 2n : 0n));
        runs.forEach((r, n) => {
          const upper = r.map((i) => `${at(i).toFixed(1)},${y(top[i]!).toFixed(1)}`);
          const lower = [...r].reverse().map((i) => `${at(i).toFixed(1)},${y(under[i]!).toFixed(1)}`);
          parts.push(<path key={`a${n}`} className="area" d={`M${upper.join("L")}L${lower.join("L")}Z`} fill={colour} fillOpacity={0.42} />);
          if (r.length > 1) parts.push(<path key={`l${n}`} className="line" d={`M${upper.join("L")}`} fill="none" stroke={colour} strokeWidth={2} strokeDasharray={DASHES[slot]} strokeLinejoin="round" strokeLinecap="round" />);
        });
      } else {
        const runs: Point[][] = [];
        let run: Point[] = [];
        for (const p of s.points) {
          if (p.value === null) {
            if (run.length) runs.push(run);
            run = [];
          } else run.push(p);
        }
        if (run.length) runs.push(run);
        runs.forEach((r, n) => {
          if (r.length === 1 && !s.steps) {
            parts.push(<circle key={`p${n}`} className="lone" cx={x(drawnAt(s, r[0]))} cy={y(r[0].value!)} r={3} fill={colour} />);
            return;
          }
          let d: string;
          if (s.steps) {
            const end = (p: Point, i: number) => (s.grid === "bucket" ? p.t + s.width : r[i + 1]?.t ?? p.t + s.width);
            d = r.map((p, i) => `${i === 0 ? "M" : "V"}${i === 0 ? `${x(p.t).toFixed(1)},` : ""}${y(p.value!).toFixed(1)}H${x(end(p, i)).toFixed(1)}`).join("");
          } else d = r.map((p, i) => `${i === 0 ? "M" : "L"}${x(drawnAt(s, p)).toFixed(1)},${y(p.value!).toFixed(1)}`).join("");
          if (form === "area" && !s.steps) {
            const first = x(drawnAt(s, r[0])).toFixed(1);
            const last = x(drawnAt(s, r[r.length - 1])).toFixed(1);
            parts.push(<path key={`a${n}`} className="area" d={`${d}L${last},${y(Math.max(0, yMin)).toFixed(1)}L${first},${y(Math.max(0, yMin)).toFixed(1)}Z`} fill={colour} fillOpacity={0.1} />);
          }
          parts.push(<path key={`l${n}`} className="line" d={d} fill="none" stroke={colour} strokeWidth={2} strokeDasharray={DASHES[slot]} strokeLinejoin="round" strokeLinecap="round" />);
        });
      }
      out.push(
        <g key={s.key} data-series={s.key}>
          {parts}
        </g>,
      );
    });
    return out;
    // x and y follow from these.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [drawn, stack, from, to, width, height, yMin, yMax, left, right, form]);

  // Where each series ends, and its label there, moved apart where they would touch, with a leader.
  const ends = useMemo(() => {
    if (!labelled) return [];
    const list = drawn.flatMap((s, slot) => {
      if (stack) {
        const { base, top } = stack[slot];
        const i = top.map((v, n) => (v === null ? -1 : n)).filter((n) => n >= 0).pop();
        return i === undefined ? [] : [{ s, slot, ex: x(base[i] + (s.grid === "bucket" ? s.width / 2n : 0n)), ey: y(top[i]!) }];
      }
      const last = [...s.points].reverse().find((p) => p.value !== null);
      return last ? [{ s, slot, ex: x(s.steps && s.grid === "bucket" ? last.t + s.width : drawnAt(s, last)), ey: y(last.value!) }] : [];
    });
    list.sort((a, b) => a.ey - b.ey);
    const placed = list.map((e) => ({ ...e, ly: e.ey }));
    for (let i = 1; i < placed.length; i++) placed[i].ly = Math.max(placed[i].ly, placed[i - 1].ly + 15);
    const over = placed.length ? placed[placed.length - 1].ly - (height - PAD_BOTTOM) : 0;
    if (over > 0) placed.forEach((p) => (p.ly -= over));
    return placed;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [labelled, drawn, stack, from, to, width, height, yMin, yMax, left]);

  const notes: string[] = [];
  for (const why of incomplete?.refused ?? []) notes.push(`The server refused part of this question: ${why.replace(/\.$/, "")}.`);
  if (incomplete?.truncated) notes.push("The server cut this answer short: what is drawn is not all of it.");
  const retained = incomplete?.availableFrom ?? null;
  if (retained !== null && retained > from) notes.push(`Before ${clock(retained)} is past the server's retention: nothing is kept that far back.`);
  if (incomplete?.missing) notes.push(incomplete.missing);
  const notesShown = notes.length > 0 && (
    <ul className="chart-notes" aria-label={`${title}: what the answer lacks`}>
      {notes.map((n) => (
        <li key={n}>
          <span className="flag" aria-hidden="true">!</span> {n}
        </li>
      ))}
    </ul>
  );

  const figure = (body: ReactNode) => (
    <figure className={`chart${waiting ? " waiting" : ""}`} data-chart={id} data-from={String(from)} data-to={String(to)} aria-busy={waiting || undefined}>
      <figcaption>{title}</figcaption>
      {body}
    </figure>
  );

  if (drawn.length === 0) {
    return figure(
      <>
        {notesShown}
        <p className="chart-note" data-testid={`${id}-note`}>
          {note ?? "No values in this range."}
        </p>
      </>,
    );
  }

  const shownAt = group.at !== null && group.at >= from && group.at <= to ? group.at : null;
  const mine = group.owner === id && shownAt !== null;
  const row = mine ? rows.find((r) => r.t === shownAt) ?? { t: shownAt!, label: clock(shownAt!) } : null;
  const read = (s: Series, t: bigint) => {
    const p = pointAt(s, t);
    return p === null || p.value === null ? null : p.value;
  };
  const readingText = (t: bigint, label: string) => `${label}: ${all.map((s) => `${named(s)} ${read(s, t) === null ? "no value" : format(read(s, t)!)}`).join(", ")}`;
  // Of every series with a value, drawn or not.
  const total = (t: bigint) => {
    const vals = all.map((s) => read(s, t));
    const missing = all.filter((_, i) => vals[i] === null).map(named);
    if (missing.length > 0) return `Total not known: ${missing.join(" and ")} ${missing.length === 1 ? "has" : "have"} no value`;
    const sum = format(vals.reduce<number>((a, b) => a + b!, 0));
    return rest.length === 0 ? `Total ${sum}` : `Total ${sum}, including ${rest.length} series not drawn`;
  };

  const xTicks = timeTicks(from, to, plotW);
  const pointer = (e: PointerEvent<SVGSVGElement>) => {
    const box = e.currentTarget.getBoundingClientRect();
    return ((e.clientX - box.left) / box.width) * width;
  };
  const onMove = (e: PointerEvent<SVGSVGElement>) => {
    const px = pointer(e);
    if (drag) setDrag({ ...drag, x1: px, moved: drag.moved || Math.abs(px - drag.x0) >= 5 });
    const i = nearest(timeAt(px));
    if (i >= 0) group.point(rows[i].t, id);
  };
  const keyed = (e: KeyboardEvent<SVGSVGElement>) => {
    const here = row ? rows.findIndex((r) => r.t === row.t) : nearest(atV);
    const go = (i: number) => {
      e.preventDefault();
      group.point(rows[Math.max(0, Math.min(rows.length - 1, i))].t, id);
    };
    if (e.key === "ArrowLeft") go(here - 1);
    else if (e.key === "ArrowRight") go(here + 1);
    else if (e.key === "Home") go(0);
    else if (e.key === "End") go(rows.length - 1);
    else if (e.key === "PageUp") go(here - 10);
    else if (e.key === "PageDown") go(here + 10);
    else if (e.key === "Escape" && mine) {
      e.stopPropagation();
      group.point(null, null);
    }
  };
  const tipLeft = row ? x(row.t) : 0;
  const index = row ? rows.findIndex((r) => r.t === row.t) : nearest(atV);

  return figure(
    <>
      {drawn.length >= 2 && (
        <ul className="legend" aria-label={`${title}: series`}>
          {drawn.map((s, slot) => (
            <li key={s.key}>
              <Key slot={slot} />
              {s.label}
            </li>
          ))}
        </ul>
      )}
      <p className="latest" data-testid={`${id}-latest`}>
        {drawn.map((s) => `${drawn.length >= 2 ? `${s.label} ` : ""}${readingAt(s, atV, format)}`).join("; ")}
      </p>
      {notesShown}
      <div className="plot" ref={wrap}>
        <svg
          width={width}
          height={height}
          viewBox={`0 0 ${width} ${height}`}
          role="slider"
          aria-label={`${title}: each value by time. Arrow keys move along the range; Escape closes the reading.`}
          aria-valuemin={0}
          aria-valuemax={Math.max(0, rows.length - 1)}
          aria-valuenow={Math.max(0, index)}
          aria-valuetext={index >= 0 ? readingText(rows[index].t, rows[index].label) : "no values"}
          tabIndex={0}
          onPointerMove={onMove}
          onPointerDown={(e) => {
            if (e.button !== 0 || !group.zoom) return;
            e.currentTarget.setPointerCapture(e.pointerId);
            const px = pointer(e);
            setDrag({ x0: px, x1: px, moved: false });
          }}
          onPointerUp={(e) => {
            if (drag?.moved && group.zoom) {
              const [a, b] = [timeAt(drag.x0), timeAt(pointer(e))];
              group.zoom(a < b ? a : b, a < b ? b : a);
            }
            setDrag(null);
          }}
          onPointerCancel={() => setDrag(null)}
          onPointerLeave={() => !drag && group.owner === id && group.point(null, null)}
          onFocus={() => {
            const i = row ? -1 : nearest(atV);
            if (i >= 0) group.point(rows[i].t, id);
          }}
          onBlur={() => group.owner === id && group.point(null, null)}
          onKeyDown={keyed}
        >
          <defs>
            <pattern id={`${id}-hatch`} width="6" height="6" patternUnits="userSpaceOnUse" patternTransform="rotate(45)">
              <line x1="0" y1="0" x2="0" y2="6" className="hatch" />
            </pattern>
          </defs>
          <rect className="plot-area" x={left} y={PAD_TOP} width={plotW} height={height - PAD_TOP - PAD_BOTTOM} />
          {yTicks.map((t) => (
            <g key={t}>
              <line className="grid" x1={left} x2={left + plotW} y1={y(t)} y2={y(t)} />
              <text className="tick" x={left - 6} y={y(t) + 4} textAnchor="end">
                {format(t)}
              </text>
            </g>
          ))}
          {xTicks.map((t) => (
            <text key={String(t)} className="tick" x={x(t)} y={height - 8} textAnchor={x(t) < left + 24 ? "start" : x(t) > left + plotW - 24 ? "end" : "middle"}>
              {tickLabel(t, xTicks)}
            </text>
          ))}
          {retained !== null && retained > from && (
            <g>
              <rect className="retention" x={left} y={PAD_TOP} width={x(retained < to ? retained : to) - left} height={height - PAD_TOP - PAD_BOTTOM} fill={`url(#${id}-hatch)`} />
              <text className="tick" x={left + 4} y={PAD_TOP + 12}>
                past retention
              </text>
            </g>
          )}
          {rules.map((r) => (
            <g key={r.label}>
              <line className="rule" x1={left} x2={left + plotW} y1={y(r.value)} y2={y(r.value)} />
              <text className="rule-label" x={left + plotW - 4} y={y(r.value) - 5} textAnchor="end">{`${r.label} ${format(r.value)}`}</text>
            </g>
          ))}
          {plotted}
          {marks
            .filter((m) => m.t >= from && m.t <= to)
            .map((m) => (
              <g key={`${m.t}${m.label}`} className="event">
                <title>{`${m.label}, ${clock(m.t)}`}</title>
                <line x1={x(m.t)} x2={x(m.t)} y1={height - PAD_BOTTOM - 8} y2={height - PAD_BOTTOM} />
              </g>
            ))}
          {atV >= from && atV <= to && (
            <g className="v-mark">
              <line x1={x(atV)} x2={x(atV)} y1={PAD_TOP - 4} y2={height - PAD_BOTTOM} />
              <text x={x(atV)} y={PAD_TOP - 5} textAnchor={x(atV) > left + plotW - 10 ? "end" : "middle"}>
                V
              </text>
            </g>
          )}
          {ends.map((e) => (
            <g key={e.s.key} className="end-label">
              <title>{e.s.label}</title>
              {Math.abs(e.ly - e.ey) > 3 && <line className="leader" x1={e.ex + 2} y1={e.ey} x2={left + plotW + 8} y2={e.ly} />}
              <Marker shape={SHAPES[e.slot]} x={left + plotW + 14} y={e.ly} colour={SERIES[e.slot]} />
              <text x={left + plotW + 24} y={e.ly + 4}>
                {e.s.label.length > 15 ? `${e.s.label.slice(0, 14)}…` : e.s.label}
              </text>
            </g>
          ))}
          {shownAt !== null && (
            <g>
              <line className="crosshair" data-t={String(shownAt)} x1={x(shownAt)} x2={x(shownAt)} y1={PAD_TOP} y2={height - PAD_BOTTOM} />
              {drawn.map((s, slot) => {
                const p = pointAt(s, shownAt);
                if (!p || p.value === null) return null;
                const value = stack ? stack[slot].top[stack[slot].base.indexOf(p.t)] : p.value;
                return value === null || value === undefined ? null : <Marker key={s.key} shape={SHAPES[slot]} x={x(drawnAt(s, p))} y={y(value)} colour={SERIES[slot]} />;
              })}
            </g>
          )}
          {drag?.moved && <rect className="selection" x={Math.min(drag.x0, drag.x1)} y={PAD_TOP} width={Math.abs(drag.x1 - drag.x0)} height={height - PAD_TOP - PAD_BOTTOM} />}
        </svg>
        {row && (
          <div className={`tooltip${tipLeft > width * 0.6 ? " to-left" : ""}`} style={{ left: `${tipLeft}px` }} aria-hidden="true">
            <div className="tooltip-time">{row.label}</div>
            {all.map((s, slot) => {
              const value = read(s, row.t);
              return (
                <div key={s.key} className={`tooltip-row${slot < drawn.length ? "" : " not-drawn"}`}>
                  {slot < drawn.length ? <Key slot={slot} width={18} /> : <span className="key-none" />}
                  <strong>{value === null ? "no value" : format(value)}</strong> <span>{named(s)}</span>
                </div>
              );
            })}
            {stack && <div className="tooltip-total">{total(row.t)}</div>}
          </div>
        )}
      </div>
      {(note || caption) && <p className="chart-caption">{[caption, note].filter(Boolean).join(" ")}</p>}
      {rest.length > 0 && (
        <table className="chart-rest">
          <caption>Not drawn: the {rest.length === 1 ? "smallest" : `${rest.length} smallest`}</caption>
          <tbody>
            {rest.map((s) => (
              <tr key={s.key}>
                <th scope="row">{s.label}</th>
                <td className="num">{readingAt(s, atV, format)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      <Table columns={all} named={named} rows={rows} read={read} format={format} title={title} />
    </>,
  );
}

/** Every value of every series, row by row: runs of three or more rows with nothing at all are one row. */
function Table({ columns, named, rows, read, format, title }: { columns: Series[]; named: (s: Series) => string; rows: { t: bigint; label: string }[]; read: (s: Series, t: bigint) => number | null; format: (v: number) => string; title: string }) {
  const [open, setOpen] = useState(false);
  const body: ReactNode[] = [];
  if (open) {
    const cells = rows.map((r) => columns.map((s) => read(s, r.t)));
    for (let i = 0; i < rows.length; ) {
      const empty = (n: number) => n < rows.length && cells[n].every((c) => c === null);
      let j = i;
      while (empty(j)) j++;
      if (j - i >= 3) {
        body.push(
          <tr key={String(rows[i].t)} className="absent">
            <th scope="row">{`${rows[i].label.split(" to ")[0]} to ${rows[j - 1].label.split(" to ").pop()}`}</th>
            <td colSpan={columns.length}>no value in any</td>
          </tr>,
        );
        i = j;
        continue;
      }
      body.push(
        <tr key={String(rows[i].t)} className={empty(i) ? "absent" : undefined}>
          <th scope="row">{rows[i].label}</th>
          {cells[i].map((c, n) => (
            <td key={columns[n].key} className="num">
              {c === null ? "no value" : format(c)}
            </td>
          ))}
        </tr>,
      );
      i++;
    }
  }
  return (
    <details className="chart-table" onToggle={(e) => setOpen(e.currentTarget.open)}>
      <summary>Show as a table</summary>
      {open && (
        <table>
          <caption className="sr-only">{title}, every value by time</caption>
          <thead>
            <tr>
              <th scope="col">Time</th>
              {columns.map((s) => (
                <th key={s.key} scope="col" className="num">
                  {named(s)}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>{body}</tbody>
        </table>
      )}
    </details>
  );
}
