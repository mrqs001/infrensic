// The map's kept places: where each node and group was put, and which groups are
// folded. Every reading of the routes' shapes is here, so that a difference is a change of this
// file alone.
//
// - The document: `{ "schema": "infrensic.map-places/1", "places": { ID: { "x": n, "y": n } },
//   "folded": [ID] }`; IDs are the map's node and group IDs, at most 300 bytes each, at most 2,000
//   places, coordinates whole numbers from −100,000 to 100,000.
// - The routes: GET and PUT `/v1/projects/{name}/map-places` under a project, `/v1/map-places`
//   for Everything; Everything else keeps its own in Everything's document, under IDs that begin
//   `else:` (`Space`), so that neither scope's moves change how the other is drawn, and Arrange
//   clears its own scope's alone. A GET answers the text with `ETag: "N"`,
//   or, with none kept yet, a 404 whose words say it "has no kept places yet"; a PUT is made with
//   `If-None-Match: *` and changed with `If-Match: "N"`, and answers `{ version, unchanged? }`, or
//   412 with `{ current }`, as dashboards do. A named read token's PUT is a 403: its words are said,
//   and the map goes on, its moves not kept. Folded IDs are each listed once, at most 2,000.
// - A 404 whose words begin "not built yet" is a server without the routes: the map works with
//   nothing kept, writes nothing, and says so in one line.
// - Places are configuration, not evidence: a held page draws the current ones.
//
// Writing (the Keeper): one PUT for each move, a drag or a key move or a fold, one at a time, each
// made of the newest version known with the moves before it applied. A move is what the gesture
// changed, and the places of what was drawn and not yet kept; applied to another head, it changes
// only those. On a 412 the head is read, the one move is put on it and written once more; a second
// 412 drops that move and says "Another change to the map's places came first: move it again."
// What is written stays within 2,000 places and 256 KiB: the gesture's own places take the room
// first, then the places of what was drawn; what does not fit is said in one line, and a gesture
// with no room is drawn and not written.
// What is drawn is the head with every move not yet written put on it, so that an answer that
// comes after a later move never undoes that move. Leaving a map detaches its listeners. Its
// accepted gestures finish before another view of the same document reads its places.

import { big, cancelled, refusal, send, type Sent } from "../api";
import { projectOf, type Scope } from "../scope";

export const SCHEMA = "infrensic.map-places/1";
export const MAX_PLACES = 2000;
export const MAX_FOLDED = 2000;
export const MAX_ID_BYTES = 300;
export const MAX_COORD = 100_000;
/** The document's text, at most: the server refuses a longer one. */
export const MAX_TEXT = 256 * 1024;

type Point = { x: number; y: number };

export interface PlacesDoc {
  schema: typeof SCHEMA;
  places: Record<string, Point>;
  folded: string[];
}

export const EMPTY: PlacesDoc = { schema: SCHEMA, places: {}, folded: [] };

/** Whose places a scope draws and writes: a project's, or Everything's for Everything and Everything else. */
export const placesOwner = (scope: Scope): string | null => projectOf(scope);

export function placesPath(owner: string | null): string {
  return owner === null ? "/v1/map-places" : `/v1/projects/${encodeURIComponent(owner)}/map-places`;
}

/** The words said while the server does not keep places. */
export const NOT_KEPT = "Places are not kept yet: this server does not keep the map's places, so a move lasts until the page is left.";
export const CAME_FIRST = "Another change to the map's places came first: move it again.";

const bytes = (s: string) => new TextEncoder().encode(s).length;
const coord = (n: number) => Math.max(-MAX_COORD, Math.min(MAX_COORD, Math.round(n)));
const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
const num = (v: unknown): number | null => (typeof v === "number" ? v : typeof v === "bigint" ? Number(v) : null);

/** The document a GET answered, or why it is not one. */
export function readDoc(body: unknown): PlacesDoc | string {
  if (!isObject(body) || body.schema !== SCHEMA) return `the map's places are not a ${SCHEMA} document`;
  const places: PlacesDoc["places"] = {};
  if (isObject(body.places)) {
    for (const [id, p] of Object.entries(body.places)) {
      const x = isObject(p) ? num(p.x) : null;
      const y = isObject(p) ? num(p.y) : null;
      if (x !== null && y !== null) places[id] = { x, y };
    }
  }
  const folded = Array.isArray(body.folded) ? body.folded.filter((f): f is string => typeof f === "string") : [];
  return { schema: SCHEMA, places, folded };
}

/** A document's text: its places by id, so that the same places are the same text. */
export function textOf(doc: PlacesDoc): string {
  const places = Object.fromEntries(Object.keys(doc.places).sort().map((id) => [id, { x: doc.places[id].x, y: doc.places[id].y }]));
  return `${JSON.stringify({ schema: SCHEMA, places, folded: [...new Set(doc.folded)].sort() })}\n`;
}

export type Read = { kept: PlacesDoc; version: bigint } | { none: true } | { unbuilt: true } | { refused: string };

const unbuilt = (s: Sent) => (s.status === 404 || s.status === 405) && /^not built yet/.test(refusal(s));

/** The places kept for an owner: its document and version, none kept yet, a server without the routes, or a refusal. */
export async function readPlaces(owner: string | null, signal?: AbortSignal): Promise<Read> {
  let s: Sent;
  try {
    s = await send("GET", placesPath(owner), {}, {}, signal);
  } catch (e) {
    if (cancelled(e)) throw e;
    return { refused: "the server could not be reached" };
  }
  if (unbuilt(s)) return { unbuilt: true };
  // None kept yet is a 404 in these words; a 404 of a project not there, or removed, is a refusal.
  if (s.status === 404 && /has no kept places yet/.test(refusal(s))) return { none: true };
  if (s.status !== 200) return { refused: refusal(s) };
  // The document is the body itself, or, should the route wrap it, its `document`.
  const body = isObject(s.body) && isObject(s.body.document) ? s.body.document : s.body;
  const doc = readDoc(body);
  if (typeof doc === "string") return { refused: doc };
  const version = s.etag ?? (isObject(s.body) && num(s.body.version) !== null ? big(s.body.version as number) : null);
  if (version === null) return { refused: "the server did not say which version of the map's places this is" };
  return { kept: doc, version };
}

export type Wrote = { stored: bigint } | { stale: true } | { unbuilt: true } | { refused: string };

/** Writes a document: made with `If-None-Match: *` where none is kept (`base` null), changed with `If-Match` its base. */
export async function writePlaces(owner: string | null, doc: PlacesDoc, base: bigint | null): Promise<Wrote> {
  let s: Sent;
  try {
    s = await send("PUT", placesPath(owner), {}, base === null ? { body: textOf(doc), ifNoneMatch: "*" } : { body: textOf(doc), ifMatch: base });
  } catch (e) {
    if (cancelled(e)) throw e;
    return { refused: "the server could not be reached" };
  }
  if (unbuilt(s)) return { unbuilt: true };
  const body = s.body as { version?: number | bigint; unchanged?: boolean } | null;
  if (s.status >= 200 && s.status <= 299) {
    const v = body && body.version !== undefined ? big(body.version) : s.etag;
    return v === null ? { refused: "the server did not say which version it kept" } : { stored: v };
  }
  if (s.status === 412) return { stale: true };
  return { refused: refusal(s) };
}

// ---- Moves. ----

export interface Move {
  /** What the gesture put: each wins over the head's. */
  set?: Record<string, Point>;
  /** Fill a missing place, or adjust a displaced one if the head still holds its old position. */
  fill?: Record<string, Point & { from?: Point }>;
  /** Of the groups filled, those drawn folded then: folded with their place. */
  foldedNow?: string[];
  /** A group folded or unfolded. */
  fold?: { id: string; on: boolean; idle?: boolean };
  /** "Arrange": every place and fold cleared. */
  clear?: true;
}

/** What of a move could not be kept within the document's bounds: the gesture itself, or only the places it filled. */
export type Unkept = "move" | "rest" | null;

/**
 * A move put on a document, within the document's bounds (2,000 places, 2,000 folded, IDs of 300
 * bytes, 256 KiB of text): what the gesture set first, then what it filled, so that the reader's
 * own move takes the room left. Its IDs are of `space` (below), and Arrange clears that space alone.
 */
export function applyMoveSaid(doc: PlacesDoc, move: Move, space: Space = "", bounded = true): { doc: PlacesDoc; unkept: Unkept } {
  const mine = (id: string) => inSpace(id, space);
  if (move.clear) {
    const places = Object.fromEntries(Object.entries(doc.places).filter(([id]) => !mine(id)));
    return { doc: { schema: SCHEMA, places, folded: doc.folded.filter((id) => !mine(id)) }, unkept: null };
  }
  const places = { ...doc.places };
  const folded = new Set(doc.folded);
  // The text's length as textOf writes it, kept as places are put.
  let size = bytes(textOf({ schema: SCHEMA, places, folded: [...folded] }));
  let count = Object.keys(places).length;
  const placeText = (p: { x: number; y: number }) => `:{"x":${p.x},"y":${p.y}}`.length;
  const put = (local: string, p: { x: number; y: number }) => {
    const id = space + local;
    if (bounded && bytes(id) > MAX_ID_BYTES) return false;
    const at = { x: coord(p.x), y: coord(p.y) };
    const was = places[id];
    const grows = was ? placeText(at) - placeText(was) : bytes(JSON.stringify(id)) + placeText(at) + (count > 0 ? 1 : 0);
    if (bounded && ((!was && count >= MAX_PLACES) || size + grows > MAX_TEXT)) return false;
    places[id] = at;
    size += grows;
    if (!was) count += 1;
    return true;
  };
  const fold = (local: string) => {
    const id = space + local;
    if (folded.has(id)) return true;
    const grows = bytes(JSON.stringify(id)) + (folded.size > 0 ? 1 : 0);
    if (bounded && (bytes(id) > MAX_ID_BYTES || folded.size >= MAX_FOLDED || size + grows > MAX_TEXT)) return false;
    folded.add(id);
    size += grows;
    return true;
  };
  let unkept: Unkept = null;
  for (const [id, p] of Object.entries(move.set ?? {})) if (!put(id, p)) unkept = "move";
  if (move.fold) {
    if (!move.fold.on) {
      if (folded.delete(space + move.fold.id)) size = bytes(textOf({ schema: SCHEMA, places, folded: [...folded] }));
      // An idle group without a place starts folded. Its place is part of the unfold itself.
      if (move.fold.idle && !(space + move.fold.id in places)) {
        const p = move.fill?.[move.fold.id];
        if (!p || !put(move.fold.id, p)) unkept = "move";
      }
    } else if (!fold(move.fold.id)) unkept = "move";
  }
  // The group the gesture folded or unfolded is as the gesture left it, whatever was drawn before.
  const now = new Set((move.foldedNow ?? []).filter((id) => id !== move.fold?.id));
  for (const [id, p] of Object.entries(move.fill ?? {})) {
    const was = places[space + id];
    if (p.from) {
      if (move.set?.[id] || !was || was.x !== p.from.x || was.y !== p.from.y) continue;
      if (!put(id, p)) unkept ??= "rest";
      continue;
    }
    if (was) continue;
    // A group drawn folded is kept with its place and its fold, or not at all.
    if (!put(id, p)) unkept ??= "rest";
    else if (now.has(id) && !fold(id)) {
      delete places[space + id];
      unkept ??= "rest";
      size = bytes(textOf({ schema: SCHEMA, places, folded: [...folded] }));
      count -= 1;
    }
  }
  return { doc: { schema: SCHEMA, places, folded: [...folded] }, unkept };
}

export const applyMove = (doc: PlacesDoc, move: Move, space: Space = ""): PlacesDoc => applyMoveSaid(doc, move, space).doc;

// ---- Spaces: Everything else's places, kept in Everything's document apart from Everything's. ----

/**
 * Whose layout a document's entry is: Everything else lays out a smaller map than Everything, so
 * its places are kept under IDs that begin `else:`, which no node or group of the map's has; a
 * project's and Everything's own are kept under the map's IDs as they are. So a move under
 * Everything else never changes how Everything is drawn.
 */
export type Space = "" | "else:";
export const ELSE: Space = "else:";
export const placesSpace = (scope: Scope): Space => (scope === "unclaimed" ? ELSE : "");
const inSpace = (id: string, space: Space) => (space === "" ? !id.startsWith(ELSE) : id.startsWith(space));

/** A space's places and folds, under the map's own IDs. */
export function ofSpace(doc: PlacesDoc, space: Space): PlacesDoc {
  const strip = (id: string) => id.slice(space.length);
  return {
    schema: SCHEMA,
    places: Object.fromEntries(Object.entries(doc.places).filter(([id]) => inSpace(id, space)).map(([id, p]) => [strip(id), p])),
    folded: doc.folded.filter((id) => inSpace(id, space)).map(strip),
  };
}

/** Said when the document's bounds leave no room: for the gesture itself, or for the places of what was not moved. */
export const FULL_MOVE = "This move is drawn and not kept: the map's places are full, at most 2,000 places in 256 KiB. Arrange clears them.";
export const FULL_REST = "The map's places are full, at most 2,000 places in 256 KiB: what was not moved is not all kept, and is laid out again after a reload.";

export type Status = "reading" | "kept" | "unbuilt" | "refused";

// Everything and Everything else read and write the same head, even when the view changes.
const pending = new Map<string | null, Promise<void>>();
/** A failure that arrived after the reader left is said on the next visit to that map. */
const unsaid = new Map<string, string>();
function inOrder(owner: string | null, work: () => Promise<void>) {
  const done = (pending.get(owner) ?? Promise.resolve()).then(work, work);
  pending.set(owner, done);
  const release = () => { if (pending.get(owner) === done) pending.delete(owner); };
  void done.then(release, release);
}

/** The kept places of one owner, and the moves being written to them. */
export class Keeper {
  status: Status = "reading";
  /** The head: what the server keeps, as last read or written. */
  private base: PlacesDoc = EMPTY;
  private version: bigint | null = null;
  private queue: Move[] = [];
  private started = false;
  private listeners = new Set<() => void>();
  /** Said under the map: the routes missing, a refusal, a move another change came before. */
  words: string | null = null;
  /** What is drawn: the head, then gestures that only fit locally, then the gestures still waiting. */
  doc: PlacesDoc = EMPTY;
  /** Of what is drawn, this keeper's space, under the map's own IDs. */
  view: PlacesDoc = EMPTY;
  /** Moves the document's bounds left out: drawn for as long as the page shows this map, never written. */
  private unkept: Move[] = [];

  constructor(
    readonly owner: string | null,
    readonly space: Space = "",
  ) {}

  /** Start once the map is mounted. Reattaching a listener can use the same read. */
  start() {
    if (this.started) return;
    this.started = true;
    inOrder(this.owner, () => this.read(false));
  }

  subscribe = (l: () => void) => {
    this.listeners.add(l);
    return () => void this.listeners.delete(l);
  };

  move(m: Move) {
    if (this.status === "unbuilt" || this.status === "refused") {
      // Nothing is written: the move is drawn for as long as the page shows this map.
      this.base = applyMoveSaid(this.doc, m, this.space, false).doc;
      this.unkept = [];
    } else {
      if (this.words === CAME_FIRST) this.words = null;
      this.queue.push(m);
      inOrder(this.owner, () => this.write(m));
    }
    this.emit();
  }

  get saving(): boolean {
    return this.queue.length > 0;
  }

  get keptVersion(): bigint | null {
    return this.version;
  }

  private say(words: string) {
    this.words = words;
    if (this.listeners.size === 0) unsaid.set(placesPath(this.owner) + this.space, words === FULL_MOVE ? "A move made before you left was not kept because the map's places are full. Arrange clears them." : words);
  }

  private drawn() {
    return [...this.unkept, ...this.queue].reduce((d, m) => applyMoveSaid(d, m, this.space, false).doc, this.base);
  }

  private emit() {
    this.doc = this.drawn();
    this.view = ofSpace(this.doc, this.space);
    for (const l of this.listeners) l();
  }

  /** Reads the head. `again`: after a 412, the moves waiting are kept and put on it. */
  private async read(again: boolean): Promise<void> {
    const r = await readPlaces(this.owner);
    if ("kept" in r) {
      this.base = r.kept;
      this.version = r.version;
      this.status = "kept";
    } else if ("none" in r) {
      this.base = EMPTY;
      this.version = null;
      this.status = "kept";
    } else if ("unbuilt" in r) this.stop("unbuilt", NOT_KEPT);
    else if (!again) this.stop("refused", `The map's places could not be read, so none are drawn or kept: ${r.refused}`);
    else this.stop("refused", `The map's places could not be read again, so this move is not kept: ${r.refused}`);
    if (!again && this.status === "kept" && this.listeners.size > 0) {
      const key = placesPath(this.owner) + this.space;
      this.words = unsaid.get(key) ?? this.words;
      unsaid.delete(key);
    }
    this.emit();
  }

  /** No more writes: what is drawn stays drawn, and the words say why it is not kept. */
  private stop(status: Status, words: string) {
    this.status = status;
    if (this.queue.length > 0) this.say(words);
    else this.words = words;
    this.base = this.drawn();
    this.unkept = [];
    this.queue = [];
  }

  private async write(move: Move, retried = false): Promise<void> {
    if (this.status !== "kept") return;
    // Newer gestures replace local-only places and folds in the same order as kept ones.
    this.unkept = this.unkept.filter((local) => {
      if (move.clear) return false;
      for (const id of Object.keys(move.set ?? {})) delete local.set?.[id];
      if (move.fold && local.fold?.id === move.fold.id) delete local.fold;
      return local.fold !== undefined || Object.keys(local.set ?? {}).length > 0;
    });
    const { doc: body, unkept } = applyMoveSaid(this.base, move, this.space);
    if (unkept === "move") {
      this.queue.shift();
      this.unkept.push({ ...move, set: { ...move.set } });
      this.say(FULL_MOVE);
      this.emit();
      return;
    }
    const w = await writePlaces(this.owner, body, this.version);
    if ("stored" in w) {
      this.base = body;
      this.version = w.stored;
      this.queue.shift();
      if (this.unkept.length) this.say(FULL_MOVE);
      else if (unkept === "rest") this.say(FULL_REST);
      else if (this.words === FULL_MOVE || this.words === FULL_REST) this.words = null;
    } else if ("stale" in w) {
      if (retried) {
        this.queue.shift();
        this.say(CAME_FIRST);
      }
      await this.read(true);
      if (!retried) await this.write(move, true);
      return;
    } else if ("unbuilt" in w) this.stop("unbuilt", NOT_KEPT);
    else this.stop("refused", `The map's places are not kept: ${w.refused}`);
    this.emit();
  }
}
