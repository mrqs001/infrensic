// Opening a dashboard, in one order:
//   1. the clock, `/v1/now` (clock.ts);
//   2. the project at its version, which gives the landing's slug;
//   3. the dashboard's text, with its ETag;
//   4. the check of exactly those bytes, against that version of the project.
// Nothing is asked of the data routes before the check answers: the board draws from what this
// gives, whole, and from nothing that is still being read.
//
// At a refresh the text is read again. It is checked again only when its version or the
// project's has moved, or when the check before could not answer. The project is read again only
// when its version has moved.
//
// What stops an opening is said in the server's words, or in plain ones: a lost token, a
// dashboard that is not there or was removed, a busy server, and a server that cannot be reached.

import { useEffect, useRef, useState } from "react";
import { big, cancelled, refusal, send, type Sent } from "../api";
import { boardOpened, entryId, type Place } from "../state";
import type { NowAnswer, Project, WorkloadKey } from "../types";
import { boardOf, type Dashboard, type Problem } from "./document";
import { at, u64 } from "./figures";
import { parseTree, viewOf } from "./lossless";

export const NO_TOKEN = "The server did not take this page's token. Run infr-server ui-link again and open the new address.";
export const UNREACHABLE = "The server could not be reached.";

/** What a text is, read by its schema before any other of its fields. */
export type Read = { is: "v1"; doc: Dashboard } | { is: "other"; schema: string } | { is: "none"; why: string };

/** A board as it was opened: one clock answer, one version of the project, one version of the dashboard, and its check. */
export interface Opened {
  now: NowAnswer;
  projectName: string;
  projectVersion: bigint;
  project: Project;
  slug: string;
  /** The dashboard is the landing of the project at this version. */
  landing: boolean;
  dashVersion: bigint;
  text: string;
  read: Read;
  /** What the check said of the text: each problem at its pointer. */
  problems: Problem[];
  /** Why the check could not answer, when it could not: the board is then drawn as stored. */
  unchecked: string | null;
  /** The versions the address asked for: null where it asked for the current one. */
  asked: { dashVersion: bigint | null; projectVersion: bigint | null };
}

/** Why a board is not open. */
export interface Stop {
  why: string;
  status: number | null;
  /** `token`: the server did not take the token. `gone`: the dashboard or the project is not there. `later`: the next refresh may answer. */
  kind: "token" | "gone" | "later" | "refused";
}

class Stopped extends Error {
  constructor(public stop: Stop) {
    super(stop.why);
  }
}

/** What a refusal is said as: the server's own words, with what the page knows of its status. */
export function saidOf(sent: Sent): Stop {
  if (sent.status === 401) return { why: NO_TOKEN, status: 401, kind: "token" };
  if (sent.status === 503) return { why: `The server is busy: ${refusal(sent)}`, status: 503, kind: "later" };
  return { why: refusal(sent), status: sent.status, kind: sent.status === 404 ? "gone" : "refused" };
}

/** An answer that is one, or what stops for it. */
function taken(sent: Sent): Sent {
  if (sent.status < 200 || sent.status > 299) throw new Stopped(saidOf(sent));
  return sent;
}

/** A text as the dashboard it is, read by its schema first. A text that is no JSON is no dashboard document. */
export function readText(text: string): Read {
  const parsed = parseTree(text);
  if ("problem" in parsed) return { is: "none", why: "This is not a dashboard document." };
  return boardOf(viewOf(parsed.tree));
}

const isProject = (body: unknown): body is Project => {
  const p = body as Partial<Project> | null;
  return typeof p === "object" && p !== null && typeof p.name === "string" && typeof p.landing === "string" && Array.isArray(p.parts);
};

const path = (...parts: string[]) => `/v1/projects/${parts.map(encodeURIComponent).join("/")}`;

interface Want {
  project: string;
  dash: string | null;
  following: boolean;
  dashVersion: bigint | null;
  projectVersion: bigint | null;
}

/** Steps 2 to 4, after the clock: each waits for the one before. What `before` already read at the same versions is not read again. */
async function open(want: Want, now: NowAnswer, before: Opened | null, signal: AbortSignal): Promise<Opened> {
  const name = want.project;
  const current = now.project ? big(now.project.version) : null;
  const projectVersion = want.following ? current : (want.projectVersion ?? current);
  if (projectVersion === null) throw new Stopped({ why: `The server's clock did not say which version of ${name} it is of.`, status: null, kind: "refused" });
  const same = before !== null && before.projectName === name && before.projectVersion === projectVersion;
  let project: Project;
  if (same) project = before.project;
  else {
    const sent = taken(await send("GET", path(name), { version: projectVersion }, {}, signal));
    if (!isProject(sent.body)) throw new Stopped({ why: `Version ${projectVersion} of the project ${name} is not a project document this page reads.`, status: null, kind: "refused" });
    // A pinned read is of the version asked for, of the project asked for, or it is not opened.
    if (sent.etag !== projectVersion) throw new Stopped({ why: sent.etag === null ? `The server did not say which version of the project ${name} this is, so the board is not opened.` : `The server answered version ${sent.etag} of the project ${name}, not the version ${projectVersion} asked for, so the board is not opened.`, status: null, kind: "refused" });
    if (sent.body.name !== name) throw new Stopped({ why: `The server answered the project ${sent.body.name}, not ${name}, so the board is not opened.`, status: null, kind: "refused" });
    project = sent.body;
  }
  const slug = want.dash ?? project.landing;
  const asked = want.following ? null : want.dashVersion;
  const sent = taken(await send("GET", path(name, "dashboards", slug), asked === null ? {} : { version: asked }, {}, signal));
  if (sent.etag === null) throw new Stopped({ why: `The server did not say which version of the dashboard ${slug} this is.`, status: null, kind: "refused" });
  if (asked !== null && sent.etag !== asked) throw new Stopped({ why: `The server answered version ${sent.etag} of the dashboard ${slug}, not the version ${asked} asked for, so the board is not opened.`, status: null, kind: "refused" });
  const base = { now, projectName: name, projectVersion, project, slug, landing: slug === project.landing, dashVersion: sent.etag, text: sent.text, asked: { dashVersion: asked, projectVersion: want.following ? null : want.projectVersion } };
  const read = readText(sent.text);
  // A text this page has no registry for is not drawn, so it has nothing a check could stop.
  if (read.is !== "v1") return { ...base, read, problems: [], unchecked: null };
  // Checked before, as this text against this version of the project: the check's answer stands.
  if (same && before.slug === slug && before.dashVersion === base.dashVersion && before.text === sent.text && before.unchecked === null) return { ...base, read, problems: before.problems, unchecked: null };
  let check: Sent;
  try {
    check = await send("POST", "/v1/check/dashboard", { project: name, project_version: projectVersion }, { body: sent.text }, signal);
  } catch (e) {
    if (cancelled(e)) throw e;
    return { ...base, read, problems: [], unchecked: "the server could not be reached" };
  }
  if (check.status === 401) throw new Stopped(saidOf(check));
  if (check.status === 422) {
    const problems = (check.body as { problems?: unknown } | null)?.problems;
    const said = Array.isArray(problems) ? problems.filter((p): p is Problem => typeof p?.at === "string" && typeof p?.why === "string") : [];
    return { ...base, read, problems: said, unchecked: null };
  }
  if (check.status >= 200 && check.status <= 299) {
    // Checked against the version of the project asked for, or not opened.
    const against = u64(at(check.body, "project_version"));
    if (against !== projectVersion) throw new Stopped({ why: against === null ? `The server's check did not say which version of the project it checked against, so the board is not opened.` : `The server checked the dashboard against version ${against} of the project, not version ${projectVersion}, so the board is not opened.`, status: null, kind: "refused" });
    return { ...base, read, problems: [], unchecked: null };
  }
  return { ...base, read, problems: [], unchecked: refusal(check) };
}

/**
 * A board opened from a document given whole, with the server's check of it: a
 * workload's page, which `/v1/service` makes and checks, drawn read-only. Nothing is read: no
 * clock, no project, no stored text and no `/v1/check`. Its slug is `NAME-service`, the one
 * "Keep in P" would keep it as, and it is version 0, a version no stored dashboard has.
 *
 * `scope.project` is the project its queries are asked of, at `scope.version`. Under everything
 * the board is of no project: its `projectName` and its project's `name` are null, which their
 * types do not say, so that its queries are asked with no project and a link it makes into
 * Explore opens Everything (request.ts and state.ts's boardLink each read null as none). It is
 * only ever drawn read-only, where nothing else reads them.
 */
export function openGiven(document: unknown, problems: readonly Problem[], scope: { project: string | null; version: bigint | null; slug: string; title: string; workload: WorkloadKey }, now: NowAnswer): Opened {
  const text = `${JSON.stringify(document, (_, v: unknown) => (typeof v === "bigint" ? Number(v) : v), 2)}\n`;
  const name = scope.project ?? (null as unknown as string);
  const project: Project = { schema: "infrensic.project/1", name, title: scope.title, parts: [{ id: "self", workload: scope.workload }], landing: "overview" };
  return { now, projectName: name, projectVersion: scope.version ?? 0n, project, slug: scope.slug, landing: false, dashVersion: 0n, text, read: readText(text), problems: [...problems], unchecked: null, asked: { dashVersion: 0n, projectVersion: scope.version } };
}

/** The version of the project the clock's answer says is current, when it says one. */
export function currentVersion(now: NowAnswer | null): bigint | null {
  return now?.project ? big(now.project.version) : null;
}

/**
 * Whether a board, as it was opened, is the one a place names. `entry` is the identity of the
 * history entry it was opened for (state.ts's entryId): a held place that names no version is the
 * opening of its own entry, which then fills the version in (normalization), never a board opened
 * for another entry, one made later at the same place in history included. A place that names no
 * dashboard names the landing of the project at the version it asks for: on a following page,
 * the one the clock says is current; a board opened as the landing of another version is not it.
 */
function satisfies(opened: Opened, place: Place, project: string, entry: string | undefined, now: NowAnswer | null): boolean {
  if (opened.projectName !== project) return false;
  if (place.dash === null ? !opened.landing : place.dash !== opened.slug) return false;
  // A following page shows the current versions: a board opened at versions its address named is not that.
  if (place.time.following) return opened.asked.dashVersion === null && opened.asked.projectVersion === null && (place.dash !== null || opened.projectVersion === currentVersion(now));
  const unnamed = (asked: bigint | null) => asked === null && entry === entryId();
  return (place.dashVersion === null ? unnamed(opened.asked.dashVersion) : place.dashVersion === opened.dashVersion) && (place.projectVersion === null ? unnamed(opened.asked.projectVersion) : place.projectVersion === opened.projectVersion);
}

export interface Opening {
  /** The last board opened whole. While `pending`, it is an earlier board, kept until the one wanted is read. */
  opened: Opened | null;
  /** The place names a board that is not yet opened. */
  pending: boolean;
  /** `opened` is the board the place names: only then may it settle the address or give current figures. */
  current: boolean;
  /** Why the board wanted is not open, or why its newest refresh did not answer. */
  stop: Stop | null;
}

/**
 * The board a place names, opened in order once the clock has answered, and opened again at each
 * of the clock's answers, and whenever `again` moves (a restore: the board is read again, by this
 * same path, its versions checked). An opening the place has moved on from is cancelled, and
 * what it answers late is dropped.
 */
export function useOpening(place: Place, project: string | null, now: NowAnswer | null, again = 0): Opening {
  const following = place.time.following;
  const unnamed = !following && (place.dashVersion === null || place.projectVersion === null);
  // A held place that names no version is its entry's: another entry like it is opened afresh.
  const want = JSON.stringify([project, place.dash, following ? null : [String(place.dashVersion), String(place.projectVersion)], unnamed ? entryId() : null]);
  const [state, setState] = useState<{ opened: Opened | null; stop: (Stop & { of: string }) | null }>({ opened: null, stop: null });
  const last = useRef<Opened | null>(null);
  // The history entry each opening was made for, and the `again` it was made at.
  const entries = useRef(new WeakMap<Opened, { entry: string; again: number }>());
  const at = useRef({ place, project });
  at.current = { place, project };

  useEffect(() => {
    if (project === null || now === null) return;
    const before = last.current;
    const made = before ? entries.current.get(before) : undefined;
    // Open already, of this answer of the clock: nothing to read. A held board is read once.
    if (before && satisfies(before, place, project, made?.entry, now) && (before.now === now || !following) && made?.again === again) return;
    const controller = new AbortController();
    const entry = entryId();
    open({ project, dash: place.dash, following, dashVersion: place.dashVersion, projectVersion: place.projectVersion }, now, before, controller.signal).then(
      (opened) => {
        if (controller.signal.aborted) return;
        entries.current.set(opened, { entry, again });
        last.current = opened;
        setState({ opened, stop: null });
      },
      (e: unknown) => {
        if (controller.signal.aborted || cancelled(e)) return;
        const stop: Stop = e instanceof Stopped ? e.stop : { why: UNREACHABLE, status: null, kind: "later" };
        setState((s) => ({ opened: s.opened, stop: { ...stop, of: want } }));
      },
    );
    return () => controller.abort();
  }, [want, now, again]); // eslint-disable-line react-hooks/exhaustive-deps

  const { opened } = state;
  const stop = state.stop && state.stop.of === want ? state.stop : null;
  const is = opened !== null && project !== null && satisfies(opened, place, project, entries.current.get(opened)?.entry, now);
  // Which board is current, for state.ts: a chart kept from another changes no frame meanwhile.
  const currentBoard = is ? `${opened.projectName}/${opened.slug}` : null;
  useEffect(() => {
    boardOpened(is ? { project: opened.projectName, slug: opened.slug } : null);
  }, [currentBoard]); // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => () => boardOpened(null), []);
  return { opened, pending: !is && stop === null, current: is, stop };
}
