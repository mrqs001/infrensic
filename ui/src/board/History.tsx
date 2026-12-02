// A dashboard's history: every version, newest first, 50 a page, the next page asked with
// `before` set to the answer's `next`. Each row says the version, who made it, when, its size,
// its note, and whether it was a removal.
//
// - Open holds the page on that version: its slug, `dv`, the project's version now as `pv`, and
//   the frame shown. An old version is read only (useOldVersion): restoring it is the way to
//   change it.
// - Restore posts `…/versions/N/restore` with `If-Match` the head the history showed; a newer
//   head (412) and problems (422) are said as a save says them, each problem at its line in that
//   version's text.
// - A removal has no text: its row is neither opened nor restored. A version before it is
//   restored the same way, which brings the dashboard back.

import { useCallback, useEffect, useRef, useState } from "react";
import { big, cancelled, get, send } from "../api";
import type { BoardFrame } from "../dash/clock";
import { restore, versionMeta } from "../dash/draft";
import { problemLines } from "../dash/positions";
import { follow, openVersion } from "../state";
import { clock } from "../time";
import type { VersionRow, VersionsAnswer } from "../types";
import "./sheets.css";

const path = (project: string, slug: string, ...more: string[]) => `/v1/projects/${[project, "dashboards", slug, ...more].map(encodeURIComponent).join("/")}`;

/** A size in words: "812 B", "4.2 KB". */
function sizeOf(bytes: number): string {
  if (bytes < 1000) return `${bytes} B`;
  if (bytes < 1_000_000) return `${(bytes / 1000).toFixed(1)} KB`;
  return `${(bytes / 1_000_000).toFixed(2)} MB`;
}

/** A day and a time: "15 Jan, 09:00:00". */
function dayOf(ns: bigint): string {
  return new Date(Number(ns / 1_000_000n)).toLocaleDateString("en-GB", { day: "numeric", month: "short" });
}

const plural = (n: number, one: string) => `${n} ${one}${n === 1 ? "" : "s"}`;

interface Props {
  project: string;
  slug: string;
  /** The dashboard's title, for the sheet's name. */
  title: string;
  /** The frame shown, which Open holds the page at; null when no board is drawn. */
  frame: BoardFrame | null;
  /** The version on screen, marked in its row. */
  shown: bigint | null;
  say(words: string, actions?: { label: string; run(): void }[]): void;
  /** A version restored: the page shows it, when it is still on the dashboard restored. */
  restored(target: Restored): void;
  /** Where the page is now, for a restore asked here (restoreVersion). */
  where(): Where;
  close(): void;
}

/** What a restore made: of which project and dashboard, and its version. */
export interface Restored {
  project: string;
  slug: string;
  version: bigint;
}

/** The pages of rows kept at once: older pages let the newest go, and the way back to them is a button. */
const WINDOW = 4;
/** The rows a page asks for. */
const LIMIT = 50;

/** One page of the history: the `before` it was read with (null: the newest), its rows, and the `before` of the page after it. */
interface Page {
  before: bigint | null;
  rows: VersionRow[];
  next: bigint | null;
}

export function History({ project, slug, title, frame, shown, say, restored, where, close }: Props) {
  // A window of at most WINDOW pages, each with its own two cursors and nothing else: the page
  // newer than the window is read again from the window's first `before` (newerOf).
  const [pages, setPages] = useState<Page[]>([]);
  const [head, setHead] = useState<bigint | null>(null);
  const [busy, setBusy] = useState(true);
  const [problem, setProblem] = useState<string | null>(null);
  const [refused, setRefused] = useState<{ version: bigint; lines: string[] } | null>(null);
  const [restoring, setRestoring] = useState<bigint | null>(null);
  const live = useRef<AbortController | null>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  // The dashboard this sheet is of now: what a restore of another comes back to is not this sheet's.
  const of = useRef(`${project}/${slug}`);
  of.current = `${project}/${slug}`;

  /**
   * Reads a page: afresh, it replaces every page; an older one is put after the window. A newer
   * one, read for the window whose first page was read before `joins`, is put before the window
   * when nothing between them is unread, with only its rows from `joins` up; otherwise (the head
   * moved meanwhile, or the server gave fewer rows) it replaces the window, so that no version
   * between is left out.
   */
  const read = useCallback(
    (way: "afresh" | "older" | "newer", before: bigint | null, joins: bigint | null = null) => {
      live.current?.abort();
      const controller = new AbortController();
      live.current = controller;
      setBusy(true);
      setProblem(null);
      get<VersionsAnswer>(path(project, slug, "versions"), before === null ? { limit: LIMIT } : { before, limit: LIMIT }, controller.signal).then(
        (answer) => {
          const page: Page = { before, rows: answer.versions, next: answer.next === null ? null : big(answer.next) };
          setPages((was) => {
            if (way === "older") return [...was, page].slice(-WINDOW);
            if (way === "newer" && joins !== null && was.length > 0 && (page.next === null || page.next <= joins)) return [{ ...page, rows: page.rows.filter((r) => big(r.version) >= joins), next: joins }, ...was].slice(0, WINDOW);
            return [page];
          });
          if (before === null) setHead(answer.versions[0] ? big(answer.versions[0].version) : null);
          setBusy(false);
        },
        (e: unknown) => {
          if (cancelled(e)) return;
          setBusy(false);
          setProblem(e instanceof Error ? e.message : "The server could not be reached.");
        },
      );
    },
    [project, slug],
  );
  useEffect(() => {
    setPages([]);
    setRefused(null);
    read("afresh", null);
    return () => live.current?.abort();
  }, [read]);
  const rows = pages.flatMap((p) => p.rows);
  const last = pages.length > 0 ? pages[pages.length - 1] : null;
  const next = last?.next ?? null;
  // The window's first page is not the newest: the rows from its `before` up are read again.
  const from = pages.length > 0 ? pages[0].before : null;
  const newerOf = (joins: bigint) => {
    // Below the head as last read, the LIMIT versions from `joins` up are one page; past it, the newest page is.
    const before = joins + BigInt(LIMIT);
    read("newer", head !== null && before <= head ? before : null, joins);
  };
  useEffect(() => heading.current?.focus(), []);

  // Esc closes the sheet when nothing inside it is open.
  const shut = useRef(close);
  shut.current = close;
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented) return;
      e.preventDefault();
      shut.current();
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, []);

  const bringBack = async (version: bigint) => {
    if (head === null) return;
    const target = `${project}/${slug}`;
    setRestoring(version);
    setRefused(null);
    const lines = await restoreVersion({ project, slug, version, head, say, restored, where }).finally(() => setRestoring(null));
    // The page or the sheet has moved meanwhile, or a later restore began: nothing is put back over it.
    if (lines === "moved" || of.current !== target) return;
    if (lines !== null) setRefused({ version, lines });
    else read("afresh", null);
  };

  return (
    <aside className="history sheet" aria-labelledby="history-title">
      <header className="editor-head">
        <h2 id="history-title" ref={heading} tabIndex={-1}>
          History <span className="quiet">of {title}</span>
        </h2>
        <button type="button" className="quiet-button" onClick={close} aria-keyshortcuts="Escape">
          Close
        </button>
      </header>
      <p className="field-help">Every version kept, newest first. Open one to see it as it was, read only; restore one to make it the newest again.</p>
      {problem !== null && (
        <p className="sheet-problem" role="alert">
          {problem}
        </p>
      )}
      <ol className="history-rows">
        {rows.map((r) => {
          const version = big(r.version);
          const at = big(r.at_ns);
          const isHead = version === head;
          return (
            <li key={String(version)} data-version={String(version)} className={`${r.removed ? "removed" : ""}${version === shown ? " shown" : ""}`}>
              <div className="history-row">
                <span className="history-version">Version {String(version)}</span>
                <span className="history-marks">
                  {isHead && <span className="mark">newest</span>}
                  {version === shown && <span className="mark shown">shown</span>}
                  {r.removed && <span className="mark removed">removed</span>}
                </span>
                {!r.removed && (
                  <span className="history-actions">
                    {frame !== null && (
                      <button type="button" aria-label={`Open version ${version}`} onClick={() => openVersion(slug, version, frame)}>
                        Open
                      </button>
                    )}
                    {!isHead && (
                      <button type="button" aria-label={`Restore version ${version}`} disabled={restoring !== null} onClick={() => void bringBack(version)}>
                        {restoring === version ? "Restoring" : "Restore"}
                      </button>
                    )}
                  </span>
                )}
              </div>
              <p className="history-who">
                {r.author} <span className="quiet">at</span> <time dateTime={new Date(Number(at / 1_000_000n)).toISOString()}>{clock(at)}</time> <span className="quiet">{dayOf(at)}</span>
                {!r.removed && <span className="quiet history-size">{sizeOf(r.bytes)}</span>}
              </p>
              {r.note !== "" && <p className="history-note">{r.note}</p>}
              {r.removed && <p className="history-note quiet">A removal has no text: restore a version before it to bring the dashboard back.</p>}
              {refused?.version === version && (
                <ul className="history-problems" aria-label={`Why version ${version} was not restored`}>
                  {refused.lines.map((l) => (
                    <li key={l}>{l}</li>
                  ))}
                </ul>
              )}
            </li>
          );
        })}
      </ol>
      {busy && rows.length === 0 && <p className="field-help">Reading the history.</p>}
      {from !== null && (
        <button type="button" className="quiet-button" disabled={busy} onClick={() => newerOf(from)}>
          Show newer versions
        </button>
      )}
      {next !== null && last !== null && (
        <button type="button" className="quiet-button" disabled={busy} onClick={() => read("older", next)}>
          Show older versions
        </button>
      )}
    </aside>
  );
}

/** The restore asked last: an earlier one's completion is not said or shown. */
let restoresAsked = 0;

/** Where the page is, as a restore is asked and as it lands: its visit to its entry (state.ts's entryVisit), whether it follows, and the board drawn, with its versions. */
export interface Where {
  entry: string;
  following: boolean;
  /** "PROJECT SLUG" of the board shown; null when none is. */
  board: string | null;
  dashVersion: bigint | null;
  projectVersion: bigint | null;
}

/**
 * Restores a version from the head given, and says what it came to, as a save says it. Gives the
 * lines of the problems that kept it from being restored, each at its place in that version's
 * text; null otherwise; and "moved" when what it came to is no longer the page's to show.
 *
 * A restore is of where the page was when it began (`where`): its history entry, following or
 * held, and the board shown at its versions. It is the page's only while the page is still there,
 * the board shown at those versions or at the version the restore made, and while it is the
 * restore asked last. Otherwise it says nothing, settles nothing and has the history read nothing.
 */
export async function restoreVersion({ project, slug, version, head, say, restored, where }: { project: string; slug: string; version: bigint; head: bigint; say: Props["say"]; restored: Props["restored"]; where: () => Where }): Promise<string[] | null | "moved"> {
  const op = ++restoresAsked;
  const began = where();
  const mine = (made?: bigint) => {
    const now = where();
    return op === restoresAsked && now.entry === began.entry && now.following === began.following && now.board === began.board && now.projectVersion === began.projectVersion && (now.dashVersion === began.dashVersion || (made !== undefined && now.dashVersion === made));
  };
  const result = await restore(project, slug, version, head);
  if (!mine("stored" in result ? result.stored : "unchanged" in result ? result.unchanged : undefined)) return "moved";
  if ("stored" in result || "unchanged" in result) {
    const made = "stored" in result ? result.stored : result.unchanged;
    say("stored" in result ? `Restored as version ${made}` : `Nothing changed: version ${made} is this document.`);
    restored({ project, slug, version: made });
    return null;
  }
  if ("stale" in result) {
    const meta = await versionMeta(project, slug, result.stale);
    if (!mine()) return "moved";
    const by = meta ? `, by ${meta.author} at ${clock(meta.at_ns)}` : "";
    say(`Version ${result.stale} was saved after this history was read${by}. Nothing was restored: the history is read again.`);
    return null;
  }
  if ("problems" in result) {
    let text = "";
    try {
      // The text the problems are placed in is that version's, as its ETag says, or none.
      const sent = await send("GET", path(project, slug), { version });
      if (sent.status === 200 && sent.etag === version) text = sent.text;
    } catch {
      text = "";
    }
    if (!mine()) return "moved";
    say(`Version ${version} was not restored: the document has ${plural(result.problems.length, "problem")}`);
    return problemLines(text, result.problems);
  }
  say(`Version ${version} was not restored: ${result.refused}`);
  return null;
}

/** What is known of an old version shown: the head, who made it and when (null when its row could not be read). */
export interface OldVersion {
  version: bigint;
  head: bigint;
  author: string | null;
  at_ns: bigint | null;
}

/**
 * Whether the version a held page shows is the head: `following` on a following page, which shows
 * the current version; `reading` until the history's head is read; then `head`, `old`, or
 * `unknown` when it could not be read. Only `following` and `head` may be edited.
 */
export type HeadCheck = { is: "following" } | { is: "reading" } | { is: "head" } | { is: "unknown"; why: string } | ({ is: "old" } & OldVersion);

/** A number for each opening a head check is of: a later opening of the same version is asked afresh. */
const openings = new WeakMap<object, number>();
let openingsMade = 0;
const openingOf = (opening: object | null): number | null => {
  if (opening === null) return null;
  if (!openings.has(opening)) openings.set(opening, ++openingsMade);
  return openings.get(opening)!;
};

/**
 * Whether the page shows a version older than the head, and of whom: asked once for each held
 * visit (`visit`, state.ts's entryVisit) of each opening (`opening`, dash/opening.ts's Opened),
 * again when `tick` moves. What was found on another visit is not this one's: an earlier opening,
 * the same opening shown in another entry, and the same entry come to again.
 */
export function useOldVersion(project: string | null, slug: string | null, version: bigint | null, held: boolean, tick: number, opening: object | null, visit: string): HeadCheck {
  const [said, setSaid] = useState<{ of: string; check: HeadCheck } | null>(null);
  const of = `${project} ${slug} ${version} ${tick} ${openingOf(opening)} ${visit}`;
  useEffect(() => {
    if (!held || project === null || slug === null || version === null || opening === null) return;
    const controller = new AbortController();
    (async () => {
      const newest = await get<VersionsAnswer>(path(project, slug, "versions"), { limit: 1 }, controller.signal);
      const head = newest.versions[0] ? big(newest.versions[0].version) : null;
      if (head === null) return setSaid({ of, check: { is: "unknown", why: "its history has no version" } });
      if (head <= version) return setSaid({ of, check: { is: "head" } });
      const mine = await get<VersionsAnswer>(path(project, slug, "versions"), { before: version + 1n, limit: 1 }, controller.signal);
      const row = mine.versions[0] && big(mine.versions[0].version) === version ? mine.versions[0] : null;
      setSaid({ of, check: { is: "old", version, head, author: row?.author ?? null, at_ns: row ? big(row.at_ns) : null } });
    })().catch((e: unknown) => {
      if (!cancelled(e)) setSaid({ of, check: { is: "unknown", why: e instanceof Error ? e.message : "The server could not be reached." } });
    });
    return () => controller.abort();
  }, [of, held]); // eslint-disable-line react-hooks/exhaustive-deps
  if (!held) return { is: "following" };
  return said !== null && said.of === of ? said.check : { is: "reading" };
}

/** "Version 3 of 5, by editor-a at 14:02:11. Restore it, or go back to the current version." */
export function OldVersionNote({ old, restoreIt }: { old: OldVersion; restoreIt(): void }) {
  return (
    <p className="board-note board-old" role="status">
      Version {String(old.version)} of {String(old.head)}
      {old.author !== null && old.at_ns !== null ? `, by ${old.author} at ${clock(old.at_ns)}` : ""}.{" "}
      <button type="button" className="inline-button" onClick={restoreIt}>
        Restore it
      </button>
      , or go back to{" "}
      <button type="button" className="inline-button" onClick={() => follow()}>
        the current version
      </button>
      .
    </p>
  );
}

