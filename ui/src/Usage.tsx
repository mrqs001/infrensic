// What a workload used over the page's range, as known at K: CPU and memory, one line for each
// unit, container, pod or process it is accounted by, and its hosts' busy CPU. Its members are
// chosen at V, so a service that stopped before the range's end keeps the charts it had. It is
// asked with the scope, as the list that named the workload keyed it (workloadParams), and a
// refusal, or an answer of another project or version, is said in words. A workload made again
// in the range has an incarnation before and one after: each is named by when it began.

import { big, get } from "./api";
import { Chart, buckets, type Rule, type Series } from "./Chart";
import { keyId } from "./parties";
import { notAnswered, useQuestion, type ExploreFrame, type Said, type Scope } from "./scope";
import type { ChartState, Incarnation, MetricPoint, MetricsAnswer, WorkloadKey } from "./types";
import { workloadParams } from "./views/signals";

const MIB = 1024 * 1024;

export const cores = (v: number) => `${v.toFixed(2)} cores`;
export const bytes = (v: number) => (v >= 1024 * MIB ? `${(v / (1024 * MIB)).toFixed(1)} GiB` : `${Math.round(v / MIB)} MiB`);

/** What a chart line that has nothing to draw has to say instead. */
export function said(state: ChartState): string | null {
  if (state === "ok") return null;
  if (state === "off") return "its host's agent reads no metrics";
  if (state === "none") return "no samples known at this place in the log";
  if (state === "waiting") return "waiting for a second reading to make a rate";
  if ("failed" in state) return `could not be read: ${state.failed.replace(/^[^:]*: /, "")}`;
  return `partly read: ${state.partly.replace(/^[^:]*: /, "")}`;
}

/** Ticks in MiB below a GiB, in GiB above it. */
function memoryUnit(series: Series[], rules: Rule[]): number {
  const top = Math.max(0, ...series.flatMap((s) => s.points.map((p) => p.value ?? 0)), ...rules.map((r) => r.value));
  return top >= 1024 * MIB ? 1024 * MIB : MIB;
}

const latest = (points: MetricPoint[] | undefined) => [...(points ?? [])].reverse().find((p) => p.value !== null)?.value ?? null;

/** A bucket's width: the spacing of its points, else the answer's interval. */
function widthOf(points: MetricPoint[] | undefined, fallback: bigint): bigint {
  return points && points.length > 1 ? big(points[1].t) - big(points[0].t) : fallback;
}

/** An incarnation's start, for its order: one that does not say begins first. */
const began = (inc: Incarnation) => (inc.first === null ? -1n : big(inc.first));

export function Usage({ workload, scope, frame, hostName }: { workload: WorkloadKey; scope: Scope; frame: ExploreFrame; hostName: (producer: string) => string }) {
  const asked = useQuestion<MetricsAnswer & Said, ExploreFrame>(
    (signal) => get<MetricsAnswer & Said>("/v1/metrics", { ...workload, from: frame.from, to: frame.to, k: frame.k, members_at: frame.v, devices: "no", ...workloadParams(scope, frame) }, signal),
    `metrics ${keyId(workload)} ${frame.what}`,
    frame.refresh,
    frame,
  );
  // An answer of another project or version is said, not drawn. Under Everything else the
  // workload is asked of no project, as under Everything.
  const other = asked.answer ? notAnswered(asked.answer, frame) : null;
  const answer = other === null ? asked.answer : null;
  if (!answer) return (asked.problem ?? other) ? <p className="problem">Its metrics: {asked.problem ?? other}</p> : <p className="quiet" aria-busy="true">Reading its metrics</p>;
  const interval = big(answer.interval_ns);
  const hosts = new Set(answer.charts.map((c) => c.producer));
  const series = (metric: string, otherwise?: string): Series[] =>
    answer.charts.flatMap((c) =>
      c.incarnations.map((inc) => {
        const points = inc.series[metric] ?? (otherwise ? inc.series[otherwise] : undefined) ?? [];
        // The one that began first is the one before it was made again, whatever the answer's order.
        const first = c.incarnations.every((o) => began(inc) <= began(o));
        return {
          key: `${c.producer}:${inc.subject}`,
          label: `${c.label}${c.incarnations.length > 1 ? (first ? ", before it was made again" : ", made again") : ""}${hosts.size > 1 ? ` on ${hostName(c.producer)}` : ""}`,
          grid: "bucket" as const,
          width: widthOf(points, interval),
          points: buckets(points),
        };
      }),
    );
  // A limit is drawn once, from the first line that has one; the binding one too when it is lower.
  const limit = (metric: string) => answer.charts.flatMap((c) => c.incarnations).map((inc) => latest(inc.series[metric])).find((v) => v !== null) ?? null;
  const memoryRules: Rule[] = [];
  const own = limit("memory_limit_bytes");
  const binding = limit("memory_effective_limit_bytes");
  if (own !== null) memoryRules.push({ label: "limit", value: own });
  if (binding !== null && (own === null || binding < own)) memoryRules.push({ label: "binding limit", value: binding });
  const cpuLimit = limit("cpu_limit_cores");
  const notes = answer.charts.filter((c) => c.state !== "ok").map((c) => `${c.label}: ${said(c.state)}.`);
  const note = notes.length > 0 ? notes.join(" ") : null;
  const fromProcesses = answer.charts.filter((c) => c.incarnations.some((inc) => inc.cpu_from_processes));
  const caption = fromProcesses.length > 0 ? `CPU of ${fromProcesses.map((c) => c.label).join(", ")} is its processes': no controller accounts its cgroup's CPU.` : null;
  const hostSeries: Series[] = answer.hosts.map((h) => ({ key: h.producer, label: hostName(h.producer), grid: "bucket", width: widthOf(h.series["cpu_busy_cores"], interval), points: buckets(h.series["cpu_busy_cores"]) }));
  const cpus = answer.hosts.map((h) => latest(h.series["cpus"])).find((v) => v !== null) ?? null;
  const hostNote = answer.hosts.filter((h) => h.state !== "ok").map((h) => `${hostName(h.producer)}: ${said(h.state)}.`).join(" ") || null;
  const memory = series("memory_working_set_bytes", "memory_rss_bytes");
  const common = { from: frame.from, to: frame.to, v: frame.v };
  return (
    <>
      <Chart id="cpu" title="CPU" {...common} series={series("cpu_cores")} rules={cpuLimit === null ? [] : [{ label: "limit", value: cpuLimit }]} format={cores} note={note} caption={caption} />
      <Chart id="memory" title="Memory in use" {...common} series={memory} rules={memoryRules} format={bytes} unit={memoryUnit(memory, memoryRules)} note={note} />
      <Chart id="host-cpu" title={hosts.size > 1 ? "Its hosts' busy CPU" : "Its host's busy CPU"} {...common} series={hostSeries} rules={cpus === null || hostSeries.length > 1 ? [] : [{ label: "all", value: cpus }]} format={cores} note={hostNote} />
    </>
  );
}
