import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Locator, type Page } from "@playwright/test";
import { parse } from "lossless-json";
import { parseTree, sameTree, type Tree } from "../src/dash/lossless";
import { placeOf } from "../src/dash/positions";
import { boards, dashboard, stat, type Asked, type BoardWorld, type Kept, type Problem } from "./boards";
import { open, serve, violations, type Answerer } from "./mock";

// The dashboard as JSON, and every version: the "{ } JSON" pane edits the one draft the grid and
// the side editor edit, checked as it is typed and saved byte for byte as typed; the history
// opens any version, held, and restores it from the head it showed; dashboards are made and
// removed. Bodies are read here by lossless-json, apart from the page's own reader.
test.use({ timezoneId: "UTC", viewport: { width: 1440, height: 900 } });

const FOLLOWING = "?view=board&project=standin";
const DOC = "/v1/projects/standin/dashboards/overview";
const VERSIONS = `${DOC}/versions`;

const landing = (texts: string | string[], also?: Answerer) => boards({ dashboards: { standin: { overview: Array.isArray(texts) ? texts : [texts] } } }, also);
const ONE = dashboard("standin", "Mine", [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "First" })]);

const panel = (page: Page, id: string) => page.locator(`[data-panel="${id}"]`);
const item = (page: Page, id: string) => page.locator(".react-grid-item", { has: panel(page, id) });
const editor = (page: Page) => page.locator("aside.editor");
const pane = (page: Page) => page.locator("aside.json-pane");
const text = (page: Page) => pane(page).getByRole("textbox", { name: "The dashboard's JSON" });
const history = (page: Page) => page.locator("aside.history");
const row = (page: Page, version: number) => history(page).locator(`li[data-version="${version}"]`);
const live = (page: Page) => page.locator(".board-live");
const button = (page: Page, name: string | RegExp) => page.getByRole("button", { name, exact: typeof name === "string" });
const puts = (world: BoardWorld, path = DOC): Asked[] => world.of(path).filter((a) => a.method === "PUT");
const checks = (world: BoardWorld) => world.of("/v1/check/dashboard");
const treeOf = (t: string): Tree => (parseTree(t) as { tree: Tree }).tree;
const clockOf = (ns: bigint) => new Date(Number(ns / 1_000_000n)).toISOString().slice(11, 19);

const centre = (b: { x: number; y: number; width: number; height: number }) => ({ x: b.x + b.width / 2, y: b.y + b.height / 2 });
async function drag(page: Page, handle: Locator, dx: number, dy: number) {
  const from = centre((await handle.boundingBox())!);
  await page.mouse.move(from.x, from.y);
  await page.mouse.down();
  for (let i = 1; i <= 10; i++) await page.mouse.move(from.x + (dx * i) / 10, from.y + (dy * i) / 10);
  await page.mouse.up();
}
async function placed(page: Page, id: string) {
  const grid = (await page.locator(".board-grid").boundingBox())!;
  const box = (await item(page, id).boundingBox())!;
  const column = (grid.width - 2 * 16 - 23 * 12) / 24;
  return { x: Math.round((box.x - grid.x - 16) / (column + 12)), y: Math.round((box.y - grid.y - 16) / 42), w: Math.round((box.width + 12) / (column + 12)), h: Math.round((box.height + 12) / 42) };
}

/** Opens the JSON pane, its text in focus. */
async function openPane(page: Page) {
  await button(page, "{ } JSON").click();
  await expect(text(page)).toBeVisible();
}

/** Puts the caret over a part of the text, as a reader's selection. */
async function select(page: Page, start: number, end: number) {
  await text(page).focus();
  await text(page).evaluate((t, [s, e]) => (t as HTMLTextAreaElement).setSelectionRange(s, e), [start, end]);
}

// ---- One change by hand and in JSON gives one document. ----

const app = (id: string, name: string) => ({ id, kind: "app-series", name, fn: "rate" });
/** Each type's panel alone, at { x: 0, y: 0 } with its starter's size. */
const ALONE: Record<string, Record<string, unknown>> = {
  stat: { id: "p", type: "stat", title: "Before", grid: { x: 0, y: 0, w: 6, h: 4 }, options: { figure: { value: { query: "a" }, unit: "req/s" } }, queries: [app("a", "requests_total")] },
  ring: { id: "p", type: "ring", title: "Before", grid: { x: 0, y: 0, w: 6, h: 4 }, options: { figure: { value: { ratio: ["a", "b"] }, unit: "%" }, of: 1 }, queries: [app("a", "failed_total"), app("b", "requests_total")] },
  health: { id: "p", type: "health", title: "Before", grid: { x: 0, y: 0, w: 6, h: 4 }, options: { tiles: [{ part: "web" }] }, queries: [] },
  timeseries: { id: "p", type: "timeseries", title: "Before", grid: { x: 0, y: 0, w: 12, h: 6 }, options: { unit: "req/s" }, queries: [app("a", "requests_total")] },
  bars: { id: "p", type: "bars", title: "Before", grid: { x: 0, y: 0, w: 6, h: 5 }, options: { limit: 6 }, queries: [{ id: "a", kind: "log-stats", by: ["attr.route"], agg: ["count"], sort: "count:desc", limit: 20 }] },
  geo: { id: "p", type: "geo", title: "Before", grid: { x: 0, y: 0, w: 6, h: 5 }, options: { by: "country" }, queries: [{ id: "a", kind: "log-stats", by: ["attr.geo.country.iso_code"], agg: ["count"], sort: "count:desc", limit: 250 }] },
  "living-drawing": { id: "p", type: "living-drawing", title: "Before", grid: { x: 0, y: 0, w: 24, h: 8 }, options: { parts: [{ part: "web", x: 40, y: 40 }, { part: "store", x: 280, y: 40 }], edges: [] }, queries: [] },
};

/** Replaces one place of a text, which must be there once. */
function once(t: string, from: string, to: string): string {
  expect(t.split(from)).toHaveLength(2);
  return t.replace(from, to);
}

for (const [type, alone] of Object.entries(ALONE)) {
  test(`one change by hand and in JSON gives one document: ${type}`, async ({ page, context }) => {
    const grid = alone.grid as { x: number; y: number; w: number; h: number };
    const stored = dashboard("standin", "One type", [alone]);
    const expected = treeOf(JSON.stringify({ ...JSON.parse(stored), panels: [{ ...alone, title: "Renamed", grid: { ...grid, y: 2, h: grid.h + 1 } }] }));
    let made = landing(stored);
    await serve(context, (url, request) => made.api(url, request));

    // Path A: on the grid, and the title in the side editor.
    await open(page, FOLLOWING);
    await expect(panel(page, "p")).toHaveAttribute("data-drawn", "yes");
    await button(page, "Edit").click();
    await panel(page, "p").locator(".panel-grip").click();
    await expect(editor(page)).toHaveAttribute("data-panel", "p");
    await drag(page, panel(page, "p").locator(".panel-grip"), 0, 2 * 42);
    await expect.poll(() => placed(page, "p")).toMatchObject({ y: 2 });
    await drag(page, item(page, "p").locator(".react-resizable-handle"), 0, 42);
    await expect.poll(() => placed(page, "p")).toEqual({ ...grid, y: 2, h: grid.h + 1 });
    await editor(page).getByLabel("Title").fill("Renamed");
    await button(page, "Save").click();
    await expect.poll(() => puts(made.world).length).toBe(1);
    expect(sameTree(treeOf(puts(made.world)[0].body!), expected)).toBe(true);

    // Path B: those numbers and that title edited in the JSON pane.
    made = landing(stored);
    await open(page, FOLLOWING);
    await expect(panel(page, "p")).toHaveAttribute("data-drawn", "yes");
    await openPane(page);
    await expect(text(page)).toHaveValue(stored);
    let typed = once(stored, '"y": 0,', '"y": 2,');
    typed = once(typed, `"h": ${grid.h}\n`, `"h": ${grid.h + 1}\n`);
    typed = once(typed, '"title": "Before"', '"title": "Renamed"');
    await text(page).fill(typed);
    await expect(panel(page, "p").locator(".panel-head h2")).toHaveText("Renamed");
    await button(page, "Save").click();
    await expect.poll(() => puts(made.world).length).toBe(1);
    expect(puts(made.world)[0].body).toBe(typed);
    expect(sameTree(treeOf(puts(made.world)[0].body!), expected)).toBe(true);
    expect(await violations(page)).toEqual([]);
  });
}

// ---- Checked as it is typed. ----

/** The server's check, as far as these tests need it: a panel at most 24 wide. */
function widths(t: string): Problem[] {
  const doc = JSON.parse(t) as { panels: { grid: { w: number } }[] };
  return doc.panels.flatMap((p, i) => (p.grid.w > 24 ? [{ at: `/panels/${i}/grid/w`, why: "a panel is 24 columns wide at most" }] : []));
}

test("the JSON is checked as it is typed, and its problems are found in the text", async ({ page, context }) => {
  const checkedAt: number[] = [];
  const { world, api } = landing(ONE, (url) => {
    if (url.pathname === "/v1/check/dashboard") checkedAt.push(Date.now());
    return undefined;
  });
  world.check = widths;
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  await openPane(page);
  // The opening's own check is not the pane's.
  await page.waitForTimeout(400);
  checkedAt.length = 0;
  const at = ONE.indexOf('"w": 6') + '"w": '.length;
  await select(page, at, at + 1);
  await page.keyboard.type("30");
  const lastKey = Date.now();
  await expect.poll(() => checkedAt.length).toBe(1);
  expect(checkedAt[0] - lastKey).toBeGreaterThanOrEqual(280);
  expect(checkedAt[0] - lastKey).toBeLessThan(1500);

  const typed = ONE.replace('"w": 6', '"w": 30');
  await expect(text(page)).toHaveValue(typed);
  const where = placeOf(typed, "/panels/0/grid/w")!;
  const problem = pane(page).locator(".json-problems li").first();
  await expect(problem).toContainText(`Line ${where.line}, column ${where.column}: /panels/0/grid/w`);
  await expect(problem).toContainText("a panel is 24 columns wide at most");
  await expect(live(page)).toHaveText("The document has 1 problem");
  await expect(button(page, "Save")).toHaveCount(0);
  await problem.getByRole("button").click();
  await expect(text(page)).toBeFocused();
  expect(await text(page).evaluate((t) => (t as HTMLTextAreaElement).value.slice((t as HTMLTextAreaElement).selectionStart, (t as HTMLTextAreaElement).selectionEnd))).toBe("30");
  expect(puts(world)).toEqual([]);
  expect(await violations(page)).toEqual([]);
});

/** A text that does not parse, and the words the server's reader gives it. */
const BROKEN = '{\n  "title": "Broken",\n  nope\n}\n';

/** The server's check, as far as these tests need it: JSON, each key once, and panels a list. */
function server(t: string): Problem[] {
  if (t === BROKEN) return [{ at: "/", why: "not JSON: key must be a string at line 3 column 3" }];
  const read = parseTree(t);
  if ("problem" in read) return [{ at: "/", why: 'the key "title" is given twice here: give each key once' }];
  const doc = JSON.parse(t) as { panels?: unknown };
  if (!Array.isArray(doc.panels)) return [{ at: "/panels", why: "a dashboard's panels are a list" }];
  return [];
}

test("the grid stays on the last text that checked", async ({ page, context }) => {
  const { world, api } = landing(ONE);
  world.check = server;
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  await openPane(page);
  const title = panel(page, "first").locator(".panel-head h2");

  // A title typed shows on the grid once it checks.
  const shown = ONE.replace('"title": "First"', '"title": "Shown"');
  await text(page).fill(shown);
  await expect(title).toHaveText("Shown");
  await expect(pane(page)).not.toContainText("The grid shows the last text that checked.");

  // Each of these leaves the grid as it was, and says why at its place.
  const twice = shown.replace('"title": "Mine",', '"title": "Mine",\n  "title": "Again",');
  const cases: [string, string, { line: number; column: number }][] = [
    [BROKEN, "not JSON: key must be a string at line 3 column 3", { line: 3, column: 3 }],
    ['{ "panels": 3 }', "a dashboard's panels are a list", placeOf('{ "panels": 3 }', "/panels")!],
    [twice, 'the key "title" is given twice here: give each key once', { line: 1, column: 1 }],
  ];
  for (const [given, why, where] of cases) {
    const before = checks(world).length;
    await text(page).fill(given);
    await expect.poll(() => checks(world).length).toBe(before + 1);
    const problem = pane(page).locator(".json-problems li").first();
    await expect(problem).toContainText(`Line ${where.line}, column ${where.column}:`);
    await expect(problem).toContainText(why);
    await expect(pane(page)).toContainText("The grid shows the last text that checked.");
    await expect(title).toHaveText("Shown");
    await expect(button(page, "Save")).toHaveCount(0);
  }
  // The parse error's place, selected: line 3, column 3 is the n of nope.
  await text(page).fill(BROKEN);
  await expect(pane(page).locator(".json-problems li")).toContainText("Line 3, column 3:");
  await pane(page).locator(".json-problems li button").first().click();
  expect(await text(page).evaluate((t) => (t as HTMLTextAreaElement).selectionStart)).toBe(BROKEN.indexOf("nope"));

  // A text of 1 MiB and one byte, most of it é, is not sent.
  const head = '{"schema": "infrensic.dashboard/1", "project": "standin", "panels": [], "title": "';
  const tail = '"}\n';
  const room = 1024 * 1024 + 1 - head.length - tail.length;
  const big = `${head}${"é".repeat(Math.floor(room / 2))}${room % 2 === 1 ? "e" : ""}${tail}`;
  expect(Buffer.byteLength(big)).toBe(1024 * 1024 + 1);
  const before = checks(world).length;
  await text(page).fill(big);
  await expect(pane(page)).toContainText("larger than 1 MiB");
  await page.waitForTimeout(800);
  expect(checks(world).length).toBe(before);
  await expect(button(page, "Save")).toHaveCount(0);
  await expect(title).toHaveText("Shown");
  expect(puts(world)).toEqual([]);
  expect(await violations(page)).toEqual([]);
});

// ---- Saved as typed. ----

test("the JSON is saved as it was typed, spacing included", async ({ page, context }) => {
  const { world, api } = landing(ONE);
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  await openPane(page);
  const typed = [
    "{",
    '\t"title": "Mine, typed",',
    '\t"schema": "infrensic.dashboard/1",',
    '\t"panels": [',
    '\t\t{ "type": "stat", "id": "first", "grid": { "y": 0, "x": 0, "h": 4, "w": 6 }, "title": "First",',
    '\t\t  "queries": [ { "kind": "app-series", "fn": "rate", "id": "rate", "name": "requests_total", "window_s": 60.0 } ],',
    '\t\t  "options": { "figure": { "unit": "req/s", "value": { "query": "rate" } } } }',
    "\t],",
    '\t"project": "standin",',
    '\t"time": { "default": "1h" }',
    "}",
    "",
  ].join("\n");
  await text(page).fill(typed);
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  expect(puts(world)[0].body).toBe(typed);
  expect(puts(world)[0].headers["if-match"]).toBe('"1"');
  await expect(live(page)).toHaveText("Saved as version 2");
  expect(world.head("standin", "overview").text).toBe(typed);

  // One space added, and nothing else, is a change: it is saved, and kept as a new version.
  await expect(pane(page)).toHaveCount(0);
  await openPane(page);
  await expect(text(page)).toHaveValue(typed);
  await expect(page.locator(".board-bar")).toContainText("Nothing to save");
  const spaced = typed.replace('"title": "Mine, typed",', '"title":  "Mine, typed",');
  await text(page).fill(spaced);
  await expect(button(page, "Save")).toBeVisible();
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(2);
  expect(puts(world)[1].body).toBe(spaced);
  expect(puts(world)[1].headers["if-match"]).toBe('"2"');
  await expect.poll(() => world.head("standin", "overview").version).toBe(3n);
  expect(world.head("standin", "overview").text).toBe(spaced);
  expect(await violations(page)).toEqual([]);
});

test("a concurrent save preserves the local JSON edit", async ({ page, context }) => {
  const texts = [1, 2, 3, 4, 5].map((n) => dashboard("standin", `Mine ${n}`, [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "First" })]));
  const { world, api } = landing(texts);
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  await openPane(page);
  const typed = texts[4].replace('"title": "Mine 5"', '"title":\t"Local edit, typed"');
  await text(page).fill(typed);
  await expect(button(page, "Save")).toBeVisible();
  world.write("standin", "overview", dashboard("standin", "Remote edit"), "editor-b");
  await button(page, "Save").click();
  await expect(live(page)).toContainText("Version 6 was saved after you began, by editor-b at");
  await expect(text(page)).toHaveValue(typed);
  await page.waitForTimeout(300);
  expect(puts(world)).toHaveLength(1);
  await button(page, "Save mine over it").click();
  await expect.poll(() => puts(world).length).toBe(2);
  expect(puts(world)[1].headers["if-match"]).toBe('"6"');
  expect(puts(world)[1].body).toBe(typed);
  await expect.poll(() => world.head("standin", "overview").version).toBe(7n);
  expect(world.head("standin", "overview").text).toBe(typed);
  expect(await violations(page)).toEqual([]);
});

test("the text lets go of Tab, and the page's keys stay out of it", async ({ page, context }) => {
  const { api } = landing(ONE);
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  const shownV = await page.getByTestId("shown-v").textContent();
  const address = page.url();
  await openPane(page);
  await select(page, 0, 0);
  await page.keyboard.press("Tab");
  await expect(text(page)).toHaveValue(`  ${ONE}`);
  await expect(text(page)).toBeFocused();
  // Esc lets go of the text: the next Tab leaves it, and the pane stays open.
  await page.keyboard.press("Escape");
  await page.keyboard.press("Tab");
  await expect(text(page)).not.toBeFocused();
  await expect(pane(page)).toBeVisible();
  await expect(text(page)).toHaveValue(`  ${ONE}`);
  // A second Esc closes the pane, and focus is on "{ } JSON".
  await page.keyboard.press("Escape");
  await expect(pane(page)).toHaveCount(0);
  await expect(button(page, "{ } JSON")).toBeFocused();

  // [, ] and z typed in the text are typed, and V and the range do not move.
  await openPane(page);
  const end = (await text(page).inputValue()).length;
  await select(page, end, end);
  await page.keyboard.type("[]z");
  await expect(text(page)).toHaveValue(`  ${ONE}[]z`);
  await expect(page.getByTestId("shown-v")).toHaveText(shownV!);
  expect(page.url()).toBe(address);
  expect(await violations(page)).toEqual([]);
});

// ---- Every version. ----

/** The rows of a history answer, as the server writes them. */
const rowsOf = (kept: Kept[]) => kept.map((k) => ({ version: k.version, author: k.author, note: k.note, at_ns: k.at_ns, bytes: Buffer.byteLength(k.text), removed: k.removed }));

test("the history opens any version, held, and restores it from the head it showed", async ({ page, context }) => {
  // The first page is three rows long, so that the next is asked.
  let world: BoardWorld | null = null;
  const made = boards({}, (url) => {
    if (url.pathname !== VERSIONS || url.searchParams.has("before") || url.searchParams.get("limit") !== "50") return undefined;
    const newest = rowsOf(world!.dashboards.get("standin")!.get("overview")!).reverse().slice(0, 3);
    return { project: "standin", dashboard: "overview", versions: newest, next: newest[2].version };
  });
  world = made.world;
  await serve(context, made.api);
  await open(page, FOLLOWING);
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  await expect(page.getByTestId("version")).toHaveText("Version 5");
  await button(page, "History").click();
  await expect(history(page)).toBeVisible();
  await expect(history(page).locator("li[data-version]")).toHaveCount(3);
  await history(page).getByRole("button", { name: "Show older versions" }).click();
  await expect(history(page).locator("li[data-version]")).toHaveCount(5);
  expect(await history(page).locator("li[data-version]").evaluateAll((els) => els.map((e) => (e as HTMLElement).dataset.version))).toEqual(["5", "4", "3", "2", "1"]);
  const asked = world.of(VERSIONS).map((a) => a.url.searchParams);
  expect(asked.some((q) => q.get("before") === "3" && q.get("limit") === "50")).toBe(true);
  const kept = world.dashboards.get("standin")!.get("overview")!;
  for (const k of kept) {
    await expect(row(page, Number(k.version))).toContainText(k.author);
    await expect(row(page, Number(k.version))).toContainText(clockOf(k.at_ns));
    if (k.note !== "") await expect(row(page, Number(k.version))).toContainText(k.note);
  }

  // Open holds the page on that version, read only.
  expect(new URL(page.url()).searchParams.get("v")).toBeNull();
  await row(page, 3).getByRole("button", { name: "Open" }).click();
  await expect.poll(() => new URL(page.url()).searchParams.get("dv")).toBe("3");
  const q = new URL(page.url()).searchParams;
  expect(q.get("dash")).toBe("overview");
  expect(q.get("pv")).toBe("2");
  expect(BigInt(q.get("to")!) - BigInt(q.get("from")!)).toBe(3_600_000_000_000n);
  expect(q.get("v")).toBe(q.get("to"));
  expect(q.get("k")).toBe("4242");
  await expect(page.locator(".board")).toContainText("This dashboard has no panels yet");
  await expect(page.locator(".board-said")).toContainText(`Version 3 of 5, by editor-b at ${clockOf(kept[2].at_ns)}. Restore it, or go back to the current version.`);
  await expect(button(page, "Edit")).toBeDisabled();
  await expect(button(page, "{ } JSON")).toBeDisabled();

  // "the current version" returns to a following page.
  await button(page, "the current version").click();
  await expect.poll(() => new URL(page.url()).searchParams.get("dv")).toBeNull();
  expect(new URL(page.url()).searchParams.get("v")).toBeNull();
  await expect(page.getByTestId("version")).toHaveText("Version 5");
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");

  // Restore posts with If-Match the head the history showed.
  await row(page, 3).getByRole("button", { name: "Restore" }).click();
  await expect.poll(() => world.of(`${VERSIONS}/3/restore`).length).toBe(1);
  expect(world.of(`${VERSIONS}/3/restore`)[0].method).toBe("POST");
  expect(world.of(`${VERSIONS}/3/restore`)[0].headers["if-match"]).toBe('"5"');
  await expect(live(page)).toHaveText("Restored as version 6");
  await expect(page.locator(".board-bar")).toContainText("Restored as version 6");
  expect(world.head("standin", "overview")).toMatchObject({ version: 6n, text: kept[2].text });
  await expect(page.getByTestId("version")).toHaveText("Version 6");
  await expect(row(page, 6)).toBeVisible();
  expect(await violations(page)).toEqual([]);
});

test("a removal is a row, and what came before it can be restored", async ({ page, context }) => {
  const texts = [1, 2, 3, 4, 5].map((n) => dashboard("standin", `Gone ${n}`, [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "First" })]));
  const { world, api } = boards({ dashboards: { standin: { overview: [dashboard("standin", "The landing")], gone: texts } } });
  world.remove("standin", "gone", "editor-a");
  await serve(context, api);
  await open(page, `${FOLLOWING}&dash=gone`);
  // The server's 404 words, and its history offered.
  await expect(page.locator(".board")).toContainText("the dashboard gone was removed at version 6");
  await button(page, "History").click();
  await expect(row(page, 6)).toContainText("removed");
  await expect(row(page, 6).getByRole("button")).toHaveCount(0);
  await row(page, 5).getByRole("button", { name: "Restore" }).click();
  await expect.poll(() => world.of("/v1/projects/standin/dashboards/gone/versions/5/restore").length).toBe(1);
  expect(world.of("/v1/projects/standin/dashboards/gone/versions/5/restore")[0].headers["if-match"]).toBe('"6"');
  await expect.poll(() => world.head("standin", "gone")).toMatchObject({ version: 7n, removed: false });
  await expect(live(page)).toHaveText("Restored as version 7");
  expect(await violations(page)).toEqual([]);
});

test("a version that names a part the project no longer has is not restored, and says where", async ({ page, context }) => {
  const old = dashboard("standin", "Old", [stat("first", { x: 0, y: 0, w: 6, h: 4 }), stat("second", { x: 6, y: 0, w: 6, h: 4 }, { queries: [{ id: "rate", kind: "app-series", name: "requests_total", fn: "rate", part: "gone-part" }] })]);
  const { world, api } = landing([old, ONE]);
  world.check = (t) => (t.includes("gone-part") ? [{ at: "/panels/1/queries/0/part", why: "the project standin has no part gone-part at version 2" }] : []);
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  await button(page, "History").click();
  await row(page, 1).getByRole("button", { name: "Restore" }).click();
  const where = placeOf(old, "/panels/1/queries/0/part")!;
  await expect(row(page, 1)).toContainText(`Line ${where.line}, column ${where.column}: /panels/1/queries/0/part`);
  await expect(row(page, 1)).toContainText("the project standin has no part gone-part at version 2");
  await expect(live(page)).toHaveText("Version 1 was not restored: the document has 1 problem");
  expect(world.head("standin", "overview").version).toBe(2n);
  expect(await violations(page)).toEqual([]);
});

test("a dashboard is made and removed, and the landing is never removed", async ({ page, context }) => {
  const { world, api } = boards();
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  const NIGHT = "/v1/projects/standin/dashboards/night-jobs";

  await page.getByTestId("dashboard").click();
  await page.getByRole("button", { name: "New dashboard" }).click();
  await page.getByLabel("Title of the new dashboard").fill("Night jobs");
  await expect(page.locator(".menu")).toContainText("night-jobs");
  await page.getByRole("button", { name: "Make it" }).click();
  await expect.poll(() => puts(world, NIGHT).length).toBe(1);
  const made = puts(world, NIGHT)[0];
  expect(made.headers["if-none-match"]).toBe("*");
  expect(made.headers["if-match"]).toBeUndefined();
  expect(parse(made.body!, null, (v) => Number(v))).toEqual({ schema: "infrensic.dashboard/1", title: "Night jobs", project: "standin", time: { default: "1h" }, panels: [] });
  await expect.poll(() => new URL(page.url()).searchParams.get("dash")).toBe("night-jobs");
  await expect(page.locator(".board")).toContainText("This dashboard has no panels yet. Add one with + Panel, or write the document in { } JSON.");

  // Made again: the name is taken, and nothing offers to save over it.
  await page.getByTestId("dashboard").click();
  await page.getByRole("button", { name: "New dashboard" }).click();
  await page.getByLabel("Title of the new dashboard").fill("Night jobs");
  await page.getByRole("button", { name: "Make it" }).click();
  await expect(page.locator(".menu")).toContainText("A dashboard named night-jobs is there already: choose another name.");
  await expect(page.getByLabel("Title of the new dashboard")).toBeFocused();
  await expect(button(page, "Save mine over it")).toHaveCount(0);
  expect(puts(world, NIGHT)).toHaveLength(2);
  expect(world.head("standin", "night-jobs").version).toBe(1n);
  await page.keyboard.press("Escape");

  // Removing it asks first, then deletes with If-Match its version.
  await page.getByTestId("dashboard").click();
  await page.getByRole("button", { name: "Remove this dashboard" }).click();
  await expect(page.locator(".menu")).toContainText("Remove Night jobs?");
  expect(world.of(NIGHT).filter((a) => a.method === "DELETE")).toHaveLength(0);
  await page.getByRole("button", { name: "Remove it" }).click();
  await expect.poll(() => world.of(NIGHT).filter((a) => a.method === "DELETE").length).toBe(1);
  expect(world.of(NIGHT).find((a) => a.method === "DELETE")!.headers["if-match"]).toBe('"1"');
  expect(world.head("standin", "night-jobs").removed).toBe(true);
  await expect.poll(() => new URL(page.url()).searchParams.get("dash")).toBeNull();
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");

  // The landing is never removed: the server's 409 words.
  await page.getByTestId("dashboard").click();
  await page.getByRole("button", { name: "Remove this dashboard" }).click();
  await page.getByRole("button", { name: "Remove it" }).click();
  await expect(page.locator(".menu")).toContainText("the dashboard overview is the project's landing, which is never removed: name another landing first");
  expect(world.head("standin", "overview").removed).toBe(false);
  expect(await violations(page)).toEqual([]);
});

test("editing has no serious accessibility violations", async ({ page, context }) => {
  const { api } = boards();
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(7);
  const serious = async () => {
    await page.waitForFunction(() => document.getAnimations().every((a) => a.playState !== "running" || !(a instanceof CSSAnimation)));
    const found = await new AxeBuilder({ page }).analyze();
    return found.violations.filter((v) => v.impact === "serious" || v.impact === "critical").map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).join(", ")}`);
  };
  await button(page, "Edit").click();
  await panel(page, "flow").locator(".panel-grip").click();
  await expect(editor(page)).toHaveAttribute("data-panel", "flow");
  expect(await serious()).toEqual([]);
  await openPane(page);
  expect(await serious()).toEqual([]);
  await button(page, "History").click();
  await expect(history(page).locator("li[data-version]")).toHaveCount(5);
  expect(await serious()).toEqual([]);
  expect(await violations(page)).toEqual([]);
});
