// The living drawing's arithmetic and its reading of the map, apart from
// React Flow and from any stylesheet, so that a test in Node reads it too.
//
// - dotsOf: how many dots an edge of rate r a second carries, and how long one takes to cross.
// - joined: the map's edges between the parts drawn, joined on whole workload keys. Only an edge
//   whose two ends are each one named workload, both of them parts drawn, is a connection between
//   parts. An edge with shared holders or candidates at an end is never one: it is counted at the
//   part it is certain of. Edges of one pair and direction are added once.

import type { Edge, Party, Project, WorkloadKey } from "../types";
import type { PartsAt } from "./readings";

/** At most this many pairs the document does not list are drawn, those with most connections. */
export const MAP_PAIRS = 100;

/** `min(8, 1 + floor(log2(1 + r)))` dots, each crossing in `clamp(3 / (1 + log10(1 + r)), 0.8, 3)` seconds. */
export function dotsOf(rate: number): { count: number; seconds: number } {
  const r = Math.max(0, rate);
  const count = Math.min(8, 1 + Math.floor(Math.log2(1 + r)));
  const seconds = Math.min(3, Math.max(0.8, 3 / (1 + Math.log10(1 + r))));
  return { count, seconds };
}

export interface Pair {
  from: string;
  to: string;
  open: number;
  possible: number;
  /** False when any edge of the pair is of a direction not known: it is then drawn with no arrow, its ends in the order of their ids. */
  directed: boolean;
}

export interface Joined {
  /** The connections between parts drawn, most connections first: at most MAP_PAIRS of those the document does not list, and every one it does. */
  pairs: Pair[];
  /** By part: connections whose other end is not certain (shared holders, or candidates). */
  unsure: ReadonlyMap<string, number>;
  /** Pairs the document does not list that are past the bound, and not drawn. */
  left: number;
}

const sameKey = (a: WorkloadKey, b: { authority: string; kind: string; namespace: string; name: string }) => a.authority === b.authority && a.kind === b.kind && a.namespace === b.namespace && a.name === b.name;

/** The key of a pair, as `[data-edge]` names it: "FROM>TO". */
export const pairKey = (from: string, to: string) => `${from}>${to}`;

/**
 * The map's edges between the parts drawn. `listed` holds the pairs the document draws itself,
 * as "FROM>TO": they are always given, and never counted against the bound.
 */
export function joined(parts: PartsAt, project: Project, drawn: readonly string[], listed: ReadonlySet<string> = new Set()): Joined {
  const here = new Set(drawn);
  const workloads = project.parts.filter((p) => p.workload !== undefined && here.has(p.id));
  /** What a party is: one named workload drawn here, its part; shared or a guess, unsure; anything else, null. Any part id is a part, `unsure` among them. */
  const partOf = (party: Party): { part: string } | { unsure: true } | null => {
    if (typeof party !== "object") return null;
    if ("Workload" in party) {
      const id = workloads.find((p) => sameKey(party.Workload, p.workload!))?.id;
      return id === undefined ? null : { part: id };
    }
    if ("Holders" in party || "Candidates" in party) return { unsure: true };
    return null;
  };
  const byKey = new Map<string, Pair>();
  const unsure = new Map<string, number>();
  for (const edge of parts.edges as Edge[]) {
    const [c, s] = [partOf(edge.client), partOf(edge.server)];
    const connections = Number(edge.connections) || 0;
    const possible = Number(edge.possible) || 0;
    if ((c !== null && "unsure" in c) || (s !== null && "unsure" in s)) {
      const certain = c !== null && "part" in c ? c.part : s !== null && "part" in s ? s.part : null;
      if (certain !== null) unsure.set(certain, (unsure.get(certain) ?? 0) + connections);
      continue;
    }
    if (c === null || s === null || !("part" in c) || !("part" in s) || c.part === s.part) continue;
    const [client, server] = [c.part, s.part];
    const directed = edge.direction_known !== false;
    const [from, to] = directed || client < server ? [client, server] : [server, client];
    const key = `${pairKey(from, to)}${directed ? "" : "~"}`;
    const pair = byKey.get(key) ?? { from, to, open: 0, possible: 0, directed };
    pair.open += connections;
    pair.possible += possible;
    byKey.set(key, pair);
  }
  const most = (a: Pair, b: Pair) => b.open + b.possible - (a.open + a.possible) || (pairKey(a.from, a.to) < pairKey(b.from, b.to) ? -1 : 1);
  const all = [...byKey.values()].sort(most);
  const isListed = (p: Pair) => listed.has(pairKey(p.from, p.to)) || (!p.directed && listed.has(pairKey(p.to, p.from)));
  const unlisted = all.filter((p) => !isListed(p));
  const kept = new Set(unlisted.slice(0, MAP_PAIRS));
  return { pairs: all.filter((p) => isListed(p) || kept.has(p)), unsure, left: Math.max(0, unlisted.length - MAP_PAIRS) };
}

/** A card laid out: its place and its size. */
export interface Laid {
  id: string;
  x: number;
  y: number;
  width: number;
  height: number;
}

/**
 * A layout's places, each card wholly within 0 to `limit`, no two cards on one another. A layout
 * that fits is kept as it was laid. One that does not is cut into bands across its long side,
 * each band set below (or beside) the one before, a whole layout apart, so that each band is as
 * it was laid; and one that does not fit even so is set in rows, in the order laid.
 */
export function fitPlaces(laid: readonly Laid[], limit: number): Map<string, { x: number; y: number }> {
  const MARGIN = 40;
  const GAP = 48;
  const out = (places: { id: string; x: number; y: number }[]) => new Map(places.map((p) => [p.id, { x: p.x, y: p.y }]));
  if (laid.length === 0) return new Map();
  const right = Math.max(...laid.map((c) => c.x + c.width));
  const bottom = Math.max(...laid.map((c) => c.y + c.height));
  const wide = Math.max(...laid.map((c) => c.width));
  const high = Math.max(...laid.map((c) => c.height));
  // Places are in the order laid.
  const inside = (places: { x: number; y: number }[]) => places.every((p, i) => p.x >= 0 && p.y >= 0 && p.x + laid[i].width <= limit && p.y + laid[i].height <= limit);
  const asLaid = laid.map((c) => ({ id: c.id, x: c.x, y: c.y }));
  if (inside(asLaid)) return out(asLaid);
  // Bands along x, each `size` long, set below the one before; or along y, set beside.
  const banded = (along: "x" | "y") => {
    const size = limit - MARGIN - (along === "x" ? wide : high);
    if (size <= 0) return null;
    const span = (along === "x" ? bottom : right) + GAP;
    return laid.map((c) => {
      const v = Math.max(0, (along === "x" ? c.x : c.y) - MARGIN);
      const k = Math.floor(v / size);
      return along === "x" ? { id: c.id, x: MARGIN + v - k * size, y: c.y + k * span } : { id: c.id, x: c.x + k * span, y: MARGIN + v - k * size };
    });
  };
  for (const along of right - limit >= bottom - limit ? (["x", "y"] as const) : (["y", "x"] as const)) {
    const places = banded(along);
    if (places !== null && inside(places)) return out(places);
  }
  // Rows, in the order laid: left to right, then top to bottom.
  const columns = Math.max(1, Math.floor((limit - MARGIN) / (wide + GAP)));
  const order = [...laid].sort((a, b) => a.x - b.x || a.y - b.y);
  return out(order.map((c, i) => ({ id: c.id, x: MARGIN + (i % columns) * (wide + GAP), y: MARGIN + Math.floor(i / columns) * (high + GAP) })));
}

/** "the 5 minutes before V", "the 90 seconds before V". */
export function lookbackWords(seconds: number): string {
  if (seconds % 3600 === 0 && seconds >= 3600) return seconds === 3600 ? "the hour before V" : `the ${seconds / 3600} hours before V`;
  if (seconds % 60 === 0 && seconds >= 60) return seconds === 60 ? "the minute before V" : `the ${seconds / 60} minutes before V`;
  return `the ${seconds} seconds before V`;
}

/** "3 open, 1 possible, in the 5 minutes before V", with "direction not known" for a pair drawn with no arrow. */
export function pairWords(pair: Pair, lookbackS: number): string {
  const counts = [`${pair.open.toLocaleString("en-US")} open`, ...(pair.possible > 0 ? [`${pair.possible.toLocaleString("en-US")} possible`] : [])];
  return `${counts.join(", ")}, in ${lookbackWords(lookbackS)}${pair.directed ? "" : "; direction not known"}`;
}

/** "2 connections whose other end is not certain". */
export const unsureWords = (n: number) => `${n.toLocaleString("en-US")} connection${n === 1 ? "" : "s"} whose other end is not certain`;

/** "200 more connections between parts are not drawn". */
export const leftWords = (n: number) => `${n.toLocaleString("en-US")} more connection${n === 1 ? " between parts is" : "s between parts are"} not drawn`;

/** "A", "A, and B", "A, B, and C": titles may hold commas, so the last is always set off by one. */
export function listed(items: string[]): string {
  if (items.length <= 1) return items.join("");
  return `${items.slice(0, -1).join(", ")}, and ${items[items.length - 1]}`;
}
