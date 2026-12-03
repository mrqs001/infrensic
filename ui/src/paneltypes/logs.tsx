// `logs`: the lines of one app-logs query.
//
// - Each line is its time, its severity as a word with its tone, its service and its body, then
//   the panel's `fields` as `key value` pairs, a field the line lacks left out. The server's order
//   is kept: newest first, unless the query says `order`.
// - A severity is a word: the line's text, else its number's name, else "–". Its tone is in its
//   word's weight and ink; an error alone wears a state colour, rose, on its mark and its edge, as
//   failing does everywhere. An info or a warning line wears none: amber means slow here too.
// - The search filters the lines held, in the page, as the server finds text: in the body, by
//   its case. It never asks the server again: the panel's question is the document's. A link
//   beside it opens Explore's Logs with the same conditions, text and range, to search every line.
// - A line click: with `opens`, the board opens those panels, setting from the line each variable
//   they read as a whole parameter (Board.tsx); with none, a line with a trace opens Traces at it;
//   any other line opens in place, with all it has. As a table's row does (table.tsx's rowOpens).
// - More lines than shown, a refusal, an empty answer and the server's retention are said in
//   words; none is drawn as zero or as empty.

import { useContext, useEffect, useMemo, useState, type CSSProperties, type KeyboardEvent, type MouseEvent } from "react";
import { ActsFor } from "../board/Drawer";
import { StateIcon } from "../board/StateIcon";
import type { Query } from "../dash/document";
import { at, list, text, u64, type Answer } from "../dash/figures";
import { saidOf } from "../dash/readings";
import type { OptionsProps, PanelType, RenderProps, Snapshot } from "../dash/registry";
import { SCHEMAS } from "../dash/schemas.gen";
import { sameKey } from "../parties";
import { boardLink, exploreAddress, openExplore, type ExploreLink as Link } from "../state";
import type { WorkloadKey } from "../types";
import { clock, showTime } from "../time";
import { clockTime, fieldOrder, openTrace, rowOpens, wasCut } from "./table";
import "./logs.css";

const EMPTY = "No lines in this range match.";

export interface LogsOptions {
  fields: string[];
  opens: string[];
}

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
const isNames = (v: unknown): v is string[] => Array.isArray(v) && v.every((x) => typeof x === "string");

function options(raw: unknown): { options: LogsOptions } | { why: string } {
  const o = raw === undefined ? {} : raw;
  if (!isObject(o)) return { why: "a logs panel's options are an object" };
  if (o.fields !== undefined && !isNames(o.fields)) return { why: "its fields are a list of field names" };
  if (o.opens !== undefined && !isNames(o.opens)) return { why: "its opens is a list of panel ids" };
  return { options: { fields: (o.fields as string[] | undefined) ?? [], opens: (o.opens as string[] | undefined) ?? [] } };
}

// ---- Lines, as the answer gives them. ----

type Tone = "error" | "warn" | "info" | "debug" | "none";

interface Line {
  key: string;
  time: bigint | null;
  severity: string;
  tone: Tone;
  service: string;
  body: string;
  /** Every field the line has, by the name a query gives it: `trace_id`, `attr.route`, `resource.service.name`. */
  fields: Map<string, string>;
}

/** A JSON value as a line's field holds it, as text: nothing for an object, a list or null. */
function textOf(json: unknown): string | null {
  if (typeof json === "string") return json;
  if (typeof json === "number" || typeof json === "bigint" || typeof json === "boolean") return String(json);
  return null;
}

/** OpenTelemetry's severity numbers, by their range's name. */
function named(n: number): string {
  if (n >= 21) return "FATAL";
  if (n >= 17) return "ERROR";
  if (n >= 13) return "WARN";
  if (n >= 9) return "INFO";
  if (n >= 5) return "DEBUG";
  return "TRACE";
}

function toneOf(word: string, n: number): Tone {
  if (n >= 1 && n <= 24) return n >= 17 ? "error" : n >= 13 ? "warn" : n >= 9 ? "info" : "debug";
  const w = word.toLowerCase();
  if (/^(fatal|crit|alert|emerg|panic|err|severe)/.test(w)) return "error";
  if (/^warn/.test(w)) return "warn";
  if (/^(debug|trace|fine)/.test(w)) return "debug";
  return w === "" ? "none" : "info";
}

const OWN = ["time_ns", "observed_ns", "severity", "severity_number", "event_name", "service", "source_id"];

function lineOf(l: unknown, i: number): Line {
  const fields = new Map<string, string>();
  const put = (k: string, json: unknown) => {
    const t = textOf(json);
    if (t !== null && t !== "") fields.set(k, t);
  };
  // An observed time and a severity number of 0 are none: the line has no such field.
  for (const k of OWN) if (!((k === "observed_ns" || k === "severity_number") && textOf(at(l, k)) === "0")) put(k, at(l, k));
  // A line with no trace or span says so with an empty ID: it has none.
  for (const k of ["trace_id", "span_id"]) put(k, at(l, k));
  for (const [prefix, of] of [["attr.", at(l, "attrs")], ["resource.", at(l, "resource")]] as const) {
    if (isObject(of)) for (const k of Object.keys(of).sort()) put(`${prefix}${k}`, of[k]);
  }
  const body = text(at(l, "body")) ?? "";
  if (body !== "") fields.set("body", body);
  const number = typeof at(l, "severity_number") === "number" ? (at(l, "severity_number") as number) : 0;
  const given = text(at(l, "severity")) ?? "";
  const severity = given !== "" ? given : number >= 1 && number <= 24 ? named(number) : "";
  return {
    key: `${String(at(l, "k"))}:${String(at(l, "source_id"))}:${String(at(l, "ordinal"))}:${i}`,
    time: u64(at(l, "time_ns")),
    severity,
    tone: toneOf(severity, number),
    service: text(at(l, "service")) ?? "",
    body,
    fields,
  };
}

interface Read {
  lines: Line[];
  /** What the lines are the first of, when the server holds more: "the newest 100". */
  more: string | null;
  notes: string[];
}

function readAnswer(answer: Answer, query: Query): Read | { why: string } {
  if (answer.kind !== "app-logs") return { why: `a logs panel draws app-logs queries, not ${answer.kind}` };
  const json = answer.json;
  const lines = list(at(json, "lines")).map(lineOf);
  const order = typeof query.order === "string" ? query.order : "newest";
  const n = lines.length.toLocaleString("en-US");
  const more = !wasCut(answer) ? null : order === "newest" ? `the newest ${n}` : `the first ${n} by ${fieldOrder(order)}`;
  const notes: string[] = [];
  const [kept, from] = [u64(at(json, "available_from")), u64(at(json, "from"))];
  if (kept !== null && from !== null && kept > from) notes.push(`Lines before ${clock(kept)} are past the server's retention: none is kept that far back.`);
  return { lines, more, notes };
}

// ---- Explore's Logs, for every line. ----

/**
 * Explore's Logs of the board's project (state.ts's boardLink): the
 * time drawn and the project version on a held board, the range's length on a following one; the
 * query's conditions, its part, and a text. A link carries what narrowed the lines drawn: a query
 * that names a workload opens the project's part that is that workload, by the project's own part
 * ID. Where there is none (no project, or no part of it is the workload), Explore cannot narrow to
 * the workload, and `wide` names the scope whose every line the link opens.
 */
function exploreOf(snapshot: Snapshot, query: Query, text: string): { place: Link; wide: string | null } {
  const strings = (v: unknown) => (Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : []);
  const conditions = { where: strings(query.where), or: strings(query.or), text };
  if (typeof query.part === "string") return { place: boardLink(snapshot, { ...conditions, part: query.part }), wide: null };
  const workload = isObject(query.workload) ? (query.workload as unknown as WorkloadKey) : null;
  if (workload === null) return { place: boardLink(snapshot, { ...conditions, part: null }), wide: null };
  // Under everything the board is of no project: its name is null (dash/opening.ts's openGiven).
  const project = (snapshot.project.name as string | null) ?? null;
  const part = project === null ? undefined : snapshot.project.parts.find((p) => p.workload !== undefined && sameKey(p.workload as WorkloadKey, workload));
  return { place: boardLink(snapshot, { ...conditions, part: part?.id ?? null }), wide: part ? null : (project ?? "everything") };
}

/** A link to Explore's Logs: a new entry, so that Back returns to the board; with a modifier, the browser's own. */
function ExploreLink({ place, drawn, children, title }: { place: Link; drawn: Snapshot; children: string; title?: string }) {
  const acts = useContext(ActsFor);
  return (
    <a
      className="logs-explore"
      href={exploreAddress("logs", place)}
      title={title}
      onClick={(e: MouseEvent<HTMLAnchorElement>) => {
        if (e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
        e.preventDefault();
        // Of the snapshot drawn, or nothing.
        if (acts(drawn)) openExplore("logs", place);
      }}
    >
      {children}
    </a>
  );
}

// ---- The drawing. ----

const lines = (n: number) => `${n.toLocaleString("en-US")} ${n === 1 ? "line" : "lines"}`;
/** The key a pair shows: an attribute's own name; any other field as a query names it. */
const keyOf = (field: string) => (field.startsWith("attr.") ? field.slice(5) : field);

interface ParsedDrawerBody {
  method?: string;
  route?: string;
  status?: string;
  text?: string;
  error?: string;
}

/** Extracts a concise human-readable summary from JSON-encoded structured log bodies so drawer rows never show raw `{"timestamp":...` blobs. */
function parseDrawerBody(body: string): ParsedDrawerBody | null {
  const trimmed = body.trim();
  if (!trimmed.startsWith("{") || !trimmed.endsWith("}")) return null;
  try {
    const raw = JSON.parse(trimmed);
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
    const obj = raw as Record<string, unknown>;
    const pick = (keys: string[]) => {
      for (const k of keys) {
        const v = obj[k];
        if (v !== undefined && v !== null && v !== "" && typeof v !== "object") return String(v);
      }
      return undefined;
    };
    const method = pick(["method", "http_method"]);
    const route = pick(["route", "path", "url"]);
    const status = pick(["status_code", "status"]);
    const error = pick(["error", "err"]);
    const textVal = pick(["message", "msg", "event_name"]);
    if (!method && !route && !status && !error && !textVal) return null;
    return { method, route, status, text: textVal, error };
  } catch {
    return null;
  }
}

function lineMatches(l: Line, query: string): boolean {
  const q = query.toLowerCase();
  if (l.body.toLowerCase().includes(q)) return true;
  if (l.service.toLowerCase().includes(q) || l.severity.toLowerCase().includes(q)) return true;
  for (const v of l.fields.values()) {
    if (v.toLowerCase().includes(q)) return true;
  }
  return false;
}

function detailOf(line: Line): [string, string][] {
  return [...line.fields].map(([k, v]) => [k, (k === "time_ns" || k === "observed_ns") && /^\d{1,20}$/.test(v) ? showTime(BigInt(v)) : v]);
}

function Logs({ snapshot, options: given, open, drew }: RenderProps) {
  const o = given as LogsOptions;
  const queries = snapshot.panel.queries ?? [];
  const query = queries.length === 0 ? null : (snapshot.requests.find((r) => r.query === queries[0].id)?.effective ?? queries[0]);
  const answered = query === null ? undefined : snapshot.answers[query.id];
  const read = useMemo((): Read | { why: string } => {
    if (query === null || answered === undefined) return { why: "This panel has no query to draw." };
    const said = saidOf(answered);
    if (said !== null || !("answer" in answered)) return { why: said ?? "" };
    return readAnswer(answered.answer, query);
  }, [query, answered]);
  const others = queries.slice(1).map((q) => q.id);
  const [typed, setTyped] = useState("");
  const [opened, setOpened] = useState<ReadonlySet<string>>(new Set());
  const searched = typed.trim();
  const acts = useContext(ActsFor);

  const held = "why" in read ? [] : read.lines;
  const shown = useMemo(() => (searched === "" ? held : held.filter((l) => lineMatches(l, searched))), [held, searched]);
  const count = searched === "" ? `${lines(held.length)} held` : `${shown.length.toLocaleString("en-US")} of the ${lines(held.length)} held match`;

  const notes = useMemo(() => {
    if ("why" in read) return [read.why];
    // No lines: why, when the answer says it; only a whole answer that holds none has no lines that match.
    if (held.length === 0) return read.notes.length > 0 ? read.notes : [EMPTY];
    const out: string[] = [];
    if (searched !== "") out.push(count);
    if (read.more !== null) out.push(`More lines than shown: ${read.more}.`);
    out.push(...read.notes);
    if (others.length > 0) out.push(`This panel draws its first query, ${queries[0].id}: ${others.join(", ")} ${others.length === 1 ? "is" : "are"} not drawn.`);
    return out;
  }, [read, held.length, searched, count, others, queries]);

  const values = shown.length;
  const saying = JSON.stringify(notes);
  useEffect(() => drew({ values, said: JSON.parse(saying) as string[] }), [values, saying, drew]);

  if ("why" in read) return <p className="panel-said">{read.why}</p>;
  if (held.length === 0 || query === null)
    return (
      <div className="logs-said">
        {notes.map((n) => (
          <p key={n} className="panel-said">
            {n}
          </p>
        ))}
      </div>
    );

  const ownText = typeof query.text === "string" ? query.text : "";
  const searchAt = exploreOf(snapshot, query, searched || ownText);
  const moreAt = exploreOf(snapshot, query, ownText);
  // A link that cannot narrow to this panel's workload says it opens every line of its scope.
  const scope = searchAt.wide === null ? undefined : `Explore's Logs cannot be narrowed to this panel's workload here: it opens every line of ${searchAt.wide}.`;
  const recordOf = (l: Line) => Object.fromEntries(l.fields) as Record<string, string>;
  const go = (l: Line, el: Element) => {
    const record = recordOf(l);
    const does = rowOpens(o.opens, record);
    // A line acts outward for the snapshot it was drawn from, or not at all; in place, always.
    if (does !== null && !acts(snapshot)) return;
    if (does === "panels") open(o.opens, el, record);
    else if (does === "trace") openTrace(record.trace_id, snapshot);
    else
      setOpened((was) => {
        const next = new Set(was);
        if (!next.delete(l.key)) next.add(l.key);
        return next;
      });
  };

  return (
    <div className="logs-panel">
      <div className="logs-head">
        <input type="search" className="logs-search" aria-label="Search the lines held" placeholder="Text in the line" value={typed} onChange={(e) => setTyped(e.target.value)} />
        <span className="logs-count" aria-live="polite">
          {count}
        </span>
        <ExploreLink place={searchAt.place} drawn={snapshot} title={scope}>
          {searchAt.wide === null ? "Search every line in Logs" : `Search every line of ${searchAt.wide} in Logs`}
        </ExploreLink>
      </div>
      <div className="logs-lines" tabIndex={-1} style={{ "--fields": " minmax(0, max-content)".repeat(o.fields.length) } as CSSProperties}>
        {shown.length === 0 && <p className="logs-none">No line held has “{searched}” in its body.</p>}
        {shown.map((l) => {
          const does = rowOpens(o.opens, recordOf(l)) ?? "place";
          const expanded = does === "place" && opened.has(l.key);
          const act = (e: MouseEvent<HTMLDivElement> | KeyboardEvent<HTMLDivElement>) => go(l, e.currentTarget);
          return [
            <div
              key={l.key}
              className="logs-line"
              data-tone={l.tone}
              data-opens={does}
              data-clicked="line"
              data-traced={l.fields.has("trace_id") ? "yes" : undefined}
              tabIndex={0}
              role={does === "trace" ? "link" : "button"}
              aria-expanded={does === "place" ? expanded : undefined}
              title={does === "panels" ? "Open its panels" : does === "trace" ? "Open its trace in Traces" : expanded ? "Close its fields" : "Open its fields"}
              onClick={act}
              onKeyDown={(e) => {
                if (e.key !== "Enter" && e.key !== " ") return;
                e.preventDefault();
                act(e);
              }}
            >
              <span className="logs-time" title={l.time === null ? undefined : showTime(l.time)}>
                {l.time === null ? "–" : clockTime(l.time)}
              </span>
              <span className="logs-sev" title={l.severity === "" ? "This line has no severity." : undefined}>
                {l.tone === "error" && <StateIcon state="failing" size={9} />}
                {l.severity === "" ? "–" : l.severity}
              </span>
              <span className="logs-service" title={l.service.length > 14 ? l.service : undefined}>
                {l.service || "–"}
              </span>
              <span className="logs-body" title={l.body.length > 80 ? l.body : undefined}>
                {(() => {
                  const p = parseDrawerBody(l.body);
                  if (!p) return l.body;
                  const showRoute = p.route && !o.fields.some((f) => f === "attr.route" || f === "route");
                  const statusNum = p.status ? Number(p.status) : NaN;
                  const statusCls = statusNum >= 500 ? " is-err" : statusNum >= 400 ? " is-warn" : statusNum >= 200 ? " is-ok" : "";
                  return (
                    <span className="logs-parsed">
                      {p.method && <span className="logs-method">{p.method}</span>}
                      {p.status && <span className={`logs-status${statusCls}`}>{p.status}</span>}
                      {showRoute && <span className="logs-route">{p.route}</span>}
                      {p.error && <span className="logs-err">{p.error}</span>}
                      {!p.error && p.text && (!p.method || (p.text !== "http_request_completed" && p.text !== "frontend_access")) && (
                        <span className="logs-msg">{p.text}</span>
                      )}
                      {!p.error && !showRoute && (!p.text || p.text === "http_request_completed" || p.text === "frontend_access") && !p.method && !p.status && l.body}
                    </span>
                  );
                })()}
              </span>
              {o.fields.map((f) => {
                const v = l.fields.get(f);
                // A field the line lacks is left out: its column is blank on this line.
                if (v === undefined) return <span key={f} className="logs-gap" />;
                return (
                  <span key={f} className="logs-field" title={`${f} ${v}`}>
                    <span className="key">{keyOf(f)}</span>
                    <span className="value">{v}</span>
                  </span>
                );
              })}
            </div>,
            expanded && (
              <dl key={`${l.key} detail`} className="logs-detail">
                {detailOf(l).map(([k, v]) => [
                  <dt key={`${k} t`}>{k}</dt>,
                  <dd key={`${k} d`}>{v}</dd>,
                ])}
              </dl>
            ),
          ];
        })}
      </div>
      {notes.some((n) => n !== count) && (
        <ul className="logs-notes">
          {read.more !== null && (
            <li>
              More lines than shown: {read.more}.{" "}
              <ExploreLink place={moreAt.place} drawn={snapshot} title={scope}>
                {moreAt.wide === null ? "Open them in Logs" : `Open every line of ${moreAt.wide} in Logs`}
              </ExploreLink>
              .
            </li>
          )}
          {notes.filter((n) => n !== count && !n.startsWith("More lines than shown")).map((n) => (
            <li key={n}>{n}</li>
          ))}
        </ul>
      )}
    </div>
  );
}

/** No form yet: its fields and opens are edited in { } JSON. */
function NoForm(_: OptionsProps) {
  return <p className="field-help">A logs panel's fields and the panels a line opens are edited in {"{ }"} JSON: fields, the names of the fields each line shows; opens, the ids of panels.</p>;
}

const schema = SCHEMAS["infrensic.dashboard/1"].panels.logs;

export const logs: PanelType = {
  name: "logs",
  schema: { title: schema.title, description: schema.description },
  reads: ["app-logs"],
  options,
  overTime: () => false,
  needsParts: false,
  starter: () => ({ queries: [{ id: "a", kind: "app-logs" }], w: 12, h: 6 }),
  Render: Logs,
  Options: NoForm,
};
