import { expect, test, type Page } from "@playwright/test";
import { boards, dashboard, held, hostAnswer, mapAnswer, partState, project, seriesAnswer, workloadAnswer } from "./boards";
import { rgb } from "./colour";
import { pixel } from "./drawn";
import { HOUR, SECOND, open, serve, violations, type Answerer } from "./mock";

// The ring and the health tiles. A ring is its figure's share of its whole, on one basis, or it
// says why there is none. A tile is the worst of its figures and its part's state on the map,
// and the map is one of its snapshot's own requests: a tile is never joined to another frame's map.
test.use({ timezoneId: "UTC" });

const FAILING = "#ff5c8a";
const TRACK = "#202a36";

/** 14:02:11 UTC, past 2^53: V of the held links here. */
const V = 1_800_000_000_000_000_000n + 21_731n * SECOND;
const F = V - HOUR;
const heldAt = (more: { v?: bigint } = {}) => `?view=board&project=standin&dash=overview&dv=1&pv=2&from=${F}&to=${V}&v=${more.v ?? V}&k=7`;

const panel = (page: Page, id: string) => page.locator(`[data-panel="${id}"]`);
const figure = (page: Page, at: string) => page.locator(`[data-figure="${at}"]`);
const tile = (page: Page, id: string, part: string) => panel(page, id).locator(`[data-tile="${part}"]`);

const ring = (id: string, grid: { x: number; y: number; w: number; h: number }, options: unknown, queries: unknown[]) => ({ id, type: "ring", title: id, grid, options, queries });
const health = (id: string, grid: { x: number; y: number; w: number; h: number }, tiles: unknown[], queries: unknown[] = []) => ({ id, type: "health", title: id, grid, options: { tiles }, queries });

const workload = (name: string) => ({ authority: "cluster:lab", kind: "K8s", namespace: "shop", name });
/** The stand-in's project, at versions 1 and 2, with the parts given. */
const parts = (list: unknown[]) => [project("standin", "Stand-in", "overview", list), project("standin", "Stand-in", "overview", list)];

/** A world whose stand-in landing is the dashboard given, of a project with the parts given. */
function landing(doc: string, partList: unknown[] | null, also?: Answerer) {
  return boards(partList === null ? { dashboards: { standin: { overview: [doc] } } } : { projects: { standin: parts(partList) }, dashboards: { standin: { overview: [doc] } } }, also);
}

/** The pixel at a fraction of the way along a ring's arc, from its left end over the top, in the middle of its band. */
async function alongArc(page: Page, id: string, fraction: number): Promise<string> {
  const arc = panel(page, id).locator("[data-arc]");
  const [cx, cy, r] = (await arc.getAttribute("data-arc"))!.split(",").map(Number);
  const angle = Math.PI * (1 - fraction);
  return pixel(arc.locator("canvas").first(), cx + r * Math.cos(angle), cy - r * Math.sin(angle));
}

const failed = { id: "failed", kind: "app-series", name: "requests_total", fn: "rate", where: ["label.status=~5.."] };
const rate = { id: "rate", kind: "app-series", name: "requests_total", fn: "rate" };
const failedShare = { value: { ratio: ["failed", "rate"] }, unit: "%", failing_above: 0.05, label: "failed with 5xx" };
/** Requests a second, 6.78, of which 1.02 failed. */
const requests: Answerer = (url) => (url.pathname === "/v1/app/series" && url.searchParams.get("name") === "requests_total" ? seriesAnswer(url, [{ value: () => (url.searchParams.getAll("where").some((w) => w.includes("=~5")) ? 1.02 : 6.78) }]) : undefined);

test("a ring is its figure's share of its whole", async ({ page, context }) => {
  const doc = dashboard("standin", "Rings", [
    ring("failed", { x: 0, y: 0, w: 6, h: 4 }, { figure: { value: { ratio: ["failed", "rate"] }, unit: "%", failing_above: 0.05 }, of: 1 }, [failed, rate]),
    ring("cpu", { x: 6, y: 0, w: 6, h: 4 }, { figure: { value: { query: "w", field: "cpu_cores" }, unit: "cores" }, of: { value: { query: "w", field: "cpu_limit_cores" } } }, [{ id: "w", kind: "workload-metrics", workload: workload("backend") }]),
  ]);
  const { api } = landing(doc, null, (url) => {
    if (url.pathname === "/v1/metrics") return workloadAnswer(url, { cpu_cores: () => 0.4, cpu_limit_cores: () => 2 });
    return requests(url, null as never);
  });
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt());
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(2);
  // 1.02 of 6.78 is 15.0%: over 5%, so failing, in rose, with its icon and its word.
  await expect(figure(page, "failed/figure")).toHaveText("15.0%");
  await expect(figure(page, "failed/figure")).toHaveCSS("color", rgb(FAILING));
  await expect(figure(page, "failed/figure")).toHaveAttribute("data-state", "failing");
  await expect(panel(page, "failed").locator(".figure-state")).toHaveText("failing, over 5.0%");
  await expect(panel(page, "failed").locator(".figure-state .state-icon")).toHaveAttribute("data-state", "failing");
  // Of 1, nothing is said under it.
  await expect(panel(page, "failed").locator(".ring-of")).toHaveCount(0);
  // The arc, by its pixels, on its scale of 0 to twice the threshold, 10%: 15% fills it.
  expect(await alongArc(page, "failed", 0.1)).toBe(FAILING);
  expect(await alongArc(page, "failed", 0.9)).toBe(FAILING);
  // CPU has no threshold: its arc is of the whole, the track past a fifth.
  expect(await alongArc(page, "cpu", 0.3)).toBe(TRACK);
  // CPU of its quota, one workload: in ink, as it has no threshold, with what it is of.
  await expect(figure(page, "cpu/figure")).toHaveText("20.0%");
  await expect(figure(page, "cpu/figure")).toHaveAttribute("data-value", "0.2");
  await expect(panel(page, "cpu").locator(".ring-of")).toHaveText("0.40 cores of 2.00 cores");
  await expect(panel(page, "cpu").locator(".figure-state")).toHaveCount(0);
  expect(await violations(page)).toEqual([]);
});

test("a ring with a threshold is drawn on twice its threshold, with a tick there, and says so", async ({ page, context }) => {
  const doc = dashboard("standin", "Rings", [ring("failed", { x: 0, y: 0, w: 6, h: 4 }, { figure: { value: { ratio: ["failed", "rate"] }, unit: "%", failing_above: 0.05 }, of: 1 }, [failed, rate])]);
  // 0.434 of 6.78 is 6.4%.
  const { api } = landing(doc, null, (url) => (url.pathname === "/v1/app/series" ? seriesAnswer(url, [{ value: () => (url.searchParams.getAll("where").some((w) => w.includes("=~5")) ? 0.434 : 6.78) }]) : undefined));
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt());
  await expect(panel(page, "failed")).toHaveAttribute("data-drawn", "yes");
  await expect(figure(page, "failed/figure")).toHaveText("6.4%");
  // On 0 to 10%, 6.4% is most of the arc: rose past half of it, the track after 0.64.
  await expect(panel(page, "failed").locator("[data-arc]")).toHaveAttribute("data-scale", "0.1");
  expect(await alongArc(page, "failed", 0.3)).toBe(FAILING);
  expect(await alongArc(page, "failed", 0.6)).toBe(FAILING);
  expect(await alongArc(page, "failed", 0.75)).toBe(TRACK);
  // The tick at the threshold, half way, over the arc: neither the rose nor the track.
  const tick = await alongArc(page, "failed", 0.5);
  expect([FAILING, TRACK]).not.toContain(tick);
  // The scale's ends, under the arc, and the scale in words.
  await expect(panel(page, "failed").locator(".ring-end")).toHaveText(["0", "10%"]);
  await expect(panel(page, "failed").locator(".ring")).toContainText("The arc runs from 0 to 10.0%, with a tick at 5.0%, where the failing state begins.");
  // The share is on the arc's centre line.
  const arc = (await panel(page, "failed").locator("[data-arc]").getAttribute("data-arc"))!.split(",").map(Number);
  const [dial, share] = [(await panel(page, "failed").locator("[data-arc]").boundingBox())!, (await figure(page, "failed/figure").boundingBox())!];
  expect(Math.abs(share.x + share.width / 2 - (dial.x + arc[0])), "the share's centre against the arc's").toBeLessThanOrEqual(1);
  expect(await violations(page)).toEqual([]);
});

test("a ring with no honest share says why", async ({ page, context }) => {
  const doc = dashboard("standin", "Rings", [
    ring("zero", { x: 0, y: 0, w: 6, h: 4 }, { figure: { value: { query: "a" }, unit: "req/s" }, of: { value: { query: "b" } } }, [
      { id: "a", kind: "app-series", name: "failed_total", fn: "rate" },
      { id: "b", kind: "app-series", name: "all_total", fn: "rate" },
    ]),
    ring("hosts", { x: 6, y: 0, w: 6, h: 4 }, { figure: { value: { query: "a", field: "cpu_busy_cores" }, unit: "cores" }, of: { value: { query: "b", field: "cpus" } } }, [
      { id: "a", kind: "host-metrics", host: "0123456789abcdef0123456789abcdef" },
      { id: "b", kind: "host-metrics", host: "fedcba9876543210fedcba9876543210" },
    ]),
  ]);
  const { api } = landing(doc, null, (url) => {
    if (url.pathname === "/v1/metrics/host") return hostAnswer(url, { cpu_busy_cores: () => 0.5, cpus: () => 4 });
    if (url.pathname === "/v1/app/series") return seriesAnswer(url, [{ value: () => 0 }]);
    return undefined;
  });
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt());
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(2);
  // A whole of 0 has no share: said, and the arc is all track.
  await expect(figure(page, "zero/figure")).toHaveText("the whole is 0 at V");
  await expect(figure(page, "zero/figure")).not.toHaveAttribute("data-value", /./);
  for (const f of [0.02, 0.1, 0.5, 0.9]) expect(await alongArc(page, "zero", f), `${f} of the way`).toBe(TRACK);
  // One host's CPU of another host's quota: two bases, so no share.
  await expect(figure(page, "hosts/figure")).toContainText("different contributors");
  await expect(panel(page, "hosts")).not.toContainText("%");
  await expect(panel(page, "hosts")).toHaveAttribute("data-values", "0");
  expect(await violations(page)).toEqual([]);
});

const backendFrontend = [
  { id: "backend", workload: workload("backend") },
  { id: "frontend", workload: workload("frontend") },
  { id: "importer", title: "Importer", workload: workload("importer") },
  { id: "web", source: { "service.name": "standin-web" } },
];
const GONE = "no member at V, and each host it may run on was covered then: 0000000000000000000000000000a1fa";

test("health tiles are the worst of their figures and their part's state", async ({ page, context }) => {
  const doc = dashboard("standin", "Health", [
    health(
      "parts",
      { x: 0, y: 0, w: 12, h: 4 },
      [
        { part: "backend", figures: [failedShare] },
        { part: "frontend", figures: [{ value: { query: "p95" }, unit: "s", slow_above: 1, label: "p95" }] },
        { part: "importer" },
        { part: "web" },
      ],
      [failed, rate, { id: "p95", kind: "app-series", name: "duration_seconds", fn: "quantile", q: 0.95 }],
    ),
  ]);
  const { api } = landing(doc, backendFrontend, (url) => {
    if (url.pathname === "/v1/graph") return mapAnswer(url, [partState("backend", "workload", "running"), partState("frontend", "workload", "running"), partState("importer", "workload", "gone", GONE), partState("web", "source")]);
    if (url.searchParams.get("name") === "duration_seconds") return seriesAnswer(url, [{ value: () => 0.5 }]);
    return requests(url, null as never);
  });
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt());
  await expect(panel(page, "parts")).toHaveAttribute("data-drawn", "yes");
  const want: [string, string, string][] = [
    ["backend", "failing", "backend"],
    ["frontend", "fine", "frontend"],
    ["importer", "failing", "Importer"],
    ["web", "unknown", "web"],
  ];
  for (const [part, state, name] of want) {
    await expect(tile(page, "parts", part)).toHaveAttribute("data-state", state);
    await expect(tile(page, "parts", part).locator(".state-icon")).toHaveAttribute("data-state", state);
    await expect(tile(page, "parts", part).locator(".tile-name")).toHaveText(name);
    await expect(tile(page, "parts", part).locator(".tile-word")).toHaveText(state);
  }
  await expect(panel(page, "parts").locator(".health-summary")).toHaveText("1 fine, 2 failing, 1 unknown");
  // A tile's figures are read as any figure is.
  await expect(figure(page, "parts/backend/0")).toHaveAttribute("data-value", String(1.02 / 6.78));
  // The importer is failing by the map: its why is the map's, on focus.
  await tile(page, "parts", "importer").focus();
  await expect(panel(page, "parts").locator(".tile-readout")).toContainText("Importer: failing");
  await expect(panel(page, "parts").locator(".tile-readout")).toContainText(GONE);
  // And on hover.
  await tile(page, "parts", "backend").hover();
  await expect(panel(page, "parts").locator(".tile-readout")).toContainText("backend: failing");
  await expect(panel(page, "parts").locator(".tile-readout")).toContainText("Failed with 5xx 15.0%");
  expect(await violations(page)).toEqual([]);
});

test("a part's state says how sure it is", async ({ page, context }) => {
  const MAYBE = "none of its 2 members was seen both before and after V: each may have begun or ended around it";
  const UNCOVERED = "host 0000000000000000000000000000a1fa was not covered at V: its agent was behind";
  const doc = dashboard("standin", "Health", [health("parts", { x: 0, y: 0, w: 12, h: 4 }, [{ part: "backend" }, { part: "frontend" }])]);
  const { api } = landing(doc, backendFrontend, (url) => (url.pathname === "/v1/graph" ? mapAnswer(url, [partState("backend", "workload", "maybe running", MAYBE), partState("frontend", "workload", "not covered", UNCOVERED)]) : undefined));
  await serve(context, api);
  await open(page, heldAt());
  await expect(panel(page, "parts")).toHaveAttribute("data-drawn", "yes");
  for (const [part, why] of [
    ["backend", MAYBE],
    ["frontend", UNCOVERED],
  ]) {
    await expect(tile(page, "parts", part)).toHaveAttribute("data-state", "unknown");
    await tile(page, "parts", part).focus();
    await expect(panel(page, "parts").locator(".tile-readout")).toContainText(why);
    await expect(tile(page, "parts", part)).toHaveAttribute("aria-describedby", /./);
  }
  await expect(panel(page, "parts").locator(".health-summary")).toHaveText("2 unknown");
  expect(await violations(page)).toEqual([]);
});

test("two hundred tiles stay in their panel", async ({ page, context }) => {
  const many = Array.from({ length: 200 }, (_, i) => ({ id: `p${i}`, title: `Part ${i} ${"of a long name ".repeat(9)}`.slice(0, 120), workload: workload(`p${i}`) }));
  const doc = dashboard("standin", "Many", [health("parts", { x: 0, y: 0, w: 8, h: 4 }, many.map((p) => ({ part: p.id })))]);
  const { api } = landing(doc, many, (url) => (url.pathname === "/v1/graph" ? mapAnswer(url, many.map((p) => partState(p.id, "workload", "running"))) : undefined));
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt());
  await expect(panel(page, "parts")).toHaveAttribute("data-drawn", "yes");
  await expect(panel(page, "parts").locator("[data-tile]")).toHaveCount(200);
  // The panel keeps its height on the grid, 4 rows: its tiles scroll inside it.
  expect((await panel(page, "parts").boundingBox())!.height).toBeCloseTo(4 * 30 + 3 * 12, 0);
  const list = panel(page, "parts").locator(".health-tiles");
  const [scrolls, shows] = await list.evaluate((e) => [e.scrollHeight, e.clientHeight]);
  expect(scrolls).toBeGreaterThan(shows);
  // Each name is cut, with an ellipsis, and given whole on focus.
  const name = tile(page, "parts", "p150").locator(".tile-name");
  expect(await name.evaluate((e) => [getComputedStyle(e).textOverflow, e.scrollWidth > e.clientWidth])).toEqual(["ellipsis", true]);
  await tile(page, "parts", "p150").focus();
  await expect(panel(page, "parts").locator(".tile-readout")).toContainText(many[150].title);
  await expect(panel(page, "parts").locator(".health-summary")).toHaveText("200 fine");
  expect((await panel(page, "parts").boundingBox())!.height).toBeCloseTo(4 * 30 + 3 * 12, 0);
  expect(await violations(page)).toEqual([]);
});

test("the map is asked once, by its binding, and joined on its own snapshot", async ({ page, context }) => {
  const p95 = { id: "p95", kind: "app-series", name: "duration_seconds", fn: "quantile", q: 0.95 };
  const frontendTile = { part: "frontend", figures: [{ value: { query: "p95" }, unit: "s", slow_above: 1, label: "p95" }] };
  const doc = dashboard("standin", "Health", [health("one", { x: 0, y: 0, w: 6, h: 4 }, [frontendTile], [p95]), health("two", { x: 6, y: 0, w: 6, h: 4 }, [frontendTile, { part: "backend" }], [p95])]);
  const gate = held();
  const { world, api } = landing(doc, backendFrontend, async (url) => {
    if (url.pathname === "/v1/graph") {
      // The map at any V but the first is held back until the test lets it go.
      if (BigInt(url.searchParams.get("at")!) !== V) await gate.until;
      return mapAnswer(url, [partState("backend", "workload", "running"), partState("frontend", "workload", "running")]);
    }
    // The p95 is 1.46 at the last step, slow, and 0.5 before it.
    if (url.searchParams.get("name") === "duration_seconds") return seriesAnswer(url, [{ value: (_, t) => (t === V ? 1.46 : 0.5) }]);
    return undefined;
  });
  await serve(context, api);
  await open(page, heldAt());
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(2);
  const maps = world.of("/v1/graph");
  expect(maps.map((a) => a.url.pathname + a.url.search)).toEqual([`/v1/graph?lookback_s=300&k=7&project=standin&project_version=2&at=${V}`]);
  expect(maps[0].headers.authorization).toBe("Bearer test-token");
  await expect(tile(page, "one", "frontend")).toHaveAttribute("data-state", "slow");
  const before = await panel(page, "one").getAttribute("data-snapshot");
  // V one step back: the figures' question is the same and has its answer; the map's is new, and held.
  await page.keyboard.press("[");
  await expect.poll(() => world.of("/v1/graph").length).toBe(2);
  expect(world.of("/v1/graph")[1].url.searchParams.get("at")).toBe(String(V - 15n * SECOND));
  await page.waitForTimeout(200);
  for (const id of ["one", "two"]) {
    // Not drawn from the figures alone: the earlier snapshot, whole, dimmed.
    await expect(panel(page, id)).not.toHaveAttribute("data-drawn", "yes");
    await expect(panel(page, id)).toHaveClass(/held/);
    await expect(tile(page, id, "frontend")).toHaveAttribute("data-state", "slow");
  }
  await expect(panel(page, "one")).toHaveAttribute("data-snapshot", before!);
  gate.letGo();
  for (const id of ["one", "two"]) {
    await expect(panel(page, id)).toHaveAttribute("data-drawn", "yes");
    await expect(tile(page, id, "frontend")).toHaveAttribute("data-state", "fine");
  }
  // Once a refresh: the second V's map was asked once for the two panels.
  expect(world.of("/v1/graph")).toHaveLength(2);
  expect(await violations(page)).toEqual([]);
});
