// `living-drawing`: the app drawn as its parts on a glass stage, on React Flow.
//
// - A part is drawn where its document places it: a card with its title, its first figure large
//   and the rest small. Its border and glow are its health's colour when it has a workload or a
//   threshold, violet when its first figure's tone is traffic, and the rule's colour otherwise.
//   A part with no figure shows its name and its workload's state, and no number.
// - An edge of the document whose rate has a value above 0 carries moving dots, in the rate's
//   tone, as many and as fast as dash/drawing.ts's dotsOf says. A rate of 0 says "0/s"; a rate
//   with no value says why; an edge with no rate has no dots.
// - The map's edges between the parts drawn are joined on whole workload keys (dash/drawing.ts's
//   joined), from the snapshot's own map answer: a pair the document does not list is a quiet
//   line with its count, never with dots, 100 at most.
// - A part is a button, the one tab stop of its node, named with its state and figures. A click
//   opens its `opens` panels in the board's drawer.
// - The view fits the drawing to the panel, 24 px from its edges and up to 1.6 times its size, so
//   that the parts fill the stage; and pans and zooms. On a stage narrower than 640 px it is never
//   fitted smaller than a card's smallest text at 11 px: the stage pans to the rest. With reduced
//   motion, asked at load or while the page is open, no dot moves, each edge says its rate in
//   words, and the view jumps.
//
// Positions come from the document's options alone: the nodes are made from them at each
// snapshot. In edit mode a part is placed by hand, by the arrow keys (10 a press, 1 with Shift),
// or by "Arrange", ELK's layered layout from left to right, fitted within 0 to 10,000; each place
// is written to the newest revision by the part's id (board/drafting.ts's `[part=ID]`), only the
// numbers the gesture changed, as whole numbers, and shown at once. Arrange is one change, made
// only if the draft is still as it was when it began. Outside edit mode nothing moves.
// - The check's problems under a part, a figure or an edge are said there, in place of what they
//   refuse: a part the project lacks has no value, no health and no dots.

import { Handle, Panel as FlowPanel, Position, ReactFlow, ReactFlowProvider, getBezierPath, useReactFlow, type Edge as FlowEdge, type EdgeProps, type Node as FlowNode, type NodeProps, type OnNodeDrag, type OnNodesChange } from "@xyflow/react";
import "@xyflow/react/style.css";
import { createContext, memo, useCallback, useContext, useEffect, useId, useMemo, useRef, useState, type KeyboardEvent, type MouseEvent, type ReactNode } from "react";
import { DraftingContext, itemKey } from "../board/drafting";
import { PanelTitles } from "../board/Drawer";
import { FigureField, NumberField, Said, SelectField } from "../board/fields";
import { StateIcon } from "../board/StateIcon";
import { elk } from "../elk";
import type { Project } from "../types";
import type { Figure } from "../dash/document";
import { dotsOf, fitPlaces, joined, leftWords, listed, pairKey, pairWords, unsureWords, type Pair } from "../dash/drawing";
import { health, type Reading, type State } from "../dash/figures";
import { TONE, WORD, toneOf, useReducedMotion, type Tone } from "../dash/palette";
import { checkedAt, figureOf, partsOf, readFigure, stated, type PartsAt } from "../dash/readings";
import type { OptionsProps, PanelType, RenderProps, Snapshot } from "../dash/registry";
import { SCHEMAS } from "../dash/schemas.gen";
import { byUnit } from "../format";
import "./living-drawing.css";

export interface DrawingOptions {
  parts: { part: string; x: number; y: number; figures: Figure[]; opens: string[] }[];
  edges: { from_part: string; to_part: string; rate: Figure | null }[];
}

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
const names = (v: unknown): v is string[] => Array.isArray(v) && v.every((s) => typeof s === "string");

function options(raw: unknown): { options: DrawingOptions } | { why: string } {
  if (!isObject(raw) || !Array.isArray(raw.parts)) return { why: "a drawing's options are an object with its parts, a list" };
  if (raw.parts.length > 200) return { why: "a drawing draws at most 200 parts" };
  const parts: DrawingOptions["parts"] = [];
  for (const [i, p] of raw.parts.entries()) {
    if (!isObject(p) || typeof p.part !== "string") return { why: `part ${i + 1} names no part` };
    if (typeof p.x !== "number" || typeof p.y !== "number") return { why: `part ${p.part} has no place: x and y are numbers` };
    const figures: Figure[] = [];
    if (p.figures !== undefined) {
      if (!Array.isArray(p.figures) || p.figures.length > 8) return { why: `part ${p.part}'s figures are a list of at most 8` };
      for (const [j, f] of p.figures.entries()) {
        const read = figureOf(f, `part ${p.part}'s figure ${j + 1}`);
        if (typeof read === "string") return { why: read };
        figures.push(read);
      }
    }
    if (p.opens !== undefined && !names(p.opens)) return { why: `part ${p.part}'s opens is not a list of panel ids` };
    parts.push({ part: p.part, x: p.x, y: p.y, figures, opens: (p.opens as string[] | undefined) ?? [] });
  }
  const edges: DrawingOptions["edges"] = [];
  if (raw.edges !== undefined) {
    if (!Array.isArray(raw.edges) || raw.edges.length > 400) return { why: "a drawing's edges are a list of at most 400" };
    for (const [i, e] of raw.edges.entries()) {
      if (!isObject(e) || typeof e.from_part !== "string" || typeof e.to_part !== "string") return { why: `edge ${i + 1} names no from_part and to_part` };
      let rate: Figure | null = null;
      if (e.rate !== undefined) {
        const read = figureOf(e.rate, `edge ${e.from_part} to ${e.to_part}'s rate`);
        if (typeof read === "string") return { why: read };
        rate = read;
      }
      edges.push({ from_part: e.from_part, to_part: e.to_part, rate });
    }
  }
  return { options: { parts, edges } };
}

// ---- What is drawn, read from one snapshot. ----

/** What a part's border and glow wear: its health's state, violet, or the rule's colour. */
type Wears = State | "traffic" | "rule";

interface DrawnFigure {
  at: string;
  label: string;
  reading: Reading;
  tone: Tone;
  /** Its value in its unit, or its why. */
  text: string;
}

interface DrawnPart {
  id: string;
  name: string;
  state: State;
  wears: Wears;
  figures: DrawnFigure[];
  /** For a part with no figure: its workload's state, in words, or what is known of it. */
  bare: string | null;
  notes: string[];
  opens: string[];
  /** Its name for a screen reader: its state, figures, notes and what it opens. */
  says: string;
}

interface DrawnEdge {
  key: string;
  from: string;
  to: string;
  of: "document" | "map";
  directed: boolean;
  /** The rate's dots and colour, when it has a value above 0. */
  dots: { count: number; seconds: number; colour: string } | null;
  /** Said on the edge whatever the motion: "0/s", a rate's why, or a map pair's count. */
  label: string | null;
  /** Said on the edge when the dots do not move: the rate in words. */
  still: string | null;
  /** Everything known of it, in words. */
  words: string;
  figure: { at: string; reading: Reading } | null;
}

interface Drawn {
  parts: DrawnPart[];
  places: Map<string, { x: number; y: number }>;
  edges: DrawnEdge[];
  said: string[];
  /** The check's words said in place, on a part, a figure or an edge: told to the panel, not listed again under the drawing. */
  inPlace: string[];
  values: number;
}

const sentence = (text: string) => text.charAt(0).toUpperCase() + text.slice(1);
const valueText = (r: Reading, f: Figure) => (r.value === null ? (r.why ?? "no value") : byUnit(r.value, f.unit));
/** A rate in words: "2.50/s", and "0/s" at 0, whatever its unit. */
const rateText = (value: number, unit: string | undefined) => (value === 0 ? "0/s" : byUnit(value, unit));
/** A figure's own state, for a screen reader, when it wears one other than fine: " (slow, over 1.00 s)". */
const ownState = (r: Reading, f: Figure) => {
  const words = r.state === "slow" || r.state === "failing" ? stated(r, f) : null;
  return words === null ? "" : ` (${words})`;
};
/** The key of the map's evidence for a pair: its direction when known, its ends in id order when not. */
const evidenceKey = (from: string, to: string, directed: boolean) => (directed ? pairKey(from, to) : `${pairKey(...((from < to ? [from, to] : [to, from]) as [string, string]))}~`);

function drawnOf(o: DrawingOptions, snapshot: Snapshot, map: PartsAt | { why: string }, titles: ReadonlyMap<string, string>): Drawn {
  const panel = snapshot.panel.id;
  const said: string[] = [];
  const inPlace = new Set<string>();
  if ("why" in map) said.push(map.why);
  const onMap = "why" in map ? new Map() : new Map(map.parts.map((p) => [p.id, p]));
  const here = new Set(o.parts.map((p) => p.part));
  const listedPairs = new Set(o.edges.map((e) => pairKey(e.from_part, e.to_part)));
  const join = "why" in map ? null : joined(map, snapshot.project, [...here], listedPairs);
  let values = 0;
  // A part that reads nothing, and why: one the pinned project does not have, whatever the check
  // said or could not say, and one whose entry or id the check refused. A problem at another of
  // its fields (its place, what it opens) is of that field alone; its figures say their own.
  const partRefused = new Map<string, string>();
  o.parts.forEach((p, i) => {
    const entry = snapshot.problems.filter((q) => new RegExp(`^/panels/\\d+/options/parts/${i}$`).test(q.at)).map((q) => q.why);
    const id = checkedAt(snapshot, `/parts/${i}/part`);
    const absent = snapshot.project.parts.some((q) => q.id === p.part) ? null : `the project has no part ${p.part} at version ${snapshot.projectVersion}`;
    const said = [...entry, ...(id === null ? [] : [id])];
    const why = said.length > 0 ? said.join("; ") : absent;
    if (why !== null && !partRefused.has(p.part)) partRefused.set(p.part, why);
  });
  const refused = (why: string): Reading => {
    inPlace.add(why);
    return { value: null, state: "unknown", incomplete: false, why };
  };

  const places = new Map<string, { x: number; y: number }>();
  const parts = o.parts.map((p, i): DrawnPart => {
    places.set(p.part, { x: p.x, y: p.y });
    const part = snapshot.project.parts.find((q) => q.id === p.part);
    const name = part?.title || p.part;
    // A part the check refused reads nothing: each figure says the check's words, and its health is not known.
    const own = partRefused.get(p.part) ?? null;
    const readings = p.figures.map((f, j) => {
      const why = checkedAt(snapshot, `/parts/${i}/figures/${j}`) ?? own;
      return why !== null ? refused(why) : readFigure(f, snapshot);
    });
    values += readings.filter((r) => r.value !== null).length;
    const seen = own === null ? (onMap.get(p.part) ?? null) : null;
    // A workload the map could not be read for is not known: it never counts as fine.
    const workload = seen !== null && seen.is === "workload" ? seen.state : "why" in map && part?.workload !== undefined ? "not known" : null;
    const state = own !== null ? "unknown" : health(readings, workload);
    const threshold = p.figures.some((f) => typeof f.slow_above === "number" || typeof f.failing_above === "number");
    const wears: Wears = part?.workload !== undefined || threshold ? state : p.figures[0]?.tone === "traffic" ? "traffic" : "rule";
    const figures = p.figures.map((f, i): DrawnFigure => ({ at: `${panel}/${p.part}/${i}`, label: f.label ?? "", reading: readings[i], tone: toneOf(readings[i], f), text: valueText(readings[i], f) }));
    let bare: string | null = null;
    let onTheMap: string | null = null;
    if (part === undefined) onTheMap = `the project has no part ${p.part} at version ${snapshot.projectVersion}`;
    else if (part.workload !== undefined) onTheMap = seen?.is === "workload" ? (seen.state === "running" || seen.why === null ? `${seen.state ?? "not known"} on the map` : `${seen.state ?? "not known"} on the map: ${seen.why}`) : "why" in map ? `not known: ${map.why}` : "not on the map at V";
    if (p.figures.length === 0) bare = own !== null ? refused(own).why : part?.workload === undefined ? (part?.source !== undefined ? "a telemetry source, with no figure" : "nothing is known of it") : seen?.is === "workload" ? (seen.state ?? "not known") : "not known";
    const notes: string[] = [];
    if (part === undefined) notes.push(onTheMap!);
    if (seen?.edges === "not seen" || seen?.edges === "partly seen") notes.push("its hosts cannot see all of its connections");
    const unsure = own === null ? (join?.unsure.get(p.part) ?? 0) : 0;
    if (unsure > 0) notes.push(unsureWords(unsure));
    // Its name says what the card shows, in the card's order: the first figure's value, then its
    // label; each other figure's label, then its value; a figure with no value, its label and its
    // why. A figure that wears a state of its own says it after its value.
    const read = figures.map((f, i) => (f.reading.value === null ? [f.label, f.text].filter(Boolean).join(": ") : `${(i === 0 ? [f.text, f.label] : [f.label, f.text]).filter(Boolean).join(" ")}${ownState(f.reading, p.figures[i])}`));
    const what = read.length > 0 ? read.join(", ") : part?.workload !== undefined && own === null ? onTheMap! : bare!;
    const opens = p.opens.map((id) => titles.get(id) || id);
    // A part that wears its health says its state; one in violet or the rule's colour has none to say.
    const word = wears === "traffic" || wears === "rule" ? "" : `${WORD[state]}, `;
    const says = [`${name}: ${word}${what}.`, ...notes.filter((n) => n !== what).map((n) => `${sentence(n)}.`), ...(opens.length > 0 ? [`Opens ${listed(opens)}.`] : [])].join(" ");
    return { id: p.part, name, state, wears, figures, bare, notes, opens: p.opens, says };
  });

  const edges: DrawnEdge[] = [];
  const seenKeys = new Map<string, number>();
  const keyOf = (from: string, to: string) => {
    const k = pairKey(from, to);
    const n = seenKeys.get(k) ?? 0;
    seenKeys.set(k, n + 1);
    return n === 0 ? k : `${k}#${n + 1}`;
  };
  const lookback = "why" in map ? 300 : map.lookbackS;
  // The map's evidence by its direction: a document's edge from A to B takes what is known to go
  // from A to B, and what is seen between them with no direction; never what goes from B to A.
  // Each observation is said on one edge only, and first on the document's: a directed one on the
  // first edge of its direction, one with no direction on the first edge between its parts, either
  // way, said as direction not known. Only what no document edge lists is drawn apart, within
  // joined's bound (MAP_PAIRS), with the count of what is not drawn said.
  const onMapPair = new Map((join?.pairs ?? []).map((p) => [evidenceKey(p.from, p.to, p.directed), p]));
  const told = new Set<Pair>();
  const tell = (p: Pair | undefined) => {
    if (p === undefined || told.has(p)) return [];
    told.add(p);
    return [p];
  };
  const missing: string[] = [];
  for (const [k, e] of o.edges.entries()) {
    if (!here.has(e.from_part) || !here.has(e.to_part)) {
      missing.push(pairKey(e.from_part, e.to_part));
      continue;
    }
    const key = keyOf(e.from_part, e.to_part);
    const pairs = [...tell(onMapPair.get(evidenceKey(e.from_part, e.to_part, true))), ...tell(onMapPair.get(evidenceKey(e.from_part, e.to_part, false)))];
    const between = `${e.from_part} to ${e.to_part}`;
    const mapSays = pairs.length > 0 ? `; on the map, ${pairs.map((p) => pairWords(p, lookback)).join("; and ")}` : "";
    if (e.rate === null) {
      edges.push({ key, from: e.from_part, to: e.to_part, of: "document", directed: true, dots: null, label: null, still: null, words: `${between}${mapSays}`, figure: null });
      continue;
    }
    // A rate the check refused, or of an edge whose end it refused, reads nothing and carries no dots.
    const why = checkedAt(snapshot, `/edges/${k}`) ?? partRefused.get(e.from_part) ?? partRefused.get(e.to_part) ?? null;
    const reading = why !== null ? refused(why) : readFigure(e.rate, snapshot);
    const figure = { at: `${panel}/${key}/rate`, reading };
    if (reading.value === null) {
      edges.push({ key, from: e.from_part, to: e.to_part, of: "document", directed: true, dots: null, label: reading.why ?? "no value", still: null, words: `${between}: its rate has no value: ${reading.why ?? "no value"}${mapSays}`, figure });
      continue;
    }
    values += 1;
    const words = rateText(reading.value, e.rate.unit);
    const moving = reading.value > 0 ? { ...dotsOf(reading.value), colour: TONE[toneOf(reading, e.rate)] } : null;
    edges.push({ key, from: e.from_part, to: e.to_part, of: "document", directed: true, dots: moving, label: moving === null ? words : null, still: moving === null ? null : words, words: `${between}: ${words}${ownState(reading, e.rate)}${mapSays}`, figure });
  }
  if (missing.length > 0) said.push(`${missing.length.toLocaleString("en-US")} edge${missing.length === 1 ? " names a part" : "s name parts"} not drawn here: ${missing.slice(0, 5).join(", ")}${missing.length > 5 ? ", …" : ""}`);
  for (const pair of join?.pairs ?? []) {
    if (told.has(pair)) continue;
    edges.push(mapEdge(pair, keyOf(pair.from, pair.to), lookback));
  }
  if (join !== null && join.left > 0) said.push(leftWords(join.left));
  const absent = o.parts.filter((p) => !snapshot.project.parts.some((q) => q.id === p.part)).length;
  if (absent > 0) said.push(`${absent.toLocaleString("en-US")} part${absent === 1 ? " is" : "s are"} not in the project at version ${snapshot.projectVersion}`);
  return { parts, places, edges, said, inPlace: [...inPlace], values };
}

function mapEdge(pair: Pair, key: string, lookback: number): DrawnEdge {
  return { key, from: pair.from, to: pair.to, of: "map", directed: pair.directed, dots: null, label: (pair.open + pair.possible).toLocaleString("en-US"), still: null, words: `${pair.from} to ${pair.to}, seen on the map and not listed here: ${pairWords(pair, lookback)}`, figure: null };
}

// ---- Placing the edges: each leaves and enters by the sides that face each other. ----

const WIDTH = 184;

/** A card's smallest text, at a zoom of 1: its labels. */
const SMALLEST_TEXT = 11;
/** A stage narrower than this is a phone's: the fit stops where a card's smallest text is 11 px. */
const NARROW_STAGE = 640;
/** How the view fits the drawing to a stage this wide: near its edges, up to 1.6 times its size, and on a narrow stage never so small that a card cannot be read. */
const fitOf = (stageWidth: number | null) => ({ padding: "24px" as const, maxZoom: 1.6, ...(stageWidth !== null && stageWidth < NARROW_STAGE ? { minZoom: 11 / SMALLEST_TEXT } : {}) });

/** A card's height, near enough to choose its sides: React Flow measures the real one. */
const heightOf = (p: DrawnPart) => 52 + (p.figures.length > 0 ? 34 : 18) + Math.max(0, p.figures.length - 1) * 17 + p.notes.length * 16;

type Side = "top" | "right" | "bottom" | "left";
const SIDES: Side[] = ["top", "right", "bottom", "left"];
const POSITION: Record<Side, Position> = { top: Position.Top, right: Position.Right, bottom: Position.Bottom, left: Position.Left };

function sidesOf(from: { x: number; y: number; h: number }, to: { x: number; y: number; h: number }): [Side, Side] {
  const dx = to.x + WIDTH / 2 - (from.x + WIDTH / 2);
  const dy = to.y + to.h / 2 - (from.y + from.h / 2);
  if (Math.abs(dx) >= Math.abs(dy) * 1.2) return dx >= 0 ? ["right", "left"] : ["left", "right"];
  return dy >= 0 ? ["bottom", "top"] : ["top", "bottom"];
}

/** An arrowhead whose point is at (x, y), entering by the side given. */
function arrowAt(x: number, y: number, side: Position): string {
  const [ux, uy] = side === Position.Left ? [1, 0] : side === Position.Right ? [-1, 0] : side === Position.Top ? [0, 1] : [0, -1];
  const [bx, by] = [x - ux * 7, y - uy * 7];
  return `M ${bx - uy * 4} ${by + ux * 4} L ${x} ${y} L ${bx + uy * 4} ${by - ux * 4} Z`;
}

// ---- The dots: one frame loop for the drawing, which moves every dot along its edge's path. ----

interface Moving {
  path: SVGPathElement;
  dots: SVGCircleElement[];
  seconds: number;
  d: string | null;
  length: number;
}

class Mover {
  private all = new Set<Moving>();
  /** Edges to place at the next frame while nothing moves: new ones, and paths that changed. */
  private dirty = new Set<Moving>();
  private frame: number | null = null;
  private still = false;

  add(m: Moving): () => void {
    this.all.add(m);
    this.dirty.add(m);
    this.run();
    return () => {
      this.all.delete(m);
      this.dirty.delete(m);
      if (this.all.size === 0) this.stop();
    };
  }

  /** With reduced motion, each dot is placed once, evenly along its edge, and nothing moves. */
  setStill(still: boolean) {
    if (still === this.still) return;
    this.still = still;
    this.stop();
    for (const m of this.all) this.dirty.add(m);
    this.run();
  }

  /** A path that changed, placed again at the next frame. */
  again(m: Moving) {
    this.dirty.add(m);
    this.run();
  }

  dispose() {
    this.stop();
    this.all.clear();
    this.dirty.clear();
  }

  // One frame at a time. Moving, every frame places every dot; still, a frame places only what
  // changed, then stops. Each frame reads every path first and writes every dot after, so that
  // the page lays out once a frame, not once a dot.
  private run() {
    if (this.frame !== null || this.all.size === 0) return;
    if (this.still && this.dirty.size === 0) return;
    const step = (now: number) => {
      this.frame = null;
      const these = this.still ? [...this.dirty] : [...this.all];
      this.dirty.clear();
      this.place(these, now);
      if (!this.still) this.frame = requestAnimationFrame(step);
    };
    this.frame = requestAnimationFrame(step);
  }

  private stop() {
    if (this.frame !== null) cancelAnimationFrame(this.frame);
    this.frame = null;
  }

  private place(these: Moving[], now: number) {
    const at: [SVGCircleElement, number, number][] = [];
    for (const m of these) {
      if (!m.path.isConnected) continue;
      const d = m.path.getAttribute("d");
      if (d !== m.d) {
        m.d = d;
        m.length = m.path.getTotalLength();
      }
      const n = m.dots.length;
      for (const [i, dot] of m.dots.entries()) {
        const along = this.still ? (i + 0.5) / n : (now / 1000 / m.seconds + i / n) % 1;
        const p = m.path.getPointAtLength(along * m.length);
        at.push([dot, p.x, p.y]);
      }
    }
    for (const [dot, x, y] of at) {
      dot.setAttribute("cx", x.toFixed(2));
      dot.setAttribute("cy", y.toFixed(2));
    }
  }
}

interface Shared {
  open(panels: string[], from: Element): void;
  still: boolean;
  mover: Mover;
  glow: string;
  focusPart(id: string): void;
  /** Edit mode: parts are placed by hand and by keys. */
  editing: boolean;
  /** Moves a part by so much, in the flow's coordinates. */
  nudge(id: string, dx: number, dy: number): void;
}

/** A part moved by an arrow key in edit mode: 10 a press, 1 with Shift. */
const ARROWS: Record<string, [number, number]> = { ArrowRight: [1, 0], ArrowLeft: [-1, 0], ArrowDown: [0, 1], ArrowUp: [0, -1] };

/** A place as the document keeps it: a whole number within 0 to 10,000. */
const placeOf = (n: number) => Math.min(10_000, Math.max(0, Math.round(n)));
const SharedContext = createContext<Shared | null>(null);

// ---- A part. ----

type PartNodeType = FlowNode<{ part: DrawnPart }, "part">;

const PartNode = memo(function PartNode({ data }: NodeProps<PartNodeType>) {
  const shared = useContext(SharedContext)!;
  const p = data.part;
  const [first, ...rest] = p.figures;
  const opens = (e: MouseEvent<HTMLButtonElement>) => {
    if (p.opens.length > 0) shared.open(p.opens, e.currentTarget);
  };
  // In edit mode the arrow keys place the part, and the page's own keys ([, ], z) do nothing here.
  const keys = (e: KeyboardEvent<HTMLButtonElement>) => {
    if (!shared.editing || e.ctrlKey || e.metaKey || e.altKey) return;
    const arrow = ARROWS[e.key];
    if (arrow) {
      const by = e.shiftKey ? 1 : 10;
      shared.nudge(p.id, arrow[0] * by, arrow[1] * by);
      e.preventDefault();
    } else if (e.key === "[" || e.key === "]" || e.key === "z") e.preventDefault();
  };
  return (
    <>
      {SIDES.map((s) => (
        <Handle key={`t-${s}`} id={`t-${s}`} type="target" position={POSITION[s]} isConnectable={false} />
      ))}
      {SIDES.map((s) => (
        <Handle key={`s-${s}`} id={`s-${s}`} type="source" position={POSITION[s]} isConnectable={false} />
      ))}
      <button type="button" className={`part wears-${p.wears}${p.opens.length > 0 ? " opens" : ""}`} data-state={p.state} data-name={p.name} aria-label={p.says} onClick={opens} onKeyDown={keys} onFocus={() => shared.focusPart(p.id)}>
        <span className="part-head">
          {p.wears !== "traffic" && p.wears !== "rule" && <StateIcon state={p.state} size={11} />}
          <span className="part-name">{p.name}</span>{" "}
          {p.wears !== "traffic" && p.wears !== "rule" && <span className="part-word">{WORD[p.state]}</span>}
        </span>{" "}
        {first !== undefined && (
          <>
            {first.reading.value === null && first.label !== "" && <span className="part-label">{first.label} </span>}
            <span className={`part-figure large tone-${first.tone}${first.reading.value === null ? " no-value" : ""}`} data-figure={first.at} data-value={first.reading.value === null ? undefined : String(first.reading.value)} data-state={first.reading.state}>
              {first.text}
            </span>{" "}
            {first.reading.value !== null && first.label !== "" && <span className="part-label">{first.label} </span>}
          </>
        )}
        {rest.map((f) => (
          <span key={f.at} className={`part-figure small${f.reading.value === null ? " no-value" : ""}`} data-figure={f.at} data-value={f.reading.value === null ? undefined : String(f.reading.value)} data-state={f.reading.state}>
            {f.reading.value !== null && f.reading.state !== "fine" && f.tone !== "ink" && f.tone !== "traffic" && <StateIcon state={f.reading.state} size={10} />}
            {f.label !== "" && <span className="part-label">{f.label}</span>} <span>{f.text}</span>{" "}
          </span>
        ))}
        {p.bare !== null && <span className="part-bare">{p.bare} </span>}
        {p.notes.map((n) => (
          <span key={n} className="part-note">
            {n}{" "}
          </span>
        ))}
      </button>
    </>
  );
});

// ---- An edge. ----

type PartEdgeType = FlowEdge<{ edge: DrawnEdge }, "part">;

/** A label is cut at this many characters on the stage; the whole is in the edge's title. */
const LABEL = 56;

const PartEdge = memo(function PartEdge({ sourceX, sourceY, targetX, targetY, sourcePosition, targetPosition, data }: EdgeProps<PartEdgeType>) {
  const shared = useContext(SharedContext)!;
  const e = data!.edge;
  const [d, lx, ly] = getBezierPath({ sourceX, sourceY, sourcePosition, targetX, targetY, targetPosition });
  const path = useRef<SVGPathElement>(null);
  const group = useRef<SVGGElement>(null);
  const moving = useRef<Moving | null>(null);
  const count = e.dots?.count ?? 0;
  const seconds = e.dots?.seconds ?? 0;
  useEffect(() => {
    if (count === 0 || path.current === null || group.current === null) return;
    const m: Moving = { path: path.current, dots: [...group.current.querySelectorAll<SVGCircleElement>("circle.dot")], seconds, d: null, length: 0 };
    moving.current = m;
    const gone = shared.mover.add(m);
    return () => {
      moving.current = null;
      gone();
    };
  }, [shared.mover, count, seconds]);
  useEffect(() => {
    if (moving.current) shared.mover.again(moving.current);
  }, [d, shared.mover]);
  const said = e.label ?? (shared.still ? e.still : null);
  const shown = said !== null && said.length > LABEL ? `${said.slice(0, LABEL - 1)}…` : said;
  return (
    <g className={`edge from-${e.of}`} data-edge={e.key} data-figure={e.figure?.at} data-value={e.figure && e.figure.reading.value !== null ? String(e.figure.reading.value) : undefined} data-state={e.figure?.reading.state}>
      <title>{e.words}</title>
      <path ref={path} className="edge-line" d={d} fill="none" />
      {e.directed && <path className="arrow" d={arrowAt(targetX, targetY, targetPosition)} />}
      {e.dots !== null && (
        <g ref={group} filter={`url(#${shared.glow})`}>
          {Array.from({ length: count }, (_, i) => (
            <circle key={i} className="dot" r={3.5} cx={sourceX} cy={sourceY} fill={e.dots!.colour} />
          ))}
        </g>
      )}
      {shown !== null && (
        <text className={`edge-said${e.of === "map" ? " quiet" : ""}`} x={lx} y={ly - 7} textAnchor="middle">
          {shown}
        </text>
      )}
    </g>
  );
});

const nodeTypes = { part: PartNode };
const edgeTypes = { part: PartEdge };

// ---- The drawing. ----

function Drawing({ snapshot, options: given, open, drew, editing, onOptions }: RenderProps) {
  const o = given as DrawingOptions;
  const still = useReducedMotion();
  const titles = useContext(PanelTitles);
  const map = useMemo(() => partsOf(snapshot), [snapshot]);
  const drawn = useMemo(() => drawnOf(o, snapshot, map, titles), [o, snapshot, map, titles]);
  const glow = `glow-${useId().replace(/[^a-zA-Z0-9_-]/g, "")}`;
  const flow = useReactFlow();
  const area = useRef<HTMLDivElement>(null);
  // The stage's width, as it is now (for Fit and Arrange) and as the view is first fitted: a narrow
  // stage keeps the cards readable. The first fit's options are made once, from the first width.
  const stageWidth = useRef<number | null>(null);
  const [firstWidth, setFirstWidth] = useState<number | null>(null);
  const watched = useRef<ResizeObserver | null>(null);
  const stage = useCallback((el: HTMLDivElement | null) => {
    area.current = el;
    watched.current?.disconnect();
    watched.current = null;
    if (el === null) return;
    const measure = () => {
      const width = Math.floor(el.getBoundingClientRect().width);
      if (width <= 0) return;
      stageWidth.current = width;
      setFirstWidth((was) => was ?? width);
    };
    measure();
    watched.current = new ResizeObserver(measure);
    watched.current.observe(el);
  }, []);
  const fitOptions = useMemo(() => fitOf(firstWidth), [firstWidth]);

  const mover = useMemo(() => new Mover(), []);
  useEffect(() => () => mover.dispose(), [mover]);
  useEffect(() => mover.setStill(still), [mover, still]);

  // The nodes are made from the document's places at each snapshot. React Flow's own changes to
  // them (their measured sizes; a drag in edit mode) are applied to what is shown, and a new
  // snapshot keeps the sizes measured.
  const made = useMemo<PartNodeType[]>(() => drawn.parts.map((p) => ({ id: p.id, type: "part", position: drawn.places.get(p.id)!, data: { part: p }, selectable: false, focusable: false, connectable: false })), [drawn]);
  const [nodes, setNodes] = useState(made);
  const [madeFrom, setMadeFrom] = useState(made);
  if (made !== madeFrom) {
    setMadeFrom(made);
    setNodes((was) => {
      const measured = new Map(was.map((n) => [n.id, n.measured]));
      return made.map((n) => (measured.get(n.id) ? { ...n, measured: measured.get(n.id) } : n));
    });
  }
  const onNodesChange = useCallback<OnNodesChange<PartNodeType>>((changes) => setNodes((ns) => changes.applyTo(ns)), []);
  const nodesNow = useRef(nodes);
  nodesNow.current = nodes;

  // Placing a part: shown at once, and written to the newest revision by the part's id, each
  // number the gesture changed from the place shown when it began, and nothing else. An axis the
  // gesture did not move keeps its number as written, 20.5 among them: only a moved one is rounded.
  const write = useRef({ onOptions, editing });
  write.current = { onOptions, editing };
  const place = useCallback((id: string, from: { x: number; y: number }, x: number, y: number) => {
    const { onOptions: put, editing: on } = write.current;
    if (!on) return;
    const at = { x: x === from.x ? from.x : placeOf(x), y: y === from.y ? from.y : placeOf(y) };
    setNodes((ns) => ns.map((n) => (n.id === id ? { ...n, position: at } : n)));
    if (at.x !== from.x) put(`/parts/${itemKey("part", id)}/x`, at.x);
    if (at.y !== from.y) put(`/parts/${itemKey("part", id)}/y`, at.y);
  }, []);
  const nudge = useCallback(
    (id: string, dx: number, dy: number) => {
      const n = nodesNow.current.find((m) => m.id === id);
      if (n) place(id, n.position, n.position.x + dx, n.position.y + dy);
    },
    [place],
  );
  const dragFrom = useRef(new Map<string, { x: number; y: number }>());
  const lifted = useCallback<OnNodeDrag<PartNodeType>>((_, n) => void dragFrom.current.set(n.id, { ...n.position }), []);
  const dropped = useCallback<OnNodeDrag<PartNodeType>>(
    (_, n) => {
      const from = dragFrom.current.get(n.id) ?? drawn.places.get(n.id) ?? n.position;
      dragFrom.current.delete(n.id);
      place(n.id, from, n.position.x, n.position.y);
    },
    [place, drawn],
  );
  // "Arrange": ELK's layered layout of the drawn parts and their edges, left to right, in the
  // page's one ELK worker, fitted within the places a document allows. It is written as one
  // change, and only to the draft it began on, as it was: a part moved or a field changed while
  // ELK works keeps its place. The motion asked is read once it is laid out.
  const drafting = useContext(DraftingContext);
  const stillNow = useRef(still);
  stillNow.current = still;
  const [arranging, setArranging] = useState(false);
  const arrange = () => {
    if (drafting === null) return;
    const began = drafting.now(snapshot.panel, snapshot.revision);
    const panelId = snapshot.panel.id;
    setArranging(true);
    const graph = {
      id: "drawing",
      layoutOptions: { "elk.algorithm": "layered", "elk.direction": "RIGHT", "elk.padding": "[top=40,left=40,bottom=40,right=40]", "elk.spacing.nodeNode": "48", "elk.layered.spacing.nodeNodeBetweenLayers": "96" },
      children: nodesNow.current.map((n) => ({ id: n.id, width: n.measured?.width ?? WIDTH, height: n.measured?.height ?? heightOf(n.data.part) })),
      edges: drawn.edges.map((e) => ({ id: e.key, sources: [e.from], targets: [e.to] })),
    };
    elk
      .layout(graph)
      .then((laid) => {
        const fitted = fitPlaces(
          (laid.children ?? []).map((c) => ({ id: c.id, x: c.x ?? 0, y: c.y ?? 0, width: c.width ?? WIDTH, height: c.height ?? 0 })),
          10_000,
        );
        const at = new Map([...fitted].map(([id, p]) => [id, { x: placeOf(p.x), y: placeOf(p.y) }]));
        const writes = [...at].flatMap(([id, p]) => [
          { pointer: `/parts/${itemKey("part", id)}/x`, value: p.x },
          { pointer: `/parts/${itemKey("part", id)}/y`, value: p.y },
        ]);
        if (!drafting.commit(began, panelId, writes)) return;
        setNodes((ns) => ns.map((n) => (at.has(n.id) ? { ...n, position: at.get(n.id)! } : n)));
        requestAnimationFrame(() => void flow.fitView({ ...fitOf(stageWidth.current), duration: stillNow.current ? 0 : 240 }));
      })
      .finally(() => setArranging(false));
  };
  const edges = useMemo<PartEdgeType[]>(() => {
    const size = new Map(drawn.parts.map((p) => [p.id, { ...drawn.places.get(p.id)!, h: heightOf(p) }]));
    return drawn.edges.map((e) => {
      const [from, to] = sidesOf(size.get(e.from)!, size.get(e.to)!);
      return { id: e.key, source: e.from, target: e.to, sourceHandle: `s-${from}`, targetHandle: `t-${to}`, type: "part", data: { edge: e }, focusable: false, selectable: false, zIndex: e.of === "map" ? 0 : 1 };
    });
  }, [drawn]);

  const said = JSON.stringify([...drawn.said, ...drawn.inPlace]);
  useEffect(() => drew({ values: drawn.values, said: JSON.parse(said) as string[] }), [drawn.values, said, drew]);

  const shared = useMemo<Shared>(
    () => ({
      open,
      still,
      mover,
      glow,
      // A part reached by Tab outside the view is brought into it: the stage never scrolls.
      focusPart(id: string) {
        const el = area.current;
        if (el === null) return;
        el.querySelector(".react-flow")?.scrollTo(0, 0);
        const box = el.querySelector(`.react-flow__node[data-id="${CSS.escape(id)}"]`)?.getBoundingClientRect();
        const stage = el.getBoundingClientRect();
        if (box === undefined || (box.left >= stage.left && box.right <= stage.right && box.top >= stage.top && box.bottom <= stage.bottom)) return;
        const at = drawn.places.get(id);
        if (at) void flow.setCenter(at.x + WIDTH / 2, at.y + 50, { zoom: flow.getZoom(), duration: still ? 0 : 240 });
      },
      editing,
      nudge,
    }),
    [open, still, mover, glow, drawn, flow, editing, nudge],
  );
  const duration = still ? 0 : 240;

  return (
    <SharedContext.Provider value={shared}>
      <div className="drawing" ref={stage}>
        <svg className="drawing-defs" width="0" height="0" aria-hidden="true" focusable="false">
          <defs>
            <filter id={glow} x="-200%" y="-200%" width="500%" height="500%">
              <feGaussianBlur stdDeviation="2.6" result="blur" />
              <feMerge>
                <feMergeNode in="blur" />
                <feMergeNode in="SourceGraphic" />
              </feMerge>
            </filter>
          </defs>
        </svg>
        <ReactFlow
          nodes={nodes}
          onNodesChange={onNodesChange}
          edges={edges}
          nodeTypes={nodeTypes}
          edgeTypes={edgeTypes}
          fitView
          fitViewOptions={fitOptions}
          minZoom={0.1}
          maxZoom={2.5}
          nodesDraggable={editing}
          nodeDragThreshold={0}
          autoPanOnNodeDrag={false}
          onNodeDragStart={lifted}
          onNodeDragStop={dropped}
          nodesConnectable={false}
          nodesFocusable={false}
          edgesFocusable={false}
          elementsSelectable={false}
          zoomOnScroll={false}
          zoomOnDoubleClick={false}
          preventScrolling={false}
          panOnDrag
          deleteKeyCode={null}
          selectionKeyCode={null}
          multiSelectionKeyCode={null}
        >
          <FlowPanel position="top-right" className="drawing-view">
            {editing && (
              <button type="button" className="arrange" disabled={arranging || nodes.length === 0} onClick={arrange} title="Lay the parts out left to right, by their edges">
                Arrange
              </button>
            )}
            <button type="button" aria-label="Zoom in" onClick={() => void flow.zoomIn({ duration })}>
              +
            </button>
            <button type="button" aria-label="Zoom out" onClick={() => void flow.zoomOut({ duration })}>
              −
            </button>
            <button type="button" onClick={() => void flow.fitView({ ...fitOf(stageWidth.current), duration })}>
              Fit
            </button>
          </FlowPanel>
        </ReactFlow>
        {drawn.said.length > 0 && (
          <ul className="drawing-said">
            {drawn.said.map((s) => (
              <li key={s}>{s}</li>
            ))}
          </ul>
        )}
      </div>
    </SharedContext.Provider>
  );
}

function LivingDrawing(props: RenderProps) {
  return (
    <ReactFlowProvider>
      <Drawing {...props} />
    </ReactFlowProvider>
  );
}

// ---- The side editor's form: the parts to draw, each part's place, figures and the panels it
// opens, and the edges. ----

/** Parts are placed left to right, this far apart, in rows of this many. */
const APART = 240;
const ROW_OF = 40;
const startAt = (i: number) => ({ x: 40 + (i % ROW_OF) * APART, y: 40 + Math.floor(i / ROW_OF) * 200 });

/** The next part's place: to the right of the rightmost part, on its row. */
function nextPlace(parts: Record<string, unknown>[]): { x: number; y: number } {
  const placed = parts.filter((p) => typeof p.x === "number" && typeof p.y === "number") as { x: number; y: number }[];
  if (placed.length === 0) return startAt(0);
  const right = placed.reduce((a, b) => (b.x > a.x ? b : a));
  return right.x + APART <= 10_000 ? { x: right.x + APART, y: right.y } : { x: 40, y: placeOf(Math.max(...placed.map((p) => p.y)) + 200) };
}

const listOf = (v: unknown): Record<string, unknown>[] => (Array.isArray(v) ? v.map((x) => (isObject(x) ? x : {})) : []);

/** The panels a part opens: one panel id a field. */
function OpensField({ at, opens, name, onPanel }: { at: string; opens: unknown[]; name: string; onPanel: OptionsProps["onPanel"] }) {
  return (
    <fieldset className="field field-list">
      <legend>Opens</legend>
      <p className="field-help">The ids of panels of this dashboard that a click on {name} opens beside the board.</p>
      {opens.map((id, j) => (
        <div className="field-item" key={j}>
          <input type="text" aria-label={`Opens, panel ${j + 1}`} value={typeof id === "string" ? id : ""} autoComplete="off" spellCheck={false} onChange={(e) => onPanel(`${at}/${j}`, e.target.value)} />
          <button type="button" className="quiet-button" aria-label={`Remove panel ${j + 1} that ${name} opens`} onClick={() => onPanel(opens.length === 1 ? at : `${at}/${j}`, undefined)}>
            Remove
          </button>
          <Said at={`${at}/${j}`} />
        </div>
      ))}
      {opens.length < 16 && (
        <button type="button" className="quiet-button" onClick={() => onPanel(`${at}/${opens.length}`, "")}>
          Add a panel it opens
        </button>
      )}
      <Said at={at} />
    </fieldset>
  );
}

function DrawingForm({ panel, project, onPanel }: OptionsProps) {
  const raw = isObject(panel.options) ? panel.options : {};
  const parts = listOf(raw.parts);
  const edges = listOf(raw.edges);
  const queries = (panel.queries ?? []).map((q) => q.id);
  const drawnIds = parts.map((p) => (typeof p.part === "string" ? p.part : ""));
  const nameOf = (id: string) => project.parts.find((q) => q.id === id)?.title || id;
  const choices = drawnIds.filter((id) => id !== "").map((id) => [id, nameOf(id)] as const);
  // The project's parts, then any drawn that the project does not have, so that they can be taken out.
  const listed = [...project.parts.map((p) => p.id), ...drawnIds.filter((id) => id !== "" && !project.parts.some((p) => p.id === id))];
  const draw = (id: string, on: boolean) => {
    if (on) return onPanel(`/options/parts/${parts.length}`, { part: id, ...nextPlace(parts) });
    // Its edges go with it, the last first, so that each index is still right when it is taken.
    edges
      .map((e, j) => [e, j] as const)
      .filter(([e]) => e.from_part === id || e.to_part === id)
      .reverse()
      .forEach(([, j]) => onPanel(`/options/edges/${j}`, undefined));
    onPanel(`/options/parts/${drawnIds.indexOf(id)}`, undefined);
  };
  return (
    <>
      <fieldset className="field field-list drawing-parts">
        <legend>Parts to draw</legend>
        <p className="field-help">The project's parts, each drawn as a card with its figures, coloured by its health.</p>
        {listed.map((id) => (
          <PartChoice key={id} id={id} name={nameOf(id)} absent={!project.parts.some((p) => p.id === id)} drawn={drawnIds.includes(id)} draw={draw} />
        ))}
        <Said at="/options/parts" />
      </fieldset>
      {parts.map((p, i) => {
        const id = drawnIds[i];
        const name = nameOf(id);
        const at = `/options/parts/${i}`;
        const figures = Array.isArray(p.figures) ? p.figures : [];
        return (
          <fieldset key={`${i} ${id}`} className="field-group">
            <legend>Part {name}</legend>
            <div className="editor-grid editor-place">
              <NumberField label="x" at={`${at}/x`} value={p.x} whole required onSet={onPanel} />
              <NumberField label="y" at={`${at}/y`} value={p.y} whole required onSet={onPanel} />
            </div>
            {figures.map((f, j) => (
              <Fold key={j} summary={`Figure ${j + 1}: ${figureWords(f)}`} open={!isObject(f) || typeof f.label !== "string"}>
                <FigureField legend={`Figure ${j + 1} of ${name}`} at={`${at}/figures/${j}`} figure={f} queries={queries} onSet={onPanel} />
                <button type="button" className="quiet-button" onClick={() => onPanel(figures.length === 1 ? `${at}/figures` : `${at}/figures/${j}`, undefined)}>
                  Remove figure {j + 1} of {name}
                </button>
              </Fold>
            ))}
            {figures.length < 8 && (
              <button type="button" className="quiet-button" onClick={() => onPanel(`${at}/figures/${figures.length}`, { value: { query: queries[0] ?? "" } })}>
                Add a figure
              </button>
            )}
            <OpensField at={`${at}/opens`} opens={Array.isArray(p.opens) ? p.opens : []} name={name} onPanel={onPanel} />
            <Said at={at} />
          </fieldset>
        );
      })}
      <fieldset className="field field-list">
        <legend>Edges</legend>
        <p className="field-help">An edge from one drawn part to another. Requests move along it as dots only when it has a rate with a value above 0.</p>
        {edges.map((e, j) => {
          const at = `/options/edges/${j}`;
          return (
            <fieldset key={j} className="field-group">
              <legend>Edge {j + 1}</legend>
              <SelectField label="From" at={`${at}/from_part`} value={e.from_part} choices={choices} onSet={onPanel} />
              <SelectField label="To" at={`${at}/to_part`} value={e.to_part} choices={choices} onSet={onPanel} />
              {isObject(e.rate) ? (
                <Fold summary={`Rate: ${figureWords(e.rate)}`} open={typeof e.rate.label !== "string"}>
                  <FigureField legend={`Rate of edge ${j + 1}`} at={`${at}/rate`} figure={e.rate} queries={queries} onSet={onPanel} />
                  <button type="button" className="quiet-button" onClick={() => onPanel(`${at}/rate`, undefined)}>
                    Take its rate out
                  </button>
                </Fold>
              ) : (
                <button type="button" className="quiet-button" onClick={() => onPanel(`${at}/rate`, { value: { query: queries[0] ?? "" } })}>
                  Give it a rate
                </button>
              )}
              <button type="button" className="quiet-button" onClick={() => onPanel(at, undefined)}>
                Remove edge {j + 1}
              </button>
              <Said at={at} />
            </fieldset>
          );
        })}
        {edges.length < 400 && choices.length > 0 && (
          <button type="button" className="quiet-button" onClick={() => onPanel(`/options/edges/${edges.length}`, { from_part: choices[0][0], to_part: (choices[1] ?? choices[0])[0] })}>
            Add an edge
          </button>
        )}
        <Said at="/options/edges" />
      </fieldset>
    </>
  );
}

/** A figure in a few words, for its folded form: its label, and what it reads. */
function figureWords(f: unknown): string {
  if (!isObject(f)) return "not a figure";
  const value = isObject(f.value) ? f.value : {};
  const reads = Array.isArray(value.ratio) ? `${value.ratio.join(" over ")}` : typeof value.query === "string" && value.query !== "" ? `query ${value.query}` : "no query yet";
  return typeof f.label === "string" && f.label !== "" ? `${f.label}, ${reads}` : reads;
}

/** A part of the form that folds: open at first when given so, then as the reader leaves it. */
function Fold({ summary, open, children }: { summary: string; open: boolean; children: ReactNode }) {
  const [shown, setShown] = useState(open);
  return (
    <details className="drawing-fold" open={shown} onToggle={(e) => setShown(e.currentTarget.open)}>
      <summary>{summary}</summary>
      {children}
    </details>
  );
}

function PartChoice({ id, name, absent, drawn, draw }: { id: string; name: string; absent: boolean; drawn: boolean; draw(id: string, on: boolean): void }) {
  const field = useId();
  return (
    <div className="field field-check">
      <input id={field} type="checkbox" checked={drawn} onChange={(e) => draw(id, e.target.checked)} />
      <label htmlFor={field}>Draw {name}</label>
      {absent && <p className="field-help">The project has no part {id}: take it out, or add the part to the project.</p>}
    </div>
  );
}

/** "+ Panel"'s drawing: every part of the project, left to right, with no figure and no edge yet. */
function starter(project: Project) {
  return { options: { parts: project.parts.slice(0, 200).map((p, i) => ({ part: p.id, ...startAt(i) })), edges: [] }, queries: [], w: 24, h: 8 };
}

const schema = SCHEMAS["infrensic.dashboard/1"].panels["living-drawing"];

export const livingDrawing: PanelType = {
  name: "living-drawing",
  schema: { title: schema.title, description: schema.description },
  reads: ["app-series", "log-stats", "workload-metrics", "host-metrics"],
  options,
  overTime: () => false,
  needsParts: true,
  starter,
  Render: LivingDrawing,
  Options: DrawingForm,
};

