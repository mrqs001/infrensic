import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import { mkdirSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { byUnit } from "../src/format";
import { boards, held, seriesAnswer, statsAnswer, workloadAnswer, type BoardWorld } from "./boards";
import { END, HOUR, MINUTE, SECOND, Status, graph, listeners, open, scoped, serve, violations, type Answerer } from "./mock";

// A workload's page: `/v1/service`'s document, a dashboard made for the workload
// from what it sends, drawn read-only by the board's own Board, with no check of its own; then At
// V. Its documents are the server's golden ones (crates/infr-server/tests/generated/service-*):
// orchard's backend from the kept hour, a unit that sends one counter, and a unit that sends
// nothing. "Keep in P" writes the document once, with If-None-Match: *, and opens the board.
//
// SERVICE_SHOTS=DIR pictures each page at 1280×800 and 390×844 into DIR.
test.use({ timezoneId: "UTC" });

const GENERATED = resolve(import.meta.dirname, "../../crates/infr-server/tests/generated");
const golden = (name: string) => JSON.parse(readFileSync(resolve(GENERATED, `service-${name}.dashboard.json`), "utf8")) as Doc;
const workloadOf = (name: string) => JSON.parse(readFileSync(resolve(GENERATED, `service-${name}.workload.json`), "utf8")) as Key;

interface Key {
  authority: string;
  kind: string;
  namespace: string;
  name: string;
}
type Membership = { name: string; version: number | bigint; part: string; workload: Key };
interface Doc {
  project: string;
  panels: { id: string; type: string; drawer?: boolean; grid: { x: number; y: number; w: number; h: number } }[];
}

const F = END - HOUR;
const V = END - 5n * MINUTE;
const HELD = `from=${F}&to=${END}&v=${V}&k=4000`;
const sel = (k: Key) => encodeURIComponent(`${k.authority},${k.kind},${k.namespace},${k.name}`);
const BACKEND = workloadOf("backend");
const COUNTER = workloadOf("counter");
const UNIT = workloadOf("unit");
/** The lab's host, as the goldens name it. */
const HOST = "46ab7db215b09e6224f7e94dedb9a4a5";

const wave = (i: number, k = 0) => Math.sin((i + k) / 9) * 0.6 + Math.cos((i + k * 3) / 23) * 0.4;
const ROUTES = ["/api/orders", "/api/customers/{id}", "/api/search", "/lab/{slug}", "/", "/cart"];
const STATUSES: [string, number][] = [["200", 5.2], ["404", 0.6], ["500", 0.4], ["503", 0.2]];
const COUNTRIES: [string, number][] = [["GB", 11456], ["SE", 5823], ["US", 5793], ["PT", 1820], ["BR", 410], ["ES", 160]];
const inUnit = (name: string, seconds: number) => (/_ms\b|_ms$|_ms:/.test(name) ? seconds * 1000 : seconds);
const id = (n: number) => n.toString(16).padStart(32, "0");

const registry = { projects: [{ name: "orchard", version: 1 }], moment: `${id(1)}.${id(2)}` };

/** What `/v1/service` answers of a document, for the URL asked. */
function serviceAnswer(url: URL, doc: Doc | null, more: { inProjects?: Membership[] | null; said?: string[]; version?: bigint } = {}) {
  const q = url.searchParams;
  const project = q.get("project");
  const [authority, kind, namespace, name] = q.get("workload")!.split(",");
  const workload = { authority, kind, namespace, name };
  const version = more.version ?? BigInt(q.get("project_version") ?? "1");
  return {
    project: project === null ? null : { name: project, version },
    k: BigInt(q.get("k")!),
    from: BigInt(q.get("from")!),
    to: BigInt(q.get("to")!),
    evidence: { project: project ?? "everything", project_version: project === null ? 0 : version, k: BigInt(q.get("k")!), from_ns: BigInt(q.get("from")!), to_ns: BigInt(q.get("to")!), parts: [{ id: "self", is: "workload", state: "running" }], edges: [], complete: doc !== null, said: more.said ?? [] },
    document: doc,
    problems: [],
    in_projects: more.inProjects === undefined ? (project === null ? [] : [{ name: project, version, part: "backend", workload }]) : more.inProjects,
    in_everything: [kind === "K8s" ? { ...workload, authority: `host:${HOST}` } : workload],
    ...(q.has("unclaimed") ? registry : {}),
  };
}

/** The server stamps every successful unclaimed read, including the panels and the workload at V. */
function withRegistry(read: Answerer): Answerer {
  return async (url, request) => {
    const answer = await read(url, request);
    if (url.searchParams.get("unclaimed") !== "yes" || !answer || typeof answer !== "object" || answer instanceof Status) return answer;
    return { ...registry, ...answer };
  };
}

/** Each question of the page's board, answered by what it asks; and At V's. */
const telemetry = withRegistry((url) => {
  const q = url.searchParams;
  const where = q.getAll("where").join(" ");
  const by = q.getAll("by");
  if (url.pathname.startsWith("/v1/app/traces/")) {
    const t = url.pathname.split("/").pop()!;
    const span = (s: string, parent: string, name: string, at: number, took: number) => ({ trace_id: t, span_id: s, parent_span_id: parent, name, kind: "server", service: "orchard-api", start_ns: F + BigInt(at) * 1_000_000n, duration_ns: BigInt(took) * 1_000_000n, status: "ok", status_message: "", attrs: {}, events: [] });
    return scoped(url, { k: BigInt(q.get("k")!), trace_id: t, available_from: 0, missing_root: false, spans: [span("a000000000000001", "", "GET /api/orders", 0, 1420), span("a000000000000002", "a000000000000001", "SELECT orders", 30, 1120)], ties: [] });
  }
  switch (url.pathname) {
    case "/v1/app/series": {
      const name = q.get("name") ?? "";
      if ((q.get("fn") ?? "rate") === "quantile") {
        const at = (s: number) => inUnit(name, s);
        if (by.length > 0) return seriesAnswer(url, ROUTES.map((r, j) => ({ labels: { [by[0]]: r }, value: (i: number) => at([1.4, 0.9, 0.5, 0.32, 0.12, 0.08][j] * (1 + wave(i, j * 5) * 0.25)) })));
        return seriesAnswer(url, [{ value: (i) => at(q.get("q") === "0.5" ? 0.073 : 1.25 + wave(i) * 0.25) }]);
      }
      if (by.length > 0 && /status/.test(by[0])) {
        const codes = where.includes("=~4") ? STATUSES.filter(([c]) => c.startsWith("4")) : STATUSES.filter(([c]) => c.startsWith("5"));
        return seriesAnswer(url, codes.map(([c, v], j) => ({ labels: { [by[0]]: c }, value: (i: number) => v * (1 + wave(i, j * 7) * 0.2) })));
      }
      if (by.length > 0) return seriesAnswer(url, ROUTES.map((r, j) => ({ labels: { [by[0]]: r }, value: (i: number) => [2.4, 1.6, 1.1, 0.6, 0.4, 0.2][j] * (1 + wave(i, j * 3) * 0.2) })));
      if (where.includes("!~5")) return seriesAnswer(url, [{ value: (i) => 5.77 * (1 + wave(i) * 0.12) }]);
      if (where.includes("=~5")) return seriesAnswer(url, [{ value: (i) => 0.6 * (1 + wave(i, 4) * 0.3) }]);
      return seriesAnswer(url, [{ value: (i) => 6.4 * (1 + wave(i) * 0.12) }]);
    }
    case "/v1/app/logs/stats": {
      const aggs = q.getAll("agg");
      const value = (agg: string, j = 0) => (agg === "count" ? [9120, 6120, 3020, 2210, 980, 410][j] : agg.startsWith("count_distinct") ? 214 : inUnit(agg, agg.endsWith(":0.5") ? 0.09 : [1.46, 0.98, 0.52, 0.31, 0.12, 0.064][j]));
      const values = (j = 0) => Object.fromEntries((aggs.length > 0 ? aggs : ["count"]).map((a) => [a, value(a, j)]));
      if (by.length > 0 && by[0].includes("country")) return scoped(url, statsAnswer(url, COUNTRIES.map(([c, n]) => ({ by: { [by[0]]: c }, values: { count: n } }))));
      if (by.length > 0) return scoped(url, statsAnswer(url, ROUTES.map((r, j) => ({ by: { [by[0]]: r }, values: values(j) }))));
      return scoped(url, statsAnswer(url, [{ values: values() }]));
    }
    case "/v1/app/traces": {
      const traces = ROUTES.concat(ROUTES, ROUTES)
        .slice(0, Number(q.get("limit") ?? 20))
        .map((r, i) => ({ trace_id: id(i + 1), start_ns: F + BigInt(i) * 97n * SECOND, root_name: `GET ${r}`, root_service: "orchard-api", root_duration_ns: BigInt(Math.round((12.4 - i * 0.55) * 1e9)), spans: 2, errors: i % 5 === 2 ? 1 : 0, missing_root: false }));
      return scoped(url, { k: BigInt(q.get("k")!), from: BigInt(q.get("from")!), to: BigInt(q.get("to")!), available_from: 0, order: q.get("order") ?? "newest", traces, truncated: false, ties: [], note: "" });
    }
    case "/v1/app/logs": {
      const lines = Array.from({ length: 30 }, (_, i) => ({ time_ns: END - BigInt(i) * 7n * SECOND, severity: i % 9 === 4 ? "ERROR" : "INFO", service: "orchard-api", body: `GET ${ROUTES[i % ROUTES.length]} ${i % 9 === 4 ? 500 : 200}`, attrs: { route: ROUTES[i % ROUTES.length], duration_ms: String(40 + ((i * 37) % 900)) }, resource: { "service.name": "orchard-api" }, trace_id: id(i + 1), span_id: "00f067aa0ba902b7", k: 7, ordinal: i, source_id: "1" }));
      return scoped(url, { k: BigInt(q.get("k")!), from: BigInt(q.get("from")!), to: BigInt(q.get("to")!), available_from: 0, lines, cursor: null, ties: [] });
    }
    case "/v1/app/logs/values":
      return scoped(url, { k: BigInt(q.get("k")!), from: BigInt(q.get("from")!), to: BigInt(q.get("to")!), available_from: 0, field: q.get("field"), values: [{ value: id(1), count: 3 }], truncated: false, ties: [] });
    case "/v1/metrics":
      return workloadAnswer(url, { cpu_cores: (i) => 0.42 + wave(i) * 0.12, memory_working_set_bytes: (i) => (212 + wave(i, 3) * 18) * 1024 * 1024, memory_rss_bytes: (i) => (180 + wave(i, 3) * 12) * 1024 * 1024 }, [HOST], 15_000_000_000n);
    case "/v1/graph":
      if (q.has("unclaimed")) return { ...graph(BigInt(q.get("at")!), BigInt(q.get("k")!)), outside: [] };
      return undefined;
    case "/v1/app/sources": {
      const from = BigInt(q.get("from")!);
      const to = BigInt(q.get("to")!);
      const source = (service: string, sid: string, signals: string[], rows: number) => ({ source_id: sid, service, sender: "orchard-lab", sender_id: "0c4a7e5d9b8f4e21a6b3c2d1e0f9a8b7", resource: { "service.name": service }, log_path: null, signals, first_ns: from, last_ns: to, rows });
      const project = q.get("project");
      if (project !== null)
        return scoped(url, {
          k: BigInt(q.get("k")!),
          from,
          to,
          examined_rows: 4244,
          sources: [
            { source: source("orchard-api", "1", ["metrics", "logs", "traces"], 61_402), part: "backend", in_project: true, why: "tied to orchard/backend of cluster:lab by pod-name: part backend's workload" },
            { source: source("orchard-web", "2", ["logs"], 10_303), part: "frontend", in_project: true, why: "tied to orchard/frontend-vite of cluster:lab by pod-name: part frontend's workload" },
            { source: source("orchard-importer", "3", ["logs", "metrics"], 1_204), part: null, in_project: true, why: "sent with the project's token orchard-lab, and no part claims it" },
          ],
        });
      return {
        k: BigInt(q.get("k")!),
        from,
        to,
        ...(q.has("unclaimed") ? { total: 2, next: null, examined_rows: 11_121 } : {}),
        tied_at_window_ends: false,
        sources: [
          { source: source("node-exporter", "4", ["metrics"], 8_811), tie: { Tied: { workload: { authority: UNIT.authority, kind: "Unit", namespace: "-", name: "node-exporter.service" }, rule: "scrape-address" } } },
          { source: source("collector", "5", ["metrics", "logs"], 2_310), tie: { Untied: { why: "the attributes name no container, pod or address" } } },
        ],
      };
    }
    case "/v1/workload": {
      const name = q.get("name")!;
      const member = { producer: HOST, process: { boot_id: "b", pid: 6324, start_ticks: 1 }, presence: "Present", container: "backend", pod: name === "backend" ? "backend-76bd58c946-h7v2q" : null, cgroup: null, certainty: "Exact", basis: "test" };
      const key = { authority: q.get("authority"), kind: q.get("kind"), namespace: q.get("namespace"), name };
      const front = { authority: key.authority, kind: key.kind, namespace: key.namespace, name: "frontend-vite" };
      return scoped(url, { at: BigInt(q.get("at")!), k: BigInt(q.get("k")!), workload: { key, certainty: "Exact", basis: "test", members: [member] }, edges: [{ client: { Workload: front }, client_container: null, server: { Workload: key }, server_container: null, connections: 14, possible: 0, class: "Ordinary", basis: "Accepted", direction_known: true }], coverage: [{ producer: HOST, coverage: "Yes", capabilities: [], pending: 0, lost: 0 }] });
    }
  }
  return undefined;
});

/** A world of boards.ts's orchard, `/v1/service` answered by `service`. */
function world(service: (url: URL) => unknown): { world: BoardWorld; api: Answerer } {
  return boards({}, (url, request) => (url.pathname === "/v1/service" ? service(url) : telemetry(url, request)));
}

const boardOf = (page: Page) => page.locator("section.workload-board");
const panels = (page: Page) => boardOf(page).locator("section.panel-frame[data-panel]");

/** Every panel on the grid drawn, with values, and the rows of them each from one edge of the board to the other, within 4 px. */
async function fills(page: Page, doc: Doc) {
  const onGrid = doc.panels.filter((p) => p.drawer !== true).map((p) => p.id);
  await expect(panels(page)).toHaveCount(onGrid.length);
  await expect(boardOf(page).locator("[data-panel][data-drawn=yes]")).toHaveCount(onGrid.length, { timeout: 15_000 });
  const area = (await boardOf(page).boundingBox())!;
  const boxes = await Promise.all(onGrid.map(async (p) => (await boardOf(page).locator(`section.panel-frame[data-panel="${p}"]`).boundingBox())!));
  const rows = new Map<number, { left: number; right: number }>();
  for (const b of boxes) {
    const row = Math.round(b.y);
    const was = rows.get(row) ?? { left: Infinity, right: -Infinity };
    rows.set(row, { left: Math.min(was.left, b.x), right: Math.max(was.right, b.x + b.width) });
  }
  // The grid keeps 16 px around: each row reaches from that edge to the other.
  for (const [y, r] of rows) {
    expect(Math.abs(r.left - (area.x + 16)), `row at ${y} begins at the board's left`).toBeLessThanOrEqual(4);
    expect(Math.abs(r.right - (area.x + area.width - 16)), `row at ${y} ends at the board's right`).toBeLessThanOrEqual(4);
  }
  // And the board fills the page's width.
  const article = (await page.locator("article.workload-page").boundingBox())!;
  expect(Math.abs(area.width - article.width)).toBeLessThanOrEqual(4);
}

async function shoot(page: Page, name: string) {
  const dir = process.env.SERVICE_SHOTS;
  if (!dir) return;
  mkdirSync(dir, { recursive: true });
  // The view as it opens, then the whole page: the window as tall as the page, at its width.
  await page.screenshot({ path: resolve(dir, `${name}.png`) });
  const size = page.viewportSize()!;
  const top = (await page.locator("article.workload-page").boundingBox())!.y;
  const tall = await page.locator("article.workload-page").evaluate((el) => el.scrollHeight);
  await page.setViewportSize({ width: size.width, height: Math.ceil(top + tall + 40) });
  await page.waitForTimeout(600);
  await page.screenshot({ path: resolve(dir, `${name}-whole.png`) });
  await page.setViewportSize(size);
}

const backendAt = `?view=services&project=orchard&pv=1&${HELD}&sel=${sel(BACKEND)}`;

test.describe("a workload's page", () => {
  for (const [w, h] of [
    [1280, 800],
    [390, 844],
  ]) {
    test(`orchard's backend draws its given document read-only, its panels filling the board's width, at ${w}×${h}`, async ({ page, context }) => {
      await page.setViewportSize({ width: w, height: h });
      const doc = golden("backend");
      const { world: kept, api } = world((url) => serviceAnswer(url, doc));
      await serve(context, api);
      await open(page, backendAt);
      const article = page.getByRole("article", { name: "orchard/backend" });
      await expect(article.getByRole("heading", { level: 2, name: "orchard/backend" })).toBeVisible();
      await fills(page, doc);
      // Read-only: no Edit, JSON or History, no check of its own, and nothing written.
      for (const name of [/^Edit$/, /JSON/, /History/]) await expect(article.getByRole("button", { name })).toHaveCount(0);
      expect(kept.of("/v1/check/dashboard")).toEqual([]);
      expect(kept.asked.filter((a) => a.method !== "GET")).toEqual([]);
      // Asked once, of the project at its version, over the page's range at its K.
      const asked = kept.of("/v1/service");
      expect(asked.length).toBe(1);
      expect(Object.fromEntries(asked[0].url.searchParams)).toEqual({ workload: "cluster:lab,K8s,orchard,backend", from: String(F), to: String(END), k: "4000", project: "orchard", project_version: "1" });
      // Its panels ask by the workload, of the project.
      const series = kept.of("/v1/app/series");
      expect(series.length).toBeGreaterThan(0);
      for (const a of series) expect([a.url.searchParams.get("workload"), a.url.searchParams.get("project")]).toEqual(["cluster:lab,K8s,orchard,backend", "orchard"]);
      await expect(article.locator("section[aria-label='At V'] table.members tbody tr")).toHaveCount(1);
      expect(await violations(page)).toEqual([]);
      await shoot(page, `service-backend-${w}`);
    });
  }

  test("a slowest request's row opens the request in the drawer, beside the board", async ({ page, context }) => {
    await page.setViewportSize({ width: 1440, height: 1100 });
    const { world: kept, api } = world((url) => serviceAnswer(url, golden("backend")));
    await serve(context, api);
    await open(page, backendAt);
    const slowest = boardOf(page).locator('section.panel-frame[data-panel="slowest-requests"]');
    await expect(slowest.locator("tbody tr").first()).toBeVisible();
    await slowest.locator("tbody tr").nth(2).click();
    const drawer = page.locator('aside.drawer section.panel-frame[data-panel="request"]');
    await expect(drawer).toBeVisible();
    await expect(page.locator("aside.drawer")).not.toContainText("asked of everything");
    await expect.poll(() => kept.of(`/v1/app/traces/${id(3)}`).length).toBeGreaterThan(0);
    // The page is where it was: the drawer is beside it, not another view.
    expect(new URL(page.url()).searchParams.get("view")).toBe("services");
  });

  test("the unclaimed service drawer names the whole-store scope of a cross-sender waterfall", async ({ page, context }) => {
    const { world: w, api } = boards({}, async (url, request) => {
      if (url.pathname === "/v1/service") return serviceAnswer(url, golden("backend"));
      if (url.pathname.startsWith("/v1/app/traces/")) {
        const answer = await telemetry(url, request) as { spans: { service: string }[] };
        answer.spans[0].service = "unclaimed";
        answer.spans[1].service = "orchard";
        return answer;
      }
      return telemetry(url, request);
    });
    await serve(context, api);
    await open(page, `?view=services&unclaimed=yes&${HELD}&sel=${sel(BACKEND)}`);
    await boardOf(page).locator('[data-panel="slowest-requests"] tbody tr').first().click();
    const drawer = page.locator("aside.drawer");
    await expect(drawer.locator(".waterfall")).toContainText("orchard");
    await expect(drawer).toContainText("A trace by its ID is asked of everything");
    const lookup = w.of(`/v1/app/traces/${id(1)}`).at(-1)!.url.searchParams;
    expect([lookup.get("project"), lookup.get("unclaimed"), lookup.get("k")]).toEqual([null, null, "4000"]);
  });

  test("Keep in orchard writes the page once, as backend-service, and opens it; nothing is written before", async ({ page, context }) => {
    const doc = golden("backend");
    const { world: kept, api } = world((url) => serviceAnswer(url, doc));
    await serve(context, api);
    await open(page, backendAt);
    await fills(page, doc);
    expect(kept.asked.filter((a) => a.method === "PUT")).toEqual([]);
    await page.getByRole("button", { name: "Keep in orchard" }).click();
    await expect.poll(() => new URL(page.url()).searchParams.get("dash")).toBe("backend-service");
    const puts = kept.asked.filter((a) => a.method === "PUT");
    expect(puts.map((p) => [p.url.pathname, p.headers["if-none-match"]])).toEqual([["/v1/projects/orchard/dashboards/backend-service", "*"]]);
    expect(JSON.parse(puts[0].body!)).toEqual(doc);
    expect(new URL(page.url()).searchParams.get("view")).toBe("board");
    expect(kept.head("orchard", "backend-service").author).toBe("editor-a");
  });

  test("a late Keep opens the board only while its page is still the place: left for the list, Logs or another scope, the reader stays where they went", async ({ page, context }) => {
    const doc = golden("backend");
    let gate = held();
    const put = { asked: 0 };
    const { world: kept, api } = boards({}, async (url, request) => {
      if (request.method() === "PUT") {
        put.asked++;
        await gate.until;
        return undefined;
      }
      return url.pathname === "/v1/service" ? serviceAnswer(url, doc) : telemetry(url, request);
    });
    await serve(context, api);
    for (const leave of ["Back to every service", "Logs"]) {
      kept.dashboards.get("orchard")!.delete("backend-service");
      gate = held();
      const before = put.asked;
      await open(page, backendAt);
      await fills(page, doc);
      await page.getByRole("button", { name: "Keep in orchard" }).click();
      await expect.poll(() => put.asked).toBe(before + 1);
      if (leave === "Logs") await page.getByRole("navigation", { name: "Views" }).getByRole("link", { name: "Logs" }).click();
      else await page.getByRole("button", { name: leave }).click();
      const left = new URL(page.url()).search;
      gate.letGo();
      await expect.poll(() => kept.dashboards.get("orchard")!.has("backend-service"), leave).toBe(true);
      await page.waitForTimeout(300);
      expect(new URL(page.url()).search, leave).toBe(left);
    }
    // Another scope with the same workload chosen: the page is no longer this one's, and the reader stays there.
    kept.dashboards.get("orchard")!.delete("backend-service");
    gate = held();
    await open(page, backendAt);
    await fills(page, doc);
    await page.getByRole("button", { name: "Keep in orchard" }).click();
    await expect.poll(() => put.asked).toBe(3);
    await page.evaluate(() => {
      const u = new URL(window.location.href);
      u.searchParams.set("project", "standin");
      u.searchParams.delete("pv");
      window.history.pushState(null, "", u);
      window.dispatchEvent(new PopStateEvent("popstate"));
    });
    await expect.poll(() => new URL(page.url()).searchParams.get("project")).toBe("standin");
    gate.letGo();
    await expect.poll(() => kept.dashboards.get("orchard")!.has("backend-service")).toBe(true);
    await page.waitForTimeout(300);
    const at = new URL(page.url()).searchParams;
    expect([at.get("view"), at.get("project"), at.get("dash")]).toEqual(["services", "standin", null]);
    // Back on orchard's page, the slug is said to be taken: nothing was lost.
    await open(page, backendAt);
    await fills(page, doc);
    await page.getByRole("button", { name: "Keep in orchard" }).click();
    await expect(page.locator(".keep-said")).toHaveText("orchard already has a dashboard backend-service: open it");
  });

  test("the logs panel's link opens Logs narrowed to its lines: under orchard by the project's own part ID; under Everything it says it opens every line", async ({ page, context }) => {
    const doc = golden("backend");
    const { api } = world((url) => serviceAnswer(url, doc, url.searchParams.get("project") === null ? {} : { inProjects: [{ name: "orchard", version: 1n, part: "api", workload: BACKEND }, { name: "lab-stack", version: 3n, part: "orchard-backend", workload: BACKEND }] }));
    await serve(context, api);
    await open(page, backendAt);
    const logsPanel = boardOf(page).locator('section.panel-frame[data-panel="logs"]');
    const link = logsPanel.locator("a.logs-explore").first();
    await expect(link).toHaveText("Search every line in Logs");
    const to = new URL(await link.getAttribute("href")!, "http://x/").searchParams;
    expect([to.get("view"), to.get("project"), to.get("pv"), to.get("part")]).toEqual(["logs", "orchard", "1", "api"]);
    await link.click();
    await expect.poll(() => new URL(page.url()).searchParams.get("part")).toBe("api");
    // Under Everything, Logs cannot be narrowed to a workload: the link says it opens every line.
    await open(page, `?view=services&${HELD}&sel=${sel(BACKEND)}`);
    const wide = boardOf(page).locator('section.panel-frame[data-panel="logs"] a.logs-explore').first();
    await expect(wide).toHaveText("Search every line of everything in Logs");
    const all = new URL(await wide.getAttribute("href")!, "http://x/").searchParams;
    expect([all.get("view"), all.get("project"), all.get("part")]).toEqual(["logs", null, null]);
  });

  test("a slug already taken is said, with a link that opens it, and nothing is written", async ({ page, context }) => {
    const doc = golden("backend");
    const { world: kept, api } = world((url) => serviceAnswer(url, doc));
    kept.write("orchard", "backend-service", JSON.stringify({ schema: "infrensic.dashboard/1", title: "Backend, by hand", project: "orchard", panels: [] }), "editor-b");
    const before = kept.head("orchard", "backend-service").version;
    await serve(context, api);
    await open(page, backendAt);
    await page.getByRole("button", { name: "Keep in orchard" }).click();
    const said = page.locator(".keep-said");
    await expect(said).toHaveText("orchard already has a dashboard backend-service: open it");
    expect(kept.head("orchard", "backend-service").version).toBe(before);
    await expect(page.getByRole("button", { name: "Keep in orchard" })).toBeDisabled();
    await said.getByRole("link", { name: "open it" }).click();
    await expect.poll(() => new URL(page.url()).searchParams.get("dash")).toBe("backend-service");
  });

  test("under Everything a workload in no project says so, and one in a project names it; neither offers to keep", async ({ page, context }) => {
    let inProjects: Membership[] = [];
    const { api } = world((url) => serviceAnswer(url, golden("unit"), { inProjects }));
    await serve(context, api);
    await open(page, `?view=services&${HELD}&sel=${sel(UNIT)}`);
    await expect(page.locator(".keep-said")).toHaveText("nightly.service is in no project: make it a part of one to keep this page.");
    await expect(page.getByRole("button", { name: /^Keep in/ })).toHaveCount(0);
    inProjects = [{ name: "orchard", version: 1n, part: "nightly", workload: UNIT }];
    await open(page, `?view=services&${HELD}&sel=${sel(UNIT)}&lookback=60`);
    await expect(page.locator(".keep-said")).toHaveText("nightly.service is a part of orchard (as nightly): its page there can be kept.");
    await page.locator(".keep-said").getByRole("link", { name: "orchard" }).click();
    await expect.poll(() => new URL(page.url()).searchParams.get("project")).toBe("orchard");
    expect(new URL(page.url()).searchParams.get("sel")).toBe(`${UNIT.authority},Unit,-,nightly.service`);
  });

  for (const [w, h] of [
    [1280, 800],
    [390, 844],
  ]) {
    test(`a unit that sends nothing fills the page with its CPU, memory, sources and At V, at ${w}×${h}`, async ({ page, context }) => {
      await page.setViewportSize({ width: w, height: h });
      const doc = golden("unit");
      const { world: kept, api } = world((url) => serviceAnswer(url, doc));
      await serve(context, api);
      // Everything else asks what no project claims, as its list keyed the workload.
      await open(page, `?view=services&unclaimed=yes&${HELD}&sel=${sel(UNIT)}`);
      await fills(page, doc);
      const asked = kept.of("/v1/service").at(-1)!.url.searchParams;
      expect([asked.get("project"), asked.get("unclaimed")]).toEqual([null, "yes"]);
      const sources = boardOf(page).locator('section.panel-frame[data-panel="sources"]');
      await expect(sources.locator("tbody tr")).toHaveCount(2);
      await expect(sources).toContainText("the attributes name no container, pod or address");
      await expect(page.locator("section[aria-label='At V'] table.members")).toBeVisible();
      await shoot(page, `service-unit-${w}`);
    });
  }

  test("a counter alone gives its requests and failures, and no latency", async ({ page, context }) => {
    await page.setViewportSize({ width: 1280, height: 800 });
    const doc = golden("counter");
    const { api } = world((url) => serviceAnswer(url, doc));
    await serve(context, api);
    await open(page, `?view=services&${HELD}&sel=${sel(COUNTER)}`);
    await fills(page, doc);
    await expect(boardOf(page).locator('section.panel-frame[data-panel="latency"]')).toHaveCount(0);
    await shoot(page, "service-counter-1280");
  });

  test("evidence not read whole says why in its words, and the page shows At V alone", async ({ page, context }) => {
    const { api } = world((url) => serviceAnswer(url, null, { said: ["asking for the traces of part self took longer than the reading's 10 s: nothing after it was asked"] }));
    await serve(context, api);
    await open(page, backendAt);
    await expect(page.locator(".workload-unread")).toContainText("Its panels are not drawn: what orchard/backend sent in this range was not read whole.");
    await expect(page.locator(".workload-unread")).toContainText("took longer than the reading's 10 s");
    await expect(panels(page)).toHaveCount(0);
    await expect(page.locator("section[aria-label='At V'] table.members tbody tr")).toHaveCount(1);
    await expect(page.getByRole("button", { name: "Keep in orchard" })).toBeDisabled();
  });

  test("an answer of another project version is said, not drawn", async ({ page, context }) => {
    const { api } = world((url) => serviceAnswer(url, golden("backend"), { version: 2n }));
    await serve(context, api);
    await open(page, backendAt);
    await expect(boardOf(page)).toContainText("This answer is of version 2");
    await expect(panels(page)).toHaveCount(0);
  });

  test("when the map could not be read the page says why membership is unknown", async ({ page, context }) => {
    const { api } = world((url) => ({ ...serviceAnswer(url, null, { said: ["the map could not be read"] }), in_projects: null, in_everything: null }));
    await serve(context, api);
    await open(page, `?view=services&${HELD}&sel=${sel(UNIT)}`);
    await expect(page.locator(".keep-said")).toContainText("the map could not be read");
    await expect(page.locator(".keep-said")).not.toContainText("100 projects");
  });

  test("membership opens the reported destination pod and project version on a held page", async ({ page, context }) => {
    const from = { ...BACKEND, authority: `host:${HOST}` };
    const { api } = world((url) => serviceAnswer(url, golden("unit"), { inProjects: [{ name: "orchard", part: "backend", version: 7, workload: BACKEND }] }));
    await serve(context, api);
    for (const range of [HELD, "range=1h"]) {
      await open(page, `?view=services&${range}&sel=${sel(from)}`);
      const link = page.locator(".keep-said").getByRole("link", { name: "orchard" });
      const target = new URL((await link.getAttribute("href"))!, page.url()).searchParams;
      expect([target.get("sel"), target.get("pv")]).toEqual([decodeURIComponent(sel(BACKEND)), range === HELD ? "7" : null]);
      await link.click();
      await expect.poll(() => new URL(page.url()).searchParams.get("sel")).toBe(decodeURIComponent(sel(BACKEND)));
      expect(new URL(page.url()).searchParams.get("pv")).toBe(range === HELD ? "7" : null);
    }
  });

  test("moving V inside the range asks the document again of nothing; a new range does", async ({ page, context }) => {
    const { world: kept, api } = world((url) => serviceAnswer(url, golden("unit")));
    await serve(context, api);
    await open(page, `?view=services&${HELD}&sel=${sel(UNIT)}`);
    await expect(panels(page)).toHaveCount(3);
    const cpu = await boardOf(page).locator('section.panel-frame[data-panel="cpu"]').elementHandle();
    await page.keyboard.press("[");
    await expect.poll(() => new URL(page.url()).searchParams.get("v")).not.toBe(String(V));
    await page.waitForTimeout(300);
    expect(kept.of("/v1/service").length).toBe(1);
    // The same text keeps the board drawn as it was: the same panel, not one made again.
    expect(await cpu!.evaluate((el) => el.isConnected)).toBe(true);
    await open(page, `?view=services&from=${F - HOUR}&to=${END}&v=${V}&k=4000&sel=${sel(UNIT)}`);
    await expect.poll(() => kept.of("/v1/service").length).toBe(2);
    expect(kept.of("/v1/service").at(-1)!.url.searchParams.get("from")).toBe(String(F - HOUR));
  });

  test("late telemetry changes K at fixed V and reads a new document before running its panels", async ({ page, context }) => {
    const gate = held();
    const { world: w, api } = world(async (url) => {
      if (url.searchParams.get("k") === "4243") await gate.until;
      return serviceAnswer(url, golden(url.searchParams.get("k") === "4243" ? "counter" : "unit"));
    });
    await serve(context, api);
    await page.clock.install();
    await open(page, `?view=services&range=1h&sel=${sel(UNIT)}`);
    await expect(panels(page)).toHaveCount(3);
    w.end = 4243n;
    await page.clock.fastForward(30_000);
    await expect(page.getByTestId("shown-k")).toHaveText("K 4,243");
    await expect.poll(() => w.of("/v1/service").map((a) => a.url.searchParams.get("k"))).toEqual(["4242", "4243"]);
    await expect(page.getByTestId("board-held")).toContainText("K 4,242");
    await expect(page.getByTestId("snapshot-held")).toContainText("K 4,242");
    expect(w.of("/v1/metrics").filter((a) => a.url.searchParams.get("k") === "4243")).toHaveLength(0);
    gate.letGo();
    await expect(page.getByTestId("board-held")).toHaveCount(0);
    await expect(boardOf(page).locator('section.panel-frame[data-panel="requests"]')).toBeVisible();
    const before = w.of("/v1/service").length;
    w.clock = () => ({ v: END + MINUTE, hosts_last_scan_ns: END + MINUTE, basis: "hosts" });
    await page.clock.fastForward(30_000);
    await expect(page.getByTestId("board-held")).toContainText("K 4,243");
    expect(w.of("/v1/service")).toHaveLength(before);
  });

  test("Escape and Back to every service return to the list", async ({ page, context }) => {
    const { api } = world((url) => serviceAnswer(url, golden("unit")));
    await serve(context, api);
    await open(page, `?view=services&${HELD}&sel=${sel(UNIT)}`);
    await expect(panels(page)).toHaveCount(3);
    await page.keyboard.press("Escape");
    await expect.poll(() => new URL(page.url()).searchParams.get("sel")).toBeNull();
  });

  test("axe finds nothing serious on a workload's page", async ({ page, context }) => {
    const doc = golden("backend");
    const { api } = world((url) => serviceAnswer(url, doc));
    await serve(context, api);
    await open(page, backendAt);
    await fills(page, doc);
    const found = await new AxeBuilder({ page }).include("article.workload-page").withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa"]).analyze();
    expect(found.violations.filter((v) => v.impact === "serious" || v.impact === "critical").map((v) => `${v.id}: ${v.nodes.map((n) => n.target).join(" ")}`)).toEqual([]);
  });
});

// ---- One workload asked again with its scope: the map's panel, its usage, and the page. ----

test.describe("a workload asked again as the list keyed it", () => {
  const COREDNS = { authority: "cluster:lab", kind: "K8s", namespace: "kube-system", name: "coredns" };
  /**
   * The server as it names cluster-keyed workloads: found only on a map made with the cluster,
   * that is under a project that names it, or under unclaimed=yes (`/v1/workload`, `/v1/service`,
   * `/v1/metrics`); with no scope, 404 in its words. Under
   * unclaimed=yes, orchard's backend is a 404 in the server's words: a project claims it.
   */
  const CLAIMED = "backend is part backend of project orchard at version 1, so not what no project claims: open it in that project";
  const keyed = withRegistry((url, request) => {
    const q = url.searchParams;
    const found = q.get("project") !== null || q.get("unclaimed") === "yes";
    if (["/v1/workload", "/v1/metrics", "/v1/service"].includes(url.pathname) && q.get("unclaimed") === "yes" && (q.get("name") === "backend" || (q.get("workload") ?? "").endsWith(",backend"))) return new Status(404, CLAIMED);
    if (url.pathname === "/v1/workload") {
      if (!found) return new Status(404, `${q.get("name")} is not found at ${q.get("at")} by K ${q.get("k")}`);
      const key = { authority: q.get("authority"), kind: q.get("kind"), namespace: q.get("namespace"), name: q.get("name") };
      return scoped(url, { at: BigInt(q.get("at")!), k: BigInt(q.get("k")!), workload: { key, certainty: "Exact", basis: "test", members: [{ producer: HOST, process: { boot_id: "b", pid: 41, start_ticks: 1 }, presence: "Present", container: "c", pod: `${key.name}-0`, cgroup: null, certainty: "Exact", basis: "test" }] }, edges: [], coverage: [{ producer: HOST, coverage: "Yes", capabilities: [], pending: 0, lost: 0 }] });
    }
    if (url.pathname === "/v1/metrics") return found ? workloadAnswer(url, { cpu_cores: () => 0.25, memory_working_set_bytes: () => 64 * 1024 * 1024 }, [HOST]) : new Status(404, `${q.get("name")} is not found at ${q.get("members_at")} by K ${q.get("k")}`);
    if (url.pathname === "/v1/service") return found ? serviceAnswer(url, golden("unit")) : new Status(404, `${q.get("workload")} is not found`);
    // An older unclaimed source page with no tie field.
    if (url.pathname === "/v1/app/sources" && q.get("unclaimed") === "yes") {
      const source = { source_id: "9", service: "coredns", sender: "lab", sender_id: "0c4a7e5d9b8f4e21a6b3c2d1e0f9a8b7", resource: { "service.name": "coredns" }, log_path: null, signals: ["logs"], first_ns: F, last_ns: END, rows: 12 };
      return { k: BigInt(q.get("k")!), from: F, to: END, total: 1, sources: [{ source }], next: null, projects: [{ name: "orchard", version: 1 }] };
    }
    return telemetry(url, request);
  });
  const panel = (page: Page) => page.locator("aside.panel");

  test("the generated sources table names a cut page and shows the tie or its reason", async ({ page, context }) => {
    let total = 130;
    const { api } = boards({}, (url, request) => {
      if (url.pathname === "/v1/service") return serviceAnswer(url, golden("unit"));
      if (url.pathname === "/v1/app/sources" && url.searchParams.has("unclaimed")) {
        const sources = Array.from({ length: 100 }, (_, i) => ({
          source: { service: `sender-${i}`, sender: "lab", sender_id: HOST, source_id: String(i), signals: ["logs"], rows: 1, resource: { "service.name": `sender-${i}` }, log_path: null, first_ns: F, last_ns: END },
          tie: i === 0 ? { Tied: { workload: BACKEND, rule: "pod-uid" } } : { Untied: { why: "no matching process" } },
        }));
        return { k: BigInt(url.searchParams.get("k")!), from: F, to: END, sources, total, next: total > sources.length ? "page-2" : null, examined_rows: total, tied_at_window_ends: false, ...registry };
      }
      return telemetry(url, request);
    });
    await serve(context, api);
    const table = boardOf(page).locator('section.panel-frame[data-panel="sources"]');
    const url = `?view=services&unclaimed=yes&${HELD}&sel=${sel(UNIT)}`;
    await open(page, url);
    await expect(table.locator("tbody tr")).toHaveCount(100);
    await expect(table).toContainText("100 of 130 sources");
    await expect(table).toContainText("More sources");
    await expect(table.locator("tbody tr").first()).toContainText("orchard/backend");
    await expect(table.locator("tbody tr").first()).toContainText("pod-uid");
    await expect(table.locator("tbody tr").nth(1)).toContainText("no matching process");
    total = 100;
    await open(page, url.replace("k=4000", "k=4001"));
    await expect(table.locator("tbody tr")).toHaveCount(100);
    await expect(table).not.toContainText("More sources");
  });

  test("a generated source panel refuses a different sender moment at the same project versions", async ({ page, context }) => {
    const { api } = boards({}, async (url, request) => {
      if (url.pathname === "/v1/service") return serviceAnswer(url, golden("unit"));
      if (url.pathname === "/v1/app/sources") return { ...(await telemetry(url, request) as object), ...registry, moment: `${id(1)}.${id(3)}` };
      return telemetry(url, request);
    });
    await serve(context, api);
    await open(page, `?view=services&unclaimed=yes&${HELD}&sel=${sel(UNIT)}`);
    const table = boardOf(page).locator('section.panel-frame[data-panel="sources"]');
    await expect(table).toContainText("This answer is of another registry moment than the map shown");
    await expect(table.locator("tbody tr")).toHaveCount(0);
  });

  test("an unclaimed pod owns its host-keyed socket by producer, boot, PID and start ticks", async ({ page, context }) => {
    const process = { boot_id: "b", pid: 6324, start_ticks: 1 };
    const own = { process, workload: { ...BACKEND, authority: `host:${HOST}` } };
    const other = { process: { ...process, pid: 51 }, workload: UNIT };
    const socket = (port: number, producer: string, holders: typeof own[]) => ({ id: id(port), producer, netns: 1, addresses: [{ ip: "127.0.0.1", port }], presence: "Present", socket_unit: null, bind: { ip: "127.0.0.1", port }, holders, holders_complete: true });
    const { api } = boards({}, (url, request) => {
      if (url.pathname === "/v1/service") return serviceAnswer(url, golden("unit"));
      if (url.pathname === "/v1/listeners") return scoped(url, { ...listeners(url), listeners: [
        socket(7100, HOST, [own, other]), socket(7101, id(17), [own]),
        socket(7102, HOST, [{ ...own, process: { ...process, boot_id: "old" } }]),
        socket(7103, HOST, [{ ...own, process: { ...process, start_ticks: 2 } }]),
        socket(7104, HOST, [{ ...own, process: { ...process, pid: 4181 } }]),
      ] });
      return telemetry(url, request);
    });
    await serve(context, api);
    await open(page, `?view=services&unclaimed=yes&${HELD}&sel=${sel(BACKEND)}`);
    const at = page.getByRole("region", { name: "At V" });
    await expect(at.locator(".members")).toContainText("PID 6324");
    await expect(at.locator("tr[data-port]")).toHaveCount(1);
    await expect(at.locator('tr[data-port="7100"]')).toContainText("with nightly.service");
    await expect(at.locator('tr[data-port="7100"]')).not.toContainText("backend");
  });

  test("under orchard, the map's panel asks the part's CPU and memory of orchard at its version, and draws them", async ({ page, context }) => {
    const { world: w, api } = boards({}, keyed);
    await serve(context, api);
    await open(page, `?view=map&project=orchard&pv=1&${HELD}&sel=${sel(BACKEND)}`);
    await expect(panel(page).getByRole("heading", { name: "Runs as" })).toBeVisible();
    await expect(panel(page).locator("figure.chart").first()).toBeVisible();
    await expect(panel(page)).not.toContainText("Its metrics:");
    const asked = w.of("/v1/metrics").map((a) => a.url.searchParams);
    expect(asked.length).toBeGreaterThan(0);
    for (const q of asked) expect([q.get("project"), q.get("project_version"), q.get("cluster")]).toEqual(["orchard", "1", null]);
  });

  test("under Everything else, a cluster-keyed workload is asked with unclaimed=yes, its metrics too, and its page and the page's panels", async ({ page, context }) => {
    const { world: w, api } = boards({}, keyed);
    await serve(context, api);
    await open(page, `?view=map&unclaimed=yes&${HELD}&sel=${sel(COREDNS)}`);
    await expect(panel(page).getByRole("heading", { name: "Runs as" })).toBeVisible();
    await expect(panel(page).locator("figure.chart").first()).toBeVisible();
    await expect(panel(page).locator(".problem")).toHaveCount(0);
    expect(w.of("/v1/workload").map((a) => a.url.searchParams.get("unclaimed"))).toContain("yes");
    for (const a of w.of("/v1/metrics")) expect([a.url.searchParams.get("unclaimed"), a.url.searchParams.get("project")]).toEqual(["yes", null]);
    // Its page: the document and At V are asked as the list keyed it.
    await open(page, `?view=services&unclaimed=yes&${HELD}&sel=${sel(COREDNS)}`);
    await expect(page.locator("section.workload-at-v table.members tbody tr")).toHaveCount(1);
    await expect(page.locator("section.workload-board .problem")).toHaveCount(0);
    expect(w.of("/v1/service").map((a) => a.url.searchParams.get("unclaimed"))).toEqual(["yes"]);
    // The page's panels ask what no project claims too.
    const before = w.asked.length;
    await open(page, `?view=services&unclaimed=yes&${HELD}&sel=${sel(BACKEND)}`.replace(sel(BACKEND), sel(COREDNS)) + "&lookback=60");
    await expect(page.locator("section.workload-board section.panel-frame[data-panel]").first()).toBeVisible();
    await expect.poll(() => w.asked.slice(before).filter((a) => a.url.pathname === "/v1/metrics").length).toBeGreaterThan(0);
    for (const a of w.asked.slice(before).filter((a) => ["/v1/metrics", "/v1/app/sources", "/v1/app/series", "/v1/app/logs"].includes(a.url.pathname))) expect([a.url.pathname, a.url.searchParams.get("unclaimed")]).toEqual([a.url.pathname, "yes"]);
    // A source whose tie was not reported says that in its cell.
    await expect(page.locator('section.workload-board section.panel-frame[data-panel="sources"] tbody tr')).toContainText(["Tie not reported for this source"]);
  });

  test("a refused pod on the map opens the host key reported by its outside end", async ({ page, context }) => {
    const destination = { ...BACKEND, authority: `host:${HOST}` };
    const { world: w, api } = boards({}, (url, request) => {
      const q = url.searchParams;
      if (url.pathname === "/v1/graph" && q.get("unclaimed") === "yes") {
        const map = graph(BigInt(q.get("at")!), BigInt(q.get("k")!));
        return { ...map, outside: [{ workload: BACKEND, present: true, in_everything: [destination] }], ...registry };
      }
      if (url.pathname === "/v1/workload" && q.has("unclaimed")) return new Status(404, CLAIMED);
      return telemetry(url, request);
    });
    await serve(context, api);
    await open(page, `?view=map&unclaimed=yes&${HELD}&sel=${sel(BACKEND)}`);
    const go = panel(page).getByRole("link", { name: "Open orchard/backend in Everything" });
    expect(new URL((await go.getAttribute("href"))!, page.url()).searchParams.get("sel")).toBe(decodeURIComponent(sel(destination)));
    await go.click();
    await expect(panel(page).getByRole("heading", { name: "Runs as" })).toBeVisible();
    expect(w.of("/v1/workload").at(-1)!.url.searchParams.get("authority")).toBe(destination.authority);
  });

  test("under Everything else, a workload a project claims is refused in the server's words, with a link to Everything when its destination key is unknown", async ({ page, context }) => {
    const { api } = boards({}, keyed);
    await serve(context, api);
    await open(page, `?view=map&unclaimed=yes&${HELD}&sel=${sel(BACKEND)}`);
    await expect(panel(page).locator(".problem")).toHaveText(CLAIMED);
    await panel(page).getByRole("link", { name: "Open Everything" }).click();
    await expect.poll(() => new URL(page.url()).searchParams.get("unclaimed")).toBeNull();
    expect(new URL(page.url()).searchParams.get("sel")).toBeNull();
  });

  test("a refusal of its metrics is said in its words", async ({ page, context }) => {
    const { api } = boards({}, (url, request) => (url.pathname === "/v1/metrics" ? new Status(404, "backend is not a part of project orchard at version 1: open it in Everything") : keyed(url, request)));
    await serve(context, api);
    await open(page, `?view=map&project=orchard&pv=1&${HELD}&sel=${sel(BACKEND)}`);
    await expect(panel(page).locator(".problem")).toHaveText("Its metrics: backend is not a part of project orchard at version 1: open it in Everything");
  });

  test("its incarnations are named by which began first, whatever order the answer lists them in", async ({ page, context }) => {
    const { api } = boards({}, (url, request) => {
      if (url.pathname !== "/v1/metrics") return keyed(url, request);
      const a = workloadAnswer(url, { cpu_cores: () => 0.25 }, [HOST]);
      const from = BigInt(url.searchParams.get("from")!);
      const [only] = a.charts;
      const inc = only.incarnations[0];
      // The newer one first.
      only.incarnations = [{ ...inc, subject: "newer", first: from + 30n * MINUTE }, { ...inc, subject: "older", first: from }];
      return a;
    });
    await serve(context, api);
    await open(page, `?view=map&project=orchard&pv=1&${HELD}&sel=${sel(BACKEND)}`);
    const legend = panel(page).locator("figure.chart").first().locator("ul.legend li");
    await expect(legend).toHaveText([/made again$/, /before it was made again$/]);
    await expect(legend.first()).not.toContainText("before");
  });
});

// ---- On the fixture server: telemetry.json's truth. ----

const FIXTURE = resolve(import.meta.dirname, "../../target/ui-fixture");
const fixture = (name: string) => readFileSync(resolve(FIXTURE, name), "utf8").trim();

test.describe("on the fixture server", () => {
  test("web.service's stat panels show the fixture's request rate and p95", async ({ page }) => {
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    const truth: any = JSON.parse(fixture("telemetry.json"));
    const producer = truth.samples.host.producer;
    await page.goto(fixture("link").replace("/#", `/?view=services&sel=${encodeURIComponent(`host:${producer},Unit,-,web.service`)}#`));
    const board = page.locator("section.workload-board");
    await expect(board.locator('section.panel-frame[data-panel="requests"]')).toContainText(byUnit(truth.metrics.requests.rate_per_s, "req/s"), { timeout: 20_000 });
    await expect(board.locator('section.panel-frame[data-panel="latency"]')).toContainText(byUnit(truth.metrics.latency.p95_s, "s"));
  });
});
