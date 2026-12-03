// Tide's band, under the top bar: the hosts' busy CPU over the range as an area, V as a cursor a
// click moves, a drag that zooms the range, and under it the K rail: "as known by".
//
// Busy CPU is added up across the hosts that reported at each time. Where fewer than all of
// them did, the total is short, and the band says so with a hatched strip and in words.
//
// The figure is of the scope's hosts: under a project, its hosts, and it says so. A
// project that names no host has no CPU to show: the band keeps its ruler and its K rail, and
// says why. Answers of another project or version are said, and not drawn.

import { useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent, type PointerEvent } from "react";
import { heldOf } from "../ask";
import { pointAt, type Series } from "../Chart";
import { across, notOurs, ofHosts, one, sameHosts, type Across } from "../hosts";
import { projectOf, type ExploreFrame } from "../scope";
import { moveV, setK, stepV, zoomIn, zoomOut, zoomTo, follow, type Frame } from "../state";
import { clock, fromInput, showTime, tickLabel, timeTicks, toInput } from "../time";
import type { HostMetricsAnswer } from "../types";

const HEIGHT = 48;

interface Busy {
  /** The total over the hosts that reported, per bucket; null where none did. */
  total: Series;
  /** How many hosts reported, per bucket of `total`. */
  reporting: number[];
  hosts: number;
  busy: Across;
  /** Each host's cores, bucket by bucket: the whole of a total is its own hosts' in its own bucket. */
  cpus: Across | null;
  /** The most cores at any time, for the scale. */
  most: number | null;
}

function busyOf(answers: HostMetricsAnswer[]): Busy | null {
  const busy = across(answers, (a) => one(a, "cpu_busy_cores"), "sum", "busy CPU");
  if (!busy) return null;
  const cpus = across(answers, (a) => one(a, "cpus"), "sum", "CPUs");
  const known = (cpus?.series.points ?? []).map((p) => p.value).filter((v): v is number => v !== null);
  return { total: busy.series, reporting: busy.reporting, hosts: answers.length, busy, cpus, most: known.length ? Math.max(...known) : null };
}

const cores = (v: number) => (v >= 10 ? v.toFixed(0) : v >= 1 ? v.toFixed(1) : v.toFixed(2));

interface Props {
  frame: ExploreFrame;
  answers: HostMetricsAnswer[] | null;
  /** The frame the answers were asked by: their figure is read at its V, and said to be when it is not the page's. */
  answersOf?: Frame | null;
  problem: string | null;
  /** The end of the published log, as last asked: how far K reaches. */
  end: bigint;
  /** V and K of the map on screen. */
  shown: { at: bigint; k: bigint } | null;
  /** A newer V or K is being answered. */
  loading: boolean;
  /** The two times "what changed" compares, when it has been asked. */
  interval?: { from: bigint; to: bigint } | null;
  /** How many hosts the scope has at the snapshot shown: none is said, never read for ever. Null while not known. */
  hosts?: number | null;
}

export function Band({ frame, answers: given, answersOf = null, problem, end, shown, loading, interval, hosts = null }: Props) {
  // Of another project or version than the frame's: said, and not drawn.
  const wrong = notOurs(given, frame);
  const answers = wrong ? null : given;
  const box = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(900);
  const [drag, setDrag] = useState<{ x0: number; x1: number; moved: boolean } | null>(null);
  useLayoutEffect(() => {
    const el = box.current;
    if (!el) return;
    const measure = () => setWidth(Math.max(200, Math.round(el.getBoundingClientRect().width)));
    measure();
    const seen = new ResizeObserver(measure);
    seen.observe(el);
    return () => seen.disconnect();
  }, []);

  const busy = useMemo(() => (answers ? busyOf(answers) : null), [answers]);
  const { from, to, v } = frame;
  const length = Number(to - from);
  const x = (t: bigint) => (Number(t - from) / length) * width;
  const timeAt = (px: number) => from + BigInt(Math.round((Math.min(Math.max(px, 0), width) / width) * length));
  const top = Math.max(busy?.most ?? 0, ...(busy?.total.points.map((p) => p.value ?? 0) ?? [0]), 0.01);
  const y = (value: number) => HEIGHT - 2 - (value / top) * (HEIGHT - 8);

  const drawn = useMemo(() => {
    if (!busy) return { area: [] as string[], line: [] as string[], short: [] as [number, number][] };
    const { total, reporting, hosts } = busy;
    const half = total.width / 2n;
    const area: string[] = [];
    const line: string[] = [];
    const short: [number, number][] = [];
    let run: { t: bigint; value: number }[] = [];
    const close = () => {
      if (run.length) {
        const pts = run.map((p) => `${x(p.t + half).toFixed(1)},${y(p.value).toFixed(1)}`);
        line.push(`M${pts.join("L")}`);
        area.push(`M${x(run[0].t + half).toFixed(1)},${HEIGHT}L${pts.join("L")}L${x(run[run.length - 1].t + half).toFixed(1)},${HEIGHT}Z`);
      }
      run = [];
    };
    total.points.forEach((p, i) => {
      if (p.value === null) close();
      else run.push({ t: p.t, value: p.value });
      if (reporting[i] < hosts) short.push([x(p.t), x(p.t + total.width)]);
    });
    close();
    return { area, line, short };
    // x and y follow from these.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [busy, from, to, width, top]);

  // The figure is of the answers' own V: the page's, once they are of the page's frame.
  const { at, held } = heldOf({ of: answersOf }, frame);
  const atV = busy ? pointAt(busy.total, at.v) : null;
  const reportingAtV = busy && atV ? busy.reporting[busy.total.points.indexOf(atV)] : 0;
  // All cores: the same hosts' as the busy ones, in V's own bucket; not known when one has none read there.
  const coresAtV = busy && atV && atV.value !== null ? sameHosts(busy.busy, busy.cpus, atV.t) : null;
  const ticks = timeTicks(from, to, width);
  const pointer = (e: PointerEvent<SVGSVGElement>) => e.clientX - e.currentTarget.getBoundingClientRect().left;
  const keyed = (e: KeyboardEvent<SVGSVGElement>) => {
    const act: Record<string, () => void> = {
      ArrowLeft: () => stepV(frame, -1),
      ArrowRight: () => stepV(frame, 1),
      Home: () => moveV(frame, from),
      End: () => moveV(frame, to),
      "+": () => zoomIn(frame),
      "=": () => zoomIn(frame),
      "-": () => zoomOut(frame),
    };
    if (act[e.key]) {
      e.preventDefault();
      act[e.key]();
    }
  };

  const project = projectOf(frame.scope);
  let figure: string;
  let detail: string;
  if (problem) [figure, detail] = ["Busy CPU not known", problem];
  else if (wrong) [figure, detail] = ["Busy CPU not known", wrong];
  else if (hosts === 0) [figure, detail] = ["No CPU to show", project ? `${project} names no host, so there is no host's CPU to add up` : "no host is known at V"];
  else if (!answers) [figure, detail] = ["Reading busy CPU", ""];
  else if (!busy) [figure, detail] = ["No busy CPU", "known in this range"];
  else if (!atV || atV.value === null) [figure, detail] = ["No busy CPU at V", `${project ? `${project}'s ` : ""}${busy.hosts} ${busy.hosts === 1 ? "host" : "hosts"} watched, none reporting then`];
  else [figure, detail] = [`${cores(atV.value)}${coresAtV !== null ? ` of ${cores(coresAtV)}` : ""} cores busy`, `at V, ${ofHosts(frame.scope, reportingAtV, busy.hosts)} reporting`];
  if (held && busy && !problem) detail = `${detail}; ${held}`;

  return (
    <section className="band" aria-label="Time: the range, V and K" data-from={String(from)} data-to={String(to)}>
      <div className="band-figure" data-testid="band-busy">
        <strong>{figure}</strong>
        <span>{detail}</span>
      </div>
      <div className="band-track" ref={box}>
        <svg
          className="band-plot"
          width={width}
          height={HEIGHT}
          viewBox={`0 0 ${width} ${HEIGHT}`}
          role="slider"
          tabIndex={0}
          aria-label="V, the moment the map, ports and hosts answer for. Arrow keys move it by a step; plus zooms in around it, minus and z zoom out."
          aria-valuemin={0}
          aria-valuemax={Math.round(length / 1e9)}
          aria-valuenow={Math.round(Number(v - from) / 1e9)}
          aria-valuetext={showTime(v)}
          onKeyDown={keyed}
          onPointerDown={(e) => {
            if (e.button !== 0) return;
            e.currentTarget.setPointerCapture(e.pointerId);
            const px = pointer(e);
            setDrag({ x0: px, x1: px, moved: false });
          }}
          onPointerMove={(e) => {
            if (!drag) return;
            const px = pointer(e);
            setDrag({ ...drag, x1: px, moved: drag.moved || Math.abs(px - drag.x0) >= 5 });
          }}
          onPointerUp={(e) => {
            if (!drag) return;
            const px = pointer(e);
            if (drag.moved) zoomTo(frame, timeAt(drag.x0), timeAt(px), "drag");
            else moveV(frame, timeAt(px));
            setDrag(null);
          }}
          onPointerCancel={() => setDrag(null)}
        >
          <defs>
            <pattern id="band-short" width="6" height="6" patternUnits="userSpaceOnUse" patternTransform="rotate(45)">
              <line x1="0" y1="0" x2="0" y2="6" className="hatch" />
            </pattern>
          </defs>
          <rect className="band-ground" width={width} height={HEIGHT} />
          {ticks.map((t) => (
            <line key={String(t)} className="grid" x1={x(t)} x2={x(t)} y1={0} y2={HEIGHT} />
          ))}
          {interval && <rect className="band-interval" x={x(interval.from)} width={Math.max(2, x(interval.to) - x(interval.from))} y={0} height={HEIGHT} />}
          {drawn.area.map((d, i) => (
            <path key={`a${i}`} className="band-area" d={d} />
          ))}
          {drawn.line.map((d, i) => (
            <path key={`l${i}`} className="band-line" d={d} />
          ))}
          {drawn.short.map(([a, b], i) => (
            <rect key={`s${i}`} className="band-short" x={a} width={Math.max(1, b - a)} y={HEIGHT - 6} height={6} fill="url(#band-short)">
              <title>Fewer than all hosts reported here: the total is short.</title>
            </rect>
          ))}
          <line className="band-v" x1={x(v)} x2={x(v)} y1={0} y2={HEIGHT} />
          {drag?.moved && <rect className="selection" x={Math.min(drag.x0, drag.x1)} width={Math.abs(drag.x1 - drag.x0)} y={0} height={HEIGHT} />}
        </svg>
        <div className="band-axis" aria-hidden="true">
          {ticks
            .filter((t) => Math.abs(x(t) - x(v)) > 96)
            .map((t) => (
            <span key={String(t)} className={x(t) > width - 28 ? "at-end" : x(t) < 28 ? "at-start" : undefined} style={{ left: `${x(t)}px` }}>
              {tickLabel(t, ticks)}
            </span>
            ))}
          <span className={`band-v-label${x(v) > width - 92 ? " at-end" : ""}`} style={{ left: `${x(v)}px` }}>
            V {clock(v)}
          </span>
        </div>
      </div>
      <div className="band-controls">
        <div className="band-v-controls">
          <span className="label">V</span>
          <output className="when" data-testid="true-at">
            {shown ? showTime(shown.at) : ""}
          </output>
          {loading && (
            <span className="loading" role="status">
              Loading the chosen time
            </span>
          )}
          <button type="button" onClick={() => stepV(frame, -1)} aria-keyshortcuts="[">
            Earlier
          </button>
          <button type="button" onClick={() => stepV(frame, 1)} aria-keyshortcuts="]" disabled={v >= to}>
            Later
          </button>
          <input
            type="datetime-local"
            step={1}
            aria-label="Exact time"
            value={toInput(v)}
            onChange={(e) => {
              const ns = fromInput(e.target.value);
              if (ns !== null) moveV(frame, ns);
            }}
          />
          <button type="button" onClick={follow} disabled={frame.following}>
            Latest
          </button>
        </div>
        <div className="band-k">
          <label htmlFor="known-at">As known by</label>
          <input
            id="known-at"
            type="range"
            min={0}
            max={Number(end > frame.k ? end : frame.k)}
            step={1}
            value={Number(frame.k)}
            onChange={(e) => setK(frame, BigInt(e.target.value))}
            aria-valuetext={`record ${frame.k} of ${end} stored`}
          />
          <output className="when" data-testid="known-at">
            {shown === null ? "" : shown.k >= end ? `everything stored, ${end} records` : `the first ${shown.k} of ${end} records stored`}
          </output>
          <input
            type="text"
            inputMode="numeric"
            aria-label="Exact place in the log"
            value={String(frame.k)}
            onChange={(e) => {
              // Exact, at any size: a place in the log is a 64-bit number.
              if (/^\d{1,20}$/.test(e.target.value)) setK(frame, BigInt(e.target.value));
            }}
          />
          <button type="button" onClick={() => setK(frame, end)} disabled={frame.k >= end}>
            Everything stored
          </button>
        </div>
      </div>
    </section>
  );
}
