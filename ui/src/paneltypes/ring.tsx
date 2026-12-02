// `ring`: a figure as a share of its whole. An arc of 180°, filled to the
// share and coloured by the figure's tone, over its track; the share in its centre ("8.8%"), and
// under it "0.40 cores of 2.00" when the whole is a figure or a number other than 1.
//
// - The share is figures.ts's: the figure over its whole on one basis, one K and the same
//   contributors. A whole of 0, or two bases, has no share: the ring says why, and its arc is
//   all track.
// - The figure's state is its own, by its thresholds on its own value, shown with its icon and
//   its word. With no threshold it is in ink, or violet by its document.
// - The arc is drawn on canvas, with a soft glow of its colour under it; the figure is text.
// - The arc's scale: with a threshold, from 0 to twice the threshold's share, so that a small
//   share reads (6.4% of a 0 to 10% arc, not a sliver of 0 to 100%), with a tick at the
//   threshold; a share past the scale fills the arc. With none, 0 to the whole. Its ends are
//   written under the arc, and the scale is said to a screen reader.

import { FigureField, NumberField, SelectField } from "../board/fields";
import { useEffect, useMemo } from "react";
import { StateIcon } from "../board/StateIcon";
import type { Figure } from "../dash/document";
import { alpha, useBox, useChart, type EChartsOption } from "../dash/echarts";
import { SURFACE, TONE, toneOf } from "../dash/palette";
import { figureOf, readFigure, readShare, refusedAt, stated } from "../dash/readings";
import type { OptionsProps, PanelType, RenderProps } from "../dash/registry";
import { SCHEMAS } from "../dash/schemas.gen";
import { byUnit, percent } from "../format";

export interface RingOptions {
  figure: Figure;
  /** The whole: a figure, or a number (a bigint past 2^53, as the document's view gives it). */
  of: Figure | number | bigint;
}

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);

function options(raw: unknown): { options: RingOptions } | { why: string } {
  if (!isObject(raw)) return { why: "a ring's options are an object with its figure and its whole" };
  if (raw.figure === undefined) return { why: "a ring needs a figure, and its options have none" };
  const figure = figureOf(raw.figure, "its figure");
  if (typeof figure === "string") return { why: figure };
  if (raw.of === undefined) return { why: "a ring needs the whole its figure is part of, and its options have none" };
  if (typeof raw.of === "number" || typeof raw.of === "bigint") return { options: { figure, of: raw.of } };
  const of = figureOf(raw.of, "its whole");
  if (typeof of === "string") return { why: of };
  return { options: { figure, of } };
}

/**
 * Where the arc sits in a box: its centre, its outer radius and its band. The half ring, with
 * the round caps that reach half a band below its centre and the scale's ends under them, is
 * centred in the box.
 */
function geometry(width: number, height: number) {
  const band = Math.max(8, Math.min(10, Math.round(Math.min(width, 2 * height) * 0.06)));
  const under = 15;
  const outer = Math.max(10, Math.min(width / 2 - band / 2 - 2, height - band / 2 - under));
  const top = Math.max(0, (height - (outer + band / 2 + under)) / 2);
  return { cx: width / 2, cy: top + outer, outer, band };
}

/** The point at a fraction of the arc, from its left end over the top, at a radius. */
const along = (cx: number, cy: number, r: number, fraction: number) => [cx + r * Math.cos(Math.PI * (1 - fraction)), cy - r * Math.sin(Math.PI * (1 - fraction))];

/** The arc, filled to `share` of `scale` (both shares of the whole, or no share), on canvas, with a tick at `tick` of the scale. */
function Arc({ width, height, share, scale, tick, colour }: { width: number; height: number; share: number | null; scale: number; tick: number | null; colour: string }) {
  const { cx, cy, outer, band } = geometry(width, height);
  const option = useMemo<EChartsOption>(() => {
    const filled = share === null ? 0 : Math.max(0, Math.min(1, share / scale));
    const common = {
      type: "gauge",
      startAngle: 180,
      endAngle: 0,
      min: 0,
      max: 1,
      center: [cx, cy],
      radius: outer,
      silent: true,
      pointer: { show: false },
      axisTick: { show: false },
      splitLine: { show: false },
      axisLabel: { show: false },
      anchor: { show: false },
      title: { show: false },
      detail: { show: false },
      data: [{ value: filled }],
    };
    return {
      // The ring's canvas is clear, so that the panel's own face shows round it: its track and its arc are opaque.
      backgroundColor: "transparent",
      series: [
        // The glow, under the track: it shows only outside the band, around the filled arc.
        { ...common, z: 1, axisLine: { show: false }, progress: { show: filled > 0, roundCap: true, width: band, itemStyle: { color: colour, shadowBlur: 14, shadowColor: alpha(colour, 0.45) } } },
        { ...common, z: 2, axisLine: { roundCap: true, lineStyle: { width: band, color: [[1, SURFACE.track]] } }, progress: { show: filled > 0, roundCap: true, width: band, itemStyle: { color: colour } } },
      ],
      // The threshold's tick: across the band and a little past it, in the ink, over the arc.
      graphic:
        tick === null
          ? []
          : [
              {
                type: "line",
                silent: true,
                z: 10,
                shape: (([x1, y1], [x2, y2]) => ({ x1, y1, x2, y2 }))(along(cx, cy, outer - band - 2, tick), along(cx, cy, outer + 3, tick)),
                style: { stroke: SURFACE.ink, lineWidth: 2, lineCap: "round" },
              },
            ],
    };
  }, [cx, cy, outer, band, share, scale, tick, colour]);
  const ref = useChart(option);
  return <div className="ring-chart" ref={ref} aria-hidden="true" />;
}

function Ring({ snapshot, options: given, drew }: RenderProps) {
  const o = given as RingOptions;
  const id = snapshot.panel.id;
  const reading = useMemo(() => refusedAt(snapshot, "/figure") ?? refusedAt(snapshot, "/of") ?? readShare(o.figure, o.of, snapshot), [o, snapshot]);
  // What the share is of, in the figure's own unit: "0.40 cores of 2.00".
  const of = useMemo(() => {
    if (reading.value === null || (typeof o.of !== "object" && Number(o.of) === 1)) return null;
    const part = readFigure(o.figure, snapshot);
    const whole = typeof o.of === "object" ? readFigure(o.of, snapshot).value : Number(o.of);
    if (part.value === null || whole === null) return null;
    return `${byUnit(part.value, o.figure.unit)} of ${byUnit(whole, (typeof o.of === "object" ? o.of.unit : undefined) ?? o.figure.unit)}`;
  }, [o, snapshot, reading.value]);
  // The scale: twice the threshold's share, the failing one first, within the whole.
  const scale = useMemo(() => {
    const threshold = typeof o.figure.failing_above === "number" ? o.figure.failing_above : typeof o.figure.slow_above === "number" ? o.figure.slow_above : null;
    const whole = typeof o.of === "object" ? readFigure(o.of, snapshot).value : Number(o.of);
    if (threshold === null || whole === null || !(whole > 0) || !(threshold > 0)) return { top: 1, tick: null };
    const at = threshold / whole;
    return at >= 0.5 ? { top: 1, tick: at < 1 ? at : null } : { top: 2 * at, tick: 0.5 };
  }, [o, snapshot]);
  const tone = toneOf(reading, o.figure);
  const words = stated(reading, o.figure);
  // The scale in words, for a screen reader: the arc's ends, and what its tick marks.
  const scaleSaid = scale.tick === null ? null : `The arc runs from 0 to ${percent(scale.top)}, with a tick at ${percent(scale.top * scale.tick)}, where the ${typeof o.figure.failing_above === "number" ? "failing" : "slow"} state begins.`;
  const [dial, box] = useBox();
  const values = reading.value === null ? 0 : 1;
  const why = reading.value === null ? (reading.why ?? "") : null;
  useEffect(() => drew({ values, said: why === null ? [] : [why] }), [values, why, drew]);
  const at = box ? geometry(box.width, box.height) : null;
  return (
    <div className="ring">
      <div className="ring-dial" ref={dial} data-arc={at ? `${Math.round(at.cx)},${Math.round(at.cy)},${Math.round(at.outer - at.band / 2)}` : undefined} data-scale={String(scale.top)}>
        {box && <Arc width={box.width} height={box.height} share={reading.value} scale={scale.top} tick={scale.tick} colour={TONE[tone]} />}
        {at && reading.value !== null && (
          <p className={`figure ring-share tone-${tone}`} data-figure={`${id}/figure`} data-value={String(reading.value)} data-state={reading.state} style={{ left: at.cx, top: at.cy, fontSize: Math.round(Math.max(14, Math.min(30, (at.outer - at.band) * 0.5))) }}>
            {percent(reading.value)}
          </p>
        )}
        {/* The arc's two ends, under them. */}
        {at && scale.tick !== null && (
          <>
            <span className="ring-end" aria-hidden="true" style={{ left: at.cx - at.outer + at.band / 2, top: at.cy + at.band / 2 + 3 }}>
              0
            </span>
            <span className="ring-end" aria-hidden="true" style={{ left: at.cx + at.outer - at.band / 2, top: at.cy + at.band / 2 + 3 }}>
              {percent(scale.top).replace(/\.0%$/, "%")}
            </span>
          </>
        )}
      </div>
      {scaleSaid !== null && <p className="sr-only">{scaleSaid}</p>}
      {reading.value === null && (
        <p className="figure no-value tone-unknown" data-figure={`${id}/figure`} data-state={reading.state}>
          {reading.why}
        </p>
      )}
      {words !== null && (
        <p className="figure-state">
          <StateIcon state={reading.state} />
          <span>{words}</span>
        </p>
      )}
      {of !== null && <p className="ring-of">{of}</p>}
    </div>
  );
}

function RingForm({ panel, onPanel }: OptionsProps) {
  const raw = (isObject(panel.options) ? panel.options : {}) as Record<string, unknown>;
  const queries = (panel.queries ?? []).map((q) => q.id);
  const ofFigure = isObject(raw.of);
  return (
    <>
      <FigureField legend="The figure" at="/options/figure" figure={raw.figure} queries={queries} onSet={onPanel} />
      <SelectField
        label="The whole is"
        at="/options/of"
        value={ofFigure ? "figure" : "number"}
        choices={[["number", "A number"], ["figure", "A figure"]]}
        help="What the figure is a share of: a number, such as 1 for a ratio, or a figure, such as a quota."
        onSet={(at, chosen) => onPanel(at, chosen === "figure" ? { value: { query: queries[0] ?? "" } } : 1)}
      />
      {ofFigure ? <FigureField legend="The whole" at="/options/of" figure={raw.of} queries={queries} onSet={onPanel} /> : <NumberField label="Whole" at="/options/of" value={raw.of} required onSet={onPanel} help="The figure's share of this is drawn." />}
    </>
  );
}

const schema = SCHEMAS["infrensic.dashboard/1"].panels.ring;

export const ring: PanelType = {
  name: "ring",
  schema: { title: schema.title, description: schema.description },
  reads: ["app-series", "log-stats", "workload-metrics", "host-metrics"],
  options,
  overTime: () => false,
  needsParts: false,
  starter: () => ({ options: { figure: { value: { ratio: ["a", "b"] }, unit: "%" }, of: 1 }, queries: [{ id: "a", kind: "app-series", name: "", fn: "rate" }, { id: "b", kind: "app-series", name: "", fn: "rate" }], w: 6, h: 4 }),
  Render: Ring,
  Options: RingForm,
};
