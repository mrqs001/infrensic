// What a type reads from its snapshot: a figure, with the words of a request that has no answer;
// and a figure's options, guarded, so that a type never reads a field of the wrong shape.

import { byUnit } from "../format";
import type { Edge, PartState } from "../types";
import type { Figure } from "./document";
import { at, f64, list, read, share, type Answer, type Reading } from "./figures";
import { WORD } from "./palette";
import type { Answered, Snapshot } from "./registry";

/**
 * The key of the map's request among a snapshot's own, for a type that needs the parts. It is no
 * query id a document can give (a name begins with a letter or a digit), so it never stands for one.
 */
export const MAP = "@map";

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);

/**
 * A number of the document's view, as the calculations read it: a number, or a whole number past
 * 2^53, which the view gives as a BigInt, as the number nearest it. Null for anything else. The
 * document's own text is not changed: this is what is read from it.
 */
export function numberOf(value: unknown): number | null {
  return typeof value === "number" ? value : typeof value === "bigint" ? Number(value) : null;
}

/** A figure as the dashboard's schema has it, or why it is not one. Its value is all that is required. */
export function figureOf(raw: unknown, at: string): Figure | string {
  if (!isObject(raw)) return `${at} is not a figure`;
  const value = raw.value;
  if (!isObject(value)) return `${at} has no value to read`;
  if (typeof value.query === "string") {
    if (value.field !== undefined && typeof value.field !== "string") return `${at}'s field is not text`;
    if (value.reduce !== undefined && value.reduce !== "sum" && value.reduce !== "one") return `${at}'s reduce is neither sum nor one`;
  } else if (!(Array.isArray(value.ratio) && value.ratio.length === 2 && value.ratio.every((s) => typeof s === "string"))) {
    return `${at}'s value names neither a query nor a ratio of two`;
  }
  const thresholds: Record<string, number> = {};
  for (const key of ["slow_above", "failing_above"]) {
    if (raw[key] === undefined) continue;
    const n = numberOf(raw[key]);
    if (n === null) return `${at}'s ${key} is not a number`;
    thresholds[key] = n;
  }
  for (const key of ["unit", "label"]) if (raw[key] !== undefined && typeof raw[key] !== "string") return `${at}'s ${key} is not text`;
  return { ...raw, ...thresholds } as unknown as Figure;
}

/** The answers of a snapshot that are answers, as the figure reader takes them. */
export function answersOf(snapshot: Snapshot): Record<string, Answer> {
  const out: Record<string, Answer> = {};
  for (const [id, a] of Object.entries(snapshot.answers)) if ("answer" in a) out[id] = a.answer;
  return out;
}

/** What a request that has no answer says instead. */
export function saidOf(a: Answered): string | null {
  if ("answer" in a) return null;
  if ("refused" in a) return a.refused;
  if ("stopped" in a) return a.stopped;
  return a.waiting;
}

/** The ids of the queries a figure reads. */
export function queriesOf(figure: Figure): string[] {
  return "query" in figure.value ? [figure.value.query] : figure.value.ratio.map((side) => side.split(".")[0]);
}

/**
 * A figure at the snapshot's V. When a query it reads has no answer, the figure has no value,
 * and says what that request said: the server's refusal, the check's problem, or the variable it waits for.
 */
export function readFigure(figure: Figure, snapshot: Snapshot): Reading {
  return unanswered(figure, snapshot) ?? read(figure, answersOf(snapshot), snapshot.v);
}

/** Why a figure's queries have no answer to read, when one of them has none: the request's own words. */
function unanswered(figure: Figure, snapshot: Snapshot): Reading | null {
  for (const id of queriesOf(figure)) {
    const a = snapshot.answers[id];
    const said = a === undefined ? null : saidOf(a);
    if (said !== null) return { value: null, state: "unknown", incomplete: "refused" in a, why: said };
  }
  return null;
}

/**
 * A ring's share at the snapshot's V: the figure over its whole, on one basis, with the figure's
 * state (figures.ts's share). A query either reads that has no answer says its request's words.
 */
export function readShare(figure: Figure, of: Figure | number | bigint, snapshot: Snapshot): Reading {
  const missing = unanswered(figure, snapshot) ?? (typeof of === "object" ? unanswered(of, snapshot) : null);
  if (missing !== null) return missing;
  return share(figure, of, answersOf(snapshot), snapshot.v);
}

/** What a threshold says beside a figure that has one: "slow, over 1.00 s", or "fine, at most 1.00 s". */
export function stated(reading: Reading, figure: Figure): string | null {
  if (reading.value === null) return null;
  const [slow, failing] = [figure.slow_above, figure.failing_above];
  if (typeof slow !== "number" && typeof failing !== "number") return null;
  const word = WORD[reading.state];
  if (reading.state === "failing" && typeof failing === "number") return `${word}, over ${byUnit(failing, figure.unit)}`;
  if (reading.state === "slow" && typeof slow === "number") return `${word}, over ${byUnit(slow, figure.unit)}`;
  const lowest = typeof slow === "number" ? slow : (failing as number);
  return `${word}, at most ${byUnit(lowest, figure.unit)}`;
}

/** The parts on the map at a snapshot's V, from its own map answer: each part's state, the map's edges, and how far back a connection counts. */
export interface PartsAt {
  parts: PartState[];
  edges: Edge[];
  lookbackS: number;
}

/** The map of a snapshot, as its own request was answered; or why it has none: the request's words. */
export function partsOf(snapshot: Snapshot): PartsAt | { why: string } {
  const answered = snapshot.answers[MAP];
  if (answered === undefined) return { why: "this panel did not ask for the map" };
  const said = saidOf(answered);
  if (said !== null || !("answer" in answered)) return { why: `the map could not be read: ${said ?? ""}` };
  const json = answered.answer.json;
  const url = snapshot.requests.find((r) => r.query === MAP)?.url ?? null;
  const asked = url === null ? null : Number(new URL(url, "http://page.invalid").searchParams.get("lookback_s"));
  return {
    parts: list(at(json, "parts")) as unknown as PartState[],
    edges: list(at(json, "graph", "edges")) as unknown as Edge[],
    lookbackS: f64(at(json, "lookback_s")) ?? (asked !== null && Number.isFinite(asked) ? asked : 300),
  };
}

/**
 * What the check said under a part of the options of a snapshot's panel, `at` such as `/figure`
 * or `/tiles/2`: its words, joined, or null when it said nothing there. A type says them where
 * they are, in place of what they refuse.
 */
export function checkedAt(snapshot: Snapshot, at: string): string | null {
  const said = (snapshot.problems ?? [])
    .filter((p) => {
      const rest = /^\/panels\/\d+\/options(.*)$/.exec(p.at)?.[1];
      return rest !== undefined && (rest === at || rest.startsWith(`${at}/`));
    })
    .map((p) => p.why);
  return said.length === 0 ? null : said.join("; ");
}

/** A figure the check refused, at `at` under its panel's options: no value, and the check's words. */
export function refusedAt(snapshot: Snapshot, at: string): Reading | null {
  const why = checkedAt(snapshot, at);
  return why === null ? null : { value: null, state: "unknown", incomplete: false, why };
}
