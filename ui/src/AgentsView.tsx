import { get } from "./api";
import { useAnswer } from "./ask";
import { hostParams, type ExploreFrame } from "./scope";
import type { Covered, HostMetricsAnswer, MetricPoint, ProducerFacts } from "./types";
import { ago, showTime } from "./time";
import { bytes, said } from "./Usage";

const TEN_MINUTES = 600_000_000_000n;

const latest = (points: MetricPoint[] | undefined) => [...(points ?? [])].reverse().find((p) => p.value !== null)?.value ?? null;

/** A host's own use at V: its busy CPU, memory and CPU pressure, and what its agent could not read. */
function HostNow({ producer, frame }: { producer: string; frame: ExploreFrame }) {
  // Asked of the scope's hosts, as every host question is: of everything under Everything else.
  const asked = useAnswer(
    (signal) => get<HostMetricsAnswer>("/v1/metrics/host", { producers: producer, from: frame.v - TEN_MINUTES, to: frame.v, k: frame.k, devices: "no", ...hostParams(frame.scope, frame) }, signal),
    `host now ${producer} ${frame.what}`,
    frame.refresh,
  );
  const { answer, problem } = asked;
  if (problem) return <span className="quiet">{problem}</span>;
  if (!answer) return <span className="quiet">reading</span>;
  if (answer.state !== "ok") return <span className="quiet">{said(answer.state)}</span>;
  const s = answer.series;
  const cpus = latest(s["cpus"]);
  const used = (() => {
    const total = latest(s["memory_total_bytes"]);
    const available = latest(s["memory_available_bytes"]);
    return total !== null && available !== null ? { total, used: total - available } : null;
  })();
  const pressure = latest(s["pressure_cpu_some"]);
  const load = latest(s["load1"]);
  return (
    <span className="host-now" data-testid={`now-${producer}`}>
      {load !== null && <span>load {load.toFixed(2)}{cpus !== null ? ` on ${cpus} CPUs` : ""}</span>}
      {used && <span>memory {bytes(used.used)} of {bytes(used.total)}</span>}
      {pressure !== null && <span>CPU pressure {(pressure * 100).toFixed(0)}%</span>}
    </span>
  );
}

function coverage(c: Covered | undefined): { text: string; missing: boolean } {
  if (c === undefined) return { text: "Has sent nothing yet", missing: true };
  if (c === "Yes") return { text: "Watching", missing: false };
  return "No" in c ? { text: `Not watching: ${c.No}`, missing: true } : { text: `Uncertain: ${c.Uncertain}`, missing: true };
}

export function AgentsView({ producers, frame }: { producers: ProducerFacts[]; frame: ExploreFrame | null }) {
  const at = frame?.v ?? null;
  if (producers.length === 0) return <p className="empty">No agent is enrolled. Make a join token with infr-server token and enrol a host with infr-agent enrol.</p>;
  return (
    <table className="agents">
      <thead>
        <tr><th>Host</th><th>Agent</th><th>At this time</th><th>What it could not see</th><th>Its use at V</th><th>Last scan</th><th>Last heartbeat</th><th className="num">Records lost</th></tr>
      </thead>
      <tbody>
        {producers.map((p) => {
          const c = coverage(p.records ? p.coverage : undefined);
          const blind = (p.capabilities ?? []).filter((cap) => cap.state !== "ok" && cap.state !== "absent");
          return (
            <tr key={p.producer} className={c.missing ? "missing" : undefined}>
              <td>{p.hostname ?? p.producer.slice(-8)}</td>
              <td>{p.agent_version ? `version ${p.agent_version}` : ""}</td>
              <td>{c.text}</td>
              <td>{blind.length === 0 ? "" : blind.map((cap) => `${cap.name} (${cap.state.replace("_", " ")})`).join(", ")}</td>
              <td>{p.records && frame ? <HostNow producer={p.producer} frame={frame} /> : ""}</td>
              <td>{p.last_scan && at ? <time title={showTime(p.last_scan)}>{ago(p.last_scan, at)}</time> : "none in reach"}</td>
              <td>{p.last_heartbeat && at ? <time title={showTime(p.last_heartbeat)}>{ago(p.last_heartbeat, at)}</time> : "none in reach"}</td>
              <td className="num">{p.lost ?? 0}</td>
            </tr>
          );
        })}
      </tbody>
    </table>
  );
}
