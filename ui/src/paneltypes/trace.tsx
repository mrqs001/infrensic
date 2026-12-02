// `trace`: one request's spans as a waterfall.
//
// - It reads one `trace` query. Its `trace_id` is written in the query, or is a variable; the
//   starter's is `$trace`, the values of the lines' `trace_id`, which "+ Panel" declares.
// - A header line: the root's name and service, the trace's length, its spans, and its failed
//   spans as a word. Under it the waterfall, the Traces view's own (Waterfall.tsx): each span under
//   its parent, a bar from its start for its length, on an axis the panel's width. A span whose
//   parent was not received, a span ID seen twice and a loop are said as it says them.
// - The server gives at most 10,000 spans; the panel draws the first 2,000 by start, and says how
//   many more, with the way to Traces.
// - Waiting for `$trace`, not found and refused are each said in their own words, and nothing is
//   drawn. A trace of one span says so, with what that span holds, so that one bar is not taken
//   for a broken drawing.
// - The trace before is never drawn as the one chosen now: while a new `$trace` is read, the
//   snapshot kept from the one before is not drawn, and the panel says it is reading.

import { useContext, useEffect, useMemo, type MouseEvent } from "react";
import { big } from "../api";
import { ActsFor } from "../board/Drawer";
import { StateIcon } from "../board/StateIcon";
import type { Query } from "../dash/document";
import { at, list, text, u64 } from "../dash/figures";
import type { OptionsProps, PanelType, RenderProps, Snapshot } from "../dash/registry";
import { SCHEMAS } from "../dash/schemas.gen";
import { FrameContext } from "../dash/snapshots";
import { millis } from "../format";
import { boardLink, exploreAddress, openExplore } from "../state";
import type { SpanView } from "../types";
import { Waterfall } from "../Waterfall";
import "./trace.css";

export const WAITING = "Choose a trace, or open one from a table or a logs panel.";
export const NOT_FOUND = "No span of this trace is kept.";
/** The most spans a panel draws: more are left to Traces. */
export const MOST_DRAWN = 2000;

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
const plural = (n: number, one: string, many = `${one}s`) => `${n.toLocaleString("en-US")} ${n === 1 ? one : many}`;
/** A variable a whole parameter names: "trace" for "$trace". */
const variableOf = (v: unknown): string | null => (typeof v === "string" && /^\$[a-z_][a-z0-9_]*$/.test(v) ? v.slice(1) : null);

function options(raw: unknown): { options: unknown } | { why: string } {
  if (raw !== undefined && !isObject(raw)) return { why: "a trace panel's options are an object" };
  return { options: raw ?? {} };
}

/** What the panel shows: a trace, or words in its place, with what else it says. */
type Shown = { trace: Drawn } | { said: string; why?: string };

interface Drawn {
  id: string;
  /** Every span the answer holds, and those drawn: the first MOST_DRAWN by start. */
  spans: SpanView[];
  drawn: SpanView[];
  missingRoot: boolean;
}

/** A span of the answer, guarded: its IDs and names as text, its start and length as whole nanoseconds. */
function spanOf(raw: unknown): SpanView | null {
  if (!isObject(raw)) return null;
  const [start, took] = [u64(at(raw, "start_ns")), u64(at(raw, "duration_ns"))];
  const id = text(at(raw, "span_id"));
  if (start === null || took === null || id === null) return null;
  const word = (key: string) => text(at(raw, key)) ?? "";
  const attrs = isObject(raw.attrs) ? Object.fromEntries(Object.entries(raw.attrs).map(([k, v]) => [k, typeof v === "string" ? v : JSON.stringify(v)])) : {};
  return { trace_id: word("trace_id"), span_id: id, parent_span_id: word("parent_span_id"), name: word("name"), kind: word("kind"), service: word("service"), start_ns: start, duration_ns: took, status: word("status"), status_message: word("status_message"), attrs, events: list(at(raw, "events")) };
}

/** The panel's trace query, the trace it asked, and what it came to. */
function readOf(snapshot: Snapshot): { query: Query | null; asked: string | null; shown: Shown } {
  const query = (snapshot.panel.queries ?? []).find((q) => q.kind === "trace") ?? (snapshot.panel.queries ?? [])[0] ?? null;
  if (query === null) return { query, asked: null, shown: { said: "This panel has no trace query: give it one, of a trace ID or of $trace." } };
  const request = snapshot.requests.find((r) => r.query === query.id);
  const asked = typeof request?.effective?.trace_id === "string" ? request.effective.trace_id : null;
  const answered = snapshot.answers[query.id];
  if (answered === undefined) return { query, asked, shown: { said: "This panel's trace was not asked." } };
  if ("waiting" in answered) return { query, asked, shown: { said: WAITING } };
  if ("stopped" in answered) return { query, asked, shown: { said: answered.stopped } };
  if ("refused" in answered) {
    if (answered.status === 404) return { query, asked, shown: { said: NOT_FOUND, why: `The server: ${answered.refused.replace(/\.$/, "")}.` } };
    return { query, asked, shown: { said: answered.refused } };
  }
  const json = answered.answer.json;
  const of = text(at(json, "trace_id"));
  if (asked !== null && of !== null && of.toLowerCase() !== asked.toLowerCase()) return { query, asked, shown: { said: `This answer is of the trace ${of}, not ${asked}, so it is not shown.` } };
  const raw = list(at(json, "spans"));
  const spans: SpanView[] = [];
  for (const [i, s] of raw.entries()) {
    const read = spanOf(s);
    if (read === null) return { query, asked, shown: { said: `The trace's answer could not be read: its span ${i + 1} has no ID, start or length.` } };
    spans.push(read);
  }
  if (spans.length === 0) return { query, asked, shown: { said: NOT_FOUND } };
  // The first MOST_DRAWN by start, in the answer's order: a parent starts before what it calls,
  // so none of them is cut from its parent.
  let drawn = spans;
  if (spans.length > MOST_DRAWN) {
    const byStart = spans.map((_, i) => i).sort((a, b) => (big(spans[a].start_ns) < big(spans[b].start_ns) ? -1 : big(spans[a].start_ns) > big(spans[b].start_ns) ? 1 : a - b));
    const kept = new Set(byStart.slice(0, MOST_DRAWN));
    drawn = spans.filter((_, i) => kept.has(i));
  }
  return { query, asked, shown: { trace: { id: of ?? asked ?? "", spans, drawn, missingRoot: at(json, "missing_root") === true || !spans.some((s) => s.parent_span_id === "") } } };
}

/** The trace's extent: its first start, and its length in nanoseconds (at least 1). */
function extentOf(spans: SpanView[]): { start: bigint; length: number } {
  let start = big(spans[0].start_ns);
  let end = start;
  for (const s of spans) {
    const from = big(s.start_ns);
    const to = from + big(s.duration_ns);
    if (from < start) start = from;
    if (to > end) end = to;
  }
  return { start, length: Number(end - start) || 1 };
}

/** The span a header names: the earliest root, or, with none received, the earliest span. */
function rootOf(spans: SpanView[]): { span: SpanView; received: boolean } {
  const earliest = (of: SpanView[]) => of.reduce((a, b) => (big(b.start_ns) < big(a.start_ns) ? b : a));
  const roots = spans.filter((s) => s.parent_span_id === "");
  return roots.length > 0 ? { span: earliest(roots), received: true } : { span: earliest(spans), received: false };
}

/**
 * Traces of the board's project, open at the trace, at the time drawn: its
 * address, and the click that goes there in this tab, a new entry. Leaving can be refused, as for
 * a draft not saved.
 */
function toTraces(id: string, drawn: Snapshot, acts: (drawn: Snapshot) => boolean): { href: string; go: (e: MouseEvent) => void } {
  const link = boardLink(drawn, { open: id });
  const href = exploreAddress("traces", link);
  const go = (e: MouseEvent) => {
    if (e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    e.preventDefault();
    // Of the snapshot drawn, or nothing (Drawer.tsx's ActsFor).
    if (acts(drawn)) openExplore("traces", link);
  };
  return { href, go };
}

function Header({ trace }: { trace: Drawn }) {
  const { span, received } = rootOf(trace.spans);
  const failed = trace.spans.filter((s) => s.status === "error").length;
  const { length } = extentOf(trace.spans);
  return (
    <p className="trace-head">
      <span className={`trace-root${received ? "" : " quiet"}`}>{received ? span.name || "a span with no name" : "root not received"}</span>
      <span className="trace-service">{span.service}</span>
      <span className="trace-took">{millis(length / 1e6)}</span>
      <span className="trace-spans">{plural(trace.spans.length, "span")}</span>
      <span className={`trace-failed${failed > 0 ? " failing" : ""}`}>
        {failed > 0 && <StateIcon state="failing" />}
        {failed > 0 ? `${failed.toLocaleString("en-US")} failed` : "none failed"}
      </span>
      <span className="trace-id mono" title={trace.id}>
        {trace.id.slice(0, 12)}…
      </span>
    </p>
  );
}

/** The axis over the bars: the trace's time at each quarter, on the bars' own track. */
function Axis({ length }: { length: number }) {
  return (
    <div className="trace-axis" aria-hidden="true">
      <span className="trace-ticks">
        {[0, 1, 2, 3, 4].map((q) => (
          <span key={q} className="trace-tick" data-at={q}>
            {q === 0 ? "0 ms" : millis((length * q) / 4 / 1e6)}
          </span>
        ))}
      </span>
    </div>
  );
}

/** A trace of one span: what that span is, and what it holds, said plainly. */
function Alone({ span }: { span: SpanView }) {
  const rows: [string, string][] = [
    ["kind", span.kind || "not said"],
    ["status", span.status === "error" ? `failed${span.status_message ? `: ${span.status_message}` : ""}` : span.status || "not said"],
    ...Object.keys(span.attrs)
      .sort()
      .map((k): [string, string] => [k, span.attrs[k]]),
  ];
  return (
    <div className="trace-alone">
      <p>
        One span is kept of this trace: {span.name || "a span with no name"}, of {span.service || "no service"}, {millis(Number(big(span.duration_ns)) / 1e6)}. No span under it was received.
      </p>
      <dl>
        {rows.map(([k, v]) => (
          <div key={k}>
            <dt>{k}</dt>
            <dd>{v}</dd>
          </div>
        ))}
      </dl>
    </div>
  );
}

function TracePanel({ snapshot, drew }: RenderProps) {
  const frame = useContext(FrameContext);
  const acts = useContext(ActsFor);
  // Read once for each snapshot: up to 10,000 spans, guarded and ranked by start.
  const read = useMemo(() => readOf(snapshot), [snapshot]);
  let shown = read.shown;
  // The trace chosen now, when a variable names it: a snapshot kept from another value is not
  // drawn as this one. The board shows the kept snapshot while the new one is read; this panel
  // says it is reading instead, so that the trace before never stands under the new choice.
  const name = variableOf(read.query?.trace_id);
  if (name !== null && frame !== null && frame.values[name] !== snapshot.values[name]) {
    const now = frame.values[name];
    shown = { said: now === undefined ? WAITING : `Reading the trace ${now}: the one before is not shown.` };
  }
  const more = "trace" in shown ? shown.trace.spans.length - shown.trace.drawn.length : 0;
  const values = "trace" in shown ? shown.trace.drawn.length : 0;
  const words = "said" in shown ? [shown.said] : more > 0 ? [`${plural(more, "more span")}: open the trace in Traces.`] : [];
  const saying = JSON.stringify(words);
  useEffect(() => drew({ values, said: JSON.parse(saying) as string[] }), [values, saying, drew]);

  if ("said" in shown) {
    return (
      <div className="trace-panel trace-words">
        <p className="trace-said">{shown.said}</p>
        {shown.why !== undefined && <p className="trace-why">{shown.why}</p>}
      </div>
    );
  }
  const trace = shown.trace;
  const { length } = extentOf(trace.drawn);
  const traces = toTraces(trace.id, snapshot, acts);
  return (
    <div className="trace-panel">
      <Header trace={trace} />
      <div className="trace-scroll">
        <Axis length={length} />
        <Waterfall spans={trace.drawn} missingRoot={trace.missingRoot} />
        {trace.spans.length === 1 && <Alone span={trace.spans[0]} />}
      </div>
      {more > 0 && (
        <p className="trace-notes">
          {plural(more, "more span")}:{" "}
          <a href={traces.href} onClick={traces.go}>
            open the trace in Traces
          </a>
          .
        </p>
      )}
    </div>
  );
}

/** A trace panel has no options: its query names the trace. */
function NoOptions(_: OptionsProps) {
  return <p className="field-help">A trace panel has no options: its query names the trace, by its ID or by a variable such as $trace.</p>;
}

const schema = SCHEMAS["infrensic.dashboard/1"].panels.trace;

export const trace: PanelType = {
  name: "trace",
  schema: { title: schema.title, description: schema.description },
  reads: ["trace"],
  options,
  overTime: () => false,
  needsParts: false,
  starter: () => ({
    queries: [{ id: "a", kind: "trace", trace_id: "$trace" }],
    variables: [{ name: "trace", title: "Trace", query: { kind: "log-values", field: "trace_id" } }],
    w: 12,
    h: 6,
  }),
  Render: TracePanel,
  Options: NoOptions,
};
