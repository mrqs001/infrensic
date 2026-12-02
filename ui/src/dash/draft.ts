// The draft: one, shared by the grid, the side editor and the JSON pane.
//
// - It knows what it was made from: its dashboard, its base version and that version's text, and
//   the project version it is checked against. None of these changes while it lives, except by a
//   save.
// - Each edit raises its revision. A grid or side-editor edit sets one value of its tree, and
//   every other value stays as it was written; its text is the tree written with two spaces and
//   a newline. A JSON edit is its text, as typed, byte for byte.
// - The newest check that landed, and the revision it was of; and the preview, the last revision
//   that checked, which is what the grid draws.
// - Saving sends one revision with `If-Match` its base. An edit made while the save flies
//   survives it: the draft goes on, made from the version the save made.
// - Each draft, and each save of it, is one of its own (`id`, `sending.id`): a check or a save
//   that lands after its draft ended, or of another draft of the same dashboard, base and
//   revision, is never taken by the draft the page has now.
//
// This module holds no browser code beyond the page's transport, which a test in Node can import too.

import { cancelled, refusal, send, type Sent } from "../api";
import { big } from "../numbers";
import { boardOf, type Dashboard, type Grid, type Panel, type Problem } from "./document";
import { parseTree, sameTree, setAt, viewOf, writeTree, type Tree } from "./lossless";
import { SCHEMAS } from "./schemas.gen";

export interface Draft {
  /** This draft among every draft the page has made: none other has it. */
  id: number;
  /** The project it is of, at `projectVersion`, the version it is checked against. */
  project: string;
  slug: string;
  base: bigint;
  baseText: string;
  projectVersion: bigint;
  rev: number;
  text: string;
  tree: Tree | null;
  by: "grid" | "json";
  checked: { rev: number; problems: Problem[] } | null;
  preview: { rev: number; doc: Dashboard } | null;
  /** The save in flight: its own id, the revision and text it sends, and the base it names. */
  sending: { id: number; rev: number; text: string; base: bigint } | null;
  /**
   * The problems the server gave when it refused a save of a revision (a 422): its own check of
   * the project as it is now, apart from `checked`, which is of `projectVersion`. `against` is the
   * newest version of the project the page knew of when it was refused (the server's answer does
   * not name the one it checked against, which is that one or a later one); null when it knew none.
   */
  refused: { rev: number; problems: Problem[]; against: bigint | null } | null;
}

/** What a check was of: one draft, of one project at one version, at one revision. */
export interface Checked {
  id: number;
  project: string;
  projectVersion: bigint;
  rev: number;
}

/** What a check of the draft's newest revision is of. */
export const checkedOf = (draft: Draft): Checked => ({ id: draft.id, project: draft.project, projectVersion: draft.projectVersion, rev: draft.rev });

export type DraftStep =
  | { do: "set"; pointer: string; value: Tree | number | undefined }
  | { do: "type"; text: string }
  | { do: "checked"; of: Checked; problems: Problem[] }
  | { do: "sending"; over?: bigint }
  | { do: "saved"; save: number; version: bigint }
  | { do: "unsent"; save: number; problems?: Problem[]; against?: bigint | null };

/** Each draft's id, and each save's: one counter, so that none is given twice while the page lives. */
let made = 0;
const fresh = () => ++made;

const treeOf = (text: string): Tree | null => {
  const parsed = parseTree(text);
  return "tree" in parsed ? parsed.tree : null;
};

/** The dashboard a tree is, when it is one a board can be drawn from. */
function docOf(tree: Tree | null): Dashboard | null {
  if (tree === null) return null;
  const read = boardOf(viewOf(tree));
  return read.is === "v1" ? read.doc : null;
}

/**
 * The name of a revision of a draft (its preview's by default), as a snapshot is of it: the stored
 * version's, "v5", at revision 0, which is that version's text; else "v5+3@12", the draft's own
 * id in it, so that no two drafts ever name a revision alike.
 */
export const revisionOf = (draft: Draft, rev = draft.preview?.rev ?? 0): string => (rev === 0 ? `v${draft.base}` : `v${draft.base}+${rev}@${draft.id}`);

/** A draft of a version, as it was read: revision 0, its text the base's, its preview the base. */
export function draftOf(slug: string, base: bigint, baseText: string, projectVersion: bigint, project = ""): Draft {
  const tree = treeOf(baseText);
  const doc = docOf(tree);
  return { id: fresh(), project, slug, base, baseText, projectVersion, rev: 0, text: baseText, tree, by: "grid", checked: null, preview: doc === null ? null : { rev: 0, doc }, sending: null, refused: null };
}

/**
 * The draft after one step; null when a save of its newest revision has ended it.
 * - `set` and `type` raise the revision;
 * - `checked` is taken only when it is of this draft, its project and project version, and its
 *   newest revision, and moves the preview when it found no problem;
 * - `sending` begins a save of the newest revision, with an id of its own, naming the draft's
 *   base, or `over`, the version a "Save mine over it" names: on that save alone, as the base
 *   moves only when a save is stored;
 * - `saved` of the save in flight: of the newest revision, it ends the draft; of an older one, it
 *   makes the version saved the draft's base, and the text sent its base's text, and keeps the
 *   later edits. A save that is not the one in flight is not taken;
 * - `unsent` ends the save in flight with no version: the draft is as it was before it, its base
 *   too. With the server's problems, a 422, they are kept as the save's refusal of its revision,
 *   against the project version given, and the draft's own check is left as it was.
 */
export function step(draft: Draft, s: DraftStep): Draft | null {
  switch (s.do) {
    case "set": {
      if (draft.tree === null) return draft;
      const tree = setAt(draft.tree, s.pointer, s.value);
      return { ...draft, rev: draft.rev + 1, tree, text: writeTree(tree), by: "grid" };
    }
    case "type":
      return { ...draft, rev: draft.rev + 1, text: s.text, tree: treeOf(s.text), by: "json" };
    case "checked": {
      const of = s.of;
      if (of.id !== draft.id || of.project !== draft.project || of.projectVersion !== draft.projectVersion || of.rev !== draft.rev) return draft;
      const doc = s.problems.length === 0 ? docOf(draft.tree) : null;
      return { ...draft, checked: { rev: of.rev, problems: s.problems }, preview: doc === null ? draft.preview : { rev: of.rev, doc } };
    }
    case "sending":
      return { ...draft, sending: { id: fresh(), rev: draft.rev, text: draft.text, base: s.over ?? draft.base } };
    case "saved":
      if (draft.sending === null || draft.sending.id !== s.save) return draft;
      if (draft.sending.rev === draft.rev) return null;
      return { ...draft, base: s.version, baseText: draft.sending.text, sending: null };
    case "unsent":
      if (draft.sending === null || draft.sending.id !== s.save) return draft;
      return { ...draft, sending: null, refused: s.problems ? { rev: draft.sending.rev, problems: s.problems, against: s.against ?? null } : draft.refused };
  }
}

const baseTrees = new Map<string, Tree | null>();
function baseTree(text: string): Tree | null {
  if (!baseTrees.has(text)) {
    if (baseTrees.size > 8) baseTrees.clear();
    baseTrees.set(text, treeOf(text));
  }
  return baseTrees.get(text)!;
}

/**
 * Whether there is anything to save: a draft last changed in the JSON pane, when its text
 * differs from the base's by a byte; a draft last changed on the grid, when its tree differs from
 * the base's by a value. While a save flies, the text it sends is what the server will hold: the
 * draft is held to that text, so that a change back to the base is a change too.
 */
export function dirty(draft: Draft): boolean {
  const against = draft.sending?.text ?? draft.baseText;
  if (draft.by === "json" || draft.tree === null) return draft.text !== against;
  const base = baseTree(against);
  return base === null || !sameTree(draft.tree, base);
}

/**
 * Whether leaving the draft would lose something: a change not saved, or bytes sent and not yet
 * acknowledged, though the text is the one sent. Until the server says they are stored, a 412 or
 * a 503 may yet hand them back to the draft. What the page's leave and unload guards ask by.
 */
export const atRisk = (draft: Draft): boolean => draft.sending !== null || dirty(draft);

/**
 * What a save came to. `unknown`: no HTTP answer came, so whether the server stored what was sent
 * is not known (readBack settles it).
 */
export type Saved = { stored: bigint; rev: number } | { unchanged: bigint } | { stale: bigint } | { problems: Problem[] } | { refused: string; status: number; unknown?: true };

const path = (...parts: string[]) => `/v1/projects/${parts.map(encodeURIComponent).join("/")}`;

const problemsOf = (sent: Sent): Problem[] => {
  const given = (sent.body as { problems?: unknown } | null)?.problems;
  return Array.isArray(given) ? given.filter((p): p is Problem => typeof p?.at === "string" && typeof p?.why === "string") : [];
};

/** Sends the draft's revision being sent (`draft.sending`), with `If-Match` the base it names. */
export async function save(project: string, draft: Draft, note: string): Promise<Saved> {
  const sending = draft.sending ?? { rev: draft.rev, text: draft.text, base: draft.base };
  let sent: Sent;
  try {
    sent = await send("PUT", path(project, "dashboards", draft.slug), note === "" ? {} : { note }, { body: sending.text, ifMatch: sending.base });
  } catch (e) {
    if (cancelled(e)) throw e;
    return { refused: "The server could not be reached.", status: 0, unknown: true };
  }
  const body = sent.body as { version?: number | bigint; unchanged?: boolean; current?: number | bigint } | null;
  if (sent.status >= 200 && sent.status <= 299 && body && body.version !== undefined) {
    return body.unchanged === true ? { unchanged: big(body.version) } : { stored: big(body.version), rev: sending.rev };
  }
  if (sent.status === 412 && body && body.current !== undefined) return { stale: big(body.current) };
  if (sent.status === 422) return { problems: problemsOf(sent) };
  return { refused: refusal(sent), status: sent.status };
}

/**
 * What a save whose answer never came (`unknown`) came to, read from the stored head: the text
 * sent, stored as the head, is that save stored; a head still at the version it was sent over is
 * the save not stored; another head is another's version, as a 412 says it. Null when the head
 * could not be read either: the outcome is still not known.
 */
export async function readBack(project: string, draft: Draft): Promise<Saved | null> {
  const sending = draft.sending;
  if (sending === null) return null;
  let sent: Sent;
  try {
    sent = await send("GET", path(project, "dashboards", draft.slug), {});
  } catch (e) {
    if (cancelled(e)) throw e;
    return null;
  }
  if (sent.status === 404) return { refused: refusal(sent), status: 404 };
  if (sent.status !== 200 || sent.etag === null) return null;
  if (sent.text === sending.text) return sent.etag === sending.base ? { unchanged: sent.etag } : { stored: sent.etag, rev: sending.rev };
  if (sent.etag === sending.base) return { refused: "The server did not answer this save, and it has not stored it: your changes are kept here.", status: 0 };
  return { stale: sent.etag };
}

/** What a change of the server's came to, read as a save's: its version, a newer head, its problems, or the server's words. */
function savedOf(sent: Sent): Saved {
  const body = sent.body as { version?: number | bigint; unchanged?: boolean; current?: number | bigint } | null;
  if (sent.status >= 200 && sent.status <= 299 && body && body.version !== undefined) return body.unchanged === true ? { unchanged: big(body.version) } : { stored: big(body.version), rev: 0 };
  if (sent.status === 412 && body && body.current !== undefined) return { stale: big(body.current) };
  if (sent.status === 422) return { problems: problemsOf(sent) };
  return { refused: refusal(sent), status: sent.status };
}

async function sent(how: () => Promise<Sent>): Promise<Sent | { refused: string; status: number }> {
  try {
    return await how();
  } catch (e) {
    if (cancelled(e)) throw e;
    return { refused: "The server could not be reached.", status: 0 };
  }
}

/** Restores a version as a new one, with `If-Match` the head the history showed. */
export async function restore(project: string, slug: string, version: bigint, head: bigint): Promise<Saved> {
  const s = await sent(() => send("POST", path(project, "dashboards", slug, "versions", String(version), "restore"), {}, { ifMatch: head }));
  return "refused" in s ? s : savedOf(s);
}

/** Makes an empty dashboard of a title at a slug, only where there is none: `If-None-Match: *`. */
export async function makeDashboard(project: string, title: string, slug: string): Promise<{ made: string } | { taken: string } | { refused: string; status: number }> {
  const text = `${JSON.stringify({ schema: "infrensic.dashboard/1", title, project, time: { default: "1h" }, panels: [] }, null, 2)}\n`;
  const s = await sent(() => send("PUT", path(project, "dashboards", slug), {}, { body: text, ifNoneMatch: "*" }));
  if ("refused" in s) return s;
  if (s.status === 201 || s.status === 200) return { made: slug };
  if (s.status === 412) return { taken: slug };
  return { refused: refusal(s), status: s.status };
}

/** Removes a dashboard, with `If-Match` its head: the removal is a version of its own. */
export async function removeDashboard(project: string, slug: string, head: bigint): Promise<Saved> {
  const s = await sent(() => send("DELETE", path(project, "dashboards", slug), {}, { ifMatch: head }));
  return "refused" in s ? s : savedOf(s);
}

/** A dashboard's slug from its title: lower case, each run of other characters a `-`, at most 63, as the schema's names are. */
export function slugOf(title: string): string {
  const slug = title.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+/, "");
  return slug.slice(0, 63).replace(/-+$/, "");
}

/** Who saved one version of a dashboard, when, with what note, and whether it was a removal: the first row of the history before the next. */
export async function versionMeta(project: string, slug: string, version: bigint): Promise<{ author: string; note: string; at_ns: bigint; removed: boolean } | null> {
  let sent: Sent;
  try {
    sent = await send("GET", path(project, "dashboards", slug, "versions"), { before: version + 1n, limit: 1 });
  } catch {
    return null;
  }
  const row = (sent.body as { versions?: { version: number | bigint; author: string; note: string; at_ns: number | bigint; removed: boolean }[] } | null)?.versions?.[0];
  if (sent.status !== 200 || !row || big(row.version) !== version) return null;
  return { author: row.author, note: row.note, at_ns: big(row.at_ns), removed: row.removed };
}

const COLUMNS = 24;

const overlaps = (a: Grid, b: Grid) => a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;

/** The last row a panel may begin on: the schema's most for `grid.y`. */
export const LAST_ROW = (SCHEMAS["infrensic.dashboard/1"].defs.grid as { properties: { y: { maximum: number } } }).properties.y.maximum;

/**
 * The first free place of a size on the grid, row by row from the top, then column by column,
 * beginning on a row the schema allows; null when there is none, as on a grid full to its last
 * row or one whose panels are not yet checked (a height of a trillion rows). The first free place
 * begins at row 0 or where a panel ends, and at column 0 or where a panel ends: only those are
 * tried, so that a panel's size never sets how long this takes.
 */
export function freePlace(panels: Panel[], w: number, h: number): Grid | null {
  const width = Math.min(Math.max(1, w), COLUMNS);
  const ends = (of: (g: Grid) => number, most: number) => [...new Set([0, ...panels.map((p) => of(p.grid))])].filter((n) => Number.isInteger(n) && n >= 0 && n <= most).sort((a, b) => a - b);
  const columns = ends((g) => g.x + g.w, COLUMNS - width);
  for (const y of ends((g) => g.y + g.h, LAST_ROW)) {
    for (const x of columns) {
      const place = { x, y, w: width, h };
      if (!panels.some((p) => overlaps(place, p.grid))) return place;
    }
  }
  return null;
}

/** A panel's id: the type's name, or its name and the first free number from 2: "stat", "stat-2". */
export function freeId(panels: Panel[], type: string): string {
  const taken = new Set(panels.map((p) => p.id));
  if (!taken.has(type)) return type;
  for (let n = 2; ; n++) if (!taken.has(`${type}-${n}`)) return `${type}-${n}`;
}
