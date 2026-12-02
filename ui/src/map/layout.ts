// Where each drawn node goes: the kept places, and a layout for the rest.
//
// A place is the node's top-left corner within its group (React Flow's position of a child), or
// on the stage for a host's or a cluster's group. With every node and group drawn placed, nothing
// is laid out. Without, the map is laid out from its leaves up:
// - a leaf group packs its nodes in rows, by name, about twice as wide as tall, its cards one width;
//   a small one (six nodes at most) each of whose workloads connects inside it flows left to right
//   by those connections instead (top to bottom on a stage taller than wide), laid out by ELK's
//   layered algorithm in the page's one worker (elk.ts);
// - a host's or a cluster's group, and the stage, pack their children in shelves, the tallest
//   first, at the row width whose whole best fits a box of the stage's shape: so that the map,
//   fitted, fills its box.
// A kept place is where its node is drawn, and what has no kept place is laid out around it: below
// the kept ones in its group, or on the stage (laidOut). A group's size is always made from its
// children here, so that a group holds what was moved in it, whoever laid it out.

import { elk } from "../elk";
import type { Box, FoldedGroup, Visible } from "./model";

/** The smallest text on the map, at a zoom of 1: a node's kind and a group's count (map.css). */
export const SMALLEST_TEXT = 13;
/** A label is never drawn under 12 px: the view is never zoomed out further than this. */
export const MIN_ZOOM = 12 / SMALLEST_TEXT;
export const MAX_ZOOM = 2.5;
/** The fit: this far from the stage's edges, and never larger than this. */
export const FIT_PAD = 24;
export const FIT_MOST = 1.6;

const NAME_CHAR = 8.1;
const DETAIL_CHAR = 7.1;
export const BOX_H = 52;
const FOLD_LINE = 16;
/** A group's frame: its title bar above, a margin on the other sides. */
export const PAD = { top: 34, left: 12, right: 12, bottom: 12 };
const TOP_PAD = { top: 36, left: 14, right: 14, bottom: 14 };
/** How many of an outside fold's addresses it shows; the rest are in its name. */
export const FOLD_SHOWN = 2;
/** A leaf group's rows: about this much wider than tall, its nodes this far apart. */
const LEAF_ASPECT = 2.2;
const GAP = 14;
/** Groups apart within a group, and on the stage. */
const GROUP_GAP = 18;
const STAGE_GAP = 28;

export interface Size {
  w: number;
  h: number;
}

const clampW = (n: number) => Math.round(Math.min(300, Math.max(150, n)));

export function boxSize(b: Box): Size {
  const text = Math.max(b.label.length * NAME_CHAR, b.detail.length * DETAIL_CHAR, ...(b.kind === "fold" ? b.holds.slice(0, FOLD_SHOWN).map((h) => h.length * DETAIL_CHAR) : []));
  const lines = b.kind === "fold" && b.fold === "outside" ? Math.min(FOLD_SHOWN, b.holds.length) + (b.holds.length > FOLD_SHOWN ? 1 : 0) : 0;
  return { w: clampW(text + 30), h: BOX_H + lines * FOLD_LINE };
}

export function foldedSize(f: FoldedGroup): Size {
  return { w: clampW(Math.max(f.title.length * NAME_CHAR + 40, 22 * DETAIL_CHAR) + 30), h: 58 };
}

/** A group's title bar: its title and its count, beside the button that folds it. */
export const groupTitleWidth = (title: string, count: string) => Math.round(title.length * NAME_CHAR + count.length * DETAIL_CHAR + 70);

export type Places = Map<string, { x: number; y: number }>;

export interface Laid {
  /** Each node's and each group's place within its group. */
  at: Places;
  /** The kept positions displaced by growth. A move may replace them while they still match. */
  shiftedFrom: Places;
  /** Each group's size, made from its children. */
  size: Map<string, Size>;
  /** Each node's own size. */
  node: Map<string, Size>;
  /** Whether the map was laid out (something drawn had no kept place), and how long that took. */
  ran: boolean;
  ms: number;
}

/** Every node and group drawn, by id: what a layout must place. */
export function drawnIds(v: Visible): string[] {
  return [...v.groups.map((g) => g.id), ...v.boxes.map((b) => b.id), ...v.folded.map((f) => f.id)];
}

/**
 * Each node's size. The cards of one leaf group are one width, the widest one's within the cap (a
 * longer name is cut, and whole in the card's title and name), so that its rows line up; where
 * some of them are kept, the kept ones' widest, so that a card that arrives never widens a kept
 * card onto its neighbour.
 */
function nodeSizes(v: Visible, kept: Places): Map<string, Size> {
  const out = new Map<string, Size>();
  for (const b of v.boxes) out.set(b.id, boxSize(b));
  for (const f of v.folded) out.set(f.id, foldedSize(f));
  const leaves = new Set(v.groups.filter((g) => g.leaf).map((g) => g.id));
  const byGroup = new Map<string, string[]>();
  for (const b of v.boxes) if (leaves.has(b.group)) byGroup.set(b.group, [...(byGroup.get(b.group) ?? []), b.id]);
  for (const ids of byGroup.values()) {
    const held = ids.filter((id) => kept.has(id));
    const w = Math.max(...(held.length > 0 ? held : ids).map((id) => out.get(id)!.w));
    for (const id of ids) out.set(id, { ...out.get(id)!, w });
  }
  return out;
}

const overlap = (a: { x: number; y: number }, sa: Size, b: { x: number; y: number }, sb: Size) => Math.min(a.x + sa.w, b.x + sb.w) > Math.max(a.x, b.x) && Math.min(a.y + sa.h, b.y + sb.h) > Math.max(a.y, b.y);

type Item = { id: string; w: number; h: number };

/**
 * Shelves: the items, the tallest first, in rows no wider than some width, the width chosen so
 * that the whole, scaled to fit the box, is largest, up to `most` times its size; among widths
 * that reach that, the one whose shape is nearest the box's.
 */
export function shelves(items: Item[], box: Size, gap: number, most = Infinity): { at: Places; w: number; h: number } {
  const sorted = [...items].sort((a, b) => b.h - a.h || b.w - a.w || a.id.localeCompare(b.id));
  // A row is as tall as its first item; an item that fits under the last one of its column, in
  // the row's height and the column's width, is stacked there, else it starts a column.
  const pack = (limit: number) => {
    const at: Places = new Map();
    let [rowY, rowH, x, colX, colW, colY, w] = [0, -1, 0, 0, 0, 0, 0];
    for (const it of sorted) {
      if (rowH >= 0 && colY + it.h <= rowH && it.w <= colW) {
        at.set(it.id, { x: colX, y: rowY + colY });
        colY += it.h + gap;
        continue;
      }
      if (rowH < 0 || x + it.w > limit) {
        if (rowH >= 0) rowY += rowH + gap;
        rowH = it.h;
        x = 0;
      }
      at.set(it.id, { x, y: rowY });
      [colX, colW, colY] = [x, it.w, it.h + gap];
      x += it.w + gap;
      w = Math.max(w, x - gap);
    }
    return { at, w, h: rowY + Math.max(0, rowH) };
  };
  if (sorted.length === 0) return { at: new Map(), w: 0, h: 0 };
  // Each width at which a row can break: the widest item, and each run of the items from the first.
  const limits = new Set<number>([Math.max(...sorted.map((i) => i.w))]);
  let run = 0;
  for (const it of sorted) {
    run += it.w + (run > 0 ? gap : 0);
    limits.add(run);
  }
  let best: ReturnType<typeof pack> | null = null;
  let score = -Infinity;
  let off = Infinity;
  for (const limit of [...limits].sort((a, b) => a - b)) {
    const p = pack(limit);
    const s = Math.min(most, box.w / p.w, box.h / p.h);
    const shape = Math.abs(Math.log(p.w / p.h / (box.w / box.h)));
    if (s > score * (1 + 1e-9) || (s >= score * (1 - 1e-9) && shape < off)) {
      score = s;
      off = shape;
      best = p;
    }
  }
  return best!;
}

/** Each group's size from its children, the deepest first; a child is never above or left of its group's margin. */
export function sizeGroups(v: Visible, at: Places, node: Map<string, Size>, titleWidth: (groupId: string) => number): Map<string, Size> {
  const size = new Map<string, Size>();
  const childrenOf = new Map<string, string[]>();
  for (const g of v.groups) if (g.parent !== null) childrenOf.set(g.parent, [...(childrenOf.get(g.parent) ?? []), g.id]);
  for (const [id, p] of v.parent) if (p !== null) childrenOf.set(p, [...(childrenOf.get(p) ?? []), id]);
  const depth = (id: string): number => {
    let d = 0;
    for (let g = v.groups.find((x) => x.id === id); g && g.parent !== null; g = v.groups.find((x) => x.id === g!.parent)) d++;
    return d;
  };
  const deepest = [...v.groups].sort((a, b) => depth(b.id) - depth(a.id));
  for (const g of deepest) {
    const pad = g.parent === null ? TOP_PAD : PAD;
    let w = titleWidth(g.id) + pad.left + pad.right;
    let h = pad.top + 24;
    for (const c of childrenOf.get(g.id) ?? []) {
      const p = at.get(c);
      if (!p) continue;
      const placed = { x: Math.max(pad.left, p.x), y: Math.max(pad.top, p.y) };
      if (placed.x !== p.x || placed.y !== p.y) at.set(c, placed);
      const s = size.get(c) ?? node.get(c) ?? { w: 0, h: 0 };
      w = Math.max(w, placed.x + s.w + pad.right);
      h = Math.max(h, placed.y + s.h + pad.bottom);
    }
    size.set(g.id, { w: Math.round(w), h: Math.round(h) });
  }
  return size;
}

/**
 * The map laid out from its leaves up: each node's and group's place within its group. What is kept
 * stays where it was put, and what is not is packed among itself below the kept ones' extent, in
 * its group or on the stage. A kept group that grows by what arrived in it pushes down a kept
 * sibling it now covers and did not before; kept siblings the reader put on one another stay so.
 */
async function laidOut(v: Visible, node: Map<string, Size>, stageBox: Size, titleWidth: (groupId: string) => number, kept: Places): Promise<Pick<Laid, "at" | "shiftedFrom">> {
  const aspect = stageBox.w / stageBox.h;
  const at: Places = new Map();
  const shiftedFrom: Places = new Map();
  const groups = new Map(v.groups.map((g) => [g.id, g]));
  const kids = new Map<string | null, string[]>();
  for (const g of v.groups) kids.set(g.parent, [...(kids.get(g.parent) ?? []), g.id]);
  for (const [id, p] of v.parent) kids.set(p, [...(kids.get(p) ?? []), id]);
  const label = (id: string) => v.labels.get(id) ?? groups.get(id)?.title ?? id;
  // Each connection inside one leaf group: what a small one flows by.
  const inner = new Map<string, Set<string>>();
  for (const d of v.edges) {
    const a = v.parent.get(d.from);
    if (a === undefined || a === null || a !== v.parent.get(d.to) || d.from === d.to) continue;
    if (!inner.has(a)) inner.set(a, new Set());
    inner.get(a)!.add(`${d.from}\u0000${d.to}`);
  }
  const size = new Map<string, Size>();
  /** Each group's size from its kept children alone: what the reader saw when it was kept. */
  const keptSize = new Map<string, Size>();
  const sizeOf = (id: string): Size => size.get(id) ?? node.get(id)!;
  const keptSizeOf = (id: string): Size => keptSize.get(id) ?? node.get(id)!;

  /** Places the kept children of a group (or of the stage, `pad` none) and pushes down one a grown sibling now covers. */
  const placeKept = (held: string[], pad: { top: number; left: number }, gap: number) => {
    const order = [...held].sort((a, b) => kept.get(a)!.y - kept.get(b)!.y || kept.get(a)!.x - kept.get(b)!.x || a.localeCompare(b));
    const done: string[] = [];
    for (const c of order) {
      const was = kept.get(c)!;
      const p = { x: Math.max(pad.left, was.x), y: Math.max(pad.top, was.y) };
      for (let moved = true; moved; ) {
        moved = false;
        for (const d of done) {
          const q = at.get(d)!;
          if (overlap(p, sizeOf(c), q, sizeOf(d)) && !overlap(was, keptSizeOf(c), kept.get(d)!, keptSizeOf(d))) {
            shiftedFrom.set(c, was);
            p.y = q.y + sizeOf(d).h + gap;
            moved = true;
          }
        }
      }
      at.set(c, p);
      done.push(c);
    }
  };
  const extent = (ids: string[], of: (id: string) => Size, positions: Places) => {
    let [w, h] = [0, 0];
    for (const c of ids) {
      const p = positions.get(c)!;
      [w, h] = [Math.max(w, p.x + of(c).w), Math.max(h, p.y + of(c).h)];
    }
    return { w, h };
  };

  const lay = async (id: string): Promise<void> => {
    const children = kids.get(id) ?? [];
    await Promise.all(children.filter((c) => groups.has(c)).map(lay));
    const pad = groups.get(id)!.parent === null ? TOP_PAD : PAD;
    const leaf = children.every((c) => !groups.has(c));
    const held = children.filter((c) => kept.has(c));
    const free = children.filter((c) => !kept.has(c));
    // What is kept, then what is not below it: the free ones laid out among themselves.
    placeKept(held, pad, leaf ? GAP : GROUP_GAP);
    const below = held.length > 0 ? extent(held, sizeOf, at).h + (leaf ? GAP : GROUP_GAP) : pad.top;
    const edges = [...(inner.get(id) ?? [])];
    // A small group flows by its connections when each of its workloads has one inside it, and none is kept.
    const linked = new Set(edges.flatMap((p) => p.split("\u0000")));
    if (leaf && held.length === 0 && edges.length > 0 && children.length <= 6 && children.every((c) => linked.has(c))) {
      const done = await elk.layout({
        id,
        layoutOptions: { "elk.algorithm": "layered", "elk.direction": aspect < 1 ? "DOWN" : "RIGHT", "elk.padding": "[top=0,left=0,bottom=0,right=0]", "elk.spacing.nodeNode": "16", "elk.layered.spacing.nodeNodeBetweenLayers": "48" },
        children: children.map((c) => ({ id: c, width: sizeOf(c).w, height: sizeOf(c).h })),
        edges: edges.map((p, i) => {
          const [s, t] = p.split("\u0000");
          return { id: `${id}#${i}`, sources: [s], targets: [t] };
        }),
      });
      for (const c of done.children ?? []) at.set(c.id, { x: pad.left + Math.round(c.x ?? 0), y: pad.top + Math.round(c.y ?? 0) });
    } else if (leaf && free.length > 0) {
      // Rows, by name, in the number of columns whose whole, frame included, is nearest LEAF_ASPECT
      // (on a stage taller than wide, as much narrower as the stage is).
      const leafAspect = LEAF_ASPECT * Math.min(1, aspect);
      const ids = [...free].sort((a, b) => label(a).localeCompare(label(b)) || a.localeCompare(b));
      const colW = Math.max(...ids.map((c) => sizeOf(c).w));
      const rowH = Math.max(...ids.map((c) => sizeOf(c).h));
      const shape = (n: number) => {
        const rows = Math.ceil(ids.length / n);
        const w = n * colW + (n - 1) * GAP + pad.left + pad.right;
        const h = rows * rowH + (rows - 1) * GAP + pad.top + pad.bottom;
        return Math.abs(Math.log(w / h / leafAspect));
      };
      let columns = 1;
      for (let n = 2; n <= ids.length; n++) if (shape(n) < shape(columns)) columns = n;
      ids.forEach((c, i) => at.set(c, { x: pad.left + (i % columns) * (colW + GAP), y: below + Math.floor(i / columns) * (rowH + GAP) }));
    } else if (free.length > 0) {
      const s = shelves(free.map((c) => ({ id: c, ...sizeOf(c) })), { w: Math.max(1.2, aspect * 0.85), h: 1 }, GROUP_GAP);
      for (const [c, p] of s.at) at.set(c, { x: pad.left + p.x, y: below + p.y });
    }
    const all = extent(children, sizeOf, at);
    const own = extent(held, keptSizeOf, kept);
    size.set(id, { w: Math.max(all.w + pad.right, titleWidth(id)), h: Math.max(all.h, pad.top + 24) + pad.bottom });
    keptSize.set(id, { w: Math.max(own.w + pad.right, titleWidth(id)), h: Math.max(own.h, pad.top + 24) + pad.bottom });
  };

  const tops = kids.get(null) ?? [];
  await Promise.all(tops.filter((c) => groups.has(c)).map(lay));
  // On the stage: the kept where they were, and the rest as large as the fit allows, never past
  // FIT_MOST times its size, below them.
  const heldTops = tops.filter((c) => kept.has(c));
  const freeTops = tops.filter((c) => !kept.has(c));
  placeKept(heldTops, { top: -Infinity, left: -Infinity }, STAGE_GAP);
  if (freeTops.length > 0) {
    let [x0, y1] = [0, 0];
    if (heldTops.length > 0) {
      x0 = Math.min(...heldTops.map((c) => at.get(c)!.x));
      y1 = Math.max(...heldTops.map((c) => at.get(c)!.y + sizeOf(c).h)) + STAGE_GAP;
    }
    const stage = shelves(freeTops.map((c) => ({ id: c, ...sizeOf(c) })), stageBox, STAGE_GAP, FIT_MOST);
    for (const [c, p] of stage.at) at.set(c, { x: x0 + p.x, y: y1 + p.y });
  }
  return { at, shiftedFrom };
}

/**
 * The places of what is drawn: the kept ones, and the layout's for the rest, around them, made to
 * fill a stage of this size, less the fit's margins. Nothing is laid out when every node and group
 * is placed.
 */
export async function layout(v: Visible, kept: Places, stageBox: Size, titleWidth: (groupId: string) => number): Promise<Laid> {
  const began = performance.now();
  const node = nodeSizes(v, kept);
  const ids = drawnIds(v);
  const ran = !ids.every((id) => kept.has(id));
  const { at, shiftedFrom } = ran ? await laidOut(v, node, stageBox, titleWidth, kept) : { at: new Map(), shiftedFrom: new Map() };
  for (const id of ids) {
    const k = kept.get(id);
    if (!at.has(id)) at.set(id, k ? { x: k.x, y: k.y } : { x: 0, y: 0 });
  }
  const size = sizeGroups(v, at, node, titleWidth);
  return { at, shiftedFrom, size, node, ran, ms: Math.round(performance.now() - began) };
}
