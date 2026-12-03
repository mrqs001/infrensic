// The page: a project's dashboard (board/BoardPage.tsx), or Explore: a top bar, Tide's band, a
// left navigation and a view, all of one range, V and K, and of one scope (scope.ts): a project,
// everything, or what no project claims.
//
// Explore's clock is `/v1/now` with the scope's project, as a board's is (dash/clock.ts): a
// following page asks it every 30 s, and its V and K are the refresh's, its project version the
// one every question of the refresh asks at. So a project with no hosts follows the server's
// telemetry clock, and an installation with no agent still opens Logs. A held page asks it once,
// for how far K reaches. Every question is asked with the scope's parameters (scopeParams), and
// an answer is shown only while it is of the frame's scope and project version: answers kept from
// another scope are never drawn under this one's name while its own are read. The map and ports
// answer for V; charts span the range.

import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { big, get, giveToken, hasToken, onToken, takeToken, tokenOf } from "./api";
import { useAnswer } from "./ask";
import { AgentsView } from "./AgentsView";
import { BoardPage } from "./board/BoardPage";
import { useRefreshMs } from "./dash/clock";
import { PageFoot } from "./board/PageFoot";
import { ChartGroup } from "./Chart";
import { MapView } from "./MapView";
import { keyId } from "./parties";
import { ServicePanel } from "./ServicePanel";
import { Band } from "./shell/Band";
import { AppRail, useRailExpanded } from "./shell/AppRail";
import { Search, typing, type Found } from "./shell/Search";
import { SubNav } from "./shell/SubNav";
import { TopBar } from "./shell/TopBar";
import { hostParams, notAnswered, onMap, projectOf, registryKey, RereadRegistry, scopeKey, scopeOf, scopeParams, useQuestion, type ExploreFrame, type Scope } from "./scope";
import { VIEWS, exploreFrame, getPlace, nothingKept, select, setMapOptions, setView, settleAddress, settleExplore, stepV, subscribe, zoomOut, zoomTo, type Place } from "./state";
import type { GraphAnswer, HostMetricsAnswer, NowAnswer, ProducersAnswer, WorkloadKey } from "./types";
import { Logs } from "./views/Logs";
import { Hosts } from "./views/Hosts";
import { Ports } from "./views/Ports";
import { Platform } from "./views/Platform";
import { Traces } from "./views/Traces";
import { Service } from "./views/Service";
import { Services } from "./views/Services";
import { Storage } from "./views/Storage";
import { keptOf, ViewHeld, type Kept } from "./views/signals";

takeToken();
settleAddress();

export function App() {
  const [authed, setAuthed] = useState(hasToken());
  const [railExpanded, toggleRail] = useRailExpanded();
  // Sync auth state on hashchange, login, or sign-out.
  useEffect(() => onToken(() => setAuthed(hasToken())), []);
  const place = useSyncExternalStore(subscribe, getPlace);
  if (!authed) return <NoToken />;
  return place.view === "board" ? (
    <BoardPage place={place} railExpanded={railExpanded} onToggleRail={toggleRail} />
  ) : (
    <Page place={place} railExpanded={railExpanded} onToggleRail={toggleRail} />
  );
}

/** Sleek centered sign-in card: accepts either a raw access token, a `ui-link` URL, or a token file. */
function NoToken() {
  const [input, setInput] = useState("");
  const [wrong, setWrong] = useState(false);
  const [fileError, setFileError] = useState(false);
  return (
    <main className="auth-shell">
      <div className="auth-card">
        <div className="auth-head">
          <span className="rail-mark" aria-hidden="true">
            In
          </span>
          <div>
            <h1>Infrensic</h1>
            <p className="auth-sub">Sign in once — your session stays signed in across reloads and tabs.</p>
          </div>
        </div>
        <form
          className="auth-form"
          onSubmit={(e) => {
            e.preventDefault();
            const token = tokenOf(input);
            if (token) giveToken(token);
            else setWrong(true);
          }}
        >
          <label htmlFor="auth-token">Access token or sign-in link</label>
          <input
            id="auth-token"
            type="password"
            autoComplete="current-password"
            spellCheck={false}
            placeholder="Paste token or http://…#token=…"
            value={input}
            onChange={(e) => {
              setInput(e.target.value);
              setWrong(false);
            }}
            aria-describedby={wrong ? "auth-wrong" : undefined}
          />
          {wrong && (
            <p id="auth-wrong" className="auth-err" role="alert">
              Enter a valid access token or a link containing #token=…
            </p>
          )}
          <button type="submit" className="tb-btn primary auth-submit">
            Sign in
          </button>
        </form>
        <div className="auth-divider">
          <span>or</span>
        </div>
        <label className="auth-file">
          <span>Load console.token file</span>
          <input
            id="login-file"
            type="file"
            onChange={async (event) => {
              const file = event.currentTarget.files?.[0];
              if (!file) return;
              const value = file.size <= 256 ? await file.text().catch(() => "") : "";
              if (/^[0-9a-f]{64}$/.test(value.trim())) giveToken(value.trim());
              else setFileError(true);
            }}
          />
        </label>
        {fileError && (
          <p className="auth-err" role="alert">
            That file does not contain a valid 64-character token.
          </p>
        )}
      </div>
    </main>
  );
}

interface Snapshot {
  at: bigint;
  k: bigint;
  /** The frame the snapshot was asked by: what ran at V is said at this V. */
  frame: ExploreFrame;
  graph: GraphAnswer;
  producers: ProducersAnswer;
}

/** Whether what was asked by one frame is of another's scope and project version: answers of another are not shown on it. */
function sameScope(a: ExploreFrame | null, b: ExploreFrame): boolean {
  return a !== null && scopeKey(a.scope) === scopeKey(b.scope) && a.projectVersion === b.projectVersion;
}

function Page({ place, railExpanded, onToggleRail }: { place: Place; railExpanded: boolean; onToggleRail: () => void }) {
  const { time, lookbackS } = place;
  const [showBand, setShowBand] = useState(false);
  const scope: Scope = useMemo(() => scopeOf(place), [place.project, place.projectVersion, place.unclaimed]); // eslint-disable-line react-hooks/exhaustive-deps
  const [tick, setTick] = useState(0);
  const intervalMs = useRefreshMs();
  // Following again after being held: the clock is asked at once, then every `intervalMs`.
  const wasFollowing = useRef(time.following);
  useEffect(() => {
    if (time.following && !wasFollowing.current) setTick((n) => n + 1);
    wasFollowing.current = time.following;
    if (!time.following) return;
    const timer = window.setInterval(() => setTick((n) => n + 1), intervalMs);
    return () => window.clearInterval(timer);
  }, [time.following, intervalMs]);

  // The clock of the scope's project, or of everything: a following page's range end, K and
  // project version. A held page asks it once, for how far K reaches, and, when its address names
  // no version, for the version it shows. An answer of another scope is not this frame's clock.
  const project = projectOf(scope);
  const heldVersion = !time.following && typeof scope !== "string" ? scope.version : null;
  const clockOf = `${project ?? "-"} ${heldVersion ?? "-"}`;
  const latest = useAnswer<NowAnswer, string>((signal) => get<NowAnswer>("/v1/now", project === null ? {} : heldVersion === null ? { project } : { project, project_version: heldVersion }, signal), `now ${clockOf}`, `tick ${tick}`, clockOf);
  const clock = latest.answer && latest.of === clockOf && (project === null || latest.answer.project?.name === project) ? latest.answer : null;
  const newestK = clock ? big(clock.k) : null;
  const clockV = clock ? big(clock.v) : null;
  const clockVersion = clock?.project ? BigInt(clock.project.version) : null;
  const frame: ExploreFrame | null = useMemo(() => exploreFrame(time, scope, newestK === null || clockV === null ? null : { v: clockV, k: newestK, version: clockVersion }), [time, scope, newestK, clockV, clockVersion]);
  const end = newestK !== null && frame && newestK > frame.k ? newestK : frame?.k ?? 0n;
  useEffect(() => {
    if (frame && !frame.following) settleExplore(place, frame);
  }, [frame, place]);

  // The map and the agents at V by K, shown together as the answer of one V and one K, of the
  // frame's scope. Hosts are claimed by no project: under Everything else they are everything's.
  const [registryRead, setRegistryRead] = useState(0);
  const rereadRegistry = useCallback(() => setRegistryRead((n) => n + 1), []);
  const snapshot = useQuestion<Snapshot, ExploreFrame & { lookbackS: number }>(
    frame
      ? async (signal) => {
          const [graph, producers] = await Promise.all([
            get<GraphAnswer>("/v1/graph", { at: frame.v, k: frame.k, lookback_s: lookbackS, ...scopeParams(frame.scope, frame) }, signal),
            get<ProducersAnswer>("/v1/producers", { at: frame.v, k: frame.k, lookback_s: lookbackS, ...hostParams(frame.scope, frame) }, signal),
          ]);
          return { at: big(graph.at), k: big(graph.k), frame: onMap(frame, graph), graph, producers };
        }
      : null,
    `snapshot ${frame?.what} ${lookbackS} ${registryRead}`,
    frame?.refresh,
    frame ? { ...frame, lookbackS } : undefined,
    (of) => frame !== null && sameScope(of, frame) && of.lookbackS === lookbackS,
  );
  // Only of this frame's scope and project version: one kept from another while this one's is read is not shown.
  // An answer that names another project or version is said, not drawn: its question is asked again.
  const notOurs = snapshot.answer && frame ? (notAnswered(snapshot.answer.graph, frame) ?? notAnswered(snapshot.answer.producers, { scope: frame.scope === "unclaimed" ? "everything" : frame.scope, projectVersion: frame.projectVersion })) : null;
  const shown = notOurs === null ? snapshot.answer : null;
  // The frame the snapshot drawn is of: a kept one, while the next V or refresh is read, says so.
  const viewFrame = useMemo(() => frame && shown ? onMap(frame, shown.graph) : frame, [frame, shown]);
  const kept = viewFrame && shown ? keptOf(shown.frame, viewFrame) : null;

  // The hosts of the snapshot shown, enrolled ones that sent nothing yet included: one population
  // for the top bar, the band, the strip and the Hosts view, never another K's.
  const hostIds = useMemo(() => {
    const ids = new Set([...(shown?.producers.producers ?? []), ...(shown?.graph.graph.producers ?? [])].map((p) => p.producer));
    return [...ids].sort();
  }, [shown]);
  const hostFrame = shown?.frame;
  const population = hostIds.join(",");
  const needDevices = place.view === "hosts";
  const band = useQuestion<HostMetricsAnswer[], ExploreFrame & { population: string; needDevices: boolean }>(
    hostFrame && hostIds.length
      ? (signal) =>
          Promise.all(
            hostIds.map((id) =>
              get<HostMetricsAnswer>(
                "/v1/metrics/host",
                { producers: id, from: hostFrame.from, to: hostFrame.to, k: hostFrame.k, ...(needDevices ? {} : { devices: "no" }), ...hostParams(hostFrame.scope, hostFrame) },
                signal,
              ),
            ),
          )
      : null,
    `band ${hostFrame?.what} ${population} ${needDevices ? "dev" : "nod"}`,
    hostFrame?.refresh,
    hostFrame && { ...hostFrame, population, needDevices },
    (of) => !!hostFrame && sameScope(of, hostFrame) && of.population === population && (!needDevices || of.needDevices),
  );
  const [viewHeld, setViewHeld] = useState<string | null>(null);
  const held = kept?.held ?? (viewFrame && band.answer && band.of ? keptOf(band.of, viewFrame).held : null) ?? viewHeld;

  // A service opened, and the element it was opened from, to give focus back to when it closes.
  const opener = useRef<Element | null>(null);
  const open = useCallback((key: WorkloadKey, returnTo?: Element | null) => {
    opener.current = returnTo === undefined ? document.activeElement : returnTo;
    select(key);
  }, []);
  // The interval a view sets on the band ("what changed"'s two times), shown while that view is.
  const [changedOf, setChangedOf] = useState<{ view: string; from: bigint; to: bigint } | null>(null);
  const setChanged = useCallback((interval: { from: bigint; to: bigint } | null) => setChangedOf(interval && { view: getPlace().view, ...interval }), []);
  const changed = changedOf && changedOf.view === place.view ? { from: changedOf.from, to: changedOf.to } : null;
  const close = useCallback(() => {
    select(null);
    const to = opener.current;
    opener.current = null;
    if (!(to instanceof HTMLElement)) return;
    if (to.isConnected) {
      to.focus();
      return;
    }
    // A list the page replaced is drawn again: focus goes to the same opener in it, by its key.
    const key = to.dataset.focusKey;
    if (!key) return;
    let tries = 0;
    const again = () => {
      const found = document.querySelector<HTMLElement>(`[data-focus-key="${CSS.escape(key)}"]`);
      if (found) found.focus();
      else if (++tries < 10) requestAnimationFrame(again);
    };
    requestAnimationFrame(again);
  }, []);

  // [ and ] move V, z zooms out, Escape closes what is open. `/` is search's own.
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.ctrlKey || e.metaKey || e.altKey) return;
      if (e.key === "Escape") {
        if (getPlace().selected) close();
        return;
      }
      if (typing(e.target) || !frame) return;
      if (e.key === "[") stepV(frame, -1);
      else if (e.key === "]") stepV(frame, 1);
      else if (e.key === "z") zoomOut(frame);
      else return;
      e.preventDefault();
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, [frame, close]);

  const onZoom = useCallback((from: bigint, to: bigint) => frame && zoomTo(frame, from, to, "drag"), [frame]);

  const choose = (found: Found, returnTo: Element | null) => {
    if (found.kind === "service" && found.key) {
      if (place.view !== "map" && place.view !== "services") setView("services");
      open(found.key, returnTo);
    } else setView(found.kind === "host" ? "hosts" : "ports");
  };

  let problem: string | null = null;
  // A refusal is said only of the scope asked now.
  const failed = (latest.of === clockOf ? latest.problem : null) ?? snapshot.problem ?? notOurs;
  if (failed) problem = failed;
  const unauthorised = latest.status === 401 || snapshot.status === 401;
  if (unauthorised) problem = "The server did not take this page's token. Run infr-server ui-link again and open the new address.";
  // Of everything, with no scan stored: the agents enrolled are listed, and what telemetry holds is shown.
  const nothingYet = scope === "everything" && clock !== null && (clock.hosts_last_scan_ns === null || clock.hosts_last_scan_ns === undefined) && shown !== null && shown.producers.producers.every((p) => !p.records);

  const hosts = shown?.producers.producers ?? [];
  // Not covered at V: no records, or not watched then, by the facts of the host or, lacking them, the map's.
  const missing = hostIds.filter((id) => {
    const p = hosts.find((x) => x.producer === id);
    return p ? !p.records || p.coverage !== "Yes" : shown?.graph.graph.producers.find((x) => x.producer === id)?.coverage !== "Yes";
  }).length;
  // Another time chosen, and not yet answered: a refresh of the same time is not a choice.
  const loading = problem === null && (frame === null || !snapshot.asked);
  const selected = place.selected;
  // The map opens a service beside it; the Services view opens its page in place of the list.
  const withPanel = selected !== null && shown !== null && frame !== null && place.view === "map";

  const viewLabel = place.view === "storage" ? "Overview" : (VIEWS.find((v) => v.id === place.view)?.label ?? place.view);
  const hostsBadge = shown
    ? hostIds.length === 0 && project !== null
      ? `${project} names no host`
      : `${hostIds.length} ${hostIds.length === 1 ? "host" : "hosts"}${project ? ` of ${project}` : ""}${missing ? `, ${missing} not covered` : ", all covered"}`
    : undefined;
  const bandNode = viewFrame ? (
    <Band
      frame={viewFrame}
      answers={band.answer}
      answersOf={band.of}
      problem={band.problem}
      end={end}
      shown={shown ? { at: shown.at, k: shown.k } : null}
      loading={loading}
      interval={changed}
      hosts={shown ? hostIds.length : null}
    />
  ) : null;

  return (
    <div className={`app-shell${railExpanded ? " is-expanded" : ""}`}>
      <a className="skip" href="#main">
        Skip to the view
      </a>
      <AppRail view={place.view} project={project} expanded={railExpanded} onToggle={onToggleRail} />
      <div className="app-main">
        <TopBar
          view={place.view as Exclude<typeof place.view, "board">}
          viewLabel={viewLabel}
          time={time}
          frame={frame}
          showBand={showBand}
          onToggleBand={() => setShowBand((b) => !b)}
          search={<Search frame={shown?.frame ?? null} graph={shown?.graph.graph ?? null} problem={problem} producers={hosts} onChoose={choose} />}
        />
        <SubNav
          view={place.view as Exclude<typeof place.view, "board">}
          scope={scope}
          said={{ version: frame?.projectVersion ?? null, projects: shown?.graph.projects ?? null }}
          hostsBadge={hostsBadge}
        />
        {showBand && place.view !== "storage" && <div className="band-drawer">{bandNode}</div>}
        <ChartGroup onZoom={onZoom}>
          <main id="main" tabIndex={-1} className={`view view-${place.view}${withPanel ? " with-panel" : ""}`} aria-busy={loading} aria-label={viewLabel}>
            <div className="view-body">
              {problem && (
                <p className="problem" role="alert">
                  {problem}
                </p>
              )}
              {/* With no project kept, the page opens on the map of everything, which says how to make one. */}
              {place.view === "map" && nothingKept() && (
                <p className="note" role="status">
                  <strong>No project is kept yet.</strong> Make one through the API: <code>PUT /v1/projects/NAME</code> with its document. Everything the server holds is in Explore.
                </p>
              )}
              {nothingYet && (
                <p className="note" role="status">
                  No agent has sent a scan yet: the hosts, the map and the ports fill in once one has.
                </p>
              )}
              {nothingYet && <Roster />}
              {held && (
                <p className="quiet held" data-testid="snapshot-held">
                  {held}
                </p>
              )}
              <ViewHeld.Provider value={setViewHeld}>
                <RereadRegistry.Provider value={rereadRegistry}>
                  {viewFrame && shown && kept && (
                    <View
                      place={place}
                      scope={viewFrame.scope}
                      frame={viewFrame}
                      shown={shown}
                      kept={kept}
                      open={open}
                      hosts={{ answers: band.answer, of: band.of, problem: band.problem }}
                      onChanged={setChanged}
                      close={close}
                      bandNode={bandNode}
                    />
                  )}
                </RereadRegistry.Provider>
              </ViewHeld.Provider>
            </div>
            {withPanel && <ServicePanel key={keyId(selected)} workload={selected} outside={shown.graph.outside?.find((o) => keyId(o.workload) === keyId(selected))} scope={frame.scope} frame={shown.frame} lookbackS={lookbackS} producers={hosts} onSelect={(k) => open(k)} onClose={close} />}
          </main>
        </ChartGroup>
        {/* Asked once the view has its first answer, so that the view's own questions come first. */}
        {frame && shown && <PageFoot />}
      </div>
    </div>
  );
}

/** Before any agent has sent a scan: the agents the server has enrolled. */
function Roster() {
  const roster = useAnswer((signal) => get<ProducersAnswer>("/v1/producers", {}, signal), "roster");
  return roster.answer ? <AgentsView producers={roster.answer.producers} frame={null} /> : null;
}

interface ViewProps {
  place: Place;
  /** The scope shared by all views in this frame. */
  scope: Scope;
  frame: ExploreFrame;
  shown: Snapshot;
  /** The frame `shown` is of, and the held words while it is not `frame`. */
  kept: Kept;
  open: (key: WorkloadKey) => void;
  /** The hosts' own charts over the range: the band's answers, shared with Hosts' strip. */
  hosts: { answers: HostMetricsAnswer[] | null; of: ExploreFrame | null; problem: string | null };
  onChanged: (interval: { from: bigint; to: bigint } | null) => void;
  close: () => void;
  bandNode: React.ReactNode;
}

// The map answer includes the project's parts and outside workloads, or the project versions
// under Everything else. Logs and Traces also receive the selected part.
function View({ place, scope, frame, shown, kept, open, hosts, onChanged, close, bandNode }: ViewProps) {
  const producers = shown.producers.producers;
  const [mapAppOnly, setMapAppOnly] = useState(true);
  switch (place.view) {
    case "map":
      return (
        <section className="map" aria-label="Service Map">
          <div className="options map-toolbar">
            {scope === "everything" && (
              <button
                type="button"
                className="tb-btn"
                aria-pressed={mapAppOnly}
                title="Hide OS systemd units, kube-system, and external IP noise"
                onClick={() => setMapAppOnly((v) => !v)}
              >
                {mapAppOnly ? "App services only" : "Showing OS & external"}
              </button>
            )}
            <div className="subnav-pills" role="group" aria-label="Connection lookback">
              {[
                { s: 60, label: "1m" },
                { s: 300, label: "5m" },
                { s: 900, label: "15m" },
              ].map((opt) => (
                <button
                  key={opt.s}
                  type="button"
                  className={`subnav-pill map-pill-btn${place.lookbackS === opt.s ? " is-active" : ""}`}
                  aria-pressed={place.lookbackS === opt.s}
                  onClick={() => setMapOptions(opt.s, place.nodeAgents)}
                >
                  {opt.label}
                </button>
              ))}
            </div>
            <label className="map-opt-check">
              <input type="checkbox" checked={place.nodeAgents} onChange={(e) => setMapOptions(place.lookbackS, e.target.checked)} />
              Agent edges
            </label>
            <span className="map-opt-hint">Click any service to inspect connections &amp; metrics</span>
          </div>
          <div className="map-body">
            <MapView scope={scope} mapAnswer={shown.graph} graph={shown.graph.graph} lookbackS={place.lookbackS} producers={producers} showNodeAgent={place.nodeAgents} appOnly={mapAppOnly} selected={place.selected} onSelect={open} />
          </div>
        </section>
      );
    case "services":
      if (place.selected) return <Service key={`${keyId(place.selected)} ${scopeKey(scope)} ${registryKey(frame)}`} scope={scope} workload={place.selected} frame={frame} kept={kept} graph={shown.graph.graph} producers={producers} lookbackS={place.lookbackS} onSelect={(k) => open(k)} onClose={close} />;
      return <Services scope={scope} mapAnswer={shown.graph} onChanged={onChanged} frame={frame} kept={kept} graph={shown.graph.graph} producers={producers} selected={place.selected} onOpen={open} />;
    case "logs":
      return <Logs scope={scope} part={place.part} frame={frame} filters={place.filters} preset={place.preset} open={place.open} />;
    case "traces":
      return <Traces scope={scope} part={place.part} frame={frame} order={place.order} open={place.open} />;
    case "platform":
      return <Platform scope={scope} frame={frame} />;
    case "ports":
      return <Ports scope={scope} frame={kept.at} producers={producers} />;
    case "hosts":
      return <Hosts scope={scope} frame={kept.at} graph={shown.graph.graph} producers={producers} hosts={hosts.answers} hostsOf={hosts.of} problem={hosts.problem} />;
    case "storage":
      return <Storage frame={frame} producers={producers} bandNode={bandNode} />;
    default:
      return null;
  }
}
