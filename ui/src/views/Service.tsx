// A workload's page: its name and where it runs; then a dashboard made for it from
// what it sends, `/v1/service`'s document, drawn read-only by the board's own Board; then "At V",
// its members, its connections and what it holds open.
//
// - The document is asked over the page's range at its K, under the scope's project and version
//   or none; Everything else asks with unclaimed=yes, as its list keyed the workload
//   (signals.tsx's workloadParams). It is read again when the range or K changes,
//   or on a following page once V has moved 10 minutes on; a document of the same text keeps the
//   board drawn as it is. The board's panels are asked with the page's frame, as a board's are.
// - Nothing on it writes but "Keep in P", shown under a project: one PUT of the document as the
//   dashboard NAME-service with `If-None-Match: *`, whose own check runs first, by whoever is
//   signed in; then the board opens. Under Everything the page names the projects the workload
//   is a part of, or says it is in none.
// - Evidence not read whole says why, in its own words, and the page shows At V alone.

import { useEffect, useId, useMemo, useRef, useState, type MouseEvent } from "react";
import { cancelled, get, refusal, send } from "../api";
import { DrawerScope } from "../board/Drawer";
import { Board } from "../board/Board";
import "../board/board.css";
import type { BoardFrame } from "../dash/clock";
import type { Problem } from "../dash/document";
import { slugOf } from "../dash/draft";
import { openGiven, type Opened } from "../dash/opening";
import type { Snapshot } from "../dash/registry";
import { Asker, AskerContext, type Landed } from "../dash/snapshots";
import { keyId, kindLabel, workloadLabel } from "../parties";
import { AtV } from "../panels/AtV";
import { notAnswered, useQuestion, projectOf, scopeKey, scopeOf, type Said, type ExploreFrame, type Scope } from "../scope";
import { boardAddress, getPlace, openBoard, selectionText } from "../state";
import { keptOf, traceWords, useViewHeld, workloadParams, WorkloadLinks, type Membership, type Kept } from "./signals";
import { clock } from "../time";
import type { Graph, ProducerFacts, WorkloadKey } from "../types";
import "./service.css";

interface Props {
  scope: Scope;
  workload: WorkloadKey;
  frame: ExploreFrame;
  /** The frame the map's answer (`graph`, `producers`) is of: its members are chosen at its V. */
  kept: Kept;
  graph: Graph;
  producers: ProducerFacts[];
  lookbackS: number;
  onSelect: (key: WorkloadKey) => void;
  onClose: () => void;
}

/** `/v1/service`'s answer (crates/infr-server/src/api_service.rs). */
export interface ServiceAnswer extends Said {
  project: { name: string; version: number | bigint } | null;
  k: number | bigint;
  from: number | bigint;
  to: number | bigint;
  evidence: { complete: boolean; said: string[] };
  document: unknown;
  problems: Problem[];
  in_projects: Membership[] | null;
  in_everything: WorkloadKey[] | null;
}

/** A following page reads its document again once V has moved this far on. */
const AGAIN_NS = 10n * 60n * 1_000_000_000n;

/** What a document is read over: the range, K, and the scope at its version; and the frame it was first asked by. */
interface Window {
  from: bigint;
  to: bigint;
  k: bigint;
  scope: string;
  frame: ExploreFrame;
}

/** The dashboard "Keep in P" keeps the page as: NAME-service, a unit's `.service` left out of NAME. */
export function serviceSlug(workload: WorkloadKey): string {
  const stem = slugOf(workload.name.replace(/\.service$/, "")).slice(0, 55).replace(/-+$/, "") || "workload";
  return `${stem}-service`;
}


/** The board already pins the URLs behind each drawn panel. Share whether any still answers an
 * earlier question with Explore, including after the replacement document itself has arrived. */
class ServiceAsker extends Asker {
  private drawn = new Map<string, string>();
  private wanted = new Map<string, string>();

  constructor(private sayHeld: (held: boolean) => void, frame: ExploreFrame) { super(frame); }

  private report() {
    this.sayHeld([...this.drawn].some(([key, urls]) => this.wanted.has(key) && this.wanted.get(key) !== urls));
  }

  override want(key: string, urls: string[], order: number, heard: () => void) {
    super.want(key, urls, order, heard);
    this.wanted.set(key, urls.join("\n"));
    this.report();
  }

  override pin(key: string, urls: string[], payloads: readonly Landed[] = []) {
    super.pin(key, urls, payloads);
    this.drawn.set(key, urls.join("\n"));
    this.report();
  }

  override unwant(key: string) {
    super.unwant(key);
    this.wanted.delete(key);
    this.report();
  }

  override unpin(key: string) {
    super.unpin(key);
    this.drawn.delete(key);
    this.report();
  }
}

/** The board's Asker, made when the page opens and let go when it closes. */
function useAsker(frame: ExploreFrame) {
  // The service is reopened when its registry changes. Every panel of this opening shares it.
  const [opening] = useState(frame);
  const [asker, setAsker] = useState<ServiceAsker | null>(null);
  const [held, setHeld] = useState(false);
  useEffect(() => {
    const made = new ServiceAsker(setHeld, opening);
    setAsker(made);
    return () => made.dispose();
  }, [opening]);
  return { asker, held };
}

export function Service({ scope, workload, frame, kept, graph, producers, lookbackS, onSelect, onClose }: Props) {
  const id = keyId(workload);
  const name = workloadLabel(workload);
  const heading = useRef<HTMLHeadingElement>(null);
  // Focus goes to the page's heading when it opens: Escape and the keyboard start there.
  useEffect(() => heading.current?.focus(), [id]);
  const host = (p: string) => producers.find((x) => x.producer === p)?.hostname ?? p.slice(-8);
  const known = graph.workloads.find((w) => keyId(w.key) === id);
  const on = known ? [...new Set(known.members.map((m) => host(m.producer)))].join(", ") : "";
  const project = projectOf(scope);
  const version = project === null ? null : (frame.projectVersion ?? (typeof scope === "object" ? scope.version : null));

  // The window the document is read over: the page's, or on a following page the last one read
  // until V has moved 10 minutes on, for the same workload, scope, range length and K.
  const of = `${id} ${scopeKey(scope)} ${String(version ?? "")}`;
  const last = useRef<Window | null>(null);
  const before = last.current;
  const window: Window =
    frame.following && before !== null && before.scope === of && before.k === frame.k && before.to - before.from === frame.to - frame.from && frame.to >= before.to && frame.to - before.to < AGAIN_NS ? before : { from: frame.from, to: frame.to, k: frame.k, scope: of, frame };
  last.current = window;
  // Asked as the list keyed it: under Everything else with unclaimed=yes (workloadParams).
  const query = { workload: selectionText(workload), from: window.from, to: window.to, k: window.k, ...workloadParams(scope, frame) };
  const began = useRef(0);
  const read = useQuestion<ServiceAnswer, Window>(
    (signal) => {
      began.current = performance.now();
      return get<ServiceAnswer>("/v1/service", query, signal);
    },
    `service ${window.from} ${window.to} ${window.k} ${of}`,
    "",
    window,
    (previous) => previous.scope === of,
  );
  const [took, setTook] = useState<number | null>(null);
  useEffect(() => {
    if (read.answer !== null && read.asked) setTook(Math.round(performance.now() - began.current));
  }, [read.answer, read.asked]);
  // An answer of another scope or version is not drawn: it is said.
  const answer = read.answer;
  const other = answer === null ? null : notAnswered(answer, frame);
  // The frame the board is drawn on: the page's, or, while a new range's document is read, the
  // frame the document drawn was asked by, said as held. Its panels never ask a range by the names
  // of another range's document.
  const answered = read.of;
  const drawnOn: Kept = answer && !other && answered && (answered.from !== frame.from || answered.to !== frame.to || answered.k !== frame.k) ? keptOf(answered.frame, frame) : { at: frame, held: null };
  const at = drawnOn.at;

  // The board, opened from the document given: kept as it is while its text is the same.
  const opened = useRef<{ text: string; of: string; opened: Opened } | null>(null);
  if (answer !== null && other === null && answer.document !== null) {
    const given = openGiven(answer.document, answer.problems, { project, version, slug: serviceSlug(workload), title: name, workload }, { k: at.k, v: at.v, basis: "hosts", settle_ns: 0, hosts_last_scan_ns: null });
    // The board's project holds the workload as the project's own part, by its ID at the version
    // answered, so that a link from a panel narrows Explore to it; none where it is not known.
    const part = project === null || answer.project === null ? undefined : answer.in_projects?.find((p) => p.name === project && BigInt(p.version) === BigInt(answer.project!.version) && (!p.workload || keyId(p.workload) === id))?.part;
    const made: Opened = { ...given, project: { ...given.project, parts: part === undefined ? [] : [{ id: part, workload }] } };
    if (opened.current === null || opened.current.text !== made.text || opened.current.of !== of) opened.current = { text: made.text, of, opened: made };
  }
  const board = answer !== null && other === null && answer.document !== null ? opened.current!.opened : null;
  const values = getPlace().values;
  const boardFrame = useMemo<BoardFrame>(
    () => ({
      ...at,
      // Under everything the page is of no project: its questions name none (openGiven).
      project: project ?? (null as unknown as string),
      slug: serviceSlug(workload),
      projectVersion: version ?? 0n,
      dashVersion: 0n,
      values,
      anys: [],
      basis: at.following ? "telemetry" : "held",
      // Under Everything else its panels ask what no project claims, as its list keyed the workload.
      unclaimed: scope === "unclaimed",
      hostsLastScan: null,
      linkK: null,
    }),
    [at, project, version, values, workload, scope],
  );
  // An action from what the board drew, or a late answer of Keep, acts only while the address names this page.
  const here = useMemo(() => {
    const scoped = scopeKey(scope);
    return () => {
      const p = getPlace();
      return p.view === "services" && p.selected !== null && keyId(p.selected) === id && scopeKey(scopeOf(p)) === scoped;
    };
  }, [id, scope]);
  const named = useMemo(() => (_: Snapshot) => here(), [here]);
  const panels = useAsker(frame);
  const asker = panels.asker;
  useViewHeld(drawnOn.held ?? (board && panels.held ? "Some service panels still show an earlier answer. Each gives its V and K." : null));

  let body;
  if (read.problem !== null && answer === null) body = <p className="problem">This page could not be read: {read.problem}</p>;
  else if (answer === null) body = <p className="quiet workload-reading" aria-busy="true">Reading what {name} sent in this range</p>;
  else if (other !== null) body = <p className="quiet">{other}</p>;
  else if (answer.document === null)
    body = (
      <div className="workload-unread" role="status">
        <p>Its panels are not drawn: what {name} sent in this range was not read whole.</p>
        <ul className="plain">
          {answer.evidence.said.map((s) => (
            <li key={s}>{s}</li>
          ))}
        </ul>
      </div>
    );
  else if (board !== null && asker !== null) {
    const words = traceWords({ scope, part: null });
    const tracePanels = board.read.is === "v1" ? board.read.doc.panels.filter((p) => p.type === "trace").map((p) => p.id) : [];
    body = (
      <AskerContext.Provider value={asker}>
        {drawnOn.held && (
          <p className="quiet held" data-testid="board-held">
            {drawnOn.held}
          </p>
        )}
        {/* Explore's navigation is beside the grid: on a wide window the grid is narrowed for it, never stacked. */}
        <DrawerScope.Provider value={words ? { words, panels: tracePanels } : null}>
          <Board opened={board} frame={boardFrame} stale={!read.current || drawnOn.held !== null} beside named={named} />
        </DrawerScope.Provider>
      </AskerContext.Provider>
    );
  }

  return (
    <article className="workload-page" aria-label={name} data-read-ms={took ?? undefined}>
      <header className="workload-head">
        <div className="workload-who">
          <h2 ref={heading} tabIndex={-1}>
            {name}
          </h2>
          <p className="quiet">
            {kindLabel(workload.kind)}
            {on ? ` on ${on}` : ""}; its members chosen at V, {clock(kept.at.v)}
          </p>
        </div>
        <div className="workload-keep">
          {project !== null ? <KeepIn project={project} version={version} workload={workload} document={board?.text ?? null} here={here} /> : <InProjects workload={workload} name={name} answer={other ? null : answer} frame={at} />}
        </div>
        <button type="button" className="back" onClick={onClose} aria-keyshortcuts="Escape">
          Back to every service
        </button>
      </header>
      {read.problem !== null && answer !== null && <p className="problem">The page was not read again: {read.problem}</p>}
      <section className="workload-board" aria-label={`A dashboard of ${name}`}>
        {body}
      </section>
      <section className="workload-at-v" aria-label="At V">
        <h3>At V</h3>
        <AtV workload={workload} scope={scope} frame={kept.at} lookbackS={lookbackS} hostName={host} onSelect={onSelect} />
      </section>
    </article>
  );
}

/**
 * "Keep in P": the page kept as P's dashboard NAME-service, once, then opened. A late answer is
 * acted on only while the place still names this page (`here`): the board opens from it, never
 * from where the reader went meanwhile; under another scope the page says it was kept, with a
 * link; once the page is closed the answer is let go.
 */
function KeepIn({ project, version, workload, document, here }: { project: string; version: bigint | null; workload: WorkloadKey; document: string | null; here: () => boolean }) {
  const slug = serviceSlug(workload);
  const [state, setState] = useState<{ is: "idle" | "keeping" } | { is: "taken" } | { is: "kept"; project: string } | { is: "refused"; why: string }>({ is: "idle" });
  const said = useId();
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  const keep = async () => {
    if (document === null || state.is === "keeping") return;
    setState({ is: "keeping" });
    try {
      // The PUT's own check runs before anything is written: a document it refuses is not kept.
      const s = await send("PUT", `/v1/projects/${encodeURIComponent(project)}/dashboards/${encodeURIComponent(slug)}`, {}, { body: document, ifNoneMatch: "*" });
      if (!mounted.current) return;
      if (s.status === 201 || s.status === 200) {
        if (here()) openBoard(project, slug);
        else setState({ is: "kept", project });
      } else if (s.status === 412) setState({ is: "taken" });
      else if (s.status === 422) {
        const problems = (s.body as { problems?: { at: string; why: string }[] } | null)?.problems ?? [];
        setState({ is: "refused", why: `the check refused it: ${problems.map((p) => `${p.why} (${p.at})`).join("; ") || refusal(s)}` });
      } else setState({ is: "refused", why: refusal(s) });
    } catch (e) {
      if (!cancelled(e) && mounted.current) setState({ is: "refused", why: "the server could not be reached" });
    }
  };
  const open = (e: MouseEvent, of = project) => {
    e.preventDefault();
    openBoard(of, slug);
  };
  return (
    <>
      <button type="button" className="keep" onClick={() => void keep()} disabled={document === null || state.is === "keeping" || state.is === "taken" || state.is === "kept"} aria-describedby={said} aria-busy={state.is === "keeping"}>
        Keep in {project}
      </button>
      <p id={said} className="quiet keep-said" role={state.is === "idle" || state.is === "keeping" ? undefined : "status"}>
        {state.is === "taken" ? (
          <>
            {project} already has a dashboard {slug}:{" "}
            <a href={boardAddress(project, slug)} onClick={open}>
              open it
            </a>
          </>
        ) : state.is === "kept" ? (
          <>
            Kept as {state.project}'s dashboard {slug}:{" "}
            <a href={boardAddress(state.project, slug)} onClick={(e) => open(e, state.project)}>
              open it
            </a>
          </>
        ) : state.is === "refused" ? (
          `It was not kept: ${state.why}.`
        ) : (
          `As the dashboard ${slug} of ${project}${version === null ? "" : `, at version ${version}`}`
        )}
      </p>
    </>
  );
}

/** Under everything: the projects the workload is a part of, each opening its page there; or none. */
function InProjects({ workload, name, answer, frame }: { workload: WorkloadKey; name: string; answer: ServiceAnswer | null; frame: ExploreFrame }) {
  const list = answer?.in_projects;
  if (answer === null || list === undefined) return null;
  if (list === null && answer.in_everything === null) return <p className="quiet keep-said">Which projects hold {name} is unknown because the map could not be read.</p>;
  if (list === null) return <p className="quiet keep-said">There are more than 100 projects: which hold {name} is not read.</p>;
  if (list.length === 0) return <p className="quiet keep-said">{name} is in no project: make it a part of one to keep this page.</p>;
  return (
    <p className="quiet keep-said">
      {name} is a part of{" "}
      {list.map((p, i) => {
        return (
          <span key={`${p.name}:${p.part}`}>
            {i > 0 && (i === list.length - 1 ? " and " : ", ")}
            <WorkloadLinks workload={workload} destination={p} frame={frame} label={p.name} />
            {p.part !== workload.name ? ` (as ${p.part})` : ""}
          </span>
        );
      })}
      : its page there can be kept.
    </p>
  );
}
