// "What changed": the map and the listening sockets at the range's start and at V, compared, on
// demand. Above Services' list.
//
// It is asked with the scope: under a project, `/v1/diff/at?project=P&project_version=N` gives
// P's parts that came or went, the edges with an end among them and the sockets they hold, and a
// socket that changed hands names the outside holder. Under Everything else the server takes no
// scope there (a change is not claimed by a project): it asks of everything, and says so in one
// line, as Hosts and Ports do there.
//
// An answer belongs to the range, V, K, scope and project version it was asked for. When any of
// them moves it is dropped, never left on screen describing another interval, and the view says
// why it is gone. While it is shown the band draws its two times as an interval (`onChanged`).

import { useEffect, useMemo, useState } from "react";
import { big, get } from "../api";
import { many } from "../format";
import { keyId, partyNode, workloadLabel } from "../parties";
import { useQuestion, notAnswered, projectOf, scopeKey, scopeParams, type ExploreFrame, type Said } from "../scope";
import { clock, showTime, span } from "../time";
import type { Covered, DiffAtAnswer, ProducerFacts, WorkloadKey } from "../types";
import "./services.css";

/** `/v1/diff/at` as a scoped question answers it: the project it used, and a handed socket's outside holders. */
type Diff = DiffAtAnswer &
  Said & {
    sockets: DiffAtAnswer["sockets"] & { changed_hands: (DiffAtAnswer["sockets"]["changed_hands"][number] & { outside?: WorkloadKey[] })[] };
  };

/** The two times compared, by one K, and the scope and version they were asked of. */
interface Times {
  from: bigint;
  to: bigint;
  k: bigint;
  /** What the frame was when asked: when the frame is another, the comparison is of other times. */
  of: string;
}

/** What a frame's comparison is of: its range, V, K, scope and project version. */
const ofFrame = (frame: ExploreFrame) => `${frame.from} ${frame.to} ${frame.v} ${frame.k} ${scopeKey(frame.scope)} ${frame.projectVersion ?? "-"}`;

export const SHOWN_FOR_EVERYTHING = "What changed is shown for everything: a change is not claimed by a project";

interface Props {
  frame: ExploreFrame;
  lookbackS: number;
  producers: ProducerFacts[];
  /** The two times compared, for the band; null when nothing is shown. */
  onChanged: (interval: { from: bigint; to: bigint } | null) => void;
}

export function Changed({ frame, lookbackS, producers, onChanged }: Props) {
  const [times, setTimes] = useState<Times | null>(null);
  // The comparison put away because the frame moved: said once, until another is asked.
  const [moved, setMoved] = useState<Times | null>(null);
  const now = ofFrame(frame);
  // Another range, V, K, scope or version: what was compared is of other times, and is dropped.
  useEffect(() => {
    if (times && times.of !== now) {
      setMoved(times);
      setTimes(null);
    }
  }, [now, times]);
  const shown = times && times.of === now ? times : null;
  useEffect(() => {
    onChanged(shown ? { from: shown.from, to: shown.to } : null);
  }, [shown?.from, shown?.to, shown?.of, onChanged]); // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => () => onChanged(null), [onChanged]);

  // Under Everything else, of everything: the server refuses a scope here.
  const everything = frame.scope === "unclaimed";
  const scope = everything ? {} : scopeParams(frame.scope, frame);
  const asked = useQuestion<Diff>(shown ? (signal) => get<Diff>("/v1/diff/at", { from: shown.from, to: shown.to, k: shown.k, lookback_s: lookbackS, ...scope }, signal) : null, `diff ${shown?.of ?? "-"} ${shown?.from} ${shown?.to} ${shown?.k} ${lookbackS}`, "", frame);
  const answer = asked.answer;
  const other = answer ? notAnswered(answer, everything ? { scope: "everything", projectVersion: null } : frame) : null;
  const d = answer && other === null ? answer : null;
  const host = (id: string) => producers.find((p) => p.producer === id)?.hostname ?? id.slice(-8);
  const project = projectOf(frame.scope);

  return (
    <section className={`changed${shown ? " open" : ""}`} aria-labelledby="changed-title">
      <div className="changed-bar">
        <h3 id="changed-title">What changed</h3>
        <button
          type="button"
          className="ask"
          data-testid="compare"
          onClick={() => {
            setMoved(null);
            setTimes({ from: frame.from, to: frame.v, k: frame.k, of: now });
          }}
          disabled={asked.busy}
        >
          {shown ? "Compare again" : "Compare the range's start with V"}
        </button>
        {shown && (
          <button type="button" className="put-away" onClick={() => setTimes(null)}>
            Put the comparison away
          </button>
        )}
        {shown ? (
          <span className="changed-times" data-testid="changed-times">
            From {clock(shown.from)} to {clock(shown.to)} ({span(shown.to - shown.from)}), as known by K {shown.k.toLocaleString("en-US")}
          </span>
        ) : (
          <span className="quiet">The map and the listening sockets at the range's start and at V, compared{project ? `, for ${project}'s parts` : ""}.</span>
        )}
      </div>
      {everything && (
        <p className="quiet changed-scope" data-testid="changed-scope">
          {SHOWN_FOR_EVERYTHING}
        </p>
      )}
      {moved && !shown && (
        <p className="quiet changed-moved" data-testid="changed-moved">
          The range, V or K moved since the comparison of {clock(moved.from)} to {clock(moved.to)}, or the scope did: it is put away. Compare again for the times shown now.
        </p>
      )}
      {shown && asked.busy && !d && <p className="quiet changed-wait" aria-busy="true">Comparing</p>}
      {shown && asked.problem && <p className="problem">The comparison could not be made: {asked.problem}</p>}
      {other && <p className="problem">{other}</p>}
      {d && <DiffList d={d} host={host} project={project} />}
    </section>
  );
}

function coverageText(c: Covered): string {
  if (c === "Yes") return "watched";
  return "No" in c ? `not watched (${c.No})` : `uncertain (${c.Uncertain})`;
}

interface Item {
  key: string;
  what: string;
  text: string;
  unknown?: boolean;
}

function DiffList({ d, host, project }: { d: Diff; host: (id: string) => string; project: string | null }) {
  const name = (w: WorkloadKey) => workloadLabel(w);
  const on = (hosts: string[]) => hosts.map(host).join(", ");
  const address = (s: { bind: { ip: string; port: number } }) => `${s.bind.ip.includes(":") ? `[${s.bind.ip}]` : s.bind.ip}:${s.bind.port}`;
  const unknownHosts = d.hosts.filter((h) => h.changes === "unknown");
  const items = useMemo(() => {
    const out: Item[] = [];
    for (const a of d.workloads.appeared) out.push({ key: `a${keyId(a.workload)}`, what: "started", text: `${name(a.workload)} started, on ${on(a.hosts)}` });
    for (const g of d.workloads.gone) out.push({ key: `g${keyId(g.workload)}`, what: "stopped", text: `${name(g.workload)} stopped, on ${on(g.hosts)}` });
    for (const s of d.sockets.opened) out.push({ key: `o${s.socket.producer}${s.socket.id}`, what: "listening", text: `${address(s.socket)} began listening on ${host(s.socket.producer)}` });
    for (const s of d.sockets.closed) out.push({ key: `c${s.socket.producer}${s.socket.id}`, what: "closed", text: `${address(s.socket)} stopped listening on ${host(s.socket.producer)}` });
    for (const s of d.sockets.changed_hands) {
      // Under a project, a socket handed between one of its parts and another workload names that other one.
      const others = project && s.outside && s.outside.length > 0 ? ` with ${s.outside.map(workloadLabel).join(", ")}, outside ${project}` : "";
      out.push({ key: `h${s.socket.producer}${s.socket.id}`, what: "handed on", text: `${address(s.socket)} on ${host(s.socket.producer)} changed hands${others}` });
    }
    for (const p of d.peers.filter((x) => x.changes === "known")) {
      // A peer only possibly gained or lost is said to be: by a connection that may have been open, or as one of a socket's candidates.
      const peers = (n: number, list: Diff["peers"][number]["gained_peers"]) => `${many(n, "peer")} (${list.map((x) => partyNode(x.party).label).join(", ")})`;
      const parts = [
        p.gained ? `gained ${peers(p.gained, p.gained_peers)}` : "",
        p.possibly_gained ? `possibly gained ${peers(p.possibly_gained, p.possibly_gained_peers)}` : "",
        p.lost ? `lost ${peers(p.lost, p.lost_peers)}` : "",
        p.possibly_lost ? `possibly lost ${peers(p.possibly_lost, p.possibly_lost_peers)}` : "",
      ].filter(Boolean);
      out.push({ key: `p${keyId(p.workload)}`, what: "peers", text: `${name(p.workload)} ${parts.join(" and ")}` });
    }
    for (const u of d.workloads.unknown) out.push({ key: `u${keyId(u.workload)}`, what: "unknown", unknown: true, text: `${name(u.workload)}: unknown. Seen ${u.seen_at === "from" ? "at the start" : "at V"} only, on ${on(u.hosts)}, which was not watched at both times` });
    for (const u of d.sockets.unknown) out.push({ key: `us${u.socket.producer}${u.socket.id}`, what: "unknown", unknown: true, text: `${address(u.socket)} on ${host(u.socket.producer)}: unknown. Seen ${u.seen_at === "from" ? "at the start" : "at V"} only` });
    return out;
  }, [d, project]); // eslint-disable-line react-hooks/exhaustive-deps
  return (
    <div className="diff" data-testid="changed">
      {d.no_data && <p className="problem">No host was watched at either time: there is nothing to compare.</p>}
      <ul className="diff-hosts" aria-label="Each host at the two times">
        {d.hosts.map((h) => (
          <li key={h.producer} className={h.changes === "unknown" ? "unknown" : undefined} data-host={host(h.producer)}>
            <strong>{host(h.producer)}</strong> {h.changes === "known" ? "watched at both times" : `unknown: ${coverageText(h.from)} at the start, ${coverageText(h.to)} at V`}
          </li>
        ))}
      </ul>
      {items.length === 0 && !d.no_data && <p className="quiet">Nothing differs on the hosts watched at both times.</p>}
      {items.length > 0 && (
        <ul className="diff-items">
          {items.map((i) => (
            <li key={i.key} className={i.unknown ? "unknown" : undefined}>
              <span className="what">{i.what}</span> {i.text}
            </li>
          ))}
        </ul>
      )}
      <p className="quiet diff-says">
        {unknownHosts.length > 0 ? `What differs on ${unknownHosts.map((h) => host(h.producer)).join(", ")} is unknown, not started or stopped. ` : ""}A change that came and went between the two times is not seen. Connections are those open in the {d.lookback_s} s before each time.
      </p>
      <p className="sr-only">Compared at {showTime(big(d.from))} and {showTime(big(d.to))}</p>
    </div>
  );
}
