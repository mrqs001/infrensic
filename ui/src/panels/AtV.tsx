// What a service was at V: its members, the connections in and out in the lookback before V, and
// the sockets it held listening. As known at K. Under a project both are asked of it, so the map
// is made with its clusters; under Everything, of everything; under Everything else the
// workload with unclaimed=yes and its sockets of everything.

import { get } from "../api";
import { keyId, named, partyNode, sameKey, workloadLabel } from "../parties";
import { useQuestion, hostParams, notAnswered, scopeKey, type Said, type ExploreFrame, type Scope } from "../scope";
import { notOurs } from "../hosts";
import type { Edge, ListenerView, Member, Party, WorkloadAnswer, WorkloadKey } from "../types";
import { workloadParams } from "../views/signals";

const mentions = (p: Party, key: WorkloadKey) => named(p).some((k) => sameKey(k, key));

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

const address = (l: ListenerView) => `${l.bind.ip.includes(":") ? `[${l.bind.ip}]` : l.bind.ip}:${l.bind.port}`;

type Holder = { process: Member["process"]; workload: WorkloadKey | null };
type Socket = Omit<ListenerView, "holders"> & { holders: Holder[] };
const processId = (producer: string, p: Member["process"]) => `${producer}:${p.pid}:${p.start_ticks}:${p.boot_id}`;

export function AtV({ workload, scope = "everything", frame, lookbackS, hostName, onSelect }: { workload: WorkloadKey; scope?: Scope; frame: ExploreFrame; lookbackS: number; hostName: (id: string) => string; onSelect: (key: WorkloadKey) => void }) {
  const id = keyId(workload);
  const of = hostParams(scope, { projectVersion: frame.projectVersion ?? null });
  const scoped = `${scopeKey(scope)} ${String(of.project_version ?? "")}`;
  // The workload is asked again as the list keyed it: under Everything else with unclaimed=yes (views/signals.tsx's workloadParams); its sockets of everything.
  const asked = useQuestion((signal) => get<WorkloadAnswer & Said>("/v1/workload", { ...workload, at: frame.v, k: frame.k, lookback_s: lookbackS, ...workloadParams(scope, { projectVersion: frame.projectVersion ?? null }) }, signal), `at v ${id} ${frame.what} ${lookbackS} ${scoped}`, frame.refresh, frame);
  const ports = useQuestion((signal) => get<{ listeners: Socket[] }>("/v1/listeners", { at: frame.v, k: frame.k, ...of }, signal), `ports ${frame.what} ${scoped}`, frame.refresh, frame);
  const other = asked.answer ? notAnswered(asked.answer, frame) : null;
  const a = other ? null : asked.answer;
  const socketProblem = ports.problem ?? notOurs(ports.answer, frame);
  const sockets = socketProblem ? null : ports.answer;
  // Everything's sockets and the unclaimed workload can name the same process in different clusters.
  const members = new Set(a?.workload.members.map((m) => processId(m.producer, m.process)));
  const owns = (l: Socket, h: Holder) => scope === "unclaimed" ? members.has(processId(l.producer, h.process)) : h.workload !== null && sameKey(h.workload, workload);
  const held = (sockets?.listeners ?? []).filter((l) => l.holders.some((h) => owns(l, h)));
  const minutes = lookbackS % 60 === 0 ? `${lookbackS / 60} ${lookbackS === 60 ? "minute" : "minutes"}` : `${lookbackS} s`;
  const edges = (list: Edge[], side: "client" | "server", cls: string, title: string) => (
    <>
      <h4>{title}</h4>
      {list.length === 0 ? (
        <p className="quiet">Nothing in the {minutes} before V.</p>
      ) : (
        <table className={cls}>
          <thead>
            <tr>
              <th scope="col">{side === "client" ? "Client" : "Server"}</th>
              <th scope="col" className="num">
                Known open
              </th>
              <th scope="col" className="num">
                Possibly open
              </th>
              <th scope="col">What is not certain</th>
              <th scope="col">Decided by</th>
            </tr>
          </thead>
          <tbody>
            {list.map((e, i) => {
              const other = partyNode(side === "client" ? e.client : e.server);
              return (
                <tr key={i} className={e.class === "NodeAgent" ? "agent" : undefined}>
                  <td>
                    {other.key ? (
                      <button type="button" className="link" onClick={() => onSelect(other.key!)}>
                        {other.label}
                      </button>
                    ) : (
                      other.label
                    )}
                  </td>
                  <td className="num">{e.connections}</td>
                  <td className="num">{e.possible}</td>
                  <td>{doubts(e, side, workload).join("; ")}</td>
                  <td>
                    {e.basis}
                    {e.direction_known ? "" : ", direction not known"}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      )}
    </>
  );
  if (!a) return asked.problem || other ? <p className="problem">What it was at V could not be read: {asked.problem ?? other}</p> : <p className="quiet" aria-busy="true">Reading what it was at V</p>;
  return (
    <div className="at-v">
      <h4>Its members</h4>
      <table className="members">
        <thead>
          <tr>
            <th scope="col">Host</th>
            <th scope="col">Process</th>
            <th scope="col">In</th>
            <th scope="col">Seen</th>
          </tr>
        </thead>
        <tbody>
          {a.workload.members.map((m) => (
            <tr key={`${m.producer}:${m.process.pid}:${m.process.start_ticks}`}>
              <td>{hostName(m.producer)}</td>
              <td>PID {m.process.pid}</td>
              <td>{m.pod ?? m.container?.slice(0, 12) ?? m.cgroup ?? ""}</td>
              <td>{m.presence === "Present" ? "there" : m.presence === "Maybe" ? "maybe there" : "gone"}</td>
            </tr>
          ))}
        </tbody>
      </table>
      {edges(a.edges.filter((e) => mentions(e.server, workload)), "client", "incoming", "Who connects to it")}
      {edges(a.edges.filter((e) => mentions(e.client, workload)), "server", "outgoing", "What it connects to")}
      <h4>Listening</h4>
      {socketProblem && <p className="problem">Its sockets could not be read: {socketProblem}</p>}
      {!sockets && !socketProblem && <p className="quiet" aria-busy="true">Reading its listening sockets</p>}
      {sockets && held.length === 0 && <p className="quiet">It held no listening socket at V.</p>}
      {held.length > 0 && (
        <table className="ports">
          <thead>
            <tr>
              <th scope="col" className="num">
                Port
              </th>
              <th scope="col">Address</th>
              <th scope="col">Host</th>
              <th scope="col">Held</th>
            </tr>
          </thead>
          <tbody>
            {held.map((l) => {
              const others = [...new Set(l.holders.filter((h) => !owns(l, h)).map((h) => (h.workload ? workloadLabel(h.workload) : `PID ${h.process.pid}`)))];
              return (
                <tr key={`${l.producer}${l.id}`} data-port={l.bind.port}>
                  <td className="num">{l.bind.port}</td>
                  <td>{address(l)}</td>
                  <td>{hostName(l.producer)}</td>
                  <td>
                    {others.length ? `with ${others.join(", ")}` : "alone"}
                    {l.holders_complete ? "" : ", and others not known"}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      )}
      <p className="quiet">
        Its hosts' agents at V: {a.coverage.map((c) => `${hostName(c.producer)} ${c.coverage === "Yes" ? "watching" : "No" in c.coverage ? `not watching (${c.coverage.No})` : `uncertain (${c.coverage.Uncertain})`}`).join("; ")}.
      </p>
    </div>
  );
}
