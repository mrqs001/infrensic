// The side editor's fields. Each edits one value of its panel, at a JSON pointer under the panel
// ("/options/figure/unit"), and says the check's problems at that pointer under itself. A value
// emptied is taken out of the document, never written as "".
//
// - `FigureField`: one value at V, of a query or the ratio of two, with its unit, label,
//   thresholds or tone, and per_second.
// - `QueryField`: a query, built from its kind's query schema, each property's description its
//   help, and the project's metric names as suggestions.
// - `ConditionsField`: a list of conditions, or of any words a query lists (`by`, `agg`).
// - `NumberField`: a number, or a `$variable` that holds one.
// - `PartsField`: one of the project's parts.

import { LosslessNumber, isLosslessNumber } from "lossless-json";
import { createContext, useContext, useEffect, useId, useState, type ReactNode } from "react";
import type { Figure, Problem, Query } from "../dash/document";
import { keysOf, parseTree, sameTree, type Tree } from "../dash/lossless";
import { readNumber } from "../numbers";
import type { QuerySchema } from "../dash/schemas.gen";
import type { Project } from "../types";

/** A pointer under the panel, and the value to put there: undefined takes it out. */
export type OnSet = (pointer: string, value: unknown) => void;

interface Fields {
  /** The panel's own pointer in the document: "/panels/3". */
  base: string;
  /** The panel's text, as its tree writes it: what a number field shows is the token there, not its value read as a JavaScript number. */
  json?: string;
  /** The check's problems under the panel. */
  problems: Problem[];
  /** Pointers a field says its problems at, so that the rest are said once, below the fields. */
  claimed: Set<string>;
}

export const FieldsContext = createContext<Fields>({ base: "", problems: [], claimed: new Set() });

/** The check's problems at one pointer under the panel, said under the field there. */
export function Said({ at }: { at: string }) {
  const { base, problems, claimed } = useContext(FieldsContext);
  const pointer = `${base}${at}`;
  claimed.add(pointer);
  const here = problems.filter((p) => p.at === pointer);
  if (here.length === 0) return null;
  return (
    <>
      {here.map((p) => (
        <p key={p.why} className="field-problem" data-problem={p.at}>
          {p.why}
        </p>
      ))}
    </>
  );
}

/** The problems no field said: below the fields, each with its pointer. */
export function Unsaid() {
  const { problems, claimed } = useContext(FieldsContext);
  const rest = problems.filter((p) => !claimed.has(p.at));
  if (rest.length === 0) return null;
  return (
    <ul className="editor-problems" aria-label="What the check found in this panel">
      {rest.map((p) => (
        <li key={`${p.at} ${p.why}`}>
          {p.why} <span className="quiet">({p.at})</span>
        </li>
      ))}
    </ul>
  );
}

function Row({ label, at, help, children, id }: { label: string; at: string; help?: string; children: (ids: { id: string; help?: string }) => ReactNode; id?: string }) {
  const made = useId();
  const field = id ?? made;
  const helpId = help ? `${field}-help` : undefined;
  return (
    <div className="field">
      <label htmlFor={field}>{label}</label>
      {children({ id: field, help: helpId })}
      {help && (
        <p className="field-help" id={helpId}>
          {help}
        </p>
      )}
      <Said at={at} />
    </div>
  );
}

/** Words: empty takes the value out, unless the value is required, when it is kept empty for the check to say why. */
export function TextField({ label, at, value, onSet, help, suggest, required = false }: { label: string; at: string; value: unknown; onSet: OnSet; help?: string; suggest?: readonly string[]; required?: boolean }) {
  const list = useId();
  return (
    <Row label={label} at={at} help={help}>
      {({ id, help: described }) => (
        <>
          <input id={id} type="text" value={typeof value === "string" ? value : ""} aria-describedby={described} list={suggest && suggest.length > 0 ? list : undefined} autoComplete="off" spellCheck={false} aria-required={required || undefined} onChange={(e) => onSet(at, e.target.value === "" && !required ? undefined : e.target.value)} />
          {suggest && suggest.length > 0 && (
            <datalist id={list}>
              {suggest.map((s) => (
                <option key={s} value={s} />
              ))}
            </datalist>
          )}
        </>
      )}
    </Row>
  );
}

const VARIABLE = /^\$[a-z_][a-z0-9_]{0,31}$/;

/**
 * What a number field's text is: nothing, a number, a variable, or none of these. A number is the
 * token typed, as JSON writes a number (`.5` is `0.5`, `007` is `7`): the document holds the
 * digits shown, and `9007199254740993` is not rounded on its way to the draft.
 */
function readNumberText(text: string, whole: boolean, variable: boolean): { value: LosslessNumber | string | undefined } | null {
  const t = text.trim();
  if (t === "") return { value: undefined };
  if (variable && VARIABLE.test(t)) return { value: t };
  const m = /^(-?)(\d+\.?\d*|\.\d+)([eE][+-]?\d+)?$/.exec(t);
  if (!m) return null;
  const n = Number(t);
  if (!Number.isFinite(n) || (whole && !Number.isInteger(n))) return null;
  const [int, frac = ""] = m[2].split(".");
  return { value: new LosslessNumber(`${m[1]}${int.replace(/^0+(?=\d)/, "") || "0"}${frac === "" ? "" : `.${frac}`}${m[3] ?? ""}`) };
}

const shown = (value: unknown): string =>
  isLosslessNumber(value) ? value.value : typeof value === "number" || typeof value === "bigint" ? String(value) : typeof value === "string" ? value : "";

/** Whether two values of a field are one: tokens by their exact decimal value, `1.0` and `1` alike; a token and a number by the number it reads to. */
const same = (a: unknown, b: unknown) => {
  if (isLosslessNumber(a) && isLosslessNumber(b)) return sameTree(a, b);
  const read = (v: unknown) => (isLosslessNumber(v) ? String(readNumber(v.value)) : shown(v));
  return read(a) === read(b);
};

/** The last panel text read for its tokens, and its tree: every field of one form reads the same text. */
let lastRead: { json: string; tree: Tree | null } | null = null;

/** The number token at a pointer under the panel, as its text holds it; undefined where it holds no number. */
function tokenAt(json: string | undefined, at: string): LosslessNumber | undefined {
  if (json === undefined) return undefined;
  if (lastRead?.json !== json) {
    const parsed = parseTree(json);
    lastRead = { json, tree: "tree" in parsed ? parsed.tree : null };
  }
  let node: Tree | undefined = lastRead.tree ?? undefined;
  for (const key of keysOf(at)) {
    if (Array.isArray(node)) node = /^\d+$/.test(key) ? node[Number(key)] : undefined;
    else if (typeof node === "object" && node !== null && !isLosslessNumber(node)) node = Object.prototype.hasOwnProperty.call(node, key) ? node[key] : undefined;
    else return undefined;
  }
  return isLosslessNumber(node) ? node : undefined;
}

/**
 * A number, or a `$variable` that holds one when `variable` is set. Text that is neither is kept
 * in the field, said, and not put in the document. A number is shown as the document's token,
 * `9007199254740993e0` as written, never as the JavaScript number `value` reads to.
 */
export function NumberField({ label, at, value: given, onSet, help, whole = false, variable = false, required = false }: { label: string; at: string; value: unknown; onSet: OnSet; help?: string; whole?: boolean; variable?: boolean; required?: boolean }) {
  const { json } = useContext(FieldsContext);
  const value = tokenAt(json, at) ?? given;
  const [text, setText] = useState(shown(value));
  // The document moved under the field (another edit, a drag): the field follows it.
  useEffect(() => {
    const read = readNumberText(text, whole, variable);
    if (read === null || !same(read.value, value)) setText(shown(value));
  }, [shown(value)]); // eslint-disable-line react-hooks/exhaustive-deps
  const read = readNumberText(text, whole, variable);
  const wrong = read === null || (required && read.value === undefined);
  const what = `${whole ? "a whole number" : "a number"}${variable ? ", or a $variable that holds one" : ""}`;
  return (
    <Row label={label} at={at} help={help}>
      {({ id, help: described }) => (
        <>
          <input
            id={id}
            type="text"
            inputMode={variable ? "text" : "decimal"}
            value={text}
            aria-describedby={described}
            aria-invalid={wrong || undefined}
            autoComplete="off"
            spellCheck={false}
            onChange={(e) => {
              setText(e.target.value);
              const next = readNumberText(e.target.value, whole, variable);
              if (next !== null && !(required && next.value === undefined)) onSet(at, next.value);
            }}
          />
          {wrong && <p className="field-problem">This is not put in the document: write {what}.</p>}
        </>
      )}
    </Row>
  );
}

/** One of a list of values; the blank choice, when given, takes the value out. */
export function SelectField({ label, at, value, choices, onSet, help, blank }: { label: string; at: string; value: unknown; choices: readonly (readonly [string, string])[]; onSet: OnSet; help?: string; blank?: string }) {
  const current = typeof value === "string" ? value : "";
  const known = choices.some(([v]) => v === current);
  return (
    <Row label={label} at={at} help={help}>
      {({ id, help: described }) => (
        <select id={id} value={current} aria-describedby={described} onChange={(e) => onSet(at, e.target.value === "" ? undefined : e.target.value)}>
          {(blank !== undefined || current === "") && <option value="">{blank ?? "Choose one"}</option>}
          {!known && current !== "" && <option value={current}>{current}</option>}
          {choices.map(([v, words]) => (
            <option key={v} value={v}>
              {words}
            </option>
          ))}
        </select>
      )}
    </Row>
  );
}

/** A choice that is on or off: off takes the value out. */
export function CheckField({ label, at, checked, on, onSet, help }: { label: string; at: string; checked: boolean; on: unknown; onSet: OnSet; help?: string }) {
  const id = useId();
  return (
    <div className="field field-check">
      <input id={id} type="checkbox" checked={checked} aria-describedby={help ? `${id}-help` : undefined} onChange={(e) => onSet(at, e.target.checked ? on : undefined)} />
      <label htmlFor={id}>{label}</label>
      {help && (
        <p className="field-help" id={`${id}-help`}>
          {help}
        </p>
      )}
      <Said at={at} />
    </div>
  );
}

/** A list of conditions, or of words a query lists: one field each, each said at its own place. An empty list is taken out. */
export function ConditionsField({ label, at, value, onSet, help, one = "condition" }: { label: string; at: string; value: unknown; onSet: OnSet; help?: string; one?: string }) {
  const items = Array.isArray(value) ? value.map((v) => (typeof v === "string" ? v : String(v))) : [];
  const set = (next: string[]) => onSet(at, next.length === 0 ? undefined : next);
  return (
    <fieldset className="field field-list">
      <legend>{label}</legend>
      {help && <p className="field-help">{help}</p>}
      {items.map((item, i) => (
        <div className="field-item" key={i}>
          <input type="text" aria-label={`${label}, ${one} ${i + 1}`} value={item} autoComplete="off" spellCheck={false} onChange={(e) => set(items.map((v, j) => (j === i ? e.target.value : v)))} />
          <button type="button" className="quiet-button" aria-label={`Remove ${one} ${i + 1}`} onClick={() => set(items.filter((_, j) => j !== i))}>
            Remove
          </button>
          <Said at={`${at}/${i}`} />
        </div>
      ))}
      <button type="button" className="quiet-button" onClick={() => onSet(at, [...items, ""])}>
        Add a {one}
      </button>
      <Said at={at} />
    </fieldset>
  );
}

/** One of the project's parts; the blank choice takes it out when `blank` is given. */
export function PartsField({ label, at, value, project, onSet, help, blank }: { label: string; at: string; value: unknown; project: Project; onSet: OnSet; help?: string; blank?: string }) {
  return <SelectField label={label} at={at} value={value} choices={project.parts.map((p) => [p.id, p.title ? `${p.title} (${p.id})` : p.id] as const)} onSet={onSet} help={help} blank={blank} />;
}

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);

/** One figure: one value at V, of one query or the ratio of two, and how it is shown. */
export function FigureField({ legend, at, figure, queries, onSet }: { legend: string; at: string; figure: unknown; queries: readonly string[]; onSet: OnSet }) {
  const f = (isObject(figure) ? figure : {}) as Partial<Figure> & Record<string, unknown>;
  const value = isObject(f.value) ? (f.value as Record<string, unknown>) : {};
  const ratio = Array.isArray(value.ratio) ? (value.ratio as unknown[]) : null;
  const ids = queries.map((q) => [q, `Query ${q}`] as const);
  const reads = ratio !== null ? "@ratio" : typeof value.query === "string" ? value.query : "";
  return (
    <fieldset className="field-group">
      <legend>{legend}</legend>
      <SelectField
        label="Reads"
        at={`${at}/value`}
        value={reads}
        choices={[...ids, ["@ratio", "The ratio of two queries"]]}
        help="One value at V, of one query, or the first query's value divided by the second's."
        onSet={(_, chosen) => {
          if (chosen === "@ratio") onSet(`${at}/value`, { ratio: [queries[0] ?? "", queries[1] ?? queries[0] ?? ""] });
          // From one query to another, only the query changes: its field and reduce stay as written.
          else if (typeof chosen === "string" && ratio === null && typeof value.query === "string") onSet(`${at}/value/query`, chosen);
          else if (typeof chosen === "string") onSet(`${at}/value`, { query: chosen });
        }}
      />
      {ratio !== null ? (
        <>
          <SelectField label="Divided" at={`${at}/value/ratio/0`} value={ratio[0]} choices={ids} onSet={onSet} help="The numerator: a query's id, or ID.FIELD for one series of a workload or host answer." />
          <SelectField label="By" at={`${at}/value/ratio/1`} value={ratio[1]} choices={ids} onSet={onSet} help="The denominator." />
        </>
      ) : (
        <>
          <TextField label="Field" at={`${at}/value/field`} value={value.field} onSet={onSet} help="What it reads of its answer: one aggregate of a log-stats query, or one series of a workload or host answer." />
          <SelectField label="Lines added" at={`${at}/value/reduce`} value={value.reduce} choices={[["sum", "Added together"], ["one", "Only one line"]]} blank="As its query gives them" onSet={onSet} help="sum adds every line of the answer; one takes an answer of one line only." />
        </>
      )}
      <TextField label="Unit" at={`${at}/unit`} value={f.unit} onSet={onSet} help="The unit the value is shown in, such as req/s, ms or %." />
      <TextField label="Label" at={`${at}/label`} value={f.label} onSet={onSet} help="What the value is, in a few words." />
      <NumberField label="Slow above" at={`${at}/slow_above`} value={f.slow_above} onSet={onSet} help="Over this, the value wears the slow state." />
      <NumberField label="Failing above" at={`${at}/failing_above`} value={f.failing_above} onSet={onSet} help="Over this, the value wears the failing state." />
      <CheckField label="Traffic" at={`${at}/tone`} checked={f.tone === "traffic"} on="traffic" onSet={onSet} help="Requests and people, drawn in violet. Only on a figure with no threshold." />
      <CheckField label="A second" at={`${at}/per_second`} checked={f.per_second === true} on={true} onSet={onSet} help="A count of log lines divided by the seconds it was counted over." />
      <Said at={at} />
    </fieldset>
  );
}

/** A property's name in words; the schema's own key where there is none. */
const WORDS: Record<string, string> = {
  name: "Metric name",
  fn: "Function",
  q: "Quantile",
  agg: "Aggregates",
  topk: "Largest series",
  window_s: "Window, in seconds",
  part: "Part",
  by: "Grouped by",
  where: "Conditions that all hold",
  or: "Conditions of which one holds",
  workload: "Workload",
  text: "Words in the line",
  sort: "Sorted by",
  limit: "At most",
  order: "Order",
  field: "Field",
  host: "Host",
  trace_id: "Trace ID",
  lookback_s: "Lookback, in seconds",
  metric: "Metric",
  label: "Label",
};

interface PropertySchema {
  type?: string;
  enum?: unknown[];
  $ref?: string;
  description?: string;
  items?: unknown;
  properties?: Record<string, PropertySchema>;
}

const refOf = (p: PropertySchema) => p.$ref?.replace(/^.*#\/\$defs\//, "") ?? null;

/** One query of the panel, its fields built from its kind's query schema. */
export function QueryField({ at, query, schema, project, names, onSet, onRemove }: { at: string; query: Query; schema: QuerySchema | undefined; project: Project; names: readonly string[]; onSet: OnSet; onRemove: () => void }) {
  const q = query as Record<string, unknown>;
  return (
    <fieldset className="field-group">
      <legend>
        Query {query.id}: {schema?.title ?? query.kind}
      </legend>
      {schema === undefined ? (
        <p className="field-help">This page has no schema for {query.kind} queries: edit it in {"{ }"} JSON.</p>
      ) : (
        Object.entries(schema.properties as Record<string, PropertySchema>).map(([key, p]) => {
          const label = WORDS[key] ?? key;
          const field = `${at}/${key}`;
          const help = p.description;
          const ref = refOf(p);
          if (p.enum) return <SelectField key={key} label={label} at={field} value={q[key]} choices={p.enum.map((v) => [String(v), String(v)] as const)} blank="As the server takes it" onSet={onSet} help={help} />;
          if (key === "part") return <PartsField key={key} label={label} at={field} value={q[key]} project={project} blank="Every part of the project" onSet={onSet} help={help} />;
          if (ref === "number" || ref === "integer") return <NumberField key={key} label={label} at={field} value={q[key]} whole={ref === "integer"} variable onSet={onSet} help={help} />;
          if (ref === "conditions") return <ConditionsField key={key} label={label} at={field} value={q[key]} onSet={onSet} help={help} />;
          if (ref === "workload") return <WorkloadField key={key} at={field} value={q[key]} onSet={onSet} help={help} />;
          if (p.type === "array") return <ConditionsField key={key} label={label} at={field} value={q[key]} one={key === "agg" ? "aggregate" : "field"} onSet={onSet} help={help} />;
          if (p.type === "boolean") return <CheckField key={key} label={label} at={field} checked={q[key] === true} on={true} onSet={onSet} help={help} />;
          return <TextField key={key} label={label} at={field} value={q[key]} onSet={onSet} help={help} required={schema.required.includes(key)} suggest={key === "name" || key === "metric" ? names : undefined} />;
        })
      )}
      <button type="button" className="quiet-button" onClick={onRemove}>
        Remove query {query.id}
      </button>
      <Said at={at} />
    </fieldset>
  );
}

const WORKLOAD = [
  ["authority", "Authority"],
  ["kind", "Kind"],
  ["namespace", "Namespace"],
  ["name", "Name"],
] as const;

/** A workload, as the map names it: its four keys, each set alone, the others as written. With all emptied, it is taken out. */
function WorkloadField({ at, value, onSet, help }: { at: string; value: unknown; onSet: OnSet; help?: string }) {
  const w = (isObject(value) ? value : {}) as Record<string, unknown>;
  const set = (key: string, given: unknown) => onSet(given === undefined && Object.keys(w).every((k) => k === key) ? at : `${at}/${key}`, given);
  return (
    <fieldset className="field-group">
      <legend>Workload</legend>
      {help && <p className="field-help">{help}</p>}
      {WORKLOAD.map(([key, words]) => (
        <TextField key={key} label={`Workload ${words.toLowerCase()}`} at={`${at}/${key}`} value={w[key]} onSet={(_, v) => set(key, v)} />
      ))}
      <Said at={at} />
    </fieldset>
  );
}
