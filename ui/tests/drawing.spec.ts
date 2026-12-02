import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import { dotsOf, joined } from "../src/dash/drawing";
import type { PartsAt } from "../src/dash/readings";
import type { Project } from "../src/types";
import { boards, dashboard, mapAnswer, partState, project, seriesAnswer, statsAnswer } from "./boards";
import { rgb } from "./colour";
import { HOUR, SECOND, open, serve, violations, type Answerer } from "./mock";

// The living drawing: the app drawn as its parts, each where its document places it, coloured by
// its health; requests moving as dots only along an edge whose rate is known and above 0; the
// map's edges joined on whole workload keys, as what they are; and a part that opens its panels
// in a drawer beside the board, from the snapshots already drawn.
test.use({ timezoneId: "UTC" });

const FAILING = "#ff5c8a";
const TRAFFIC = "#a78bfa";
const RULE = "#1c2531";

/** 14:02:11 UTC, past 2^53: V of the held links here. */
const V = 1_800_000_000_000_000_000n + 21_731n * SECOND;
const F = V - HOUR;
/** The stand-in's landing is version 5 of its overview. */
const heldAt = (dv = 5) => `?view=board&project=standin&dash=overview&dv=${dv}&pv=2&from=${F}&to=${V}&v=${V}&k=7`;

const panel = (page: Page, id: string) => page.locator(`.board-grid [data-panel="${id}"]`);
const node = (page: Page, part: string) => page.locator(`.react-flow__node[data-id="${part}"]`);
const partButton = (page: Page, part: string) => node(page, part).locator("button");
const edge = (page: Page, key: string) => page.locator(`[data-edge="${key}"]`);
const figure = (page: Page, at: string) => page.locator(`[data-figure="${at}"]`);

const where = (url: URL) => url.searchParams.getAll("where").join(" ");

/**
 * The stand-in's answers: web answers 2.5 a second, 0.22 of them 5xx (8.8%), its p95 1.46 s; the
 * store 2.5 a second, and web asks it 2.5 a second; landing 1.2 items a second, curated has no
 * value at V's step, and output is at 0.
 */
const standin: Answerer = (url) => {
  const name = url.searchParams.get("name");
  if (url.pathname === "/v1/app/series") {
    if (url.searchParams.get("by") === "label.status") return seriesAnswer(url, [{ labels: { "label.status": "200" }, value: () => 2.28 }, { labels: { "label.status": "500" }, value: () => 0.22 }]);
    if (name === "standin_http_server_requests_total") return seriesAnswer(url, [{ value: () => (where(url).includes("=~5") ? 0.22 : 2.5) }]);
    if (name === "standin_http_server_request_duration_seconds") return seriesAnswer(url, [{ value: () => 1.46 }]);
    if (name === "standin_store_requests_total" || name === "standin_http_client_requests_total") return seriesAnswer(url, [{ value: () => 2.5 }]);
    if (name === "standin_stage_items_total") {
      const stage = where(url);
      return seriesAnswer(url, [{ value: () => (stage.includes("landing") ? 1.2 : stage.includes("curated") ? null : 0) }]);
    }
  }
  if (url.pathname === "/v1/app/logs/stats") return statsAnswer(url, [{ by: { "attr.route": "/a", "attr.geo.country.iso_code": "GB" }, values: { count: 30 } }]);
  if (url.pathname === "/v1/graph") return mapAnswer(url, [partState("web", "source"), partState("store", "source"), partState("landing", "none"), partState("curated", "none"), partState("output", "none")]);
  return undefined;
};

async function standinLanding(page: Page, context: Parameters<typeof serve>[0], also?: Answerer) {
  const made = boards({}, async (url, request) => (also ? await also(url, request) : undefined) ?? standin(url, request));
  await serve(context, made.api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt());
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  return made;
}

const workload = (name: string) => ({ authority: "cluster:lab", kind: "K8s", namespace: "shop", name });
/** A project of workload parts, one for each name, at versions 1 and 2. */
const workloads = (names: string[], more: unknown[] = []) => {
  const text = project("standin", "Stand-in", "overview", [...names.map((n) => ({ id: n, workload: workload(n) })), ...more]);
  return [text, text];
};
const drawingPanel = (options: unknown, queries: unknown[] = [], h = 10) => ({ id: "flow", type: "living-drawing", title: "Drawing", grid: { x: 0, y: 0, w: 24, h }, options, queries });

/** A world whose landing is the document given, of a project given as its texts. */
async function landingOf(page: Page, context: Parameters<typeof serve>[0], doc: string, projectTexts: string[] | null, also: Answerer) {
  const made = boards(projectTexts === null ? { dashboards: { standin: { overview: [doc] } } } : { projects: { standin: projectTexts }, dashboards: { standin: { overview: [doc] } } }, also);
  await serve(context, made.api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt(1));
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  return made;
}

/** Each dot's centre in the page, and how far it lies from its edge's path. */
async function dots(page: Page, key: string): Promise<{ x: number; y: number; off: number }[]> {
  return edge(page, key).evaluate((g) => {
    const path = g.querySelector("path.edge-line") as SVGPathElement;
    const pathM = path.getScreenCTM()!;
    const length = path.getTotalLength();
    const along: { x: number; y: number }[] = [];
    for (let i = 0; i <= 400; i++) along.push(new DOMPoint(path.getPointAtLength((i / 400) * length).x, path.getPointAtLength((i / 400) * length).y).matrixTransform(pathM));
    return [...g.querySelectorAll("circle.dot")].map((c) => {
      const circle = c as SVGCircleElement;
      const at = new DOMPoint(circle.cx.baseVal.value, circle.cy.baseVal.value).matrixTransform(circle.getScreenCTM()!);
      return { x: at.x, y: at.y, off: Math.min(...along.map((p) => Math.hypot(p.x - at.x, p.y - at.y))) };
    });
  });
}

test("each part is where the document places it, with its figures and health", async ({ page, context }) => {
  await standinLanding(page, context);
  // Where the document places them, in the flow's own coordinates.
  await expect(node(page, "web")).toHaveCSS("transform", "matrix(1, 0, 0, 1, 0, 60)");
  await expect(node(page, "landing")).toHaveCSS("transform", "matrix(1, 0, 0, 1, 400, 150)");
  expect(await node(page, "web").getAttribute("style")).toContain("translate(0px, 60px)");
  // web: its 5xx share large, its p95 small.
  await expect(figure(page, "flow/web/0")).toHaveText("8.8%");
  await expect(figure(page, "flow/web/0")).toHaveClass(/part-figure large/);
  await expect(figure(page, "flow/web/0")).toHaveAttribute("data-value", "0.088");
  await expect(figure(page, "flow/web/1")).toHaveText(/p95\s*1\.46 s/);
  await expect(figure(page, "flow/web/1")).toHaveClass(/part-figure small/);
  // Failing: its border is rose, with the failing icon.
  await expect(partButton(page, "web")).toHaveCSS("border-top-color", rgb(FAILING));
  await expect(partButton(page, "web")).toHaveAttribute("data-state", "failing");
  await expect(partButton(page, "web").locator(".state-icon[data-state=failing]")).toHaveCount(1);
  // The store's figure has tone traffic: violet. landing has no workload, threshold or tone: the rule's colour.
  await expect(partButton(page, "store")).toHaveCSS("border-top-color", rgb(TRAFFIC));
  await expect(partButton(page, "landing")).toHaveCSS("border-top-color", rgb(RULE));
  await expect(figure(page, "flow/landing/0")).toHaveText("1.20 items/s");
  expect(await violations(page)).toEqual([]);
});

test("a part or an edge with no evidence shows none", async ({ page, context }) => {
  const rateOf = (query: string) => ({ value: { query }, unit: "req/s" });
  const doc = dashboard("standin", "Evidence", [
    drawingPanel(
      {
        parts: [
          { part: "api", x: 0, y: 0 },
          { part: "db", x: 400, y: 0 },
          { part: "cache", x: 400, y: 200 },
          { part: "queue", x: 0, y: 200 },
        ],
        edges: [
          { from_part: "api", to_part: "db" },
          { from_part: "api", to_part: "cache", rate: rateOf("none") },
          { from_part: "api", to_part: "queue", rate: rateOf("zero") },
        ],
      },
      [
        { id: "none", kind: "app-series", name: "none_total", fn: "rate" },
        { id: "zero", kind: "app-series", name: "zero_total", fn: "rate" },
      ],
    ),
  ]);
  await landingOf(page, context, doc, workloads(["api", "db", "cache", "queue"]), (url) => {
    if (url.pathname === "/v1/app/series") return seriesAnswer(url, [{ value: () => (url.searchParams.get("name") === "zero_total" ? 0 : null) }]);
    if (url.pathname === "/v1/graph") return mapAnswer(url, [partState("api", "workload", "running"), partState("db", "workload", "gone", "no member at V"), partState("cache", "workload", "running"), partState("queue", "workload", "running")]);
    return undefined;
  });
  // A part with no figure: its name and its workload's state, and no number.
  await expect(partButton(page, "api")).toContainText("api");
  await expect(partButton(page, "api")).toContainText("running");
  await expect(partButton(page, "db")).toContainText("gone");
  for (const part of ["api", "db"]) expect(await partButton(page, part).innerText()).not.toMatch(/\d/);
  await expect(partButton(page, "db")).toHaveCSS("border-top-color", rgb(FAILING));
  // An edge with no rate has no dots.
  await expect(edge(page, "api>db")).toHaveCount(1);
  await expect(edge(page, "api>db").locator("circle.dot")).toHaveCount(0);
  // A rate with no value: no dots, and its why.
  await expect(edge(page, "api>cache").locator("circle.dot")).toHaveCount(0);
  await expect(edge(page, "api>cache")).toContainText("no value at V's step");
  // A rate of 0: no dots, and "0/s".
  await expect(edge(page, "api>queue").locator("circle.dot")).toHaveCount(0);
  await expect(edge(page, "api>queue").locator("text")).toHaveText("0/s");
  expect(await violations(page)).toEqual([]);
});

test("requests move along an edge with a rate", async ({ page, context }) => {
  expect(dotsOf(0.1).count).toBe(1);
  expect(dotsOf(0.1).seconds).toBeCloseTo(2.8808, 4);
  expect(dotsOf(2.5).count).toBe(2);
  expect(dotsOf(2.5).seconds).toBeCloseTo(1.9429, 4);
  expect(dotsOf(1000).count).toBe(8);
  expect(dotsOf(1000).seconds).toBeCloseTo(0.8, 4);
  await standinLanding(page, context);
  // web → store, at 2.5 a second: two dots, in the rate's tone.
  await expect(edge(page, "web>store").locator("circle.dot")).toHaveCount(2);
  await expect(edge(page, "web>store").locator("circle.dot").first()).toHaveAttribute("fill", TRAFFIC);
  const first = await dots(page, "web>store");
  await page.waitForTimeout(300);
  const second = await dots(page, "web>store");
  for (const [i, d] of first.entries()) {
    expect(Math.hypot(second[i].x - d.x, second[i].y - d.y), `dot ${i} moved`).toBeGreaterThanOrEqual(2);
    expect(d.off, `dot ${i} on its path`).toBeLessThanOrEqual(1.5);
    expect(second[i].off, `dot ${i} on its path`).toBeLessThanOrEqual(1.5);
  }
  // curated has no value at V: its edge carries none. output is at 0: none either.
  await expect(edge(page, "landing>curated").locator("circle.dot")).toHaveCount(0);
  await expect(edge(page, "curated>output").locator("circle.dot")).toHaveCount(0);
  await expect(edge(page, "web>landing").locator("circle.dot")).toHaveCount(dotsOf(1.2).count);
  expect(await violations(page)).toEqual([]);
});

const A = workload("a");
const B = workload("b");
const C = workload("c");
const D = workload("d");
const mapEdge = (client: unknown, server: unknown, connections: number, possible = 0, direction_known = true) => ({ client, client_container: null, server, server_container: null, connections, possible, class: "Ordinary", basis: "flows", direction_known });
const JOINED_EDGES = [
  mapEdge({ Workload: A }, { Workload: B }, 2),
  mapEdge({ Workload: A }, { Workload: B }, 1, 1),
  mapEdge({ Workload: C }, { Workload: A }, 1, 0, false),
  mapEdge({ Workload: A }, { Candidates: [B, C] }, 1),
  mapEdge({ Workload: A }, { Holders: [B, C] }, 1),
  mapEdge({ Workload: A }, { Workload: D }, 5),
];

test("the drawing asks its map in the first questions the board sends", async ({ page, context }) => {
  // Seven figures and the map are eight questions, and the board sends six at once: the map, which
  // the drawing needs before anything is drawn, is not left to wait for the first answers.
  const queries = Array.from({ length: 7 }, (_, i) => ({ id: `q${i}`, kind: "app-series", name: `m${i}`, fn: "rate" }));
  const doc = dashboard("standin", "First", [drawingPanel({ parts: [{ part: "a", x: 0, y: 0, figures: queries.map((q) => ({ value: { query: q.id }, unit: "req/s" })) }] }, queries)]);
  const made = await landingOf(page, context, doc, workloads(["a"]), (url) => {
    if (url.pathname === "/v1/graph") return mapAnswer(url, [partState("a", "workload", "running")]);
    if (url.pathname === "/v1/app/series") return seriesAnswer(url, [{ value: () => 1 }]);
    return undefined;
  });
  const asked = made.world.asked.filter((a) => a.url.pathname === "/v1/graph" || a.url.pathname === "/v1/app/series").map((a) => a.url.pathname);
  expect(asked).toHaveLength(8);
  expect(asked.indexOf("/v1/graph")).toBe(0);
});

test("the map's edges are joined as what they are", async ({ page, context }) => {
  const projectDoc = JSON.parse(workloads(["a", "b", "c", "d"])[0]) as Project;
  const at: PartsAt = { parts: [], edges: JOINED_EDGES as PartsAt["edges"], lookbackS: 300 };
  // d is a part of the project, not drawn here.
  expect(joined(at, projectDoc, ["a", "b", "c"])).toEqual({
    pairs: [
      { from: "a", to: "b", open: 3, possible: 1, directed: true },
      { from: "a", to: "c", open: 1, possible: 0, directed: false },
    ],
    unsure: new Map([["a", 2]]),
    left: 0,
  });
  const doc = dashboard("standin", "Joined", [
    drawingPanel({
      parts: [
        { part: "a", x: 0, y: 100 },
        { part: "b", x: 400, y: 0 },
        { part: "c", x: 400, y: 260 },
      ],
    }),
  ]);
  await landingOf(page, context, doc, workloads(["a", "b", "c", "d"]), (url) => {
    if (url.pathname === "/v1/graph") return mapAnswer(url, ["a", "b", "c", "d"].map((p) => partState(p, "workload", "running")), JOINED_EDGES);
    return undefined;
  });
  await expect(edge(page, "a>b")).toContainText("3 open, 1 possible, in the 5 minutes before V");
  await expect(edge(page, "a>b").locator(".arrow")).toHaveCount(1);
  await expect(edge(page, "a>c")).toContainText("direction not known");
  await expect(edge(page, "a>c").locator(".arrow")).toHaveCount(0);
  await expect(partButton(page, "a")).toContainText("2 connections whose other end is not certain");
  await expect(page.locator("[data-edge]")).toHaveCount(2);
  // None of the map's carries dots.
  await expect(page.locator("[data-edge] circle.dot")).toHaveCount(0);
  expect(await violations(page)).toEqual([]);
});

/** 200 workload parts, p0 to p199, on a grid; 400 edges of the document, i to i+1 and i to i+2, each with a rate of 3 a second. */
function many(): { doc: string; projectTexts: string[] } {
  const names = Array.from({ length: 200 }, (_, i) => `p${i}`);
  const parts = names.map((part, i) => ({ part, x: (i % 20) * 240, y: Math.floor(i / 20) * 160, figures: [{ value: { query: "rate" }, unit: "req/s", label: "requests a second", tone: "traffic" }] }));
  const edges = names.flatMap((_, i) => [1, 2].map((n) => ({ from_part: `p${i}`, to_part: `p${(i + n) % 200}`, rate: { value: { query: "rate" }, unit: "req/s", tone: "traffic" } })));
  const doc = dashboard("standin", "Many", [drawingPanel({ parts, edges }, [{ id: "rate", kind: "app-series", name: "requests_total", fn: "rate" }], 16)]);
  return { doc, projectTexts: workloads(names) };
}

/** 300 pairs the document does not list: i to i+3 with 10 + i connections, and i to i+4 with 1, for i below 100. */
const manyMapEdges = () => [
  ...Array.from({ length: 200 }, (_, i) => mapEdge({ Workload: workload(`p${i}`) }, { Workload: workload(`p${(i + 3) % 200}`) }, 10 + i)),
  ...Array.from({ length: 100 }, (_, i) => mapEdge({ Workload: workload(`p${i}`) }, { Workload: workload(`p${(i + 4) % 200}`) }, 1)),
];

test("a connection the document does not list is drawn quietly, within a bound", async ({ page, context }) => {
  const { doc, projectTexts } = many();
  await landingOf(page, context, doc, projectTexts, (url) => {
    if (url.pathname === "/v1/app/series") return seriesAnswer(url, [{ value: () => 3 }]);
    if (url.pathname === "/v1/graph") return mapAnswer(url, [], manyMapEdges());
    return undefined;
  });
  await expect(page.locator("[data-edge]")).toHaveCount(500);
  await expect(page.locator("[data-edge].from-map")).toHaveCount(100);
  // The hundred with most connections: i + 3 for i from 100 to 199.
  await expect(edge(page, "p199>p2")).toHaveClass(/from-map/);
  await expect(edge(page, "p100>p103")).toHaveClass(/from-map/);
  await expect(edge(page, "p99>p102")).toHaveCount(0);
  await expect(panel(page, "flow")).toContainText("200 more connections between parts are not drawn");
  await expect(page.locator("[data-edge].from-map circle.dot")).toHaveCount(0);
  await expect(page.locator("[data-edge].from-document circle.dot")).toHaveCount(400 * dotsOf(3).count);
  expect(await violations(page)).toEqual([]);
});

test("edges a host cannot see are said", async ({ page, context }) => {
  const doc = dashboard("standin", "Unseen", [drawingPanel({ parts: [{ part: "a", x: 0, y: 0 }, { part: "b", x: 400, y: 0 }] })]);
  await landingOf(page, context, doc, workloads(["a", "b"]), (url) => (url.pathname === "/v1/graph" ? mapAnswer(url, [partState("a", "workload", "running", null, "not seen"), partState("b", "workload", "running", null, "partly seen")]) : undefined));
  await expect(partButton(page, "a")).toContainText("its hosts cannot see all of its connections");
  await expect(partButton(page, "b")).toContainText("its hosts cannot see all of its connections");
  expect(await violations(page)).toEqual([]);
});

test("a part opens its panels beside the board", async ({ page, context }) => {
  const { world } = await standinLanding(page, context);
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(7);
  const asked = world.asked.length;
  await partButton(page, "web").click();
  const drawer = page.getByRole("complementary", { name: /web/ });
  await expect(drawer).toBeVisible();
  await expect(drawer.locator("[data-panel]")).toHaveCount(2);
  await expect(drawer.locator('[data-panel="answered"]')).toHaveAttribute("data-drawn", "yes");
  await expect(drawer.locator('[data-panel="routes"]')).toHaveAttribute("data-drawn", "yes");
  await expect(drawer.locator('[data-panel="answered"]')).toContainText("Answered, by status");
  await page.waitForTimeout(200);
  // Each from its own snapshot, already answered: nothing new is asked.
  expect(world.asked.slice(asked).map((a) => a.url.pathname)).toEqual([]);
  await page.keyboard.press("Escape");
  await expect(drawer).toHaveCount(0);
  await expect(partButton(page, "web")).toBeFocused();
  expect(await violations(page)).toEqual([]);
});

test("a panel the page does not draw is never mounted in the drawer", async ({ page, context }) => {
  const doc = dashboard("standin", "Undrawn", [
    drawingPanel({ parts: [{ part: "a", x: 0, y: 0, opens: ["custom", "rows"] }] }),
    { id: "custom", type: "sankey", title: "Custom", grid: { x: 0, y: 10, w: 6, h: 4 }, options: { html: '<p id="planted">x</p><script>window.planted = 1</script>' } },
    { id: "rows", type: "pivot", title: "Rows", grid: { x: 6, y: 10, w: 6, h: 4 }, options: { query: "q" }, queries: [{ id: "q", kind: "app-logs" }] },
  ]);
  const { world } = await landingOf(page, context, doc, workloads(["a"]), (url) => (url.pathname === "/v1/graph" ? mapAnswer(url, [partState("a", "workload", "running")]) : undefined));
  await partButton(page, "a").click();
  const drawer = page.getByRole("complementary", { name: /a/ });
  await expect(drawer.locator('[data-panel="custom"]')).toContainText("This page does not draw sankey panels yet. The panel is kept in the document as it is.");
  await expect(drawer.locator('[data-panel="rows"]')).toContainText("This page does not draw pivot panels yet.");
  await expect(page.locator("#planted")).toHaveCount(0);
  await expect(page.locator("iframe")).toHaveCount(0);
  expect(await page.evaluate(() => (window as unknown as { planted?: unknown }).planted)).toBeUndefined();
  expect(world.of("/v1/app/logs")).toEqual([]);
  expect(await violations(page)).toEqual([]);
});

/** The flow's viewport, as React Flow transforms it. */
const viewport = (page: Page) => panel(page, "flow").locator(".react-flow__viewport").evaluate((v) => getComputedStyle(v).transform);
/** The flow's zoom: its viewport's scale. */
const zoomOf = async (page: Page) => Number(/^matrix\(([^,]+),/.exec(await viewport(page))?.[1] ?? "1");
/** How much of the stage the parts take: the box round them, against the stage's width and height. */
async function filled(page: Page) {
  const stage = (await panel(page, "flow").locator(".react-flow").boundingBox())!;
  const boxes = await panel(page, "flow").locator(".react-flow__node").evaluateAll((els) => els.map((e) => e.getBoundingClientRect()).map((r) => [r.left, r.top, r.right, r.bottom]));
  const [left, top, right, bottom] = [Math.min(...boxes.map((b) => b[0])), Math.min(...boxes.map((b) => b[1])), Math.max(...boxes.map((b) => b[2])), Math.max(...boxes.map((b) => b[3]))];
  return { width: (right - left) / stage.width, height: (bottom - top) / stage.height };
}

test("the drawing is fitted to fill its stage", async ({ page, context }) => {
  // Two parts side by side: a small drawing on a wide stage is drawn up to 1.6 times its size.
  const doc = dashboard("standin", "Two", [drawingPanel({ parts: [{ part: "web", x: 0, y: 0, figures: [] }, { part: "store", x: 300, y: 0, figures: [] }] }, [], 8)]);
  await landingOf(page, context, doc, null, standin);
  // The view settles once the parts are measured.
  await expect.poll(() => zoomOf(page)).toBeGreaterThanOrEqual(1.55);
  expect((await filled(page)).width).toBeGreaterThanOrEqual(0.5);
  const fill = await filled(page);
  expect(fill.width, "inside the stage's width").toBeLessThanOrEqual(1);
  expect(fill.height, "inside the stage's height").toBeLessThanOrEqual(1);
  expect(await violations(page)).toEqual([]);
});

test("on a phone, the drawing is never fitted smaller than a card's text at 11 px, and the stage pans", async ({ page, context }) => {
  const made = boards({}, standin);
  await serve(context, made.api);
  await page.setViewportSize({ width: 390, height: 844 });
  await open(page, heldAt());
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  await expect(partButton(page, "web")).toBeVisible();
  await expect.poll(() => zoomOf(page)).toBeGreaterThanOrEqual(1);
  // A card's smallest text, as shown.
  const label = node(page, "web").locator(".part-label").first();
  const size = await label.evaluate((e) => parseFloat(getComputedStyle(e).fontSize));
  expect(size * (await zoomOf(page)), "a label's size on screen").toBeGreaterThanOrEqual(11);
  // Fit keeps the floor too, and the stage pans to what it does not show.
  await panel(page, "flow").getByRole("button", { name: "Fit" }).click();
  await expect.poll(() => zoomOf(page)).toBeGreaterThanOrEqual(1);
  const at = await viewport(page);
  const pane = (await panel(page, "flow").locator(".react-flow__pane").boundingBox())!;
  await page.mouse.move(pane.x + pane.width * 0.7, pane.y + pane.height - 30);
  await page.mouse.down();
  await page.mouse.move(pane.x + 20, pane.y + pane.height - 30, { steps: 5 });
  await page.mouse.up();
  await expect.poll(() => viewport(page)).not.toBe(at);
  expect(await violations(page)).toEqual([]);
});

test("motion stops when it is asked for, while the page is open", async ({ page, context }) => {
  await standinLanding(page, context);
  await expect(edge(page, "web>store").locator("circle.dot")).toHaveCount(2);
  await page.emulateMedia({ reducedMotion: "reduce" });
  // No dot moves, and each edge with a rate says it in words.
  await expect(edge(page, "web>store").locator("text")).toHaveText("2.50/s");
  const first = await dots(page, "web>store");
  await page.waitForTimeout(300);
  expect(await dots(page, "web>store")).toEqual(first);
  for (const d of first) expect(d.off).toBeLessThanOrEqual(1.5);
  await expect(edge(page, "web>landing").locator("text")).toHaveText("1.20 items/s");
  await expect(edge(page, "curated>output").locator("text")).toHaveText("0/s");
  // The view jumps: zoomed in, then fitted, each at once.
  const fitted = await viewport(page);
  await panel(page, "flow").getByRole("button", { name: "Zoom in" }).click();
  const zoomed = await viewport(page);
  expect(zoomed).not.toBe(fitted);
  await page.waitForTimeout(50);
  expect(await viewport(page)).toBe(zoomed);
  await panel(page, "flow").getByRole("button", { name: "Fit" }).click();
  await expect.poll(() => viewport(page), { intervals: [10] }).not.toBe(zoomed);
  const back = await viewport(page);
  await page.waitForTimeout(50);
  expect(await viewport(page)).toBe(back);
  // Nothing of the board animates.
  const running = await page.evaluate(() => document.getAnimations().filter((a) => a.playState === "running" && a.effect instanceof KeyframeEffect && a.effect.target instanceof Element && a.effect.target.closest("main.board") !== null).length);
  expect(running).toBe(0);
  expect(await violations(page)).toEqual([]);
});

test("parts are read by keyboard", async ({ page, context }) => {
  await standinLanding(page, context);
  await expect(partButton(page, "web")).toHaveAccessibleName("web: failing, 8.8% failed with 5xx (failing, over 5.0%), p95 1.46 s (slow, over 1.00 s). Opens Answered, by status, and Lines by route.");
  await expect(partButton(page, "store")).toHaveAccessibleName("store: 2.50/s requests a second.");
  await expect(partButton(page, "curated")).toHaveAccessibleName("Curated: items a second: no value at V's step.");
  // Tab reaches each part in turn, in the document's order.
  await partButton(page, "web").focus();
  for (const part of ["store", "landing", "curated", "output"]) {
    await page.keyboard.press("Tab");
    await expect(partButton(page, part)).toBeFocused();
  }
  // Enter opens what web opens.
  await partButton(page, "web").focus();
  await page.keyboard.press("Enter");
  await expect(page.getByRole("complementary", { name: /web/ }).locator("[data-panel]")).toHaveCount(2);
  expect(await violations(page)).toEqual([]);
});

test("two hundred parts and four hundred edges are drawn within a second", async ({ page, context }) => {
  const { doc, projectTexts } = many();
  let answered = 0;
  const made = boards({ projects: { standin: projectTexts }, dashboards: { standin: { overview: [doc] } } }, (url) => {
    if (url.pathname === "/v1/app/series") {
      answered = Math.max(answered, Date.now());
      return seriesAnswer(url, [{ value: () => 3 }]);
    }
    if (url.pathname === "/v1/graph") {
      answered = Math.max(answered, Date.now());
      return mapAnswer(url, [], manyMapEdges());
    }
    return undefined;
  });
  await serve(context, made.api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt(1));
  await page.waitForFunction(() => document.querySelectorAll(".react-flow__node button").length === 200 && document.querySelectorAll("[data-edge]").length === 500, null, { polling: 16 });
  const drawn = await page.evaluate(() => Date.now());
  expect(drawn - answered).toBeLessThan(1000);
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  // It pans and zooms.
  const at = await viewport(page);
  await panel(page, "flow").getByRole("button", { name: "Zoom in" }).click();
  await expect.poll(() => viewport(page)).not.toBe(at);
  const zoomed = await viewport(page);
  const pane = (await panel(page, "flow").locator(".react-flow__pane").boundingBox())!;
  await page.mouse.move(pane.x + 30, pane.y + 30);
  await page.mouse.down();
  await page.mouse.move(pane.x + 130, pane.y + 90, { steps: 5 });
  await page.mouse.up();
  await expect.poll(() => viewport(page)).not.toBe(zoomed);
  // Every part is reachable by Tab.
  await partButton(page, "p0").focus();
  for (let i = 1; i < 200; i++) {
    await page.keyboard.press("Tab");
    expect(await page.evaluate(() => document.activeElement?.closest(".react-flow__node")?.getAttribute("data-id"))).toBe(`p${i}`);
  }
  expect(await violations(page)).toEqual([]);
});

test("the stand-in's landing has no serious accessibility violations", async ({ page, context }) => {
  await standinLanding(page, context);
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(7);
  const found = await new AxeBuilder({ page }).analyze();
  const serious = found.violations.filter((v) => v.impact === "serious" || v.impact === "critical");
  expect(serious.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).join(", ")}`)).toEqual([]);
  // With the drawer open too.
  await partButton(page, "web").click();
  await expect(page.getByRole("complementary", { name: /web/ }).locator("[data-panel][data-drawn=yes]")).toHaveCount(2);
  // Once the drawer and its panels have faded in: contrast is read at rest.
  await page.waitForFunction(() => document.getAnimations().every((a) => a.playState !== "running" || !(a instanceof CSSAnimation)));
  const open = await new AxeBuilder({ page }).analyze();
  expect(open.violations.filter((v) => v.impact === "serious" || v.impact === "critical").map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).join(", ")}`)).toEqual([]);
  expect(await violations(page)).toEqual([]);
});
