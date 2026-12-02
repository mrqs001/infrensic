import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Locator, type Page } from "@playwright/test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { held } from "./boards";
import { ALPHA, BETA, DB, END, FRONT, HOUR, MINUTE, SECOND, Status, WEB, graph, open, selection, serve, world, type Answerer } from "./mock";

// Explore's Services: under a project P its workload parts, each with its state at V
// and why, then "Outside P", the workloads at their edges' other ends, each opening in
// Everything; a project of source parts lists its parts with their sources; Everything else lists
// the workloads no project claims, then the sources no project claims, paged. "What changed",
// above the list, compares the range's start with V on demand, with the scope, and is dropped
// when the range, V, K, scope or version moves. The list's header stays put and its rows scroll
// in the rest of the view, which the view fills at 1280×800 and at 390×844.
test.use({ timezoneId: "UTC" });

const F = END - HOUR;
const V = END - MINUTE;
const HELD = `from=${F}&to=${END}&v=${V}&k=4242`;
const search = (page: Page) => new URL(page.url()).search;
const params = (page: Page) => new URL(page.url()).searchParams;
const services = (page: Page) => page.getByRole("region", { name: "Services at V" });
const parts = (page: Page) => services(page).locator("table.svc-main tbody tr");
const outside = (page: Page) => services(page).getByRole("region", { name: /^Outside/ });
const cells = (rows: Locator) => rows.evaluateAll((trs) => trs.map((tr) => [...tr.querySelectorAll("td, th")].map((c) => (c.textContent ?? "").replace(/\s+/g, " ").trim())));

// ---- The world: orchard at version 4, its parts in every state; the stand-in's source parts;
// what no project claims, its sources a hundred and fifty. ----

const VERSION = 4n;
const BACKEND = { authority: `host:${ALPHA}`, kind: "Unit", namespace: "-", name: "backend.service" };
const WORKER = { authority: `host:${BETA}`, kind: "Unit", namespace: "-", name: "worker.service" };
const CRON = { authority: "cluster:lab", kind: "K8s", namespace: "orchard", name: "cron" };
const REDIS = { authority: `host:${BETA}`, kind: "Unit", namespace: "-", name: "redis.service" };
const JOURNALD = { authority: "cluster:lab", kind: "Unit", namespace: "-", name: "systemd-journald.service" };
const TIMESYNC = { authority: "cluster:lab", kind: "Unit", namespace: "-", name: "systemd-timesyncd-with-a-long-name-for-the-column.service" };

const ORCHARD = {
  schema: "infrensic.project/1",
  name: "orchard",
  title: "Orchard",
  parts: [
    { id: "backend", workload: BACKEND },
    { id: "frontend", title: "The shop's front", workload: FRONT },
    { id: "worker", workload: WORKER },
    { id: "cron", workload: CRON },
    { id: "web", source: { "service.name": "orchard-web" } },
    { id: "notes", title: "Notes" },
  ],
  landing: "overview",
};
const STANDIN = {
  schema: "infrensic.project/1",
  name: "standin",
  title: "Stand-in",
  parts: [
    { id: "web", source: { "service.name": "standin-web" } },
    { id: "store", source: { "service.name": "standin-store" } },
    { id: "landing", title: "Landing" },
  ],
  landing: "overview",
};

const GONE_WHY = `no member at V, and each host it may run on was covered then: ${BETA}`;
const CRON_WHY = `host ${BETA} was not covered at V: no scan since 12:40`;
/** The same words as the view says them: each host by its name. */
const byName = (text: string) => text.replaceAll(BETA, "beta");
const MAYBE_WHY = "none of its 1 members was seen both before and after V: each may have begun or ended around it";

const member = (producer: string, pid: number, presence = "Present") => ({ producer, process: { boot_id: "b", pid, start_ticks: 1 }, presence, container: null, pod: null, certainty: "Exact", basis: "test" });
const edge = (client: unknown, server: unknown, connections: number, possible = 0) => ({ client: { Workload: client }, client_container: null, server: { Workload: server }, server_container: null, connections, possible, class: "Ordinary", basis: "Accepted", direction_known: true });
const view = (producer: string, coverage: unknown = "Yes") => ({ producer, coverage, capabilities: [{ name: "connections", state: "ok", reason: null }], pending: 0, lost: 0 });
const source = (service: string, id: number | string, rows = 10, signals = ["logs", "traces"]) => ({ source_id: String(id), service, sender: "orchard-token", sender_id: "00000000000000000000000000000005", resource: { "service.name": service }, log_path: null, signals, first_ns: F, last_ns: V, rows });

/** orchard's map at V, as `/v1/graph?project=orchard` answers it: its part workloads, their edges, the states and the outside ends. */
function orchardMap(url: URL, version = VERSION) {
  const q = url.searchParams;
  return {
    at: BigInt(q.get("at")!),
    k: BigInt(q.get("k")!),
    records: 12,
    took_ms: 1,
    graph: {
      workloads: [
        { key: BACKEND, certainty: "Exact", basis: "test", members: [member(ALPHA, 10), member(ALPHA, 11)] },
        { key: FRONT, certainty: "Exact", basis: "test", members: [member(ALPHA, 12, "Maybe")] },
      ],
      edges: [edge(FRONT, BACKEND, 3), edge(BACKEND, DB, 2, 1), edge(BACKEND, REDIS, 1)],
      producers: [view(ALPHA)],
    },
    parts: [
      { id: "backend", is: "workload", state: "running", why: null, edges: null },
      { id: "frontend", is: "workload", state: "maybe running", why: MAYBE_WHY, edges: null },
      { id: "worker", is: "workload", state: "gone", why: GONE_WHY, edges: null },
      { id: "cron", is: "workload", state: "not covered", why: CRON_WHY, edges: "not seen" },
      { id: "web", is: "source", state: null, why: null, edges: null },
      { id: "notes", is: "none", state: null, why: null, edges: null },
    ],
    outside: [
      { workload: DB, present: true, in_everything: [DB] },
      { workload: REDIS, present: false, in_everything: [REDIS] },
    ],
    project: { name: "orchard", version },
  };
}

const projects = [{ name: "orchard", version: 4 }, { name: "lab-stack", version: 2 }];
const moment = (senders = 1) => `${"1".padStart(32, "0")}.${senders.toString(16).padStart(32, "0")}`;
const unclaimed = { projects, moment: moment() };

/** What no project claims at V: two of the lab's idle units, one tied to backend, by their cluster. */
function unclaimedMap(url: URL) {
  const q = url.searchParams;
  return {
    at: BigInt(q.get("at")!),
    k: BigInt(q.get("k")!),
    records: 12,
    took_ms: 1,
    graph: {
      workloads: [
        { key: JOURNALD, certainty: "Exact", basis: "test", members: [member(ALPHA, 1), member(BETA, 2)] },
        { key: TIMESYNC, certainty: "Exact", basis: "test", members: [member(BETA, 3)] },
      ],
      edges: [edge(JOURNALD, BACKEND, 4)],
      producers: [view(ALPHA), view(BETA)],
    },
    outside: [{ workload: BACKEND, present: true, in_everything: [BACKEND] }],
    ...unclaimed,
  };
}

const UNCLAIMED = 150;
const unclaimedSource = (i: number) => source(`unclaimed-${String(i).padStart(3, "0")}`, i, i, ["logs"]);

interface Given {
  /** The project version orchard's clock says. */
  version?: bigint;
  /** A continuation of the sources no project claims is refused this many times as "a project changed". */
  changedOnce?: { left: number };
  /** Answers given before the world's. */
  also?: Answerer;
  /** Everything's clock, for a following page. */
  newest?: () => { at: bigint; k: bigint };
}

/** The world of this spec: mock.ts's small world, with orchard, the stand-in and what no project claims. */
function services$(given: Given = {}) {
  const version = given.version ?? VERSION;
  return world(given.newest, async (url, request) => {
    const own = given.also ? await given.also(url, request) : undefined;
    if (own !== undefined) return own;
    const q = url.searchParams;
    const project = q.get("project");
    const k = BigInt(q.get("k") ?? "4242");
    if (url.pathname === "/v1/now" && project !== null) return { k: 4242n, v: END, basis: "hosts", settle_ns: 10n * SECOND, hosts_last_scan_ns: END, project: { name: project, version: project === "orchard" ? version : 2n } };
    if (url.pathname === "/v1/projects") return { projects: [ORCHARD, STANDIN].map((p) => ({ name: p.name, title: p.title, version: p.name === "orchard" ? version : 2n, author: "test", note: "", at_ns: F, parts: p.parts.length, landing: "overview" })), next: null };
    if (url.pathname === "/v1/projects/orchard") return ORCHARD;
    if (url.pathname === "/v1/projects/standin") return STANDIN;
    if (url.pathname === "/v1/graph" && project === "orchard") return orchardMap(url, BigInt(q.get("project_version") ?? String(version)));
    if (url.pathname === "/v1/graph" && project === "standin") return { at: BigInt(q.get("at")!), k, records: 0, took_ms: 1, graph: { workloads: [], edges: [], producers: [] }, parts: STANDIN.parts.map((p) => ({ id: p.id, is: "source" in p ? "source" : "none", state: null, why: null, edges: null })), outside: [], project: { name: "standin", version: 2n } };
    if (url.pathname === "/v1/graph" && q.get("unclaimed") === "yes") return unclaimedMap(url);
    if (url.pathname === "/v1/producers" && project === "standin") return { at: null, k, producers: [], project: { name: "standin", version: 2n } };
    if (url.pathname === "/v1/app/sources" && project === "orchard") {
      return {
        k,
        from: F,
        to: END,
        examined_rows: 40,
        sources: [
          { source: source("orchard-api", 1, 120, ["metrics", "logs", "traces"]), part: "backend", in_project: true, why: "tied to backend.service", tie: { Tied: { workload: BACKEND, rule: "scrape-address" } } },
          { source: source("orchard-web", 2, 30), part: "web", in_project: true, why: "its service.name is orchard-web" },
          { source: source("jobs", 3, 5, ["logs"]), part: null, in_project: true, why: "sent with orchard's token, and no part claims it" },
        ],
        project: { name: "orchard", version: BigInt(q.get("project_version") ?? String(version)) },
      };
    }
    if (url.pathname === "/v1/app/sources" && project === "standin") {
      return {
        k,
        from: F,
        to: END,
        examined_rows: 40,
        sources: [
          { source: source("standin-web", 11, 900, ["logs", "traces"]), part: "web", in_project: true, why: "its service.name is standin-web" },
          { source: { ...source("standin-web", 12, 100, ["logs"]), sender: "standin-edge" }, part: "web", in_project: true, why: "its service.name is standin-web" },
          { source: source("standin-cron", 13, 7, ["logs"]), part: null, in_project: true, why: "sent with standin's token, and no part claims it" },
        ],
        project: { name: "standin", version: 2n },
      };
    }
    if (url.pathname === "/v1/app/sources" && q.get("unclaimed") === "yes") {
      const after = q.get("after");
      const limit = Number(q.get("limit") ?? "100");
      if (after !== null && given.changedOnce && given.changedOnce.left > 0) {
        given.changedOnce.left--;
        return new Status(400, "a project changed since the first page: ask again from the start");
      }
      const start = after === null ? 1 : Number(after.slice(1)) + 1;
      const page = Array.from({ length: Math.min(limit, UNCLAIMED - start + 1) }, (_, i) => ({ source: unclaimedSource(start + i), tie: { Untied: { why: "the attributes name no container, pod or address" } } }));
      const last = start + page.length - 1;
      return { k, from: BigInt(q.get("from")!), to: BigInt(q.get("to")!), examined_rows: 9000, tied_at_window_ends: false, ...unclaimed, total: UNCLAIMED, sources: page, next: last < UNCLAIMED ? `c${last}` : null };
    }
    if (url.pathname === "/v1/diff/at") return diff(url);
    return undefined;
  });
}

/** What changed: under orchard, frontend started and a port changed hands with db.service, outside it; beta fell silent. */
function diff(url: URL) {
  const q = url.searchParams;
  const project = q.get("project");
  const socket = { producer: ALPHA, id: "l9", netns: 1, bind: { ip: "0.0.0.0", port: 7001 }, presence: "Present", holders: [{ process: { pid: 10 }, workload: BACKEND }], holders_complete: true, socket_unit: null };
  return {
    from: BigInt(q.get("from")!),
    to: BigInt(q.get("to")!),
    k: BigInt(q.get("k")!),
    lookback_s: 300,
    no_data: false,
    hosts: [
      { producer: ALPHA, from: "Yes", to: "Yes", changes: "known" },
      { producer: BETA, from: "Yes", to: { No: "no scan since 12:40" }, changes: "unknown" },
    ],
    workloads: {
      from: 3,
      to: 3,
      appeared: [{ workload: project === "orchard" ? FRONT : WEB, hosts: [ALPHA] }],
      gone: [],
      unknown: [{ workload: WORKER, seen_at: "from", hosts: [BETA] }],
    },
    sockets: { opened: [], closed: [], changed_hands: project === "orchard" ? [{ socket, holders_before: [{ process: { pid: 20 }, workload: DB }], holders_after: socket.holders, outside: [DB] }] : [], holders_unknown: [], unknown: [] },
    peers: [],
    says: [],
    ...(project ? { project: { name: project, version: BigInt(q.get("project_version")!) } } : {}),
  };
}

// ---- Each scope's rows. ----

test.describe("under a project", () => {
  test("orchard's workload parts, each with its part ID, its state at V and why, then Outside orchard as a section of its own", async ({ page, context }) => {
    const { world: w, api } = services$();
    await serve(context, api);
    await page.setViewportSize({ width: 1280, height: 800 });
    await open(page, `?view=services&project=orchard&pv=4&${HELD}`);
    await expect(parts(page)).toHaveCount(4);
    const rows = await cells(parts(page));
    // Part, workload, state with why, kind, hosts, members, connections, telemetry.
    expect(rows.map((r) => r.slice(0, 3))).toEqual([
      ["backend", "backend.service", "running"],
      ["frontend", "front.service", `maybe running ${MAYBE_WHY}`],
      ["worker", "worker.service", `gone ${byName(GONE_WHY)}`],
      ["cron", "orchard/cron", `not covered ${byName(CRON_WHY)}`],
    ]);
    // Each state wears its shape as well as its colour.
    expect(await parts(page).locator("svg.state-icon").evaluateAll((s) => s.map((e) => e.getAttribute("data-state")))).toEqual(["fine", "unknown", "failing", "unknown"]);
    const backend = parts(page).filter({ hasText: "backend.service" });
    await expect(backend.locator("td.on")).toHaveText("alpha");
    await expect(backend.locator("td.members")).toHaveText("2");
    // Its connections: 3 from frontend, 2 to db.service and 1 to redis.service, with 1 more possibly open.
    await expect(backend.locator("td.connections")).toHaveText("6 + 1 possible");
    await expect(backend.locator("td.telemetry")).toHaveText("logs, metrics, traces");
    // A part whose hosts could not see connections says so, never 0.
    await expect(parts(page).filter({ hasText: "orchard/cron" }).locator("td.connections")).toHaveText("not seen");
    await expect(parts(page).filter({ hasText: "worker.service" }).locator("td.members")).toHaveText("none at V");
    // A source part and a part with neither are said under the list, not drawn as workloads.
    await expect(services(page).getByTestId("other-parts")).toContainText("web is a source part: its telemetry is in Logs and Traces");
    await expect(services(page).getByTestId("other-parts")).toContainText("notes names neither a workload nor a source");
    // Outside orchard: a section of its own, with what each connects to.
    const out = outside(page);
    await expect(out.getByRole("heading")).toHaveText("Outside orchard");
    expect(await cells(out.locator("tbody tr"))).toEqual([
      ["db.service", "running at V", "systemd unit", "beta", "backend", "2 + 1 possible"],
      ["redis.service", "no member at V", "systemd unit", "beta", "backend", "1"],
    ]);
    // Every question of the view is orchard's at version 4.
    for (const path of ["/v1/app/sources", "/v1/projects/orchard"]) await expect.poll(() => w.asked.some((u) => u.pathname === path)).toBe(true);
    const sources = w.asked.filter((u) => u.pathname === "/v1/app/sources");
    for (const u of sources) expect([u.searchParams.get("project"), u.searchParams.get("project_version"), u.searchParams.get("k")]).toEqual(["orchard", "4", "4242"]);
    expect(w.asked.filter((u) => u.pathname === "/v1/projects/orchard").map((u) => u.searchParams.get("version"))).toEqual(["4"]);
    await page.screenshot({ path: test.info().outputPath("services-orchard.png") });
  });

  test("an outside cluster workload links separately to its two destination hosts in Everything", async ({ page, context }) => {
    const pod = { ...CRON, name: "queue" };
    const keys = [ALPHA, BETA].map((p) => ({ ...pod, authority: `host:${p}` }));
    const { api } = services$({ also: (url) => {
      if (url.pathname !== "/v1/graph" || url.searchParams.get("project") !== "orchard" || url.searchParams.get("at") === "newest") return undefined;
      return { ...orchardMap(url), outside: [{ workload: pod, present: true, in_everything: keys }] };
    } });
    await serve(context, api);
    await open(page, `?view=services&project=orchard&pv=4&${HELD}`);
    const links = outside(page).getByRole("link");
    await expect(links).toHaveCount(2);
    for (const [i, workload] of keys.entries()) {
      const target = new URL((await links.nth(i).getAttribute("href"))!, page.url()).searchParams;
      expect([target.get("project"), target.get("pv"), target.get("sel"), target.get("k")]).toEqual([null, null, selection(workload), "4242"]);
    }
    await links.last().click();
    await expect.poll(() => params(page).get("sel")).toBe(selection(keys[1]));
  });

  test("a part opens its page in the project; an outside workload opens in Everything, a new entry, and Back returns to the project's list", async ({ page, context }) => {
    await serve(context, services$().api);
    await open(page, `?view=services&project=orchard&pv=4&${HELD}`);
    await expect(parts(page)).toHaveCount(4);
    await parts(page).getByRole("button", { name: "worker" }).click();
    await expect.poll(() => params(page).get("sel")).toBe(selection(WORKER as typeof WEB));
    expect(params(page).get("project")).toBe("orchard");
    await open(page, `?view=services&project=orchard&pv=4&${HELD}`);
    await expect(parts(page)).toHaveCount(4);
    const db = outside(page).getByRole("link", { name: "db.service" });
    await expect(db).toHaveAttribute("href", `?view=services&${HELD}&sel=${encodeURIComponent(selection(DB))}`);
    await db.click();
    await expect.poll(() => search(page)).toBe(`?view=services&${HELD}&sel=${encodeURIComponent(selection(DB))}`);
    await expect(page.getByTestId("scope-words")).toHaveText("Everything");
    await page.goBack();
    await expect(page.getByTestId("scope-words")).toHaveText("orchard, version 4");
    await expect(parts(page)).toHaveCount(4);
    expect(params(page).get("sel")).toBeNull();
  });

  test("a project of source parts lists its parts with their sources, and says its telemetry is in Logs and Traces", async ({ page, context }) => {
    await serve(context, services$().api);
    await page.setViewportSize({ width: 1280, height: 800 });
    await open(page, `?view=services&project=standin&pv=2&${HELD}`);
    await expect(services(page).getByTestId("source-only")).toHaveText("standin's parts are sources, not workloads: their telemetry is in Logs and Traces.");
    await expect(services(page).getByTestId("source-only").getByRole("link", { name: "Logs" })).toHaveAttribute("href", `?view=logs&project=standin&pv=2&${HELD}`);
    const table = services(page).locator("table.svc-sources");
    expect(await cells(table.locator("tbody tr"))).toEqual([
      ["web", "service.name = standin-web", "standin-web from orchard-token, standin-web from standin-edge", "2", "logs, traces", "1,000"],
      ["store", "service.name = standin-store", "none sent in the range", "0", "", ""],
      ["landing", "neither a workload nor a source", "", "", "", ""],
      ["no part", "sent with standin's token", "standin-cron from orchard-token", "1", "logs", "7"],
    ]);
    // No workload table: it would be empty, and an empty table is not a list of nothing.
    await expect(parts(page)).toHaveCount(0);
    await page.screenshot({ path: test.info().outputPath("services-standin.png") });
  });

  test("an answer of the version before an edit is not drawn under the new one: its words are", async ({ page, context }) => {
    // The project's sources answer at version 3 whatever is asked.
    const { api } = services$({ also: (url) => (url.pathname === "/v1/app/sources" && url.searchParams.get("project") === "orchard" ? { k: 4242n, from: F, to: END, examined_rows: 1, sources: [{ source: source("old-api", 9), part: "backend", in_project: true, why: "x" }], project: { name: "orchard", version: 3n } } : undefined) });
    await serve(context, api);
    await open(page, `?view=services&project=orchard&pv=4&${HELD}`);
    await expect(parts(page)).toHaveCount(4);
    await expect(services(page).getByText("The parts' telemetry: This answer is of version 3, not the 4 shown: reading it again")).toBeVisible();
    await expect(parts(page).filter({ hasText: "backend.service" }).locator("td.telemetry")).toHaveText("not known");
    await expect(services(page)).not.toContainText("old-api");
  });
});

test("another project chosen: none of orchard's sources is shown, or judged, under standin while standin's are read", async ({ page, context }) => {
  let release!: () => void;
  const held = new Promise<void>((r) => (release = r));
  let holding = false;
  const { api } = services$({
    also: async (url) => {
      if (holding && url.pathname === "/v1/app/sources" && url.searchParams.get("project") === "standin") await held;
      return undefined;
    },
  });
  await serve(context, api);
  await open(page, `?view=services&project=orchard&pv=4&${HELD}`);
  await expect(parts(page).filter({ hasText: "backend.service" }).locator("td.telemetry")).toHaveText("logs, metrics, traces");
  holding = true;
  await page.getByTestId("scope").click();
  await page.getByRole("navigation", { name: "Scope" }).getByRole("link", { name: "standin" }).click();
  await expect(services(page).getByTestId("source-only")).toBeVisible();
  const table = services(page).locator("table.svc-sources");
  await expect(table.locator("tbody tr").first()).toContainText("reading");
  await expect(services(page)).not.toContainText("orchard-web");
  await expect(services(page)).not.toContainText("This answer is of orchard");
  await expect(services(page).locator(".svc-rows")).toHaveAttribute("aria-busy", "true");
  release();
  await expect(table.locator("tbody tr").first()).toContainText("standin-web from orchard-token");
  await expect(services(page).locator(".svc-rows")).not.toHaveAttribute("aria-busy", "true");
});

test.describe("under Everything", () => {
  test("every workload at V, with its state, hosts, processes, connections and telemetry, and no Outside section", async ({ page, context }) => {
    await serve(context, services$().api);
    await open(page, `?view=services&${HELD}`);
    await expect(parts(page)).toHaveCount(3);
    expect(await cells(parts(page))).toEqual([
      ["db.service", "running", "systemd unit", "beta", "1", "none", "none tied"],
      ["front.service", "running", "systemd unit", "alpha", "1", "3", "none tied"],
      ["web.service", "running", "systemd unit", "alpha", "1", "3", "logs, metrics, traces"],
    ]);
    await expect(outside(page)).toHaveCount(0);
  });

  test("a workload whose host was not watched at V is not covered, with why; one whose members may have run is maybe running", async ({ page, context }) => {
    const { api } = services$({
      also: (url) => {
        if (url.pathname !== "/v1/graph" || url.searchParams.get("project") || url.searchParams.get("unclaimed")) return undefined;
        const g = graph(BigInt(url.searchParams.get("at")!), 4242n);
        g.graph.workloads = [
          { key: WEB, certainty: "Exact", basis: "test", members: [member(ALPHA, 10, "Maybe")] },
          { key: DB, certainty: "Exact", basis: "test", members: [member(BETA, 20, "Maybe")] },
        ];
        (g.graph as { producers: unknown[] }).producers = [view(ALPHA), view(BETA, { No: "no scan since 12:40" })];
        return g;
      },
    });
    await serve(context, api);
    await open(page, `?view=services&${HELD}`);
    await expect(parts(page)).toHaveCount(2);
    expect((await cells(parts(page))).map((r) => r.slice(0, 2))).toEqual([
      ["db.service", "not covered beta was not watched at V: no scan since 12:40"],
      ["web.service", "maybe running its one member was not seen both before and after V"],
    ]);
  });
});

test.describe("under Everything else", () => {
  test("the workloads no project claims, named by cluster, then the sources no project claims, a hundred at a time, with Show more", async ({ page, context }) => {
    const { world: w, api } = services$();
    await serve(context, api);
    await page.setViewportSize({ width: 1280, height: 800 });
    await open(page, `?view=services&unclaimed=yes&${HELD}`);
    await expect(parts(page)).toHaveCount(2);
    expect((await cells(parts(page))).map((r) => r.slice(0, 4))).toEqual([
      ["systemd-journald.service", "running", "systemd unit", "alpha, beta"],
      [TIMESYNC.name, "running", "systemd unit", "beta"],
    ]);
    // Its claimed ends are a section of their own, opening in Everything.
    await expect(outside(page).getByRole("heading")).toHaveText("Outside: in a project");
    await expect(outside(page).getByRole("link", { name: "backend.service" })).toHaveAttribute("href", `?view=services&${HELD}&sel=${encodeURIComponent(selection(BACKEND as typeof WEB))}`);
    const list = services(page).getByRole("region", { name: "Sources no project claims" });
    await expect(list.locator("tbody tr")).toHaveCount(100);
    await expect(list.getByTestId("sources-count")).toHaveText("100 of 150 sources, at version 4 of orchard and version 2 of lab-stack");
    await page.screenshot({ path: test.info().outputPath("services-else.png") });
    await list.getByRole("button", { name: "Show more" }).click();
    await expect(list.locator("tbody tr")).toHaveCount(150);
    await expect(list.getByTestId("sources-count")).toHaveText("150 of 150 sources, at version 4 of orchard and version 2 of lab-stack");
    await expect(list.getByRole("button", { name: "Show more" })).toHaveCount(0);
    const asked = w.asked.filter((u) => u.pathname === "/v1/app/sources" && u.searchParams.get("unclaimed") === "yes");
    expect(asked.map((u) => u.searchParams.get("after"))).toEqual([null, "c100"]);
    for (const u of asked) expect([u.searchParams.get("from"), u.searchParams.get("to"), u.searchParams.get("k"), u.searchParams.get("project")]).toEqual([String(F), String(END), "4242", null]);
    // A source's rows and its last line are aligned figures.
    await expect(list.locator("tbody tr").first().locator("td.num").first()).toHaveText("1");
  });

  test("sources made at other projects' versions than the scope line says are said and not drawn; the same versions in another order are drawn", async ({ page, context }) => {
    let made = [{ name: "orchard", version: 3 }, { name: "lab-stack", version: 2 }];
    const plain = services$();
    const { api } = services$({
      also: async (url, request) => {
        if (url.pathname !== "/v1/app/sources" || url.searchParams.get("unclaimed") !== "yes") return undefined;
        return { ...((await plain.api(url, request)) as Record<string, unknown>), projects: made };
      },
    });
    await serve(context, api);
    await open(page, `?view=services&unclaimed=yes&${HELD}`);
    await expect(page.getByTestId("scope-words")).toHaveText("Everything else: no project claims these, at version 4 of orchard and version 2 of lab-stack");
    const list = services(page).getByRole("region", { name: "Sources no project claims" });
    await expect(list.locator(".problem")).toHaveText("The sources no project claims could not be read: This answer is of version 3 of orchard and version 2 of lab-stack, not of version 4 of orchard and version 2 of lab-stack shown: reading it again");
    await expect(list.locator("tbody tr")).toHaveCount(0);
    made = [{ name: "lab-stack", version: 2 }, { name: "orchard", version: 4 }];
    await page.goto("about:blank");
    await open(page, `?view=services&unclaimed=yes&${HELD}`);
    await expect(list.locator("tbody tr")).toHaveCount(100);
    await expect(list.locator(".problem")).toHaveCount(0);
  });

  test("telemetry joins only the unclaimed senders, using the cluster key on their ties", async ({ page, context }) => {
    const pod = (workload: typeof JOURNALD) => ({ ...workload, kind: "K8s", namespace: "ops" });
    const tie = (workload: typeof JOURNALD) => ({ Tied: { workload: pod(workload), rule: "pod-name" } });
    const claimed = { source: source("owned", 7, 1, ["logs"]), tie: tie(JOURNALD) };
    const loose = { source: { ...source("loose", 7, 1, ["traces"]), sender_id: BETA }, tie: tie(TIMESYNC) };
    const { world: w, api } = services$({ also: (url) => {
      if (url.pathname === "/v1/graph" && url.searchParams.has("unclaimed")) {
        const map = unclaimedMap(url);
        return { ...map, graph: { ...map.graph, workloads: map.graph.workloads.map((w) => ({ ...w, key: pod(w.key) })), edges: [edge(pod(JOURNALD), BACKEND, 4)] } };
      }
      if (url.pathname !== "/v1/app/sources") return undefined;
      const scoped = url.searchParams.get("unclaimed") === "yes";
      const answer = { k: 4242, from: F, to: END, tied_at_window_ends: false };
      return scoped ? { ...answer, ...unclaimed, examined_rows: 2, total: 1, next: null, sources: [loose] } : { ...answer, sources: [claimed, loose] };
    } });
    await serve(context, api);
    await open(page, `?view=services&unclaimed=yes&${HELD}`);
    await expect(parts(page).filter({ hasText: JOURNALD.name }).locator(".telemetry")).toHaveText("none tied");
    await expect(parts(page).filter({ hasText: TIMESYNC.name }).locator(".telemetry")).toHaveText("traces");
    expect(w.asked.filter((u) => u.pathname === "/v1/app/sources").map((u) => u.searchParams.get("unclaimed"))).toEqual(["yes"]);
  });

  test("a project changed between pages: the list starts again from the first page and says so, once", async ({ page, context }) => {
    const changed = { left: 1 };
    const { world: w, api } = services$({ changedOnce: changed });
    await serve(context, api);
    await open(page, `?view=services&unclaimed=yes&${HELD}`);
    const list = services(page).getByRole("region", { name: "Sources no project claims" });
    await expect(list.locator("tbody tr")).toHaveCount(100);
    await list.getByRole("button", { name: "Show more" }).click();
    await expect(list.getByRole("status")).toHaveText("A project changed since the first page: the list was read again from the start.");
    await expect(list.locator("tbody tr")).toHaveCount(100);
    // Asked again from the start, once, and the next page then follows.
    await list.getByRole("button", { name: "Show more" }).click();
    await expect(list.locator("tbody tr")).toHaveCount(150);
    await expect(list.getByRole("status")).toHaveCount(0);
    const asked = w.asked.filter((u) => u.pathname === "/v1/app/sources" && u.searchParams.get("unclaimed") === "yes").map((u) => u.searchParams.get("after"));
    expect(asked).toEqual([null, "c100", null, "c100"]);
  });

  test("a token change on page three clears both obsolete pages while page one is read again", async ({ page, context }) => {
    const gate = held();
    let changed = false;
    const { api } = services$({ also: async (url) => {
      if (url.pathname === "/v1/graph" && url.searchParams.has("unclaimed")) return { ...unclaimedMap(url), moment: moment(changed ? 2 : 1) };
      if (url.pathname !== "/v1/app/sources") return undefined;
      const after = url.searchParams.get("after");
      if (after === "third") {
        changed = true;
        return new Status(400, "a token changed since the first page: ask again from the start");
      }
      if (changed) await gate.until;
      const name = changed ? "still unclaimed" : after ? "formerly loose B" : "formerly loose A";
      return { k: 4242, from: F, to: END, projects, moment: moment(changed ? 2 : 1), tied_at_window_ends: false, examined_rows: 3, total: changed ? 1 : 3,
        sources: [{ source: source(name, after ? 2 : 1), tie: { Untied: { why: "no workload" } } }], next: changed ? null : after ? "third" : "second" };
    } });
    await serve(context, api);
    await open(page, `?view=services&unclaimed=yes&${HELD}`);
    const list = page.getByRole("region", { name: "Sources no project claims" });
    await list.getByText("Show more").click();
    await expect(list.locator("tbody tr")).toHaveCount(2);
    await list.getByText("Show more").click();
    await expect(list).not.toContainText("formerly loose");
    gate.letGo();
    await expect(list).toContainText("still unclaimed");
    await expect(list.getByRole("status")).toContainText("A token changed since the first page");
  });

  test("on a following page the sources' pages are kept by what they ask: Show more survives a refresh, and the first page read again keeps its rows on screen", async ({ page, context }) => {
    let tick = 0;
    let holding = false;
    const held: (() => void)[] = [];
    const { world: w, api } = services$({
      newest: () => ({ at: END + BigInt(tick) * 30n * SECOND, k: 4242n + BigInt(tick) }),
      also: async (url) => {
        if (holding && url.pathname === "/v1/app/sources" && url.searchParams.get("unclaimed") === "yes") await new Promise<void>((r) => held.push(r));
        return undefined;
      },
    });
    await serve(context, api);
    await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
    await page.clock.pauseAt(new Date("2027-01-15T09:00:01Z"));
    await open(page, `?view=services&unclaimed=yes&range=1h`);
    const list = services(page).getByRole("region", { name: "Sources no project claims" });
    const afters = () => w.asked.filter((u) => u.pathname === "/v1/app/sources" && u.searchParams.get("unclaimed") === "yes").map((u) => u.searchParams.get("after"));
    await expect(list.locator("tbody tr")).toHaveCount(100);
    // The first page alone is read again at a refresh, and its rows stay while it is.
    holding = true;
    tick = 1;
    await page.clock.runFor(30_000);
    await expect.poll(() => held.length).toBe(1);
    await expect(list.locator("tbody tr")).toHaveCount(100);
    await expect(list).not.toContainText("Reading the sources no project claims");
    holding = false;
    held.splice(0).forEach((r) => r());
    await expect.poll(() => afters()).toEqual([null, null]);
    expect(w.asked.filter((u) => u.pathname === "/v1/app/sources" && u.searchParams.get("unclaimed") === "yes").at(-1)!.searchParams.get("k")).toBe("4243");
    // Paged on: a refresh does not read the list again, and the 150 rows stay, of the question they were read by.
    await list.getByRole("button", { name: "Show more" }).click();
    await expect(list.locator("tbody tr")).toHaveCount(150);
    tick = 2;
    await page.clock.runFor(30_000);
    await expect(page.getByTestId("shown-k")).toHaveText("K 4,244");
    await page.clock.runFor(1_000);
    await expect(list.locator("tbody tr")).toHaveCount(150);
    await expect(list.getByTestId("sources-held")).toContainText("as known by K 4,243");
    await expect(page.getByTestId("snapshot-held")).toContainText("K 4,243");
    expect(afters()).toEqual([null, null, "c100"]);
    const more = w.asked.filter((u) => u.searchParams.get("after") === "c100")[0];
    expect(more.searchParams.get("k")).toBe("4243");
  });

  test("what changed asks with no scope there, and says it is shown for everything", async ({ page, context }) => {
    const { world: w, api } = services$();
    await serve(context, api);
    await open(page, `?view=services&unclaimed=yes&${HELD}`);
    await expect(services(page).getByTestId("changed-scope")).toHaveText("What changed is shown for everything: a change is not claimed by a project");
    await services(page).getByRole("button", { name: "Compare the range's start with V" }).click();
    await expect(page.getByTestId("changed").locator(".diff-items li", { hasText: "web.service started" })).toHaveCount(1);
    const asked = w.asked.filter((u) => u.pathname === "/v1/diff/at");
    expect(asked.map((u) => [u.searchParams.get("unclaimed"), u.searchParams.get("project")])).toEqual([[null, null]]);
  });
});

// ---- What is drawn says the frame it is of. ----

/** clock() of the page, in UTC as this spec runs. */
const utc = (ns: bigint) => new Date(Number(ns / 1_000_000n)).toISOString().slice(11, 19);
const heldWords = (v: bigint, k: string) => `Of V ${utc(v)}, K ${k}: an earlier answer, kept until the page's is read.`;

test.describe("a kept map, while the next is read", () => {
  /** The map at any V but `V` waits while `holding`. */
  const slowMap = () => {
    const gate = { holding: false, held: [] as (() => void)[] };
    const also: Answerer = async (url) => {
      if (gate.holding && url.pathname === "/v1/graph" && url.searchParams.get("at") !== String(V)) await new Promise<void>((r) => gate.held.push(r));
      return undefined;
    };
    const release = () => {
      gate.holding = false;
      gate.held.splice(0).forEach((r) => r());
    };
    return { gate, also, release };
  };

  test("a held list moved by ] says the V it is of, with the held words, until the new V's map is read", async ({ page, context }) => {
    const slow = slowMap();
    await serve(context, services$({ also: slow.also }).api);
    await open(page, `?view=services&project=orchard&pv=4&${HELD}`);
    await expect(parts(page)).toHaveCount(4);
    await expect(services(page).locator(".svc-at")).toHaveText(`at V, ${utc(V)}`);
    await expect(page.getByTestId("snapshot-held")).toHaveCount(0);
    slow.gate.holding = true;
    await page.keyboard.press("]");
    await expect.poll(() => params(page).get("v")).not.toBe(String(V));
    await expect.poll(() => slow.gate.held.length).toBeGreaterThan(0);
    // The rows are V's, and say so: never the new V's name over them.
    await expect(parts(page)).toHaveCount(4);
    await expect(services(page).locator(".svc-at")).toHaveText(`at V, ${utc(V)}`);
    await expect(page.getByTestId("snapshot-held")).toHaveText(heldWords(V, "4,242"));
    slow.release();
    const moved = BigInt(params(page).get("v")!);
    await expect(services(page).locator(".svc-at")).toHaveText(`at V, ${utc(moved)}`);
    await expect(page.getByTestId("snapshot-held")).toHaveCount(0);
  });

  test("a service's page, Hosts and Ports say the same of the map they draw", async ({ page, context }) => {
    const slow = slowMap();
    await serve(context, services$({ also: slow.also }).api);
    for (const view of [`services&sel=${encodeURIComponent(selection(WEB))}`, "hosts", "ports", "map"]) {
      await open(page, `?view=${view}&${HELD}`);
      await expect(page.locator("main")).toHaveAttribute("aria-busy", "false");
      slow.gate.holding = true;
      await page.keyboard.press("]");
      await expect.poll(() => slow.gate.held.length, view).toBeGreaterThan(0);
      await expect(page.getByTestId("snapshot-held"), view).toHaveText(heldWords(V, "4,242"));
      if (view.startsWith("services")) await expect(page.locator(".workload-head")).toContainText(`its members chosen at V, ${utc(V)}`);
      slow.release();
      await expect(page.getByTestId("snapshot-held"), view).toHaveCount(0);
    }
  });
});

// ---- What changed. ----

test.describe("what changed", () => {
  test("under orchard it lists the part that started, says unknown for a host that fell silent, names an outside holder, and the band shows the two times", async ({ page, context }) => {
    const { world: w, api } = services$();
    await serve(context, api);
    await page.setViewportSize({ width: 1280, height: 800 });
    await open(page, `?view=services&project=orchard&pv=4&${HELD}`);
    await expect(parts(page)).toHaveCount(4);
    await expect(page.locator(".band-interval")).toHaveCount(0);
    await page.getByRole("button", { name: "Compare the range's start with V" }).click();
    const changed = page.getByTestId("changed");
    await expect(changed.locator(".diff-items li", { hasText: "front.service started" })).toHaveCount(1);
    await expect(changed.locator('.diff-hosts li[data-host="beta"]')).toContainText("unknown");
    await expect(changed.locator('.diff-hosts li[data-host="alpha"]')).toContainText("watched at both times");
    await expect(changed.locator(".diff-items li", { hasText: "worker.service" })).toContainText("unknown");
    await expect(changed).not.toContainText("worker.service stopped");
    await expect(changed.locator(".diff-items li", { hasText: "0.0.0.0:7001" })).toContainText("changed hands with db.service, outside orchard");
    await expect(page.getByTestId("changed-times")).toContainText("as known by K 4,242");
    const asked = w.asked.filter((u) => u.pathname === "/v1/diff/at");
    expect(asked.map((u) => [u.searchParams.get("project"), u.searchParams.get("project_version"), u.searchParams.get("from"), u.searchParams.get("to"), u.searchParams.get("k")])).toEqual([["orchard", "4", String(F), String(V), "4242"]]);
    // The band shows the two times as an interval, from the range's start to V.
    const band = page.locator(".band-interval");
    await expect(band).toHaveCount(1);
    const plot = (await page.locator(".band-plot").boundingBox())!;
    const box = (await band.boundingBox())!;
    expect(box.x).toBeCloseTo(plot.x, 0);
    expect(box.x + box.width).toBeLessThan(plot.x + plot.width);
    await page.screenshot({ path: test.info().outputPath("services-orchard-changed.png") });
    // Put away: the band's interval goes with it.
    await page.getByRole("button", { name: "Put the comparison away" }).click();
    await expect(changed).toHaveCount(0);
    await expect(band).toHaveCount(0);
  });

  test("V moved: the comparison of the times before is dropped, and the view says so", async ({ page, context }) => {
    await serve(context, services$().api);
    await open(page, `?view=services&project=orchard&pv=4&${HELD}`);
    await page.getByRole("button", { name: "Compare the range's start with V" }).click();
    await expect(page.getByTestId("changed")).toBeVisible();
    await page.keyboard.press("]");
    await expect.poll(() => params(page).get("v")).not.toBe(String(V));
    await expect(page.getByTestId("changed")).toHaveCount(0);
    await expect(page.locator(".band-interval")).toHaveCount(0);
    await expect(services(page).getByTestId("changed-moved")).toContainText("The range, V or K moved since the comparison");
    await expect(page.getByRole("button", { name: "Compare the range's start with V" })).toBeEnabled();
  });

  test("another scope: the comparison is of the scope before, and is dropped", async ({ page, context }) => {
    await serve(context, services$().api);
    await open(page, `?view=services&project=orchard&pv=4&${HELD}`);
    await page.getByRole("button", { name: "Compare the range's start with V" }).click();
    await expect(page.getByTestId("changed").locator(".diff-items li", { hasText: "front.service started" })).toHaveCount(1);
    await page.getByTestId("scope").click();
    await page.getByRole("navigation", { name: "Scope" }).getByRole("link", { name: "Everything", exact: true }).click();
    await expect(page.getByTestId("scope-words")).toHaveText("Everything");
    await expect(parts(page)).toHaveCount(3);
    await expect(page.getByTestId("changed")).toHaveCount(0);
    await expect(page.locator(".band-interval")).toHaveCount(0);
  });

  test("an answer of another version is said, not drawn", async ({ page, context }) => {
    const { api } = services$({ also: (url) => (url.pathname === "/v1/diff/at" ? { ...diff(url), project: { name: "orchard", version: 3n } } : undefined) });
    await serve(context, api);
    await open(page, `?view=services&project=orchard&pv=4&${HELD}`);
    await page.getByRole("button", { name: "Compare the range's start with V" }).click();
    await expect(services(page).locator(".changed .problem")).toHaveText("This answer is of version 3, not the 4 shown: reading it again");
    await expect(page.getByTestId("changed")).toHaveCount(0);
  });

  test("a refusal is said in words", async ({ page, context }) => {
    const { api } = services$({ also: (url) => (url.pathname === "/v1/diff/at" ? new Status(503, "one diff at a time: ask again in a moment") : undefined) });
    await serve(context, api);
    await open(page, `?view=services&project=orchard&pv=4&${HELD}`);
    await page.getByRole("button", { name: "Compare the range's start with V" }).click();
    await expect(services(page).locator(".changed .problem")).toHaveText("The comparison could not be made: one diff at a time: ask again in a moment");
  });
});

// ---- The view fills its box, its header stays put, and its names keep to one line. ----

for (const size of [
  { width: 1280, height: 800 },
  { width: 390, height: 844 },
]) {
  test(`at ${size.width}×${size.height} the view fills its box, under each scope, with what changed open`, async ({ page, context }) => {
    await serve(context, services$().api);
    await page.setViewportSize(size);
    for (const address of [`?view=services&project=orchard&pv=4&${HELD}`, `?view=services&project=standin&pv=2&${HELD}`, `?view=services&unclaimed=yes&${HELD}`, `?view=services&${HELD}`]) {
      await open(page, address);
      await expect(services(page).locator("tbody tr").first()).toBeVisible();
      await page.getByRole("button", { name: "Compare the range's start with V" }).click();
      await expect(page.getByTestId("changed")).toBeVisible();
      const main = (await page.locator("main.view").boundingBox())!;
      const box = (await services(page).boundingBox())!;
      const near = (a: number, b: number, what: string) => expect(Math.abs(a - b), `${address}: ${what} (${a} against ${b})`).toBeLessThanOrEqual(4);
      near(box.x, main.x, "left");
      near(box.width, main.width, "width");
      near(box.y, main.y, "top");
      near(box.y + box.height, main.y + main.height, "bottom");
      if (size.width === 1280) {
        // The view is the window's height less the bars above it: nothing below it is empty.
        near(main.y + main.height, size.height, "the view reaches the window's bottom");
        const rows = (await services(page).locator(".svc-rows").boundingBox())!;
        near(rows.y + rows.height, main.y + main.height, "the rows take the rest of the view");
      } else {
        // Nothing runs off the side: the page scrolls down, never across.
        expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(size.width);
      }
      if (address.includes("orchard")) await page.screenshot({ path: test.info().outputPath(`services-orchard-${size.width}.png`), fullPage: size.width === 390 });
      if (address.includes("unclaimed")) await page.screenshot({ path: test.info().outputPath(`services-else-${size.width}.png`), fullPage: size.width === 390 });
      if (address.includes("standin")) await page.screenshot({ path: test.info().outputPath(`services-standin-${size.width}.png`), fullPage: size.width === 390 });
    }
  });
}

test("the header stays at the top while the rows scroll, and no name wraps to a second line at 1280", async ({ page, context }) => {
  await serve(context, services$().api);
  await page.setViewportSize({ width: 1280, height: 800 });
  await open(page, `?view=services&unclaimed=yes&${HELD}`);
  const list = services(page).getByRole("region", { name: "Sources no project claims" });
  await expect(list.locator("tbody tr")).toHaveCount(100);
  const rows = services(page).locator(".svc-rows");
  const top = (await rows.boundingBox())!.y;
  await rows.evaluate((e) => (e.scrollTop = e.scrollHeight));
  const head = list.locator("thead th").first();
  await expect.poll(async () => Math.abs((await head.boundingBox())!.y - top)).toBeLessThanOrEqual(1);
  // The rows scroll inside the view, the page does not.
  expect(await page.evaluate(() => document.scrollingElement!.scrollTop)).toBe(0);
  // Every name is one line: its cell is as tall as one line of its text.
  await rows.evaluate((e) => (e.scrollTop = 0));
  const heights = await services(page).locator("table.svc-main td.name, table.svc-outside td.name").evaluateAll((tds) => tds.map((td) => {
    const name = td.querySelector(".svc-name") as HTMLElement;
    return { text: name.textContent, lines: Math.round(name.getBoundingClientRect().height / parseFloat(getComputedStyle(name).lineHeight)) };
  }));
  expect(heights.length).toBeGreaterThan(2);
  for (const h of heights) expect(h, `${h.text}`).toEqual({ text: h.text, lines: 1 });
});

test("axe finds nothing serious on Services under a project, with what changed open", async ({ page, context }) => {
  await serve(context, services$().api);
  await open(page, `?view=services&project=orchard&pv=4&${HELD}`);
  await expect(parts(page)).toHaveCount(4);
  await page.getByRole("button", { name: "Compare the range's start with V" }).click();
  await expect(page.getByTestId("changed")).toBeVisible();
  const found = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa"]).analyze();
  expect(found.violations.filter((v) => v.impact === "serious" || v.impact === "critical").map((v) => `${v.id}: ${v.nodes.map((n) => n.target).join(" ")}`)).toEqual([]);
});

// ---- On the fixture server: changes between the start of the range and V. ----

test.describe("on the fixture server", () => {
  const FIXTURE = resolve(import.meta.dirname, "../../target/ui-fixture");
  const read = (name: string) => readFileSync(resolve(FIXTURE, name), "utf8").trim();
  const at = (s: string) => read("link").replace("/#", `/${s}#`);

  test("what changed lists the workload that started and says unknown for the host that fell silent; the band shows the two times", async ({ page }) => {
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    const truth: any = JSON.parse(read("telemetry.json"));
    const t0 = BigInt(truth.t0_ns);
    const latest = JSON.parse(read("latest"));
    const end = t0 + 290_123_456_789n;
    const from = t0 + 30n * SECOND;
    await page.goto(at(`?view=services&from=${from}&to=${end}&v=${end}&k=${latest.k}`));
    await expect(page.locator(".band-interval")).toHaveCount(0);
    await page.getByRole("button", { name: "Compare the range's start with V" }).click();
    const changed = page.getByTestId("changed");
    for (const s of truth.map.started) await expect(changed.locator(".diff-items li", { hasText: `${s.workload} started` })).toHaveCount(1);
    const silent = truth.samples.silent_host.hostname;
    await expect(changed.locator(`.diff-hosts li[data-host="${silent}"]`)).toContainText("unknown");
    await expect(changed.locator(`.diff-hosts li[data-host="${truth.samples.host.hostname}"]`)).toContainText("watched at both times");
    await expect(changed.locator(".diff-items li", { hasText: "db.service" })).toContainText("unknown");
    await expect(changed).not.toContainText("db.service stopped");
    await expect(changed).toContainText("A change that came and went between the two times is not seen.");
    await expect(page.getByTestId("changed-times")).toContainText(`as known by K ${Number(latest.k).toLocaleString("en-US")}`);
    const band = page.locator(".band-interval");
    await expect(band).toHaveCount(1);
    const plot = (await page.locator(".band-plot").boundingBox())!;
    const box = (await band.boundingBox())!;
    expect(box.x).toBeCloseTo(plot.x, 0);
    expect(box.x + box.width).toBeCloseTo(plot.x + plot.width, 0);
  });
});

// The mocked copy of the fixture's case, so the moved test runs on every mocked run too.
test("what changed of everything: the workload that started, unknown for the host that fell silent, and the band's interval over the range", async ({ page, context }) => {
  await serve(context, services$().api);
  await open(page, `?view=services&from=${F}&to=${END}&v=${END}&k=4242`);
  await page.getByRole("button", { name: "Compare the range's start with V" }).click();
  const changed = page.getByTestId("changed");
  await expect(changed.locator(".diff-items li", { hasText: "web.service started" })).toHaveCount(1);
  await expect(changed.locator('.diff-hosts li[data-host="beta"]')).toContainText("unknown: watched at the start, not watched (no scan since 12:40) at V");
  await expect(changed.locator(".diff-items li", { hasText: "worker.service" })).toContainText("unknown");
  await expect(changed).toContainText("What differs on beta is unknown, not started or stopped.");
  await expect(services(page).getByTestId("changed-scope")).toHaveCount(0);
  const plot = (await page.locator(".band-plot").boundingBox())!;
  const box = (await page.locator(".band-interval").boundingBox())!;
  expect(box.x).toBeCloseTo(plot.x, 0);
  expect(box.x + box.width).toBeCloseTo(plot.x + plot.width, 0);
});
