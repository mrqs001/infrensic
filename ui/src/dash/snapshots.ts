// The board's asking, within its bounds, and a panel's snapshot.
//
// A panel wants one snapshot: its dashboard, the revision, the project's version, the variables,
// the panel as that revision has it, its requests as sent, the range, V and K. A renderer is
// given a complete snapshot, one whose every request has its answer, and nothing else. Until the
// wanted one is complete, the panel's last complete one stays, whole, dimmed, with what it is of.
//
// The board asks through one Asker:
// - one URL wanted by several panels is asked once, and is cancelled only when no panel wants it;
// - panels ask in grid order, top row first;
// - at most 6 questions are in flight, and at most 256 wait, those in flight among them: a
//   question that finds no room is not asked, and its panel says so;
// - only what panels want now waits: a refresh's new questions replace the old ones, which are
//   dropped from the queue, and cancelled in flight;
// - every question that comes to an end is told to every panel that waits on it, no room included;
// - at most 256 answers are kept, and 64 MiB of their text, those panels show and want among
//   them. To keep one more, the one shown longest ago goes first, never one a panel on screen is
//   drawn from or still waits for; an answer that cannot fit beside those is not kept, and its
//   panel says so. A refusal is kept as an answer is, by the bytes of its words;
// - a busy server, one that cannot be reached, and an answer with no room are not kept once no
//   panel wants them: a panel that wants the question again asks it again, once;
// - a question the server answers 401 stops the board: its work is cancelled, and it says the
//   token's words;
// - leaving the board lets every answer go.
//
// Every answer is verified before it is kept as one: its K, its project's version,
// and its range or its V are those it was asked with. One that differs is said, not shown.

import { createContext, useContext, useEffect, useId, useReducer, useRef } from "react";
import { ask, cancelled, refusal, type Sent } from "../api";
import { notAnswered, type ExploreFrame, type Said } from "../scope";
import type { Project } from "../types";
import type { BoardFrame } from "./clock";
import type { Panel, Problem, Query } from "./document";
import { at, text, u64 } from "./figures";
import { NO_TOKEN, UNREACHABLE } from "./opening";
import { MAP } from "./readings";
import type { Answered, PanelType, Request, Snapshot, Wanted } from "./registry";
import { bindingOf, filled, requestOf } from "./request";

export const BOUNDS = { inFlight: 12, waiting: 256, kept: 256, keptBytes: 64 * 1024 * 1024 } as const;
export const NO_ROOM = "This dashboard asks more than 256 questions at once: this one was not asked.";
export const NO_ROOM_KEPT = "The board keeps at most 256 answers, 64 MiB in all, and those it shows leave no room for this one: it is not shown.";

/** What a question came to, kept by its URL. */
export type Landed = { json: unknown } | { refused: string; status: number | null };

interface Entry {
  url: string;
  state: "queued" | "flying" | "done" | "noroom";
  landed: Landed | null;
  /** The answer's text, in UTF-8 bytes. */
  bytes: number;
  /** The grid order of the first panel that wanted it, and when it was admitted: the queue's order. */
  order: number;
  seq: number;
  /** When a shown snapshot last drew from it, or when it landed: the one shown longest ago goes first. */
  shown: number;
  controller: AbortController | null;
  /** What it came to may be otherwise if asked again: a busy server, no answer, or no room to keep it. */
  transient: boolean;
}

interface Want {
  urls: string[];
  order: number;
  heard: () => void;
}

const utf8 = new TextEncoder();
const fmt = (n: bigint) => n.toLocaleString("en-US");

/**
 * An answer as it may be shown: refused, in the server's words or plain ones, when its status
 * says so, when it is no JSON, or when it is not of the K, project, range and V it was asked
 * with. Each of those the request sends, the answer must say: every data route says the K it
 * answered at, the range it was asked (none for a trace, the map or the clock), the project and
 * version it read when it was asked one (never host metrics), and V as `at` for the map and as
 * `members_at` for a workload. One that does not say it is not shown either.
 */
export function verified(url: string, sent: Sent, frame?: ExploreFrame): Landed {
  if (sent.status === 401) return { refused: NO_TOKEN, status: 401 };
  if (sent.status === 503) return { refused: `The server is busy: ${refusal(sent)}`, status: 503 };
  if (sent.status < 200 || sent.status > 299) return { refused: refusal(sent), status: sent.status };
  const body = sent.body;
  if (typeof body !== "object" || body === null) return { refused: "The server's answer could not be read.", status: null };
  const asked = new URL(url, "http://page.invalid").searchParams;
  const want = (name: string) => (asked.get(name) !== null && /^\d{1,20}$/.test(asked.get(name)!) ? BigInt(asked.get(name)!) : null);
  const unsaid = (what: string): Landed => ({ refused: `This answer does not say which ${what} it is of, so it is not shown.`, status: null });
  const k = want("k");
  if (k !== null) {
    const given = u64(at(body, "k"));
    if (given === null) return unsaid("K");
    if (given !== k) return { refused: `This answer is of K ${fmt(given)}, not the page's K ${fmt(k)}, so it is not shown.`, status: null };
  }
  if (frame && asked.get("unclaimed") === "yes") {
    const why = notAnswered(body as Said, frame);
    if (why) return { refused: why, status: null };
  }
  const project = asked.get("project");
  if (project !== null) {
    const [name, given] = [text(at(body, "project", "name")), u64(at(body, "project", "version"))];
    if (name === null || given === null) return unsaid("project");
    if (name !== project) return { refused: `This answer is of the project ${name}, not the page's project ${project}, so it is not shown.`, status: null };
    const version = want("project_version");
    if (version !== null && given !== version) return { refused: `This answer is of version ${fmt(given)} of the project, not the page's version ${fmt(version)}, so it is not shown.`, status: null };
  }
  for (const name of ["from", "to"]) {
    const w = want(name);
    if (w === null) continue;
    const g = u64(at(body, name));
    if (g === null) return unsaid("range");
    if (g !== w) return { refused: "This answer is of another range than the page's, so it is not shown.", status: null };
  }
  for (const name of ["at", "members_at"]) {
    const w = want(name);
    if (w === null) continue;
    const g = u64(at(body, name));
    if (g === null) return unsaid("V");
    if (g !== w) return { refused: "This answer is of another V than the page's, so it is not shown.", status: null };
  }
  return { json: body };
}

/** The board's one way of asking: every panel's questions, within the board's bounds. */
export class Asker {
  constructor(private readonly scopeFrame?: ExploreFrame) {}

  private entries = new Map<string, Entry>();
  private wants = new Map<string, Want>();
  /** Each shown snapshot's URLs, and what it holds of them: kept, and counted, while it is shown. */
  private pins = new Map<string, { urls: string[]; payloads: readonly Landed[] }>();
  /** Each payload's bytes, as it was counted when it landed. */
  private sizes = new WeakMap<Landed, number>();
  private watchers = new Set<() => void>();
  private scheduled = false;
  private ticks = 0;
  private seq = 0;
  private gone = false;
  private lost = false;

  /** The server did not take the token for one of the board's questions: the board is stopped. */
  get lostToken(): boolean {
    return this.lost;
  }

  /** A panel's questions now, replacing what it wanted before. `heard` is called when one of them lands. */
  want(key: string, urls: string[], order: number, heard: () => void) {
    this.wants.set(key, { urls, order, heard });
    this.schedule();
  }

  unwant(key: string) {
    if (this.wants.delete(key)) this.schedule();
  }

  /**
   * The URLs a panel's shown snapshot is drawn from, and what it came to of each (`payloads`):
   * kept while it is shown, and shown now. What it holds counts against the bounds until the last
   * snapshot showing it lets go, even once its question is no longer kept here (a busy server's
   * refusal, which is asked again when wanted again).
   */
  pin(key: string, urls: string[], payloads: readonly Landed[] = []) {
    const was = this.held().bytes;
    this.pins.set(key, { urls, payloads });
    const now = ++this.ticks;
    for (const url of urls) {
      const e = this.entries.get(url);
      if (e) e.shown = now;
    }
    this.evict();
    if (this.held().bytes !== was) this.changed();
  }

  unpin(key: string) {
    const was = this.held().bytes;
    this.pins.delete(key);
    if (this.held().bytes !== was) this.changed();
  }

  /** What shown snapshots hold that is no longer kept here: how many payloads, and their bytes. */
  private held(): { kept: number; bytes: number } {
    const kept = new Set<Landed>();
    for (const e of this.entries.values()) if (e.landed !== null) kept.add(e.landed);
    const only = new Set<Landed>();
    for (const pin of this.pins.values()) for (const p of pin.payloads) if (!kept.has(p) && (this.sizes.get(p) ?? 0) > 0) only.add(p);
    let bytes = 0;
    for (const p of only) bytes += this.sizes.get(p) ?? 0;
    return { kept: only.size, bytes };
  }

  /** What a question came to, once it has. */
  landed(url: string): Landed | undefined {
    return this.entries.get(url)?.landed ?? undefined;
  }

  /** Called at each change of the board's work. */
  watch(watcher: () => void): () => void {
    this.watchers.add(watcher);
    return () => this.watchers.delete(watcher);
  }

  /** In flight, waiting, answers kept, and their bytes: `IN-FLIGHT/WAITING/KEPT/KEPT-BYTES`. */
  work(): string {
    const held = this.held();
    let [flying, queued, kept, bytes] = [0, 0, held.kept, held.bytes];
    for (const e of this.entries.values()) {
      if (e.state === "flying") flying += 1;
      else if (e.state === "queued") queued += 1;
      else if (e.state === "done") {
        kept += 1;
        bytes += e.bytes;
      }
    }
    return `${flying}/${queued}/${kept}/${bytes}`;
  }

  /** Leaving the board: every question cancelled, every answer let go. */
  dispose() {
    this.gone = true;
    for (const e of this.entries.values()) e.controller?.abort();
    this.entries.clear();
    this.wants.clear();
    this.pins.clear();
    this.watchers.clear();
  }

  // Every panel's change of what it wants, in one commit of the page, is settled at once after it:
  // what no panel wants is dropped before anything new is admitted.
  private schedule() {
    if (this.scheduled || this.gone || this.lost) return;
    this.scheduled = true;
    queueMicrotask(() => {
      this.scheduled = false;
      if (!this.gone && !this.lost) this.settle();
    });
  }

  private settle() {
    const wanted = new Set<string>();
    for (const w of this.wants.values()) for (const url of w.urls) wanted.add(url);
    for (const [url, e] of this.entries) {
      if (wanted.has(url) || (e.state === "done" && !e.transient)) continue;
      // Not wanted any more: dropped from the queue, or cancelled in flight. What it answers late is dropped.
      e.controller?.abort();
      this.entries.delete(url);
    }
    let waiting = 0;
    for (const e of this.entries.values()) if (e.state === "queued" || e.state === "flying") waiting += 1;
    const noRoom = new Set<string>();
    const byOrder = [...this.wants.values()].sort((a, b) => a.order - b.order);
    for (const w of byOrder) {
      for (const url of w.urls) {
        if (this.entries.has(url)) continue;
        if (waiting < BOUNDS.waiting) {
          this.entries.set(url, { url, state: "queued", landed: null, bytes: 0, order: w.order, seq: ++this.seq, shown: 0, controller: null, transient: false });
          waiting += 1;
        } else {
          this.entries.set(url, { url, state: "noroom", landed: { refused: NO_ROOM, status: null }, bytes: 0, order: w.order, seq: ++this.seq, shown: 0, controller: null, transient: true });
          noRoom.add(url);
        }
      }
    }
    this.pump();
    this.evict();
    // Every panel that waits on a question with no room is told, not only the first that asked it.
    for (const w of this.wants.values()) if (w.urls.some((u) => noRoom.has(u))) w.heard();
    this.changed();
  }

  private pump() {
    if (this.lost) return;
    let flying = 0;
    for (const e of this.entries.values()) if (e.state === "flying") flying += 1;
    while (flying < BOUNDS.inFlight) {
      let next: Entry | null = null;
      for (const e of this.entries.values()) if (e.state === "queued" && (next === null || e.order < next.order || (e.order === next.order && e.seq < next.seq))) next = e;
      if (next === null) return;
      this.fly(next);
      flying += 1;
    }
  }

  private fly(e: Entry) {
    const controller = new AbortController();
    e.state = "flying";
    e.controller = controller;
    const land = (landed: Landed, bytes: number, transient: boolean) => {
      // Cancelled, or let go with the board: what it answers is dropped.
      if (controller.signal.aborted || this.entries.get(e.url) !== e) return;
      e.controller = null;
      // The token is not taken: nothing more is asked, and the board says so.
      if ("refused" in landed && landed.status === 401) return this.lose();
      // An answer or a refusal is kept only with room for it, beside every answer panels show and
      // want. One with none is not kept: its panels are told so by an entry that keeps nothing.
      const room = this.evict(bytes);
      if (!room) [landed, bytes, transient] = [{ refused: NO_ROOM_KEPT, status: null }, 0, true];
      e.state = room ? "done" : "noroom";
      e.landed = landed;
      e.bytes = bytes;
      this.sizes.set(landed, bytes);
      e.transient = transient;
      e.shown = ++this.ticks;
      this.pump();
      this.evict();
      for (const w of this.wants.values()) if (w.urls.includes(e.url)) w.heard();
      this.changed();
    };
    // Board workload-metrics panels only read `charts`, never the 4.5 MB host/device arrays.
    const wireUrl = e.url.startsWith("/v1/metrics?") && !e.url.includes("hosts=") && !e.url.includes("devices=") ? `${e.url}&hosts=no&devices=no` : e.url;
    ask(wireUrl, {}, controller.signal).then(
      (sent) => {
        // A refusal is kept as its words, whatever text it came in.
        const landed = verified(e.url, sent, this.scopeFrame);
        land(landed, utf8.encode("json" in landed ? sent.text : landed.refused).length, sent.status === 503);
      },
      (err: unknown) => {
        if (!cancelled(err)) land({ refused: UNREACHABLE, status: null }, utf8.encode(UNREACHABLE).length, true);
      },
    );
  }

  /** A 401: every question cancelled, every answer let go, and the board told. */
  private lose() {
    this.lost = true;
    for (const e of this.entries.values()) e.controller?.abort();
    this.entries.clear();
    this.changed();
  }

  /**
   * Past either bound, with `adding` bytes more to keep, the answers shown longest ago go, never
   * one a panel draws from or waits for. Whether what is kept, and what is added, fit. What shown
   * snapshots hold and is no longer kept here counts too, and cannot go.
   */
  private evict(adding: number | null = null): boolean {
    const shown = this.held();
    let [kept, bytes] = adding === null ? [shown.kept, shown.bytes] : [shown.kept + 1, shown.bytes + adding];
    const done: Entry[] = [];
    for (const e of this.entries.values()) {
      if (e.state !== "done") continue;
      kept += 1;
      bytes += e.bytes;
      done.push(e);
    }
    if (kept <= BOUNDS.kept && bytes <= BOUNDS.keptBytes) return true;
    const held = new Set<string>();
    for (const w of this.wants.values()) for (const url of w.urls) held.add(url);
    for (const pin of this.pins.values()) for (const url of pin.urls) held.add(url);
    for (const e of done.filter((d) => !held.has(d.url)).sort((a, b) => a.shown - b.shown)) {
      if (kept <= BOUNDS.kept && bytes <= BOUNDS.keptBytes) break;
      this.entries.delete(e.url);
      kept -= 1;
      bytes -= e.bytes;
    }
    return kept <= BOUNDS.kept && bytes <= BOUNDS.keptBytes;
  }

  private changed() {
    for (const w of this.watchers) w();
  }
}

/** The board's Asker, and each panel's place in grid order. */
export const AskerContext = createContext<Asker | null>(null);
export const OrderContext = createContext<ReadonlyMap<string, number>>(new Map());
/**
 * The board's frame, for what a reader does on a panel: a click that sets V, a drag that sets the
 * range. A type draws from its snapshot alone; it acts on the page through this.
 */
export const FrameContext = createContext<BoardFrame | null>(null);

/** A text's digest: two 32-bit FNV-style hashes, as 16 hexadecimal digits. */
function digest(text: string): string {
  let a = 0x811c9dc5;
  let b = 0x9e3779b9;
  for (let i = 0; i < text.length; i++) {
    const c = text.charCodeAt(i);
    a = Math.imul(a ^ c, 0x01000193);
    b = Math.imul(b ^ c, 0x5bd1e995);
    b ^= b >>> 15;
  }
  return (a >>> 0).toString(16).padStart(8, "0") + (b >>> 0).toString(16).padStart(8, "0");
}

const exactly = (value: unknown) => JSON.stringify(value, (_, v) => (typeof v === "bigint" ? `${v}n` : v));

/** A reason a query is not asked because a variable has no value yet. */
const UNSET = /^\$([a-z_][a-z0-9_]*) is not given a value$/;

/** "a stat panel draws app-series and log-stats queries; query x is a traces query." */
function notDrawn(type: PanelType, query: Query): string {
  const kinds = type.reads.length <= 1 ? type.reads.join("") : `${type.reads.slice(0, -1).join(", ")} and ${type.reads[type.reads.length - 1]}`;
  return `a ${type.name} panel draws ${kinds} queries; query ${query.id} is a${/^[aeiou]/.test(query.kind) ? "n" : ""} ${query.kind} query.`;
}

/** A query as its request sent it: its variables put in, and each `$$` the one dollar the route was sent. */
function sentOf(query: Query): Query {
  const sent = (v: unknown): unknown => (typeof v === "string" ? v.replaceAll("$$", "$") : Array.isArray(v) ? v.map(sent) : typeof v === "object" && v !== null ? Object.fromEntries(Object.entries(v).map(([k, x]) => [k, sent(x)])) : v);
  return sent(query) as Query;
}

/**
 * A panel's wanted snapshot: each of its queries built by its kind's binding, with the
 * variables put in (request.ts), or not asked, and why: stopped by the check (`stopped`, by
 * query id), of a kind its type does not draw, refused in its own values, or waiting for a
 * variable's value.
 */
export function wantedOf(panel: Panel, type: PanelType, board: { slug: string; revision: string; frame: BoardFrame; stopped: ReadonlyMap<string, string>; schema?: string; options?: unknown; declared?: ReadonlySet<string>; problems?: readonly Problem[] }): Wanted {
  const { frame } = board;
  const schema = board.schema ?? "infrensic.dashboard/1";
  const guarded = board.options !== undefined ? { options: board.options } : type.options(panel.options);
  const overTime = "options" in guarded ? type.overTime(guarded.options) : false;
  const asking = { from: frame.from, to: frame.to, v: frame.v, k: frame.k, stepS: Number(frame.step) / 1e9, overTime, project: frame.project, projectVersion: frame.projectVersion, unclaimed: frame.unclaimed === true };
  const anys = new Set(frame.anys);
  const requests: Request[] = (panel.queries ?? []).map((query): Request => {
    const stopped = board.stopped.get(query.id);
    if (stopped !== undefined) return { query: query.id, url: null, why: stopped, held: "stopped" };
    if (!type.reads.includes(query.kind)) return { query: query.id, url: null, why: notDrawn(type, query), held: "stopped" };
    const binding = bindingOf(schema, query.kind);
    if (binding === null) return { query: query.id, url: null, why: `this page does not know the query kind ${query.kind}`, held: "stopped" };
    const put = filled(query, binding, frame.values, anys);
    if ("why" in put) {
      // A variable of the dashboard with no value yet: the panel waits for the reader's choice.
      const unset = UNSET.exec(put.why)?.[1];
      if (unset !== undefined && (board.declared === undefined || board.declared.has(unset))) return { query: query.id, url: null, why: `Choose a value for ${unset} above: this panel reads $${unset}.`, held: "waiting" };
      return { query: query.id, url: null, why: put.why, held: "stopped" };
    }
    const built = requestOf(binding, put.query, asking);
    return "why" in built ? { query: query.id, url: null, why: built.why, held: "stopped" } : { query: query.id, url: built.url, why: null, effective: sentOf(put.query) };
  });
  // A type that needs the parts asks the map at V, by the map's own binding, as one of its requests:
  // its first, so that it is among the board's first questions sent, and not left to wait for the
  // first answers while the rest of the panel is asked.
  if (type.needsParts) {
    const binding = bindingOf(schema, "map");
    const built = binding === null ? { why: "this page does not know the map's binding" } : requestOf(binding, { id: MAP, kind: "map", lookback_s: 300 }, asking);
    requests.unshift("why" in built ? { query: MAP, url: null, why: built.why, held: "stopped", kind: "map" } : { query: MAP, url: built.url, why: null, kind: "map" });
  }
  const body = { slug: board.slug, revision: board.revision, projectVersion: frame.projectVersion, values: frame.values, panel, problems: board.problems ?? [], requests, from: frame.from, to: frame.to, v: frame.v, k: frame.k, step: frame.step };
  return { id: digest(exactly(body)), ...body };
}

/**
 * A panel's snapshot: the wanted one once every request of it has its answer, else the last
 * complete one, with `current` false. An answer is matched to the snapshot wanted when it lands,
 * never to the one wanted when it was asked.
 */
export function useSnapshot(wanted: Wanted | null, project: Project): { shown: Snapshot | null; current: boolean; reading: boolean } {
  const asker = useContext(AskerContext);
  if (asker === null) throw new Error("useSnapshot is used outside a board");
  const order = useContext(OrderContext).get(wanted?.panel.id ?? "") ?? Number.MAX_SAFE_INTEGER;
  const key = useId();
  const [, heard] = useReducer((n: number) => n + 1, 0);
  const urls = wanted === null ? [] : [...new Set(wanted.requests.map((r) => r.url).filter((u): u is string => u !== null))];
  const urlsKey = urls.join("\n");

  useEffect(() => {
    if (wanted === null) asker.unwant(key);
    else asker.want(key, urls, order, heard);
  }, [asker, key, urlsKey, order, wanted === null]); // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(
    () => () => {
      asker.unwant(key);
      asker.unpin(key);
    },
    [asker, key],
  );

  // Complete, from what has landed: each answer read by its query's kind and function.
  const last = useRef<{ snapshot: Snapshot; landed: unknown[] } | null>(null);
  let complete = wanted !== null;
  const landed: unknown[] = [];
  const answers: Record<string, Answered> = {};
  if (wanted !== null) {
    for (const r of wanted.requests) {
      if (r.url === null) {
        answers[r.query] = r.held === "waiting" ? { waiting: r.why ?? "" } : { stopped: r.why ?? "" };
        landed.push(r.why);
        continue;
      }
      const got = asker.landed(r.url);
      if (got === undefined) {
        complete = false;
        break;
      }
      landed.push(got);
      if ("refused" in got) answers[r.query] = got;
      else {
        const query = r.kind === undefined ? (r.effective ?? wanted.panel.queries?.find((q) => q.id === r.query)) : undefined;
        answers[r.query] = { answer: { kind: r.kind ?? query?.kind ?? "", fn: typeof query?.fn === "string" ? query.fn : null, json: got.json } };
      }
    }
  }
  if (complete && wanted !== null) {
    const before = last.current;
    const same = before !== null && before.snapshot.id === wanted.id && before.landed.length === landed.length && before.landed.every((l, i) => l === landed[i]);
    if (!same) last.current = { snapshot: { ...wanted, answers, project }, landed };
  }
  const shown = last.current?.snapshot ?? null;

  // The answers the shown snapshot is drawn from are kept while it is shown, and what it holds of
  // them is counted until it is let go.
  const shownId = shown?.id ?? null;
  const shownLanded = last.current?.landed ?? null;
  useEffect(() => {
    if (shown === null) return;
    const payloads = (shownLanded ?? []).filter((l): l is Landed => typeof l === "object" && l !== null);
    asker.pin(key, [...new Set(shown.requests.map((r) => r.url).filter((u): u is string => u !== null))], payloads);
  }, [asker, key, shownId, shownLanded]); // eslint-disable-line react-hooks/exhaustive-deps

  return { shown, current: shown !== null && wanted !== null && shown.id === wanted.id, reading: wanted !== null && !complete };
}

/**
 * What one question came to, asked through the board's Asker in the order given: a variable's
 * list, which is asked before the panels' questions. Undefined while it is being answered.
 */
export function useLanded(url: string | null, order: number): Landed | undefined {
  const asker = useContext(AskerContext);
  if (asker === null) throw new Error("useLanded is used outside a board");
  const key = useId();
  const [, heard] = useReducer((n: number) => n + 1, 0);
  useEffect(() => {
    if (url === null) asker.unwant(key);
    else asker.want(key, [url], order, heard);
  }, [asker, key, url, order]);
  useEffect(() => () => asker.unwant(key), [asker, key]);
  return url === null ? undefined : asker.landed(url);
}

/**
 * What the page shows apart from a panel's snapshot, such as a variable's earlier list while the
 * next is read: its URL and what it came to, pinned as a shown snapshot is, so that it is kept and
 * counted against the bounds until it is no longer shown.
 */
export function useShown(url: string | null, payload: Landed | null) {
  const asker = useContext(AskerContext);
  if (asker === null) throw new Error("useShown is used outside a board");
  const key = useId();
  useEffect(() => {
    if (url === null || payload === null) asker.unpin(key);
    else asker.pin(key, [url], [payload]);
  }, [asker, key, url, payload]);
  useEffect(() => () => asker.unpin(key), [asker, key]);
}
