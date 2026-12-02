// The grid, flow and chart libraries, each drawn alone on this page as `?show=` says, for
// tests/libraries.spec.ts: react-grid-layout's grid, React Flow's drawing, and ECharts on canvas.
// Built for the tests alone: the page's own bundle does not hold it.

import { useEffect, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import ReactGridLayout, { noCompactor, type Layout } from "react-grid-layout";
import "react-grid-layout/css/styles.css";
import "./libraries.css";
import { Position, ReactFlow, useEdgesState, useNodesState, type Edge, type Node } from "@xyflow/react";
import "@xyflow/react/style.css";
import * as echarts from "echarts/core";
import { LineChart, MapChart, PieChart } from "echarts/charts";
import { GeoComponent, GridComponent, VisualMapComponent } from "echarts/components";
import { CanvasRenderer } from "echarts/renderers";

echarts.use([LineChart, PieChart, MapChart, GridComponent, GeoComponent, VisualMapComponent, CanvasRenderer]);

const SURFACE = "#10151d";
const INK = "#e9eef5";
const SERIES = "#3987e5";
const FINE = "#3ee0c4";
const TRACK = "#202a36";
const LAND = "#18202b";
const RAMP = ["#513f83", "#6851a5", "#8065c9", "#9b7fed", "#b5a0fc"];

interface Point {
  x: number;
  y: number;
}

const lib: { layout(): Record<string, { x: number; y: number; w: number; h: number }>; nodes(): Record<string, Point>; probe(name: string): Point } = {
  layout: () => ({}),
  nodes: () => ({}),
  probe: () => {
    throw new Error("no chart is drawn");
  },
};

// ---- The grid: 24 columns, rows of 30 px, 12 px between panels, 16 px around. ----

/**
 * react-draggable 4.7.2, which react-grid-layout brings, adds a <style> element when a drag begins,
 * unless an element with its id is there already. The server's policy refuses that element, so the
 * page keeps its place with an element that is no style, and holds the two rules in libraries.css.
 * react-grid-layout 2.3.0 gives no way to turn it off (react-draggable's enableUserSelectHack).
 */
function keepDragStylePlace() {
  if (document.getElementById("react-draggable-style-el")) return;
  const place = document.createElement("meta");
  place.id = "react-draggable-style-el";
  document.head.appendChild(place);
}

function Grid() {
  const [layout, setLayout] = useState<Layout>([
    { i: "a", x: 0, y: 0, w: 4, h: 2 },
    { i: "b", x: 0, y: 4, w: 4, h: 2 },
  ]);
  lib.layout = () => Object.fromEntries(layout.map((l) => [l.i, { x: l.x, y: l.y, w: l.w, h: l.h }]));
  const panel = { background: "#151c27", color: INK, border: "1px solid #1c2531", boxSizing: "border-box" as const };
  return (
    <div style={{ width: 1200, background: SURFACE }}>
      <ReactGridLayout width={1200} layout={layout} gridConfig={{ cols: 24, rowHeight: 30, margin: [12, 12], containerPadding: [16, 16] }} dragConfig={{ handle: ".grip" }} compactor={noCompactor} onLayoutChange={(next) => setLayout(next)}>
        {["a", "b"].map((id) => (
          <div key={id} data-item={id} style={panel}>
            <span className="grip" style={{ display: "inline-block", padding: "2px 8px", cursor: "grab" }}>
              {id}
            </span>
          </div>
        ))}
      </ReactGridLayout>
    </div>
  );
}

// ---- The drawing: two nodes and one edge, at zoom 1. ----
// nodeDragThreshold is 0, so that a drag begins where the pointer went down. With React Flow's
// default of 1, it begins at the first move past 1 px, and the node follows from there: a test's
// first step of 10 px would be lost.

function Flow() {
  const [nodes, , onNodesChange] = useNodesState<Node>([
    { id: "a", position: { x: 40, y: 40 }, data: { label: "a" }, sourcePosition: Position.Right, targetPosition: Position.Left },
    { id: "b", position: { x: 300, y: 160 }, data: { label: "b" }, sourcePosition: Position.Right, targetPosition: Position.Left },
  ]);
  const [edges, , onEdgesChange] = useEdgesState<Edge>([{ id: "a>b", source: "a", target: "b" }]);
  lib.nodes = () => Object.fromEntries(nodes.map((n) => [n.id, { x: n.position.x, y: n.position.y }]));
  return (
    <div style={{ width: 900, height: 500, background: SURFACE }}>
      <ReactFlow nodes={nodes} edges={edges} onNodesChange={onNodesChange} onEdgesChange={onEdgesChange} defaultViewport={{ x: 0, y: 0, zoom: 1 }} nodeDragThreshold={0} />
    </div>
  );
}

// ---- The charts: a line with a gap, a ring, and the world, each on its own canvas. ----

type Chart = ReturnType<typeof echarts.init>;

const RING = { centre: [0.5, 0.75], inner: 0.6, outer: 0.8 } as const;

function useCharts(world: unknown): { line: React.RefObject<HTMLDivElement | null>; ring: React.RefObject<HTMLDivElement | null>; map: React.RefObject<HTMLDivElement | null> } {
  const line = useRef<HTMLDivElement | null>(null);
  const ring = useRef<HTMLDivElement | null>(null);
  const map = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    if (world === null || !line.current || !ring.current || !map.current) return;
    echarts.registerMap("world", world as Parameters<typeof echarts.registerMap>[1]);
    const charts: Record<string, Chart> = { line: echarts.init(line.current), ring: echarts.init(ring.current), world: echarts.init(map.current) };
    const finished = new Set<string>();
    for (const [name, chart] of Object.entries(charts)) {
      chart.on("finished", () => {
        finished.add(name);
        if (finished.size === 3) document.body.dataset.ready = "charts";
      });
    }
    charts.line.setOption({
      animation: false,
      backgroundColor: SURFACE,
      grid: { left: 40, right: 40, top: 20, bottom: 20 },
      xAxis: { type: "value", min: 0, max: 2, show: false },
      yAxis: { type: "value", min: 0, max: 2, show: false },
      series: [{ type: "line", data: [[0, 1], [1, null], [2, 1]], connectNulls: false, showSymbol: true, symbol: "circle", symbolSize: 8, silent: true, itemStyle: { color: SERIES, opacity: 1 }, lineStyle: { color: SERIES, width: 2 } }],
    });
    charts.ring.setOption({
      animation: false,
      backgroundColor: SURFACE,
      series: [
        {
          type: "pie",
          startAngle: 180,
          endAngle: 360,
          center: [`${RING.centre[0] * 100}%`, `${RING.centre[1] * 100}%`],
          radius: [`${RING.inner * 100}%`, `${RING.outer * 100}%`],
          silent: true,
          label: { show: false },
          labelLine: { show: false },
          itemStyle: { borderWidth: 0 },
          data: [
            { value: 0.25, itemStyle: { color: FINE } },
            { value: 0.75, itemStyle: { color: TRACK } },
          ],
        },
      ],
    });
    charts.world.setOption({
      animation: false,
      backgroundColor: SURFACE,
      geo: { map: "world", nameProperty: "iso", roam: false, silent: true, left: 8, right: 8, top: 8, bottom: 8, itemStyle: { areaColor: LAND, borderColor: SURFACE, borderWidth: 0.5 } },
      visualMap: { type: "continuous", show: false, min: 0, max: 30, seriesIndex: 0, inRange: { color: RAMP } },
      // A country with no value takes the series' own colour, not the geo's: ECharts 6.1.0 gives a
      // region the series colour whenever a visualMap encodes the series. So that colour is the land's.
      series: [{ type: "map", geoIndex: 0, itemStyle: { color: LAND }, data: [{ name: "GB", value: 30 }] }],
    });
    lib.probe = (name) => {
      const [chart, what] = [name.slice(0, name.indexOf(".")), name.slice(name.indexOf(".") + 1)];
      let at: number[];
      if (chart === "line") {
        at = charts.line.convertToPixel({ seriesIndex: 0 }, [["first", "second", "third"].indexOf(what), 1]);
      } else if (chart === "ring") {
        // Along the half circle, from its left end over the top: the middle of the band.
        const [w, h] = [charts.ring.getWidth(), charts.ring.getHeight()];
        const radius = ((RING.inner + RING.outer) / 2) * (Math.min(w, h) / 2);
        const angle = Math.PI * (1 - Number(what));
        at = [w * RING.centre[0] + radius * Math.cos(angle), h * RING.centre[1] - radius * Math.sin(angle)];
      } else {
        const [lat, lon] = what.split(",").map(Number);
        at = charts.world.convertToPixel({ geoIndex: 0 }, [lon, lat]);
      }
      return { x: Math.round(at[0]), y: Math.round(at[1]) };
    };
    const watcher = new ResizeObserver((entries) => {
      for (const e of entries) Object.values(charts).find((c) => c.getDom() === e.target)?.resize();
    });
    for (const c of Object.values(charts)) watcher.observe(c.getDom());
    return () => {
      watcher.disconnect();
      for (const c of Object.values(charts)) c.dispose();
    };
  }, [world]);
  return { line, ring, map };
}

function Charts() {
  const [world, setWorld] = useState<unknown>(null);
  useEffect(() => {
    void fetch("/world-110m.json")
      .then((r) => r.json())
      .then(setWorld);
  }, []);
  const { line, ring, map } = useCharts(world);
  const box = { margin: "0 20px 12px", height: 200 };
  return (
    <div>
      <div id="line" ref={line} style={box} />
      <div id="ring" ref={ring} style={{ ...box, width: "40%" }} />
      <div id="world" ref={map} style={{ ...box, height: 440 }} />
    </div>
  );
}

declare global {
  interface Window {
    lib: typeof lib;
  }
}

window.lib = lib;
const asked = new URLSearchParams(location.search);
const show = asked.get("show");
// `&plain` draws the grid as the library comes, for the test that shows what the policy then refuses.
if (!asked.has("plain")) keepDragStylePlace();
const root = createRoot(document.getElementById("root")!);
if (show === "grid") root.render(<Grid />);
else if (show === "flow") root.render(<Flow />);
else if (show === "charts") root.render(<Charts />);
// The grid and the drawing are ready once React has drawn them; the charts say so themselves.
if (show === "grid" || show === "flow") requestAnimationFrame(() => (document.body.dataset.ready = show));
