// `bars`: ranked bars, as a list.
//
// - An app series gives each line's value at V's step. Log stats give each group's value over
//   the range, of its only aggregate, or of the one its query's `sort` names.
// - A ranking is the server's: with a `sort`, the answer's order is kept. With none, a complete
//   answer is ranked here by its values; one cut short keeps the answer's order, which is by
//   name, and says so.
// - The query's `limit` and the panel's are two things: 20 asked and 6 shown says "14 more".
// - Over `slow_above` or `failing_above`, a bar wears that state, with its icon and its word;
//   under them it is fine. With no threshold, bars are in ink, or violet when the panel's tone
//   is `traffic`.
// - A range that begins before the server's retention has no totals, and shows no bars.

import { CheckField, NumberField, TextField } from "../board/fields";
import { useEffect, useMemo } from "react";
import { StateIcon } from "../board/StateIcon";
import type { Query } from "../dash/document";
import { at, list, text, u64, type State } from "../dash/figures";
import { linesOf, sortOf, valueAt } from "../dash/lines";
import { WORD, type Tone } from "../dash/palette";
import { numberOf, saidOf } from "../dash/readings";
import type { OptionsProps, PanelType, RenderProps, Snapshot } from "../dash/registry";
import { SCHEMAS } from "../dash/schemas.gen";
import { byUnit, count, plain } from "../format";

export interface BarsOptions {
  unit?: string;
  limit: number;
  slow_above?: number;
  failing_above?: number;
  tone?: "traffic";
}

/** Bars shown when the panel names no limit. */
const SHOWN = 10;

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);

function options(raw: unknown): { options: BarsOptions } | { why: string } {
  const o = raw === undefined ? {} : raw;
  if (!isObject(o)) return { why: "bars' options are an object" };
  if (o.unit !== undefined && typeof o.unit !== "string") return { why: "its unit is not text" };
  const limit = numberOf(o.limit);
  if (o.limit !== undefined && !(limit !== null && Number.isInteger(limit) && limit >= 1)) return { why: "its limit is not a whole number of at least 1" };
  for (const key of ["slow_above", "failing_above"]) if (o[key] !== undefined && numberOf(o[key]) === null) return { why: `its ${key} is not a number` };
  if (o.tone !== undefined && o.tone !== "traffic") return { why: "its tone is not traffic" };
  return { options: { unit: o.unit as string | undefined, limit: limit ?? SHOWN, slow_above: numberOf(o.slow_above) ?? undefined, failing_above: numberOf(o.failing_above) ?? undefined, tone: o.tone as "traffic" | undefined } };
}

interface Bar {
  key: string;
  name: string;
  value: number | null;
  /** What it says where it has no value. */
  why: string | null;
  count: boolean;
}

/** The plural of what a query's groups are of: "routes" for attr.route. */
function nounOf(query: Query): string {
  const by = Array.isArray(query.by) && typeof query.by[0] === "string" ? (query.by[0] as string) : null;
  if (by === null) return "groups";
  const word = by.slice(by.lastIndexOf(".") + 1) || by;
  if (/(s|x|z|ch|sh)$/.test(word)) return `${word}es`;
  if (/[^aeiou]y$/.test(word)) return `${word.slice(0, -1)}ies`;
  return `${word}s`;
}

/**
 * A query's bars, in the order they are shown, and what its answer could not give; and, with
 * bars, what they are values of (`basis`: its kind, and its aggregate or function) and whether
 * they are ranked least first.
 */
function barsOf(snapshot: Snapshot, query: Query, many: boolean): { bars: Bar[]; notes: string[]; basis?: string; least?: boolean } {
  const answered = snapshot.answers[query.id];
  if (answered === undefined) return { bars: [], notes: [] };
  const said = saidOf(answered);
  if (said !== null || !("answer" in answered)) return { bars: [], notes: [many ? `${query.id}: ${said}` : (said ?? "")] };
  const answer = answered.answer;
  const sort = sortOf(query);
  let field: string | null = null;
  if (answer.kind === "log-stats") {
    const aggs = list(at(answer.json, "aggs"))
      .map(text)
      .filter((x): x is string => x !== null);
    field = sort !== null && aggs.includes(sort.agg) ? sort.agg : aggs.length === 1 ? aggs[0] : null;
    if (field === null) return { bars: [], notes: [`name the aggregate the bars read: give the query a sort by one of ${aggs.join(", ")}`] };
    // Totals of a range the server no longer holds whole are not known.
    const [held, from] = [u64(at(answer.json, "available_from")), u64(at(answer.json, "from"))];
    if (held !== null && from !== null && held > from) return { bars: [], notes: ["rows before the server's retention are gone: the range's total is not known"] };
  }
  const read = linesOf(answer, field);
  if ("why" in read) return { bars: [], notes: [read.why] };
  const counted = field !== null && /^count/.test(field);
  const bars = read.lines.map((line): Bar => {
    const by = Array.isArray(query.by) ? (query.by as unknown[]).filter((b): b is string => typeof b === "string") : [];
    const values = by.length > 0 ? by.map((b) => line.labels[b]).filter((x): x is string => x !== undefined) : Object.keys(line.labels).sort().map((k) => line.labels[k]);
    const name = [...(many ? [query.id] : []), ...values].join(" ") || (typeof query.name === "string" ? query.name : query.id);
    if (answer.kind === "log-stats") return { key: `${query.id}\u0000${line.key}`, name, value: line.whole, why: line.whole === null ? "no value" : null, count: counted };
    const at = valueAt(line, snapshot.v);
    return { key: `${query.id}\u0000${line.key}`, name, value: typeof at === "number" ? at : null, why: at === null ? "no value" : typeof at === "object" ? "V is outside the times this answer has" : null, count: false };
  });
  const notes = [...read.notes.filter((n) => n !== "the answer was cut short")];
  const cut = at(answer.json, "truncated") === true;
  const noun = nounOf(query);
  // The server's ranking, kept; a complete answer with none is ranked here; one cut short with none is the first by name.
  if (cut && sort !== null) notes.unshift(`More ${noun} than shown: the answer was cut at ${bars.length.toLocaleString("en-US")}.`);
  else if (cut) notes.unshift(`These are the first ${bars.length.toLocaleString("en-US")} ${noun} by name, not the largest: give the query a sort.`);
  else if (sort === null) bars.sort((a, b) => (b.value ?? -Infinity) - (a.value ?? -Infinity));
  return { bars, notes, basis: `${answer.kind} ${field ?? answer.fn ?? "rate"}`, least: sort !== null && !sort.desc };
}

function Bars({ snapshot, options: given, drew }: RenderProps) {
  const o = given as BarsOptions;
  const read = useMemo(() => {
    const queries = (snapshot.panel.queries ?? []).map((q) => snapshot.requests.find((r) => r.query === q.id)?.effective ?? q);
    const all = queries.map((q) => barsOf(snapshot, q, queries.length > 1));
    const notes = [...new Set(all.flatMap((a) => a.notes))];
    const ranked = all.filter((a) => a.bars.length > 0);
    if (ranked.length < 2) return { bars: all.flatMap((a) => a.bars), notes, shown: all.flatMap((a) => a.bars).slice(0, o.limit) };
    // Values of one kind and aggregate are one ranking, then cut at the panel's limit; others are
    // not comparable, so each query is its own ranking, cut at the limit on its own.
    if (new Set(ranked.map((a) => a.basis)).size > 1) return { bars: all.flatMap((a) => a.bars), notes, shown: all.flatMap((a) => a.bars.slice(0, o.limit)) };
    const least = ranked.every((a) => a.least);
    const none = least ? Infinity : -Infinity;
    const bars = all.flatMap((a) => a.bars).sort((a, b) => (least ? (a.value ?? none) - (b.value ?? none) : (b.value ?? none) - (a.value ?? none)));
    return { bars, notes, shown: bars.slice(0, o.limit) };
  }, [snapshot, o.limit]);
  const shown = read.shown;
  const more = read.bars.length - shown.length;
  const top = Math.max(0, ...shown.map((b) => b.value ?? 0));
  const threshold = typeof o.slow_above === "number" || typeof o.failing_above === "number";
  const stateOf = (v: number): State => (typeof o.failing_above === "number" && v > o.failing_above ? "failing" : typeof o.slow_above === "number" && v > o.slow_above ? "slow" : "fine");
  const toneOf = (b: Bar): Tone => (b.value === null ? "unknown" : threshold ? stateOf(b.value) : o.tone === "traffic" ? "traffic" : "ink");
  const write = (b: Bar) => (b.value === null ? (b.why ?? "no value") : o.unit !== undefined ? byUnit(b.value, o.unit) : b.count ? count(b.value) : plain(b.value));

  const values = shown.filter((b) => b.value !== null).length;
  const saying = JSON.stringify(read.notes);
  useEffect(() => drew({ values, said: JSON.parse(saying) as string[] }), [values, saying, drew]);
  return (
    <div className="bars">
      {shown.length > 0 && (
        <ol className="bar-list">
          {shown.map((b) => {
            const tone = toneOf(b);
            const state = threshold && b.value !== null ? stateOf(b.value) : null;
            return (
              <li key={b.key} className="bar" data-bar={b.name} data-value={b.value === null ? undefined : String(b.value)} data-tone={tone} data-state={state ?? undefined} tabIndex={0}>
                <span className="bar-name">{b.name}</span>
                <span className="bar-track">{b.value !== null && <span className="bar-fill" style={{ width: `${top > 0 ? Math.max(0, (b.value / top) * 100) : 0}%` }} />}</span>
                <span className="bar-value">
                  {state !== null && <StateIcon state={state} />}
                  {write(b)}
                  {state !== null && (
                    <>
                      {" "}
                      <span className="bar-word">{WORD[state]}</span>
                    </>
                  )}
                </span>
              </li>
            );
          })}
        </ol>
      )}
      {more > 0 && <p className="bars-more">{`${more.toLocaleString("en-US")} more`}</p>}
      {read.bars.length === 0 && read.notes.length === 0 && <p className="bars-note">The answer has no group in this range.</p>}
      {read.notes.length > 0 && (
        <ul className="notes">
          {read.notes.map((n) => (
            <li key={n}>{n}</li>
          ))}
        </ul>
      )}
    </div>
  );
}

/** The side editor's form: the unit, how many bars, their thresholds, or their tone. */
function BarsForm({ panel, onPanel }: OptionsProps) {
  const raw = (isObject(panel.options) ? panel.options : {}) as Record<string, unknown>;
  return (
    <>
      <TextField label="Unit" at="/options/unit" value={raw.unit} onSet={onPanel} help="The unit values are shown in." />
      <NumberField label="Bars shown" at="/options/limit" value={raw.limit} whole onSet={onPanel} help={`At most this many bars, 1 to 100: ${SHOWN} when empty. The query's own limit is how many are asked.`} />
      <NumberField label="Slow above" at="/options/slow_above" value={raw.slow_above} onSet={onPanel} help="A bar over this wears the slow state." />
      <NumberField label="Failing above" at="/options/failing_above" value={raw.failing_above} onSet={onPanel} help="A bar over this wears the failing state." />
      <CheckField label="Traffic" at="/options/tone" checked={raw.tone === "traffic"} on="traffic" onSet={onPanel} help="Requests and people, drawn in violet. Only with no threshold." />
    </>
  );
}

const schema = SCHEMAS["infrensic.dashboard/1"].panels.bars;

export const bars: PanelType = {
  name: "bars",
  schema: { title: schema.title, description: schema.description },
  reads: ["app-series", "log-stats"],
  options,
  overTime: () => false,
  needsParts: false,
  starter: () => ({ options: { limit: 6 }, queries: [{ id: "a", kind: "log-stats", by: ["attr.route"], agg: ["count"], sort: "count:desc", limit: 20 }], w: 6, h: 5 }),
  Render: Bars,
  Options: BarsForm,
};
