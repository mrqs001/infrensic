import { useEffect, useRef } from "react";
import { get } from "./api";
import { keyId, kindLabel, named, partyNode, sameKey, workloadLabel } from "./parties";
import { notAnswered, useQuestion, type ExploreFrame, type Said, type Scope } from "./scope";
import type { Covered, Edge, Party, ProducerFacts, WorkloadAnswer, WorkloadKey } from "./types";
import { Usage } from "./Usage";
import { workloadParams, WorkloadLinks, type OutsideEnd } from "./views/signals";

/** Whether a party is, or may be, this workload. */
function mentions(p: Party, key: WorkloadKey): boolean {
  return named(p).some((k) => sameKey(k, key));
}

/** What the row cannot say for certain: about the other party, and about this workload's own side. */
function doubts(e: Edge, side: "client" | "server", workload: WorkloadKey): string[] {
  const [other, own] = side === "client" ? [e.client, e.server] : [e.server, e.client];
  const notes: string[] = [];
  if (e.class === "NodeAgent") notes.push("the host's node agent");
  if (typeof other !== "string" && !("Workload" in other)) notes.push(partyNode(other).detail);
  const rest = named(own).filter((k) => !sameKey(k, workload)).map(workloadLabel);
  if (typeof own !== "string" && "Candidates" in own) notes.push(`on this side it may have been ${rest.join(" or ")} instead`);
  if (typeof own !== "string" && "Holders" in own) notes.push(`it holds the socket together with ${rest.join(", ")}`);
  return notes;
}

interface Props {
  /** /v1/workload and /v1/metrics are asked with the scope (views/signals.tsx's workloadParams). */
  scope: Scope;
  outside?: OutsideEnd;
  workload: WorkloadKey;
  frame: ExploreFrame;
  lookbackS: number;
  producers: ProducerFacts[];
  onSelect: (key: WorkloadKey) => void;
  onClose: () => void;
}

function coverage(c: Covered): string {
  if (c === "Yes") return "Watching";
  return "No" in c ? `Not watching: ${c.No}` : `Uncertain: ${c.Uncertain}`;
}

function EdgeRow({ e, side, workload, onSelect }: { e: Edge; side: "client" | "server"; workload: WorkloadKey; onSelect: (key: WorkloadKey) => void }) {
  const other = partyNode(side === "client" ? e.client : e.server);
  return (
    <tr className={e.class === "NodeAgent" ? "agent" : undefined}>
      <td>{other.key ? <button type="button" className="link" onClick={() => onSelect(other.key!)}>{other.label}</button> : other.label}</td>
      <td className="num">{e.connections}</td>
      <td className="num">{e.possible}</td>
      <td>{doubts(e, side, workload).join("; ")}</td>
      <td>{e.basis}{e.direction_known ? "" : ", direction not known"}</td>
    </tr>
  );
}

export function ServicePanel({ scope, workload, outside, frame, lookbackS, producers, onSelect, onClose }: Props) {
  // Asked as the list keyed it (workloadParams): under a project a workload that is not one of its
  // parts is refused in the server's words; under Everything else, with unclaimed=yes.
  const asked = useQuestion<WorkloadAnswer & Said, ExploreFrame>(
    (signal) => get<WorkloadAnswer & Said>("/v1/workload", { ...workload, at: frame.v, k: frame.k, lookback_s: lookbackS, ...workloadParams(scope, frame) }, signal),
    `workload ${keyId(workload)} ${frame.what} ${lookbackS}`,
    frame.refresh,
    frame,
  );
  // Only an answer of this frame's scope and project version is drawn; another's is said.
  const other = asked.answer ? notAnswered(asked.answer, frame) : null;
  const answer = other === null ? asked.answer : null;
  const problem = asked.problem ?? other;
  // Focus goes to the panel when it opens for a service, so Escape and the keyboard start there.
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => heading.current?.focus(), [keyId(workload)]); // eslint-disable-line react-hooks/exhaustive-deps

  const host = (id: string) => producers.find((p) => p.producer === id)?.hostname ?? id.slice(-8);
  // In: this workload is, or may be, the server. Out: it is, or may be, the client.
  const incoming = answer?.edges.filter((e) => mentions(e.server, workload)) ?? [];
  const outgoing = answer?.edges.filter((e) => mentions(e.client, workload)) ?? [];
  return (
    <aside className="panel" aria-label={`${workloadLabel(workload)}`}>
      <header>
        <h2 ref={heading} tabIndex={-1}>
          {workloadLabel(workload)}
        </h2>
        <p className="kind">{kindLabel(workload.kind)}</p>
        <button type="button" className="close" onClick={onClose} aria-label="Close">
          Close
        </button>
      </header>
      {!answer && !problem && <p className="quiet" aria-busy="true">Reading the workload at V</p>}
      {problem && <p className="problem">{problem}</p>}
      {/* A workload refused under a project (one outside it), or under Everything else (one a project claims), is in Everything. */}
      {scope !== "everything" && asked.status !== null && asked.status >= 400 && asked.status < 500 && (
        <p className="quiet">
          <WorkloadLinks workload={workload} destination={outside} frame={frame} view="map" label={`Open ${workloadLabel(workload)} in Everything`} />
        </p>
      )}
      {answer && (
        <>
          <section>
            <h3>Runs as</h3>
            <table>
              <thead>
                <tr><th>Host</th><th>Process</th><th>In</th><th>Seen</th></tr>
              </thead>
              <tbody>
                {answer.workload.members.map((m) => (
                  <tr key={`${m.producer}:${m.process.pid}:${m.process.start_ticks}`}>
                    <td>{host(m.producer)}</td>
                    <td className="num">PID {m.process.pid}</td>
                    <td>{m.pod ?? m.container?.slice(0, 12) ?? ""}</td>
                    <td>{m.presence === "Present" ? "there" : m.presence === "Maybe" ? "maybe there" : "gone"}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </section>
          {[["Who connects to it", incoming, "client"] as const, ["What it connects to", outgoing, "server"] as const].map(([title, list, side]) => (
            <section key={title}>
              <h3>{title}</h3>
              {list.length === 0 ? (
                <p className="quiet">Nothing in the last {Math.round(lookbackS / 60)} minutes before this time.</p>
              ) : (
                <table>
                  <thead>
                    <tr><th>{side === "client" ? "Client" : "Server"}</th><th className="num">Known open</th><th className="num">Possibly open</th><th></th><th>Decided by</th></tr>
                  </thead>
                  <tbody>{list.map((e, i) => <EdgeRow key={i} e={e} side={side} workload={workload} onSelect={onSelect} />)}</tbody>
                </table>
              )}
            </section>
          ))}
          <section>
            <h3>What it used</h3>
            <Usage workload={workload} scope={scope} frame={frame} hostName={host} />
          </section>
          <section>
            <h3>Its hosts' agents</h3>
            <ul className="plain">
              {answer.coverage.map((c) => (
                <li key={c.producer}>
                  {host(c.producer)}: {coverage(c.coverage)}
                </li>
              ))}
            </ul>
          </section>
        </>
      )}
    </aside>
  );
}
