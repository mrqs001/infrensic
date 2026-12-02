// The hosts of the scope: under a project P, P's hosts alone (its clusters' nodes and the
// hosts its parts name); under Everything, every host; under Everything else every host too, since
// no project claims one, and the view says so in one line.
//
// At the top, the combined strip: busy cores and memory added up over the
// hosts that reported, and the busiest host's load and CPU pressure, each with how many hosts
// reported at V and why the others did not. Under it each host at V in one table, then each
// host's own charts over the range (busy CPU, memory, load and pressure), its disks, interfaces
// and mounts. A host's figures are the whole host's, with what else runs on it, and under a
// project they are labelled so. Last, the resource queries for Orchard: CPU
// and working set by namespace, the leading pods by CPU and by working set apart, at V and over
// the range, and how many pods were monitored: under P, of P's workloads alone.
//
// The host charts are the band's own answers, shared: one question per host, never one of a
// host outside the scope. An answer of another project or version is said, and not drawn.

import { useMemo } from "react";
import { big, get } from "../api";
import { heldOf } from "../ask";
import { Chart, pointAt, type Rule, type Series } from "../Chart";
import { byteUnit, bytes, bytesPerSecond, cores, count, many, percent, perSecond, plain } from "../format";
import { across, gridWidth, hostsLine, memoryUsed, notOurs, ofHosts, one, readAt, sameHosts, type Across } from "../hosts";
import { keyId, workloadLabel } from "../parties";
import { useQuestion, hostParams, projectOf, type ExploreFrame, type Scope } from "../scope";
import { openView } from "../shell/Nav";
import { scopeAddress, setScope, viewAddress, type Frame } from "../state";
import { ago, showTime } from "../time";
import type { Covered, Graph, HostMetricsAnswer, MetricPoint, OverviewAnswer, ProducerFacts, WorkloadKey } from "../types";
import { Spark } from "../Spark";
import { said } from "../Usage";
import "./hosts.css";

const coresOf = (v: number) => `${cores(v)} cores`;
const plainOf = (v: number) => v.toFixed(2);
const rateOf = (v: number) => `${perSecond(v)}/s`;

interface Props {
  scope: Scope;
  frame: ExploreFrame;
  graph: Graph;
  producers: ProducerFacts[];
  hosts: HostMetricsAnswer[] | null;
  /** The frame the hosts' answers were asked by. */
  hostsOf: Frame | null;
  problem: string | null;
}

function coverageText(c: Covered | undefined): string {
  if (c === undefined) return "not known at V";
  if (c === "Yes") return "watched at V";
  return "No" in c ? `not watched at V: ${c.No}` : `uncertain at V: ${c.Uncertain}`;
}

const hostName = (producers: ProducerFacts[], id: string) => producers.find((p) => p.producer === id)?.hostname ?? id.slice(-8);

/** Why a host has no reading at V, in words. */
function silence(p: ProducerFacts | undefined, answer: HostMetricsAnswer | undefined): string {
  if (p && !p.records) return p.enrolled === false ? "no agent has enrolled as it" : "its agent has sent nothing";
  const metrics = p?.capabilities?.find((c) => c.name === "metrics");
  if (metrics && (metrics.state === "absent" || metrics.state === "expected_missing")) return "its agent reads no metrics";
  if (!answer) return "not asked";
  if (answer.state === "off") return "its agent reads no metrics";
  if (answer.state === "none" || !Object.values(answer.series).some((s) => s.some((x) => x.value !== null))) return "no readings in this range";
  if (typeof answer.state === "object" && "failed" in answer.state) return said(answer.state) ?? "could not be read";
  return "no reading at V";
}

export function Hosts({ scope, frame, graph, producers, hosts, hostsOf, problem }: Props) {
  const ids = [...new Set([...producers.map((p) => p.producer), ...graph.producers.map((p) => p.producer)])];
  const project = projectOf(scope);
  // Charts of another project or version than the frame's are said, and not drawn.
  const wrong = notOurs(hosts, frame);
  const answers = wrong ? null : hosts;
  // Each host is drawn on the frame its answer was asked by, and says so when it is not the page's.
  const { at, held } = heldOf({ of: hostsOf }, frame);
  const coverage = (id: string) => producers.find((p) => p.producer === id)?.coverage ?? graph.producers.find((p) => p.producer === id)?.coverage;

  if (ids.length === 0) {
    return (
      <div className="hosts-view">
        {project !== null ? (
          <NoHosts project={project} words={`${project} names no host: ${graph.workloads.length === 0 ? "its parts are sources." : "neither its clusters nor its parts name one."}`} testId="no-hosts" everything="Hosts of Everything" />
        ) : (
          <p className="empty">No host is known at this place in the log.</p>
        )}
      </div>
    );
  }
  return (
    <div className="hosts-view">
      <p className="quiet scope-line" data-testid="scope-line">
        {hostsLine(scope, ids.length)}
      </p>
      <HostStrip frame={frame} scope={scope} producers={producers} hosts={answers} hostsOf={hostsOf} problem={problem} notOurs={wrong} label="The hosts combined, over the range" />
      <Glance ids={ids} frame={at} scope={scope} producers={producers} coverage={coverage} answers={answers} why={wrong ?? problem} />
      <Namespaces scope={scope} frame={frame} graph={graph} />
      {ids.map((id) => (
        <Host key={id} id={id} frame={at} held={held} whole={project !== null} facts={producers.find((p) => p.producer === id)} coverage={coverage(id)} answer={answers?.find((h) => h.producer === id) ?? null} waiting={hosts === null && !problem} why={wrong} project={project} />
      ))}
    </div>
  );
}

/** A click this page follows itself: the main button, no key held. */
const plainClick = (e: MouseEvent) => e.button === 0 && !e.metaKey && !e.ctrlKey && !e.shiftKey && !e.altKey;

/**
 * A project with no host: why, in words, and where its telemetry and every host are. Hosts' and
 * Ports' own, so that neither is an empty box.
 */
export function NoHosts({ project, words, testId, everything }: { project: string; words: string; testId: string; everything: string }) {
  return (
    <div className="no-hosts">
      <p className="no-hosts-why" data-testid={testId}>
        {words}
      </p>
      <p className="quiet">
        Its telemetry is read by part in{" "}
        <a href={viewAddress("logs")} onClick={(e) => openView(e, "logs")}>
          {project}'s Logs
        </a>{" "}
        and{" "}
        <a href={viewAddress("traces")} onClick={(e) => openView(e, "traces")}>
          Traces
        </a>
        . Every host the server knows is in{" "}
        <a
          href={scopeAddress(null, false)}
          onClick={(e) => {
            if (!plainClick(e.nativeEvent)) return;
            e.preventDefault();
            setScope(null, false);
          }}
        >
          {everything}
        </a>
        .
      </p>
    </div>
  );
}

// ---- The combined strip: the hosts added up, and the busiest one. ----

interface Tile {
  id: string;
  figure: string;
  detail: string;
  spark: Series | null;
  limit?: Series | null;
  label: string;
  /** Fewer than all the hosts reported at V: a state, said and marked. */
  short: boolean;
}

interface StripProps {
  frame: Frame;
  /** The scope the hosts are of: under a project, its hosts, and said so. */
  scope?: Scope;
  producers: ProducerFacts[];
  /** Each host's own charts over the range: the band's answers. */
  hosts: HostMetricsAnswer[] | null;
  hostsOf: Frame | null;
  problem: string | null;
  /** Why the hosts' answers are not drawn: of another project or version. */
  notOurs?: string | null;
  label: string;
}

/**
 * The hosts combined, over the range: busy cores of all cores and memory in use of all, added up
 * over the hosts that reported in a bucket; load and CPU pressure, the highest host's. Each says
 * how many of the hosts reported at V, and why each other did not. Its test ids are `strip-busy`,
 * `strip-memory`, `strip-load` and `strip-pressure`, each with `.figure`, `.detail` and a spark
 * or `.spark-none`.
 */
export function HostStrip({ frame, scope, producers, hosts, hostsOf, problem, notOurs: wrong = null, label }: StripProps) {
  const combined = useMemo(() => {
    if (!hosts) return null;
    return {
      busy: across(hosts, (a) => one(a, "cpu_busy_cores"), "sum", "busy CPU"),
      cpus: across(hosts, (a) => one(a, "cpus"), "sum", "CPUs"),
      used: across(hosts, memoryUsed, "sum", "memory in use"),
      total: across(hosts, (a) => one(a, "memory_total_bytes"), "sum", "memory"),
      load: across(hosts, (a) => one(a, "load1"), "max", "load"),
      pressure: across(hosts, (a) => one(a, "pressure_cpu_some"), "max", "CPU pressure"),
    };
  }, [hosts]);

  // The hosts' figures are of the V their answers were asked by, and say so when it is not the page's.
  const { at, held } = heldOf({ of: hostsOf }, frame);
  const v = at.v;
  const all = hosts?.length ?? 0;
  /** Who reported in V's bucket, and who did not, with why. */
  const reporting = (c: Across | null): { text: string; short: boolean } => {
    if (!hosts) return { text: "", short: false };
    const r = c ? readAt(c.series, v) : null;
    const t = r && c && r.stale === null ? c.series.points[r.index].t : null;
    const n = t !== null && c ? c.reporting[r!.index] : 0;
    const quiet = hosts.filter((h) => {
      const own = c?.each.find((x) => x.producer === h.producer)?.s ?? null;
      return t === null || own === null || (pointAt(own, t)?.value ?? null) === null;
    });
    const words = quiet.map((h) => `${hostName(producers, h.producer)}: ${silence(producers.find((p) => p.producer === h.producer), h)}`);
    return { text: `${ofHosts(scope, n, all)} reporting at V${words.length ? `; ${words.join("; ")}` : ""}`, short: n < all };
  };
  const leaderOf = (c: Across | null) => {
    const r = c ? readAt(c.series, v) : null;
    const who = r && c ? c.leader[r.index] : null;
    return who ? `highest: ${hostName(producers, who)}` : "";
  };
  const reading = (c: Across | null, format: (n: number) => string) => {
    const r = c ? readAt(c.series, v) : null;
    return r && c ? { text: format(r.value), stale: r.stale, t: c.series.points[r.index].t } : null;
  };
  /** The whole a reading is part of: its own hosts', in its own bucket, or null when not all are known. */
  const whole = (part: Across | null, of: Across | null, r: { t: bigint } | null) => (part && r ? sameHosts(part, of, r.t) : null);

  const tiles: Tile[] = [];
  if (combined) {
    const busy = reading(combined.busy, cores);
    const cpus = whole(combined.busy, combined.cpus, busy);
    const busyWho = reporting(combined.busy);
    tiles.push({
      id: "busy",
      figure: busy ? `${busy.text}${cpus !== null ? ` of ${Number.isInteger(cpus) ? cpus : plain(cpus)}` : ""} cores busy` : "Busy CPU not known",
      detail: [busy?.stale, busy && cpus === null ? "the cores of the hosts reporting are not all known" : null, busyWho.text].filter(Boolean).join("; "),
      spark: combined.busy?.series ?? null,
      limit: combined.cpus?.series ?? null,
      label: "Busy cores over the range, added up across the hosts that reported",
      short: busyWho.short,
    });
    const used = reading(combined.used, bytes);
    const total = whole(combined.used, combined.total, used);
    const usedWho = reporting(combined.used);
    tiles.push({
      id: "memory",
      figure: used ? `${used.text}${total !== null ? ` of ${bytes(total)}` : ""} in use` : "Memory in use not known",
      detail: [used?.stale, usedWho.text].filter(Boolean).join("; "),
      spark: combined.used?.series ?? null,
      limit: combined.total?.series ?? null,
      label: "Memory in use over the range, added up across the hosts that reported",
      short: usedWho.short,
    });
    const load = reading(combined.load, plain);
    const loadWho = reporting(combined.load);
    tiles.push({
      id: "load",
      figure: load ? `${load.text} load, one minute` : "Load not known",
      detail: [load?.stale, leaderOf(combined.load), loadWho.text].filter(Boolean).join("; "),
      spark: combined.load?.series ?? null,
      label: "Load over the range: the highest host's",
      short: loadWho.short,
    });
    const pressure = reading(combined.pressure, percent);
    const pressureWho = reporting(combined.pressure);
    tiles.push({
      id: "pressure",
      figure: pressure ? `${pressure.text} CPU pressure` : "CPU pressure not known",
      detail: ["time some task waited for CPU", pressure?.stale, leaderOf(combined.pressure), pressureWho.text].filter(Boolean).join("; "),
      spark: combined.pressure?.series ?? null,
      label: "CPU pressure over the range: the highest host's",
      short: pressureWho.short,
    });
  }
  if (held) for (const t of tiles) t.detail = [t.detail, held].filter(Boolean).join("; ");

  return (
    <section className="strip" aria-label={label}>
      {wrong && <p className="problem strip-wait">{wrong}</p>}
      {!wrong && problem && <p className="problem">The hosts' figures could not be read: {problem}</p>}
      {!wrong && !combined && !problem && (
        <p className="quiet strip-wait" aria-busy="true">
          Reading the hosts' figures
        </p>
      )}
      {!wrong && combined && tiles.length > 0 && (
        <ul className="tiles">
          {tiles.map((t) => (
            <li key={t.id} className={`tile${t.short ? " short" : ""}`} data-testid={`strip-${t.id}`}>
              <strong className="figure">{t.figure}</strong>
              <span className="detail" id={`strip-${t.id}-detail`}>
                {t.detail}
              </span>
              {t.spark ? <Spark series={t.spark} from={frame.from} to={frame.to} v={frame.v} limit={t.limit} label={t.label} /> : <span className="spark-none">no readings in this range</span>}
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

// ---- Each host at V, in one table. ----

/** A host's own figures at V: of V's own bucket only, never one from before it. */
function atV(answer: HostMetricsAnswer, v: bigint) {
  const now = (s: Series | null) => {
    const r = s ? readAt(s, v) : null;
    return r && r.stale === null ? r.value : null;
  };
  return {
    busy: now(one(answer, "cpu_busy_cores")),
    cpus: now(one(answer, "cpus")),
    used: now(memoryUsed(answer)),
    total: now(one(answer, "memory_total_bytes")),
    load: now(one(answer, "load1")),
    pressure: now(one(answer, "pressure_cpu_some")),
  };
}

function Glance({ ids, frame, scope, producers, coverage, answers, why }: { ids: string[]; frame: Frame; scope: Scope; producers: ProducerFacts[]; coverage: (id: string) => Covered | undefined; answers: HostMetricsAnswer[] | null; why: string | null }) {
  const project = projectOf(scope);
  return (
    <div className="glance-wrap">
      <table className="hosts-glance">
        <caption>{project ? `Each of ${project}'s hosts at V: the whole host, with what else runs on it` : "Each host at V"}</caption>
        <thead>
          <tr>
            <th scope="col">Host</th>
            <th scope="col">At V</th>
            <th scope="col" className="num">
              Busy CPU
            </th>
            <th scope="col" className="num">
              Memory in use
            </th>
            <th scope="col" className="num">
              Load, one minute
            </th>
            <th scope="col" className="num">
              CPU pressure
            </th>
            <th scope="col" className="wide-only">Agent</th>
            <th scope="col" className="wide-only">Last scan</th>
          </tr>
        </thead>
        <tbody>
          {ids.map((id) => {
            const facts = producers.find((p) => p.producer === id);
            const c = coverage(id);
            const state = facts && !facts.records ? (facts.enrolled === false ? (project ? `named by ${project}, never enrolled` : "never enrolled") : "has sent nothing yet") : c === undefined ? "not known" : c === "Yes" ? "watched" : "No" in c ? `not watched: ${c.No}` : `uncertain: ${c.Uncertain}`;
            const missing = !facts?.records || c !== "Yes";
            const answer = answers?.find((a) => a.producer === id);
            const f = answer ? atV(answer, frame.v) : null;
            const quiet = f && f.busy === null && f.used === null && f.load === null && f.pressure === null;
            return (
              <tr key={id} data-host={hostName(producers, id)} className={missing ? "missing" : undefined}>
                <th scope="row">{hostName(producers, id)}</th>
                <td>{state}</td>
                {!f || quiet ? (
                  <td colSpan={4} className="quiet glance-none">
                    {answers === null ? (why ? `not drawn: ${why}` : "reading its figures") : silence(facts, answer)}
                  </td>
                ) : (
                  <>
                    <td className="num">{f.busy === null ? "not known" : `${cores(f.busy)}${f.cpus !== null ? ` of ${Number.isInteger(f.cpus) ? f.cpus : plain(f.cpus)}` : ""} cores`}</td>
                    <td className="num">{f.used === null ? "not known" : `${bytes(f.used)}${f.total !== null ? ` of ${bytes(f.total)}` : ""}`}</td>
                    <td className="num">{f.load === null ? "not known" : plain(f.load)}</td>
                    <td className="num">{f.pressure === null ? "not known" : percent(f.pressure)}</td>
                  </>
                )}
                <td className="wide-only">{facts?.agent_version ? `version ${facts.agent_version}` : ""}</td>
                <td className="wide-only">{facts?.last_scan ? <time title={showTime(big(facts.last_scan))}>{ago(big(facts.last_scan), frame.v)} V</time> : "none in reach"}</td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}

// ---- One host: its own charts over the range, its devices and its mounts. ----

function Host({ id, frame, held, whole, facts, coverage, answer, waiting, why, project }: { id: string; frame: Frame; held: string | null; whole: boolean; facts: ProducerFacts | undefined; coverage: Covered | undefined; answer: HostMetricsAnswer | null; waiting: boolean; why: string | null; project: string | null }) {
  const name = facts?.hostname ?? id.slice(-8);
  const short = id.slice(-8);
  const common = { from: frame.from, to: frame.to, v: frame.v };
  const has = answer && Object.values(answer.series).some((s) => s.some((p) => p.value !== null));
  const metrics = facts?.capabilities?.find((c) => c.name === "metrics");
  const silent = why ?? (!answer ? (waiting ? "reading its charts" : "not asked") : metrics && metrics.state === "absent" ? "its agent reads no metrics" : answer.state === "none" || !has ? "no readings in this range" : answer.state === "off" ? "its agent reads no metrics" : said(answer.state));
  const blind = (facts?.capabilities ?? []).filter((c) => c.state !== "ok" && c.state !== "absent");

  const charts = useMemo(() => {
    if (!answer || !has) return null;
    const busy = one(answer, "cpu_busy_cores", "busy");
    const cpus = one(answer, "cpus");
    const used = memoryUsed(answer);
    const total = one(answer, "memory_total_bytes");
    const latest = (s: Series | null) => (s ? readAt(s, frame.v)?.value ?? null : null);
    const pressure = [one(answer, "pressure_cpu_some", "CPU, some"), one(answer, "pressure_memory_full", "memory, full"), one(answer, "pressure_io_full", "IO, full")].filter((s): s is Series => s !== null);
    return { busy, cpus: latest(cpus), used, total: latest(total), load: one(answer, "load1", "load"), pressure };
  }, [answer, has, frame.v]);

  // Each device: its subject as the agent named it, and its series.
  const devices = (answer?.devices ?? []).map((d) => {
    let subject: Record<string, Record<string, string | number>> = {};
    try {
      subject = JSON.parse(d.subject);
    } catch {
      subject = {};
    }
    // On the host's own grid: the server's buckets, not how often it was sampled.
    const width = gridWidth(answer!);
    const series = (metric: string, label: string): Series | null => {
      const points: MetricPoint[] | undefined = d.series[metric];
      return points && points.length ? { key: `${d.subject}:${metric}`, label, grid: "bucket", width, points: points.map((p) => ({ t: big(p.t), value: p.value })) } : null;
    };
    return { kind: Object.keys(subject)[0] ?? "", info: Object.values(subject)[0] ?? {}, series };
  });
  const disks = devices.filter((d) => d.kind === "disk");
  const nics = devices.filter((d) => d.kind === "interface");
  const mounts = devices.filter((d) => d.kind === "mount");
  const some = (...s: (Series | null)[]) => s.filter((x): x is Series => x !== null);

  return (
    <section className="host" aria-label={`Host ${name}`}>
      <header className="host-head">
        <h2>{name}</h2>
        {whole && (
          <p className="host-whole" data-testid="whole-host">
            The whole host, with what else runs on it
          </p>
        )}
        <p className="quiet">
          {facts?.agent_version ? `agent ${facts.agent_version}; ` : ""}
          {facts?.records === false ? (facts.enrolled === false ? `named by ${project ?? "a project"}, and no agent has enrolled as it` : "has sent nothing yet") : coverageText(coverage)}
          {facts?.last_scan ? `; last scan ${ago(big(facts.last_scan), frame.v)} V` : ""}
          {facts?.last_heartbeat ? `; last heartbeat ${ago(big(facts.last_heartbeat), frame.v)} V` : ""}
          {facts?.lost ? `; ${many(facts.lost, "record")} lost` : ""}
          {blind.length ? `; could not see ${blind.map((c) => `${c.name} (${c.state.replace("_", " ")})`).join(", ")}` : ""}
        </p>
      </header>
      {held && answer && <p className="quiet held">{held}</p>}
      {!charts && <p className="quiet host-none">Its own charts: {silent}.</p>}
      {charts && (
        <div className="host-charts">
          <Chart id={`${short}-busy`} title="Busy CPU" {...common} series={some(charts.busy)} format={coresOf} height={160} rules={charts.cpus === null ? [] : [{ label: "all", value: charts.cpus }]} />
          <Chart id={`${short}-memory`} title="Memory in use" {...common} series={some(charts.used && { ...charts.used, label: "in use" })} format={bytes} height={160} unit={charts.total !== null && charts.total >= 1024 ** 3 ? 1024 ** 3 : 1024 ** 2} rules={charts.total === null ? [] : ([{ label: "all", value: charts.total }] as Rule[])} />
          <Chart id={`${short}-load`} title="Load, one minute" {...common} series={some(charts.load)} format={plainOf} height={160} />
          <Chart id={`${short}-pressure`} title="Pressure: the share of time tasks waited" {...common} series={charts.pressure} format={percent} height={160} />
        </div>
      )}
      {(disks.length > 0 || nics.length > 0) && (
        <div className="host-devices">
          {disks.map((d) => {
            const dev = String(d.info["device"] ?? "");
            return (
              <section key={`disk${dev}`} className="device" aria-label={`Disk ${dev}`}>
                <h3>Disk {dev}</h3>
                <div className="device-charts">
                  <Chart id={`${short}-disk-${dev}`} title="Read and written, a second" {...common} series={some(d.series("read_bytes", "read"), d.series("write_bytes", "written"))} format={bytesPerSecond} unit={byteUnit(some(d.series("read_bytes", "read"), d.series("write_bytes", "written")))} height={140} />
                  <Chart id={`${short}-disk-${dev}-busy`} title="Busy: the share of time it worked" {...common} series={some(d.series("busy", "busy"))} format={percent} height={140} />
                </div>
              </section>
            );
          })}
          {nics.map((d) => {
            const nic = String(d.info["name"] ?? "");
            return (
              <section key={`if${nic}`} className="device" aria-label={`Interface ${nic}`}>
                <h3>Interface {nic}</h3>
                <div className="device-charts">
                  <Chart id={`${short}-if-${nic}`} title="Received and sent, a second" {...common} series={some(d.series("rx_bytes", "received"), d.series("tx_bytes", "sent"))} format={bytesPerSecond} unit={byteUnit(some(d.series("rx_bytes", "received"), d.series("tx_bytes", "sent")))} height={140} />
                  <Chart id={`${short}-if-${nic}-errors`} title="Errors and drops, a second" {...common} series={some(d.series("rx_errors", "errors received"), d.series("tx_errors", "errors sent"), d.series("rx_dropped", "dropped received"), d.series("tx_dropped", "dropped sent"))} format={rateOf} height={140} />
                </div>
              </section>
            );
          })}
        </div>
      )}
      {mounts.length > 0 && (
        <table className="mounts">
          <caption>Mounts at V</caption>
          <thead>
            <tr>
              <th scope="col">Path</th>
              <th scope="col">Device</th>
              <th scope="col" className="num">
                Used
              </th>
              <th scope="col" className="num">
                Free
              </th>
              <th scope="col" className="num">
                Inodes free
              </th>
            </tr>
          </thead>
          <tbody>
            {mounts.map((d) => {
              const at = (metric: string) => {
                const s = d.series(metric, metric);
                return s ? readAt(s, frame.v) : null;
              };
              const size = at("size_bytes");
              const free = at("available_bytes");
              const inodes = at("inodes_free");
              // A mount not read in V's bucket: its last reading, with that reading's own time.
              const before = [size, free, inodes].find((r) => r !== null && r.stale !== null)?.stale ?? null;
              return (
                <tr key={String(d.info["path"])}>
                  <td>
                    {String(d.info["path"] ?? "")}
                    {before && <span className="quiet"> (not read at V; last read {before})</span>}
                  </td>
                  <td>{String(d.info["device"] ?? "")}</td>
                  <td className="num">{size === null || free === null || size.index !== free.index ? "not known" : `${bytes(size.value - free.value)} of ${bytes(size.value)}`}</td>
                  <td className="num">{free === null ? "not known" : bytes(free.value)}</td>
                  <td className="num">{inodes === null ? "not known" : count(inodes.value)}</td>
                </tr>
              );
            })}
          </tbody>
        </table>
      )}
      {answer?.could_not_read && answer.could_not_read.length > 0 && <p className="quiet">Its agent could not read: {answer.could_not_read.map((c) => c.reason ?? c.scope.metrics.what).join("; ")}.</p>}
      {facts?.last_scan && <p className="sr-only">Last scan at {showTime(big(facts.last_scan))}</p>}
    </section>
  );
}

// ---- Resource usage: CPU and working set by namespace, the leaders, the pods. ----

/** A workload's group: its Kubernetes namespace, or what it is. */
function groupOf(k: WorkloadKey): string {
  switch (k.kind) {
    case "K8s":
      return `namespace ${k.namespace}`;
    case "Unit":
      return "systemd units";
    case "Container":
    case "Compose":
      return "containers";
    case "Process":
      return "processes";
    default:
      return "not identified";
  }
}

/** One pod, or outside Kubernetes one unit, container or process: its figures at V and over the range. */
interface Leader {
  id: string;
  label: string;
  cpu: number | null;
  memory: number | null;
  cpuOver: { mean: number; peak: number } | null;
  memoryOver: { mean: number; peak: number } | null;
}

function Leaders({ className, caption, rows, columns, none, waiting }: { className: string; caption: string; rows: Leader[]; columns: [string, (l: Leader) => string][]; none: string; waiting: boolean }) {
  return (
    <div className="leader-table">
      <table className={`${className}${waiting ? " waiting" : ""}`}>
        <caption>{caption}</caption>
        <thead>
          <tr>
            <th scope="col">Pod or service</th>
            {columns.map(([head]) => (
              <th key={head} scope="col" className="num">
                {head}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {rows.map((l) => (
            <tr key={l.id}>
              <td>{l.label}</td>
              {columns.map(([head, cell]) => (
                <td key={head} className="num">
                  {cell(l)}
                </td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
      {rows.length === 0 && <p className="quiet">{none}</p>}
    </div>
  );
}

function Namespaces({ scope, frame, graph }: { scope: Scope; frame: ExploreFrame; graph: Graph }) {
  const stepS = Number(frame.step / 1_000_000_000n);
  const project = projectOf(scope);
  // Of the project's workloads alone under a project; of everything under Everything else, which the route does not answer.
  const asked = useQuestion((signal) => get<OverviewAnswer>("/v1/metrics/overview", { from: frame.from, to: frame.to, step_s: stepS, members_at: frame.v, k: frame.k, ...hostParams(scope, frame) }, signal), `namespaces ${frame.what}`, frame.refresh, frame);
  const wrong = notOurs(asked.answer, frame);
  const answer = wrong ? null : asked.answer;
  const { at: answeredAt, held } = heldOf(asked, frame);
  const { rows, leaders } = useMemo(() => {
    const a = answer;
    if (!a) return { rows: null, leaders: [] as Leader[] };
    const steps = a.steps.map(big);
    const width = big(a.step_ns);
    const series = (values: (number | null)[]): Series => ({ key: "x", label: "x", grid: "bucket", width, points: steps.map((s, i) => ({ t: s, value: values[i] ?? null })) });
    // A value at V is V's own bucket's: a stale one is not added to a sum at V.
    const now = (values: (number | null)[]) => {
      const r = readAt(series(values), answeredAt.v);
      return r && r.stale === null ? r.value : null;
    };
    const over = (values: (number | null)[]) => {
      const known = values.filter((x): x is number => x !== null);
      return known.length ? { mean: known.reduce((x, y) => x + y, 0) / known.length, peak: Math.max(...known) } : null;
    };
    const rows = a.workloads.map((w) => ({ w, group: groupOf(w.workload), cpu: now(w.cpu_cores.values), memory: now(w.memory_bytes.values) }));
    // Each pod its own leader, never its replicas added together; outside Kubernetes, each unit,
    // container or process the workload's figures are made of. A workload of one is its own total.
    const leaders: Leader[] = a.workloads.flatMap((w) =>
      w.contributors.map((c, i) => {
        const cpu = c.cpu_cores ?? (w.of === 1 ? w.cpu_cores.values : []);
        const memory = c.memory_bytes ?? (w.of === 1 ? w.memory_bytes.values : []);
        const shared = w.contributors.filter((d) => d.pod && d.pod === c.pod && d.producer === c.producer).length > 1;
        const label = c.pod ? `${w.workload.namespace}/${c.pod}${shared ? `, ${c.label}` : ""}` : w.contributors.length === 1 ? workloadLabel(w.workload) : `${workloadLabel(w.workload)}, ${c.label}`;
        return { id: `${keyId(w.workload)}|${c.producer}|${i}`, label, cpu: now(cpu), memory: now(memory), cpuOver: over(cpu), memoryOver: over(memory) };
      }),
    );
    return { rows, leaders };
  }, [answer, answeredAt.v]);

  const groups = useMemo(() => {
    if (!rows) return [];
    const by = new Map<string, { group: string; n: number; cpu: number | null; memory: number | null }>();
    for (const r of rows) {
      const g = by.get(r.group) ?? { group: r.group, n: 0, cpu: null, memory: null };
      g.n += 1;
      if (r.cpu !== null) g.cpu = (g.cpu ?? 0) + r.cpu;
      if (r.memory !== null) g.memory = (g.memory ?? 0) + r.memory;
      by.set(r.group, g);
    }
    return [...by.values()].sort((a, b) => (b.cpu ?? -1) - (a.cpu ?? -1) || a.group.localeCompare(b.group));
  }, [rows]);
  // The ten largest by one figure, each with one; ties by name.
  const top = (by: (l: Leader) => number | null | undefined) =>
    leaders
      .filter((l) => by(l) !== null && by(l) !== undefined)
      .sort((a, b) => by(b)! - by(a)! || a.label.localeCompare(b.label))
      .slice(0, 10);
  const cpuNow = top((l) => l.cpu);
  const memoryNow = top((l) => l.memory);
  const cpuRange = top((l) => l.cpuOver?.mean);
  const memoryRange = top((l) => l.memoryOver?.mean);
  // The pods monitored at V: of the map's workloads, which are the scope's; under Everything else
  // the map holds only what no project claims, so the pods are those the answer's workloads ran in.
  const pods = new Set<string>();
  const podNamespaces = new Set<string>();
  if (scope === "unclaimed") {
    for (const w of answer?.workloads ?? [])
      for (const c of w.contributors) {
        if (!c.pod) continue;
        pods.add(`${c.producer}/${w.workload.namespace}/${c.pod}`);
        podNamespaces.add(`${w.workload.authority}/${w.workload.namespace}`);
      }
  } else {
    for (const w of graph.workloads) {
      for (const m of w.members) {
        if (!m.pod) continue;
        pods.add(`${m.producer}/${w.key.namespace}/${m.pod}`);
        podNamespaces.add(`${w.key.authority}/${w.key.namespace}`);
      }
    }
  }
  const whose = project ? `${project}'s workloads` : "every service";

  return (
    <section className="namespaces" aria-label="By namespace">
      <header className="namespaces-head">
        <h2>By namespace</h2>
        <p data-testid="pods">{pods.size === 0 ? "No Kubernetes pod was monitored at V." : `${many(pods.size, "pod")} monitored at V, in ${many(podNamespaces.size, "namespace")}.`}</p>
      </header>
      <p className="quiet">
        Resource usage for {whose}: each Kubernetes namespace, and the other services by what they are. Sums are of the services with a reading in V's own step. A leader is one pod, never its replicas added together; outside Kubernetes it is one unit, container or process. CPU and working set are ranked apart.
      </p>
      {wrong && <p className="problem">{wrong}</p>}
      {!wrong && asked.problem && <p className="problem">Could not be read: {asked.problem}</p>}
      {held && rows && <p className="quiet held">{held}</p>}
      {!rows && !asked.problem && !wrong && (
        <p className="quiet" aria-busy="true">
          Reading the CPU and memory of {whose}
        </p>
      )}
      {rows && (
        <div className="leaders">
          <table className={`by-namespace${asked.current ? "" : " waiting"}`}>
            <caption>CPU and working set at V, by namespace</caption>
            <thead>
              <tr>
                <th scope="col">Namespace</th>
                <th scope="col" className="num">
                  Services
                </th>
                <th scope="col" className="num">
                  CPU
                </th>
                <th scope="col" className="num">
                  Working set
                </th>
              </tr>
            </thead>
            <tbody>
              {groups.map((g) => (
                <tr key={g.group}>
                  <td>{g.group}</td>
                  <td className="num">{g.n}</td>
                  <td className="num">{g.cpu === null ? "no CPU known" : coresOf(g.cpu)}</td>
                  <td className="num">{g.memory === null ? "no memory known" : bytes(g.memory)}</td>
                </tr>
              ))}
            </tbody>
          </table>
          <Leaders className="leaders-now" waiting={!asked.current} caption="Leaders at V, by CPU" rows={cpuNow} none="No pod or service had a CPU reading at V." columns={[["CPU", (l) => coresOf(l.cpu!)], ["Working set", (l) => (l.memory === null ? "not known" : bytes(l.memory))]]} />
          <Leaders className="leaders-memory-now" waiting={!asked.current} caption="Leaders at V, by working set" rows={memoryNow} none="No pod or service had a working set reading at V." columns={[["Working set", (l) => bytes(l.memory!)], ["CPU", (l) => (l.cpu === null ? "not known" : coresOf(l.cpu))]]} />
          <Leaders className="leaders-range" waiting={!asked.current} caption="Leaders over the range, by mean CPU" rows={cpuRange} none="No pod or service had a CPU reading in the range." columns={[["Mean", (l) => coresOf(l.cpuOver!.mean)], ["Peak", (l) => coresOf(l.cpuOver!.peak)]]} />
          <Leaders className="leaders-memory-range" waiting={!asked.current} caption="Leaders over the range, by mean working set" rows={memoryRange} none="No pod or service had a working set reading in the range." columns={[["Mean", (l) => bytes(l.memoryOver!.mean)], ["Peak", (l) => bytes(l.memoryOver!.peak)]]} />
        </div>
      )}
    </section>
  );
}
