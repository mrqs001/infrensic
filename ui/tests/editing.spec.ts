import { expect, test, type Locator, type Page } from "@playwright/test";
import { isLosslessNumber, parse, type LosslessNumber } from "lossless-json";
import { checkedOf, draftOf, freeId, freePlace, step, type Draft } from "../src/dash/draft";
import type { Panel } from "../src/dash/document";
import { parseTree, sameTree, setAt, type Tree } from "../src/dash/lossless";
import { boards, dashboard, held, stat, type Asked, type BoardWorld, type Problem } from "./boards";
import { HOUR, SECOND, open, serve, violations, type Answerer } from "./mock";

// Editing a dashboard: one draft, shared by the grid and the side editor, checked by the server
// as it is made and saved with the version it was made from. Each PUT's body is read here by
// lossless-json, apart from the page's own reader, so that a number is read as it was written.
test.use({ timezoneId: "UTC", viewport: { width: 1440, height: 900 } });

const FOLLOWING = "?view=board&project=standin";
const V = 1_800_000_000_000_000_000n + 21_731n * SECOND;
const HELD = `?view=board&project=standin&dash=overview&dv=1&pv=2&from=${V - HOUR}&to=${V}&v=${V}&k=7`;
const DOC = "/v1/projects/standin/dashboards/overview";

/** A world whose stand-in landing is the dashboard given, at version 1, or at each version given. */
const landing = (texts: string | string[], also?: Answerer) => boards({ dashboards: { standin: { overview: Array.isArray(texts) ? texts : [texts] } } }, also);
/** One stat at {0, 0, 6, 4}, the board most tests begin from. */
const ONE = dashboard("standin", "Mine", [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "First" })]);

const panel = (page: Page, id: string) => page.locator(`[data-panel="${id}"]`);
const item = (page: Page, id: string) => page.locator(".react-grid-item", { has: panel(page, id) });
const editor = (page: Page) => page.locator("aside.editor");
const live = (page: Page) => page.locator(".board-live");
const button = (page: Page, name: string | RegExp) => page.getByRole("button", { name, exact: typeof name === "string" });
const puts = (world: BoardWorld): Asked[] => world.of(DOC).filter((a) => a.method === "PUT");
/** A PUT's body, read by lossless-json: every number as it was written. */
const body = (a: Asked) => parse(a.body!) as { panels: { id: string; type: string; title?: string; grid: Record<string, LosslessNumber> }[] } & Record<string, unknown>;
const gridOf = (g: Record<string, LosslessNumber>) => Object.fromEntries(Object.entries(g).map(([k, v]) => [k, Number(v.value)]));

const centre = (b: { x: number; y: number; width: number; height: number }) => ({ x: b.x + b.width / 2, y: b.y + b.height / 2 });
async function drag(page: Page, handle: Locator, dx: number, dy: number) {
  const from = centre((await handle.boundingBox())!);
  await page.mouse.move(from.x, from.y);
  await page.mouse.down();
  for (let i = 1; i <= 10; i++) await page.mouse.move(from.x + (dx * i) / 10, from.y + (dy * i) / 10);
  await page.mouse.up();
}
/** One column and its gap, and one row and its gap, on the grid as it is now drawn. */
async function cells(page: Page) {
  const grid = (await page.locator(".board-grid").boundingBox())!;
  return { column: (grid.width - 2 * 16 - 23 * 12) / 24 + 12, row: 30 + 12 };
}
/** Where a panel is drawn, in grid units. */
async function placed(page: Page, id: string) {
  const grid = (await page.locator(".board-grid").boundingBox())!;
  const box = (await item(page, id).boundingBox())!;
  const column = (grid.width - 2 * 16 - 23 * 12) / 24;
  return { x: Math.round((box.x - grid.x - 16) / (column + 12)), y: Math.round((box.y - grid.y - 16) / 42), w: Math.round((box.width + 12) / (column + 12)), h: Math.round((box.height + 12) / 42) };
}

/** The server's check, as far as these tests need it: a metric's name has at least one character. */
function checkNames(text: string): Problem[] {
  const doc = JSON.parse(text) as { panels: { queries?: { kind: string; name?: string }[] }[] };
  const out: Problem[] = [];
  doc.panels.forEach((p, i) => p.queries?.forEach((q, j) => q.kind === "app-series" && q.name === "" && out.push({ at: `/panels/${i}/queries/${j}/name`, why: "a metric's name has 1 character at least" })));
  return out;
}

/** Opens the board in edit mode, and the side editor on a panel. */
async function editPanel(page: Page, id: string) {
  if ((await button(page, "Edit").getAttribute("aria-pressed")) !== "true") await button(page, "Edit").click();
  await panel(page, id).locator(".panel-grip").click();
  await expect(editor(page)).toHaveAttribute("data-panel", id);
}

/** The seven types, each with what its starter leaves for the form to fill. */
const TYPES: { name: string; title: RegExp; size: [number, number]; fill: (e: Locator) => Promise<void> }[] = [
  { name: "stat", title: /^A stat/, size: [6, 4], fill: (e) => e.getByLabel("Metric name").fill("requests_total") },
  {
    name: "ring",
    title: /^A ring/,
    size: [6, 4],
    fill: async (e) => {
      await e.getByLabel("Metric name").nth(0).fill("failed_total");
      await e.getByLabel("Metric name").nth(1).fill("requests_total");
    },
  },
  {
    name: "health",
    title: /^Health/,
    size: [6, 4],
    fill: async (e) => {
      await e.getByRole("button", { name: "Add a tile" }).click();
      await e.getByLabel("Part", { exact: true }).selectOption("web");
    },
  },
  { name: "timeseries", title: /^A time series/, size: [12, 6], fill: (e) => e.getByLabel("Metric name").fill("requests_total") },
  { name: "bars", title: /^Bars/, size: [6, 5], fill: async () => {} },
  { name: "geo", title: /^Where people are/, size: [6, 5], fill: async () => {} },
];

for (const type of TYPES) {
  test(`each type is placed, moved, resized, edited and saved by hand: ${type.name}`, async ({ page, context }) => {
    const { world, api } = landing(ONE);
    await serve(context, api);
    await open(page, FOLLOWING);
    await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
    await button(page, "+ Panel").click();
    await page.getByRole("dialog", { name: "Add a panel" }).getByRole("button", { name: type.title }).click();
    // At freePlace's answer for its starter's size, with freeId's id.
    const at = freePlace([{ id: "first", type: "stat", grid: { x: 0, y: 0, w: 6, h: 4 } }], ...type.size);
    const id = freeId([{ id: "first", type: "stat", grid: { x: 0, y: 0, w: 6, h: 4 } }], type.name);
    await expect(panel(page, id)).toBeVisible();
    await expect(editor(page)).toHaveAttribute("data-panel", id);
    await expect.poll(() => placed(page, id)).toEqual(at);

    const { column, row } = await cells(page);
    await drag(page, panel(page, id).locator(".panel-grip"), 2 * column, row);
    const moved = { ...at, x: at.x + 2, y: at.y + 1 };
    // The grid's own stylesheet eases a dropped panel into place: its place is read once it is there.
    await expect.poll(() => placed(page, id)).toEqual(moved);
    await expect(editor(page).getByLabel("x", { exact: true })).toHaveValue(String(moved.x));
    await drag(page, item(page, id).locator(".react-resizable-handle"), column, 0);
    const sized = { ...moved, w: moved.w + 1 };
    await expect.poll(() => placed(page, id)).toEqual(sized);
    // The other panel stood where it was.
    expect(await placed(page, "first")).toEqual({ x: 0, y: 0, w: 6, h: 4 });

    await editor(page).getByLabel("Title").fill(`Mine, a ${type.name}`);
    await type.fill(editor(page));
    await expect(panel(page, id).locator(".panel-head h2")).toHaveText(`Mine, a ${type.name}`);
    await button(page, "Save").click();
    await expect.poll(() => puts(world).length).toBe(1);
    const sent = puts(world)[0];
    expect(sent.headers["if-match"]).toBe('"1"');
    const saved = body(sent).panels.find((p) => p.id === id)!;
    expect(saved.type).toBe(type.name);
    expect(gridOf(saved.grid)).toEqual(sized);
    expect(saved.title).toBe(`Mine, a ${type.name}`);
    await expect(page.locator(".board-bar")).toContainText("Saved as version 2");
    await expect(live(page)).toHaveText("Saved as version 2");
    expect(world.head("standin", "overview").version).toBe(2n);
    expect(await violations(page)).toEqual([]);
  });
}

test("each type is placed, moved, resized, edited and saved by hand: living-drawing", async ({ page, context }) => {
  const { world, api } = landing(ONE);
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  await button(page, "+ Panel").click();
  await page.getByRole("dialog", { name: "Add a panel" }).getByRole("button", { name: /^The living drawing/ }).click();
  const known: Panel[] = [{ id: "first", type: "stat", grid: { x: 0, y: 0, w: 6, h: 4 } }];
  const at = freePlace(known, 24, 8);
  const id = freeId(known, "living-drawing");
  await expect(panel(page, id)).toBeVisible();
  await expect(editor(page)).toHaveAttribute("data-panel", id);
  await expect.poll(() => placed(page, id)).toEqual(at);
  // Its starter draws every part of the project.
  await expect(panel(page, id).locator(".react-flow__node")).toHaveCount(5);

  // The drawing is 24 wide: its grip moves it one row down, and its corner narrows it by one.
  const { column, row } = await cells(page);
  await drag(page, panel(page, id).locator(".panel-grip"), 0, row);
  const moved = { ...at, y: at.y + 1 };
  await expect.poll(() => placed(page, id)).toEqual(moved);
  await expect(editor(page).getByRole("region", { name: "Place on the grid" }).getByLabel("y", { exact: true })).toHaveValue(String(moved.y));
  await drag(page, item(page, id).locator(".react-resizable-handle"), -column, 0);
  const sized = { ...moved, w: 23 };
  await expect.poll(() => placed(page, id)).toEqual(sized);
  expect(await placed(page, "first")).toEqual({ x: 0, y: 0, w: 6, h: 4 });

  await editor(page).getByLabel("Title").fill("Mine, a living-drawing");
  // Its form names the parts to draw: output is taken out.
  await editor(page).getByLabel("Draw Output", { exact: true }).uncheck();
  await expect(panel(page, id).locator('.react-flow__node[data-id="output"]')).toHaveCount(0);
  await expect(panel(page, id).locator(".panel-head h2")).toHaveText("Mine, a living-drawing");
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  const sent = puts(world)[0];
  expect(sent.headers["if-match"]).toBe('"1"');
  const saved = body(sent).panels.find((p) => p.id === id)! as ReturnType<typeof body>["panels"][number] & { options: { parts: { part: string }[] } };
  expect(saved.type).toBe("living-drawing");
  expect(gridOf(saved.grid)).toEqual(sized);
  expect(saved.title).toBe("Mine, a living-drawing");
  expect(saved.options.parts.map((p) => p.part)).toEqual(["web", "store", "landing", "curated"]);
  await expect(page.locator(".board-bar")).toContainText("Saved as version 2");
  await expect(live(page)).toHaveText("Saved as version 2");
  expect(world.head("standin", "overview").version).toBe(2n);
  expect(await violations(page)).toEqual([]);
});

/** Presses Tab, or Shift+Tab, until the element given has focus. */
async function tabTo(page: Page, target: Locator, back = false) {
  for (let i = 0; i < 80 && !(await target.evaluate((e) => e === document.activeElement)); i++) await page.keyboard.press(back ? "Shift+Tab" : "Tab");
  await expect(target).toBeFocused();
}

test("a panel is added, sized and saved by keyboard alone", async ({ page, context }) => {
  const { world, api } = landing(ONE);
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  const shownV = await page.getByTestId("shown-v").textContent();
  // Every step by keys: Tab and Shift+Tab, never a call that moves focus.
  await tabTo(page, button(page, "Edit"));
  await page.keyboard.press("Enter");
  await expect(button(page, "Edit")).toHaveAttribute("aria-pressed", "true");
  await tabTo(page, button(page, "+ Panel"), true);
  await page.keyboard.press("Enter");
  const add = page.getByRole("dialog", { name: "Add a panel" });
  // Focus goes to the list's first type, the drawing; the stat is reached from there.
  await expect(add.locator("ul button").first()).toBeFocused();
  await tabTo(page, add.getByRole("button", { name: /^A stat/ }));
  await page.keyboard.press("Enter");
  await expect(editor(page)).toHaveAttribute("data-panel", "stat");
  // Focus goes into the new panel's side editor.
  await expect(editor(page).getByLabel("Title")).toBeFocused();
  await tabTo(page, editor(page).getByLabel("Metric name"));
  // A bracket typed in a field is typed, and V does not move.
  await page.keyboard.type("requests_total[");
  await expect(editor(page).getByLabel("Metric name")).toHaveValue("requests_total[");
  await page.keyboard.press("Backspace");
  await expect(page.getByTestId("shown-v")).toHaveText(shownV!);
  expect(new URL(page.url()).searchParams.get("v")).toBeNull();
  for (const [name, value] of [["x", "6"], ["w", "8"]]) {
    await tabTo(page, editor(page).getByLabel(name, { exact: true }));
    await page.keyboard.press("ControlOrMeta+a");
    await page.keyboard.type(value);
  }
  await expect.poll(() => placed(page, "stat")).toEqual({ x: 6, y: 0, w: 8, h: 4 });
  // Closing the side editor gives focus to the panel's grip.
  await tabTo(page, editor(page).getByRole("button", { name: "Close the side editor" }), true);
  await page.keyboard.press("Enter");
  await expect(editor(page)).toHaveCount(0);
  await expect(panel(page, "stat").locator(".panel-grip")).toBeFocused();
  await expect(button(page, "Save")).toBeVisible();
  await tabTo(page, button(page, "Save"), true);
  await page.keyboard.press("Enter");
  await expect.poll(() => puts(world).length).toBe(1);
  expect(gridOf(body(puts(world)[0]).panels.find((p) => p.id === "stat")!.grid)).toEqual({ x: 6, y: 0, w: 8, h: 4 });
  await expect(live(page)).toHaveText("Saved as version 2");
  await expect(button(page, "Edit")).toBeFocused();
  expect(await violations(page)).toEqual([]);
});

test("the side editor shows the result as it changes", async ({ page, context }) => {
  const { world, api } = landing(ONE, (url) => {
    if (url.pathname !== "/v1/app/series" || url.searchParams.get("fn") !== "increase") return undefined;
    const q = url.searchParams;
    const [from, to] = [BigInt(q.get("from")!), BigInt(q.get("to")!)];
    const step = BigInt(Math.round(Number(q.get("step_s")) * 1e9));
    const steps: bigint[] = [];
    for (let t = from; t <= to; t += step) steps.push(t);
    return { k: BigInt(q.get("k")!), from, to, step_s: Number(q.get("step_s")), available_from: 0, steps, series: [{ labels: {}, values: steps.map(() => 7) }], refused: [], ties: [], project: { name: "standin", version: BigInt(q.get("project_version")!) } };
  });
  await serve(context, api);
  await open(page, FOLLOWING);
  const figure = page.locator('[data-figure="first/figure"]');
  await expect(figure).toHaveText("2.00/s");
  await editPanel(page, "first");
  await editor(page).getByLabel("Unit").fill("ms");
  await expect(figure).toHaveText(/^2[.0]* ?ms$/);
  expect(puts(world)).toEqual([]);

  const asked = Date.now();
  await editor(page).getByLabel("Function").selectOption("increase");
  await expect.poll(() => world.of("/v1/app/series").some((a) => a.url.searchParams.get("fn") === "increase"), { timeout: 1000 }).toBe(true);
  expect(Date.now() - asked).toBeLessThan(1000);
  await expect(figure).toContainText("7");
  expect(await violations(page)).toEqual([]);
});

test("fifty changes on a held page stay within the board's bounds", async ({ page, context }) => {
  const { api } = landing(ONE);
  await serve(context, api);
  await open(page, HELD);
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  await editPanel(page, "first");
  for (let i = 1; i <= 50; i++) await editor(page).getByLabel("Unit").fill(`u${i}`);
  await expect(page.locator('[data-figure="first/figure"]')).toContainText("u50");
  const [flying, waiting, kept, bytes] = (await page.locator("main.board").getAttribute("data-work"))!.split("/").map(Number);
  expect(flying).toBeLessThanOrEqual(6);
  expect(waiting).toBeLessThanOrEqual(256);
  expect(kept).toBeLessThanOrEqual(256);
  expect(bytes).toBeLessThanOrEqual(64 * 1024 * 1024);
  expect(await violations(page)).toEqual([]);
});

test("a change is checked as it is made, and an old check is ignored", async ({ page, context }) => {
  const held1 = held();
  let checks = 0;
  const { world, api } = landing(ONE, async (url) => {
    if (url.pathname !== "/v1/check/dashboard") return undefined;
    checks += 1;
    // The first check of an edit is held back, and says a problem that is not the newest's.
    if (checks === 2) {
      await held1.until;
      return new (await import("./mock")).Status(422, "the dashboard is not taken: 1 problem", { problems: [{ at: "/panels/0/title", why: "a problem of revision 1 alone" }] });
    }
    return undefined;
  });
  world.check = checkNames;
  await serve(context, api);
  await page.addInitScript(() => {
    new MutationObserver(() => {
      if (document.body?.textContent?.includes("a problem of revision 1 alone")) (window as unknown as { sawOld: boolean }).sawOld = true;
    }).observe(document, { subtree: true, childList: true, characterData: true });
  });
  await open(page, FOLLOWING);
  await editPanel(page, "first");

  // Revision 1's check is held; revision 2 is made: its own check is asked, the held one let go
  // unanswered, and the grid moves from the preview, the stored text, only to revision 2.
  await editor(page).getByLabel("Title").fill("One");
  await expect.poll(() => checks).toBe(2);
  await expect(panel(page, "first").locator(".panel-head h2")).toHaveText("First");
  await editor(page).getByLabel("Title").fill("Two");
  await expect.poll(() => checks).toBe(3);
  await expect(panel(page, "first").locator(".panel-head h2")).toHaveText("Two");
  await expect(button(page, "Save")).toBeVisible();
  // The old check's answer, sent at last, is taken by nothing.
  held1.letGo();
  await page.waitForTimeout(600);
  await expect(panel(page, "first").locator(".panel-head h2")).toHaveText("Two");
  await expect(button(page, "Save")).toBeVisible();
  expect(await page.evaluate(() => (window as unknown as { sawOld?: boolean }).sawOld)).toBeUndefined();

  // Emptying the metric's name: the check answers at its pointer, said under its field, and Save is not offered.
  await editor(page).getByLabel("Metric name").fill("");
  const field = editor(page).locator('[data-problem="/panels/0/queries/0/name"]');
  await expect(field).toHaveText("a metric's name has 1 character at least");
  await expect(button(page, "Save")).toHaveCount(0);
  await expect(live(page)).toHaveText("The document has 1 problem");
  expect(puts(world)).toEqual([]);
  expect(await violations(page)).toEqual([]);
});

test("the draft's steps take a check only of its newest revision", () => {
  const text = `${JSON.stringify({ schema: "infrensic.dashboard/1", title: "T", project: "p", panels: [] })}\n`;
  let d: Draft = draftOf("s", 5n, text, 2n, "p");
  d = step(d, { do: "set", pointer: "/title", value: "One" })!;
  d = step(d, { do: "set", pointer: "/title", value: "Two" })!;
  expect(d.rev).toBe(2);
  // Revision 1's check, landing after revision 2 was made, is not taken.
  expect(step(d, { do: "checked", of: { ...checkedOf(d), rev: 1 }, problems: [] })).toBe(d);
  expect(step(d, { do: "checked", of: { ...checkedOf(d), project: "q" }, problems: [] })).toBe(d);
  const checked = step(d, { do: "checked", of: checkedOf(d), problems: [] })!;
  expect(checked.preview).toMatchObject({ rev: 2, doc: { title: "Two" } });
  // A save of revision 2 that lands after revision 3 was made keeps the draft, made from the version saved.
  const sent = step(checked, { do: "sending" })!;
  const later = step(sent, { do: "set", pointer: "/title", value: "Three" })!;
  const after = step(later, { do: "saved", save: sent.sending!.id, version: 6n })!;
  expect(after).toMatchObject({ base: 6n, baseText: sent.text, rev: 3 });
  expect(step(sent, { do: "saved", save: sent.sending!.id, version: 6n })).toBeNull();
  // A save over version 7 names 7 on its PUT, and moves the base only once stored.
  const over = step(after, { do: "sending", over: 7n })!;
  expect([over.base, over.sending!.base]).toEqual([6n, 7n]);
});

test("an edit made while a save flies is kept", async ({ page, context }) => {
  const flying = held();
  let first = true;
  const texts = [1, 2, 3, 4, 5].map((n) => dashboard("standin", `Mine ${n}`, [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "First" })]));
  const { world, api } = landing(texts, async (url, request) => {
    if (url.pathname === DOC && request.method() === "PUT" && first) {
      first = false;
      await flying.until;
    }
    return undefined;
  });
  await serve(context, api);
  await open(page, FOLLOWING);
  await editPanel(page, "first");
  for (const title of ["T1", "T2", "T3"]) await editor(page).getByLabel("Title").fill(title);
  await expect(panel(page, "first").locator(".panel-head h2")).toHaveText("T3");
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  expect(body(puts(world)[0]).panels[0].title).toBe("T3");
  // The user types while the save flies.
  await editor(page).getByLabel("Title").fill("T4");
  flying.letGo();
  await expect(page.locator(".board-bar")).toContainText("Changes not saved, made from version 6");
  await expect(editor(page).getByLabel("Title")).toHaveValue("T4");
  await expect(panel(page, "first").locator(".panel-head h2")).toHaveText("T4");
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(2);
  expect(puts(world)[1].headers["if-match"]).toBe('"6"');
  expect(body(puts(world)[1]).panels[0].title).toBe("T4");
  await expect.poll(() => world.head("standin", "overview").version).toBe(7n);
  expect(JSON.parse(world.head("standin", "overview").text).panels[0].title).toBe("T4");
  await expect(live(page)).toHaveText("Saved as version 7");
  expect(await violations(page)).toEqual([]);
});

test("another writer's save is never written over unasked", async ({ page, context }) => {
  const texts = [1, 2, 3, 4, 5].map((n) => dashboard("standin", `Mine ${n}`, [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "First" })]));
  const { world, api } = landing(texts);
  await serve(context, api);
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await open(page, FOLLOWING);
  await editPanel(page, "first");
  await editor(page).getByLabel("Title").fill("Local edit");
  await expect(button(page, "Save")).toBeVisible();
  world.write("standin", "overview", dashboard("standin", "Remote edit", [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "Remote title" })]), "editor-b");
  // A refresh meanwhile does not redraw the board under the draft.
  await page.clock.fastForward(30_000);
  await expect.poll(() => world.of(DOC).filter((a) => a.method === "GET").length).toBeGreaterThanOrEqual(2);
  await page.waitForTimeout(200);
  await expect(panel(page, "first").locator(".panel-head h2")).toHaveText("Local edit");

  await button(page, "Save").click();
  const at6 = new Date(Number(world.head("standin", "overview").at_ns / 1_000_000n)).toISOString().slice(11, 19);
  // The bar stays on the draft's version, and says who saved the newer one.
  await expect(page.getByTestId("version")).toHaveText("Version 5");
  await expect(page.locator(".board-said")).toContainText(`Version 6 was saved by editor-b at ${at6}.`);
  await expect(live(page)).toHaveText(`Version 6 was saved after you began, by editor-b at ${at6}. Your changes are kept here.`);
  expect(world.of(/\/versions\?/).map((a) => a.url.search)).toContain("?before=7&limit=1");
  await expect(button(page, "Open version 6")).toBeVisible();
  // Focus is on the message's first action.
  await expect(button(page, "Open version 6")).toBeFocused();
  await expect(button(page, "Save mine over it")).toBeVisible();
  // Nothing is sent over version 6 until it is asked for.
  await page.waitForTimeout(300);
  expect(puts(world)).toHaveLength(1);
  await expect(editor(page).getByLabel("Title")).toHaveValue("Local edit");

  // The other writer saves again first: the second 412 says the same of version 7.
  world.write("standin", "overview", dashboard("standin", "Remote edit, again", [stat("first", { x: 0, y: 0, w: 6, h: 4 })]), "editor-b");
  await button(page, "Save mine over it").click();
  await expect.poll(() => puts(world).length).toBe(2);
  expect(puts(world)[1].headers["if-match"]).toBe('"6"');
  await expect(live(page)).toContainText("Version 7 was saved after you began, by editor-b at");
  await button(page, "Save mine over it").click();
  await expect.poll(() => puts(world).length).toBe(3);
  expect(puts(world)[2].headers["if-match"]).toBe('"7"');
  await expect.poll(() => world.head("standin", "overview").version).toBe(8n);
  expect(JSON.parse(world.head("standin", "overview").text).panels[0].title).toBe("Local edit");
  expect(await violations(page)).toEqual([]);
});

test("a dashboard removed under a draft can be brought back", async ({ page, context }) => {
  const texts = [1, 2, 3, 4, 5].map((n) => dashboard("standin", `Mine ${n}`, [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "First" })]));
  const { world, api } = boards({ dashboards: { standin: { overview: [dashboard("standin", "The landing")], gone: texts } } });
  await serve(context, api);
  await open(page, `${FOLLOWING}&dash=gone`);
  await editPanel(page, "first");
  await editor(page).getByLabel("Title").fill("Kept");
  await expect(button(page, "Save")).toBeVisible();
  world.remove("standin", "gone", "editor-a");
  await button(page, "Save").click();
  await expect(live(page)).toContainText("This dashboard was removed at version 6, by editor-a at");
  await expect(live(page)).toContainText("Your changes are kept. Save them to bring it back, or discard them.");
  await button(page, "Save to bring it back").click();
  await expect.poll(() => world.of("/v1/projects/standin/dashboards/gone").filter((a) => a.method === "PUT").length).toBe(2);
  const all = world.of("/v1/projects/standin/dashboards/gone").filter((a) => a.method === "PUT");
  expect(all[1].headers["if-match"]).toBe('"6"');
  await expect.poll(() => world.head("standin", "gone")).toMatchObject({ version: 7n, removed: false });
  await expect(live(page)).toHaveText("Saved as version 7");
  expect(await violations(page)).toEqual([]);
});

/** An imported document with tabs, its own key order, custom number formats and text, and panels this page does not draw. */
function importedDocument(): string {
  const html = `<section>${"<p>Où sont les gens ?</p>".repeat(4200)}</section>`.slice(0, 100 * 1024);
  return [
    "{",
    '\t"title": "Où sont les gens",',
    '\t"schema": "infrensic.dashboard/1",',
    '\t"panels": [',
    '\t\t{ "type": "stat", "id": "moved", "grid": { "y": 0, "x": 0, "h": 4, "w": 6 }, "title": "Moved",',
    '\t\t  "queries": [ { "kind": "app-series", "fn": "rate", "id": "rate", "name": "requests_total", "window_s": 60.0 } ],',
    '\t\t  "options": { "figure": { "unit": "req/s", "value": { "query": "rate" } } } },',
    '\t\t{ "id": "share", "type": "ring", "grid": { "x": 12, "y": 0, "w": 6, "h": 4 },',
    '\t\t  "options": { "of": 9007199254740993, "figure": { "value": { "query": "rate" } } },',
    '\t\t  "queries": [ { "id": "rate", "kind": "app-series", "name": "failed_total" } ] },',
    '\t\t{ "id": "rows", "type": "pivot", "grid": { "x": 0.0, "y": 8, "w": 6, "h": 1e0 }, "options": { "query": "q", "limit": 1E2 }, "queries": [ { "id": "q", "kind": "app-logs" } ] },',
    `\t\t{ "id": "custom", "type": "sankey", "grid": { "x": 12, "y": 8, "w": 6, "h": 4 }, "options": { "html": ${JSON.stringify(html)} } }`,
    "\t],",
    '\t"project": "standin",',
    '\t"time": { "default": "1h" }',
    "}",
    "",
  ].join("\n");
}

/** Every object's keys, in order, at each pointer of a tree. */
function keyOrders(tree: unknown, at = ""): Record<string, string[]> {
  if (Array.isArray(tree)) return Object.assign({}, ...tree.map((t, i) => keyOrders(t, `${at}/${i}`)));
  if (typeof tree === "object" && tree !== null && !isLosslessNumber(tree)) {
    const own = { [at || "/"]: Object.keys(tree) };
    return Object.assign(own, ...Object.entries(tree).map(([k, v]) => keyOrders(v, `${at}/${k}`)));
  }
  return {};
}

test("editing preserves untouched fields and formatting in an imported document", async ({ page, context }) => {
  const stored = importedDocument();
  const { world, api } = landing(stored);
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "moved")).toHaveAttribute("data-drawn", "yes");

  // Opening the editor and leaving it with no change sends nothing.
  await editPanel(page, "share");
  await page.keyboard.press("Escape");
  await expect(editor(page)).toHaveCount(0);
  await button(page, "Edit").click();
  await expect(button(page, "Edit")).toHaveAttribute("aria-pressed", "false");
  await page.waitForTimeout(500);
  expect(puts(world)).toEqual([]);

  await button(page, "Edit").click();
  const { column } = await cells(page);
  await drag(page, panel(page, "moved").locator(".panel-grip"), 2 * column, 0);
  await expect.poll(() => placed(page, "moved")).toMatchObject({ x: 2, y: 0 });
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  const sent = puts(world)[0].body!;
  const read = parse(sent) as { panels: { options?: { of?: LosslessNumber; html?: string; limit?: LosslessNumber }; grid: Record<string, LosslessNumber>; queries?: { window_s?: LosslessNumber }[] }[] };
  expect(read.panels[1].options!.of!.value).toBe("9007199254740993");
  expect(read.panels[2].grid.x.value).toBe("0.0");
  expect(read.panels[2].grid.h.value).toBe("1e0");
  expect(read.panels[2].options!.limit!.value).toBe("1E2");
  expect(read.panels[0].queries![0].window_s!.value).toBe("60.0");
  expect(read.panels[3].options!.html).toBe((parse(stored) as typeof read).panels[3].options!.html);
  expect(sent).toContain('"title": "Où sont les gens"');
  // Each object's keys in the order stored.
  expect(keyOrders(parse(sent))).toEqual(keyOrders(parse(stored)));
  // Only the stat's grid differs.
  const was = (parseTree(stored) as { tree: Tree }).tree;
  const now = (parseTree(sent) as { tree: Tree }).tree;
  expect(sameTree(now, was)).toBe(false);
  expect(sameTree(setAt(now, "/panels/0/grid/x", 0), was)).toBe(true);
  expect(await violations(page)).toEqual([]);
});

test("nothing is saved when nothing changed", async ({ page, context }) => {
  const { world, api } = landing(ONE);
  await serve(context, api);
  await open(page, FOLLOWING);
  await button(page, "Edit").click();
  await expect(page.locator(".board-bar")).toContainText("Nothing to save");
  const { column } = await cells(page);
  await drag(page, panel(page, "first").locator(".panel-grip"), 2 * column, 0);
  await expect.poll(() => placed(page, "first")).toMatchObject({ x: 2 });
  await expect(button(page, "Save")).toBeVisible();
  await drag(page, panel(page, "first").locator(".panel-grip"), -2 * column, 0);
  await expect.poll(() => placed(page, "first")).toMatchObject({ x: 0 });
  await expect(page.locator(".board-bar")).toContainText("Nothing to save");
  await expect(button(page, "Save")).toHaveCount(0);
  expect(puts(world)).toEqual([]);
  expect(await violations(page)).toEqual([]);
});

test("the board's bar keeps its height as a draft begins, its check lands, Save is offered and the save is said, at 1280 and at 390", async ({ page, context }) => {
  const shots = process.env.SHOTS;
  const { api } = landing(dashboard("standin", "Checkout at a glance, by route and region", [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "First" })]));
  await serve(context, api);
  const bar = page.locator(".board-bar");
  const height = async () => (await bar.boundingBox())!.height;
  const top = async () => (await page.locator(".board-grid").boundingBox())!.y;
  for (const [width, height_] of [[1280, 800], [390, 844]] as const) {
    await page.setViewportSize({ width: 1280, height: 800 });
    await open(page, FOLLOWING);
    await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
    await page.setViewportSize({ width, height: height_ });
    await expect(page.getByTestId("shown-k")).toContainText("K");
    const was = { height: await height(), top: await top() };
    if (shots) await page.screenshot({ path: `${shots}/bar-${width}-no-draft.png` });
    // Editing is begun at 1280, as it can be only there; the draft is then seen at this width too.
    await page.setViewportSize({ width: 1280, height: 800 });
    await button(page, "Edit").click();
    await expect(bar).toContainText("Nothing to save");
    const { column } = await cells(page);
    await drag(page, panel(page, "first").locator(".panel-grip"), 2 * column, 0);
    await expect(button(page, "Save")).toBeVisible();
    await expect(bar).toContainText(/Changes not saved, made from version \d/);
    await page.setViewportSize({ width, height: height_ });
    expect({ height: await height(), top: await top() }, `${width}: a draft offered for saving`).toEqual(was);
    if (shots) await page.screenshot({ path: `${shots}/bar-${width}-draft.png` });
    await button(page, "Save").click();
    await expect(bar).toContainText(/Saved as version \d/);
    expect({ height: await height(), top: await top() }, `${width}: the save said`).toEqual(was);
    if (shots) await page.screenshot({ path: `${shots}/bar-${width}-saved.png` });
  }
});

test("a panel is duplicated and removed", async ({ page, context }) => {
  const panels = [stat("a", { x: 0, y: 0, w: 6, h: 4 }, { title: "A" }), stat("b", { x: 0, y: 4, w: 6, h: 4 }, { title: "B" })];
  const { world, api } = landing(dashboard("standin", "Two", panels));
  await serve(context, api);
  await open(page, FOLLOWING);
  await editPanel(page, "a");
  await editor(page).getByRole("button", { name: "Duplicate" }).click();
  const known = panels as Panel[];
  const id = freeId(known, "stat");
  await expect(panel(page, id)).toBeVisible();
  await expect.poll(() => placed(page, id)).toEqual(freePlace(known, 6, 4));
  await expect(editor(page)).toHaveAttribute("data-panel", id);
  await expect(panel(page, id).locator(".panel-head h2")).toHaveText("A");
  await editor(page).getByRole("button", { name: "Remove panel" }).click();
  await expect(panel(page, id)).toHaveCount(0);
  await editPanel(page, "a");
  await editor(page).getByRole("button", { name: "Remove panel" }).click();
  await expect(panel(page, "a")).toHaveCount(0);
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  expect(body(puts(world)[0]).panels.map((p) => p.id)).toEqual(["b"]);
  expect(await violations(page)).toEqual([]);
});

/** A part's node in a drawing panel, and its place in the flow's coordinates; the flow's zoom. */
const part = (page: Page, panelId: string, id: string) => panel(page, panelId).locator(`.react-flow__node[data-id="${id}"]`);
const placeOf = (node: Locator) =>
  node.evaluate((n) => {
    const m = new DOMMatrix(getComputedStyle(n).transform);
    return { x: m.e, y: m.f };
  });
const zoomOf = (page: Page, panelId: string) => panel(page, panelId).locator(".react-flow__viewport").evaluate((v) => new DOMMatrix(getComputedStyle(v).transform).a);
/** A part's fields in the drawing's form. */
const partFields = (page: Page, name: string) => editor(page).getByRole("group", { name: `Part ${name}`, exact: true });

test("a part of the drawing is placed by hand and by keys", async ({ page, context }) => {
  // The stand-in's landing: its example places landing at (400, 150).
  const { world, api } = boards();
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  const landingPart = part(page, "flow", "landing");
  expect(await placeOf(landingPart)).toEqual({ x: 400, y: 150 });

  // Outside edit mode, parts do not move, by hand or by keys.
  await drag(page, landingPart.locator("button"), 40, 20);
  await landingPart.locator("button").focus();
  await page.keyboard.press("ArrowRight");
  await page.waitForTimeout(100);
  expect(await placeOf(landingPart)).toEqual({ x: 400, y: 150 });

  // In edit mode, a drag of 40 px and 20 px at zoom 1 moves it by as much in the draft.
  await editPanel(page, "flow");
  await expect(partFields(page, "Landing").getByLabel("x", { exact: true })).toHaveValue("400");
  const zoom = await zoomOf(page, "flow");
  await drag(page, landingPart.locator("button"), 40 * zoom, 20 * zoom);
  await expect(partFields(page, "Landing").getByLabel("x", { exact: true })).toHaveValue("440");
  await expect(partFields(page, "Landing").getByLabel("y", { exact: true })).toHaveValue("170");
  await expect.poll(() => placeOf(landingPart)).toEqual({ x: 440, y: 170 });

  // By keys: 10 an arrow, 1 with Shift. [ typed there does not move V.
  const shownV = await page.getByTestId("shown-v").textContent();
  await landingPart.locator("button").focus();
  for (let i = 0; i < 3; i++) await page.keyboard.press("ArrowRight");
  for (let i = 0; i < 2; i++) await page.keyboard.press("Shift+ArrowDown");
  await page.keyboard.press("[");
  await expect(partFields(page, "Landing").getByLabel("x", { exact: true })).toHaveValue("470");
  await expect(partFields(page, "Landing").getByLabel("y", { exact: true })).toHaveValue("172");
  await expect.poll(() => placeOf(landingPart)).toEqual({ x: 470, y: 172 });
  await expect(landingPart.locator("button")).toBeFocused();
  await expect(page.getByTestId("shown-v")).toHaveText(shownV!);

  // "Arrange" places every drawn part, no two at one place, each at whole numbers within 0 to 10,000:
  // it lays out the drawing of the newest revision, once that is checked and drawn.
  await expect(button(page, "Save")).toBeVisible();
  await expect(page.locator(`.board-grid [data-panel="flow"]`)).toHaveAttribute("data-drawn", "yes");
  await panel(page, "flow").getByRole("button", { name: "Arrange" }).click();
  const ids = ["web", "store", "landing", "curated", "output"];
  await expect.poll(async () => (await Promise.all(ids.map((id) => placeOf(part(page, "flow", id))))).some((p) => p.x === 190 && p.y === 282)).toBe(false);
  await expect(button(page, "Save")).toBeVisible();
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  const parts = (JSON.parse(puts(world)[0].body!) as { panels: { id: string; options: { parts: { part: string; x: number; y: number }[] } }[] }).panels.find((p) => p.id === "flow")!.options.parts;
  expect(parts.map((p) => p.part)).toEqual(ids);
  for (const p of parts) {
    expect(Number.isInteger(p.x) && Number.isInteger(p.y)).toBe(true);
    expect(p.x >= 0 && p.x <= 10_000 && p.y >= 0 && p.y <= 10_000).toBe(true);
  }
  expect(new Set(parts.map((p) => `${p.x} ${p.y}`)).size).toBe(parts.length);
  // ELK's layered layout, left to right: web, whose edge leads to store, is left of it.
  const x = (id: string) => parts.find((p) => p.part === id)!.x;
  expect(x("web")).toBeLessThan(x("store"));
  expect(await violations(page)).toEqual([]);
});

test("the living drawing's options form and starter", async ({ page, context }) => {
  const { world, api } = landing(ONE);
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  await button(page, "+ Panel").click();
  await page.getByRole("dialog", { name: "Add a panel" }).getByRole("button", { name: /^The living drawing/ }).click();
  const id = "living-drawing";
  await expect(editor(page)).toHaveAttribute("data-panel", id);

  // The starter draws every part of the project, in its order, left to right on one row.
  const ids = ["web", "store", "landing", "curated", "output"];
  await expect(panel(page, id).locator(".react-flow__node")).toHaveCount(5);
  const places = await Promise.all(ids.map((p) => placeOf(part(page, id, p))));
  for (let i = 1; i < places.length; i++) {
    expect(places[i].y).toBe(places[0].y);
    expect(places[i].x).toBeGreaterThan(places[i - 1].x);
  }
  // The form lists the project's parts to draw, each drawn now.
  for (const name of ["web", "store", "Landing", "Curated", "Output"]) await expect(editor(page).getByLabel(`Draw ${name}`, { exact: true })).toBeChecked();
  await editor(page).getByLabel("Draw Output", { exact: true }).uncheck();
  await expect(part(page, id, "output")).toHaveCount(0);
  await expect(partFields(page, "Output")).toHaveCount(0);

  // A query, then a figure of web that reads it, and a panel web opens.
  await editor(page).getByLabel("Add a query").selectOption("app-series");
  await editor(page).getByLabel("Metric name").fill("requests_total");
  await partFields(page, "web").getByRole("button", { name: "Add a figure" }).click();
  const figure = editor(page).getByRole("group", { name: "Figure 1 of web", exact: true });
  await figure.getByLabel("Unit").fill("req/s");
  await figure.getByLabel("Label").fill("requests a second");
  await expect(panel(page, id).locator(`[data-figure="${id}/web/0"]`)).toHaveAttribute("data-value", /.+/);
  await partFields(page, "web").getByRole("button", { name: "Add a panel it opens" }).click();
  await partFields(page, "web").getByLabel("Opens, panel 1").fill("first");
  await expect(part(page, id, "web").locator("button")).toHaveAttribute("aria-label", /Opens First\.$/);

  // An edge, from web to store, with a rate.
  await editor(page).getByRole("button", { name: "Add an edge" }).click();
  const edgeFields = editor(page).getByRole("group", { name: "Edge 1", exact: true });
  await edgeFields.getByLabel("From").selectOption("web");
  await edgeFields.getByLabel("To").selectOption("store");
  await expect(panel(page, id).locator('[data-edge="web>store"]')).toHaveCount(1);
  await edgeFields.getByRole("button", { name: "Give it a rate" }).click();
  await edgeFields.getByRole("group", { name: "Rate of edge 1" }).getByLabel("Unit").fill("req/s");
  await expect(panel(page, id).locator('[data-edge="web>store"] circle.dot').first()).toBeAttached();

  // web's x, typed, places it.
  await partFields(page, "web").getByLabel("x", { exact: true }).fill("300");
  await expect.poll(() => placeOf(part(page, id, "web")).then((p) => p.x)).toBe(300);

  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  const saved = (JSON.parse(puts(world)[0].body!) as { panels: { id: string; options: unknown; queries: unknown }[] }).panels.find((p) => p.id === id)!;
  const y = places[0].y;
  expect(saved.queries).toEqual([{ id: "a", kind: "app-series", name: "requests_total" }]);
  expect(saved.options).toEqual({
    parts: [
      { part: "web", x: 300, y, figures: [{ value: { query: "a" }, unit: "req/s", label: "requests a second" }], opens: ["first"] },
      { part: "store", x: places[1].x, y },
      { part: "landing", x: places[2].x, y },
      { part: "curated", x: places[3].x, y },
    ],
    edges: [{ from_part: "web", to_part: "store", rate: { value: { query: "a" }, unit: "req/s" } }],
  });
  expect(await violations(page)).toEqual([]);
});

test("a panel of a type this page does not draw is shown as its JSON", async ({ page, context }) => {
  const doc = dashboard("standin", "Undrawn", [
    stat("first", { x: 0, y: 0, w: 6, h: 4 }),
    { id: "custom", type: "sankey", title: "Custom", grid: { x: 12, y: 0, w: 6, h: 4 }, options: { html: '<p id="planted">x</p><script>window.planted = 1</script>' } },
  ]);
  const { api } = landing(doc);
  await serve(context, api);
  await open(page, FOLLOWING);
  await editPanel(page, "custom");
  await expect(editor(page).locator("pre")).toContainText('"html": "<p id=\\"planted\\">x</p><script>window.planted = 1</script>"');
  await expect(editor(page)).toContainText("Edit it in { } JSON");
  await expect(editor(page).getByRole("textbox")).toHaveCount(0);
  await expect(page.locator("#planted")).toHaveCount(0);
  await expect(page.locator("iframe")).toHaveCount(0);
  expect(await page.evaluate(() => (window as unknown as { planted?: unknown }).planted)).toBeUndefined();
  expect(await violations(page)).toEqual([]);
});

test("leaving with changes not saved asks first", async ({ page, context }) => {
  const { api } = boards({ dashboards: { standin: { overview: [ONE], other: [dashboard("standin", "Other")] } } });
  await serve(context, api);
  await open(page, `${FOLLOWING}&dash=other`);
  await expect(page.locator(".board")).toContainText("This dashboard has no panels yet");
  // To the landing, a new entry: Back has somewhere to go.
  await page.getByTestId("dashboard").click();
  await page.getByRole("link", { name: /^Mine/ }).click();
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  const address = page.url();
  await editPanel(page, "first");
  await editor(page).getByLabel("Title").fill("Not saved");

  const asked: string[] = [];
  page.on("dialog", (d) => {
    asked.push(`${d.type()}: ${d.message()}`);
    void d.dismiss();
  });
  await page.getByTestId("dashboard").click();
  await page.getByRole("link", { name: /^Other/ }).click();
  await expect.poll(() => asked).toEqual(["confirm: Leave without saving your changes to Mine?"]);
  expect(page.url()).toBe(address);
  await expect(editor(page).getByLabel("Title")).toHaveValue("Not saved");

  await page.keyboard.press("Escape");
  await page.goBack();
  await expect.poll(() => asked.length).toBe(2);
  expect(asked[1]).toBe("confirm: Leave without saving your changes to Mine?");
  await expect.poll(() => page.url()).toBe(address);
  await expect(panel(page, "first").locator(".panel-head h2")).toHaveText("Not saved");

  // Closing the tab asks too.
  expect(await page.evaluate(() => new Promise<boolean>((done) => {
    const e = new Event("beforeunload", { cancelable: true });
    window.dispatchEvent(e);
    done(e.defaultPrevented);
  }))).toBe(true);
  expect(await violations(page)).toEqual([]);
});

test("editing needs a window wide enough", async ({ page, context }) => {
  const panels = [stat("c", { x: 0, y: 4, w: 6, h: 4 }), stat("b", { x: 12, y: 0, w: 6, h: 4 }), stat("a", { x: 0, y: 0, w: 6, h: 4 })];
  const { api } = landing(dashboard("standin", "Narrow", panels));
  await serve(context, api);
  await page.setViewportSize({ width: 390, height: 844 });
  await open(page, FOLLOWING);
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(3);
  await button(page, "Edit").click();
  await expect(page.getByText("Editing needs a window 1200 px wide or more")).toBeVisible();
  await expect(button(page, "Edit")).toHaveAttribute("aria-pressed", "false");
  await expect(page.locator(".panel-grip")).toHaveCount(0);
  expect(await page.locator(".board-stack [data-panel]").evaluateAll((els) => els.map((e) => (e as HTMLElement).dataset.panel))).toEqual(["a", "b", "c"]);
  expect(await violations(page)).toEqual([]);
});

/**
 * Marks the panel's element and watches the board from now: whether that element is still the
 * one drawn (no cell was mounted again), and whether the panels were ever stacked.
 */
async function watchCells(page: Page, id: string) {
  const cell = page.locator(`.board-cell [data-panel="${id}"]`);
  await cell.evaluate((el) => {
    (el as HTMLElement & { __kept?: boolean }).__kept = true;
    const w = window as unknown as { __stacked: boolean };
    w.__stacked = false;
    new MutationObserver(() => {
      if (document.querySelector(".board-stack")) w.__stacked = true;
    }).observe(document.body, { subtree: true, childList: true, attributes: true, attributeFilter: ["class"] });
  });
  return async () => ({
    kept: await cell.evaluate((el) => (el as HTMLElement & { __kept?: boolean }).__kept === true),
    stacked: await page.evaluate(() => (window as unknown as { __stacked: boolean }).__stacked),
  });
}

// The grid measured its width with the JSON pane beside it: on the render that closed the pane,
// that narrow width stacked the panels, and every cell was mounted again, twice.
test("closing the JSON pane on a wide window keeps the grid: no panel is stacked or drawn again", async ({ page, context }) => {
  const { api } = landing(ONE);
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  await button(page, "{ } JSON").click();
  await expect(page.getByRole("textbox", { name: "The dashboard's JSON" })).toBeVisible();
  await expect(page.locator(".board-grid")).not.toHaveClass(/board-stack/);
  const seen = await watchCells(page, "first");
  await button(page, "{ } JSON").click();
  await expect(page.getByRole("textbox", { name: "The dashboard's JSON" })).toBeHidden();
  await page.waitForTimeout(300);
  expect(await seen()).toEqual({ kept: true, stacked: false });
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  expect(await violations(page)).toEqual([]);
});

// Not reported: leaving edit mode with the side editor open widens the grid at the same render.
test("leaving edit mode with the side editor open keeps the grid: no panel is stacked or drawn again", async ({ page, context }) => {
  const { api } = landing(ONE);
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  await editPanel(page, "first");
  const seen = await watchCells(page, "first");
  await button(page, "Edit").click();
  await expect(editor(page)).toBeHidden();
  await page.waitForTimeout(300);
  expect(await seen()).toEqual({ kept: true, stacked: false });
  expect(await violations(page)).toEqual([]);
});

test("a panel's resize corner is shown only in edit mode", async ({ page, context }) => {
  const { api } = landing(ONE);
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  const corner = item(page, "first").locator(".react-resizable-handle");
  // Outside edit mode the board is read, not arranged: no corner is drawn.
  await expect(corner).toBeHidden();
  await button(page, "Edit").click();
  await expect(button(page, "Edit")).toHaveAttribute("aria-pressed", "true");
  await expect(corner).toBeVisible();
  await button(page, "Edit").click();
  await expect(button(page, "Edit")).toHaveAttribute("aria-pressed", "false");
  await expect(corner).toBeHidden();
  expect(await violations(page)).toEqual([]);
});
