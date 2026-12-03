// `table`: rows from any query it reads.
//
// - Each item of an answer is a row: a trace summary; a log-stats group, its `by` fields and its
//   aggregates over the range; an app series, its labels and its value at V's step; a log line;
//   a source, with its part and why; a label's or a field's value, with its count.
// - Columns are the panel's `columns`, else the kind's own. A field a row lacks is "–" in its
//   cell, and named once in a note.
// - A value is formatted by its field's name alone: `*_ns` a duration, `start_ns`, `time_ns` and
//   the other instants a clock time, `count*` a count. Anything else is shown as given, never
//   rounded into another value. The exact value is the cell's title.
// - The server's order is kept until a header is clicked. A header sorts the rows held, and the
//   table says so: it is never the server's ranking. A third click gives the server's order back.
// - At most 500 rows are drawn. A refusal is said in its words, a cut answer says what its rows
//   are the first of, and an empty one says so: none of them is drawn as zero or as empty.
// - A row click: with `opens`, the board opens those panels, setting from the row each variable
//   they read as a whole parameter (Board.tsx); with none, a row with a `trace_id` opens Traces
//   at that trace; any other row is no link. `rowOpens` and `openTrace` are the logs panel's too.

import { useContext, useEffect, useMemo, useState, type KeyboardEvent, type MouseEvent } from "react";
import { ActsFor } from "../board/Drawer";
import { StateIcon } from "../board/StateIcon";
import type { Query } from "../dash/document";
import { at, list, text, u64, type Answer } from "../dash/figures";
import { linesOf, sortOf, valueAt } from "../dash/lines";
import { saidOf } from "../dash/readings";
import type { OptionsProps, PanelType, RenderProps, Snapshot } from "../dash/registry";
import { SCHEMAS } from "../dash/schemas.gen";
import { boardLink, openExplore } from "../state";
import { clock, showTime } from "../time";
import "./table.css";

/** The most rows drawn: the rest are held, counted, and sorted with them. */
export const MOST_ROWS = 500;
const MISSING = "–";
const EMPTY = "No rows in this range.";

export interface Column {
  field: string;
  title?: string;
}

export interface TableOptions {
  columns: Column[] | null;
  opens: string[];
}

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);

function options(raw: unknown): { options: TableOptions } | { why: string } {
  const o = raw === undefined ? {} : raw;
  if (!isObject(o)) return { why: "a table's options are an object" };
  let columns: Column[] | null = null;
  if (o.columns !== undefined) {
    if (!Array.isArray(o.columns)) return { why: "its columns are a list" };
    columns = [];
    for (const [i, c] of o.columns.entries()) {
      if (!isObject(c) || typeof c.field !== "string" || c.field === "") return { why: `column ${i + 1} names no field` };
      if (c.title !== undefined && typeof c.title !== "string") return { why: `column ${i + 1}'s title is not text` };
      columns.push({ field: c.field, ...(typeof c.title === "string" ? { title: c.title } : {}) });
    }
  }
  if (o.opens !== undefined && !(Array.isArray(o.opens) && o.opens.every((x) => typeof x === "string"))) return { why: "its opens is a list of panel ids" };
  return { options: { columns, opens: (o.opens as string[] | undefined) ?? [] } };
}

// ---- Rows, as each kind's answer gives them. ----

/** A value of a row, as its answer gave it: text, a number (a BigInt past 2^53), or a flag. */
type Value = string | number | bigint | boolean;

interface Row {
  key: string;
  fields: Map<string, Value>;
  /** The fields this row lacks for a reason said once for all such rows (a trace whose root was not received). */
  explained?: ReadonlySet<string>;
}

interface Read {
  rows: Row[];
  columns: Column[];
  /** What the rows are the first of, when the answer was cut: "root duration, longest first". */
  cut: string | null;
  notes: string[];
}

/** A JSON value as a row holds it: a list of values joined, and nothing for an object or null. */
function valueOf(json: unknown): Value | null {
  if (typeof json === "string" || typeof json === "number" || typeof json === "bigint" || typeof json === "boolean") return json;
  if (Array.isArray(json) && json.every((x) => typeof x === "string" || typeof x === "number" || typeof x === "bigint")) return json.map(String).join(", ");
  return null;
}

function put(fields: Map<string, Value>, field: string, json: unknown) {
  const v = valueOf(json);
  if (v !== null) fields.set(field, v);
}

/** Each member of an object, under a prefix: `attr.route`, `resource.service.name`. */
function putAll(fields: Map<string, Value>, prefix: string, json: unknown) {
  if (isObject(json)) for (const [k, v] of Object.entries(json)) put(fields, `${prefix}${k}`, v);
}

const TRACE_ORDER: Record<string, string> = { duration: "root duration, longest first", newest: "start, newest first", errors: "failed spans, most first" };
const ROOT = ["root_name", "root_service", "root_duration_ns"];

/** "attr.duration_ms, largest first": an order the server sorts by, in words. */
export function fieldOrder(order: string): string {
  if (order === "newest") return "time, newest first";
  if (order.endsWith(":desc")) return `${order.slice(0, -5)}, largest first`;
  if (order.endsWith(":asc")) return `${order.slice(0, -4)}, smallest first`;
  return order;
}

/**
 * Whether an answer was cut short, by its kind's own sign: a paged app-logs answer has a cursor
 * to the lines after it; every other kind says `truncated`. The table, the logs panel and the
 * html panel's words read it here.
 */
export function wasCut(answer: Answer): boolean {
  if (answer.kind === "app-logs") {
    const cursor = at(answer.json, "cursor");
    return cursor !== null && cursor !== undefined;
  }
  return at(answer.json, "truncated") === true;
}

/** What the server no longer keeps of the range, when the answer says so: none of it is drawn as none. */
function retentionOf(json: unknown): string[] {
  const [held, from] = [u64(at(json, "available_from")), u64(at(json, "from"))];
  return held !== null && from !== null && held > from ? [`Rows before ${clock(held)} are past the server's retention: none is kept that far back.`] : [];
}

const strings = (json: unknown): string[] => list(json).filter((x): x is string => typeof x === "string");

/** An answer's rows, its kind's own columns, and what it could not give, in words. */
function readAnswer(answer: Answer, query: Query, snapshot: Snapshot): Read | { why: string } {
  const json = answer.json;
  const cut = wasCut(answer);
  function showPart(fields: Map<string, Value>, service: string, id: unknown) {
    const part = snapshot.project.parts.find((p) => p.id === id);
    if (part) {
      for (const key of [service, "resource.service.name"]) if (fields.has(key)) fields.set(key, part.title || part.id);
    }
  }
  switch (answer.kind) {
    case "traces": {
      let missing = 0;
      const rows = list(at(json, "traces")).map((t, i): Row => {
        const fields = new Map<string, Value>();
        if (isObject(t)) for (const [k, v] of Object.entries(t)) put(fields, k, v);
        showPart(fields, "root_service", query.part);
        const lost = at(t, "missing_root") === true;
        if (lost) missing++;
        return { key: `${text(at(t, "trace_id")) ?? ""}#${i}`, fields, ...(lost ? { explained: new Set(ROOT) } : {}) };
      });
      const order = text(at(json, "order")) ?? (typeof query.order === "string" ? query.order : "newest");
      const notes = missing === 0 ? retentionOf(json) : [...retentionOf(json), missing === 1 ? "1 trace's root span was not received: its Request, Service and Took are –." : `${missing} traces' root spans were not received: their Request, Service and Took are –.`];
      return {
        rows,
        columns: [
          { field: "root_name", title: "Request" },
          { field: "root_service", title: "Service" },
          { field: "root_duration_ns", title: "Took" },
          { field: "spans", title: "Spans" },
          { field: "errors", title: "Errors" },
          { field: "start_ns", title: "Began" },
        ],
        cut: cut ? (TRACE_ORDER[order] ?? order) : null,
        notes,
      };
    }
    case "log-stats": {
      const [held, from] = [u64(at(json, "available_from")), u64(at(json, "from"))];
      if (held !== null && from !== null && held > from) return { why: `Rows before ${clock(held)} are past the server's retention: the range's totals are not known.` };
      const aggs = strings(at(json, "aggs"));
      const by = Array.isArray(query.by) ? strings(query.by) : [];
      const keys = [...by];
      const leftOut = new Map<string, bigint>();
      const rows = list(at(json, "groups")).map((g, i): Row => {
        const fields = new Map<string, Value>();
        if (isObject(at(g, "by"))) for (const [k, v] of Object.entries(at(g, "by") as Record<string, unknown>)) {
          put(fields, k, v);
          if (!keys.includes(k)) keys.push(k);
        }
        for (const a of aggs) put(fields, a, at(g, "values", a));
        if (isObject(at(g, "left_out"))) for (const [a, n] of Object.entries(at(g, "left_out") as Record<string, unknown>)) leftOut.set(a, (leftOut.get(a) ?? 0n) + (u64(n) ?? 0n));
        return { key: `${i}`, fields };
      });
      const sort = sortOf(query);
      const notes = [...leftOut].filter(([, n]) => n > 0n).map(([a, n]) => `${n.toLocaleString("en-US")} ${n === 1n ? "line was" : "lines were"} left out of ${a}: their field was not a number.`);
      return { rows, columns: [...keys, ...aggs].map((field) => ({ field })), cut: cut ? (sort !== null ? `${sort.agg}, ${sort.desc ? "most" : "least"} first` : `${keys.join(", ") || "group"}, A to Z`) : null, notes };
    }
    case "app-series": {
      const read = linesOf(answer, null);
      if ("why" in read) return { why: read.why };
      const keys: string[] = [];
      let outside = false;
      const rows = read.lines.map((l): Row => {
        const fields = new Map<string, Value>();
        for (const [k, v] of Object.entries(l.labels)) {
          fields.set(k, v);
          if (!keys.includes(k)) keys.push(k);
        }
        const value = valueAt(l, snapshot.v);
        if (typeof value === "number") fields.set("value", value);
        else if (value !== null) outside = true;
        return { key: l.key, fields };
      });
      const notes = read.notes.map((n) => `${n[0].toUpperCase()}${n.slice(1)}.`);
      if (outside) notes.push("V is outside the times this answer has: its values are –.");
      return { rows, columns: [...keys.sort(), "value"].map((field) => (field === "value" ? { field, title: "Value at V" } : { field })), cut: null, notes };
    }
    case "app-logs": {
      const rows = list(at(json, "lines")).map((l, i): Row => {
        const fields = new Map<string, Value>();
        for (const k of ["time_ns", "observed_ns", "severity", "severity_number", "event_name", "service", "body", "source_id"]) put(fields, k, at(l, k));
        // A line with no trace or span says so with an empty ID: it has none.
        for (const k of ["trace_id", "span_id"]) if (text(at(l, k))) put(fields, k, at(l, k));
        putAll(fields, "attr.", at(l, "attrs"));
        putAll(fields, "resource.", at(l, "resource"));
        showPart(fields, "service", query.part);
        return { key: `${String(at(l, "k"))}:${String(at(l, "source_id"))}:${String(at(l, "ordinal"))}:${i}`, fields };
      });
      const order = typeof query.order === "string" ? query.order : "newest";
      return {
        rows,
        columns: [
          { field: "time_ns", title: "Time" },
          { field: "severity", title: "Severity" },
          { field: "service", title: "Service" },
          { field: "body", title: "Body" },
        ],
        cut: cut ? fieldOrder(order) : null,
        notes: retentionOf(json),
      };
    }
    case "sources": {
      const rows = list(at(json, "sources")).map((s, i): Row => {
        const fields = new Map<string, Value>();
        const source = at(s, "source");
        if (isObject(source)) for (const [k, v] of Object.entries(source)) if (k !== "resource") put(fields, k, v);
        putAll(fields, "resource.", at(source, "resource"));
        for (const k of ["part", "in_project", "why"]) put(fields, k, at(s, k));
        showPart(fields, "service", at(s, "part"));
        const tie = at(s, "tie");
        const tied = at(tie, "Tied");
        const name = text(at(tied, "workload", "name"));
        if (name !== null) {
          const namespace = text(at(tied, "workload", "namespace"));
          const workload = namespace && namespace !== "-" ? `${namespace}/${name}` : name;
          const rule = text(at(tied, "rule"));
          fields.set("tie", rule ? `${workload} (${rule})` : workload);
        } else {
          fields.set("tie", text(at(tie, "Untied", "why")) ?? "Tie not reported for this source");
        }
        return { key: `${String(at(source, "source_id"))}:${String(at(source, "sender_id"))}:${i}`, fields };
      });
      const total = u64(at(json, "total"));
      const more = text(at(json, "next")) !== null || (total !== null && BigInt(rows.length) < total);
      const count = total === null ? `${rows.length} sources` : `${rows.length} of ${total.toLocaleString("en-US")} sources`;
      return {
        rows,
        columns: [
          { field: "part", title: "Part" },
          { field: "service", title: "Service" },
          { field: "sender", title: "Sender" },
          { field: "signals", title: "Signals" },
          { field: "rows", title: "Rows" },
          { field: "why", title: "Why" },
        ],
        cut: null,
        notes: more ? [`The server returned ${count}. More sources are available.`] : [],
      };
    }
    case "label-values":
    case "log-values": {
      const lines = answer.kind === "log-values";
      const rows = list(at(json, "values")).map((v, i): Row => {
        const fields = new Map<string, Value>();
        put(fields, "value", at(v, "value"));
        put(fields, lines ? "count" : "streams", at(v, lines ? "count" : "streams"));
        return { key: `${i}`, fields };
      });
      return { rows, columns: [{ field: "value", title: "Value" }, lines ? { field: "count", title: "Lines" } : { field: "streams", title: "Streams" }], cut: cut ? (lines ? "lines, most first" : "value, A to Z") : null, notes: retentionOf(json) };
    }
    default:
      return { why: `a table draws traces, log-stats, app-series, app-logs, sources, label-values and log-values queries, not ${answer.kind}` };
  }
}

// ---- Formatting, by a field's name alone. ----

type Kind = "duration" | "clock" | "count" | "given";

/** The instants among the `_ns` fields: a clock time. Every other `_ns` field is a duration. */
const INSTANT = /(^|[._])(start|time|first|last|observed|end|at)_ns$/;

function kindOf(field: string): Kind {
  const name = field.slice(field.lastIndexOf(".") + 1);
  if (INSTANT.test(field)) return "clock";
  if (/_ns$/.test(field)) return "duration";
  if (/^count/.test(name) || /^count/.test(field)) return "count";
  return "given";
}

/** A whole number of a value, as text or a number: null when it is not one. */
function whole(v: Value): bigint | null {
  if (typeof v === "bigint") return v;
  if (typeof v === "number") return Number.isSafeInteger(v) ? BigInt(v) : null;
  if (typeof v === "string" && /^-?\d{1,30}$/.test(v)) return BigInt(v);
  return null;
}

/** Three figures: "1.48", "12.3", "312". */
const three = (v: number) => (v >= 100 ? v.toFixed(0) : v >= 10 ? v.toFixed(1) : v.toFixed(2));
const pad2 = (n: bigint) => n.toString().padStart(2, "0");

/** A duration of nanoseconds: "850 ns", "12.3 µs", "4.56 ms", "1.48 s", "1 min 15 s", "1 h 02 min". */
export function duration(ns: bigint): string {
  const sign = ns < 0n ? "-" : "";
  const a = ns < 0n ? -ns : ns;
  if (a < 1_000n) return `${sign}${a} ns`;
  if (a < 1_000_000n) return `${sign}${three(Number(a) / 1e3)} µs`;
  if (a < 1_000_000_000n) return `${sign}${three(Number(a) / 1e6)} ms`;
  if (a < 60_000_000_000n) return `${sign}${three(Number(a) / 1e9)} s`;
  const s = a / 1_000_000_000n;
  if (s < 3600n) return `${sign}${s / 60n} min ${pad2(s % 60n)} s`;
  return `${sign}${s / 3600n} h ${pad2((s % 3600n) / 60n)} min`;
}

/** "13:02:11.482": a clock time to the millisecond. */
export function clockTime(ns: bigint): string {
  return `${clock(ns)}.${((ns / 1_000_000n) % 1000n).toString().padStart(3, "0")}`;
}

const asGiven = (v: Value) => (typeof v === "string" ? v : String(v));

/** A value as its cell shows it, and its exact value where that differs. */
function format(field: string, v: Value): { shown: string; exact: string | null } {
  const kind = kindOf(field);
  const n = kind === "given" ? null : whole(v);
  if (n === null) return { shown: asGiven(v), exact: null };
  if (kind === "duration") return { shown: duration(n), exact: `${n.toLocaleString("en-US")} ns` };
  if (kind === "clock") return n >= 0n ? { shown: clockTime(n), exact: showTime(n) } : { shown: asGiven(v), exact: null };
  return { shown: n.toLocaleString("en-US"), exact: null };
}

// ---- Sorting, of the rows held. ----

type Direction = "desc" | "asc";

/** Two values in order: numbers by their value, exactly past 2^53; anything else as text, its digits read as numbers. */
function compare(a: Value, b: Value): number {
  const isNumber = (v: Value) => typeof v === "number" || typeof v === "bigint";
  if (isNumber(a) && isNumber(b)) {
    if (typeof a === "bigint" && typeof b === "bigint") return a < b ? -1 : a > b ? 1 : 0;
    return Number(a) - Number(b);
  }
  return asGiven(a).localeCompare(asGiven(b), "en", { numeric: true });
}

/** Whether a column is of numbers: every value it has is a number, or its name formats one. */
function isNumeric(field: string, rows: Row[]): boolean {
  const kind = kindOf(field);
  if (kind === "duration" || kind === "count") return true;
  if (kind === "clock") return false;
  const values = rows.map((r) => r.fields.get(field)).filter((v): v is Value => v !== undefined);
  return values.length > 0 && values.every((v) => typeof v === "number" || typeof v === "bigint");
}

/** "longest first", "newest first", "A to Z": a sort's direction for a column, in words. */
function wordsOf(field: string, numericColumn: boolean, d: Direction): string {
  const kind = kindOf(field);
  if (kind === "duration") return d === "desc" ? "longest first" : "shortest first";
  if (kind === "clock") return d === "desc" ? "newest first" : "oldest first";
  if (numericColumn) return d === "desc" ? "largest first" : "smallest first";
  return d === "asc" ? "A to Z" : "Z to A";
}

// ---- A row click. ----

/**
 * What a row click does: open the panels named, open Traces at the row's trace, or nothing. A
 * row that does nothing is not shown as a link.
 */
export function rowOpens(opens: readonly string[], row: Readonly<Record<string, string>>): "panels" | "trace" | null {
  if (opens.length > 0) return "panels";
  return typeof row.trace_id === "string" && row.trace_id !== "" ? "trace" : null;
}

/**
 * Explore's Traces of the board's project, at one trace: a new entry, so Back
 * returns to the board. Leaving a draft requires confirmation. `drawn` is what the panel drew: its V,
 * K and held time and its project version are carried, never the page's. The caller has asked
 * the board whether it acts for `drawn` (Drawer.tsx's ActsFor).
 */
export function openTrace(traceId: string, drawn: Snapshot) {
  openExplore("traces", boardLink(drawn, { open: traceId }));
}

/** A row's fields as the board takes them, by name: each value as text. */
function recordOf(row: Row): Record<string, string> {
  const out: Record<string, string> = {};
  for (const [k, v] of row.fields) Object.defineProperty(out, k, { value: asGiven(v), enumerable: true, writable: true, configurable: true });
  return out;
}

// ---- The drawing. ----

const countOf = (n: number, one: string, more = `${one}s`) => `${n.toLocaleString("en-US")} ${n === 1 ? one : more}`;

function Table({ snapshot, options: given, open, drew }: RenderProps) {
  const o = given as TableOptions;
  // The first query the table reads: the others are said, not drawn.
  const queries = snapshot.panel.queries ?? [];
  const query = queries.length === 0 ? null : (snapshot.requests.find((r) => r.query === queries[0].id)?.effective ?? queries[0]);
  const answered = query === null ? undefined : snapshot.answers[query.id];
  const read = useMemo((): Read | { why: string } => {
    if (query === null || answered === undefined) return { why: "This table has no query to draw." };
    const said = saidOf(answered);
    if (said !== null || !("answer" in answered)) return { why: said ?? "" };
    return readAnswer(answered.answer, query, snapshot);
  }, [query, answered, snapshot]);
  const others = queries.slice(1).map((q) => q.id);
  const [sort, setSort] = useState<{ field: string; direction: Direction } | null>(null);
  const acts = useContext(ActsFor);

  const columns = "why" in read ? [] : (o.columns ?? read.columns);
  const rows = "why" in read ? [] : read.rows;
  const numericOf = useMemo(() => new Map(columns.map((c) => [c.field, isNumeric(c.field, rows)])), [columns, rows]);
  const sorted = useMemo(() => {
    if (sort === null || !columns.some((c) => c.field === sort.field)) return rows;
    const sign = sort.direction === "desc" ? -1 : 1;
    return rows
      .map((r, i) => [r, i] as const)
      .sort(([a, i], [b, j]) => {
        const [x, y] = [a.fields.get(sort.field), b.fields.get(sort.field)];
        // A missing value is last, whichever way.
        if (x === undefined || y === undefined) return (x === undefined ? 1 : 0) - (y === undefined ? 1 : 0) || i - j;
        return sign * compare(x, y) || i - j;
      })
      .map(([r]) => r);
  }, [rows, sort, columns]);
  const shown = sorted.slice(0, MOST_ROWS);

  // What is said: the cut, the kind's own notes, each missing field once, the sort, and what is held but not drawn.
  const notes = useMemo(() => {
    if ("why" in read) return [read.why];
    if (rows.length === 0) return [];
    const out: string[] = [];
    if (read.cut !== null) out.push(`The answer was cut at ${rows.length.toLocaleString("en-US")}: these are the first ${rows.length.toLocaleString("en-US")} by ${read.cut}.`);
    out.push(...read.notes);
    for (const c of columns) {
      const lacking = rows.filter((r) => !r.fields.has(c.field) && !r.explained?.has(c.field)).length;
      if (lacking === 0) continue;
      out.push(lacking === rows.length ? `No row has ${c.field}: shown as –.` : `${c.field} is missing in ${lacking.toLocaleString("en-US")} of the ${rows.length.toLocaleString("en-US")} rows: shown as –.`);
    }
    if (sort !== null) {
      const c = columns.find((x) => x.field === sort.field);
      if (c) out.push(`Sorted here by ${c.title ?? c.field}, ${wordsOf(c.field, numericOf.get(c.field) ?? false, sort.direction)}, of the ${countOf(rows.length, "row")} held: not the server's order.`);
    }
    const more = rows.length - shown.length;
    if (more > 0) out.push(`${countOf(more, "more row", "more rows")} ${more === 1 ? "is" : "are"} held: narrow the query.`);
    if (others.length > 0) out.push(`This table draws its first query, ${queries[0].id}: ${others.join(", ")} ${others.length === 1 ? "is" : "are"} not drawn.`);
    return out;
  }, [read, rows, columns, sort, numericOf, shown.length, others, queries]);

  // No rows: why, when the answer says it (refused streams, retention); only a whole answer that holds nothing has no rows in this range.
  const empty = "why" in read || rows.length > 0 ? null : read.notes.length > 0 ? read.notes : [EMPTY];
  const values = shown.length;
  const saying = JSON.stringify(empty ?? notes);
  useEffect(() => drew({ values, said: JSON.parse(saying) as string[] }), [values, saying, drew]);

  if ("why" in read) return <p className="panel-said">{read.why}</p>;
  if (empty !== null)
    return (
      <div className="table-said">
        {empty.map((n) => (
          <p key={n} className="panel-said">
            {n}
          </p>
        ))}
      </div>
    );

  const click = (field: string) =>
    setSort((was) => {
      const first: Direction = numericOf.get(field) || kindOf(field) === "clock" ? "desc" : "asc";
      if (was === null || was.field !== field) return { field, direction: first };
      return was.direction === first ? { field, direction: first === "desc" ? "asc" : "desc" } : null;
    });
  // A row acts for the snapshot it was drawn from, or not at all.
  const go = (row: Row, el: Element) => {
    if (!acts(snapshot)) return;
    const record = recordOf(row);
    const does = rowOpens(o.opens, record);
    if (does === "panels") open(o.opens, el, record);
    else if (does === "trace") openTrace(record.trace_id, snapshot);
  };
  const nameOf = (row: Row) => {
    const c = columns.find((x) => row.fields.has(x.field));
    return c ? asGiven(row.fields.get(c.field)!) : undefined;
  };
  return (
    <div className="table-panel">
      <div className="table-rows" tabIndex={-1}>
        <table className="table-grid">
          <thead>
            <tr>
              {columns.map((c) => {
                const on = sort?.field === c.field ? sort.direction : null;
                const title = c.title ?? c.field;
                return (
                  <th key={c.field} scope="col" className={numericOf.get(c.field) ? "num" : undefined} aria-sort={on === "desc" ? "descending" : on === "asc" ? "ascending" : undefined}>
                    <button type="button" className="table-sort" aria-label={`Sort by ${title}`} title={c.title ? c.field : undefined} onClick={() => click(c.field)}>
                      {title}
                      <span className="table-arrow" aria-hidden="true" />
                    </button>
                  </th>
                );
              })}
            </tr>
          </thead>
          <tbody>
            {shown.map((row) => {
              const does = rowOpens(o.opens, recordOf(row));
              const link = does !== null;
              const act = link
                ? {
                    tabIndex: 0,
                    className: "opens",
                    "data-clicked": "row",
                    "data-name": nameOf(row),
                    title: does === "panels" ? "Open its panels" : "Open this trace in Traces",
                    onClick: (e: MouseEvent<HTMLTableRowElement>) => go(row, e.currentTarget),
                    onKeyDown: (e: KeyboardEvent<HTMLTableRowElement>) => {
                      if (e.key !== "Enter" && e.key !== " ") return;
                      e.preventDefault();
                      go(row, e.currentTarget);
                    },
                  }
                : {};
              return (
                <tr key={row.key} {...act}>
                  {columns.map((c) => {
                    const v = row.fields.get(c.field);
                    if (v === undefined) return <td key={c.field} className={`missing${numericOf.get(c.field) ? " num" : ""}`}>{MISSING}</td>;
                    const f = format(c.field, v);
                    const failed = query?.kind === "traces" && o.columns === null && c.field === "errors" && (whole(v) ?? 0n) > 0n;
                    return (
                      <td key={c.field} className={[numericOf.get(c.field) ? "num" : "", kindOf(c.field), c.field === "body" ? "body" : ""].filter(Boolean).join(" ")} title={f.exact ?? (f.shown.length > 24 ? f.shown : undefined)}>
                        {failed && <StateIcon state="failing" size={10} />}
                        {f.shown}
                      </td>
                    );
                  })}
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
      {notes.length > 0 && (
        <ul className="table-notes">
          {notes.map((n) => (
            <li key={n}>{n}</li>
          ))}
        </ul>
      )}
    </div>
  );
}

/** No form yet: its columns and opens are edited in { } JSON. */
function NoForm(_: OptionsProps) {
  return <p className="field-help">A table's columns and the panels a row opens are edited in {"{ }"} JSON: columns, each a field and a title; opens, the ids of panels.</p>;
}

const schema = SCHEMAS["infrensic.dashboard/1"].panels.table;

export const table: PanelType = {
  name: "table",
  schema: { title: schema.title, description: schema.description },
  reads: ["traces", "log-stats", "app-series", "app-logs", "sources", "label-values", "log-values"],
  options,
  overTime: () => false,
  needsParts: false,
  starter: () => ({ queries: [{ id: "a", kind: "traces", order: "duration", limit: 20 }], w: 12, h: 6 }),
  Render: Table,
  Options: NoForm,
};
