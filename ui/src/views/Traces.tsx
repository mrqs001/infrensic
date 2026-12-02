// The applications' traces over the range, as known at K: the slowest, the newest, or the failed
// ones. "Failed" asks for traces with a span whose status is an error, newest first: ordering by
// errors alone would list traces that succeeded after them. One opens as a waterfall.
//
// Every question is of the page's scope: a project, with the part chosen in the bar's
// part menu, everything, or the sources no project claims; and a list or a waterfall is drawn
// only for the scope, project version and part it answers (signals.tsx). The list keeps the part;
// a trace opened is the whole request, asked by its ID of the project at its version with no
// part, which the page says when a part is chosen. Under Everything else the server takes no
// scope for one trace, so it is asked of everything, and the page says so.

import { useMemo } from "react";
import { big, get } from "../api";
import { heldOf } from "../ask";
import { millis } from "../format";
import { useQuestion, type ExploreFrame, type Scope } from "../scope";
import { setChoice } from "../state";
import { clock, showTime } from "../time";
import type { TraceAnswer, TracesAnswer } from "../types";
import { Waterfall } from "../Waterfall";
import { askingKey, askingOf, PartMenu, scopeNote, shownFor, signalParams, traceAsking, traceParams, traceWords, type Asking } from "./signals";

const ORDERS = [
  { id: "slowest", title: "Slowest", query: { order: "duration" }, says: "By their root span's duration, longest first; a trace whose root was not received comes after." },
  { id: "newest", title: "Newest", query: { order: "newest" }, says: "By their first span's start, newest first." },
  { id: "failed", title: "Failed", query: { order: "newest", where: ["status=error"] }, says: "Traces with a span whose status is an error, newest first." },
];

export function Traces({ frame, part, order, open }: { scope: Scope; part: string | null; frame: ExploreFrame; order: string; open: string }) {
  const o = ORDERS.find((x) => x.id === order) ?? ORDERS[0];
  const a = useMemo(() => askingOf(frame, part), [frame, part]);
  const asked = useQuestion<TracesAnswer, Asking>(
    (signal) => get<TracesAnswer>("/v1/app/traces", { from: frame.from, to: frame.to, k: frame.k, ...signalParams(a), limit: 100, ...o.query }, signal),
    `traces ${o.id} ${frame.what} ${askingKey(a)}`,
    frame.refresh,
    a,
  );
  const shown = shownFor(asked, a);
  const t = shown.answer;
  const note = scopeNote(a, "Traces");
  const held = t ? heldOf(asked, frame).held : null;
  return (
    <section className="traces" aria-label="Traces">
      <div className="presets" role="group" aria-label="Which traces">
        {ORDERS.map((x) => (
          <button key={x.id} type="button" aria-pressed={x.id === o.id} onClick={() => setChoice({ order: x.id })}>
            {x.title}
          </button>
        ))}
        <PartMenu frame={frame} part={a.part} />
        {note && (
          <span className="scope-note" data-testid="scope-note">
            {note}
          </span>
        )}
      </div>
      <p className="quiet">{o.says}</p>
      {shown.problem && (
        <p className="problem" data-testid="traces-refused">
          The traces could not be read: {shown.problem}
        </p>
      )}
      {shown.words && (
        <p className="problem" data-testid="traces-refused">
          {shown.words}
        </p>
      )}
      {held && <p className="quiet held">{held}</p>}
      {t && big(t.available_from) > frame.from && <p className="quiet">Before {showTime(big(t.available_from))} is past the server's retention.</p>}
      {t && t.traces.length === 0 && <p className="empty">No trace in this range{o.id === "failed" ? " failed" : ""}.</p>}
      {t && t.traces.length > 0 && (
        <div className="signals-scroll">
        <table className={`traces${asked.current ? "" : " waiting"}`}>
          <thead>
            <tr>
              <th scope="col">Start</th>
              <th scope="col">Root span</th>
              <th scope="col">Service</th>
              <th scope="col" className="num">
                Duration
              </th>
              <th scope="col" className="num">
                Spans
              </th>
              <th scope="col">Errors</th>
              <th scope="col">Trace</th>
            </tr>
          </thead>
          <tbody>
            {t.traces.map((x) => (
              <tr key={x.trace_id} data-trace={x.trace_id} className={x.trace_id === open ? "current" : undefined}>
                <td title={showTime(big(x.start_ns))}>{clock(big(x.start_ns))}</td>
                <td>{x.missing_root ? <span className="quiet">root not received</span> : x.root_name}</td>
                <td>{x.root_service ?? ""}</td>
                <td className="num">{x.root_duration_ns === null ? "not known" : millis(Number(big(x.root_duration_ns)) / 1e6)}</td>
                <td className="num">{x.spans}</td>
                <td>{x.errors > 0 ? `${x.errors} failed` : "none"}</td>
                <td>
                  <button type="button" className="link mono" aria-label={`Open trace ${x.trace_id}`} onClick={() => setChoice({ open: x.trace_id })}>
                    {x.trace_id.slice(0, 12)}…
                  </button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
        </div>
      )}
      {t?.truncated && <p className="quiet">More traces matched than the 100 shown.</p>}
      {t && <p className="quiet">{t.note}.</p>}
      {open && <Trace id={open} a={a} />}
    </section>
  );
}

function Trace({ id, a }: { id: string; a: Asking }) {
  // The whole request: of the project at its version, with no part.
  const whole = traceAsking(a);
  const asked = useQuestion<TraceAnswer, Asking>((signal) => get<TraceAnswer>(`/v1/app/traces/${id}`, { k: a.k, ...traceParams(a) }, signal), `trace ${id} ${a.what} ${askingKey(whole)}`, a.refresh, whole);
  const shown = shownFor(asked, whole);
  const said = traceWords(a);
  return (
    <section className="trace" aria-label={`Trace ${id}`}>
      <header className="section-head">
        <h2>
          Trace <code>{id}</code>
        </h2>
        <button type="button" className="link" onClick={() => setChoice({ open: "" })}>
          Close
        </button>
      </header>
      {said && (
        <p className="quiet" data-testid="trace-scope">
          {said}
        </p>
      )}
      {shown.problem && <p className="problem">The trace could not be read: {shown.problem}</p>}
      {shown.words && <p className="problem">{shown.words}</p>}
      {!shown.answer && !shown.problem && !shown.words && <p className="quiet" aria-busy="true">Reading the trace</p>}
      {shown.answer && <Waterfall spans={shown.answer.spans} missingRoot={shown.answer.missing_root} />}
    </section>
  );
}
