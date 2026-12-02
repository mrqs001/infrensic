// The generator's calls from the page. The server writes a project's landing from
// what the project sends, while the landing is the generator's own; with no timer on the server,
// the page that follows the landing asks it to look again.
//
// The page calls `POST /v1/projects/P/generate` only on a following board of the project's
// landing, only while `/v1/projects/P/state` gives a `starter` for that slug (the landing is still
// the generator's), and never while a draft is open on it: once on opening the board, and again
// whenever V has moved 10 minutes since the last call. A held link never calls it, nor does a
// user-edited landing. With no window, the server reads the hour before its own V. The `/state` check
// is let go when the board is held, left or drafted while it is in flight, and all of this is
// checked again at the moment of the POST: a check let go sends nothing, and is due again.
//
// What a call came to is the board's alone: a new version is read at once by the opening's own
// path (`wrote`), as a restore is, and the board follows to it; a refusal, or a run that wrote
// nothing, is said in the page's foot while that board is still the one shown, and the board stays.

import { useEffect, useRef, useState } from "react";
import { big, cancelled, refusal, send } from "../api";
import type { BoardFrame } from "../dash/clock";
import type { Opened } from "../dash/opening";

/** V moves this far, in nanoseconds, before the page calls the generator again. */
export const AGAIN_AFTER_NS = 600_000_000_000n;

/** What `/state` says of the landing while it is the generator's. */
interface StateAnswer {
  starter: { slug: string; version: number | bigint; made: string } | null;
}

/** A version an answer gives: a whole number, read exactly; null for anything else. */
function versionOf(given: unknown): bigint | null {
  if (typeof given === "bigint") return given;
  return typeof given === "number" && Number.isSafeInteger(given) && given >= 0 ? big(given) : null;
}

/**
 * Calls the generator for the board shown, when it is due, and gives what is to be said of the
 * last call in the page's foot, or null. `drafting`: a draft is open, and nothing is asked.
 * `wrote`: the generator stored a version newer than the one shown.
 */
export function useGenerating(shown: Opened | null, frame: BoardFrame | null, drafting: boolean, wrote: () => void): string | null {
  const board = shown && frame && frame.following && shown.landing && frame.project === shown.projectName && frame.slug === shown.slug ? `${shown.projectName} ${shown.slug}` : null;
  // The last call, by board and the V it was made at; and the board shown now, for late answers.
  const last = useRef<{ board: string; v: bigint } | null>(null);
  const now = useRef<string | null>(null);
  now.current = board;
  const at = useRef({ shown, wrote, drafting });
  at.current = { shown, wrote, drafting };
  const [said, setSaid] = useState<{ board: string; words: string } | null>(null);
  // Every call is let go when the page closes: a late answer is checked against the board shown.
  const life = useRef<AbortController | null>(null);
  useEffect(() => {
    life.current = new AbortController();
    return () => life.current?.abort();
  }, []);
  // The `/state` check in flight, which is let go as soon as its board is held, left or drafted:
  // the POST it would send is no longer the page's to send.
  const preflight = useRef<{ board: string; stop: AbortController } | null>(null);
  useEffect(() => {
    const p = preflight.current;
    if (p !== null && (p.board !== board || drafting)) {
      preflight.current = null;
      p.stop.abort();
    }
  }, [board, drafting]);

  const v = frame?.v ?? null;
  const due = board !== null && v !== null && !drafting && (last.current === null || last.current.board !== board || v - last.current.v >= AGAIN_AFTER_NS);
  useEffect(() => {
    if (!due || board === null || v === null || !life.current) return;
    const was = last.current;
    if (was !== null && was.board === board && v - was.v < AGAIN_AFTER_NS) return;
    const call = { board, v };
    last.current = call;
    const signal = life.current.signal;
    const stop = new AbortController();
    signal.addEventListener("abort", () => stop.abort(), { once: true });
    preflight.current = { board, stop };
    // A check let go sent nothing: the call is due again once the board is followed undrafted.
    const unsent = () => {
      if (last.current === call) last.current = was;
    };
    const [project, slug] = [shown!.projectName, shown!.slug];
    const path = `/v1/projects/${encodeURIComponent(project)}`;
    const tell = (words: string | null) => {
      if (now.current === board) setSaid(words === null ? null : { board, words });
    };
    void (async () => {
      try {
        // Whose the landing is: the generator's only while its state gives a starter of this slug.
        const state = await send("GET", `${path}/state`, {}, {}, stop.signal);
        const starter = state.status === 200 ? (state.body as StateAnswer | null)?.starter : null;
        // Eligible still, at the moment of sending: this board followed, and no draft open on it.
        const still = preflight.current?.stop === stop && now.current === board && !at.current.drafting;
        if (preflight.current?.stop === stop) preflight.current = null;
        if (!still) return unsent();
        if (!starter || starter.slug !== slug) return tell(null);
        const sent = await send("POST", `${path}/generate`, {}, {}, signal);
        if (sent.status < 200 || sent.status > 299) return tell(`The generator could not write this landing: ${refusal(sent)}.`);
        const answer = sent.body as { version?: unknown; none?: unknown; left_out?: unknown } | null;
        const version = versionOf(answer?.version);
        if (typeof answer?.none === "string") return tell(`The generator wrote nothing: ${answer.none}.`);
        // What a panel's 16 queries could not hold is said, and the board follows all the same.
        const left = Array.isArray(answer?.left_out) ? answer.left_out.filter((x): x is string => typeof x === "string") : [];
        tell(left.length > 0 ? `The generator left out what its panels could not hold: ${left.join("; ")}.` : null);
        const s = at.current.shown;
        if (version !== null && now.current === board && s && version > s.dashVersion) at.current.wrote();
      } catch (e) {
        if (stop.signal.aborted && !signal.aborted) return unsent();
        if (!cancelled(e)) tell("The generator could not be asked: the server did not answer.");
      }
    })();
  }, [due, board, v]); // eslint-disable-line react-hooks/exhaustive-deps

  return said !== null && said.board === board ? said.words : null;
}
