import { expect, test, type Locator, type Page } from "@playwright/test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { parseTree, sameTree, type Tree } from "../src/dash/lossless";
import { SCHEMAS } from "../src/dash/schemas.gen";
import { boards, dashboard, mapAnswer, partState, project, seriesAnswer, stat, statsAnswer, type Asked, type BoardWorld } from "./boards";
import { ALPHA, HOUR, MINUTE, SECOND, open, serve, violations, type Answerer } from "./mock";

// A panel with "drawer": true is never on the grid: it opens
// beside the board from a part, a row or a line, as wide and as high as its grid's w and h, and is
// asked only then. Its problem is said above the grid, and in edit mode a row under the grid lists
// the drawer's panels, each opening the side editor. A part that reads rows links into Explore,
// with the board's held times and pv. And the generator's landing opens its drawer as it should.
test.use({ timezoneId: "UTC", viewport: { width: 1280, height: 800 } });

const V = 1_800_000_000_000_000_000n + 21_731n * SECOND;
const F = V - HOUR;
const HELD = `from=${F}&to=${V}&v=${V}&k=7`;
const AT = `?view=board&project=orchard&dash=drawer&dv=1&pv=1&${HELD}`;
const DOC = "/v1/projects/orchard/dashboards/drawer";
const PANELS = SCHEMAS["infrensic.dashboard/1"].panels as Record<string, { title: string }>;
const id = (n: number) => `${n.toString(16).padStart(2, "0")}${"c0ffee".repeat(5)}`;

const BACKEND = { authority: `host:${ALPHA}`, kind: "K8s", namespace: "orchard", name: "backend" };
const PROJECT = project("orchard", "Orchard", "overview", [{ id: "backend", workload: BACKEND }, { id: "frontend", source: { "service.name": "orchard-front" } }, { id: "people", title: "People" }]);

const TRACE_VAR = { name: "trace", title: "Request", query: { kind: "log-values", field: "trace_id", part: "backend" } };
const FLOW = {
  id: "flow",
  type: "living-drawing",
  title: "Orchard",
  grid: { x: 0, y: 0, w: 24, h: 8 },
  options: {
    parts: [
      { part: "people", x: 0, y: 60 },
      { part: "backend", x: 600, y: 0, figures: [{ value: { query: "rate" }, unit: "req/s", label: "requests a second" }], opens: ["backend-lines", "answered"] },
      { part: "frontend", x: 600, y: 160, opens: ["answered"] },
    ],
  },
  queries: [{ id: "rate", kind: "app-series", name: "requests_total", fn: "rate", part: "backend" }],
};
const ANSWERED = stat("answered", { x: 0, y: 8, w: 8, h: 6 }, { title: "Answered" });
const SLOWEST = { id: "slowest-requests", type: "table", title: "Slowest requests", grid: { x: 8, y: 8, w: 16, h: 6 }, options: { opens: ["request"] }, queries: [{ id: "slowest", kind: "traces", order: "duration", limit: 20, part: "backend" }] };
const REQUEST = { id: "request", type: "trace", title: "The request", drawer: true, grid: { x: 0, y: 0, w: 12, h: 10 }, queries: [{ id: "trace", kind: "trace", trace_id: "$trace" }] };
const LINES = { id: "backend-lines", type: "logs", title: "Lines of backend", drawer: true, grid: { x: 0, y: 0, w: 12, h: 12 }, options: { fields: ["attr.route", "attr.duration_ms"] }, queries: [{ id: "lines", kind: "app-logs", part: "backend", limit: 200 }] };
const DRAWER = dashboard("orchard", "Drawer", [FLOW, ANSWERED, SLOWEST, REQUEST, LINES], { variables: [TRACE_VAR] });

const of = (url: URL) => ({ k: BigInt(url.searchParams.get("k")!), from: BigInt(url.searchParams.get("from")!), to: BigInt(url.searchParams.get("to")!), ...(url.searchParams.get("project") ? { project: { name: url.searchParams.get("project"), version: BigInt(url.searchParams.get("project_version") ?? "1") } } : {}) });
const trace = (n: number, ms: number) => ({ trace_id: id(n), start_ns: F + BigInt(n) * MINUTE, root_name: `GET /api/${n}`, root_service: "orchard-api", root_duration_ns: Math.round(ms * 1e6), spans: 2, errors: 0, missing_root: false });
const line = (i: number) => ({ time_ns: F + BigInt(i) * SECOND, severity: "INFO", service: "orchard-api", body: `request ${i} completed`, attrs: { route: "/api/orders", duration_ms: String(10 + i) }, resource: { "service.name": "orchard-api" }, trace_id: id(i), span_id: "00f067aa0ba902b7", k: 7, ordinal: i, source_id: "1" });
const spans = (url: URL) => {
  const t = url.pathname.split("/").pop()!;
  const span = (s: string, parent: string, name: string, at: number, took: number) => ({ trace_id: t, span_id: s, parent_span_id: parent, name, kind: "server", service: "orchard-api", start_ns: F + BigInt(at) * 1_000_000n, duration_ns: BigInt(took) * 1_000_000n, status: "ok", status_message: "", attrs: {}, events: [] });
  const q = url.searchParams;
  return { k: BigInt(q.get("k")!), project: { name: q.get("project"), version: BigInt(q.get("project_version")!) }, trace_id: t, available_from: 0, missing_root: false, spans: [span("a000000000000001", "", "GET /api/orders", 0, 420), span("a000000000000002", "a000000000000001", "SELECT orders", 30, 120)], ties: [] };
};

/** The answers of a board of orchard's parts: its map, its traces, one trace, its lines and their values. */
const answers: Answerer = (url) => {
  const q = url.searchParams;
  if (url.pathname.startsWith("/v1/app/traces/")) return spans(url);
  switch (url.pathname) {
    case "/v1/graph":
      return mapAnswer(url, [partState("backend", "workload", "running"), partState("frontend", "source"), partState("people", "none")]);
    case "/v1/app/traces":
      return { ...of(url), available_from: 0, order: q.get("order") ?? "newest", traces: [trace(3, 1482), trace(7, 312)], truncated: false, ties: [], note: "" };
    case "/v1/app/logs":
      return { ...of(url), available_from: 0, lines: [line(9), line(8), line(7)], cursor: null, ties: [] };
    case "/v1/app/logs/values":
      return { ...of(url), available_from: 0, field: q.get("field"), values: [{ value: id(3), count: 1 }], truncated: false, ties: [] };
    case "/v1/app/series":
      return seriesAnswer(url, [{ value: () => 6.4 }]);
    case "/v1/app/logs/stats":
      return statsAnswer(url, [{ values: { count: 9120 } }]);
    default:
      return undefined;
  }
};

async function board(page: Page, context: Parameters<typeof serve>[0], text = DRAWER, at = AT, check?: BoardWorld["check"]) {
  const made = boards({ projects: { orchard: [PROJECT] }, dashboards: { orchard: { overview: [dashboard("orchard", "Landing")], drawer: [text] } } }, answers);
  if (check) made.world.check = check;
  await serve(context, made.api);
  await open(page, at);
  return made.world;
}

const grid = (page: Page) => page.locator(".board-grid");
const onGrid = (page: Page, pid: string) => grid(page).locator(`section.panel-frame[data-panel="${pid}"]`);
const drawer = (page: Page) => page.locator("aside.drawer");
const inDrawer = (page: Page, pid: string) => drawer(page).locator(`section.panel-frame[data-panel="${pid}"]`);
const part = (page: Page, pid: string) => onGrid(page, "flow").locator(`.react-flow__node[data-id="${pid}"] button`);
const button = (page: Page, name: string | RegExp) => page.getByRole("button", { name, exact: typeof name === "string" });
const editor = (page: Page) => page.locator("aside.editor");
const puts = (world: BoardWorld): Asked[] => world.of(DOC).filter((a) => a.method === "PUT");
const treeOf = (t: string): Tree => (parseTree(t) as { tree: Tree }).tree;
const asked = (world: BoardWorld, path: RegExp) => world.asked.filter((a) => path.test(a.url.pathname)).length;
const search = (page: Page) => new URL(page.url()).search;

/** A picture once the drawer has come in: its opening is 180 ms of motion. */
async function shot(page: Page, path: string) {
  if ((await drawer(page).count()) > 0) await drawer(page).evaluate((el) => Promise.all(el.getAnimations().map((a) => a.finished)));
  await page.screenshot({ path });
}

/** A panel's height on the grid, and in the drawer: rows of 30 px, 12 px between them. */
const heightOf = (h: number) => h * 30 + (h - 1) * 12;
const near = (a: number, b: number, what: string) => expect(Math.abs(a - b), `${what}: ${a} against ${b}`).toBeLessThanOrEqual(4);

/** What the drawer shows fills it: each cell its panel's height, each frame its cell, the cells the drawer's width less its padding. */
async function fills(page: Page, cell: Locator, h: number) {
  const box = (await drawer(page).boundingBox())!;
  const c = (await cell.boundingBox())!;
  const frame = (await cell.locator("section.panel-frame").boundingBox())!;
  near(c.height, heightOf(h), "the cell is its panel's h");
  near(c.width, box.width - 32, "the cell is the drawer's width");
  near(frame.width, c.width, "the frame fills its cell across");
  near(frame.height, c.height, "the frame fills its cell down");
}

for (const [width, height] of [
  [1280, 800],
  [390, 844],
] as const) {
  test(`a drawer panel is not on the grid, and opens from a part and from a row at its size: ${width}x${height}`, async ({ page, context }, info) => {
    await page.setViewportSize({ width, height });
    const world = await board(page, context);
    await expect(onGrid(page, "slowest-requests")).toHaveAttribute("data-drawn", "yes");
    await expect(onGrid(page, "flow")).toHaveAttribute("data-drawn", "yes");
    // Three panels on the grid; the drawer's two are not, and nothing of them is asked.
    await expect(grid(page).locator("section.panel-frame[data-panel]")).toHaveCount(3);
    await expect(page.locator('[data-panel="request"], [data-panel="backend-lines"]')).toHaveCount(0);
    expect(asked(world, /^\/v1\/app\/(logs|traces\/.+)$/)).toBe(0);

    // From a part: its lines, then a panel of the grid it names, each drawn in the drawer. On a
    // phone the stage pans and the card may be outside it: it is opened from the keyboard.
    if (width < 600) {
      await part(page, "backend").focus();
      await page.keyboard.press("Enter");
    } else await part(page, "backend").click();
    await expect(drawer(page)).toHaveAttribute("aria-label", "Panels of backend");
    await expect(inDrawer(page, "backend-lines")).toHaveAttribute("data-drawn", "yes");
    await expect(inDrawer(page, "answered")).toHaveAttribute("data-drawn", "yes");
    await expect(drawer(page).locator(".drawer-cell")).toHaveCount(2);
    await expect(inDrawer(page, "backend-lines").locator(".logs-line")).toHaveCount(3);
    expect(world.of("/v1/app/logs").every((a) => a.url.searchParams.get("part") === "backend" && a.url.searchParams.get("k") === "7")).toBe(true);
    // As wide as the lines' 12 columns of the grid, at most the window; each panel at its height.
    const box = (await drawer(page).boundingBox())!;
    const g = (await grid(page).boundingBox())!;
    const column = (g.width - 32 - 23 * 12) / 24;
    near(box.width, Math.min(Math.max(420, Math.round(12 * column + 11 * 12 + 32)), width * 0.94), "the drawer's width");
    await fills(page, drawer(page).locator('[data-drawer-cell="backend-lines"]'), 12);
    await fills(page, drawer(page).locator('[data-drawer-cell="answered"]'), 6);
    await shot(page, info.outputPath(`drawer-part-${width}.png`));
    await page.keyboard.press("Escape");
    await expect(drawer(page)).toHaveCount(0);

    // From a row: the slowest request's waterfall, its trace the row's.
    const row = onGrid(page, "slowest-requests").locator("tbody tr").first();
    await row.click();
    await expect.poll(() => new URL(page.url()).searchParams.get("var.trace")).toBe(id(3));
    await expect(inDrawer(page, "request")).toHaveAttribute("data-drawn", "yes");
    await expect(inDrawer(page, "request").locator(".waterfall > li")).toHaveCount(2);
    expect(world.of(`/v1/app/traces/${id(3)}`).length).toBeGreaterThan(0);
    await fills(page, drawer(page).locator('[data-drawer-cell="request"]'), 10);
    await shot(page, info.outputPath(`drawer-row-${width}.png`));
    expect(await violations(page)).toEqual([]);
  });
}

test("the bar offers a variable only a panel on the grid reads: one read only in the drawer is set by what opens it", async ({ page, context }) => {
  // The generated landing's case: $trace is read by the drawer's request alone.
  const ROUTE = { name: "route", title: "Route", query: { kind: "log-values", field: "attr.route", part: "backend" } };
  const routed = stat("routed", { x: 0, y: 14, w: 8, h: 4 }, { title: "Routed", queries: [{ id: "q", kind: "app-series", name: "requests_total", fn: "rate", where: ["label.route=$route"] }] });
  const text = dashboard("orchard", "Drawer", [FLOW, ANSWERED, SLOWEST, routed, REQUEST, LINES], { variables: [TRACE_VAR, ROUTE] });
  await board(page, context, text);
  await expect(onGrid(page, "slowest-requests")).toHaveAttribute("data-drawn", "yes");
  await expect(page.getByTestId("variable-route")).toBeVisible();
  await expect(page.getByTestId("variable-trace")).toHaveCount(0);
  // The drawer's request still reads the trace its row sets.
  await onGrid(page, "slowest-requests").locator("tbody tr").first().click();
  await expect(inDrawer(page, "request")).toHaveAttribute("data-drawn", "yes");
  await expect(page.getByTestId("variable-trace")).toHaveCount(0);
});

test("a line drawn in the drawer opens the drawer panel its logs panel names, as a line on the grid would", async ({ page, context }) => {
  // The check and the generator accept a drawer panel only another drawer panel opens (schema.rs's reached_by).
  const text = dashboard("orchard", "Drawer", [FLOW, ANSWERED, SLOWEST, REQUEST, { ...LINES, options: { ...LINES.options, opens: ["request"] } }], { variables: [TRACE_VAR] });
  const world = await board(page, context, text);
  await expect(onGrid(page, "flow")).toHaveAttribute("data-drawn", "yes");
  await part(page, "backend").click();
  await expect(inDrawer(page, "backend-lines").locator(".logs-line")).toHaveCount(3);
  await inDrawer(page, "backend-lines").locator(".logs-line").nth(1).click();
  await expect.poll(() => new URL(page.url()).searchParams.get("var.trace")).toBe(id(8));
  await expect(inDrawer(page, "request")).toHaveAttribute("data-drawn", "yes");
  await expect(inDrawer(page, "request").locator(".waterfall > li")).toHaveCount(2);
  expect(world.of(`/v1/app/traces/${id(8)}`).length).toBeGreaterThan(0);
});

test("a drawer panel nothing opens is said above the grid, by name, and in edit mode under it", async ({ page, context }) => {
  const why = "panel backend-lines is in the drawer and nothing opens it: name it in a part's, a table's or a logs panel's opens";
  const alone = dashboard("orchard", "Drawer", [{ ...FLOW, options: { parts: FLOW.options.parts.map((p) => ({ ...p, opens: p.part === "backend" ? ["answered"] : p.opens })) } }, ANSWERED, SLOWEST, REQUEST, LINES], { variables: [TRACE_VAR] });
  await board(page, context, alone, AT, () => [{ at: "/panels/4/drawer", why }]);
  const said = page.locator('.board-problems li[data-drawer-problem="backend-lines"]');
  await expect(said).toHaveText(`Lines of backend, in the drawer: ${why} (/panels/4/drawer)`);
  // The grid's panels say nothing of it.
  await expect(onGrid(page, "flow")).toHaveAttribute("data-drawn", "yes");
  await expect(page.locator(".panel-problems")).toHaveCount(0);
  // In edit mode: the row under the grid names both, what opens each, and the problem.
  await button(page, "Edit").click();
  const row = page.getByRole("region", { name: "Panels in the drawer" });
  await expect(row.locator("[data-drawer-panel]")).toHaveCount(2);
  await expect(row.locator('[data-drawer-panel="request"]')).toContainText(`The request${PANELS.trace.title}, 12 by 10Opened by Slowest requests`);
  await expect(row.locator('[data-drawer-panel="backend-lines"]')).toContainText(`Lines of backend${PANELS.logs.title}, 12 by 12Nothing opens it`);
  await expect(row.locator('[data-drawer-panel="backend-lines"] .drawer-row-problem')).toHaveText(why);
  // It fills the grid's width, less the grid's padding.
  const g = (await grid(page).boundingBox())!;
  const r = (await row.boundingBox())!;
  near(r.width, g.width - 32, "the drawer's row across the grid");
  expect(await violations(page)).toEqual([]);
});

/** `text` with `from` replaced by `to`, exactly once. */
function once(text: string, from: string, to: string): string {
  expect(text.split(from).length - 1, from).toBe(1);
  return text.replace(from, to);
}

test("a drawer panel edited in the side editor and in JSON saves one document", async ({ page, context }, info) => {
  const expected = treeOf(dashboard("orchard", "Drawer", [FLOW, ANSWERED, SLOWEST, REQUEST, { ...LINES, title: "The backend's lines", grid: { ...LINES.grid, h: 14 } }], { variables: [TRACE_VAR] }));
  // By hand: the drawer's row opens the side editor, which edits its size there, not a place.
  let world = await board(page, context);
  await expect(onGrid(page, "flow")).toHaveAttribute("data-drawn", "yes");
  await button(page, "Edit").click();
  await page.locator('[data-drawer-panel="backend-lines"]').click();
  await expect(editor(page)).toHaveAttribute("data-panel", "backend-lines");
  const place = editor(page).getByRole("region", { name: "In the drawer" });
  await expect(place).toContainText("Opened by backend.");
  await expect(place.getByLabel("x")).toHaveCount(0);
  await expect(editor(page).getByRole("region", { name: "Place on the grid" })).toHaveCount(0);
  await editor(page).getByLabel("Title").fill("The backend's lines");
  await place.getByLabel("h").fill("14");
  await page.locator('[data-drawer-panel="backend-lines"]').click();
  await expect(page.locator('[data-drawer-panel="backend-lines"]')).toContainText(`${PANELS.logs.title}, 12 by 14`);
  await shot(page, info.outputPath("drawer-editor.png"));
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  expect(sameTree(treeOf(puts(world)[0].body!), expected), puts(world)[0].body!).toBe(true);
  // Nothing of the grid moved: a drawer panel's x and y are as written, and no other panel's changed.
  expect(puts(world)[0].body!.split('"drawer": true').length - 1).toBe(2);

  // By JSON: the same change, typed.
  world = await board(page, context);
  await expect(onGrid(page, "flow")).toHaveAttribute("data-drawn", "yes");
  await button(page, "{ } JSON").click();
  const text = page.locator("aside.json-pane").getByRole("textbox", { name: "The dashboard's JSON" });
  await expect(text).toHaveValue(DRAWER);
  let typed = once(DRAWER, '"title": "Lines of backend"', '"title": "The backend\'s lines"');
  typed = once(typed, '"w": 12,\n        "h": 12\n', '"w": 12,\n        "h": 14\n');
  await text.fill(typed);
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  expect(puts(world)[0].body).toBe(typed);
  expect(sameTree(treeOf(puts(world)[0].body!), expected)).toBe(true);
  expect(await violations(page)).toEqual([]);
});

test("a panel moves between the grid and the drawer as one change, and back gives the document of before byte for byte", async ({ page, context }) => {
  const world = await board(page, context);
  await expect(onGrid(page, "answered")).toHaveAttribute("data-drawn", "yes");
  await button(page, "Edit").click();
  await onGrid(page, "answered").locator(".panel-grip").click();
  await editor(page).getByRole("button", { name: "Put it in the drawer" }).click();
  await expect(onGrid(page, "answered")).toHaveCount(0);
  await expect(page.locator('[data-drawer-panel="answered"]')).toBeVisible();
  await expect(editor(page).getByRole("region", { name: "In the drawer" })).toBeVisible();
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  // One change: the panel says drawer, and nothing else of the document moved, its grid included.
  const moved = treeOf(dashboard("orchard", "Drawer", [FLOW, { ...(ANSWERED as object), drawer: true }, SLOWEST, REQUEST, LINES], { variables: [TRACE_VAR] }));
  expect(sameTree(treeOf(puts(world)[0].body!), moved), puts(world)[0].body!).toBe(true);
  // And back, from the drawer's row: at the grid's first free place for its size, which is where it was.
  await expect(page.locator(".board-bar")).toContainText("Saved as version 2");
  await button(page, "Edit").click();
  await page.locator('[data-drawer-panel="answered"]').click();
  await editor(page).getByRole("button", { name: "Put it on the grid" }).click();
  await expect(onGrid(page, "answered")).toBeVisible();
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(2);
  expect(puts(world)[1].body).toBe(DRAWER);
  expect(await violations(page)).toEqual([]);
});

test('"+ Panel" puts a trace in the drawer and a stat on the grid, and each at the other place when asked', async ({ page, context }) => {
  const world = await board(page, context);
  await expect(onGrid(page, "flow")).toHaveAttribute("data-drawn", "yes");
  const adding = page.getByRole("dialog", { name: "Add a panel" });
  const add = async (name: RegExp | string) => {
    await button(page, "+ Panel").click();
    await adding.getByRole("button", { name }).click();
  };
  // Each type says where it goes; a trace, which waits for a row's trace, in the drawer.
  await button(page, "+ Panel").click();
  await expect(adding.locator('li[data-type="trace"] > button[data-place="drawer"] .add-panel-place')).toHaveText("Goes in the drawer");
  await expect(adding.locator('li[data-type="stat"] > button[data-place="grid"] .add-panel-place')).toHaveText("Goes on the grid");
  await adding.getByRole("button", { name: "Close" }).click();
  await add(new RegExp(`^${PANELS.trace.title}`));
  await expect(editor(page)).toHaveAttribute("data-panel", "trace");
  await expect(editor(page).getByRole("region", { name: "In the drawer" })).toBeVisible();
  await expect(page.locator('[data-drawer-panel="trace"]')).toBeVisible();
  await add(`On the grid: ${PANELS.trace.title}`);
  await expect(onGrid(page, "trace-2")).toBeVisible();
  await add(`In the drawer: ${PANELS.stat.title}`);
  await expect(page.locator('[data-drawer-panel="stat"]')).toBeVisible();
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  const saved = JSON.parse(puts(world)[0].body!) as { panels: { id: string; drawer?: boolean; grid: { x: number; y: number; w: number; h: number } }[] };
  const by = (pid: string) => saved.panels.find((p) => p.id === pid)!;
  expect([by("trace").drawer, by("trace-2").drawer, by("stat").drawer]).toEqual([true, undefined, true]);
  expect([by("trace").grid.x, by("trace").grid.y, by("stat").grid.x, by("stat").grid.y]).toEqual([0, 0, 0, 0]);
  // On the grid at the first free place, under the panels there: none in the drawer counts.
  expect(by("trace-2").grid.y).toBe(14);
});

test("the drawer's links carry the board's held times and pv, a workload part's page with it, and Back returns to the board", async ({ page, context }) => {
  await board(page, context);
  await expect(onGrid(page, "flow")).toHaveAttribute("data-drawn", "yes");
  await part(page, "backend").click();
  const links = drawer(page).getByRole("navigation", { name: "backend in Explore" });
  await expect(links.getByRole("link")).toHaveText(["Logs of backend", "Traces of backend", "backend's page"]);
  await expect(links.getByRole("link", { name: "Logs of backend" })).toHaveAttribute("href", `?view=logs&project=orchard&pv=1&${HELD}&part=backend`);
  await expect(links.getByRole("link", { name: "Traces of backend" })).toHaveAttribute("href", `?view=traces&project=orchard&pv=1&${HELD}&part=backend`);
  const pageHref = await links.getByRole("link", { name: "backend's page" }).getAttribute("href");
  expect(pageHref).toBe(`?view=services&project=orchard&pv=1&${HELD}&sel=${encodeURIComponent(`${BACKEND.authority},K8s,orchard,backend`)}`);
  // Never the dashboard's slug, its version or its variables.
  for (const href of await links.getByRole("link").evaluateAll((els) => els.map((e) => e.getAttribute("href")!))) expect(href).not.toMatch(/dash=|dv=|var\./);
  // Followed: Explore's Logs of the part, at the board's time; Back returns to the board.
  await links.getByRole("link", { name: "Logs of backend" }).click();
  await expect(page.getByRole("main", { name: "Logs" })).toBeVisible();
  expect(search(page)).toBe(`?view=logs&project=orchard&pv=1&${HELD}&part=backend`);
  await page.goBack();
  expect(search(page)).toBe(AT);
  await expect(onGrid(page, "flow")).toHaveAttribute("data-drawn", "yes");
  // A source part: its logs and traces, and no page. A row opens no links.
  await part(page, "frontend").click();
  await expect(drawer(page).getByRole("navigation", { name: "frontend in Explore" }).getByRole("link")).toHaveText(["Logs of frontend", "Traces of frontend"]);
  await page.keyboard.press("Escape");
  await onGrid(page, "slowest-requests").locator("tbody tr").first().click();
  await expect(inDrawer(page, "request")).toBeVisible();
  await expect(drawer(page).getByRole("navigation")).toHaveCount(0);
  expect(await violations(page)).toEqual([]);
});

test("on a following board, the links carry the range's length, and no pv", async ({ page, context }) => {
  await board(page, context, DRAWER, "?view=board&project=orchard&dash=drawer");
  await expect(onGrid(page, "flow")).toHaveAttribute("data-drawn", "yes");
  await part(page, "backend").click();
  const href = await drawer(page).getByRole("link", { name: "Logs of backend" }).getAttribute("href");
  expect(href).toMatch(/^\?view=logs&project=orchard&/);
  expect(href).not.toMatch(/pv=|v=\d|k=\d/);
  expect(href).toContain("part=backend");
});

// ---- The generator's landing (crates/infr-server/tests/generated/orchard-hour.dashboard.json). ----

const GENERATED = resolve(import.meta.dirname, "../../crates/infr-server/tests/generated");
const golden = (name: string) => readFileSync(resolve(GENERATED, name), "utf8");

test("the generated landing: its drawer panels are off the grid, a part opens its lines and a slowest request its waterfall", async ({ page, context }, info) => {
  const text = golden("orchard-hour.dashboard.json");
  const projectText = golden("orchard-hour.project.json");
  const doc = JSON.parse(text) as { panels: { id: string; drawer?: boolean }[] };
  const { api } = boards({ projects: { orchard: [projectText] }, dashboards: { orchard: { overview: [text] } } }, answers);
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, `?view=board&project=orchard&dash=overview&dv=1&pv=1&${HELD}`);
  await expect(onGrid(page, "flow")).toHaveAttribute("data-drawn", "yes");
  const grid = doc.panels.filter((p) => p.drawer !== true).map((p) => p.id);
  await expect(page.locator(".board-grid section.panel-frame[data-panel]")).toHaveCount(grid.length);
  for (const pid of ["request", "backend-lines", "frontend-lines", "importer-lines"]) await expect(page.locator(`[data-panel="${pid}"]`)).toHaveCount(0);
  await part(page, "backend").click();
  await expect(inDrawer(page, "backend-lines")).toHaveAttribute("data-drawn", "yes");
  await expect(drawer(page).getByRole("link", { name: "Logs of backend" })).toBeVisible();
  await shot(page, info.outputPath("generated-backend.png"));
  await page.keyboard.press("Escape");
  await onGrid(page, "slowest-requests").locator("tbody tr").first().click();
  await expect(inDrawer(page, "request")).toHaveAttribute("data-drawn", "yes");
  await expect(inDrawer(page, "request").locator(".waterfall > li")).toHaveCount(2);
  await shot(page, info.outputPath("generated-request.png"));
  expect(await violations(page)).toEqual([]);
});
