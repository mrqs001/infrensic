// Orchard's platform queries cover the collector and its scrape targets, including sources
// with no associated workload.
//
// Under a project its questions are the project's, and a chart that finds none of its sources
// says so and points to Platform of everything. No project claims a collector's figures apart
// from its sources, so under Everything else Platform shows everything, and says so in one line.
// A chart or a table is drawn only for the scope and project version it answers (signals.tsx).

import { useMemo, type MouseEvent } from "react";
import { big, get } from "../api";
import { askSeries, charted, rateWindow, refusals } from "../appq";
import { heldOf, type Asked } from "../ask";
import { Chart, type Incomplete } from "../Chart";
import { byteUnit, bytes, count, perSecond } from "../format";
import { useQuestion, projectOf, type ExploreFrame, type Scope } from "../scope";
import { scopeAddress, setScope, type Frame } from "../state";
import { clock, showTime } from "../time";
import type { AppSeriesAnswer, LogsAnswer } from "../types";
import { askingKey, askingOf, platformParams, shownFor, type Asking } from "./signals";

const TARGETS = "resource.service.name=~backend|postgres-exporter|victoria-metrics|victoria-logs|victoria-traces";
const SERVICES = "service=~orchard-api|orchard-importer|orchard-frontend";
const THROUGHPUT = ["otelcol_exporter_sent_log_records_total", "otelcol_exporter_sent_metric_points_total", "otelcol_receiver_accepted_log_records_total", "otelcol_receiver_accepted_metric_points_total"];

const rate = (v: number) => `${perSecond(v)}/s`;
const whole = (v: number) => (Number.isInteger(v) ? String(v) : v.toFixed(2));
/** A collector counter's name as words: "exporter sent log records". */
const words = (name: string) => name.replace(/^otelcol_/, "").replace(/_total$/, "").replace(/_/g, " ");
const target = (labels: Record<string, string>) => labels["resource.service.name"] ?? labels["label.job"] ?? "a target";

function incomplete(...answers: (AppSeriesAnswer | null | undefined)[]): Incomplete {
  const from = answers.map((a) => (a ? big(a.available_from) : null)).filter((x): x is bigint => x !== null);
  return { refused: refusals(...answers), availableFrom: from.length ? from.reduce((a, b) => (a > b ? a : b)) : null };
}

/** An answer as Platform draws it: only for the scope and project version it answers, else its words. */
type Drawn<T> = Omit<Asked<T, Asking>, "answer" | "problem"> & { answer: T | null; problem: string | null; words: string | null };

function drawn<T>(asked: Asked<T, Asking>, a: Asking): Drawn<T> {
  return { ...asked, ...shownFor(asked, a, (x) => [x].flat()) };
}

export function Platform({ frame }: { scope: Scope; frame: ExploreFrame }) {
  const a = useMemo(() => askingOf(frame, null), [frame]);
  // Of the project under a project; of everything elsewhere (no project claims them apart).
  const scoped = platformParams(a);
  const key = `${frame.what} ${askingKey(a)}`;
  const project = projectOf(frame.scope);
  const ri = rateWindow(frame);
  const panel = <T,>(name: string, ask: (signal: AbortSignal) => Promise<T>) => ({ name, ask });
  const ask = [
    panel("collector", (s) => askSeries(frame, { name: "otelcol_process_memory_rss", fn: "last", agg: "none", ...scoped }, s)),
    panel("targets", (s) => askSeries(frame, { name: "process_resident_memory_bytes", fn: "last", agg: "none", where: [TARGETS], ...scoped }, s)),
    panel("up", (s) => askSeries(frame, { name: "up", fn: "last", agg: "none", where: [TARGETS], ...scoped }, s)),
    panel("up-total", (s) => askSeries(frame, { name: "up", fn: "last", agg: "sum", where: [TARGETS], ...scoped }, s)),
    panel("failed", (s) => askSeries(frame, { name: "~otelcol_exporter_send_failed_.*", fn: "rate", window_s: ri, by: "__name__", ...scoped }, s)),
    panel("failed-hour", (s) => askSeries(frame, { name: "otelcol_exporter_send_failed_log_records_total", fn: "increase", window_s: 3600, ...scoped }, s)),
  ];
  const answers = ask.map((p) => drawn(useQuestion<AppSeriesAnswer, Asking>(p.ask, `platform ${p.name} ${key}`, frame.refresh, a), a)); // eslint-disable-line react-hooks/rules-of-hooks
  const throughput = drawn(useQuestion<AppSeriesAnswer[], Asking>((s) => Promise.all(THROUGHPUT.map((name) => askSeries(frame, { name, fn: "rate", window_s: ri, ...scoped }, s))), `platform throughput ${key}`, frame.refresh, a), a);
  const errors = drawn(useQuestion<LogsAnswer, Asking>((s) => get<LogsAnswer>("/v1/app/logs", { from: frame.from, to: frame.to, k: frame.k, ...scoped, where: [SERVICES], or: ["severity=ERROR", "attr.error?"], limit: 50 }, s), `platform errors ${key}`, frame.refresh, a), a);
  const [collector, targets, up, upTotal, failed, failedHour] = answers;
  /** What a chart that finds nothing says: under a project, that none of its sources is a collector's. */
  const noneOf = (none: string) => (project === null ? none : `No collector target is in ${project}: Platform of everything shows them.`);
  const everything = (e: MouseEvent) => {
    if (e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    e.preventDefault();
    setScope(null, false);
  };
  /** A chart's range and V: those its own answer was asked by, the page's once it is answered again. */
  const on = (a: { of: Frame | null }) => {
    const { at } = heldOf(a, frame);
    return { from: at.from, to: at.to, v: at.v };
  };
  /** What a chart says: the problem, that it is reading, or that the answer is empty; once it draws, the V and K of an earlier answer. */
  const note = (a: { answer: AppSeriesAnswer | AppSeriesAnswer[] | null; problem: string | null; words: string | null; of: Frame | null }, none: string) => {
    if (a.problem) return `Could not be read: ${a.problem}`;
    if (a.words) return a.words;
    if (!a.answer) return "Reading";
    return [a.answer].flat().every((x) => x.series.length === 0) ? noneOf(none) : heldOf(a, frame).held;
  };
  const one = (a: { answer: AppSeriesAnswer | null }, label: (l: Record<string, string>) => string, key: string) => (a.answer ? charted(a.answer, label, key) : []);

  return (
    <section className="platform" aria-label="Platform health">
      <p className="quiet" data-testid="scope-note">
        {project !== null ? (
          <>
            The collector and the targets it scrapes, of {project}'s sources alone: nothing here waits on a tie. The collectors of every source are in{" "}
            <a href={scopeAddress(null, false)} onClick={everything}>
              Platform of everything
            </a>
            .
          </>
        ) : frame.scope === "unclaimed" ? (
          "No project claims the collector's figures apart from its sources, so under Everything else Platform shows the collector and the targets it scrapes, of every source received."
        ) : (
          "The collector and the targets it scrapes, from every source received: nothing here waits on a tie."
        )}
      </p>
      <div className="requests">
        <Chart id="plat-collector" title="Collector memory, resident" {...on(collector)} series={one(collector, (l) => l["resource.service.name"] ?? "collector", "c")} format={bytes} unit={byteUnit(one(collector, () => "", "c"))} waiting={!collector.current} incomplete={incomplete(collector.answer)} note={note(collector, "No collector reported its memory in this range.")} />
        <Chart id="plat-targets" title="Targets' memory, resident" {...on(targets)} series={one(targets, target, "t")} format={bytes} unit={byteUnit(one(targets, target, "t"))} waiting={!targets.current} incomplete={incomplete(targets.answer)} note={note(targets, "No target reported its memory in this range.")} />
        <Chart id="plat-up" title="Up, per target: 1 up, 0 down" {...on(up)} series={one(up, target, "u")} format={whole} waiting={!up.current} incomplete={incomplete(up.answer)} note={note(up, "No target was scraped in this range.")} height={150} />
        <Chart id="plat-up-total" title="Targets up, in all" {...on(upTotal)} series={one(upTotal, () => "up", "ut")} format={whole} waiting={!upTotal.current} incomplete={incomplete(upTotal.answer)} note={note(upTotal, "No target was scraped in this range.")} height={150} />
        <Chart id="plat-failed" title="Exporter failures a second, by what failed" {...on(failed)} series={one(failed, (l) => words(l["__name__"] ?? "failed"), "f")} format={rate} waiting={!failed.current} incomplete={incomplete(failed.answer)} note={note(failed, "No exporter failure was counted in this range.")} />
        <Chart id="plat-failed-hour" title="Log records that failed to send, in the rolling hour" {...on(failedHour)} series={one(failedHour, () => "failed in the hour", "fh")} format={count} waiting={!failedHour.current} incomplete={incomplete(failedHour.answer)} note={note(failedHour, "No failed log record was counted in this range.")} height={150} />
        <div className="wide">
          <Chart
            id="plat-throughput"
            title="Sent and accepted, a second"
            {...on(throughput)}
            series={throughput.answer ? throughput.answer.flatMap((a, i) => charted(a, () => words(THROUGHPUT[i]), `th${i}`)) : []}
            format={rate}
            waiting={!throughput.current}
            incomplete={incomplete(...(throughput.answer ?? []))}
            note={note(throughput, "Nothing was counted sent or accepted in this range.")}
          />
        </div>
      </div>
      <h2>Operational errors</h2>
      <p className="quiet">Lines of the three services of severity ERROR, or with an error field, newest first.</p>
      {errors.problem && <p className="problem">Could not be read: {errors.problem}</p>}
      {errors.words && <p className="problem">{errors.words}</p>}
      {errors.answer && heldOf(errors, frame).held && <p className="quiet held">{heldOf(errors, frame).held}</p>}
      {errors.answer && errors.answer.lines.length === 0 && <p className="quiet">No error in this range{project === null ? "" : ` among ${project}'s sources`}.</p>}
      {errors.answer && errors.answer.lines.length > 0 && (
        <table className={`ops-errors${errors.current ? "" : " waiting"}`}>
          <thead>
            <tr>
              <th scope="col">Time</th>
              <th scope="col">Request</th>
              <th scope="col">Service</th>
              <th scope="col">Severity</th>
              <th scope="col">Error</th>
              <th scope="col">Line</th>
            </tr>
          </thead>
          <tbody>
            {errors.answer.lines.map((l) => (
              <tr key={`${l.k}:${l.source_id}:${l.ordinal}`}>
                <td title={showTime(big(l.time_ns))}>{clock(big(l.time_ns))}</td>
                <td>{l.attrs["request_id"] ?? ""}</td>
                <td>{l.service}</td>
                <td>{l.severity}</td>
                <td>{l.attrs["error"] ?? ""}</td>
                <td className="body">{l.body}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </section>
  );
}
