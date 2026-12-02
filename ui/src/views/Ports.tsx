// What listened where at V, as known at K, held by whom, each host's coverage then, and what
// changed since an earlier time. Only TCP listening sockets: the agent reads no UDP sockets and
// no NAT rules.
//
// Of a scope: under a project P, the sockets P's workloads hold on its hosts; a socket
// handed between one of P's parts and a workload outside P names the outside holder. Under
// Everything else every socket, since no project claims one, and the view says so in one line.
// An answer of another project or version is said, and not drawn.

import { useState } from "react";
import { get } from "../api";
import { notOurs, portsLine } from "../hosts";
import { workloadLabel } from "../parties";
import { useQuestion, hostParams, projectOf, type ExploreFrame, type Scope } from "../scope";
import type { Covered, ProducerFacts, WorkloadKey } from "../types";
import { NoHosts } from "./Hosts";
import "./hosts.css";

interface Holder {
  process: { pid: number };
  workload: WorkloadKey | null;
}

interface Listener {
  producer: string;
  id: string;
  netns: number;
  bind: { ip: string; port: number };
  presence: "Present" | "Maybe" | "Gone";
  holders: Holder[];
  holders_complete: boolean;
  socket_unit: string | null;
}

interface ListenersAnswer {
  listeners: Listener[];
  says: string;
}

interface DiffAnswer {
  hosts: {
    producer: string;
    known: boolean;
    went: Listener[];
    came: Listener[];
    /** `outside`: under a project, the holders that are not its parts. */
    holders_changed: { socket: Listener; holders_before: Holder[]; holders_after: Holder[]; outside?: WorkloadKey[] }[];
  }[];
}

const MINUTE = 60_000_000_000n;

function held(holders: Holder[], complete: boolean): string {
  const names = [...new Set(holders.map((h) => (h.workload ? workloadLabel(h.workload) : `PID ${h.process.pid}`)))];
  return names.join(", ") + (complete ? "" : names.length ? ", and others not known" : "not known");
}

function coverageText(c: Covered | undefined, p: ProducerFacts): string {
  if (!p.records) return p.enrolled === false ? "never enrolled" : "has sent nothing yet";
  if (c === undefined) return "not known";
  if (c === "Yes") return "watched";
  return "No" in c ? `not watched: ${c.No}` : `uncertain: ${c.Uncertain}`;
}

const address = (l: Listener) => `${l.bind.ip.includes(":") ? `[${l.bind.ip}]` : l.bind.ip}:${l.bind.port}`;

export function Ports({ scope, frame, producers }: { scope: Scope; frame: ExploreFrame; producers: ProducerFacts[] }) {
  const [since, setSince] = useState(5);
  const { v: at, k } = frame;
  const project = projectOf(scope);
  // Of the project under a project; of everything under Everything else, which these routes do not answer.
  const params = hostParams(scope, frame);
  const listening = useQuestion((signal) => get<ListenersAnswer>("/v1/listeners", { at, k, ...params }, signal), `listeners ${frame.what}`, frame.refresh, frame);
  const changes = useQuestion((signal) => get<DiffAnswer>("/v1/listeners/diff", { from: at - BigInt(since) * MINUTE, to: at, k, ...params }, signal), `listeners diff ${frame.what} ${since}`, frame.refresh, frame);
  const wrong = notOurs(listening.answer, frame) ?? notOurs(changes.answer, frame);
  const answer = wrong ? null : listening.answer;
  const diff = changes.asked && !wrong ? changes.answer : null;
  const problem = listening.problem ?? changes.problem;
  const host = (id: string) => producers.find((p) => p.producer === id)?.hostname ?? id.slice(-8);
  const hostNetns = (l: Listener, all: Listener[]) => all.filter((o) => o.producer === l.producer).map((o) => o.netns).sort((a, b) => a - b)[0] === l.netns;

  // A project that names no host holds no socket: said, and nothing asked is drawn as empty.
  if (project !== null && producers.length === 0)
    return (
      <div className="ports">
        <NoHosts project={project} words={`No socket is held by ${project}'s workloads: ${project} names no host.`} testId="no-sockets" everything="Ports of Everything" />
      </div>
    );
  if (wrong)
    return (
      <div className="ports">
        <p className="problem">{wrong}</p>
      </div>
    );
  if (problem)
    return (
      <div className="ports">
        <p className="problem">{problem}</p>
      </div>
    );
  if (!answer)
    return (
      <div className="ports">
        <p className="quiet" aria-busy="true">
          Reading what listened
        </p>
      </div>
    );
  const byHost = [...new Set(answer.listeners.map((l) => l.producer))];
  const outsideOf = (keys: WorkloadKey[] | undefined) => (keys && keys.length && project ? ` ${[...new Set(keys.map(workloadLabel))].join(", ")} ${keys.length === 1 ? "is" : "are"} outside ${project}.` : "");
  return (
    <div className="ports">
      <p className="quiet scope-line">
        <span data-testid="scope-line">{portsLine(scope)}</span> {answer.says}.
      </p>
      <div className="coverage-line">
        <ul className="coverage" aria-label="Each host at V">
          {producers.map((p) => (
            <li key={p.producer} className={p.records && p.coverage === "Yes" ? undefined : "missing"}>
              <strong>{host(p.producer)}</strong> {coverageText(p.coverage, p)}
            </li>
          ))}
        </ul>
      </div>
      <div className="sockets">
        {byHost.length === 0 && <p className="empty">{project ? `None of ${project}'s workloads listened at this time, as far as the agents could see.` : "Nothing listened at this time, as far as the agents could see."}</p>}
        {byHost.map((p) => {
          const rows = answer.listeners.filter((l) => l.producer === p).sort((a, b) => a.bind.port - b.bind.port || a.bind.ip.localeCompare(b.bind.ip));
          return (
            <section key={p} aria-label={`Ports of ${host(p)}`}>
              <h2>
                {host(p)} <span className="quiet">{rows.length === 1 ? "1 socket" : `${rows.length} sockets`}</span>
              </h2>
              <div className="table-wrap">
                <table>
                  <colgroup>
                    <col className="c-port" />
                    <col className="c-address" />
                    <col className="c-network" />
                    <col />
                    <col className="c-seen" />
                    <col className="c-unit" />
                  </colgroup>
                  <thead>
                    <tr>
                      <th className="num">Port</th>
                      <th>Address</th>
                      <th className="wide-only">Network</th>
                      <th>Held by</th>
                      <th>Seen</th>
                      <th className="wide-only">Unit file</th>
                    </tr>
                  </thead>
                  <tbody>
                    {rows.map((l) => (
                      <tr key={l.id} data-port={l.bind.port}>
                        <td className="num">{l.bind.port}</td>
                        <td>{address(l)}</td>
                        <td className="wide-only">{hostNetns(l, answer.listeners) ? "the host's" : `namespace ${l.netns}`}</td>
                        <td>{held(l.holders, l.holders_complete)}</td>
                        <td>{l.presence === "Present" ? "there" : l.presence === "Maybe" ? "maybe there" : "gone"}</td>
                        <td className="wide-only">{l.socket_unit ? `${l.socket_unit} names it` : ""}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </section>
          );
        })}
      </div>
      <section className="changes" aria-label="What changed">
        <h2>
          What changed in the last{" "}
          <select aria-label="Changes since" value={since} onChange={(e) => setSince(Number(e.target.value))}>
            <option value={1}>minute</option>
            <option value={5}>5 minutes</option>
            <option value={60}>hour</option>
            <option value={1440}>day</option>
          </select>
        </h2>
        {!diff && <p className="quiet">Comparing</p>}
        {diff && !diff.hosts.some((h) => h.known && (h.came.length || h.went.length || h.holders_changed.length)) && <p data-testid="no-changes">Nothing changed on the hosts watched at both times.</p>}
        {diff?.hosts.map((h) => (
          <div key={h.producer} className="change">
            <h3>{host(h.producer)}</h3>
            {!h.known && <p className="problem">Not known: the agent did not watch this host at one of the two times, so what is missing then may only not have been seen.</p>}
            <ul>
              {h.came.map((l) => (
                <li key={`c${l.id}`}>
                  Began listening: {address(l)}, {held(l.holders, l.holders_complete)}
                </li>
              ))}
              {h.went.map((l) => (
                <li key={`w${l.id}`}>
                  Stopped listening: {address(l)}, {held(l.holders, l.holders_complete)}
                </li>
              ))}
              {h.holders_changed.map((c) => (
                <li key={`h${c.socket.id}`} data-testid="handed">
                  Handed on: {address(c.socket)}, from {held(c.holders_before, true)} to {held(c.holders_after, true)}
                  {outsideOf(c.outside) && <span className="outside">{`.${outsideOf(c.outside)}`}</span>}
                </li>
              ))}
            </ul>
          </div>
        ))}
      </section>
    </div>
  );
}
