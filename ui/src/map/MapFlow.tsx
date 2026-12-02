// The map on React Flow: groups as parent nodes, workloads and folds as their children, edges as
// wide as their connections. It takes from the living drawing (paneltypes/living-drawing.tsx) its
// patterns, not its code: memoised nodes with one tab stop each, the view fitted to its box,
// reduced motion read at load and while open, and ELK in the page's one worker.
//
// - A workload, or a group by its title bar, is dragged; a group folds into one node by its
//   button, by `f`, or by a click on its folded node, which unfolds it. Each is written as one move
//   to the kept places (places.ts), and drawn there after a reload. "Arrange" clears every kept
//   place and fold, as one write, and ELK lays the map out again.
// - The wheel and a trackpad pan, Ctrl or ⌘ with the wheel and a pinch zoom; dragging the ground
//   pans. The view is never zoomed out past where a label is 12 px: beyond, it pans, and the
//   minimap, shown whenever the view does not hold the whole map, gives the whole.
// - Selecting a workload dims everything outside its neighbourhood. Search highlights what
//   matches, and unfolds the groups that hold a match while it is searched.
// - Keys: on the ground, the arrows pan and + and - zoom, 0 is the actual size. On a node, the
//   arrows walk its neighbours, Home goes back to where the walk began, Enter opens a workload
//   or unfolds a folded group, Shift with an arrow moves the node 16 px (written once no key has
//   been pressed for a second), and `f` folds or unfolds its group.
// - A node new to the map fades in where it is laid; with reduced motion, folding, fitting and
//   arriving jump.
// - A layout that arrives while a node is dragged is drawn once the drag ends: the drag is never
//   dropped, the node never moves back under the pointer, and a dropped node stays where it was
//   dropped until a layout of the places its drop made is drawn (`dropped`).
// - Tab reaches the workloads drawn in view (only those are in the DOM); Find reaches any node, a
//   shared socket's, a fold's or a folded group's too, and the arrows walk to neighbours off the stage.

import { Handle, MiniMap, Panel, Position, ReactFlow, useInternalNode, useReactFlow, useViewport, type Edge as FlowEdge, type EdgeProps, type Node as FlowNode, type NodeProps, type OnNodeDrag, type OnNodesChange } from "@xyflow/react";
import "@xyflow/react/style.css";
import { createContext, memo, useCallback, useContext, useEffect, useId, useMemo, useRef, useState, useSyncExternalStore, type KeyboardEvent } from "react";
import { useReducedMotion } from "../dash/palette";
import type { WorkloadKey } from "../types";
import { FIT_MOST, FIT_PAD, FOLD_SHOWN, MAX_ZOOM, MIN_ZOOM, PAD, drawnIds, groupTitleWidth, layout, type Laid, type Places } from "./layout";
import { ancestors, edgeWords, foldedOf, idleGroups, matchesOf, visible, widthOf, workloadId, type Box, type Drawn, type FoldedGroup, type Group, type Model, type Visible } from "./model";
import { Keeper, type Move, type Space } from "./places";
import "./map.css";

/** How far Shift and an arrow move a node, and how long after the last key its place is written. */
const NUDGE = 16;
const NUDGE_WRITE_MS = 1000;
/** The layers (React Flow's z, by hand): groups' frames 0 and 1, edges at rest 2, bright edges 3, cards 4. */
const HOT_EDGE_Z = 3;
/** A node new to the map fades in for this long (map.css's map-arrive). */
const ARRIVE_MS = 650;
const CARD_Z = 4;
const EXTENT: [[number, number], [number, number]] = [
  [PAD.left, PAD.top],
  [Infinity, Infinity],
];

interface Props {
  model: Model;
  /** Whose places are drawn and written: a project's, or Everything's (null). */
  owner: string | null;
  /** Whose layout within that document: Everything else keeps its own apart from Everything's. */
  space: Space;
  /** The scope in words, for the line above the map: "orchard", or null under Everything. */
  scopeLine: string | null;
  lookbackS: number;
  selected: WorkloadKey | null;
  onSelect: (key: WorkloadKey) => void;
  /** Said when no connection was open in the lookback. */
  empty: string | null;
}

interface Shared {
  selectedId: string | null;
  near: Set<string> | null;
  /** The nodes whose edges are drawn bright: the one hovered, the one focused, the one selected. */
  hot: Set<string>;
  /** Their other ends: kept bright. */
  ends: Set<string>;
  /** More edges are drawn than can be read at once: at rest they are thin and faint, with no arrowheads. */
  dense: boolean;
  hover(id: string | null): void;
  matches: Set<string>;
  arriving: Set<string>;
  neighbours: Map<string, string[]>;
  labels: Map<string, string>;
  lookbackMin: number;
  open(id: string): void;
  keys(e: KeyboardEvent<HTMLElement>, id: string): void;
  focused(id: string | null): void;
  toggle(id: string): void;
}

const MapContext = createContext<Shared | null>(null);

// ---- Nodes. ----

type GroupData = { group: Group; count: string; folds: boolean };
type BoxData = { box: Box; group: string; top: string | null };
type FoldedData = { folded: FoldedGroup; top: string | null };
type GroupNodeType = FlowNode<GroupData, "group">;
type BoxNodeType = FlowNode<BoxData, "box">;
type FoldedNodeType = FlowNode<FoldedData, "folded">;
type MapNode = (GroupNodeType | BoxNodeType | FoldedNodeType) & { shiftedFrom?: { x: number; y: number } };

const Ends = () => (
  <>
    <Handle type="target" position={Position.Top} isConnectable={false} />
    <Handle type="source" position={Position.Bottom} isConnectable={false} />
  </>
);

const GroupNode = memo(function GroupNode({ id, data }: NodeProps<GroupNodeType>) {
  const s = useContext(MapContext)!;
  const g = data.group;
  return (
    <div className={`map-group${g.parent === null ? " top" : " leaf"}${g.unsurveyed ? " unsurveyed" : ""}${s.matches.has(id) ? " match" : ""}`} data-group={id}>
      <div className="map-group-head">
        <button type="button" className="map-fold" aria-expanded="true" aria-label={`Fold ${s.labels.get(id) ?? g.title}`} title="Fold this group into one node (f)" onClick={() => s.toggle(id)} onKeyDown={(e) => s.keys(e, id)} data-node={id}>
          <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
            <path d="M1 3 L5 7 L9 3" />
          </svg>
        </button>
        <span className="map-group-title">{g.title}</span>
        <span className="map-group-count">{data.count}</span>
      </div>
    </div>
  );
});

/** What a node's card shows under its name. */
const kindOf = (b: Box) => (b.outside ? `${b.detail}, outside` : b.detail);

/** A node's name for a screen reader: what its card shows, word for word, then what it does not. */
function boxSays(b: Box, lookbackMin: number, neighbours: number): string {
  const said = [`${b.label} ${kindOf(b)}`];
  if (b.kind === "fold" && b.fold === "outside") said.push(`holds ${b.holds.join(", ")}`);
  if (b.outside) said.push("outside the workloads shown");
  if (b.unsurveyed) said.push("its host was not watched at this time");
  if (b.idle) said.push(`no connection in the last ${lookbackMin} minutes`);
  else said.push(`${neighbours} ${neighbours === 1 ? "neighbour" : "neighbours"}`);
  return said.join(", ");
}

const BoxNode = memo(function BoxNode({ id, data }: NodeProps<BoxNodeType>) {
  const s = useContext(MapContext)!;
  const b = data.box;
  const list = s.neighbours.get(id) ?? [];
  const cls = [
    "map-box",
    b.kind,
    b.unsurveyed && "unsurveyed",
    b.outside && "outside",
    b.idle && "idle",
    s.selectedId === id && "selected",
    s.matches.has(id) && "match",
    s.near !== null && !s.near.has(id) && "dim",
    s.arriving.has(id) && "arriving",
    s.ends.has(id) && "end",
  ]
    .filter(Boolean)
    .join(" ");
  const common = {
    className: cls,
    "data-node": id,
    "data-label": b.label,
    "data-in": data.group,
    "data-top": data.top ?? undefined,
    "data-fold": b.fold,
    "data-neighbours": list.map((n) => s.labels.get(n) ?? n).join("\n"),
    "aria-label": boxSays(b, s.lookbackMin, list.length),
    onKeyDown: (e: KeyboardEvent<HTMLElement>) => s.keys(e, id),
    onFocus: () => s.focused(id),
    onBlur: () => s.focused(null),
    onMouseEnter: () => s.hover(id),
    onMouseLeave: () => s.hover(null),
  };
  const shown = b.holds.slice(0, FOLD_SHOWN);
  const content = (
    <>
      <span className="map-box-name">{b.label}</span> <span className="map-box-kind">{kindOf(b)}</span>
      {b.kind === "fold" && b.fold === "outside" && (
        <span className="map-box-holds" aria-hidden="true">
          {shown.map((h) => (
            <span key={h}>{h}</span>
          ))}
          {b.holds.length > FOLD_SHOWN && <span className="more">and {b.holds.length - FOLD_SHOWN} more</span>}
        </span>
      )}
    </>
  );
  return (
    <>
      <Ends />
      {b.key ? (
        <button type="button" {...common} title={`${b.label}, ${kindOf(b)}`} onClick={() => s.open(id)}>
          {content}
        </button>
      ) : (
        <div {...common} role="img" tabIndex={-1} title={b.kind === "fold" ? `${b.label}: ${b.holds.join(", ")}` : `${b.label}, ${b.detail}`}>
          {content}
        </div>
      )}
    </>
  );
});

const FoldedNode = memo(function FoldedNode({ id, data }: NodeProps<FoldedNodeType>) {
  const s = useContext(MapContext)!;
  const f = data.folded;
  const what = [`${f.workloads} ${f.workloads === 1 ? "workload" : "workloads"}`, ...(f.others > 0 ? [`${f.others} other`] : [])].join(", ");
  const cls = ["map-box", "folded", f.idle && "idle", f.unsurveyed && "unsurveyed", s.matches.has(id) && "match", s.selectedId === id && "selected", s.near !== null && !s.near.has(id) && "dim", s.arriving.has(id) && "arriving", s.ends.has(id) && "end"].filter(Boolean).join(" ");
  const list = s.neighbours.get(id) ?? [];
  return (
    <>
      <Ends />
      <button
        type="button"
        className={cls}
        data-node={id}
        data-label={s.labels.get(id) ?? f.title}
        data-top={data.top ?? undefined}
        data-folded-group={id}
        data-neighbours={list.map((n) => s.labels.get(n) ?? n).join("\n")}
        aria-expanded="false"
        aria-label={`${f.title} ${what}${f.idle ? ", idle" : ""}: folded${f.within ? `, in ${f.within}` : ""}${f.idle ? `, none with a connection in the last ${s.lookbackMin} minutes` : ""}${f.inner > 0 ? `, ${f.inner} connections among them` : ""}. Enter unfolds it.`}
        onClick={() => s.toggle(id)}
        onKeyDown={(e) => s.keys(e, id)}
        onFocus={() => s.focused(id)}
        onBlur={() => s.focused(null)}
        onMouseEnter={() => s.hover(id)}
        onMouseLeave={() => s.hover(null)}
      >
        <span className="map-box-name">{f.title}</span>{" "}
        <span className="map-box-kind">
          {what}
          {f.idle ? ", idle" : ""}
        </span>
      </button>
    </>
  );
});

const nodeTypes = { group: GroupNode, box: BoxNode, folded: FoldedNode };

// ---- Edges: each from border to border of its two nodes, as wide as its connections. ----

type FloatEdgeType = FlowEdge<{ drawn: Drawn }, "float">;

function border(r: { x: number; y: number; w: number; h: number }, tx: number, ty: number) {
  const cx = r.x + r.w / 2;
  const cy = r.y + r.h / 2;
  const dx = tx - cx;
  const dy = ty - cy;
  if (dx === 0 && dy === 0) return { x: cx, y: cy };
  const k = Math.min(Math.abs(dx) > 0 ? r.w / 2 / Math.abs(dx) : Infinity, Math.abs(dy) > 0 ? r.h / 2 / Math.abs(dy) : Infinity);
  return { x: cx + dx * k, y: cy + dy * k };
}

const ArrowContext = createContext<{ arrow: string; agent: string }>({ arrow: "", agent: "" });

const FloatEdge = memo(function FloatEdge({ source, target, data }: EdgeProps<FloatEdgeType>) {
  const s = useContext(MapContext)!;
  const marks = useContext(ArrowContext);
  const a = useInternalNode(source);
  const b = useInternalNode(target);
  if (!a || !b) return null;
  const d = data!.drawn;
  const ra = { ...a.internals.positionAbsolute, w: a.measured.width ?? a.width ?? 0, h: a.measured.height ?? a.height ?? 0 };
  const rb = { ...b.internals.positionAbsolute, w: b.measured.width ?? b.width ?? 0, h: b.measured.height ?? b.height ?? 0 };
  let path: string;
  let mid: { x: number; y: number } | null = null;
  if (source === target) {
    path = `M${ra.x + ra.w - 20},${ra.y}C${ra.x + ra.w + 30},${ra.y - 40} ${ra.x + ra.w + 40},${ra.y + 20} ${ra.x + ra.w},${ra.y + 20}`;
  } else {
    const p = border(ra, rb.x + rb.w / 2, rb.y + rb.h / 2);
    const q = border(rb, ra.x + ra.w / 2, ra.y + ra.h / 2);
    // A slight bend, so that two edges between one pair, one each way, do not lie on each other.
    const mx = (p.x + q.x) / 2 - (q.y - p.y) * 0.12;
    const my = (p.y + q.y) / 2 + (q.x - p.x) * 0.12;
    path = `M${p.x.toFixed(1)},${p.y.toFixed(1)}Q${mx.toFixed(1)},${my.toFixed(1)} ${q.x.toFixed(1)},${q.y.toFixed(1)}`;
    mid = { x: 0.25 * p.x + 0.5 * mx + 0.25 * q.x, y: 0.25 * p.y + 0.5 * my + 0.25 * q.y };
  }
  const onlyPossible = d.connections === 0 && d.possible > 0;
  const dim = s.near !== null && source !== s.selectedId && target !== s.selectedId;
  // Bright: an edge of the node hovered, focused or selected, at its full width, over the rest.
  const hot = s.hot.has(source) || s.hot.has(target);
  // Faint: at density, every other edge, thin and with no arrowhead.
  const faint = s.dense && !hot;
  const cls = ["map-edge", d.agent && "agent", onlyPossible && "possible", !d.directionKnown && "unknown-direction", dim && "dim", hot && "hot", faint && "faint"].filter(Boolean).join(" ");
  // Between two folded groups an edge says how many connections it adds up.
  const counted = mid !== null && a.type === "folded" && b.type === "folded";
  return (
    <g className={cls} data-from={source} data-to={target} data-connections={d.connections} data-possible={d.possible}>
      <title>{edgeWords(d, s.labels)}</title>
      <path className="map-edge-line" d={path} style={{ strokeWidth: faint ? faintWidth(d) : widthOf(d) }} markerEnd={d.directionKnown && !faint ? `url(#${d.agent ? marks.agent : marks.arrow})` : undefined} />
      {counted && (
        <text className="map-edge-count" x={mid!.x} y={mid!.y - 6} textAnchor="middle">
          {(d.connections + d.possible).toLocaleString("en-US")}
        </text>
      )}
    </g>
  );
});

/** At density, an edge at rest: 1 px, and at most 2 for the heaviest. */
const faintWidth = (d: Drawn) => 1 + (widthOf(d) - 1) / 3.5;
/** Past this many edges drawn, an edge at rest is faint. */
const DENSE = 80;

const edgeTypes = { float: FloatEdge };

// ---- Places. ----

function useKeeper(owner: string | null, space: Space): Keeper {
  const keeper = useMemo(() => new Keeper(owner, space), [owner, space]);
  useEffect(() => keeper.start(), [keeper]);
  useSyncExternalStore(keeper.subscribe, () => keeper.doc);
  useSyncExternalStore(keeper.subscribe, () => keeper.words);
  useSyncExternalStore(keeper.subscribe, () => keeper.status);
  useSyncExternalStore(keeper.subscribe, () => keeper.saving);
  return keeper;
}

/** Each node's place on the stage: its own within its group, and its groups'. */
function absoluteOf(v: Visible, at: Places): Map<string, { x: number; y: number }> {
  const out = new Map<string, { x: number; y: number }>();
  const parent = new Map<string, string | null>([...v.groups.map((g) => [g.id, g.parent] as const), ...v.parent]);
  const of = (id: string): { x: number; y: number } => {
    const seen = out.get(id);
    if (seen) return seen;
    const own = at.get(id) ?? { x: 0, y: 0 };
    const p = parent.get(id) ?? null;
    const base = p === null ? { x: 0, y: 0 } : of(p);
    const abs = { x: base.x + own.x, y: base.y + own.y };
    out.set(id, abs);
    return abs;
  };
  for (const id of parent.keys()) of(id);
  return out;
}

interface Drawing {
  view: Visible;
  laid: Laid;
  /** The map's bounds on the stage. */
  bounds: { x: number; y: number; w: number; h: number };
  abs: Map<string, { x: number; y: number }>;
  /** The places it was made from (MapFlow's `seq`). */
  seq: number;
}

function boundsOf(v: Visible, laid: Laid, abs: Map<string, { x: number; y: number }>) {
  let [x0, y0, x1, y1] = [Infinity, Infinity, -Infinity, -Infinity];
  const tops = [...v.groups.filter((g) => g.parent === null).map((g) => g.id), ...[...v.parent].filter(([, p]) => p === null).map(([id]) => id)];
  for (const id of tops) {
    const p = abs.get(id);
    const s = laid.size.get(id) ?? laid.node.get(id);
    if (!p || !s) continue;
    x0 = Math.min(x0, p.x);
    y0 = Math.min(y0, p.y);
    x1 = Math.max(x1, p.x + s.w);
    y1 = Math.max(y1, p.y + s.h);
  }
  return Number.isFinite(x0) ? { x: x0, y: y0, w: x1 - x0, h: y1 - y0 } : { x: 0, y: 0, w: 0, h: 0 };
}

function countOf(model: Model, groupId: string): string {
  let w = 0;
  for (const b of model.boxes.values()) if (b.kind === "workload" && (b.group === groupId || ancestors(model, b.id).includes(groupId))) w++;
  return w === 0 ? "" : `${w}`;
}

function nodesOf(model: Model, d: Drawing): MapNode[] {
  const { view: v, laid } = d;
  const topOf = (id: string) => {
    const a = [id, ...ancestors(model, id)];
    return a[a.length - 1] === id ? null : a[a.length - 1];
  };
  const out: MapNode[] = [];
  for (const g of v.groups) {
    const s = laid.size.get(g.id)!;
    out.push({ id: g.id, type: "group", position: laid.at.get(g.id)!, parentId: g.parent ?? undefined, data: { group: g, count: countOf(model, g.id), folds: true }, width: s.w, height: s.h, style: { width: s.w, height: s.h }, dragHandle: ".map-group-head", selectable: false, focusable: false, zIndex: g.parent === null ? 0 : 1, className: "map-group-node", ...(g.parent !== null ? { extent: EXTENT, expandParent: true } : {}) });
  }
  for (const b of v.boxes) {
    const s = laid.node.get(b.id)!;
    out.push({ id: b.id, type: "box", position: laid.at.get(b.id)!, parentId: b.group, data: { box: b, group: b.group, top: topOf(b.id) }, width: s.w, height: s.h, selectable: false, focusable: false, zIndex: CARD_Z, extent: EXTENT, expandParent: true });
  }
  for (const f of v.folded) {
    const s = laid.node.get(f.id)!;
    const p = v.parent.get(f.id) ?? null;
    out.push({ id: f.id, type: "folded", position: laid.at.get(f.id)!, parentId: p ?? undefined, data: { folded: f, top: topOf(f.id) }, width: s.w, height: s.h, selectable: false, focusable: false, zIndex: CARD_Z, ...(p !== null ? { extent: EXTENT, expandParent: true } : {}) });
  }
  for (const n of out) n.shiftedFrom = laid.shiftedFrom.get(n.id);
  return out;
}

// ---- The map. ----

export function MapFlow({ model, owner, space, scopeLine, lookbackS, selected, onSelect, empty }: Props) {
  const flow = useReactFlow<MapNode, FloatEdgeType>();
  const still = useReducedMotion();
  const keeper = useKeeper(owner, space);
  const doc = keeper.view;
  const [find, setFind] = useState("");
  const matches = useMemo(() => matchesOf(model, find), [model, find]);
  const keptSets = useMemo(() => ({ places: new Set(Object.keys(doc.places)), folded: new Set(doc.folded) }), [doc]);
  const folded = useMemo(() => foldedOf(model, keptSets, matches), [model, keptSets, matches]);
  const view = useMemo(() => visible(model, folded), [model, folded]);
  const kept = useMemo<Places>(() => new Map(Object.entries(doc.places)), [doc]);

  // The stage, and its aspect when first measured: ELK lays the map out to fill it.
  const stage = useRef<HTMLDivElement | null>(null);
  const [box, setBox] = useState<{ w: number; h: number } | null>(null);
  const watched = useRef<ResizeObserver | null>(null);
  const stageRef = useCallback((el: HTMLDivElement | null) => {
    stage.current = el;
    watched.current?.disconnect();
    watched.current = null;
    if (!el) return;
    const measure = () => {
      const r = el.getBoundingClientRect();
      if (r.width > 0 && r.height > 0) setBox({ w: Math.round(r.width), h: Math.round(r.height) });
    };
    measure();
    watched.current = new ResizeObserver(measure);
    watched.current.observe(el);
  }, []);
  // The stage's size as first measured, less the fit's margins: the layout is made to fill it.
  const firstBox = useRef<{ w: number; h: number } | null>(null);
  if (firstBox.current === null && box) firstBox.current = { w: Math.max(200, box.w - 2 * FIT_PAD), h: Math.max(160, box.h - 2 * FIT_PAD) };

  const titleWidth = useCallback((id: string) => groupTitleWidth(model.groups.get(id)?.title ?? id, countOf(model, id)), [model]);

  // The layout: of the view drawn and the places kept, once the places are read and the stage measured.
  const [drawing, setDrawing] = useState<Drawing | null>(null);
  const [failed, setFailed] = useState<string | null>(null);
  const ready = keeper.status !== "reading" && firstBox.current !== null;
  // Which places a layout was made from, in the order they were drawn: a layout of older places
  // than a drop's never puts the dropped node back.
  const seqOf = useRef(0);
  const seq = useMemo(() => {
    void doc;
    return ++seqOf.current;
  }, [doc]);
  useEffect(() => {
    if (!ready) return;
    let current = true;
    layout(view, kept, firstBox.current!, titleWidth)
      .then((laid) => {
        if (!current) return;
        const abs = absoluteOf(view, laid.at);
        setFailed(null);
        setDrawing({ view, laid, abs, bounds: boundsOf(view, laid, abs), seq });
      })
      .catch((e: unknown) => {
        if (!current) return;
        console.error("laying out the map", e);
        setFailed(e instanceof Error ? e.message : String(e));
      });
    return () => {
      current = false;
    };
  }, [ready, view, kept, titleWidth, seq]);

  // What arrives is faded in: a node not drawn before, once something was. It arrives once: the
  // mark is taken off when its fade is over.
  const seen = useRef<Set<string> | null>(null);
  const [arriving, setArriving] = useState<Set<string>>(() => new Set());
  useEffect(() => {
    if (!drawing) return;
    const ids = drawnIds(drawing.view);
    const was = seen.current;
    seen.current = new Set([...(was ?? []), ...ids]);
    const fresh = was === null || still ? [] : ids.filter((id) => !was.has(id));
    if (fresh.length > 0) setArriving(new Set(fresh));
  }, [drawing, still]);
  useEffect(() => {
    if (arriving.size === 0) return;
    const t = window.setTimeout(() => setArriving(new Set()), ARRIVE_MS);
    return () => window.clearTimeout(t);
  }, [arriving]);

  // The nodes React Flow draws. A layout made while a node is dragged waits for the drop; a node
  // moved by keys and not yet written stays where the keys put it.
  const made = useMemo(() => (drawing ? nodesOf(model, drawing) : []), [model, drawing]);
  const [nodes, setNodes] = useState<MapNode[]>([]);
  const dragging = useRef<{ from: Map<string, { x: number; y: number }> } | null>(null);
  const waiting = useRef<{ nodes: MapNode[]; seq: number } | null>(null);
  const nudged = useRef(new Map<string, { x: number; y: number }>());
  /** The nodes a drop put, and the places they are kept in: until a layout of those places comes, they stay where dropped. */
  const dropped = useRef<{ at: Map<string, { x: number; y: number }>; seq: number } | null>(null);
  const take = useCallback((next: MapNode[], made: number) => {
    if (dropped.current && made >= dropped.current.seq) dropped.current = null;
    const held = dropped.current?.at;
    setNodes((prev) => {
      const was = new Map(prev.map((n) => [n.id, n]));
      return next.map((n) => {
        const p = was.get(n.id);
        const over = nudged.current.get(n.id) ?? held?.get(n.id);
        const m = over ? { ...n, position: over } : n;
        return p?.measured ? ({ ...m, measured: p.measured } as MapNode) : m;
      });
    });
  }, []);
  useEffect(() => {
    const at = drawing?.seq ?? 0;
    if (dragging.current) waiting.current = { nodes: made, seq: at };
    else take(made, at);
  }, [made, take, drawing]);
  // Where a drag has put each node, as React Flow says it, before it is drawn: the drop reads it,
  // as the pointer's last move may not be drawn yet when it is let go.
  const live = useRef(new Map<string, { x: number; y: number }>());
  const onNodesChange = useCallback<OnNodesChange<MapNode>>((changes) => {
    if (dragging.current) for (const c of changes.getByType("position")) if (c.position) live.current.set(c.id, { ...c.position });
    setNodes((ns) => changes.applyTo(ns));
  }, []);
  const nodesNow = useRef(nodes);
  nodesNow.current = nodes;

  const edges = useMemo<FloatEdgeType[]>(() => (drawing ? drawing.view.edges.map((d) => ({ id: d.id, source: d.from, target: d.to, type: "float", data: { drawn: d }, zIndex: 2, selectable: false, focusable: false })) : []), [drawing]);

  // ---- Writing places. ----

  /**
   * The places of what is drawn now, for a move to fill where nothing is kept, and the groups folded
   * as the reader left them: a group Find unfolds is folded still, for Find's unfolding is not theirs.
   */
  const fillNow = useCallback((): Pick<Move, "fill" | "foldedNow"> => {
    const fill: NonNullable<Move["fill"]> = {};
    for (const n of nodesNow.current) fill[n.id] = { ...n.position, from: n.shiftedFrom };
    return { fill, foldedNow: [...foldedOf(model, keptSets)] };
  }, [model, keptSets]);

  const justDragged = useRef(false);
  const onDragStart = useCallback<OnNodeDrag<MapNode>>(() => {
    writeNudgesNow.current();
    live.current.clear();
    dragging.current = { from: new Map(nodesNow.current.map((n) => [n.id, { ...n.position }])) };
  }, []);
  const onDragStop = useCallback<OnNodeDrag<MapNode>>(() => {
    const began = dragging.current;
    dragging.current = null;
    if (!began) return;
    // Where the drop left each node: as React Flow last said, which may not be drawn yet.
    const last = new Map(live.current);
    live.current.clear();
    const at = (n: MapNode) => last.get(n.id) ?? n.position;
    // Every node the drag moved: the one dragged, and any its group's growth moved.
    const set: Record<string, { x: number; y: number }> = {};
    for (const n of nodesNow.current) {
      const f = began.from.get(n.id);
      const p = at(n);
      if (f && (Math.round(f.x) !== Math.round(p.x) || Math.round(f.y) !== Math.round(p.y))) set[n.id] = { x: Math.round(p.x), y: Math.round(p.y) };
    }
    if (last.size > 0) setNodes((ns) => ns.map((n) => (last.has(n.id) ? ({ ...n, position: last.get(n.id)! } as MapNode) : n)));
    if (Object.keys(set).length > 0) {
      justDragged.current = true;
      window.setTimeout(() => (justDragged.current = false), 0);
      // The places drawn next are of this move: a layout of any before it keeps these nodes where they were dropped.
      dropped.current = { at: new Map(Object.entries(set)), seq: seqOf.current + 1 };
      keeper.move({ set, ...fillNow() });
    }
    const w = waiting.current;
    waiting.current = null;
    if (w) take(w.nodes, w.seq);
  }, [keeper, fillNow, take]);

  // A node moved by keys: shown at once, written once no key has been pressed for a second.
  const nudgeTimer = useRef<number | null>(null);
  const writeNudges = useCallback(() => {
    if (nudgeTimer.current !== null) window.clearTimeout(nudgeTimer.current);
    nudgeTimer.current = null;
    const set = Object.fromEntries([...nudged.current].map(([id, p]) => [id, { x: Math.round(p.x), y: Math.round(p.y) }]));
    if (Object.keys(set).length === 0) return;
    keeper.move({ set, ...fillNow() });
    nudged.current.clear();
  }, [keeper, fillNow]);
  const writeNudgesNow = useRef(writeNudges);
  writeNudgesNow.current = writeNudges;
  useEffect(
    () => () => {
      writeNudgesNow.current();
    },
    [],
  );
  const nudge = useCallback((id: string, dx: number, dy: number) => {
    const n = nodesNow.current.find((m) => m.id === id);
    if (!n) return;
    const at = { x: Math.max(n.parentId ? PAD.left : -Infinity, n.position.x + dx), y: Math.max(n.parentId ? PAD.top : -Infinity, n.position.y + dy) };
    nudged.current.set(id, at);
    setNodes((ns) => ns.map((m) => (m.id === id ? ({ ...m, position: at } as MapNode) : m)));
    if (nudgeTimer.current !== null) window.clearTimeout(nudgeTimer.current);
    nudgeTimer.current = window.setTimeout(() => writeNudgesNow.current(), NUDGE_WRITE_MS);
  }, []);

  const [settling, setSettling] = useState(false);
  const settle = useCallback(() => {
    if (still) return;
    setSettling(true);
    window.setTimeout(() => setSettling(false), 320);
  }, [still]);
  const toggle = useCallback(
    (id: string) => {
      writeNudgesNow.current();
      settle();
      keeper.move({ fold: { id, on: !folded.has(id), idle: idleGroups(model).has(id) }, ...fillNow() });
      // Focus stays on what was folded or unfolded: its button in its new form.
      requestAnimationFrame(() => requestAnimationFrame(() => stage.current?.querySelector<HTMLElement>(`[data-node="${CSS.escape(id)}"]`)?.focus({ preventScroll: true })));
    },
    [keeper, folded, fillNow, model, settle],
  );
  const refit = useRef(true);
  const arrange = () => {
    settle();
    refit.current = true;
    writeNudgesNow.current();
    keeper.move({ clear: true });
  };

  // ---- The view: fitted to the box at first, after Arrange, and whenever the map is laid out
  // anew while the reader has not moved it since; and to what Find matches, as it is searched. ----

  const duration = still ? 0 : 240;
  /**
   * Fits a box of the map to the stage: whole and centred when it fits at the smallest zoom, else
   * from its top left, nothing empty above or left of it, and it pans; never above `most`.
   */
  const fitBox = useCallback(
    (b: { x: number; y: number; w: number; h: number }, ms: number, most = FIT_MOST) => {
      const el = stage.current;
      if (!el) return;
      const { w, h } = { w: el.clientWidth, h: el.clientHeight };
      if (b.w === 0 || b.h === 0 || w === 0 || h === 0) return;
      const zoom = Math.min(most, Math.max(MIN_ZOOM, Math.min((w - 2 * FIT_PAD) / b.w, (h - 2 * FIT_PAD) / b.h)));
      // A box larger than the stage at the smallest zoom, either way, starts at its top left, where its first group's title is.
      const whole = b.w * zoom <= w - 2 * FIT_PAD + 0.5 && b.h * zoom <= h - 2 * FIT_PAD + 0.5;
      const x = whole ? (w - b.w * zoom) / 2 - b.x * zoom : FIT_PAD - b.x * zoom;
      const y = whole ? (h - b.h * zoom) / 2 - b.y * zoom : FIT_PAD - b.y * zoom;
      void flow.setViewport({ x, y, zoom }, { duration: ms });
    },
    [flow],
  );
  const fit = useCallback((ms: number) => drawing && fitBox(drawing.bounds, ms), [drawing, fitBox]);
  /** Whether the reader has panned or zoomed since the view was last fitted. */
  const moved = useRef(false);
  const fittedTo = useRef<string | null>(null);
  useEffect(() => {
    if (!drawing || nodes.length === 0) return;
    const b = drawing.bounds;
    const key = `${b.x} ${b.y} ${b.w} ${b.h}`;
    // At first and after Arrange; and when the map is laid out anew (another V, a fold, a search)
    // into other bounds, unless the reader has moved the view since it was last fitted.
    const anew = drawing.laid.ran && key !== fittedTo.current && !moved.current;
    if (!refit.current && !anew) return;
    refit.current = false;
    fittedTo.current = key;
    moved.current = false;
    if (!find.trim()) fit(0);
  }, [drawing, nodes.length, fit, find]);

  // What Find matches is drawn in view without another key, once the groups it unfolds are laid
  // out: the whole map when it fits, else the matches. Frames have titles and places too.
  const searched = useRef<string | null>(null);
  const found = useMemo(() => [...matches].filter((id) => view.labels.has(id)).sort((a, b) => view.labels.get(a)!.localeCompare(view.labels.get(b)!) || a.localeCompare(b)), [matches, view]);
  useEffect(() => {
    const q = find.trim();
    if (!drawing || drawing.view !== view || nodes.length === 0) return;
    if (q === "") {
      searched.current = null;
      return;
    }
    const key = `${q} ${found.join(",")}`;
    if (searched.current !== key && found.length > 0) {
      searched.current = key;
      const el = stage.current;
      const b = drawing.bounds;
      const whole = el !== null && Math.min((el.clientWidth - 2 * FIT_PAD) / b.w, (el.clientHeight - 2 * FIT_PAD) / b.h) >= MIN_ZOOM;
      if (whole) fitBox(b, 0);
      else {
        let [x0, y0, x1, y1] = [Infinity, Infinity, -Infinity, -Infinity];
        for (const id of found) {
          const p = drawing.abs.get(id)!;
          const s = drawing.laid.node.get(id) ?? drawing.laid.size.get(id) ?? { w: 0, h: 0 };
          [x0, y0, x1, y1] = [Math.min(x0, p.x), Math.min(y0, p.y), Math.max(x1, p.x + s.w), Math.max(y1, p.y + s.h)];
        }
        fitBox({ x: x0, y: y0, w: x1 - x0, h: y1 - y0 }, 0, Math.max(MIN_ZOOM, flow.getViewport().zoom));
      }
      fittedTo.current = `${b.x} ${b.y} ${b.w} ${b.h}`;
      moved.current = false;
    }
  }, [drawing, view, find, found, nodes.length, fitBox, flow]);

  const viewport = useViewport();
  const transform = [viewport.x, viewport.y, viewport.zoom] as const;
  const zoom = viewport.zoom;
  // The minimap is shown whenever the view does not hold the whole map.
  const holdsAll = (() => {
    const el = stage.current;
    if (!drawing || !el) return true;
    const b = drawing.bounds;
    const [tx, ty, z] = transform;
    return b.x * z + tx >= -1 && b.y * z + ty >= -1 && (b.x + b.w) * z + tx <= el.clientWidth + 1 && (b.y + b.h) * z + ty <= el.clientHeight + 1;
  })();

  // ---- Reading: selection, the keyboard's walk, focus brought into view. ----

  const selectedId = useMemo(() => {
    if (!selected || !drawing) return null;
    const id = workloadId(selected);
    if (drawing.view.parent.has(id)) return id;
    // Inside a folded group: the folded node stands for it.
    return ancestors(model, id).reverse().find((g) => drawing.view.folded.some((f) => f.id === g)) ?? null;
  }, [selected, drawing, model]);
  const near = useMemo(() => (selectedId && drawing ? new Set([selectedId, ...(drawing.view.neighbours.get(selectedId) ?? [])]) : null), [selectedId, drawing]);

  /** Brings a node into the view when it is not, and gives it focus once it is drawn. */
  const showNode = useCallback(
    (id: string, focus: boolean) => {
      const el = stage.current;
      if (!drawing || !el) return;
      const p = drawing.abs.get(id);
      const s = drawing.laid.node.get(id) ?? drawing.laid.size.get(id);
      if (!p || !s) return;
      const { x: tx, y: ty, zoom: z } = flow.getViewport();
      const pad = 40;
      // Panned only as far as it takes to bring the node in, so that the map is not pulled off the stage.
      const [x0, y0, x1, y1] = [p.x * z + tx, p.y * z + ty, (p.x + s.w) * z + tx, (p.y + s.h) * z + ty];
      const [W, H] = [el.clientWidth, el.clientHeight];
      const dx = x0 < pad ? pad - x0 : x1 > W - pad ? Math.max(pad - x0, W - pad - x1) : 0;
      const dy = y0 < pad ? pad - y0 : y1 > H - pad ? Math.max(pad - y0, H - pad - y1) : 0;
      if (dx !== 0 || dy !== 0) void flow.setViewport({ x: tx + dx, y: ty + dy, zoom: z }, { duration: focus ? 0 : duration });
      if (!focus) return;
      let tries = 0;
      const again = () => {
        const found = el.querySelector<HTMLElement>(`[data-node="${CSS.escape(id)}"]`);
        if (found) {
          walk.current.moving = true;
          found.focus({ preventScroll: true });
          walk.current.moving = false;
        } else if (++tries < 30) requestAnimationFrame(again);
      };
      again();
    },
    [drawing, flow, duration],
  );

  useEffect(() => {
    if (selectedId) requestAnimationFrame(() => showNode(selectedId, false));
    // Only when the selection changes: the reader's own panning is left alone otherwise.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selectedId]);

  const walk = useRef<{ anchor: string; at: number; moving: boolean }>({ anchor: "", at: -1, moving: false });
  const lastMatch = useRef("");
  const [wanted, setWanted] = useState<string | null>(null);
  const visitMatch = (step: 1 | -1) => {
    if (!found.length) return;
    const i = found.indexOf(lastMatch.current);
    const start = i < 0 && step < 0 ? 0 : i;
    const id = found[(start + step + found.length) % found.length];
    lastMatch.current = id;
    setWanted(id);
  };
  // Enter can arrive before Find has finished unfolding and laying out the match's group.
  useEffect(() => {
    if (!wanted || !drawing || drawing.view !== view || !drawing.abs.has(wanted) || !nodes.length) return;
    const frame = requestAnimationFrame(() => {
      walk.current = { anchor: wanted, at: -1, moving: false };
      showNode(wanted, true);
      setWanted(null);
    });
    return () => cancelAnimationFrame(frame);
  }, [wanted, drawing, view, nodes.length, showNode]);

  const [said, setSaid] = useState("");
  const labels = drawing?.view.labels ?? new Map<string, string>();
  const nodeKeys = (e: KeyboardEvent<HTMLElement>, id: string) => {
    if (!drawing || e.ctrlKey || e.metaKey || e.altKey) return;
    const label = (n: string) => drawing.view.labels.get(n) ?? n;
    const isGroupFrame = drawing.view.groups.some((g) => g.id === id);
    if (e.key === "f" || e.key === "F") {
      e.preventDefault();
      e.stopPropagation();
      const box = model.boxes.get(id);
      toggle(box ? box.group : id);
      return;
    }
    if (e.shiftKey && e.key.startsWith("Arrow")) {
      e.preventDefault();
      e.stopPropagation();
      const [dx, dy] = { ArrowRight: [1, 0], ArrowLeft: [-1, 0], ArrowDown: [0, 1], ArrowUp: [0, -1] }[e.key as "ArrowUp"] ?? [0, 0];
      nudge(id, dx * NUDGE, dy * NUDGE);
      setSaid(`${label(id)} moved`);
      return;
    }
    if (e.key === "Enter" || e.key === " ") {
      // A workload opens, and a folded group unfolds, by their buttons' own click.
      walk.current = { anchor: id, at: -1, moving: false };
      return;
    }
    if (isGroupFrame) return;
    // The walk begins at the node first walked from, and goes on from there until another is chosen.
    const anchor = walk.current.anchor || id;
    walk.current.anchor = anchor;
    const list = drawing.view.neighbours.get(anchor) ?? [];
    let next: number | null = null;
    if (e.key === "ArrowRight" || e.key === "ArrowDown") next = list.length ? (walk.current.at + 1) % list.length : null;
    else if (e.key === "ArrowLeft" || e.key === "ArrowUp") next = list.length ? (walk.current.at - 1 + list.length) % list.length : null;
    else if (e.key === "Home") {
      e.preventDefault();
      e.stopPropagation();
      walk.current.at = -1;
      showNode(anchor, true);
      setSaid(`Back at ${label(anchor)}`);
      return;
    } else return;
    e.preventDefault();
    e.stopPropagation();
    if (next === null) {
      setSaid(`${label(anchor)} has no neighbour drawn`);
      return;
    }
    walk.current.at = next;
    showNode(list[next], true);
    setSaid(`${label(list[next])}, neighbour ${next + 1} of ${list.length} of ${label(anchor)}`);
  };
  const keysNow = useRef(nodeKeys);
  keysNow.current = nodeKeys;

  // The node under the pointer and the one with focus: their edges are drawn bright, as the selected one's.
  const [hoverId, setHoverId] = useState<string | null>(null);
  const [focusId, setFocusId] = useState<string | null>(null);
  const hot = useMemo(() => new Set([selectedId, hoverId, focusId].filter((x): x is string => x !== null && drawing !== null && drawing.view.parent.has(x))), [selectedId, hoverId, focusId, drawing]);
  const ends = useMemo(() => new Set([...hot].flatMap((id) => drawing?.view.neighbours.get(id) ?? [])), [hot, drawing]);
  const dense = (drawing?.view.edges.length ?? 0) > DENSE;
  // Layers: groups' frames, the edges at rest, the bright edges over them, and the cards over all.
  const flowEdges = useMemo(() => edges.map((e) => (hot.has(e.source) || hot.has(e.target) ? { ...e, zIndex: HOT_EDGE_Z } : e)), [edges, hot]);

  const shared = useMemo<Shared>(
    () => ({
      selectedId,
      near,
      hot,
      ends,
      dense,
      hover: setHoverId,
      matches,
      arriving,
      neighbours: drawing?.view.neighbours ?? new Map(),
      labels,
      lookbackMin: Math.round(lookbackS / 60),
      open(id) {
        if (justDragged.current) return;
        const b = model.boxes.get(id);
        walk.current = { anchor: id, at: -1, moving: false };
        if (b?.key) onSelect(b.key);
      },
      keys: (e, id) => keysNow.current(e, id),
      focused(id) {
        setFocusId(id);
        if (id !== null && !walk.current.moving) walk.current = { anchor: id, at: -1, moving: false };
      },
      toggle,
    }),
    [selectedId, near, hot, ends, dense, matches, arriving, drawing, labels, lookbackS, model, onSelect, toggle],
  );

  const stageKeys = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.target !== e.currentTarget || e.ctrlKey || e.metaKey || e.altKey) return;
    const v = flow.getViewport();
    const step = 80;
    const act: Record<string, () => void> = {
      ArrowRight: () => void flow.setViewport({ ...v, x: v.x - step }),
      ArrowLeft: () => void flow.setViewport({ ...v, x: v.x + step }),
      ArrowDown: () => void flow.setViewport({ ...v, y: v.y - step }),
      ArrowUp: () => void flow.setViewport({ ...v, y: v.y + step }),
      "+": () => void flow.zoomIn({ duration }),
      "=": () => void flow.zoomIn({ duration }),
      "-": () => void flow.zoomOut({ duration }),
      "0": () => void flow.zoomTo(1, { duration }),
    };
    if (act[e.key]) {
      e.preventDefault();
      act[e.key]();
    }
  };

  const arrowId = `map-arrow-${useId().replace(/[^a-zA-Z0-9_-]/g, "")}`;
  const marks = useMemo(() => ({ arrow: arrowId, agent: `${arrowId}-agent` }), [arrowId]);
  const laying = !failed && (drawing === null || drawing.view !== view || drawing.laid === null);
  const nothing = model.boxes.size === 0;
  const lookbackMin = Math.round(lookbackS / 60);

  return (
    <div className={`map-flow${settling ? " settling" : ""}`}>
      <div className="map-tools">
        <ul className="hosts map-hosts" aria-label="Hosts and their agents at this time">
          {model.hosts.map((h) => (
            <li key={h.authority} className={h.missing ? "unsurveyed" : undefined}>
              <span className="swatch" aria-hidden="true" />
              <strong>{h.title}</strong> {h.missing ? `not seen: ${h.missing}` : "watched"}
            </li>
          ))}
        </ul>
        {scopeLine && <span className="map-scope">{scopeLine}</span>}
        <span className="map-find">
          <label htmlFor="map-find">Find on the map</label>
          <input
            id="map-find"
            type="search"
            value={find}
            onChange={(e) => {
              lastMatch.current = "";
              setWanted(null);
              setFind(e.target.value);
            }}
            onKeyDown={(e) => {
              if (e.key !== "Enter" || !found.length) return;
              e.preventDefault();
              visitMatch(e.shiftKey ? -1 : 1);
            }}
            aria-describedby="map-find-help"
            autoComplete="off"
          />
          <span id="map-find-help" className="sr-only">
            Enter goes to the next match. Shift and Enter go to the previous match.
          </span>
          {find.trim() && <span data-testid="map-found">{found.length} {found.length === 1 ? "match" : "matches"}</span>}
          {found.length > 1 && <>
            <button type="button" className="map-button" aria-label="Previous match" title="Previous match" onClick={() => visitMatch(-1)}>‹</button>
            <button type="button" className="map-button" aria-label="Next match" title="Next match" onClick={() => visitMatch(1)}>›</button>
          </>}
        </span>
        <button type="button" className="map-button" onClick={arrange} disabled={nothing} title="Lay the map out again, forgetting every place and fold kept">
          Arrange
        </button>
      </div>
      {((empty && !nothing) || model.hiddenOnly > 0) && (
        <p className="map-notes quiet">
          {empty && !nothing && <span className="empty">{empty}</span>}
          {model.hiddenOnly > 0 && (
            <span className="hidden-note">
              {model.hiddenOnly} {model.hiddenOnly === 1 ? "workload has" : "workloads have"} connections only with node agents, which are hidden.
            </span>
          )}
        </p>
      )}
      <div
        className="map-stage"
        ref={stageRef}
        tabIndex={0}
        role="group"
        aria-label="The map. Arrow keys move it, plus and minus zoom, 0 is its actual size. Tab reaches the workloads in view; the search above the map reaches any node by its name, address or group, and Enter there goes to it. On a node, the arrow keys walk its neighbours, Home comes back to it, Enter opens it, Shift and an arrow move it, and f folds its group."
        aria-busy={laying && !nothing}
        onKeyDown={stageKeys}
        data-laid-ms={drawing?.laid.ms}
        data-ran={drawing ? String(drawing.laid.ran) : undefined}
        data-zoom={zoom.toFixed(5)}
        data-folded={drawing ? drawing.view.folded.map((f) => f.id).join("\n") : undefined}
      >
        <svg className="map-defs" width="0" height="0" aria-hidden="true" focusable="false">
          <defs>
            <marker id={marks.arrow} viewBox="0 0 10 10" refX="9" refY="5" markerUnits="userSpaceOnUse" markerWidth="9" markerHeight="9" orient="auto-start-reverse">
              <path d="M0,0 L10,5 L0,10 z" className="map-arrowhead" />
            </marker>
            <marker id={marks.agent} viewBox="0 0 10 10" refX="9" refY="5" markerUnits="userSpaceOnUse" markerWidth="9" markerHeight="9" orient="auto-start-reverse">
              <path d="M0,0 L10,5 L0,10 z" className="map-arrowhead agent" />
            </marker>
          </defs>
        </svg>
        {failed && (
          <p className="problem map-said" role="alert">
            The map could not be laid out: {failed}
          </p>
        )}
        {nothing && <p className="map-said empty">{empty ?? `Nothing ran in the last ${lookbackMin} minutes before this time.`}</p>}
        {!nothing && (
          <MapContext.Provider value={shared}>
            <ArrowContext.Provider value={marks}>
              <ReactFlow<MapNode, FloatEdgeType>
                nodes={nodes}
                edges={flowEdges}
                onNodesChange={onNodesChange}
                nodeTypes={nodeTypes}
                edgeTypes={edgeTypes}
                onNodeDragStart={onDragStart}
                onNodeDragStop={onDragStop}
                minZoom={MIN_ZOOM}
                maxZoom={MAX_ZOOM}
                zIndexMode="manual"
                onlyRenderVisibleElements
                nodesDraggable
                nodeDragThreshold={4}
                autoPanOnNodeDrag
                nodesConnectable={false}
                nodesFocusable={false}
                edgesFocusable={false}
                elementsSelectable={false}
                disableKeyboardA11y
                panOnDrag
                panOnScroll
                zoomOnScroll={false}
                zoomOnPinch
                zoomOnDoubleClick={false}
                preventScrolling
                deleteKeyCode={null}
                selectionKeyCode={null}
                multiSelectionKeyCode={null}
                attributionPosition="bottom-left"
                onMoveStart={(e) => {
                  // The reader's own pan or zoom: the view is theirs until it is fitted again.
                  if (e) moved.current = true;
                }}
              >
                <Panel position="top-right" className="map-view">
                  <button type="button" aria-label="Zoom in" aria-keyshortcuts="+" onClick={() => void flow.zoomIn({ duration })}>
                    +
                  </button>
                  <button type="button" aria-label="Zoom out" aria-keyshortcuts="-" onClick={() => void flow.zoomOut({ duration })} disabled={zoom <= MIN_ZOOM + 0.001}>
                    −
                  </button>
                  <button type="button" onClick={() => fit(duration)}>
                    Fit
                  </button>
                </Panel>
                {!holdsAll && <MiniMap className="map-minimap" position="bottom-right" style={{ width: 176, height: 116 }} pannable zoomable ariaLabel="The whole map: the box is the part shown" bgColor="#10151d" nodeColor={minimapColour} nodeStrokeColor={minimapStroke} nodeBorderRadius={2} maskColor="rgba(5, 8, 12, 0.6)" maskStrokeColor="rgba(160, 200, 255, 0.75)" maskStrokeWidth={1.5} />}
              </ReactFlow>
            </ArrowContext.Provider>
          </MapContext.Provider>
        )}
        {/* What is kept, said over the stage's foot: its words come and go without moving the map. */}
        <p className="map-kept" role="status" data-testid="map-kept">
          {keeper.words ?? ""}
        </p>
        <p className="sr-only" aria-live="polite" data-testid="map-said">
          {said}
        </p>
      </div>
    </div>
  );
}

const minimapColour = (n: FlowNode) => (n.type === "group" ? "rgba(120, 170, 255, 0.04)" : n.type === "folded" ? "#33465f" : "#4a6f96");
const minimapStroke = (n: FlowNode) => (n.type === "group" ? "rgba(120, 170, 255, 0.35)" : "transparent");
