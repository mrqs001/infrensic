// The applications' log lines over the range, as known at K, by the filters in the address:
// chips for the service, the event, field conditions that must all hold (`where`), conditions of
// which one must (`or`), and text in the line.
//
// Lines are paged by the server's cursor. Paging holds its question, the range and K the first
// page was asked with, until it is closed: a following page moves on meanwhile, and the pages
// read neither repeat nor skip a line. A line's request opens every line and span that shares its
// ID. Orchard's query presets apply the filters and aggregates for each question.
//
// Every question is of the page's scope: a project, with the part chosen in the bar's
// part menu, everything, or the sources no project claims; and an answer is drawn only for the
// scope, project version and part it answers (signals.tsx). Pages of older lines belong to the
// question of their first page: when the scope, the part, the project's version, the range, V, K,
// the filters or the size move, they are dropped, never appended to. A line's trace is the whole
// request, asked by its ID of the project with no part, or, under Everything else, of
// everything; the page says which.

import { useContext, useEffect, useMemo, useState } from "react";
import { big, encode, get, type Query } from "../api";
import { heldOf } from "../ask";
import { count, many } from "../format";
import { useQuestion, RereadRegistry, changedSinceFirst, type ExploreFrame, type Scope } from "../scope";
import { setChoice, setFilters, type Filters } from "../state";
import { clock, showTime } from "../time";
import type { LogLine, LogsAnswer, StatsAnswer, TraceAnswer, ValuesAnswer } from "../types";
import { Waterfall } from "../Waterfall";
import { askingKey, askingOf, PartMenu, scopeNote, shownFor, signalParams, traceAsking, traceParams, traceWords, useViewHeld, type Asking } from "./signals";

const SIZES = [10, 50, 100, 500];
const DEFAULT_SIZE = 100;

const NO_HEALTH = ["attr.route!=/healthz", "attr.route!=/readyz"];
const COUNTRY = "attr.geo.country.iso_code";

interface Column {
  /** A field grouped by, or an aggregate. */
  key: string;
  title: string;
  show?: (v: number) => string;
  num?: boolean;
}

interface Preset {
  id: string;
  title: string;
  group: "Quick queries" | "Traffic";
  where: string[];
  or: string[];
  says: string;
  /** The question asked of the lines the chips choose: groups and aggregates, shown as a table. */
  stats?: { by: string[]; agg: string[]; sort?: string; limit?: number; columns: Column[] };
  /** A figure of all the lines: the distinct clients, the frontend's p95. */
  figure?: { agg: string; testid: string; show: (v: number) => string };
}

const PRESETS: Preset[] = [
  {
    id: "routes",
    title: "Routes & status",
    group: "Quick queries",
    where: NO_HEALTH,
    or: [],
    says: "Requests grouped by route and status code, excluding health checks.",
    stats: {
      by: ["attr.route", "attr.status_code"],
      agg: ["count", "avg:attr.duration_ms"],
      sort: "count:desc",
      columns: [
        { key: "attr.route", title: "Route" },
        { key: "attr.status_code", title: "Status" },
        { key: "count", title: "Requests", num: true, show: count },
        { key: "avg:attr.duration_ms", title: "Mean duration", num: true, show: (v) => `${v.toFixed(1)} ms` },
      ],
    },
  },
  { id: "errors", title: "Errors & 5xx", group: "Quick queries", where: [], or: ["severity=ERROR", "attr.status_code>=500"], says: "Lines with severity ERROR or HTTP status 500+." },
  { id: "slow", title: "Slow (>500ms)", group: "Quick queries", where: ["attr.duration_ms>=500"], or: [], says: "Requests taking 500 ms or longer." },
  {
    id: "agents",
    title: "User agents",
    group: "Traffic",
    where: NO_HEALTH,
    or: [],
    says: "Requests grouped by user agent.",
    stats: {
      by: ["attr.user_agent"],
      agg: ["count"],
      sort: "count:desc",
      columns: [
        { key: "attr.user_agent", title: "User agent" },
        { key: "count", title: "Requests", num: true, show: count },
      ],
    },
  },
  {
    id: "clients",
    title: "Clients",
    group: "Traffic",
    where: NO_HEALTH,
    or: [],
    says: "Requests by client IP and distinct client count.",
    stats: {
      by: ["attr.client_ip"],
      agg: ["count"],
      sort: "count:desc",
      columns: [
        { key: "attr.client_ip", title: "Client" },
        { key: "count", title: "Requests", num: true, show: count },
      ],
    },
    figure: { agg: "count_distinct:attr.client_ip", testid: "distinct-clients", show: (v) => `${many(v, "distinct client")}` },
  },
  {
    id: "countries",
    title: "Countries",
    group: "Traffic",
    where: [...NO_HEALTH, `${COUNTRY}?`],
    or: [],
    says: "Top client locations by request count.",
    stats: {
      by: [COUNTRY, "attr.geo.city_name"],
      agg: ["count"],
      sort: "count:desc",
      limit: 500,
      columns: [
        { key: COUNTRY, title: "Country" },
        { key: "attr.geo.city_name", title: "City" },
        { key: "count", title: "Requests", num: true, show: count },
      ],
    },
  },
];

const requestOf = (l: LogLine) => l.attrs["request_id"] ?? l.attrs["request.id"] ?? "";
const lineKey = (l: LogLine) => `${l.k}:${l.source_id}:${l.ordinal}:${l.time_ns}`;
/** What a line's request is found by: its request ID, else its trace. */
const openOf = (l: LogLine) => (requestOf(l) ? requestOf(l) : l.trace_id ? `trace:${l.trace_id}` : "");

interface ParsedLog {
  obj: Record<string, unknown>;
  method?: string;
  route?: string;
  status?: string;
  duration?: string;
  message?: string;
  error?: string;
  chips: [string, string][];
}

function parseLogBody(body: string): ParsedLog | null {
  const trimmed = body.trim();
  if (!trimmed.startsWith("{") || !trimmed.endsWith("}")) return null;
  try {
    const parsed = JSON.parse(trimmed);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return null;
    const obj = parsed as Record<string, unknown>;
    const str = (keys: string[]) => {
      for (const k of keys) {
        const v = obj[k];
        if (v !== undefined && v !== null && v !== "") return String(v);
      }
      return undefined;
    };
    const method = str(["method", "http_method"]);
    const route = str(["route", "path", "url"]);
    const status = str(["status_code", "status"]);
    const durMs = str(["duration_ms"]);
    const reqTime = str(["request_time"]);
    const duration = durMs !== undefined ? `${Number(durMs).toFixed(1)} ms` : reqTime !== undefined ? `${(Number(reqTime) * 1000).toFixed(1)} ms` : undefined;
    const message = str(["message", "msg", "event_name"]);
    const error = str(["error", "err"]);
    const skip = new Set(["timestamp", "time", "ts", "level", "severity", "service", "service_name", "method", "http_method", "route", "path", "url", "status_code", "status", "duration_ms", "request_time", "message", "msg", "event_name", "error", "err", "trace_id", "span_id", "request_id", "upstream_trace_id", "upstream_span_id", "upstream_request_id"]);
    const chips: [string, string][] = [];
    for (const [k, v] of Object.entries(obj)) {
      if (skip.has(k) || v === "" || v === null || v === undefined || typeof v === "object") continue;
      if (chips.length >= 4) break;
      const val = String(v);
      chips.push([k, val.length > 36 ? val.slice(0, 35) + "…" : val]);
    }
    return { obj, method, route, status, duration, message, error, chips };
  } catch {
    return null;
  }
}

function severityTone(sev: string): string {
  const s = sev.toUpperCase();
  if (s.includes("ERR") || s.includes("FATAL") || s.includes("CRIT")) return "failing";
  if (s.includes("WARN")) return "slow";
  if (s.includes("INFO")) return "info";
  return "muted";
}

function LogHistogram({ stats, from, to }: { stats: StatsAnswer | null; from: bigint; to: bigint }) {
  const steps = stats?.steps ?? [];
  const counts: number[] = stats?.groups[0]?.buckets?.map((b) => {
    const v = b?.values?.["count"];
    return typeof v === "number" && v > 0 ? v : 0;
  }) ?? [];
  if (steps.length < 2 || counts.length === 0) return null;
  const max = Math.max(1, ...counts);
  return (
    <div className="log-histogram" role="img" aria-label="Log volume over the time range">
      <div className="log-histogram-bars">
        {counts.map((val, i) => {
          const pct = val > 0 ? Math.max(6, Math.round((val / max) * 100)) : 0;
          const t = steps[i] !== undefined ? clock(big(steps[i])) : "";
          return (
            <span key={i} className="log-hist-col" title={`${t}: ${val.toLocaleString("en-US")} lines`}>
              {val > 0 && <span className="log-hist-bar" style={{ height: `${pct}%` }} />}
            </span>
          );
        })}
      </div>
      <div className="log-histogram-axis">
        <span>{clock(from)}</span>
        <span>peak {max.toLocaleString("en-US")}/bucket</span>
        <span>{clock(to)}</span>
      </div>
    </div>
  );
}

interface Props {
  /** The scope (the frame's), and the part chosen (`part=ID`), read alone under a project. */
  scope: Scope;
  part: string | null;
  frame: ExploreFrame;
  filters: Filters;
  preset: string;
  open: string;
}

/**
 * A page of lines, as answered: the first page's question, which paging asks again with a cursor;
 * which page of it this is; the cursors that led to it; and the question it answers.
 */
interface Page {
  query: Query;
  index: number;
  cursors: string[];
  what: string;
  answer: LogsAnswer;
}

/** The range and K a page was asked with: a request opened from a held page asks with them. */
interface Held {
  open: string;
  of: string;
  frame: Asking;
}

export function Logs({ frame, part, filters, preset, open }: Props) {
  const [size, setSize] = useState(DEFAULT_SIZE);
  const [rawLogs, setRawLogs] = useState(false);
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(() => new Set());
  const toggleExpand = (k: string) =>
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(k)) next.delete(k);
      else next.add(k);
      return next;
    });
  const a = useMemo(() => askingOf(frame, part), [frame, part]);
  const filterKey = JSON.stringify(filters);
  // The question of the first page: its scope, project version and part, its range, V and K
  // (`what`, not a refresh: a following page's pages hold while it moves on), its filters and size.
  const question = `${askingKey(a)} ${frame.what} ${filterKey} ${size}`;
  // Paging: the first page's question, and the cursor of each page read after it. Pages of
  // another question than the one asked now are dropped, never appended to.
  const [kept, setPaging] = useState<{ of: string; frame: Asking; query: Query; cursors: string[] } | null>(null);
  const paging = kept !== null && kept.of === question ? kept : null;
  // A request opened from a held page, and that page's range and K.
  const [held, setHeld] = useState<Held | null>(null);

  const base: Query = { where: filters.where, or: filters.or, text: filters.text || null, limit: size };
  const what = paging ? `logs paged ${encode(paging.query)} ${paging.cursors.join(" ")}` : `logs ${question}`;
  const asked = useQuestion<Page, Asking>(
    paging
      ? async (signal) => {
          const query = { ...paging.query, cursor: paging.cursors[paging.cursors.length - 1] };
          return { query: paging.query, index: paging.cursors.length, cursors: paging.cursors, what, answer: await get<LogsAnswer>("/v1/app/logs", query, signal) };
        }
      : async (signal) => {
          const query: Query = { from: frame.from, to: frame.to, k: frame.k, ...signalParams(a), ...base };
          return { query, index: 0, cursors: [], what, answer: await get<LogsAnswer>("/v1/app/logs", query, signal) };
        },
    what,
    paging ? "" : frame.refresh,
    paging?.frame ?? a,
  );
  // The count and volume histogram share one /v1/app/logs/stats query (whole-window count + 48 buckets).
  const rowFrame = paging?.frame ?? a;
  const histStepS = Math.max(15, Math.round(Number(rowFrame.to - rowFrame.from) / 1e9 / 48));
  const total = useQuestion<StatsAnswer, Asking>(
    (signal) => get<StatsAnswer>("/v1/app/logs/stats", { from: rowFrame.from, to: rowFrame.to, k: rowFrame.k, step_s: histStepS, ...signalParams(rowFrame), where: filters.where, or: filters.or, text: filters.text || null, agg: ["count"] }, signal),
    `logs count ${askingKey(a)} ${frame.what} ${filterKey} ${histStepS}`,
    rowFrame.refresh,
    rowFrame,
  );
  const histShown = shownFor(total, rowFrame);
  // A later page of what no project claims, refused because a project or a token changed since
  // the first page: the lines start again from the first page, and say so once.
  const [restarted, setRestarted] = useState<{ of: string; words: string } | null>(null);
  const rereadRegistry = useContext(RereadRegistry);
  const restartPlace = `${location.search} ${size}`;
  const changed = paging !== null && asked.asked ? changedSinceFirst(asked.status, asked.problem) : null;
  useEffect(() => {
    if (changed === null) return;
    rereadRegistry?.();
    setPaging(null);
    setRestarted({ of: restartPlace, words: `${changed}: the lines were read again from the start.` });
  }, [changed, restartPlace, rereadRegistry]);
  const shown = shownFor(asked, a, (p) => [p.answer]);
  // The count is drawn only for its own question (scope, part, range, V, K and filters): another's
  // kept while this one's is read is not, and one of an earlier refresh says its V and K.
  const count = shownFor(total, rowFrame);
  const counted = count.answer;
  const lineCount = counted ? (counted.groups[0]?.values["count"] ?? null) : null;
  const counting = !total.current;
  const countHeld = lineCount !== null ? heldOf(total, frame).held : null;
  const page = shown.answer;
  const answer = page?.answer ?? null;
  const retained = answer ? big(answer.available_from) : 0n;
  const p = PRESETS.find((x) => x.id === preset) ?? null;
  // The page shown is of the question asked now: until it is, its cursor is not the next page's.
  const answered = page !== null && page.what === what;
  const pageSize = page ? Number(page.query.limit) : size;
  const note = scopeNote(a, "Lines");
  const held1 = page ? heldOf(asked, frame).held : null;
  const requestFrame = held?.open === open && held.of === question ? held.frame : null;
  useViewHeld(held1 ?? (requestFrame && heldOf({ of: requestFrame }, frame).held));

  return (
    <section className="logs" aria-label="Log lines">
      <Presets current={p} filters={filters} />
      <FilterBar a={a} frame={frame} part={part} filters={filters} presetActive={p !== null} traffic={p?.group === "Traffic"} />
      {p && <PresetPanel preset={p} a={a} frame={frame} filters={filters} />}
      <div className="lines-head">
        <h2>Lines{p ? ` of “${p.title}”` : ""}</h2>
        {lineCount !== null ? (
          <span className={`lines-count${countHeld ? " waiting" : ""}`} data-testid="lines-count" data-value={lineCount} title={countHeld ?? undefined}>
            {many(lineCount, "line")} in the range
          </span>
        ) : (
          counting && (
            <span className="lines-count waiting" data-testid="lines-count" aria-busy="true">
              Counting the lines in the range
            </span>
          )
        )}
        {note && (
          <span className="scope-note" data-testid="scope-note">
            {note}
          </span>
        )}
        <span className="lines-size">
          <label className="raw-toggle">
            <input type="checkbox" checked={rawLogs} onChange={(e) => setRawLogs(e.target.checked)} /> Raw JSON
          </label>
          <label htmlFor="lines-size">Lines a page</label>
          <select id="lines-size" value={size} onChange={(e) => setSize(Number(e.target.value))}>
            {SIZES.map((n) => (
              <option key={n} value={n}>
                {n}
              </option>
            ))}
          </select>
        </span>
      </div>
      <LogHistogram stats={histShown.answer} from={rowFrame.from} to={rowFrame.to} />
      {restarted && restarted.of === restartPlace && !paging && (
        <p className="quiet" role="status" data-testid="lines-restarted">
          {restarted.words}
        </p>
      )}
      {shown.problem && changed === null && (
        <p className="problem" data-testid="lines-refused">
          The lines could not be read: {shown.problem}
        </p>
      )}
      {(count.problem || count.words) && <p className="problem">The lines could not be counted: {count.words ?? count.problem}</p>}
      {shown.words && (
        <p className="problem" data-testid="lines-refused">
          {shown.words}
        </p>
      )}
      {answer && retained > rowFrame.from && <p className="quiet">Before {showTime(retained)} is past the server's retention: nothing is kept that far back.</p>}
      {!page && !shown.problem && !shown.words && <p className="quiet" aria-busy="true">Reading the lines</p>}
      {page && page.index > 0 && (
        <p className="paging" data-testid="paging">
          Lines {page.index * pageSize + 1} to {page.index * pageSize + (answer?.lines.length ?? 0)}, newest first, of the question held at K {String(page.query.k)}, from {clock(big(page.query.from as bigint))} to {clock(big(page.query.to as bigint))}. The page moves on meanwhile; these lines do not.
        </p>
      )}
      {held1 && <p className="quiet held">{held1}</p>}
      {countHeld && countHeld !== held1 && (
        <p className="quiet held" data-testid="count-held">
          The line count: {countHeld}
        </p>
      )}
      {answer && answer.lines.length === 0 && <p className="empty">No lines in this range by these filters.</p>}
      {answer && answer.lines.length > 0 && (
        <div className="signals-scroll">
        <table className={`lines${asked.current ? "" : " waiting"}`}>
          <caption className="sr-only">Log lines, newest first</caption>
          <thead>
            <tr>
              <th scope="col">Time</th>
              <th scope="col">Service</th>
              <th scope="col">Severity</th>
              <th scope="col">Line</th>
              <th scope="col">Request</th>
              <th scope="col">
                <span className="sr-only">Open</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {answer.lines.map((l) => {
              const k = lineKey(l);
              const parsed = rawLogs ? null : parseLogBody(l.body);
              const isOpen = expanded.has(k);
              const sev = l.severity || (typeof parsed?.obj.level === "string" ? parsed.obj.level : "");
              return (
                <tr key={k} data-key={k} className={`${open && open === openOf(l) ? "current" : ""}${parsed ? " log-parsed-row" : ""}`}>
                  <td title={showTime(big(l.time_ns))}>{clock(big(l.time_ns))}</td>
                  <td>{l.service}</td>
                  <td>{sev && <span className={`sev-badge sev-${severityTone(sev)}`}>{sev}</span>}</td>
                  <td className="body">
                    {parsed ? (
                      <div className="log-structured">
                        <button type="button" className="log-summary-btn" aria-expanded={isOpen} onClick={() => toggleExpand(k)}>
                          <span className="log-chevron" aria-hidden="true">{isOpen ? "▾" : "▸"}</span>
                          {parsed.method && <span className="log-method">{parsed.method}</span>}
                          {parsed.route && <span className="log-route">{parsed.route}</span>}
                          {parsed.status && <span className={`log-status${Number(parsed.status) >= 500 ? " failing" : Number(parsed.status) >= 400 ? " slow" : ""}`}>{parsed.status}</span>}
                          {parsed.duration && <span className="log-dur">{parsed.duration}</span>}
                          {!parsed.route && parsed.message && <span className="log-msg">{parsed.message}</span>}
                          {parsed.error && <span className="log-err">{parsed.error}</span>}
                          {parsed.chips.map(([ck, cv]) => (
                            <span key={ck} className="log-chip">
                              <span className="log-chip-k">{ck}=</span>
                              {cv}
                            </span>
                          ))}
                        </button>
                        {isOpen && <pre className="log-json-expanded">{JSON.stringify(parsed.obj, null, 2)}</pre>}
                      </div>
                    ) : (
                      l.body
                    )}
                  </td>
                  <td>{requestOf(l)}</td>
                  <td>
                    {openOf(l) && (
                      <button
                        type="button"
                        className="link"
                        aria-label="Its request"
                        onClick={() => {
                          // From a held page, the request is asked as that page was: its range and K.
                          setHeld(page && page.index > 0 && asked.of ? { open: openOf(l), of: question, frame: asked.of } : null);
                          setChoice({ open: openOf(l) });
                        }}
                      >
                        Its request
                      </button>
                    )}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
        </div>
      )}
      <div className="pager">
        {!page && !asked.current && <button type="button" disabled>Older lines</button>}
        {page && answer?.cursor && (
          // The next page of the page shown, by its own cursor: not before that page is the one asked for.
          <button type="button" disabled={!answered} onClick={() => answered && asked.of && (setRestarted(null), setPaging({ of: question, frame: asked.of, query: page.query, cursors: [...page.cursors, answer.cursor!] }))}>
            Older lines
          </button>
        )}
        {paging && (
          <button type="button" onClick={() => setPaging(null)}>
            Back to the newest
          </button>
        )}
        {!paging && answer && !answer.cursor && answer.lines.length > 0 && <span className="quiet">Every line of the range is shown.</span>}
      </div>
      {open && <Request a={a} frame={frame} open={open} held={requestFrame} />}
    </section>
  );
}

const STATUS_QUICK: { id: string; label: string; conds: string[]; tone?: "ok" | "warn" | "err" }[] = [
  { id: "2xx", label: "2xx", conds: ["attr.status_code>=200", "attr.status_code<300"], tone: "ok" },
  { id: "4xx", label: "4xx", conds: ["attr.status_code>=400", "attr.status_code<500"], tone: "warn" },
  { id: "404", label: "404", conds: ["attr.status_code=404"], tone: "warn" },
  { id: "5xx", label: "5xx", conds: ["attr.status_code>=500"], tone: "err" },
  { id: "nohealth", label: "Hide healthchecks", conds: NO_HEALTH },
];

const isStatusCond = (c: string) => c.startsWith("attr.status_code");

function Presets({ current, filters }: { current: Preset | null; filters: Filters }) {
  const hasQuick = (conds: string[]) => conds.every((c) => filters.where.includes(c));
  const toggleQuick = (q: (typeof STATUS_QUICK)[number]) => {
    const active = hasQuick(q.conds);
    let nextWhere = filters.where.filter((c) => !q.conds.includes(c));
    if (!active && q.id !== "nohealth") {
      nextWhere = nextWhere.filter((c) => !isStatusCond(c));
    }
    if (!active) nextWhere = [...nextWhere, ...q.conds];
    setFilters({ ...filters, where: nextWhere });
  };

  return (
    <div className="presets" role="group" aria-label="Quick filters and saved queries">
      <span className="preset-group">
        <span className="quiet">Quick:</span>
        {STATUS_QUICK.map((q) => {
          const active = hasQuick(q.conds);
          return (
            <button
              key={q.id}
              type="button"
              className={q.tone ? `quick-${q.tone}` : undefined}
              aria-pressed={active}
              title={active ? `Click to remove ${q.label} filter` : `Filter by ${q.label}`}
              onClick={() => toggleQuick(q)}
            >
              {q.label}
            </button>
          );
        })}
      </span>
      {(["Quick queries", "Traffic"] as const).map((d) => (
        <span key={d} className="preset-group">
          <span className="quiet">{d}:</span>
          {PRESETS.filter((x) => x.group === d).map((x) => {
            const isActive = current?.id === x.id;
            return (
              <button
                key={x.id}
                type="button"
                aria-pressed={isActive}
                title={isActive ? "Click to turn off preset and reset filters" : x.says}
                onClick={() =>
                  isActive
                    ? setChoice({ preset: "", open: "" }, { where: [], or: [], text: "" })
                    : setChoice({ preset: x.id, open: "" }, { where: x.where, or: x.or, text: "" })
                }
              >
                {x.title}
              </button>
            );
          })}
        </span>
      ))}
    </div>
  );
}

/** A chip of a field set to one value: replaced, or taken away with an empty value. */
function only(filters: Filters, field: string, value: string): Filters {
  const where = filters.where.filter((c) => !c.startsWith(`${field}=`) || c.startsWith(`${field}=~`));
  return { ...filters, where: value ? [...where, `${field}=${value}`] : where };
}

function chosen(filters: Filters, field: string): string {
  const c = filters.where.find((x) => x.startsWith(`${field}=`) && !x.startsWith(`${field}=~`));
  return c ? c.slice(field.length + 1) : "";
}

function FilterBar({ a, frame, part, filters, presetActive, traffic }: { a: Asking; frame: ExploreFrame; part: string | null; filters: Filters; presetActive: boolean; traffic: boolean }) {
  const [text, setText] = useState(filters.text);
  const [condition, setCondition] = useState("");
  const [either, setEither] = useState(false);
  useEffect(() => setText(filters.text), [filters.text]);
  const hasAny = presetActive || filters.where.length > 0 || filters.or.length > 0 || filters.text.length > 0;
  const clearAll = () => {
    setText("");
    setCondition("");
    setChoice({ preset: "", open: "" }, { where: [], or: [], text: "" });
  };
  // The services and events seen in the range: one question, its two parts asked in turn.
  const asked = useQuestion<{ services: ValuesAnswer; events: ValuesAnswer }, Asking>(
    async (signal) => {
      const window = { from: frame.from, to: frame.to, k: frame.k, ...signalParams(a), limit: 200 };
      const services = await get<ValuesAnswer>("/v1/app/logs/values", { ...window, field: "service" }, signal);
      const events = await get<ValuesAnswer>("/v1/app/logs/values", { ...window, field: "attr.event_name" }, signal);
      return { services, events };
    },
    `log choices ${frame.what} ${askingKey(a)}`,
    frame.refresh,
    a,
  );
  const choices = shownFor(asked, a, (c) => [c.services, c.events]);
  const select = (label: string, field: string, answer: ValuesAnswer | undefined) => {
    const now = chosen(filters, field);
    const values = [...new Set([...(answer?.values.map((v) => v.value) ?? []), ...(now ? [now] : [])])].filter(Boolean);
    const id = `choose-${field.replace(/\W/g, "-")}`;
    return (
      <span className="choice">
        <label htmlFor={id}>{label}</label>
        <select id={id} value={now} onChange={(e) => setFilters(only(filters, field, e.target.value))}>
          <option value="">any</option>
          {values.map((v) => (
            <option key={v} value={v}>
              {v}
            </option>
          ))}
        </select>
      </span>
    );
  };
  return (
    <>
      <form
        className="filters"
        aria-label="Filters"
        onSubmit={(e) => {
          e.preventDefault();
          const c = condition.trim();
          const rawText = text.trim();
          // Typing a bare 3-digit HTTP status code (e.g. "404" or "502") filters attr.status_code directly.
          if (/^[1-5]\d\d$/.test(rawText) && !c) {
            const statusCond = `attr.status_code=${rawText}`;
            const nextWhere = filters.where.filter((x) => !isStatusCond(x));
            setFilters({ ...filters, text: "", where: [...nextWhere, statusCond] });
            setText("");
            return;
          }
          setFilters({ text: rawText, where: c && !either ? [...filters.where, c] : filters.where, or: c && either ? [...filters.or, c] : filters.or });
          setCondition("");
        }}
      >
        <PartMenu frame={frame} part={part} />
        {select("Service", "service", choices.answer?.services)}
        {select("Event", "attr.event_name", choices.answer?.events)}
        <label>
          Search <input type="text" placeholder="Text, route, or status (e.g. 404)" value={text} onChange={(e) => setText(e.target.value)} />
        </label>
        <label>
          Condition <input type="text" value={condition} placeholder="attr.status_code=404" onChange={(e) => setCondition(e.target.value)} />
        </label>
        <label>
          <input type="checkbox" checked={either} onChange={(e) => setEither(e.target.checked)} /> OR
        </label>
        <button type="submit">Apply</button>
        {hasAny && (
          <button type="button" className="clear-filters-btn" onClick={clearAll}>
            Clear all
          </button>
        )}
      </form>
      {traffic && <Selectors a={a} frame={frame} filters={filters} />}
      {choices.problem && <p className="quiet">The services and events could not be listed: {choices.problem}</p>}
      {(filters.where.length > 0 || filters.or.length > 0 || filters.text.length > 0) && (
        <ul className="chips" aria-label="Active filters">
          {filters.text && (
            <li key="text">
              text: &ldquo;{filters.text}&rdquo;{" "}
              <button type="button" aria-label="Remove search text" onClick={() => setFilters({ ...filters, text: "" })}>
                ×
              </button>
            </li>
          )}
          {filters.where.map((c, i) => (
            <li key={`w${i}`}>
              {c}{" "}
              <button type="button" aria-label={`Remove ${c}`} onClick={() => setFilters({ ...filters, where: filters.where.filter((_, n) => n !== i) })}>
                ×
              </button>
            </li>
          ))}
          {filters.or.map((c, i) => (
            <li key={`o${i}`}>
              or {c}{" "}
              <button type="button" aria-label={`Remove or ${c}`} onClick={() => setFilters({ ...filters, or: filters.or.filter((_, n) => n !== i) })}>
                ×
              </button>
            </li>
          ))}
        </ul>
      )}
    </>
  );
}

/** The route and client selectors for the traffic queries, from the values of the lines the chips choose. */
function Selectors({ a, frame, filters }: { a: Asking; frame: ExploreFrame; filters: Filters }) {
  const key = JSON.stringify(filters);
  const asked = useQuestion<{ routes: ValuesAnswer; clients: ValuesAnswer }, Asking>(
    async (signal) => {
      const q = (field: string) => get<ValuesAnswer>("/v1/app/logs/values", { from: frame.from, to: frame.to, k: frame.k, ...signalParams(a), where: filters.where.filter((c) => !c.startsWith(`${field}=`)), or: filters.or, field, limit: 500 }, signal);
      const routes = await q("attr.route");
      const clients = await q("attr.client_ip");
      return { routes, clients };
    },
    `log selectors ${frame.what} ${askingKey(a)} ${key}`,
    frame.refresh,
    a,
  );
  const values = shownFor(asked, a, (v) => [v.routes, v.clients]);
  const select = (label: string, field: string, answer: ValuesAnswer | undefined) => {
    const now = chosen(filters, field);
    const list = [...new Set([...(answer?.values.map((v) => v.value) ?? []), ...(now ? [now] : [])])].filter(Boolean);
    const id = `select-${field.replace(/\W/g, "-")}`;
    return (
      <span className="choice">
        <label htmlFor={id}>{label}</label>
        <select id={id} value={now} onChange={(e) => setFilters(only(filters, field, e.target.value))}>
          <option value="">any</option>
          {list.map((v) => (
            <option key={v} value={v}>
              {v}
            </option>
          ))}
        </select>
      </span>
    );
  };
  return (
    <div className="filters selectors">
      {select("Route", "attr.route", values.answer?.routes)}
      {select("Client", "attr.client_ip", values.answer?.clients)}
      {values.problem && <span className="quiet">The routes and clients could not be listed: {values.problem}</span>}
    </div>
  );
}

function PresetPanel({ preset, a, frame, filters }: { preset: Preset; a: Asking; frame: ExploreFrame; filters: Filters }) {
  const key = `${JSON.stringify(filters)} ${askingKey(a)}`;
  const window = { from: frame.from, to: frame.to, k: frame.k, ...signalParams(a), where: filters.where, or: filters.or, text: filters.text || null };
  const askedStats = useQuestion<StatsAnswer, Asking>(
    preset.stats ? (signal) => get<StatsAnswer>("/v1/app/logs/stats", { ...window, by: preset.stats!.by, agg: preset.stats!.agg, sort: preset.stats!.sort, limit: preset.stats!.limit }, signal) : null,
    `preset ${preset.id} ${frame.what} ${key}`,
    frame.refresh,
    a,
  );
  const askedFigure = useQuestion<StatsAnswer, Asking>(preset.figure ? (signal) => get<StatsAnswer>("/v1/app/logs/stats", { ...window, agg: [preset.figure!.agg, "count"] }, signal) : null, `preset figure ${preset.id} ${frame.what} ${key}`, frame.refresh, a);
  // Drawn only for this scope, project version and part; else said in words.
  const stats = { ...askedStats, ...shownFor(askedStats, a) };
  const figure = { ...askedFigure, ...shownFor(askedFigure, a) };
  const notOurs = stats.words ?? figure.words;
  const value = figure.answer?.groups[0]?.values[preset.figure?.agg ?? ""] ?? null;
  const lines = figure.answer?.groups[0]?.values["count"] ?? null;
  const left = figure.answer?.groups[0]?.left_out[preset.figure?.agg ?? ""] ?? 0;
  return (
    <section className="preset" aria-label={preset.title}>
      <h2>{preset.title}</h2>
      <p className="quiet">{preset.says}</p>
      {notOurs && <p className="problem">{notOurs}</p>}
      {(heldOf(stats, frame).held ?? heldOf(figure, frame).held) && <p className="quiet held">{heldOf(stats, frame).held ?? heldOf(figure, frame).held}</p>}
      {preset.figure && (
        <p className="preset-figure">
          {figure.problem && <span className="problem">Could not be read: {figure.problem}</span>}
          {figure.answer && (
            <>
              <strong data-testid={preset.figure.testid}>{value === null ? "No value: no line has the field" : preset.figure.show(value)}</strong>{" "}
              <span className="quiet">
                of {lines === null ? "no" : count(lines)} {lines === 1 ? "line" : "lines"}
                {left ? `; ${count(left)} without the field left out` : ""}
              </span>
            </>
          )}
        </p>
      )}
      {preset.stats && (
        <>
          {stats.problem && <p className="problem">Could not be read: {stats.problem}</p>}
          {stats.answer && stats.answer.groups.length === 0 && <p className="quiet">No line in this range by these chips.</p>}
          {stats.answer && stats.answer.groups.length > 0 && (
            <table className={`preset-table${stats.current ? "" : " waiting"}`}>
              <thead>
                <tr>
                  {preset.stats.columns.map((c) => (
                    <th key={c.key} scope="col" className={c.num ? "num" : undefined}>
                      {c.title}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {stats.answer.groups.map((g, i) => (
                  <tr key={i}>
                    {preset.stats!.columns.map((c) => {
                      const grouped = g.by[c.key];
                      const v = g.values[c.key];
                      const text = grouped !== undefined ? grouped || "none" : v === null || v === undefined ? "not known" : c.show ? c.show(v) : String(v);
                      return (
                        <td key={c.key} className={c.num ? "num" : undefined}>
                          {text}
                        </td>
                      );
                    })}
                  </tr>
                ))}
              </tbody>
            </table>
          )}
          {stats.answer?.truncated && <p className="quiet">More groups matched than are shown.</p>}
        </>
      )}
    </section>
  );
}

/**
 * A line's request: every line that shares its request ID or its trace, and the trace's spans.
 * Opened from a held page, it is asked with that page's range and K, so the line is in it.
 */
function Request({ a, frame, open, held }: { a: Asking; frame: ExploreFrame; open: string; held: Asking | null }) {
  const byTrace = open.startsWith("trace:");
  const id = byTrace ? open.slice(6) : open;
  const window = held ?? frame;
  const askedLines = useQuestion<LogsAnswer, Asking>(
    (signal) => get<LogsAnswer>("/v1/app/logs", { from: window.from, to: window.to, k: window.k, ...signalParams(a), where: [byTrace ? `trace_id=${id}` : `attr.request_id=${id}`], limit: 200, order: "newest" }, signal),
    `${held ? `request ${open} held ${held.from} ${held.to} ${held.k}` : `request ${open} ${frame.what}`} ${askingKey(a)}`,
    held ? "" : frame.refresh,
    held ?? a,
  );
  const lines = shownFor(askedLines, a);
  const traceId = byTrace ? id : lines.answer?.lines.find((l) => l.trace_id)?.trace_id ?? "";
  // Its trace is the whole request: of the project at its version, with no part.
  const whole = traceAsking(held ?? a);
  const askedTrace = useQuestion<TraceAnswer, Asking>(traceId ? (signal) => get<TraceAnswer>(`/v1/app/traces/${traceId}`, { k: window.k, ...traceParams(a) }, signal) : null, `request trace ${open} ${traceId} ${window.from} ${window.to} ${window.k} ${askingKey(whole)}`, held ? "" : frame.refresh, whole);
  const trace = shownFor(askedTrace, whole);
  const said = traceWords(a);
  const sorted = useMemo(() => [...(lines.answer?.lines ?? [])].sort((a, b) => (big(a.time_ns) < big(b.time_ns) ? -1 : big(a.time_ns) > big(b.time_ns) ? 1 : a.ordinal - b.ordinal)), [lines.answer]);
  return (
    <section className="request" aria-label={byTrace ? `Trace ${id}` : `Request ${id}`}>
      <header className="section-head">
        <h2>{byTrace ? `The lines of trace ${id}` : `Request ${id}`}</h2>
        <button type="button" className="link" onClick={() => setChoice({ open: "" })}>
          Close
        </button>
      </header>
      {lines.problem && <p className="problem">Its lines could not be read: {lines.problem}</p>}
      {lines.words && <p className="problem">{lines.words}</p>}
      {lines.answer && (
        <table className="request-lines">
          <caption className="sr-only">Its lines, oldest first</caption>
          <thead>
            <tr>
              <th scope="col">Time</th>
              <th scope="col">Service</th>
              <th scope="col">Severity</th>
              <th scope="col">Event</th>
              <th scope="col">Line</th>
            </tr>
          </thead>
          <tbody>
            {sorted.map((l) => (
              <tr key={lineKey(l)}>
                <td title={showTime(big(l.time_ns))}>{showTime(big(l.time_ns)).split(", ")[1]}</td>
                <td>{l.service}</td>
                <td>{l.severity}</td>
                <td>{l.attrs["event_name"] ?? ""}</td>
                <td className="body">{l.body}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {traceId ? (
        <>
          <h3>
            Its trace <code>{traceId}</code>
          </h3>
          {said && (
            <p className="quiet" data-testid="trace-scope">
              {said}
            </p>
          )}
          {trace.problem && <p className="problem">Its spans could not be read: {trace.problem}</p>}
          {trace.words && <p className="problem">{trace.words}</p>}
          {trace.answer && <Waterfall spans={trace.answer.spans} missingRoot={trace.answer.missing_root} />}
        </>
      ) : (
        lines.answer && <p className="quiet">No line of it names a trace.</p>
      )}
    </section>
  );
}
