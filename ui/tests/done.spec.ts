import { expect, test, type Locator, type Page } from "@playwright/test";
import { freeId, freePlace } from "../src/dash/draft";
import type { Panel } from "../src/dash/document";
import { SCHEMAS } from "../src/dash/schemas.gen";
import { boards, dashboard, stat, type BoardWorld } from "./boards";
import { open, serve, violations } from "./mock";

// Starting with identical dashboards, the grid editor and JSON editor add, place, size and edit
// each panel type. Both paths save the same document byte for byte at every version.
test.use({ timezoneId: "UTC", viewport: { width: 1440, height: 900 } });
test.setTimeout(120_000);

const PANELS = SCHEMAS["infrensic.dashboard/1"].panels as Record<string, { title: string }>;
/** The board both ways begin from: one stat at {0, 0, 6, 4}. */
const FIRST = stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "First" }) as Panel;
const BASE = dashboard("standin", "Mine", [FIRST]);
const HAND = "/v1/projects/standin/dashboards/overview";
const TYPED = "/v1/projects/standin/dashboards/json";
/** The stand-in's parts (schema/examples/standin.project.json): its drawing's starter draws each, 240 apart. */
const PARTS = ["web", "store", "landing", "curated", "output"];

type Json = Record<string, unknown>;
interface Kind {
  type: string;
  /** What "+ Panel" puts in, as the type's starter makes it (paneltypes/*.tsx), and its size. */
  starter: { options?: Json; queries?: Json[]; variables?: Json[]; w: number; h: number };
  /** One change of the type's own, by hand in the side editor. */
  edit: (e: Locator) => Promise<void>;
  /** The same change, on the panel as the JSON pane is typed. */
  edited: (p: Json) => void;
  drawer?: true;
}
const q0 = (p: Json) => (p.queries as Json[])[0];
const KINDS: Kind[] = [
  { type: "stat", starter: { options: { figure: { value: { query: "a" } } }, queries: [{ id: "a", kind: "app-series", name: "", fn: "rate" }], w: 6, h: 4 }, edit: (e) => e.getByLabel("Metric name").fill("requests_total"), edited: (p) => void (q0(p).name = "requests_total") },
  {
    type: "ring",
    starter: { options: { figure: { value: { ratio: ["a", "b"] }, unit: "%" }, of: 1 }, queries: [{ id: "a", kind: "app-series", name: "", fn: "rate" }, { id: "b", kind: "app-series", name: "", fn: "rate" }], w: 6, h: 4 },
    edit: async (e) => {
      await e.getByLabel("Metric name").nth(0).fill("failed_total");
      await e.getByLabel("Metric name").nth(1).fill("requests_total");
    },
    edited: (p) => {
      (p.queries as Json[])[0].name = "failed_total";
      (p.queries as Json[])[1].name = "requests_total";
    },
  },
  {
    type: "health",
    starter: { options: { tiles: [] }, queries: [], w: 6, h: 4 },
    edit: async (e) => {
      await e.getByRole("button", { name: "Add a tile" }).click();
      await e.getByLabel("Part", { exact: true }).selectOption("store");
    },
    edited: (p) => void ((p.options as Json).tiles = [{ part: "store" }]),
  },
  { type: "timeseries", starter: { options: { unit: "req/s" }, queries: [{ id: "a", kind: "app-series", name: "", fn: "rate" }], w: 12, h: 6 }, edit: (e) => e.getByLabel("Metric name").fill("requests_total"), edited: (p) => void (q0(p).name = "requests_total") },
  { type: "bars", starter: { options: { limit: 6 }, queries: [{ id: "a", kind: "log-stats", by: ["attr.route"], agg: ["count"], sort: "count:desc", limit: 20 }], w: 6, h: 5 }, edit: (e) => e.getByLabel("Bars shown").fill("8"), edited: (p) => void ((p.options as Json).limit = 8) },
  { type: "geo", starter: { options: { by: "country" }, queries: [{ id: "a", kind: "log-stats", by: ["attr.geo.country.iso_code"], agg: ["count"], sort: "count:desc", limit: 250 }], w: 6, h: 5 }, edit: (e) => e.getByLabel("At most").fill("100"), edited: (p) => void (q0(p).limit = 100) },
  {
    type: "living-drawing",
    starter: { options: { parts: PARTS.map((part, i) => ({ part, x: 40 + i * 240, y: 40 })), edges: [] }, queries: [], w: 24, h: 8 },
    edit: (e) => e.getByLabel("Draw Output", { exact: true }).uncheck(),
    edited: (p) => void ((p.options as Json).parts = ((p.options as Json).parts as Json[]).filter((x) => x.part !== "output")),
  },
  { type: "table", starter: { queries: [{ id: "a", kind: "traces", order: "duration", limit: 20 }], w: 12, h: 6 }, edit: (e) => e.getByLabel("At most").fill("10"), edited: (p) => void (q0(p).limit = 10) },
  { type: "logs", starter: { queries: [{ id: "a", kind: "app-logs" }], w: 12, h: 6 }, edit: (e) => e.getByLabel("Part", { exact: true }).selectOption("web"), edited: (p) => void (q0(p).part = "web") },
  {
    type: "trace",
    drawer: true,
    starter: { queries: [{ id: "a", kind: "trace", trace_id: "$trace" }], variables: [{ name: "trace", title: "Trace", query: { kind: "log-values", field: "trace_id" } }], w: 12, h: 6 },
    // Its place is the drawer, where its size is all it has: made taller there.
    edit: (e) => e.getByRole("region", { name: "In the drawer" }).getByLabel("h").fill("10"),
    edited: (p) => void ((p.grid as Json).h = 10),
  },
  { type: "heatmap", starter: { queries: [{ id: "a", kind: "app-series", name: "", fn: "bucket_rate" }], w: 12, h: 6 }, edit: (e) => e.getByLabel("Metric name").fill("request_seconds"), edited: (p) => void (q0(p).name = "request_seconds") },
  { type: "html", starter: { options: { html: "" }, w: 6, h: 4 }, edit: (e) => e.getByLabel("HTML, CSS and JavaScript").fill("<p>Orchard's day</p>"), edited: (p) => void ((p.options as Json).html = "<p>Orchard's day</p>") },
];

/** A document as the page writes it: two spaces, the keys in the order they were put, a newline at its end. */
const textOf = (panels: Json[], variables: Json[]) => `${JSON.stringify({ ...(JSON.parse(BASE) as Json), panels, ...(variables.length > 0 ? { variables } : {}) }, null, 2)}\n`;

type Box = { x: number; y: number; w: number; h: number };
const overlaps = (a: Box, b: Box) => a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;
/** A place near `at` for it to be dragged to, free of every other panel on the grid: down a row, or along it. */
function moveOf(at: Box, others: Box[]): Box {
  for (const [dx, dy] of [[1, 1], [0, 1], [-1, 1], [2, 0], [1, 0], [-1, 0]]) {
    const to = { ...at, x: at.x + dx, y: at.y + dy };
    if (to.x >= 0 && to.x + to.w <= 24 && !others.some((o) => overlaps(o, to))) return to;
  }
  throw new Error(`no free place beside ${JSON.stringify(at)}`);
}
/** One column wider, else one narrower, where that is free. */
function sizeOf(at: Box, others: Box[]): Box {
  const wider = { ...at, w: at.w + 1 };
  return at.x + wider.w <= 24 && !others.some((o) => overlaps(o, wider)) ? wider : { ...at, w: at.w - 1 };
}

const panel = (page: Page, id: string) => page.locator(`[data-panel="${id}"]`);
const item = (page: Page, id: string) => page.locator(".react-grid-item", { has: panel(page, id) });
const editor = (page: Page) => page.locator("aside.editor");
const button = (page: Page, name: string) => page.getByRole("button", { name, exact: true });
const puts = (world: BoardWorld, path: string) => world.of(path).filter((a) => a.method === "PUT");

const centre = (b: { x: number; y: number; width: number; height: number }) => ({ x: b.x + b.width / 2, y: b.y + b.height / 2 });
async function drag(page: Page, handle: Locator, dx: number, dy: number) {
  // In the middle of the window, where nothing scrolls under the pointer as it moves.
  await handle.evaluate((el) => el.scrollIntoView({ block: "center", inline: "nearest" }));
  const from = centre((await handle.boundingBox())!);
  await page.mouse.move(from.x, from.y);
  await page.mouse.down();
  for (let i = 1; i <= 10; i++) await page.mouse.move(from.x + (dx * i) / 10, from.y + (dy * i) / 10);
  await page.mouse.up();
}
/** One column and its gap, and one row and its gap, on the grid as it is drawn now. */
async function cells(page: Page) {
  const grid = (await page.locator(".board-grid").boundingBox())!;
  return { column: (grid.width - 2 * 16 - 23 * 12) / 24 + 12, row: 30 + 12 };
}
/** Where a panel is drawn, in grid units. */
async function placed(page: Page, id: string): Promise<Box> {
  const grid = (await page.locator(".board-grid").boundingBox())!;
  const box = (await item(page, id).boundingBox())!;
  const column = (grid.width - 2 * 16 - 23 * 12) / 24;
  return { x: Math.round((box.x - grid.x - 16) / (column + 12)), y: Math.round((box.y - grid.y - 16) / 42), w: Math.round((box.width + 12) / (column + 12)), h: Math.round((box.height + 12) / 42) };
}

test("each of the twelve types, placed, moved, resized, edited and saved by hand, is the document typed in { } JSON, byte for byte", async ({ page, context }) => {
  expect(KINDS.map((k) => k.type).sort()).toEqual(Object.keys(PANELS).sort());
  const { world, api } = boards({ dashboards: { standin: { overview: [BASE], json: [BASE] } } });
  await serve(context, api);
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });

  // ---- By hand, on the landing. ----
  await open(page, "?view=board&project=standin");
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  const panels: Json[] = [FIRST as unknown as Json];
  const variables: Json[] = [];
  const texts: string[] = [];
  for (const [n, kind] of KINDS.entries()) {
    const known = panels as unknown as Panel[];
    const onGrid = known.filter((p) => !(p as unknown as Json).drawer);
    const id = freeId(known, kind.type);
    await button(page, "+ Panel").click();
    await page.getByRole("dialog", { name: "Add a panel" }).getByRole("button", { name: new RegExp(`^${PANELS[kind.type].title}`) }).click();
    await expect(editor(page)).toHaveAttribute("data-panel", id);
    const others = onGrid.map((p) => p.grid);
    let grid: Box;
    if (kind.drawer) {
      // In the drawer, at its starter's size: it is listed under the grid, and has no place on it.
      await expect(page.locator(`[data-drawer-panel="${id}"]`)).toBeVisible();
      await expect(item(page, id)).toHaveCount(0);
      grid = { x: 0, y: 0, w: kind.starter.w, h: kind.starter.h };
    } else {
      // At the first free place of its size, row by row (draft.ts's freePlace).
      const at = freePlace(onGrid, kind.starter.w, kind.starter.h)!;
      await expect.poll(() => placed(page, id), { message: `${kind.type} placed` }).toEqual(at);
      // Moved by its grip, then sized by its corner, each into a free place: the others stay.
      const { column, row } = await cells(page);
      const moved = moveOf(at, others);
      await drag(page, panel(page, id).locator(".panel-grip"), (moved.x - at.x) * column, (moved.y - at.y) * row);
      await expect.poll(() => placed(page, id), { message: `${kind.type} moved` }).toEqual(moved);
      await expect(editor(page).getByRole("region", { name: "Place on the grid" }).getByLabel("x", { exact: true })).toHaveValue(String(moved.x));
      grid = sizeOf(moved, others);
      // From its corner, along the row alone.
      await drag(page, item(page, id).locator(".react-resizable-handle"), (grid.w - moved.w) * column, 0);
      await expect.poll(() => placed(page, id), { message: `${kind.type} resized` }).toEqual(grid);
      for (const p of onGrid) expect(await placed(page, p.id), `${p.id} stood where it was`).toEqual(p.grid);
    }
    const title = `Mine, a ${kind.type}`;
    await editor(page).getByLabel("Title").fill(title);
    await kind.edit(editor(page));
    if (kind.drawer) await expect(page.locator(`[data-drawer-panel="${id}"]`)).toContainText(`${PANELS[kind.type].title}, 12 by 10`);
    else await expect(panel(page, id).locator(".panel-head h2")).toHaveText(title);

    // The panel as typed: as "+ Panel" put it, at its place, its title after the rest, then its own change.
    const s = kind.starter;
    const typed: Json = { id, type: kind.type, ...(kind.drawer ? { drawer: true } : {}), grid, ...(s.options !== undefined ? { options: structuredClone(s.options) } : {}), ...(s.queries !== undefined ? { queries: structuredClone(s.queries) } : {}), title };
    kind.edited(typed);
    panels.push(typed);
    variables.push(...(s.variables ?? []).filter((v) => !variables.some((d) => d.name === v.name)));
    texts.push(textOf(panels, variables));

    await button(page, "Save").click();
    await expect.poll(() => puts(world, HAND).length).toBe(n + 1);
    const sent = puts(world, HAND)[n];
    // Saved on the version it was made from, and nothing else written.
    expect(sent.headers["if-match"]).toBe(`"${n + 1}"`);
    expect(sent.body, `${kind.type} by hand`).toBe(texts[n]);
    await expect(page.locator(".board-bar")).toContainText(`Saved as version ${n + 2}`);
  }
  expect(puts(world, TYPED)).toEqual([]);
  // Every panel on the grid but the trace, which is in the drawer: the board as saved.
  await expect(page.locator(".board-grid [data-panel]")).toHaveCount(KINDS.length);
  await expect(page.locator(".board-grid [data-panel=\"trace\"]")).toHaveCount(0);

  // ---- The same changes, typed into { } JSON, on `json`. ----
  await open(page, "?view=board&project=standin&dash=json");
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  const text = page.locator("aside.json-pane").getByRole("textbox", { name: "The dashboard's JSON" });
  for (const [n, kind] of KINDS.entries()) {
    if (!(await text.isVisible())) await button(page, "{ } JSON").click();
    await expect(text).toHaveValue(n === 0 ? BASE : texts[n - 1]);
    await text.fill(texts[n]);
    await button(page, "Save").click();
    await expect.poll(() => puts(world, TYPED).length).toBe(n + 1);
    const sent = puts(world, TYPED)[n];
    expect(sent.headers["if-match"]).toBe(`"${n + 1}"`);
    expect(sent.body, `${kind.type} in JSON`).toBe(texts[n]);
    await expect(page.locator(".board-bar")).toContainText(`Saved as version ${n + 2}`);
  }
  // One document both ways, byte for byte.
  expect(world.head("standin", "json").text).toBe(world.head("standin", "overview").text);
  expect(world.head("standin", "json").version).toBe(BigInt(KINDS.length + 1));
  expect(await violations(page)).toEqual([]);
});
