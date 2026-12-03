// ECharts, as the board uses it: its core with only the charts and components drawn, on canvas.
// A canvas sets no style the server's policy could refuse, and a test can read its pixels.
// Tooltips are not used: their HTML carries inline styles, which the policy refuses; the page
// draws its own readouts. ECharts draws without animation: a refresh's new values are drawn at
// once, and nothing moves that the reader did not ask to.
//
// The board's charts are in one group, and share one crosshair: the time under the pointer on
// any of them, which each chart reads at its own step (useCrosshair). A chart that reads time
// takes its steps, and gives back a click as the time of the step under it and a drag as the
// times of the steps at its two ends, each to the nanosecond.

import { BarChart, GaugeChart, HeatmapChart, LineChart, ScatterChart } from "echarts/charts";
import { GeoComponent, GraphicComponent, GridComponent, VisualMapContinuousComponent } from "echarts/components";
import * as echarts from "echarts/core";
import { CanvasRenderer } from "echarts/renderers";
import { useCallback, useEffect, useRef, useState, useSyncExternalStore, type RefCallback } from "react";
import { SURFACE } from "./palette";

// A heatmap colours its cells by a continuous visual map, which it cannot be drawn without.
echarts.use([BarChart, LineChart, GaugeChart, ScatterChart, HeatmapChart, GridComponent, GraphicComponent, GeoComponent, VisualMapContinuousComponent, CanvasRenderer]);

/** A map's outlines, by the name a geo option gives them. */
export const registerMap = echarts.registerMap;
export type Chart = echarts.ECharts;

export type EChartsOption = echarts.EChartsCoreOption;

/** The board's charts, connected for one crosshair. */
export const BOARD_GROUP = "board";

/** V's line, on every chart: a hairline of the muted ink. */
export const V_LINE = SURFACE.ink3;

/** What every chart of the board starts from: the panel's colour under it, the page's type, and no motion. */
export const THEME: EChartsOption = {
  backgroundColor: SURFACE.panel,
  textStyle: { fontFamily: '"IBM Plex Sans", system-ui, sans-serif', fontSize: 12, color: SURFACE.ink2 },
  animation: false,
};

/** `#rrggbb` at an opacity, as a canvas colour. */
export function alpha(hex: string, opacity: number): string {
  const [r, g, b] = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16));
  return `rgba(${r}, ${g}, ${b}, ${opacity})`;
}

/** The times a chart's x axis is read at: the axis counts seconds from `from`, and each step is its own time. */
export interface Steps {
  from: bigint;
  times: readonly bigint[];
}

/** The step nearest a place on the axis, in seconds from its start; null when there is none. */
export function nearestStep(steps: Steps, seconds: number): bigint | null {
  const { times, from } = steps;
  if (times.length === 0 || !Number.isFinite(seconds)) return null;
  const at = (i: number) => Number(times[i] - from) / 1e9;
  let [lo, hi] = [0, times.length - 1];
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (at(mid) < seconds) lo = mid + 1;
    else hi = mid;
  }
  return lo > 0 && Math.abs(at(lo - 1) - seconds) <= Math.abs(at(lo) - seconds) ? times[lo - 1] : times[lo];
}

/** What a chart that reads time does with the pointer: hover, a click, a drag across its plot. */
export interface ChartActs {
  group?: string;
  steps?: Steps;
  /** The plot's top and bottom, in pixels, where a drag's band is drawn. */
  band?: { top: number; bottom: number };
  onClick?(t: bigint): void;
  onBrush?(from: bigint, to: bigint): void;
  onHover?(t: bigint | null): void;
  /** Called once the chart is drawn, and again at each drawing or size after: where its marks fell can be read then. */
  onDrawn?(chart: echarts.ECharts): void;
}

/** A move of the pointer farther than this, between press and release, is a drag. */
const DRAG_PX = 4;

/**
 * A chart drawn into the element the returned ref is given, with `option` over THEME, drawn again
 * when the option changes, sized to its element, and disposed with it. With `steps`, the pointer
 * reads time on it: a hover, a click and a drag are each given back as step times.
 */
export function useChart(option: EChartsOption, opts: ChartActs = {}): RefCallback<HTMLDivElement> {
  const chart = useRef<echarts.ECharts | null>(null);
  const seen = useRef<ResizeObserver | null>(null);
  const latest = useRef(option);
  latest.current = option;
  const acts = useRef(opts);
  acts.current = opts;
  const group = opts.group;
  const ref = useCallback(
    (element: HTMLDivElement | null) => {
      seen.current?.disconnect();
      seen.current = null;
      chart.current?.dispose();
      chart.current = null;
      if (element === null) return;
      const made = echarts.init(element, null, { renderer: "canvas" });
      if (group) {
        made.group = group;
        echarts.connect(group);
      }
      made.setOption({ ...THEME, ...latest.current }, true);
      chart.current = made;
      acts.current.onDrawn?.(made);
      const observer = new ResizeObserver(() => {
        made.resize();
        acts.current.onDrawn?.(made);
      });
      observer.observe(element);
      seen.current = observer;

      // The pointer, read as time.
      const inside = (x: number, y: number) => made.containPixel({ gridIndex: 0 }, [x, y]);
      const stepAt = (x: number, y: number): bigint | null => {
        const steps = acts.current.steps;
        if (!steps) return null;
        const [seconds] = made.convertFromPixel({ gridIndex: 0 }, [x, y]) as number[];
        return nearestStep(steps, seconds);
      };
      let down: { x: number; y: number } | null = null;
      const band = (x0: number, x1: number) => {
        const b = acts.current.band ?? { top: 0, bottom: made.getHeight() };
        made.setOption({ graphic: [{ id: "brush", type: "rect", silent: true, z: 50, shape: { x: Math.min(x0, x1), y: b.top, width: Math.abs(x1 - x0), height: b.bottom - b.top }, style: { fill: alpha(SURFACE.ink, 0.08), stroke: alpha(SURFACE.ink, 0.35), lineWidth: 1 } }] });
      };
      const unband = () => made.setOption({ graphic: [{ id: "brush", $action: "remove" }] });
      const zr = made.getZr();
      zr.on("mousedown", (e) => {
        if (acts.current.steps && inside(e.offsetX, e.offsetY)) down = { x: e.offsetX, y: e.offsetY };
      });
      zr.on("mousemove", (e) => {
        const a = acts.current;
        if (a.onHover) a.onHover(inside(e.offsetX, e.offsetY) ? stepAt(e.offsetX, e.offsetY) : null);
        if (down && Math.abs(e.offsetX - down.x) > DRAG_PX && a.onBrush) band(down.x, e.offsetX);
      });
      zr.on("mouseup", (e) => {
        const start = down;
        down = null;
        if (start === null) return;
        const a = acts.current;
        if (Math.abs(e.offsetX - start.x) > DRAG_PX) {
          unband();
          const [x0, x1] = [stepAt(start.x, start.y), stepAt(e.offsetX, start.y)];
          if (x0 !== null && x1 !== null && x0 !== x1 && a.onBrush) a.onBrush(x0 < x1 ? x0 : x1, x0 < x1 ? x1 : x0);
        } else {
          const t = stepAt(e.offsetX, e.offsetY);
          if (t !== null && a.onClick) a.onClick(t);
        }
      });
      zr.on("globalout", () => {
        acts.current.onHover?.(null);
        if (down) {
          down = null;
          unband();
        }
      });
    },
    [group],
  );
  useEffect(() => {
    if (chart.current === null) return;
    chart.current.setOption({ ...THEME, ...option }, true);
    acts.current.onDrawn?.(chart.current);
  }, [option]);
  return ref;
}

// ---- One crosshair for the board's charts: the time under the pointer, on any of them. ----

let crosshairAt: bigint | null = null;
let pendingCrosshair: bigint | null | undefined = undefined;
let rafId: number | null = null;
const listeners = new Set<() => void>();
const fastListeners = new Set<(t: bigint | null) => void>();

function flushCrosshair() {
  rafId = null;
  if (pendingCrosshair === undefined) return;
  const next = pendingCrosshair;
  pendingCrosshair = undefined;
  if (next === crosshairAt) return;
  crosshairAt = next;
  for (const l of fastListeners) l(crosshairAt);
  for (const l of listeners) l();
}

/** The board's crosshair, at a time or none. Coalesced to one update per animation frame. */
export function setCrosshair(t: bigint | null) {
  if (t === crosshairAt && pendingCrosshair === undefined) return;
  pendingCrosshair = t;
  if (typeof window === "undefined" || typeof window.requestAnimationFrame !== "function") {
    flushCrosshair();
    return;
  }
  if (rafId === null) rafId = window.requestAnimationFrame(flushCrosshair);
}

/** Direct crosshair listener (runs without forcing React re-renders of parent charts). */
export function subscribeCrosshair(cb: (t: bigint | null) => void): () => void {
  fastListeners.add(cb);
  return () => fastListeners.delete(cb);
}

export function getCrosshair(): bigint | null {
  return crosshairAt;
}

/** The time the board's crosshair is at, as it moves. */
export function useCrosshair(): bigint | null {
  return useSyncExternalStore(
    (changed) => {
      listeners.add(changed);
      return () => listeners.delete(changed);
    },
    () => crosshairAt,
    () => null,
  );
}

/** The size of the element the returned ref is given, as it changes, in whole pixels. */
export function useBox(): [(el: HTMLElement | null) => void, { width: number; height: number } | null] {
  const [box, setBox] = useState<{ width: number; height: number } | null>(null);
  const seen = useRef<ResizeObserver | null>(null);
  const ref = useCallback((el: HTMLElement | null) => {
    seen.current?.disconnect();
    seen.current = null;
    if (el === null) return;
    const measure = () => {
      const r = el.getBoundingClientRect();
      const [width, height] = [Math.floor(r.width), Math.floor(r.height)];
      setBox((was) => (was && was.width === width && was.height === height ? was : { width, height }));
    };
    measure();
    seen.current = new ResizeObserver(measure);
    seen.current.observe(el);
  }, []);
  return [ref, box];
}
