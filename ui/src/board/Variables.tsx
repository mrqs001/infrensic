// The board's variables: one menu each, in the order they are declared, above the panels.
//
// A variable's value for a frame is the address's, else any when the address says so, else its
// default, else any when it has `any: true`, else none: its panels then wait for a choice.
// Its list is its query's answer, `{ value, streams }` for label-values and `{ value, count }` for
// log-values, asked before the panels' questions and with the values of the variables it names.
// A value is kept when the list no longer has it, and said as far as the list can tell: not
// seen in this range, or not among the first values of a list cut short. A list that fails
// leaves the one before it, and says why.

import { useRef } from "react";
import type { BoardFrame } from "../dash/clock";
import { problemsUnder, type Dashboard, type Problem, type Query, type Variable } from "../dash/document";
import { at, list, text, u64 } from "../dash/figures";
import { bindingOf, filled, requestOf, variablesIn } from "../dash/request";
import { useLanded, useShown, type Landed } from "../dash/snapshots";
import { setValue } from "../state";
import { clock } from "../time";
import { Switcher } from "./Switcher";

const has = (record: Readonly<Record<string, string>>, name: string) => Object.prototype.hasOwnProperty.call(record, name);

/** A variable's value for a place: one value, any, or none yet. */
export function chosen(variable: Variable, place: { values: Readonly<Record<string, string>>; anys: readonly string[] }): { value: string } | "any" | null {
  if (has(place.values, variable.name)) return { value: place.values[variable.name] };
  if (variable.any === true && place.anys.includes(variable.name)) return "any";
  if (typeof variable.default === "string") return { value: variable.default };
  if (variable.any === true) return "any";
  return null;
}

/** The values and the anys a board's questions are asked with: each declared variable's, resolved. */
export function resolveVariables(variables: readonly Variable[] | undefined, place: { values: Readonly<Record<string, string>>; anys: readonly string[] }): { values: Record<string, string>; anys: string[] } {
  const values: Record<string, string> = {};
  const anys: string[] = [];
  for (const variable of variables ?? []) {
    const c = chosen(variable, place);
    if (c === "any") anys.push(variable.name);
    else if (c !== null) Object.defineProperty(values, variable.name, { value: c.value, enumerable: true, writable: true, configurable: true });
  }
  return { values, anys };
}

/** Every string of a value, however deep. */
function strings(value: unknown, out: string[] = []): string[] {
  if (typeof value === "string") out.push(value);
  else if (Array.isArray(value)) for (const v of value) strings(v, out);
  else if (typeof value === "object" && value !== null) for (const v of Object.values(value)) strings(v, out);
  return out;
}

/** "1 panel reads it.", "5 panels read it." */
function readers(doc: Dashboard, name: string): string {
  const n = doc.panels.filter((p) => strings(p.queries ?? []).some((s) => variablesIn(s).includes(name))).length;
  return n === 0 ? "No panel reads it." : n === 1 ? "1 panel reads it." : `${n} panels read it.`;
}

interface Listed {
  values: { value: string; n: bigint | null; unit: "stream" | "line" }[];
  truncated: boolean;
}

/** A list question's answer, as the menu lists it. */
function listOf(json: unknown, kind: string): Listed {
  const values = list(at(json, "values"))
    .map((v) => ({ value: text(at(v, "value")), n: u64(at(v, kind === "log-values" ? "count" : "streams")), unit: kind === "log-values" ? ("line" as const) : ("stream" as const) }))
    .filter((v): v is { value: string; n: bigint | null; unit: "stream" | "line" } => v.value !== null);
  return { values, truncated: at(json, "truncated") === true };
}

/**
 * The variables the bar offers: those a panel on the grid reads, and those an offered variable's
 * own query reads. A variable read only by drawer panels is set by what opens the drawer (a row,
 * a line, a part), and is not offered; one no panel reads stays, and says so. The document's
 * variables are untouched: each is resolved as before.
 */
function offered(doc: Dashboard): Set<string> {
  const variables = doc.variables ?? [];
  const reads = (value: unknown) => new Set(strings(value).flatMap(variablesIn));
  const inTheDrawer = (p: Dashboard["panels"][number]) => (p as { drawer?: unknown }).drawer === true;
  const onGrid = reads(doc.panels.filter((p) => !inTheDrawer(p)).map((p) => p.queries ?? []));
  const inDrawer = reads(doc.panels.filter(inTheDrawer).map((p) => p.queries ?? []));
  const shown = new Set(variables.filter((v) => onGrid.has(v.name) || !inDrawer.has(v.name)).map((v) => v.name));
  // What an offered variable's list depends on is offered too.
  for (let grew = true; grew; ) {
    grew = false;
    for (const v of variables) {
      if (shown.has(v.name) || !variables.some((o) => shown.has(o.name) && reads(o.query ?? {}).has(v.name))) continue;
      shown.add(v.name);
      grew = true;
    }
  }
  return shown;
}

export function Variables({ doc, frame, problems = [] }: { doc: Dashboard; frame: BoardFrame; problems?: readonly Problem[] }) {
  const variables = doc.variables ?? [];
  const shown = offered(doc);
  if (!variables.some((v) => shown.has(v.name))) return null;
  return (
    <div className="board-variables" role="group" aria-label="Variables">
      {variables.map((v, i) =>
        shown.has(v.name) ? <VariableMenu key={v.name} variable={v} order={-1000 + i} doc={doc} frame={frame} problems={problemsUnder([...problems], `/variables/${i}`)} /> : null,
      )}
    </div>
  );
}

const UNSET = /^\$([a-z_][a-z0-9_]*) is not given a value$/;

function VariableMenu({ variable, order, doc, frame, problems }: { variable: Variable; order: number; doc: Dashboard; frame: BoardFrame; problems: Problem[] }) {
  const { name } = variable;
  const choice = chosen(variable, frame);
  // Its list's question: its query, with the values of the variables it names.
  const kind = typeof variable.query?.kind === "string" ? variable.query.kind : "";
  const query: Query = { ...(variable.query as Record<string, unknown>), id: name, kind };
  const binding = kind === "label-values" || kind === "log-values" ? bindingOf(doc.schema, kind) : null;
  let url: string | null = null;
  let why: string | null = null;
  // What a list is of: this board, and the variable's query with the values it depends on. A
  // list of another choice of those is never offered under this one.
  let of: string | null = null;
  // The check stops a variable it found a problem in: its list is not asked, and its menu says why.
  if (problems.length > 0) why = problems.map((p) => p.why).join("; ");
  else if (binding === null) why = `A variable's values come from a label-values or log-values query, not ${kind || "a query of no kind"}.`;
  else {
    const put = filled(query, binding, frame.values, new Set(frame.anys));
    if ("why" in put) {
      const unset = UNSET.exec(put.why)?.[1];
      why = unset !== undefined ? `Choose a value for ${unset} first: these values depend on it.` : put.why;
    } else {
      const built = requestOf(binding, put.query, { from: frame.from, to: frame.to, v: frame.v, k: frame.k, stepS: null, overTime: false, project: frame.project, projectVersion: frame.projectVersion });
      if ("why" in built) why = built.why;
      else {
        url = built.url;
        of = JSON.stringify([frame.project, frame.slug, String(frame.dashVersion), String(frame.projectVersion), put.query], (_, v: unknown) => (typeof v === "bigint" ? `${v}n` : v));
      }
    }
  }
  const landed = useLanded(url, order);
  // The last list read of the same choices, kept while a newer one is read or when it fails, with the frame it was read at.
  const kept = useRef<{ url: string; of: string; at: { v: bigint; k: bigint }; listed: Listed; landed: Landed } | null>(null);
  // A new URL, or the same URL for another board or version (its list already landed), is kept anew.
  if (url !== null && of !== null && landed !== undefined && "json" in landed && (kept.current?.url !== url || kept.current.of !== of)) kept.current = { url, of, at: { v: frame.v, k: frame.k }, listed: listOf(landed.json, kind), landed };
  // A list of other choices (another value upstream, another board or version) is never offered
  // under these: it is let go, not held uncounted, and read again if they are chosen again.
  if (kept.current !== null && kept.current.of !== of) kept.current = null;
  const failed = url !== null && landed !== undefined && "refused" in landed ? landed.refused : null;
  const keptOf = kept.current !== null && kept.current.of === of ? kept.current : null;
  // The list the menu offers is counted against the board's bounds while it offers it, as a panel's snapshot is.
  useShown(keptOf?.url ?? null, keptOf?.landed ?? null);
  const listed = keptOf?.listed ?? null;
  const earlier = keptOf !== null && keptOf.url !== url ? `Listed at V ${clock(keptOf.at.v)}, K ${keptOf.at.k.toLocaleString("en-US")}: an earlier list, kept until this one is read.` : null;
  // The newest list is the one just read; one that failed leaves the one before it.
  const newest = kept.current !== null && kept.current.url === url ? kept.current.listed : null;
  const current = choice === null ? "choose a value" : choice === "any" ? "any" : choice.value;
  const value = choice !== null && choice !== "any" ? choice.value : null;
  let absent: string | null = null;
  if (value !== null && newest !== null && !newest.values.some((v) => v.value === value)) absent = newest.truncated ? `${value}: not among the first ${newest.values.length} values of this range` : `${value}: not seen in this range`;
  const choose = (next: { value: string } | "any", close: () => void) => {
    close();
    // Any is written only against a default: without one, it is the variable's own state.
    if (next === "any") setValue(name, typeof variable.default === "string" ? "any" : null);
    else setValue(name, next);
  };
  return (
    <Switcher testId={`variable-${name}`} title={`What ${variable.title ?? name} is`} label={<>{variable.title ?? name}: <span className="variable-value">{current}</span></>}>
      {(close) => (
        <div className="variable-menu" role="group" aria-label={`Values of ${name}`}>
          {why !== null && <p className="menu-note">{why}</p>}
          {failed !== null && <p className="menu-note problem">{failed}</p>}
          {earlier !== null && <p className="menu-note">{earlier}</p>}
          {absent !== null && <p className="menu-note">{absent}</p>}
          {url !== null && landed === undefined && listed === null && <p className="menu-note">Reading its values.</p>}
          <ul>
            {variable.any === true && (
              <li>
                <button type="button" className="menu-option" aria-pressed={choice === "any"} onClick={() => choose("any", close)}>
                  any
                </button>
              </li>
            )}
            {(listed?.values ?? []).map((v) => (
              <li key={v.value}>
                <button type="button" className="menu-option" aria-label={v.value} aria-pressed={v.value === value} onClick={() => choose({ value: v.value }, close)}>
                  <span className="option-value">{v.value}</span>
                  {v.n !== null && <span className="option-count">{`${v.n} ${v.unit}${v.n === 1n ? "" : "s"}`}</span>}
                </button>
              </li>
            ))}
          </ul>
          <p className="menu-note">{readers(doc, name)}</p>
        </div>
      )}
    </Switcher>
  );
}
