// How a panel asks: one question in flight at a time.
//
// A question is `what` is asked (the reader's choices: range, V, K, filters, selection) and the
// refresh it is asked at. When `what` changes, the question in flight is superseded: it is
// cancelled, and its answer, if it comes all the same, is dropped. When only the refresh
// changes, the question in flight is let finish and shown, then the newest refresh is asked
// once: refreshes never stack behind a slow answer, and a slow panel still shows something.
//
// Each answer is kept with what it answers: its question, its refresh, and `of`, the frame (range,
// V and K) it was asked by. An answer of an earlier frame than the page's is drawn on that frame
// and says so (`heldOf`): no figure sits under a V and K it does not answer.

import { useEffect, useRef, useState } from "react";
import { ApiError, cancelled } from "./api";
import type { Frame } from "./state";
import { clock } from "./time";

export interface Asked<T, F = Frame> {
  answer: T | null;
  /** What the answer shown was asked by: the `of` given with its question, null when none was. */
  of: F | null;
  problem: string | null;
  /** The status the server refused with, when it did. */
  status: number | null;
  /** A question is in flight. */
  busy: boolean;
  /** The answer shown is of the question and the refresh wanted now, not an earlier one kept on screen meanwhile. */
  current: boolean;
  /** The answer shown is of the question wanted now, if perhaps of an earlier refresh of it. */
  asked: boolean;
}

interface Flight<F> {
  what: string;
  refresh: string;
  of: F | null;
  controller: AbortController;
}

function said(e: unknown): string {
  return e instanceof ApiError || e instanceof Error ? e.message : String(e);
}

interface Shown<T, F> {
  answer: T | null;
  problem: string | null;
  status: number | null;
  what: string | null;
  refresh: string | null;
  of: F | null;
}

/** `ask` is null while the question cannot be asked yet. `of` is what it is asked by, kept with its answer: the frame, for most. */
export function useAnswer<T, F = Frame>(ask: ((signal: AbortSignal) => Promise<T>) | null, what: string, refresh = "", of?: F): Asked<T, F> {
  const [shown, setShown] = useState<Shown<T, F>>({ answer: null, problem: null, status: null, what: null, refresh: null, of: null });
  const [busy, setBusy] = useState(false);
  const flight = useRef<Flight<F> | null>(null);
  const answered = useRef<{ what: string; refresh: string } | null>(null);
  const wanted = useRef({ ask, what, refresh, of });
  wanted.current = { ask, what, refresh, of };

  const start = useRef(() => {
    const { ask, what, refresh, of } = wanted.current;
    if (!ask) return;
    const mine: Flight<F> = { what, refresh, of: of ?? null, controller: new AbortController() };
    flight.current = mine;
    setBusy(true);
    const land = (answer: T | null, problem: unknown) => {
      // Superseded while it flew: dropped.
      if (flight.current !== mine) return;
      flight.current = null;
      answered.current = { what: mine.what, refresh: mine.refresh };
      setShown({ answer, problem: problem === null ? null : said(problem), status: problem instanceof ApiError ? problem.status : null, what: mine.what, refresh: mine.refresh, of: mine.of });
      const now = wanted.current;
      // A newer refresh of the same question waited for this one: asked now, once.
      if (now.ask && now.what === mine.what && now.refresh !== mine.refresh) start.current();
      else setBusy(false);
    };
    ask(mine.controller.signal).then(
      (answer) => land(answer, null),
      (e: unknown) => {
        if (!cancelled(e)) land(null, e ?? "failed");
      },
    );
  });

  useEffect(() => {
    const f = flight.current;
    if (!ask) {
      if (f) {
        f.controller.abort();
        flight.current = null;
        setBusy(false);
      }
      return;
    }
    if (f) {
      if (f.what === what) return;
      f.controller.abort();
      flight.current = null;
    } else if (answered.current?.what === what && answered.current.refresh === refresh) return;
    start.current();
  }, [ask === null, what, refresh]); // eslint-disable-line react-hooks/exhaustive-deps

  useEffect(
    () => () => {
      flight.current?.controller.abort();
      flight.current = null;
      answered.current = null;
    },
    [],
  );

  return { answer: shown.answer, of: shown.of, problem: shown.problem, status: shown.status, busy, current: shown.what === what && shown.refresh === refresh, asked: shown.what === what };
}

/** Two frames are one when they are of one question and one refresh: one range, V and K. */
function sameFrame(a: Frame, b: Frame): boolean {
  return a.what === b.what && a.refresh === b.refresh;
}

/**
 * The frame a panel's answer is to be shown on, and what to say of it: the page's frame when the
 * answer is of it, or not yet given; else the earlier frame it answers, with its V and K in words.
 */
export function heldOf(asked: { of: Frame | null }, frame: Frame): { at: Frame; held: string | null } {
  const of = asked.of;
  if (!of || sameFrame(of, frame)) return { at: frame, held: null };
  return { at: of, held: `Of V ${clock(of.v)}, K ${of.k.toLocaleString("en-US")}: an earlier answer, kept until the page's is read.` };
}
