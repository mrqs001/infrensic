// Services at V, of the scope, with "What changed" above the list.
//
// - Under a project P: P's workload parts, each named by its part ID, with its workload and its
//   state at V as `/v1/graph?project=` says it (`running`, `maybe running`, `gone` or `not
//   covered`, with why). Then "Outside P", a section of its own: the workloads at the other ends
//   of its parts' edges, the graph's `outside`, each opening in Everything. Part IDs come from P's
//   document at the version shown; each part's telemetry from `/v1/app/sources?project=P`, which
//   places each source in a part. A project of source parts only lists its parts with their
//   sources, and says its telemetry is in Logs and Traces.
// - Under Everything: every workload at V, its state read from its members and its hosts.
// - Under Everything else: the workloads no project claims at V (named by cluster where a
//   project names one), then the projects' workloads at their edges' other ends, then the
//   sources no project claims, a hundred at a time, with "Show more". A page after a project
//   changed is refused: the list starts again from the first page, and says so once.
//
// Every answer is drawn only for the scope and project version it answers: one of another
// version is said in words in its place. The list's header stays at the top of the view and its
// rows scroll in the rest; the view fills its box.

import { useCallback, useContext, useEffect, useMemo, useRef, useState, type MouseEvent } from "react";
import { ApiError, big, get } from "../api";
import { askSources, tiedSignals } from "../appq";
import { StateIcon } from "../board/StateIcon";
import type { State } from "../dash/figures";
import { many } from "../format";
import { keyId, kindLabel, named, sameKey, workloadLabel } from "../parties";
import { changedSinceFirst, RereadRegistry, notAnswered, useQuestion, projectOf, scopeParams, scopeWords, type ExploreFrame, type Said, type Scope } from "../scope";
import { getPlace, setView, viewAddress } from "../state";
import { clock } from "../time";
import type { Edge, Graph, GraphAnswer, PartState, ProducerFacts, Project, SourcesAnswer, SourceSeen, Tie, WorkloadKey } from "../types";
import { Changed } from "./Changed";
import { keptOf, useViewHeld, WorkloadLinks, type OutsideEnd, type Kept } from "./signals";
import "./services.css";

interface Props {
  scope: Scope;
  /** The map's whole answer: under a project its parts' states and the workloads outside it; under Everything else the projects' versions. */
  mapAnswer: GraphAnswer;
  /** The two times "What changed" compares, for the band. */
  onChanged: (interval: { from: bigint; to: bigint } | null) => void;
  frame: ExploreFrame;
  /** The frame the map's answer (`mapAnswer`, `graph`, `producers`) is of: "at V" is its V. */
  kept: Kept;
  graph: Graph;
  producers: ProducerFacts[];
  selected: WorkloadKey | null;
  onOpen: (key: WorkloadKey) => void;
  lookbackS?: number;
}

/** A workload's state at V, as a part's is said: its word, why, and the state its icon wears. */
interface AtV {
  word: string;
  why: string | null;
  /** figures.ts's rule for a part: running is fine, gone failing, the rest not known. */
  icon: State;
}

/** The server's words with each host's ID, 32 hex digits, given as the host's name. */
const hostsNamed = (text: string, host: (id: string) => string) => text.replace(/\b[0-9a-f]{32}\b/g, (id) => host(id));

const iconOf = (word: string | null): State => (word === "running" ? "fine" : word === "gone" ? "failing" : "unknown");

/** One row of the list: a workload, and the part it is when it is one. */
interface Row {
  key: WorkloadKey;
  /** The part ID under a project; null for a workload the document names as no part (or not yet read); undefined outside a project. */
  part?: string | null;
  partTitle?: string;
  at: AtV;
  hosts: string[];
  /** Who it may run on, when no member was seen: its authority's host or cluster. */
  roster: string | null;
  members: number;
  connections: Connections;
  telemetry: string;
}

/** Its connections in the lookback: those known open, those possibly open, or why they are not known. */
type Connections = { known: number; possible: number; partly: boolean } | { unseen: string };

function plain(e: MouseEvent): boolean {
  return e.button === 0 && !e.metaKey && !e.ctrlKey && !e.shiftKey && !e.altKey;
}

/** Where an authority names: its host's name, or its cluster. */
function whereOf(authority: string, host: (id: string) => string): string {
  if (authority.startsWith("host:")) return host(authority.slice(5));
  if (authority.startsWith("cluster:")) return `cluster ${authority.slice(8)}`;
  return authority;
}

/** The edges that name a workload at either end. */
const edgesOf = (graph: Graph, key: WorkloadKey) => graph.edges.filter((e) => named(e.client).some((k) => sameKey(k, key)) || named(e.server).some((k) => sameKey(k, key)));

function counted(edges: Edge[]): { known: number; possible: number } {
  return { known: edges.reduce((a, e) => a + e.connections, 0), possible: edges.reduce((a, e) => a + e.possible, 0) };
}

/**
 * A workload's state at V from its members and its hosts, where no part's state is given:
 * running with a member present; else not covered when a host of its members was not watched;
 * maybe running with members that may have been; gone when every member had ended.
 */
function stateOf(members: Graph["workloads"][number]["members"], graph: Graph, host: (id: string) => string): AtV {
  if (members.some((m) => m.presence === "Present")) return { word: "running", why: null, icon: "fine" };
  for (const p of new Set(members.map((m) => m.producer))) {
    const view = graph.producers.find((v) => v.producer === p);
    if (view && view.coverage !== "Yes") return { word: "not covered", why: `${host(p)} was not watched at V: ${"No" in view.coverage ? view.coverage.No : view.coverage.Uncertain}`, icon: "unknown" };
  }
  const maybe = members.filter((m) => m.presence === "Maybe").length;
  if (maybe > 0) return { word: "maybe running", why: maybe === 1 && members.length === 1 ? "its one member was not seen both before and after V" : `none of its ${members.length} members was seen both before and after V`, icon: "unknown" };
  return { word: "gone", why: "every member had ended by V", icon: "failing" };
}

/** Whether a workload's hosts saw connections at V: a host not watched, or whose agent says it cannot see them, did not. */
function connectionsOf(graph: Graph, key: WorkloadKey, hosts: string[], host: (id: string) => string): Connections {
  const blind = hosts.filter((p) => {
    const view = graph.producers.find((v) => v.producer === p);
    if (!view) return false;
    return view.coverage !== "Yes" || view.capabilities.some((c) => c.name === "connections" && c.state !== "ok");
  });
  if (hosts.length > 0 && blind.length === hosts.length) return { unseen: `not seen: ${blind.map(host).join(", ")} could not see connections at V` };
  return { ...counted(edgesOf(graph, key)), partly: blind.length > 0 };
}

/** `/v1/app/sources?project=P`: each source of the window, the part that claims it, and why. */
interface PlacedSources extends Said {
  k: bigint | number;
  sources: { source: SourceSeen; part: string | null; in_project: boolean; why: string; tie?: Tie }[];
}

/** `/v1/app/sources?unclaimed=yes`: a page of the sources no project claims. */
interface UnclaimedPage extends SourcesAnswer, Said {
  total: number;
  next: string | null;
}

export function Services({ scope, mapAnswer, onChanged, frame, kept, graph, producers, selected, onOpen, lookbackS = getPlace().lookbackS }: Props) {
  const host = useCallback((id: string) => producers.find((p) => p.producer === id)?.hostname ?? id.slice(-8), [producers]);
  const project = projectOf(scope);
  return (
    <section className="services svc" aria-label="Services at V">
      {project !== null ? (
        <ProjectServices project={project} frame={frame} kept={kept} mapAnswer={mapAnswer} graph={graph} host={host} selected={selected} onOpen={onOpen} producers={producers} lookbackS={lookbackS} onChanged={onChanged} />
      ) : (
        <AllServices unclaimed={scope === "unclaimed"} frame={frame} kept={kept} mapAnswer={mapAnswer} graph={graph} host={host} selected={selected} onOpen={onOpen} producers={producers} lookbackS={lookbackS} onChanged={onChanged} />
      )}
    </section>
  );
}

interface Of {
  frame: ExploreFrame;
  kept: Kept;
  mapAnswer: GraphAnswer;
  graph: Graph;
  host: (id: string) => string;
  selected: WorkloadKey | null;
  onOpen: (key: WorkloadKey) => void;
  producers: ProducerFacts[];
  lookbackS: number;
  onChanged: Props["onChanged"];
}

/** The view's head: its title, what it counts at V (the V of the map drawn), and what changed above the list. */
function Head({ title, counts, frame, kept, producers, lookbackS, onChanged }: { title: string; counts: { at: AtV; n: number }[]; frame: ExploreFrame; kept: Kept; producers: ProducerFacts[]; lookbackS: number; onChanged: Props["onChanged"] }) {
  const [showDiff, setShowDiff] = useState(false);
  return (
    <>
      <header className="svc-head">
        <div className="svc-head-left">
          <h2>{title}</h2>
          {counts.length > 0 && (
            <ul className="svc-counts" aria-label="By state">
              {counts.map((c) => (
                <li key={c.at.word} className={`svc-pill svc-pill-${c.at.icon}`}>
                  <StateIcon state={c.at.icon} /> {c.n} {c.at.word}
                </li>
              ))}
            </ul>
          )}
        </div>
        <button
          type="button"
          className="tb-btn ghost svc-diff-toggle"
          aria-expanded={showDiff}
          title={`Compare range start with ${clock(kept.at.v)}`}
          onClick={() => setShowDiff((d) => !d)}
        >
          {showDiff ? "Hide diff" : "Compare changes"}
        </button>
      </header>
      {showDiff && <Changed frame={frame} lookbackS={lookbackS} producers={producers} onChanged={onChanged} />}
    </>
  );
}

/** How many rows are in each state, in the order a reader weighs them. */
function countsOf(rows: Row[]): { at: AtV; n: number }[] {
  const order = ["running", "maybe running", "not covered", "gone"];
  return order.map((word) => ({ at: { word, why: null, icon: iconOf(word) }, n: rows.filter((r) => r.at.word === word).length })).filter((c) => c.n > 0);
}

function ProjectServices({ project, frame, kept, mapAnswer, graph, host, selected, onOpen, producers, lookbackS, onChanged }: Of & { project: string }) {
  const version = frame.projectVersion;
  // P's document at the version shown: which part each workload is, and which parts are sources.
  const doc = useQuestion<Project, string>((signal) => get<Project>(`/v1/projects/${encodeURIComponent(project)}`, version === null ? {} : { version }, signal), `doc ${project} ${version}`, "", `${project} ${version}`);
  const ours = doc.of === `${project} ${version}` ? doc.answer : null;
  // Each source of the window, placed in its part: the parts' telemetry, and a source part's sources.
  const at = kept.at;
  const placed = useQuestion<PlacedSources, ExploreFrame>((signal) => get<PlacedSources>("/v1/app/sources", { from: at.from, to: at.to, k: at.k, ...scopeParams(at.scope, at) }, signal), `placed ${at.what}`, at.refresh, at);
  // Only an answer asked by this frame's question is judged: one kept from another project or version, while this one's is read, is not shown, nor said.
  const placedNow = placed.answer;
  const placedWords = placedNow ? notAnswered(placedNow, frame) : null;
  const sources = placedNow && placedWords === null ? placedNow.sources : null;
  const placedProblem = placed.problem;

  const states = useMemo(() => new Map((mapAnswer.parts ?? []).map((p) => [p.id, p])), [mapAnswer.parts]);
  const docParts = ours?.parts ?? [];
  const workloadParts = docParts.filter((p) => p.workload);

  const rows = useMemo(() => {
    const telemetryOf = (part: string | null, key: WorkloadKey) => {
      if (placedProblem || placedWords) return "not known";
      if (!sources) return "reading";
      const signals = new Set(sources.filter((s) => (part !== null && s.part === part) || (s.tie && "Tied" in s.tie && sameKey(s.tie.Tied.workload, key))).flatMap((s) => s.source.signals));
      return signals.size ? [...signals].sort().join(", ") : "none in the range";
    };
    const out: Row[] = [];
    const used = new Set<string>();
    for (const p of workloadParts) {
      const key = p.workload as WorkloadKey;
      used.add(keyId(key));
      const w = graph.workloads.find((x) => sameKey(x.key, key));
      const members = w?.members ?? [];
      const hosts = [...new Set(members.map((m) => m.producer))];
      const s: PartState | undefined = states.get(p.id);
      const at: AtV = s?.state ? { word: s.state, why: s.why === null ? null : hostsNamed(s.why, host), icon: iconOf(s.state) } : stateOf(members, graph, host);
      const connections: Connections = s?.edges === "not seen" ? { unseen: "not seen" } : { ...counted(edgesOf(graph, key)), partly: s?.edges === "partly seen" };
      out.push({ key, part: p.id, partTitle: p.title, at, hosts, roster: members.length ? null : whereOf(key.authority, host), members: members.length, connections, telemetry: telemetryOf(p.id, key) });
    }
    // The map's workloads of P that its document, as read, names as no part: shown, never dropped.
    for (const w of [...graph.workloads].sort((a, b) => workloadLabel(a.key).localeCompare(workloadLabel(b.key)))) {
      if (used.has(keyId(w.key))) continue;
      const hosts = [...new Set(w.members.map((m) => m.producer))];
      out.push({ key: w.key, part: ours ? null : undefined, at: stateOf(w.members, graph, host), hosts, roster: null, members: w.members.length, connections: connectionsOf(graph, w.key, hosts, host), telemetry: telemetryOf(null, w.key) });
    }
    return out;
  }, [workloadParts, graph, states, host, sources, placedProblem, placedWords, ours]); // eslint-disable-line react-hooks/exhaustive-deps

  // A project of source parts only: its parts and their sources, and no workload table.
  const sourceOnly = ours !== null && workloadParts.length === 0 && graph.workloads.length === 0;
  const partIdOf = (key: WorkloadKey) => workloadParts.find((p) => sameKey(p.workload as WorkloadKey, key))?.id ?? null;
  const others = docParts.filter((p) => !p.workload);

  return (
    <>
      <Head title={`${project}'s services`} counts={countsOf(rows)} frame={frame} kept={kept} producers={producers} lookbackS={lookbackS} onChanged={onChanged} />
      <div className="svc-rows" tabIndex={0} aria-label={`${project}'s parts and what they connect to`} aria-busy={(!sources && !placedProblem && !placedWords) || undefined}>
        {doc.problem && <p className="problem">{project}'s parts could not be read: {doc.problem}</p>}
        {(placedProblem || placedWords) && (
          <p className="quiet svc-note">
            The parts' telemetry: {placedWords ?? placedProblem}
          </p>
        )}
        {sourceOnly ? (
          <>
            <p className="svc-lead" data-testid="source-only">
              {project}'s parts are sources, not workloads: their telemetry is in{" "}
              <a href={viewAddress("logs")} onClick={(e) => plain(e) && (e.preventDefault(), setView("logs"))}>
                Logs
              </a>{" "}
              and{" "}
              <a href={viewAddress("traces")} onClick={(e) => plain(e) && (e.preventDefault(), setView("traces"))}>
                Traces
              </a>
              .
            </p>
            <SourceParts project={project} parts={docParts} sources={sources} words={placedProblem ?? placedWords} />
          </>
        ) : (
          <>
            {rows.length === 0 && ours !== null && <p className="empty">{project} names no workload part on the map at V.</p>}
            {rows.length === 0 && ours === null && !doc.problem && (
              <p className="quiet svc-note" aria-busy="true">
                Reading {project}'s parts
              </p>
            )}
            {rows.length > 0 && <Table rows={rows} partOf={project} selected={selected} onOpen={onOpen} host={host} />}
            {others.length > 0 && <OtherParts project={project} parts={others} sources={sources} />}
            <Outside title={`Outside ${project}`} label={`Outside ${project}`} outside={mapAnswer.outside ?? []} frame={kept.at} graph={graph} host={host} nameOf={(k) => partIdOf(k) ?? workloadLabel(k)} />
          </>
        )}
      </div>
    </>
  );
}

function AllServices({ unclaimed, frame, kept, mapAnswer, graph, host, selected, onOpen, producers, lookbackS, onChanged }: Of & { unclaimed: boolean }) {
  const at = kept.at;
  const pages = useUnclaimed(at, unclaimed);
  const sources = useQuestion(unclaimed ? null : (signal) => askSources(at, signal), `sources ${at.what}`, at.refresh, at);
  const earlier = pages.query && (pages.query.what !== at.what || pages.query.refresh !== at.refresh);
  const answer = unclaimed ? (earlier ? null : pages.answer) : sources.answer;
  const problem = unclaimed ? pages.problem : sources.problem;
  const telemetry = useMemo(() => signalsOf(answer, unclaimed && pages.answer?.next != null, problem), [answer, unclaimed, pages.answer?.next, problem]);
  const unitCount = useMemo(() => graph.workloads.filter((w) => w.key.kind === "Unit").length, [graph.workloads]);
  const hasNonUnits = useMemo(() => graph.workloads.some((w) => w.key.kind !== "Unit"), [graph.workloads]);
  const [showSystemUnits, setShowSystemUnits] = useState<boolean | null>(null);
  const [query, setQuery] = useState("");
  const hideUnits = showSystemUnits === null ? hasNonUnits && unitCount > 8 : !showSystemUnits;
  const allRows = useMemo(
    () =>
      [...graph.workloads]
        .map((w): Row => {
          const hosts = [...new Set(w.members.map((m) => m.producer))];
          return { key: w.key, at: stateOf(w.members, graph, host), hosts, roster: null, members: w.members.length, connections: connectionsOf(graph, w.key, hosts, host), telemetry: unclaimed && earlier && pages.paged ? "source list held at its earlier range and K" : telemetry(w.key) };
        })
        .sort((a, b) => {
          // Prioritize application workloads (K8s/Compose/Container) above OS systemd units, keeping alphabetical order within each kind.
          const kindRank = (r: Row) => (r.key.kind === "K8s" || r.key.kind === "Compose" || r.key.kind === "Container" ? 0 : r.key.kind === "Process" ? 1 : r.key.kind === "Unit" ? 2 : 3);
          return kindRank(a) - kindRank(b) || workloadLabel(a.key).localeCompare(workloadLabel(b.key));
        }),
    [graph, host, telemetry, unclaimed, earlier, pages.paged],
  );
  const q = query.trim().toLowerCase();
  const rows = useMemo(() => {
    let list = hideUnits ? allRows.filter((r) => r.key.kind !== "Unit") : allRows;
    if (q) list = list.filter((r) => workloadLabel(r.key).toLowerCase().includes(q) || kindLabel(r.key.kind).toLowerCase().includes(q));
    return list;
  }, [allRows, hideUnits, q]);
  return (
    <>
      <Head title={unclaimed ? "Unclaimed services" : "Services"} counts={countsOf(allRows)} frame={frame} kept={kept} producers={producers} lookbackS={lookbackS} onChanged={onChanged} />
      <div className="svc-filter-bar">
        <input
          type="search"
          className="svc-search"
          aria-label="Filter services"
          placeholder="Filter services by name or namespace…"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
        />
        {hasNonUnits && unitCount > 8 && (
          <label className="svc-toggle">
            <input type="checkbox" checked={!hideUnits} onChange={(e) => setShowSystemUnits(e.target.checked)} />
            Show OS systemd units ({unitCount})
          </label>
        )}
      </div>
      <div className="svc-rows" tabIndex={0} aria-label={unclaimed ? "The workloads and sources no project claims" : "Every service at V"} aria-busy={(!answer && !problem) || undefined}>
        {rows.length === 0 ? <p className="empty">{unclaimed ? "Every workload at V is a part of a project." : "Nothing ran at V, as far as the agents could see."}</p> : <Table rows={rows} partOf={null} selected={selected} onOpen={onOpen} host={host} />}
        {!unclaimed && problem && <p className="quiet svc-note">The telemetry tied could not be read: {problem}</p>}
        {unclaimed && (
          <>
            <Outside title="Outside: in a project" label="Outside: in a project" outside={mapAnswer.outside ?? []} frame={kept.at} graph={graph} host={host} nameOf={workloadLabel} />
            <UnclaimedSources frame={frame} pages={pages} />
          </>
        )}
      </div>
    </>
  );
}

/** The same source rows supply the list and the join. An unread page or unreported tie can still add a signal. */
function signalsOf(answer: SourcesAnswer | null, more: boolean, problem: string | null) {
  if (problem || !answer) return () => problem ? "not known" : "reading";
  if (answer.sources.some((s) => !s.tie)) return () => "source ties not reported";
  const tied = tiedSignals(answer);
  return (key: WorkloadKey) => {
    const signals = [...(tied.get(keyId(key)) ?? [])].sort().join(", ");
    if (more) return signals ? `${signals} (more sources to read)` : "more sources to read";
    return signals || "—";
  };
}

function ConnectionsCell({ c }: { c: Connections }) {
  if ("unseen" in c) return <td className="connections num unseen" data-label="Connections">{c.unseen === "not seen" ? "not seen" : <span title={c.unseen}>not seen</span>}</td>;
  if (c.known === 0 && c.possible === 0) return <td className="connections num none" data-label="Connections">{c.partly ? "none seen, partly seen" : "none"}</td>;
  return (
    <td className="connections num" data-label="Connections">
      {c.known.toLocaleString("en-US")}
      {c.possible > 0 && <span className="possible"> + {c.possible.toLocaleString("en-US")} possible</span>}
      {c.partly && <span className="possible">, partly seen</span>}
    </td>
  );
}

/** The workloads: under a project its parts, the part's ID first; elsewhere each workload by name. */
function Table({ rows, partOf, selected, onOpen, host }: { rows: Row[]; partOf: string | null; selected: WorkloadKey | null; onOpen: (key: WorkloadKey) => void; host: (id: string) => string }) {
  const parts = partOf !== null;
  return (
    <table className="svc-table svc-main">
      <thead>
        <tr>
          <th scope="col" className="name">
            {parts ? "Part" : "Workload"}
          </th>
          {parts && <th scope="col">Workload</th>}
          <th scope="col" className="state">
            Status
          </th>
          <th scope="col">Runtime</th>
          <th scope="col">Hosts</th>
          <th scope="col" className="num">
            {parts ? "Members" : "Procs"}
          </th>
          <th scope="col" className="num">
            Connections
          </th>
          <th scope="col">Telemetry</th>
        </tr>
      </thead>
      <tbody>
        {rows.map((r) => {
          const current = selected !== null && sameKey(selected, r.key);
          const label = workloadLabel(r.key);
          return (
            <tr key={keyId(r.key)} data-state={r.at.word}>
              <td className="name">
                <StateIcon state={r.at.icon} />
                <button type="button" data-focus-key={keyId(r.key)} className={`link svc-name${current ? " current" : ""}`} aria-current={current ? "true" : undefined} title={r.partTitle ?? (parts ? undefined : label)} onClick={() => onOpen(r.key)}>
                  {parts ? (r.part ?? label) : label}
                </button>
              </td>
              {parts && (
                <td className="workload">
                  <span className="svc-name">{r.part === undefined ? "reading" : label}</span>
                </td>
              )}
              <td className="state">
                <span className="word">{r.at.word}</span>
                {r.at.why && <span className="why"> {r.at.why}</span>}
              </td>
              <td className="kind">{kindLabel(r.key.kind)}</td>
              <td className="on" data-label={r.hosts.length > 0 ? "On" : undefined}>{r.hosts.length > 0 ? r.hosts.map(host).join(", ") : <span className="roster">{r.roster ? `may run on ${r.roster}` : ""}</span>}</td>
              <td className={`members num${r.members === 0 ? " none" : ""}`} data-label={parts ? "Members" : "Processes"}>{r.members === 0 ? "none at V" : r.members}</td>
              <ConnectionsCell c={r.connections} />
              <td className="telemetry" data-label="Telemetry">{r.telemetry}</td>
            </tr>
          );
        })}
      </tbody>
    </table>
  );
}

/** The workloads at the other ends of the list's edges: a section of their own, each opening in Everything. */
function Outside({ title, label, outside, frame, graph, host, nameOf }: { title: string; label: string; outside: OutsideEnd[]; frame: ExploreFrame; graph: Graph; host: (id: string) => string; nameOf: (key: WorkloadKey) => string }) {
  if (outside.length === 0) return null;
  const sorted = [...outside].sort((a, b) => workloadLabel(a.workload).localeCompare(workloadLabel(b.workload)));
  const id = `svc-outside-${label.replace(/\W+/g, "-")}`;
  return (
    <section className="svc-section" aria-labelledby={id}>
      <h3 id={id} className="svc-section-head">
        {title}
      </h3>
      <p className="quiet svc-section-says">The workloads at the other ends of these connections. Each opens in Everything.</p>
      <table className="svc-table svc-outside">
        <thead>
          <tr>
            <th scope="col" className="name">
              Workload
            </th>
            <th scope="col" className="state">
              At V
            </th>
            <th scope="col">Kind</th>
            <th scope="col">Where</th>
            <th scope="col">Connects to</th>
            <th scope="col" className="num">
              Connections
            </th>
          </tr>
        </thead>
        <tbody>
          {sorted.map((o) => {
            const edges = edgesOf(graph, o.workload);
            const ends = [...new Set(edges.flatMap((e) => [...named(e.client), ...named(e.server)]).filter((k) => !sameKey(k, o.workload)).map(nameOf))].sort();
            const { known, possible } = counted(edges);
            return (
              <tr key={keyId(o.workload)}>
                <td className="name">
                  <StateIcon state={o.present ? "fine" : "unknown"} />
                  <WorkloadLinks className="svc-name" workload={o.workload} destination={o} frame={frame} label={workloadLabel(o.workload)} where={(authority) => whereOf(authority, host)} />
                </td>
                <td className="state">{o.present ? "running at V" : "no member at V"}</td>
                <td className="kind">{kindLabel(o.workload.kind)}</td>
                <td className="on" data-label="On">{whereOf(o.workload.authority, host)}</td>
                <td className="ends" data-label="Connects to">{ends.join(", ")}</td>
                <ConnectionsCell c={{ known, possible, partly: false }} />
              </tr>
            );
          })}
        </tbody>
      </table>
    </section>
  );
}

/** What a source part claims, in words: its attributes, each `key = value`. */
const claims = (source: Record<string, string>) =>
  Object.entries(source)
    .map(([k, v]) => `${k} = ${v}`)
    .join(", ");

const rowsText = (n: number) => n.toLocaleString("en-US");

/** A project's parts that are sources, with the sources placed in each, and those of its tokens no part claims. */
function SourceParts({ project, parts, sources, words }: { project: string; parts: Project["parts"]; sources: PlacedSources["sources"] | null; words: string | null }) {
  const lines = parts.map((p) => ({ id: p.id, what: p.source ? claims(p.source) : "neither a workload nor a source", source: !!p.source, mine: (sources ?? []).filter((s) => s.part === p.id) }));
  const loose = (sources ?? []).filter((s) => s.in_project && s.part === null);
  if (loose.length > 0) lines.push({ id: "no part", what: `sent with ${project}'s token`, source: true, mine: loose });
  return (
    <table className="svc-table svc-sources">
      <thead>
        <tr>
          <th scope="col" className="name">
            Part
          </th>
          <th scope="col">Claims</th>
          <th scope="col">Its sources in the range</th>
          <th scope="col" className="num">
            Sources
          </th>
          <th scope="col">Signals</th>
          <th scope="col" className="num">
            Rows
          </th>
        </tr>
      </thead>
      <tbody>
        {lines.map((l) => {
          const signals = [...new Set(l.mine.flatMap((s) => s.source.signals))].sort().join(", ");
          const known = sources !== null;
          return (
            <tr key={l.id}>
              <td className="name">
                <span className="svc-name">{l.id}</span>
              </td>
              <td className="claims">{l.what}</td>
              <td className="list">{!l.source ? "" : !known ? (words ? "not known" : "reading") : l.mine.length === 0 ? "none sent in the range" : l.mine.map((s) => `${s.source.service} from ${s.source.sender}`).join(", ")}</td>
              <td className="num" data-label="Sources">{l.source && known ? l.mine.length : ""}</td>
              <td>{signals}</td>
              <td className="num" data-label="Rows">{l.mine.length > 0 ? rowsText(l.mine.reduce((a, s) => a + s.source.rows, 0)) : ""}</td>
            </tr>
          );
        })}
      </tbody>
    </table>
  );
}

/** A project's parts that are not workloads, said under its list: their telemetry is in Logs and Traces. */
function OtherParts({ project, parts, sources }: { project: string; parts: Project["parts"]; sources: PlacedSources["sources"] | null }) {
  const sourceParts = parts.filter((p) => p.source);
  const none = parts.filter((p) => !p.source);
  const loose = (sources ?? []).filter((s) => s.in_project && s.part === null).length;
  const names = (list: Project["parts"]) => list.map((p) => p.id).join(", ");
  return (
    <p className="quiet svc-note" data-testid="other-parts">
      {sourceParts.length > 0 && `${names(sourceParts)} ${sourceParts.length === 1 ? "is a source part: its" : "are source parts: their"} telemetry is in Logs and Traces. `}
      {none.length > 0 && `${names(none)} ${none.length === 1 ? "names" : "name"} neither a workload nor a source. `}
      {loose > 0 && `${many(loose, "source")} sent with ${project}'s token ${loose === 1 ? "is" : "are"} claimed by no part.`}
    </p>
  );
}

// ---- The sources no project claims, paged. ----

interface Pages {
  /** What the pages are of: the frame's question (scope, range, V and K chosen), not its refresh. */
  of: string;
  /** The range and K the first page was read with: every later page is asked with them. */
  query: ExploreFrame | null;
  answer: UnclaimedPage | null;
  problem: string | null;
  busy: boolean;
  /** "Show more" was read: the pages hold their question while a following page moves on. */
  paged: boolean;
  /** The reason the cursor was invalidated and the list read again from the start. */
  restarted: string | null;
}

/**
 * The sources no project claims, a hundred at a time. The pages are kept by what they ask (the
 * frame's `what`), as Logs' are: a following page's refresh reads the first page again only while
 * no later page was read, and its rows stay on screen meanwhile; once paged on, the pages hold the
 * range and K they were read by, and say so. Another question drops them.
 */
function useUnclaimed(frame: ExploreFrame, enabled: boolean): Pages & { more: () => void } {
  const of = frame.what;
  const rereadRegistry = useContext(RereadRegistry);
  const restartReason = useRef<string | null>(null);
  const empty = (busy: boolean): Pages => ({ of, query: null, answer: null, problem: null, busy, paged: false, restarted: null });
  const [pages, setPages] = useState<Pages>(() => empty(true));
  const now = useRef(pages);
  now.current = pages;
  const flight = useRef<AbortController | null>(null);
  const ask = async (query: NonNullable<Pages["query"]>, after: string | null, signal: AbortSignal) => {
    const page = await get<UnclaimedPage>("/v1/app/sources", { from: query.from, to: query.to, k: query.k, unclaimed: "yes", ...(after === null ? {} : { after }) }, signal);
    const words = notAnswered(page, query);
    if (words) throw new Error(words);
    return page;
  };
  const first = () => {
    const restarted = restartReason.current;
    flight.current?.abort();
    const c = new AbortController();
    flight.current = c;
    const query = frame;
    // The rows of this question stay on screen while its first page is read again.
    setPages((p) => (p.of === of && !restarted ? { ...p, busy: true } : empty(true)));
    ask(query, null, c.signal).then(
      (a) => {
        if (flight.current !== c) return;
        restartReason.current = null;
        setPages((p) => ({ of, query, answer: a, problem: null, busy: false, paged: false, restarted: restarted ?? (p.of === of ? p.restarted : null) }));
      },
      (e: unknown) => {
        if (flight.current !== c || c.signal.aborted) return;
        setPages({ ...empty(false), problem: e instanceof Error ? e.message : String(e) });
      },
    );
  };
  const firstOf = useRef(first);
  firstOf.current = first;
  useEffect(() => {
    // A refresh of pages paged on holds them; a new question, or the first page alone, is read.
    const p = now.current;
    if (!enabled || (p.of === of && p.paged)) return;
    firstOf.current();
  }, [enabled, of, frame.refresh]);
  useEffect(() => () => flight.current?.abort(), []);
  const more = () => {
    if (!pages.answer?.next || pages.busy || pages.query === null) return;
    flight.current?.abort();
    const c = new AbortController();
    flight.current = c;
    setPages((p) => ({ ...p, busy: true }));
    ask(pages.query, pages.answer.next, c.signal).then(
      (a) => {
        if (flight.current !== c) return;
        setPages((p) => ({ ...p, answer: { ...a, sources: [...(p.answer?.sources ?? []), ...a.sources] }, busy: false, paged: true, restarted: null, problem: null }));
      },
      (e: unknown) => {
        if (flight.current !== c || c.signal.aborted) return;
        const changed = e instanceof ApiError ? changedSinceFirst(e.status, e.message) : null;
        if (changed) {
          restartReason.current = changed;
          rereadRegistry?.();
          firstOf.current();
        } else setPages((p) => ({ ...p, busy: false, problem: e instanceof Error ? e.message : String(e) }));
      },
    );
  };
  return { ...(pages.of === of ? pages : empty(true)), more };
}

function UnclaimedSources({ frame, pages }: { frame: ExploreFrame; pages: ReturnType<typeof useUnclaimed> }) {
  const answer = pages.answer;
  const rows = answer?.sources ?? [];
  const id = "svc-unclaimed-sources";
  const held = pages.query && keptOf(pages.query, frame).held;
  useViewHeld(answer && held);
  const versions = answer?.projects ? scopeWords("unclaimed", { version: null, projects: answer.projects }).replace(/^Everything else: no project claims these, /, "").replace(/^Everything else: /, "") : null;
  return (
    <section className="svc-section" aria-labelledby={id}>
      <h3 id={id} className="svc-section-head">
        Sources no project claims
      </h3>
      {answer !== null && (
        <p className="quiet svc-section-says" data-testid="sources-count">
          {rows.length.toLocaleString("en-US")} of {many(answer.total, "source")}
          {versions ? `, ${versions}` : ""}
        </p>
      )}
      {pages.query && held && (
        <p className="quiet svc-note" data-testid="sources-held">
          These pages are of the range from {clock(pages.query.from)} to {clock(pages.query.to)}, as known by K {pages.query.k.toLocaleString("en-US")}: {pages.paged ? "they are held while you page on, and the page moves on meanwhile." : "reading the latest sources."}
        </p>
      )}
      {pages.restarted && (
        <p className="svc-note" role="status">
          {pages.restarted}: the list was read again from the start.
        </p>
      )}
      {pages.problem && <p className="problem">The sources no project claims could not be read: {pages.problem}</p>}
      {answer?.total === 0 && <p className="quiet svc-note">Every source of the range is claimed by a project.</p>}
      {rows.length === 0 && pages.busy && (
        <p className="quiet svc-note" aria-busy="true">
          Reading the sources no project claims
        </p>
      )}
      {rows.length > 0 && (
        <table className="svc-table svc-unclaimed">
          <thead>
            <tr>
              <th scope="col" className="name">
                Service
              </th>
              <th scope="col">Sender</th>
              <th scope="col">Signals</th>
              <th scope="col" className="num">
                Rows
              </th>
              <th scope="col" className="num">
                First
              </th>
              <th scope="col" className="num">
                Last
              </th>
              <th scope="col">What else it says of itself</th>
            </tr>
          </thead>
          <tbody>
            {rows.map(({ source: s }) => (
              <tr key={`${s.sender_id} ${String(s.source_id)}`}>
                <td className="name">
                  <span className="svc-name" title={s.service}>
                    {s.service || "no service.name"}
                  </span>
                </td>
                <td>{s.sender}</td>
                <td>{[...s.signals].sort().join(", ")}</td>
                <td className="num" data-label="Rows">{rowsText(s.rows)}</td>
                <td className="num" data-label="First">{clock(big(s.first_ns))}</td>
                <td className="num" data-label="Last">{clock(big(s.last_ns))}</td>
                <td className="resource">
                  {Object.entries(s.resource)
                    .filter(([k]) => k !== "service.name")
                    .slice(0, 3)
                    .map(([k, v]) => `${k} = ${v}`)
                    .join(", ")}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {answer?.next && (
        <button type="button" className="ask svc-more" onClick={pages.more} disabled={pages.busy}>
          Show more
        </button>
      )}
    </section>
  );
}
