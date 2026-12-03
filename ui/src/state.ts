// The page's place, kept in the address: its time, view, selection and filters. Never the token,
// which stays in memory (api.ts).
//
// Time is following or frozen. A following page shows the last LENGTH up to the newest scan any
// host has made, and moves every 30 s; its address holds the length alone: `?range=1h`. A frozen
// page holds exact decimal nanoseconds for its range and V, and its K:
// `?from=1800000000000000001&to=1800003600000000001&v=1800001234567890124&k=0`. Times past 2^53
// stay BigInt from the address to the question, never a JavaScript number.
//
// A change of range is a new entry in history, so the browser's Back restores the range before
// it, and so does `z` after a zoom. Everything else replaces the entry it is in. V stays where it
// is through zoom, `z` and Back, unless it falls outside the range: then it is the range's end.
//
// The project is the page's top level, and an address names one board:
// - following: `?view=board&project=P`, with `&dash=S` for a dashboard other than the landing,
//   `&range=L`, `&var.NAME=VALUE` for each variable chosen, and `&any=NAME` for a variable set to
//   any against its own default;
// - held: `dash`, `dv` (the dashboard's version), `pv` (the project's), `from`, `to`, `v` and `k`,
//   all of them, with the variables.
// An address that lacks some is resolved by the board and rewritten once (settleBoard), so that
// it says what the page shows. A new project, dashboard or version is a new entry, and so is
// leaving the board for Explore or coming back: Back and Forward restore such an entry whole,
// with its own V and versions. V is kept through a change of range only between entries of one
// board.
//
// Explore is scoped: `project=P` shows P alone, `unclaimed=yes` what no
// project claims, and an address with neither everything. A held Explore page of P also writes
// `pv`, P's version, once its clock has said it (settleExplore), and `part=ID` narrows Logs and
// Traces to one of P's parts. A view keeps its scope when another view is chosen; another scope
// (setScope) is a new entry. A link into Explore from a board (exploreAddress, openExplore) is a
// new entry, and carries the board's project, and on a held board its time and `pv`.

import { HOUR, MINUTE, NS, stepOf } from "./time";
import { scopeKey, scopeOf, type Scope } from "./scope";
import type { Kind, WorkloadKey } from "./types";

export const MAX_RANGE = 30n * 24n * HOUR;
export const DEFAULT_RANGE = HOUR;
export const PRESETS: { label: string; length: bigint }[] = [
  { label: "15 min", length: 15n * MINUTE },
  { label: "1 h", length: HOUR },
  { label: "6 h", length: 6n * HOUR },
  { label: "24 h", length: 24n * HOUR },
  { label: "7 d", length: 7n * 24n * HOUR },
  { label: "30 d", length: 30n * 24n * HOUR },
];
export const EXTRA_PRESETS: { label: string; length: bigint }[] = [
  { label: "5 min", length: 5n * MINUTE },
  { label: "30 min", length: 30n * MINUTE },
  { label: "12 h", length: 12n * HOUR },
  { label: "14 d", length: 14n * 24n * HOUR },
];

export type View = "board" | "services" | "logs" | "traces" | "platform" | "map" | "ports" | "hosts" | "storage";
/** Explore's views, each of the place's scope: a project, everything, or what no project claims. */
export const VIEWS: { id: Exclude<View, "board">; label: string }[] = [
  { id: "services", label: "Services" },
  { id: "logs", label: "Logs" },
  { id: "traces", label: "Traces" },
  { id: "platform", label: "Platform" },
  { id: "map", label: "Map" },
  { id: "ports", label: "Ports" },
  { id: "hosts", label: "Hosts" },
  { id: "storage", label: "Data & Storage" },
];
// The page lands on a board: the first project's landing, when the address names none.
export const DEFAULT_VIEW: View = "board";
/**
 * A legacy overview address opens its scoped project's landing, or the first project's landing
 * when the address has no project. Its time is preserved:
 * held if it was held, with its `pv`. What only Explore read of it (Everything else, a part, a
 * workload, filters, the map's options, a view's choices) is not carried, and the address is
 * written anew in the same entry (settleAddress), so that Back never returns to the view. The
 * dashboard slug `overview`, orchard's landing, is another thing: `dash=overview` stays.
 */
const REMOVED_VIEW = "overview";

/** Whether a view reads one part of a project alone, when the place names one (`part=ID`). */
export function readsParts(view: View): boolean {
  return view === "logs" || view === "traces";
}

export type Time = { following: true; length: bigint } | { following: false; from: bigint; to: bigint; v: bigint; k: bigint };

/** Conditions on log lines and spans, as the API takes them: `where` all hold, and one `or` at least when given. */
export interface Filters {
  where: string[];
  or: string[];
  text: string;
}

export interface Place {
  time: Time;
  view: View;
  selected: WorkloadKey | null;
  filters: Filters;
  /** The map's connections: those open within this many seconds before V. */
  lookbackS: number;
  /** Whether the map draws node agents' own connections. */
  nodeAgents: boolean;
  /** A view's own choice: the Logs view's preset, the Traces view's order. Empty when none. */
  preset: string;
  order: string;
  /** What a view has open: a line's request in Logs, a trace in Traces. Empty when nothing. */
  open: string;
  /** The project the board is of; in Explore, the project it shows (its scope). Null: the board of the first by name, and Explore of everything. */
  project: string | null;
  /** Explore of what no project claims (`unclaimed=yes`). Never with a project. */
  unclaimed: boolean;
  /** One of the project's parts, that Logs and Traces read alone (`part=ID`). Null: the whole project. */
  part: string | null;
  /** The dashboard's slug. Null: the project's landing. */
  dash: string | null;
  /** The versions a held board is of. Null on a following page, which shows the current ones, and where a held link names none. */
  dashVersion: bigint | null;
  projectVersion: bigint | null;
  /** Each variable's chosen value, and the variables set to any against their own default. */
  values: Readonly<Record<string, string>>;
  anys: readonly string[];
  /** The address gave no time: a board takes its dashboard's own range, and writes it (settleBoard). */
  bare: boolean;
}

const KINDS: Kind[] = ["K8s", "Compose", "Container", "Unit", "Process", "Unidentified"];
const DEFAULT_LOOKBACK_S = 300;
/** The lookbacks the page offers, and the server takes: any other in an address is the default. */
const LOOKBACKS_S = [60, 300, 900];

/** A whole number of nanoseconds, or a K, written in decimal: at most 20 digits, within 64 bits. */
function exact(text: string | null): bigint | null {
  if (text === null || !/^\d{1,20}$/.test(text)) return null;
  const n = BigInt(text);
  return n < 2n ** 64n ? n : null;
}

/** "15m", "1h", "7d", "90s": a following range's length. */
export function lengthText(length: bigint): string {
  const day = 24n * HOUR;
  if (length >= 2n * day && length % day === 0n) return `${length / day}d`;
  if (length % HOUR === 0n) return `${length / HOUR}h`;
  if (length % MINUTE === 0n) return `${length / MINUTE}m`;
  return `${length / NS}s`;
}

/** A length written "90s", "15m", "6h" or "7d", however long: null when it is not one. */
function lengthOf(text: string | null | undefined): bigint | null {
  const m = text && /^(\d{1,6})(s|m|h|d)$/.exec(text);
  if (!m) return null;
  const length = BigInt(m[1]) * { s: NS, m: MINUTE, h: HOUR, d: 24n * HOUR }[m[2] as "s" | "m" | "h" | "d"];
  return length > 0n ? length : null;
}

function readLength(text: string | null): bigint | null {
  const length = lengthOf(text);
  return length !== null && length <= MAX_RANGE ? length : null;
}

/**
 * The range a dashboard asks for with `time.default`: days are taken, and the page shows at most
 * 24 hours. `cut` is the default as written when it asked for more. With none, or one that is no
 * length, it is the page's own hour.
 */
export function defaultRange(text: string | null | undefined): { length: bigint; cut: string | null } {
  const length = lengthOf(text);
  if (length === null) return { length: DEFAULT_RANGE, cut: null };
  return length > MAX_RANGE ? { length: MAX_RANGE, cut: text! } : { length, cut: null };
}

/** A name a variable can have, as the dashboard's schema has it. */
const VARIABLE = /^[a-z_][a-z0-9_]*$/;

/** `AUTHORITY,KIND,NAMESPACE,NAME`, as the API names a workload. A name may hold commas; the rest do not. */
export function selectionText(k: WorkloadKey): string {
  return `${k.authority},${k.kind},${k.namespace},${k.name}`;
}

function readSelection(text: string | null): WorkloadKey | null {
  if (!text) return null;
  const parts = text.split(",");
  if (parts.length < 4) return null;
  const [authority, kind, namespace] = parts;
  if (!KINDS.includes(kind as Kind)) return null;
  return { authority, kind: kind as Kind, namespace, name: parts.slice(3).join(",") };
}

export function readPlace(search: string): Place {
  const q = new URLSearchParams(search);
  if (q.get("view") === REMOVED_VIEW) {
    const landing = new URLSearchParams({ view: "board" });
    for (const key of ["project", "pv", "range", "from", "to", "v", "k"]) if (q.has(key)) landing.set(key, q.get(key)!);
    return readPlace(`?${landing}`);
  }
  const view: View = q.get("view") === "board" ? "board" : (VIEWS.find((v) => v.id === q.get("view"))?.id ?? DEFAULT_VIEW);
  const [from, to, v, k] = ["from", "to", "v", "k"].map((name) => exact(q.get(name)));
  let time: Time;
  let bare = false;
  if (from !== null && to !== null && k !== null && to > from && to - from <= MAX_RANGE) {
    time = { following: false, from, to, v: v !== null && v >= from && v <= to ? v : to, k };
  } else {
    const length = readLength(q.get("range"));
    bare = length === null;
    time = { following: true, length: length ?? DEFAULT_RANGE };
  }
  const lookback = Number(q.get("lookback"));
  const values: Record<string, string> = {};
  for (const [key, value] of q) {
    const name = key.startsWith("var.") ? key.slice(4) : "";
    if (VARIABLE.test(name)) Object.defineProperty(values, name, { value, enumerable: true, writable: true, configurable: true });
  }
  const named = (key: string) => /^[a-z0-9][a-z0-9-]{0,62}$/.test(q.get(key) ?? "") ? q.get(key) : null;
  const project = named("project");
  return {
    time,
    view,
    project,
    // Everything else is no project's: an address that names one too shows the project.
    unclaimed: view !== "board" && project === null && q.get("unclaimed") === "yes",
    // A part narrows Logs and Traces, and is of a project.
    part: project !== null && readsParts(view) ? named("part") : null,
    dash: named("dash"),
    // A following page shows the current versions: one named in its address is dropped.
    dashVersion: time.following ? null : exact(q.get("dv")),
    projectVersion: time.following ? null : exact(q.get("pv")),
    values,
    anys: [...new Set(q.getAll("any").filter((name) => VARIABLE.test(name) && !Object.prototype.hasOwnProperty.call(values, name)))],
    bare,
    selected: readSelection(q.get("sel")),
    filters: { where: q.getAll("where").filter(Boolean), or: q.getAll("or").filter(Boolean), text: q.get("text") ?? "" },
    lookbackS: LOOKBACKS_S.includes(lookback) ? lookback : DEFAULT_LOOKBACK_S,
    nodeAgents: q.get("agents") !== "hidden",
    preset: q.get("preset") ?? "",
    order: q.get("order") ?? "",
    open: q.get("open") ?? "",
  };
}

/** The address's query: the view first, then the board it names or Explore's scope, then time, then the rest. */
export function writePlace(p: Place): string {
  const q = new URLSearchParams();
  q.set("view", p.view);
  if (p.view === "board") {
    if (p.project !== null) q.set("project", p.project);
    if (p.dash !== null) q.set("dash", p.dash);
    if (!p.time.following && p.dashVersion !== null) q.set("dv", String(p.dashVersion));
    if (!p.time.following && p.projectVersion !== null) q.set("pv", String(p.projectVersion));
  } else if (p.project !== null) {
    // Explore of one project, at the version a held page shows.
    q.set("project", p.project);
    if (!p.time.following && p.projectVersion !== null) q.set("pv", String(p.projectVersion));
  } else if (p.unclaimed) q.set("unclaimed", "yes");
  if (p.time.following) {
    // A board not yet read has no range to write: its dashboard's own is written once it is.
    if (!(p.view === "board" && p.bare)) q.set("range", lengthText(p.time.length));
  } else {
    q.set("from", String(p.time.from));
    q.set("to", String(p.time.to));
    q.set("v", String(p.time.v));
    q.set("k", String(p.time.k));
  }
  if (p.project !== null && p.part !== null && readsParts(p.view)) q.set("part", p.part);
  if (p.selected) q.set("sel", selectionText(p.selected));
  for (const c of p.filters.where) q.append("where", c);
  for (const c of p.filters.or) q.append("or", c);
  if (p.filters.text) q.set("text", p.filters.text);
  if (p.lookbackS !== DEFAULT_LOOKBACK_S) q.set("lookback", String(p.lookbackS));
  if (!p.nodeAgents) q.set("agents", "hidden");
  if (p.preset) q.set("preset", p.preset);
  if (p.order) q.set("order", p.order);
  if (p.open) q.set("open", p.open);
  if (p.view === "board") {
    for (const [name, value] of Object.entries(p.values)) q.set(`var.${name}`, value);
    for (const name of p.anys) q.append("any", name);
  }
  return `?${q}`;
}

// ---- The place as the page's one store, in step with the address and history. ----

/** How an entry came to be: a range chosen, dragged out, zoomed by keys, or widened by `z`; or another board, or Explore, opened. */
export type How = "pick" | "drag" | "keys" | "z" | "open";

let place: Place = readPlace(window.location.search);
const listeners = new Set<() => void>();

export function getPlace(): Place {
  return place;
}

/**
 * The address written as the place it opens, so it always says what the page shows. After the
 * token is taken from it. A board's address is the board's to write, once it knows what it
 * shows (settleBoard).
 */
export function settleAddress() {
  // The token's removal wrote the entry anew: it is marked again.
  mark();
  // An address of the removed view is written at once as the landing it opens, before the board settles it further.
  const removed = new URLSearchParams(window.location.search).get("view") === REMOVED_VIEW;
  if (window.location.hash || (place.view === "board" && !removed)) return;
  const address = window.location.pathname + writePlace(place);
  if (address !== here()) window.history.replaceState({ ...(window.history.state as object | null), i: index, id, at: address }, "", address);
}

export function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function publish(next: Place) {
  place = next;
  listeners.forEach((l) => l());
}

/** Asked before the page goes to a place: true lets it go. A board with a draft asks for confirmation first. */
type Guard = (next: Place) => boolean;
let guard: Guard | null = null;

/** Sets what is asked before the page leaves where it is, Back and Forward included. Returns how to stop asking. */
export function guardLeaving(given: Guard): () => void {
  guard = given;
  return () => {
    if (guard === given) guard = null;
  };
}

// Each entry of the tab's history the page is on has two marks in its state: `i`, its place in
// the tab's history, so that a Back or Forward declined is undone by going the same distance the
// other way; and `id`, an identity no other entry has, so that what was made for one entry (an
// opening, a restore) is never taken for another made later at the same place. Where the browser
// has the Navigation API, both are the browser's own: the entry's index and its key, which no
// other entry shares whoever pushed it. Without it, the page's marks: the entry the page is loaded
// in is marked at once; an entry pushed by another hand is marked when the page comes to it.
// Marks are the entry's own only when they name the address they were written for (`at`): another
// hand that pushes an address with a state copied from any entry, an older one or one history has
// let go, pushes a new entry, the one after this, and it is given marks of its own. So is one whose
// marks are those of the entry the page is on, at its own address (the state copied whole).
/** The address of the entry the browser is on, as marks name it. */
const here = () => window.location.pathname + window.location.search;
/** The state's marks, when they are of the entry the browser is on: written for its address. */
const own = (state: unknown): { i: number | null; id: string | null; how: unknown } | null => {
  const s = state as { i?: unknown; id?: unknown; at?: unknown; how?: unknown } | null;
  if (s === null || typeof s !== "object" || s.at !== here()) return null;
  return { i: typeof s.i === "number" ? s.i : null, id: typeof s.id === "string" ? s.id : null, how: s.how };
};
const indexOf = (state: unknown): number | null => own(state)?.i ?? null;
const idOf = (state: unknown): string | null => own(state)?.id ?? null;
/** The entry the browser is on, as the Navigation API says it: its place and its key. Null without one. */
function browserEntry(): { index: number; key: string } | null {
  const e = (window as { navigation?: { currentEntry?: { index?: unknown; key?: unknown } | null } }).navigation?.currentEntry;
  return e && typeof e.index === "number" && e.index >= 0 && typeof e.key === "string" && e.key !== "" ? { index: e.index, key: `nav.${e.key}` } : null;
}
// Unique within this page, and apart from the entries an earlier load of it marked.
const LOAD = `${Date.now().toString(36)}${Math.random().toString(36).slice(2, 8)}`;
let made = 0;
const newId = () => `${LOAD}.${++made}`;

const loaded = browserEntry();
let index = loaded?.index ?? indexOf(window.history.state) ?? 0;
let id = loaded?.key ?? idOf(window.history.state) ?? newId();
// Each arrival at an entry, the load's included: what was found on one visit is not another's.
let visits = 1;
/** Writes the entry's marks into its state, when it does not say them. */
function mark() {
  const state = window.history.state as object | null;
  if (indexOf(state) !== index || idOf(state) !== id) window.history.replaceState({ ...state, i: index, id, at: here() }, "");
}
mark();
/** The entry a declined traversal is being taken back to: its own popstate is not a traversal. */
let undoing: { index: number; id: string } | null = null;

/** Where the page is going, while the guard is asked: a new entry, the same one, or one of history's. */
export interface Destination {
  /** The entry's identity: for a new entry, one of its own (the browser's key takes its place once it is pushed, where there is one). */
  id: string;
  /** Its place in the tab's history. */
  index: number;
  /** The place is written in the entry the page is on. */
  same: boolean;
}
let going: Destination | null = null;

/** The guard, asked of a place and the entry it would be in. */
function allowed(next: Place, to: Destination): boolean {
  if (!guard) return true;
  going = to;
  try {
    return guard(next);
  } finally {
    going = null;
  }
}

/** Writes the place to the address: a new entry for a new range, the same entry for anything else. */
export function setPlace(next: Place, how?: How) {
  const to: Destination = how ? { id: newId(), index: index + 1, same: false } : { id, index, same: true };
  if (!allowed(next, to)) return;
  const address = window.location.pathname + writePlace(next);
  // The entry left is marked before it is left.
  mark();
  if (how) {
    window.history.pushState({ how, i: to.index, id: to.id, at: address }, "", address);
    const pushed = browserEntry();
    index = pushed?.index ?? to.index;
    id = pushed?.key ?? to.id;
    visits++;
    mark();
  } else window.history.replaceState({ ...(window.history.state as object | null), i: index, id, at: address }, "", address);
  publish(next);
}

/** V kept through a change of range, unless it falls outside: then it is the range's end. */
function keepV(before: Time, after: Time): Time {
  if (after.following || before.following) return after;
  return { ...after, v: before.v >= after.from && before.v <= after.to ? before.v : after.to };
}

/** Whether two places are of one board, or both of Explore: V is kept between entries of these alone. */
function oneBoard(a: Place, b: Place): boolean {
  if (a.view !== "board" || b.view !== "board") return a.view !== "board" && b.view !== "board";
  return a.project === b.project && a.dash === b.dash && a.dashVersion === b.dashVersion && a.projectVersion === b.projectVersion;
}

// Back and forward: the range of that entry, with V kept as it is now on the same board. An
// entry of another board, or of another version of this one, is restored whole.
// A draft is left only when the user confirms: staying goes back the distance travelled, to the
// draft's own entry, and that return is not asked about. The browser says the place and key of the
// entry come to, where it has the Navigation API; otherwise the entry's own marks do. An entry
// whose marks cannot be its own was pushed by another hand than this page's after the page's own:
// it is the one after this, and is given its own marks now. Its marks cannot be its own when it
// has none, when they were written for another address, when they are those of the entry the page
// is on, when they name the page's own place in history with another identity (a traversal goes
// to another place), or a place past the end of history.
window.addEventListener("popstate", () => {
  const state = window.history.state as object | null;
  const entry = browserEntry();
  if (undoing !== null) {
    const was = undoing;
    undoing = null;
    if (entry ? entry.index === was.index : idOf(state) === was.id) {
      index = was.index;
      id = was.id;
      return;
    }
  }
  const [i, marked] = [indexOf(state), idOf(state)];
  const copied = marked === id || i === index || (i !== null && i >= window.history.length);
  const to = entry?.index ?? (copied ? null : i) ?? index + 1;
  const toId = entry?.key ?? (copied ? null : marked) ?? newId();
  const restored = readPlace(window.location.search);
  if (!allowed(restored, { id: toId, index: to, same: false })) {
    if (to !== index) {
      undoing = { index, id };
      window.history.go(index - to);
    }
    return;
  }
  index = to;
  id = toId;
  visits++;
  const time = oneBoard(place, restored) ? keepV(place.time, restored.time) : restored.time;
  const next = { ...restored, time };
  const address = window.location.pathname + (time !== restored.time ? writePlace(next) : window.location.search);
  if (time !== restored.time || indexOf(state) !== to || idOf(state) !== toId) window.history.replaceState({ ...state, i: to, id: toId, at: address }, "", address);
  publish(next);
});

/** Whether the entry the page is on was made by a zoom that `z` undoes by going back. */
function zoomedIn(): boolean {
  const how = own(window.history.state)?.how;
  return how === "pick" || how === "drag" || how === "keys";
}

/** What the page is showing: the range, V and K, once a following page knows the newest scan. */
export interface Frame {
  following: boolean;
  from: bigint;
  to: bigint;
  v: bigint;
  k: bigint;
  /** V's step: about a 240th of the range. */
  step: bigint;
  /** Asked again by a change the reader made, not by a refresh: a question of another of these is another question. */
  what: string;
  /** Changes at each refresh of a following page: the same question, asked again. */
  refresh: string;
}

export function frameOf(time: Time, newest: { at: bigint; k: bigint } | null): Frame | null {
  if (!newest) return null;
  if (time.following) {
    const to = newest.at;
    return { following: true, from: to - time.length, to, v: to, k: newest.k, step: stepOf(time.length), what: `following ${time.length}`, refresh: `${to} ${newest.k}` };
  }
  const { from, to, v } = time;
  const k = time.k < newest.k ? time.k : newest.k;
  return { following: false, from, to, v, k, step: stepOf(to - from), what: `frozen ${from} ${to} ${v} ${k}`, refresh: "" };
}

/**
 * Explore's frame: the place's time, of its scope, at the project version every question asks
 * with. `clock` is `/v1/now`'s answer for the scope (dash/clock.ts reads it so), null while it is
 * read: its V and K are a following page's range end and K, and its project's version is the one
 * shown. A held page of a project is of its `pv`, or of the version the clock says when it names
 * none. Null until it can be said. The scope and the version are part of `what` and `refresh`:
 * another is another question.
 */
export function exploreFrame(time: Time, scope: Scope, clock: { v: bigint; k: bigint; version: bigint | null } | null): (Frame & OfExplore) | null {
  const project = typeof scope === "string" ? null : scope;
  const projectVersion = project === null ? null : !time.following && project.version !== null ? project.version : (clock?.version ?? null);
  if (project !== null && projectVersion === null) return null;
  const frame = frameOf(time, clock === null ? null : { at: clock.v, k: clock.k });
  if (!frame) return null;
  const of = `${scopeKey(scope)} ${projectVersion ?? "-"}`;
  return { ...frame, scope, projectVersion, what: `${frame.what} ${of}`, refresh: frame.following ? `${frame.refresh} ${of}` : "" };
}

/** Held where the frame is: its range, V and K, unmoved. */
function frozen(frame: Frame, v = frame.v, k = frame.k): Time {
  return { following: false, from: frame.from, to: frame.to, v: v < frame.from ? frame.from : v > frame.to ? frame.to : v, k };
}

/** What a frame says of the board it is of, when it is a board's (clock.ts's BoardFrame). */
export interface OfBoard {
  slug: string;
  dashVersion: bigint;
  projectVersion: bigint;
}

/**
 * The board a held place names: when the frame it is held at is a board's, its dashboard's own
 * slug and both versions, so that a held address names its board whole.
 */
function boardOfFrame(frame: Frame): Partial<Place> {
  const of = frame as Frame & Partial<OfBoard>;
  // Explore's frame of a project: a held place names the project version it shows.
  const explore = frame as Frame & Partial<OfExplore>;
  if (explore.scope !== undefined) return typeof explore.scope !== "string" && typeof explore.projectVersion === "bigint" ? { projectVersion: explore.projectVersion } : {};
  return typeof of.slug === "string" && typeof of.dashVersion === "bigint" && typeof of.projectVersion === "bigint" ? { dash: of.slug, dashVersion: of.dashVersion, projectVersion: of.projectVersion } : {};
}

/** What a frame says of Explore's scope, when it is Explore's (scope.ts's ExploreFrame). */
interface OfExplore {
  scope: Scope;
  projectVersion: bigint | null;
}

/** The board the place names, once it is opened (dash/opening.ts says so): null while one opens. */
let opened: { project: string; slug: string } | null = null;

/** Says which board the place's opening is current for, or that none is (null). */
export function boardOpened(board: { project: string; slug: string } | null) {
  opened = board;
}

/** The place in the tab's history of the entry the page is on: a new entry, or the same, as this page made it. */
export function entryIndex(): number {
  return index;
}

/** The identity of the entry the page is on: no other entry has it, one made later at the same place included. */
export function entryId(): string {
  return id;
}

/** This visit to the entry the page is on: each arrival at an entry, Back to it included, is another visit. */
export function entryVisit(): string {
  return `${id}#${visits}`;
}

/**
 * Where the page would go, while the guard (guardLeaving) is asked: the entry's identity and
 * place, and whether it is the entry the page is on. Null when no guard is being asked.
 */
export function destination(): Destination | null {
  return going;
}

/**
 * Whether a frame is of a board other than the one the place now names: its project, its
 * dashboard or a version differs. A chart kept on screen from that board, while the place's own
 * opens, changes nothing: its frame and the place would make a link of two boards.
 */
function another(frame: Frame): boolean {
  // Explore's frame of another scope, or of another version of the place's project, is kept on
  // screen only while the place's own is read: it changes nothing.
  const explore = frame as Frame & Partial<OfExplore>;
  if (explore.scope !== undefined) {
    if (place.view === "board" || scopeKey(explore.scope) !== scopeKey(scopeOf(place))) return true;
    return place.projectVersion !== null && explore.projectVersion !== place.projectVersion;
  }
  const of = frame as Frame & Partial<OfBoard> & { project?: string };
  if (typeof of.slug !== "string") return false;
  if (place.view !== "board" || (typeof of.project === "string" && of.project !== place.project)) return true;
  if (place.dash !== null && place.dash !== of.slug) return true;
  // Until the board the place names is opened, no board is: a place that names the landing does
  // not say its slug, and the board kept from before may be any of the project's.
  if (opened === null || opened.slug !== of.slug || (typeof of.project === "string" && opened.project !== of.project)) return true;
  return (place.dashVersion !== null && place.dashVersion !== of.dashVersion) || (place.projectVersion !== null && place.projectVersion !== of.projectVersion);
}

/** What a panel drew, as its snapshot says it (dash/registry.ts's Snapshot): its board, its revision ("v5", "v5+3@12": draft.ts's revisionOf), its project version, the variables' values it was asked with, and its time. */
export interface Drawn {
  project: { name: string };
  slug: string;
  revision: string;
  projectVersion: bigint;
  values: Readonly<Record<string, string>>;
  from: bigint;
  to: bigint;
  v: bigint;
  k: bigint;
  step: bigint;
}

/** Whether two sets of variables' values are one: each name with the same value. */
function sameValues(a: Readonly<Record<string, string>>, b: Readonly<Record<string, string>>): boolean {
  const names = Object.keys(a);
  return names.length === Object.keys(b).length && names.every((n) => Object.prototype.hasOwnProperty.call(b, n) && a[n] === b[n]);
}

/**
 * The frame an action on a drawing is of (a click that sets V, a range dragged out): the board,
 * the versions and the time it drew, never those of a board read since while it is kept on
 * screen. A frame so made is of another board than the place's (`another`) when what it drew is,
 * and then changes nothing. Null for a revision that names no version, and for a drawing asked
 * with other values of the variables than the frame's, the board's now: a point of the series it
 * drew is not a point of the series the board asks for, and the place it would hold names those.
 */
export function drawnFrame(frame: Frame, drawn: Drawn): Frame | null {
  const base = /^v(\d+)(\+\d+@\d+)?$/.exec(drawn.revision);
  if (base === null) return null;
  const values = (frame as Frame & { values?: Readonly<Record<string, string>> }).values;
  if (values !== undefined && !sameValues(values, drawn.values)) return null;
  const of: OfBoard & { project: string } = { project: drawn.project.name, slug: drawn.slug, dashVersion: BigInt(base[1]), projectVersion: drawn.projectVersion };
  return { ...frame, ...of, from: drawn.from, to: drawn.to, v: drawn.v, k: drawn.k, step: drawn.step };
}

export function pickRange(length: bigint) {
  setPlace({ ...place, dashVersion: null, projectVersion: null, bare: false, time: { following: true, length } }, "pick");
}

/** A range dragged out or zoomed into: frozen, by the K it was chosen at, at most 24 hours. */
export function zoomTo(frame: Frame, from: bigint, to: bigint, how: How) {
  if (another(frame)) return;
  if (to < from) [from, to] = [to, from];
  if (to - from < NS) return;
  if (to - from > MAX_RANGE) from = to - MAX_RANGE;
  const v = frame.v >= from && frame.v <= to ? frame.v : to;
  setPlace({ ...place, ...boardOfFrame(frame), bare: false, time: { following: false, from, to, v, k: frame.k } }, how);
}

/** Half the range, around V, inside the range it was. */
export function zoomIn(frame: Frame) {
  const half = (frame.to - frame.from) / 2n;
  if (half < MINUTE) return;
  let from = frame.v - half / 2n;
  if (from < frame.from) from = frame.from;
  if (from + half > frame.to) from = frame.to - half;
  zoomTo(frame, from, from + half, "keys");
}

/** `z`: back to the range before a zoom; with none to undo, twice the range, at most 24 hours. */
export function zoomOut(frame: Frame) {
  if (another(frame)) return;
  if (zoomedIn()) {
    window.history.back();
    return;
  }
  if (place.time.following) {
    const length = place.time.length * 2n;
    setPlace({ ...place, bare: false, time: { following: true, length: length > MAX_RANGE ? MAX_RANGE : length } }, "z");
    return;
  }
  const length = (frame.to - frame.from) * 2n > MAX_RANGE ? MAX_RANGE : (frame.to - frame.from) * 2n;
  const middle = frame.from + (frame.to - frame.from) / 2n;
  const from = middle - length / 2n;
  setPlace({ ...place, ...boardOfFrame(frame), bare: false, time: { following: false, from, to: from + length, v: frame.v, k: frame.k } }, "z");
}

/** V at a time: the page is held where it is, and its range does not move. */
export function moveV(frame: Frame, v: bigint) {
  if (another(frame)) return;
  setPlace({ ...place, ...boardOfFrame(frame), bare: false, time: frozen(frame, v) });
}

export function stepV(frame: Frame, steps: number) {
  moveV(frame, frame.v + BigInt(steps) * frame.step);
}

/** A place in the log: the page is held, its range and V unmoved. */
export function setK(frame: Frame, k: bigint) {
  if (another(frame)) return;
  setPlace({ ...place, ...boardOfFrame(frame), bare: false, time: frozen(frame, frame.v, k) });
}

export function pause(frame: Frame) {
  if (another(frame)) return;
  setPlace({ ...place, ...boardOfFrame(frame), bare: false, time: frozen(frame) });
}

/** Following again, the length it had: a new range, so Back returns to the held one. */
export function follow() {
  if (place.time.following) return;
  const length = place.time.to - place.time.from;
  // A following page shows the current versions: the held ones are dropped.
  setPlace({ ...place, dashVersion: null, projectVersion: null, bare: false, time: { following: true, length: length - (length % NS) || NS } }, "pick");
}

/**
 * Another view: what the one before had chosen and open is its own, and is not carried. Its
 * scope is: the project, at the version a held page shows, or what no project claims, and the
 * part between Logs and Traces. Leaving a board for Explore is a new entry, so that Back returns
 * to the board, and Explore is of the board's project; between Explore's views the entry is
 * replaced, as before.
 */
export function setView(view: Exclude<View, "board">) {
  const leaving = place.view === "board";
  const time: Time = leaving && place.bare ? { following: true, length: DEFAULT_RANGE } : place.time;
  const projectVersion = time.following || place.project === null ? null : place.projectVersion;
  setPlace({ ...place, view, time, bare: false, dash: null, dashVersion: null, projectVersion, unclaimed: !leaving && place.unclaimed, part: readsParts(view) ? place.part : null, values: {}, anys: [], preset: "", order: "", open: "" }, leaving ? "open" : undefined);
}

/**
 * The place Explore's scope changes to: the same view and time, of another project (`project`),
 * of everything (null), or of what no project claims (null and `unclaimed`). A held page is of
 * the project's version its clock says then (settleExplore). What was open, a part and a workload,
 * is of the scope before, and is not carried.
 */
function scoped(project: string | null, unclaimed: boolean): Place {
  return { ...place, project, unclaimed: project === null && unclaimed, projectVersion: null, part: null, selected: null, open: "" };
}

/** Another scope for Explore: a new entry, so that Back returns to the scope before. */
export function setScope(project: string | null, unclaimed: boolean) {
  if (place.view === "board") return;
  setPlace(scoped(project, unclaimed), "open");
}

/** The address Explore's view has in another scope: a link to it, in this tab or another. */
export function scopeAddress(project: string | null, unclaimed: boolean): string {
  return writePlace(scoped(project, unclaimed));
}

/** Keep held links on the published K and project version this opening resolved. */
export function settleExplore(asked: Place, frame: Frame & OfExplore) {
  if (place !== asked || place.view === "board" || place.time.following) return;
  if (place.time.k === frame.k && place.projectVersion === frame.projectVersion) return;
  setPlace({ ...place, projectVersion: frame.projectVersion, time: { ...place.time, k: frame.k } });
}

/** One of the project's parts for Logs and Traces to read alone, or the whole project (null): the same entry. */
export function setPart(part: string | null) {
  if (place.project === null || !readsParts(place.view)) return;
  setPlace({ ...place, part });
}

/** What a link into Explore carries: its scope and time, and what was clicked. */
export interface ExploreLink {
  /** The project shown: null for everything, or what no project claims with `unclaimed`. */
  project: string | null;
  unclaimed?: boolean;
  /** The project's version, written only when `time` is held. */
  projectVersion?: bigint | null;
  /** A part, for Logs and Traces. */
  part?: string | null;
  /** A workload's page (`sel`). */
  sel?: WorkloadKey | null;
  /** What the view opens: a trace in Traces, a line's request in Logs. */
  open?: string;
  /** The text Logs searches, and the conditions Logs and Traces read by (a logs panel's query's). */
  text?: string;
  where?: string[];
  or?: string[];
  /** Held: its range, V and K. Following: the range's length. */
  time: Time;
}

/** Explore's place a link opens: nothing of a board's (its slug, its variables) and nothing of a view before. */
function explorePlace(view: Exclude<View, "board">, link: ExploreLink): Place {
  return {
    ...boardPlace(link.project, null),
    view,
    time: link.time,
    bare: false,
    dashVersion: null,
    projectVersion: link.time.following || link.project === null ? null : (link.projectVersion ?? null),
    unclaimed: link.project === null && link.unclaimed === true,
    part: link.project !== null && readsParts(view) ? (link.part ?? null) : null,
    selected: link.sel ?? null,
    filters: { where: link.where ?? [], or: link.or ?? [], text: link.text ?? "" },
    open: link.open ?? "",
  };
}

/** The address of a link into Explore. */
export function exploreAddress(view: Exclude<View, "board">, link: ExploreLink): string {
  return writePlace(explorePlace(view, link));
}

/** Follows a link into Explore in this tab: a new entry, so that Back returns to where it was. Leaving a draft requires confirmation. */
export function openExplore(view: Exclude<View, "board">, link: ExploreLink) {
  setPlace(explorePlace(view, link), "open");
}

/**
 * A link into Explore from what a board drew: the board's project, and on a held board the
 * range, V and K it drew and its project version; on a following board the range's length. What
 * was clicked is `more`. It never carries the dashboard's slug or variables.
 */
export function boardLink(drawn: { project: { name: string }; projectVersion: bigint; from: bigint; to: bigint; v: bigint; k: bigint }, more: Pick<ExploreLink, "part" | "sel" | "open" | "text" | "where" | "or"> = {}): ExploreLink {
  const time: Time = place.time.following ? { following: true, length: drawn.to - drawn.from } : { following: false, from: drawn.from, to: drawn.to, v: drawn.v, k: drawn.k };
  return { ...more, project: drawn.project.name, projectVersion: time.following ? null : drawn.projectVersion, time };
}

/** The time a link from the page as it is carries: a bare board's is the default hour. */
export function linkTime(drawn?: Frame): Time {
  const time = place.bare ? { following: true as const, length: DEFAULT_RANGE } : place.time;
  if (!drawn) return time;
  return time.following ? { following: true, length: drawn.to - drawn.from } : frozen(drawn);
}

let kept = true;

/** Whether the server said it keeps no project, when the page asked for the first. */
export function nothingKept(): boolean {
  return !kept;
}

/** Explore, opened because the server keeps no project for a board to show: the same entry. */
export function leaveForExplore(view: Exclude<View, "board">) {
  kept = false;
  setPlace({ ...place, view, time: place.bare ? { following: true, length: DEFAULT_RANGE } : place.time, bare: false, project: null, unclaimed: false, part: null, dash: null, dashVersion: null, projectVersion: null, values: {}, anys: [] });
}

/** What a board's place is, beside its time: the rest of the place is Explore's, and is not carried. */
function boardPlace(project: string | null, dash: string | null): Omit<Place, "time" | "bare" | "dashVersion" | "projectVersion"> {
  return { view: "board", project, unclaimed: false, part: null, dash, values: {}, anys: [], selected: null, filters: { where: [], or: [], text: "" }, lookbackS: DEFAULT_LOOKBACK_S, nodeAgents: true, preset: "", order: "", open: "" };
}

/**
 * A project's dashboard, following: a new entry. With no dashboard named, its landing. Its range
 * is the dashboard's own, which the board writes once it has read it.
 */
export function openBoard(project: string | null, dash: string | null) {
  setPlace({ ...boardPlace(project, dash), dashVersion: null, projectVersion: null, bare: true, time: { following: true, length: DEFAULT_RANGE } }, "open");
}

/** One version of a dashboard, held at the frame shown: a new entry. `frame` is the board's (clock.ts). */
export function openVersion(slug: string, dashVersion: bigint, frame: Frame & OfBoard & { project: string; values: Readonly<Record<string, string>>; anys: readonly string[] }) {
  setPlace({ ...boardPlace(frame.project, slug), values: frame.values, anys: frame.anys, dashVersion, projectVersion: frame.projectVersion, bare: false, time: frozen(frame) }, "open");
}

/**
 * A variable's choice: one value, any, or its dashboard's own default again (null). The same
 * entry. Any is written only where it is a choice against a default: the board says which.
 */
export function setValue(name: string, choice: { value: string } | "any" | null) {
  const values = Object.fromEntries(Object.entries(place.values).filter(([n]) => n !== name));
  const anys = place.anys.filter((n) => n !== name);
  if (choice === "any") anys.push(name);
  else if (choice !== null) Object.defineProperty(values, name, { value: choice.value, enumerable: true, writable: true, configurable: true });
  setPlace({ ...place, values, anys });
}

/**
 * The board's address rewritten to what the board shows, in the same entry: the project and the
 * range of a bare address, and the slug, the versions and the K of a held one.
 */
export function settleBoard(resolved: Partial<Place>) {
  setPlace({ ...place, ...resolved });
}

/** The address of a project's dashboard, following, for a link to it. */
export function boardAddress(project: string | null, dash: string | null): string {
  return writePlace({ ...boardPlace(project, dash), dashVersion: null, projectVersion: null, bare: true, time: { following: true, length: DEFAULT_RANGE } });
}

/** A view's own choices, and filters with them when given. */
export function setChoice(choice: Partial<Pick<Place, "preset" | "order" | "open">>, filters?: Filters) {
  setPlace({ ...place, ...choice, filters: filters ?? place.filters });
}

export function select(selected: WorkloadKey | null, view?: Exclude<View, "board">) {
  setPlace({ ...place, selected, view: view ?? place.view });
}

export function setFilters(filters: Filters) {
  setPlace({ ...place, filters });
}

export function setMapOptions(lookbackS: number, nodeAgents: boolean) {
  setPlace({ ...place, lookbackS, nodeAgents });
}

/** The address of a view, the rest of the place kept, its scope among it: a link opens it, in this tab or another. */
export function viewAddress(view: Exclude<View, "board">): string {
  return writePlace({ ...place, view, bare: false, part: readsParts(view) ? place.part : null, preset: "", order: "", open: "" });
}
