// A board's clock, and the frame it gives: the range, V and K every question of a refresh asks by.
//
// Following, the board asks `/v1/now?project=P` at once and every 30 s. Its range ends at the
// answer's `v`, its K is the answer's `k`, and the project's version is the one the answer names.
// The board never asks the map for the newest scan: what V follows is the server's to say, and
// the answer's `basis` says it.
//
// Held, the board asks `/v1/now` once, when it opens, for the end of the server's log. Its K is
// its link's, or that end when the link's is past it: the server would answer at the end, and
// the K shown is the K answered.

import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { big, get } from "../api";
import { useAnswer } from "../ask";
import type { Frame, Place } from "../state";
import { stepOf } from "../time";
import type { NowAnswer } from "../types";

export const REFRESH_MS = 30_000;
export const REFRESH_OPTIONS: readonly { label: string; ms: number }[] = [
  { label: "10 s", ms: 10_000 },
  { label: "30 s", ms: 30_000 },
  { label: "1 m", ms: 60_000 },
  { label: "5 m", ms: 300_000 },
];

let refreshMs = REFRESH_MS;
const refreshListeners = new Set<() => void>();

export function getRefreshMs(): number {
  return refreshMs;
}

export function setRefreshMs(ms: number) {
  if (ms === refreshMs) return;
  refreshMs = ms;
  for (const l of refreshListeners) l();
}

export function useRefreshMs(): number {
  return useSyncExternalStore(
    (cb) => {
      refreshListeners.add(cb);
      return () => refreshListeners.delete(cb);
    },
    () => refreshMs,
    () => REFRESH_MS,
  );
}

/** What a board shows: the page's frame, and the board it is of, whole. */
export interface BoardFrame extends Frame {
  project: string;
  slug: string;
  projectVersion: bigint;
  dashVersion: bigint;
  /** Each variable's value, and the variables that are any. */
  values: Readonly<Record<string, string>>;
  anys: readonly string[];
  /** What V follows: the project's hosts, the server's clock, or nothing, on a held page. */
  basis: "hosts" | "telemetry" | "held";
  /** A service page under Everything else: its queries are asked of what no project claims (request.ts). */
  unclaimed?: boolean;
  /** When the project's hosts last scanned, when any has. */
  hostsLastScan: bigint | null;
  /** The K a held link asked for, when it is past the end of the server's log: the frame's K is that end. */
  linkK: bigint | null;
}

/** What the clock last resolved, and for which held opening: a held entry asks `/v1/now` once. */
interface Resolved {
  n: number;
  project: string | null;
  dash: string | null;
  dashVersion: bigint | null;
  projectVersion: bigint | null;
  /** The K the place asked for; null while following. */
  k: bigint | null;
  /** The end of the server's log this opening resolved against, once it has. */
  end: bigint | null;
}

/** A version or slug the opening named as it names it now, or one the address left to it and has since filled in. */
const fits = <T,>(was: T | null, now: T | null) => was === null || was === now;

/**
 * The clock of the project a place names: `/v1/now`, asked at once, and every 30 s while the
 * page follows. A held page asks once for each held opening: another project, dashboard, version
 * or K is another opening, and asks again; V, the range and the variables are moved within one,
 * and so is the address written to what the opening resolved. A page held after following keeps
 * the answer it has. `now` is the newest answer of this opening; a refresh that failed keeps the
 * one before it, and says why. `opening` names the opening, for what is said of it alone.
 */
export function useBoardClock(place: Place): { now: NowAnswer | null; problem: string | null; status: number | null; opening: number } {
  const { project } = place;
  const following = place.time.following;
  const [tick, setTick] = useState(0);
  const intervalMs = useRefreshMs();
  // Following again after being held: the clock is asked at once, then every `intervalMs`.
  const wasFollowing = useRef(following);
  useEffect(() => {
    if (following && !wasFollowing.current) setTick((n) => n + 1);
    wasFollowing.current = following;
    if (!following) return;
    const timer = window.setInterval(() => setTick((n) => n + 1), intervalMs);
    return () => window.clearInterval(timer);
  }, [following, intervalMs]);
  // Which held opening this place is: the one before, or a new one, asked for afresh.
  const resolved = useRef<Resolved>({ n: 0, project: null, dash: null, dashVersion: null, projectVersion: null, k: null, end: null });
  const r = resolved.current;
  const k = following ? null : place.time.k;
  const sameK = k === null || k === r.k || (r.end !== null && (r.k === null || r.k > r.end) && k === r.end);
  const same = r.project === project && fits(r.dash, place.dash) && fits(r.dashVersion, place.dashVersion) && fits(r.projectVersion, place.projectVersion) && sameK;
  const n = same || following ? r.n : r.n + 1;
  resolved.current = { n, project, dash: place.dash, dashVersion: following ? null : place.dashVersion, projectVersion: following ? null : place.projectVersion, k, end: n === r.n ? r.end : null };
  const of = `${n} ${project}`;
  const asked = useAnswer(project === null ? null : (signal) => get<NowAnswer>("/v1/now", { project }, signal), `now ${project}`, `tick ${tick} opening ${n}`, of);
  // The newest answer of this opening: one that a later refresh failed to replace is kept.
  const last = useRef<{ of: string; now: NowAnswer } | null>(null);
  if (asked.answer && asked.of === of && project !== null && last.current?.now !== asked.answer) {
    last.current = { of, now: asked.answer };
    resolved.current.end = big(asked.answer.k);
  }
  const now = last.current && last.current.of === of ? last.current.now : null;
  return { now, problem: asked.of === of || asked.of === null ? asked.problem : null, status: asked.status, opening: n };
}

/**
 * The frame of a board: the place's time on the clock's answer, with the board it is of.
 * - Following, the range ends at the clock's V, and K is the clock's.
 * - Held, the range and V are the address's. K is the address's, or the end of the server's log
 *   when the address's is past it; `linkK` is then what the link asked for.
 */
export function boardFrame(place: Place, now: NowAnswer, slug: string, dashVersion: bigint, projectVersion: bigint): BoardFrame {
  const project = place.project ?? now.project?.name ?? "";
  const of = { project, slug, dashVersion, projectVersion, values: place.values, anys: place.anys };
  const board = `board ${project} ${slug} ${dashVersion} ${projectVersion}`;
  const { time } = place;
  if (time.following) {
    const [to, k] = [big(now.v), big(now.k)];
    const scanned = now.hosts_last_scan_ns === null || now.hosts_last_scan_ns === undefined ? null : big(now.hosts_last_scan_ns);
    return { ...of, following: true, from: to - time.length, to, v: to, k, step: stepOf(time.length), what: `${board} following ${time.length}`, refresh: `${to} ${k}`, basis: now.basis === "hosts" ? "hosts" : "telemetry", hostsLastScan: scanned, linkK: null };
  }
  const end = big(now.k);
  const past = time.k > end;
  const k = past ? end : time.k;
  const { from, to, v } = time;
  return { ...of, following: false, from, to, v, k, step: stepOf(to - from), what: `${board} frozen ${from} ${to} ${v} ${k}`, refresh: "", basis: "held", hostsLastScan: null, linkK: past ? time.k : null };
}
