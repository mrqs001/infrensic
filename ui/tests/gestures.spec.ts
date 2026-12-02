import { expect, test, type BrowserContext, type Locator, type Page } from "@playwright/test";
import { freePlace } from "../src/dash/draft";
import { fitPlaces, joined } from "../src/dash/drawing";
import { parseTree, setAt, writeTree, type Tree } from "../src/dash/lossless";
import type { PartsAt } from "../src/dash/readings";
import type { Project } from "../src/types";
import { boards, dashboard, example, held, mapAnswer, partState, project, seriesAnswer, stat, type Asked, type BoardWorld } from "./boards";
import { Status, open, serve } from "./mock";

// The form's fields, the gestures that edit, and the living drawing: each writes only what it
// changed, by the panel's and the part's own ids, into the newest revision; and the drawing says
// what the check, the map and the thresholds say of each part and edge.
test.use({ timezoneId: "UTC", viewport: { width: 1440, height: 900 } });

const FOLLOWING = "?view=board&project=standin";
const DOC = "/v1/projects/standin/dashboards/overview";

const panel = (page: Page, id: string) => page.locator(`.board-grid [data-panel="${id}"]`);
const editor = (page: Page) => page.locator("aside.editor");
const live = (page: Page) => page.locator(".board-live");
const button = (page: Page, name: string | RegExp) => page.getByRole("button", { name, exact: typeof name === "string" });
const puts = (world: BoardWorld): Asked[] => world.of(DOC).filter((a) => a.method === "PUT");
/** A text with no white space outside its strings, near enough for these documents. */
const tight = (text: string) => text.replace(/\s+/g, "");
const part = (page: Page, panelId: string, id: string) => panel(page, panelId).locator(`.react-flow__node[data-id="${id}"]`);
const placeOf = (node: Locator) =>
  node.evaluate((n) => {
    const m = new DOMMatrix(getComputedStyle(n).transform);
    return { x: m.e, y: m.f };
  });
const edge = (page: Page, key: string) => page.locator(`[data-edge="${key}"]`);
const viewport = (page: Page) => panel(page, "flow").locator(".react-flow__viewport").evaluate((v) => getComputedStyle(v).transform);

async function editPanel(page: Page, id: string) {
  if ((await button(page, "Edit").getAttribute("aria-pressed")) !== "true") await button(page, "Edit").click();
  await panel(page, id).locator(".panel-grip").click();
  await expect(editor(page)).toHaveAttribute("data-panel", id);
}

const centre = (b: { x: number; y: number; width: number; height: number }) => ({ x: b.x + b.width / 2, y: b.y + b.height / 2 });
async function drag(page: Page, handle: Locator, dx: number, dy: number) {
  const from = centre((await handle.boundingBox())!);
  await page.mouse.move(from.x, from.y);
  await page.mouse.down();
  for (let i = 1; i <= 10; i++) await page.mouse.move(from.x + (dx * i) / 10, from.y + (dy * i) / 10);
  await page.mouse.up();
}

/** A world whose checks are held while `hold` is set: the preview stays where it was. */
function holding(texts?: string[]) {
  const gate: { now: ReturnType<typeof held> | null } = { now: null };
  const made = boards(texts ? { dashboards: { standin: { overview: texts } } } : {}, async (url) => {
    if (url.pathname === "/v1/check/dashboard" && gate.now) await gate.now.until;
    return undefined;
  });
  return { ...made, hold: () => (gate.now = held()), letGo: () => gate.now?.letGo() };
}

/** Before the page's scripts: ELK's worker is given no message while `window.__elkHeld` is set, until `window.__elkGo()`. */
async function holdElk(page: Page) {
  await page.addInitScript(() => {
    const w = window as unknown as { __elkHeld: boolean; __elkGo: () => void; Worker: typeof Worker };
    const queue: (() => void)[] = [];
    const Real = w.Worker;
    w.__elkHeld = false;
    w.__elkGo = () => {
      w.__elkHeld = false;
      for (const f of queue.splice(0)) f();
    };
    w.Worker = class extends Real {
      postMessage(...given: unknown[]) {
        const send = () => (Real.prototype.postMessage as (...a: unknown[]) => void).apply(this, given);
        if (w.__elkHeld) queue.push(send);
        else send();
      }
    };
  });
}

// ---- The form's fields. ----

test("a number field saves the digits it shows", async ({ page, context }) => {
  const { world, api } = boards({ dashboards: { standin: { overview: [dashboard("standin", "Mine", [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "First" })])] } } });
  await serve(context, api);
  await open(page, FOLLOWING);
  await editPanel(page, "first");
  await editor(page).getByLabel("Failing above").fill("9007199254740993");
  await expect(button(page, "Save")).toBeVisible();
  await expect(editor(page).getByLabel("Failing above")).toHaveValue("9007199254740993");
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  expect(puts(world)[0].body).toContain('"failing_above": 9007199254740993');
});

test("a figure switched to another query keeps its field and reduce, and a workload's namespace is changed alone", async ({ page, context }) => {
  const queries = [
    { id: "a", kind: "log-stats", agg: ["count"] },
    { id: "b", kind: "log-stats", agg: ["count"] },
    { id: "w", kind: "workload-metrics", workload: { name: "api", namespace: "shop", kind: "K8s", authority: "cluster:lab" } },
  ];
  const doc = dashboard("standin", "Mine", [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "First", options: { figure: { value: { query: "a", field: "count", reduce: "sum" }, unit: "req/s" } }, queries })]);
  const { world, api } = boards({ dashboards: { standin: { overview: [doc] } } });
  await serve(context, api);
  await open(page, FOLLOWING);
  await editPanel(page, "first");
  await editor(page).getByLabel("Reads").selectOption("b");
  await editor(page).getByRole("group", { name: /^Query w:/ }).getByLabel("Workload namespace").fill("other");
  await expect(button(page, "Save")).toBeVisible();
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  const sent = tight(puts(world)[0].body!);
  expect(sent).toContain('"value":{"query":"b","field":"count","reduce":"sum"}');
  expect(sent).toContain('"workload":{"name":"api","namespace":"other","kind":"K8s","authority":"cluster:lab"}');
});

test("a number field shows the token the document holds, after the form is closed and opened again", async ({ page, context }) => {
  // Failing above as typed; slow above as the document was written, never typed: neither is a number JavaScript holds.
  const text = dashboard("standin", "Mine", [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "First", options: { figure: { value: { query: "rate" }, unit: "req/s", slow_above: 1 } } })]).replace('"slow_above": 1', '"slow_above": 9007199254740993.0');
  const { world, api } = boards({ dashboards: { standin: { overview: [text] } } });
  await serve(context, api);
  await open(page, FOLLOWING);
  await editPanel(page, "first");
  await expect(editor(page).getByLabel("Slow above")).toHaveValue("9007199254740993.0");
  await editor(page).getByLabel("Failing above").fill("9007199254740993e0");
  await expect(button(page, "Save")).toBeVisible();
  await page.getByRole("button", { name: "Close the side editor" }).click();
  await expect(editor(page)).toHaveCount(0);
  await panel(page, "first").locator(".panel-grip").click();
  await expect(editor(page).getByLabel("Failing above")).toHaveValue("9007199254740993e0");
  await expect(editor(page).getByLabel("Slow above")).toHaveValue("9007199254740993.0");
  await editor(page).getByLabel("Unit").fill("ms");
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  expect(puts(world)[0].body).toContain('"slow_above": 9007199254740993.0');
  expect(puts(world)[0].body).toContain('"failing_above": 9007199254740993e0');
});

/** A document's text with `kN` keys written as `N`: keys a JavaScript object would put first, in the order written. */
const integerKeys = (text: string) => text.replace(/"k(\d+)"/g, '"$1"');

test("every object's members keep the order written, whatever the keys, through an edit of the tree", () => {
  const text = integerKeys(`${JSON.stringify({ k10: "ten", k2: "two", deep: { k30: [{ k4: "four", k1: "one" }], k0: "zero", b: 1 } }, null, 2)}\n`);
  const parsed = parseTree(text);
  if (!("tree" in parsed)) throw new Error(`not parsed: ${parsed.problem.why}`);
  expect(writeTree(parsed.tree)).toBe(text);
  // An edit at each depth: the members around it stay where they were; a new one goes last; one taken out leaves the rest.
  expect(writeTree(setAt(parsed.tree, "/2", "TWO"))).toBe(text.replace('"two"', '"TWO"'));
  expect(writeTree(setAt(parsed.tree, "/deep/30/0/1", "ONE"))).toBe(text.replace('"one"', '"ONE"'));
  expect(writeTree(setAt(parsed.tree, "/deep/b", undefined))).toBe(text.replace(',\n    "b": 1', ""));
  expect(writeTree(setAt(parsed.tree, "/deep/30/0/3", "three"))).toBe(text.replace('"1": "one"', '"1": "one",\n        "3": "three"'));
  // A value put whole keeps its own order too.
  const moved = setAt(setAt(parsed.tree, "/deep", undefined), "/again", (parsed.tree as Record<string, Tree>).deep);
  expect(writeTree(moved)).toContain(integerKeys(`"again": {\n    "k30": [\n      {\n        "k4": "four",\n        "k1": "one"`));
});

test("an edit in the form leaves an opaque object's integer keys in the order written", async ({ page, context }) => {
  const later = { id: "later", type: "later-type", title: "Later", grid: { x: 6, y: 0, w: 6, h: 4 }, options: { k10: "ten", k2: "two", nested: { k30: [{ k4: "four", k1: "one" }], k0: "zero" } } };
  const text = integerKeys(dashboard("standin", "Mine", [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "First" }), later]));
  const { world, api } = boards({ dashboards: { standin: { overview: [text] } } });
  await serve(context, api);
  await open(page, FOLLOWING);
  await editPanel(page, "first");
  await editor(page).getByLabel("Title").fill("Second");
  await expect(button(page, "Save")).toBeVisible();
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  expect(puts(world)[0].body).toBe(text.replace('"title": "First"', '"title": "Second"'));
});

// ---- The gestures: only what they changed, by id, into the newest revision. ----

test("a drag writes only what it moved, over an edit not yet checked", async ({ page, context }) => {
  const one = dashboard("standin", "Mine", [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "First" })]);
  const { world, api, hold, letGo } = holding([one]);
  await serve(context, api);
  await open(page, FOLLOWING);
  await editPanel(page, "first");
  hold();
  await editor(page).getByRole("region", { name: "Place on the grid" }).getByLabel("w", { exact: true }).fill("8");
  // The preview is still 6 wide: the drag moves it two columns.
  const grid = (await page.locator(".board-grid").boundingBox())!;
  const column = (grid.width - 2 * 16 - 23 * 12) / 24 + 12;
  await drag(page, panel(page, "first").locator(".panel-grip"), 2 * column, 0);
  await expect(editor(page).getByRole("region", { name: "Place on the grid" }).getByLabel("x", { exact: true })).toHaveValue("2");
  letGo();
  await expect(button(page, "Save")).toBeVisible();
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  expect(tight(puts(world)[0].body!)).toContain('"grid":{"x":2,"y":0,"w":8,"h":4}');
});

/**
 * Presses `handle` of panel `id` in the commit that first draws it, as Edit is pressed, before
 * anything else runs; then moves the pointer `dx`, `dy` in ten steps and lets go. What the page
 * draws as a grip or a corner is drawn to be taken: a press on it, however soon, begins a gesture.
 */
async function pressAsDrawn(page: Page, id: string, handle: string, dx: number, dy: number) {
  await page.evaluate(
    ({ id, handle, dx, dy }) =>
      new Promise<void>((done) => {
        const at = `.board-grid [data-panel="${id}"]`;
        const seen = new MutationObserver(() => {
          const cell = document.querySelector(at)?.closest(".react-grid-item");
          const el = cell?.querySelector<HTMLElement>(handle);
          if (!el) return;
          seen.disconnect();
          const b = el.getBoundingClientRect();
          const [x, y] = [b.x + b.width / 2, b.y + b.height / 2];
          const fire = (target: EventTarget, type: string, i: number) => target.dispatchEvent(new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, buttons: type === "mouseup" ? 0 : 1, clientX: x + (dx * i) / 10, clientY: y + (dy * i) / 10 }));
          fire(el, "mousedown", 0);
          let i = 0;
          const step = () => {
            if (++i <= 10) fire(document, "mousemove", i);
            else return void (fire(document, "mouseup", 10), done());
            setTimeout(step, 16);
          };
          setTimeout(step, 16);
        });
        seen.observe(document.body, { childList: true, subtree: true, attributes: true });
        document.querySelector<HTMLButtonElement>('.board-tools button[aria-pressed="false"]:not([disabled])')!.click();
      }),
    { id, handle, dx, dy },
  );
}

test("a grip pressed in the frame Edit first draws it moves its panel, and a corner sizes it", async ({ page, context }) => {
  const one = dashboard("standin", "Mine", [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "First" })]);
  const { world, api } = boards({ dashboards: { standin: { overview: [one] } } });
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(page.locator('[data-panel="first"]')).toHaveAttribute("data-drawn", "yes");
  const grid = (await page.locator(".board-grid").boundingBox())!;
  const column = (grid.width - 2 * 16 - 23 * 12) / 24 + 12;
  await pressAsDrawn(page, "first", ".panel-grip", 2 * column, 0);
  await expect(button(page, "Edit")).toHaveAttribute("aria-pressed", "true");
  await expect(button(page, "Save")).toBeVisible();
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  expect(tight(puts(world)[0].body!)).toContain('"grid":{"x":2,"y":0,"w":6,"h":4}');
  // Saved, the board is out of edit mode; in again, the corner, pressed as it is first drawn, sizes the panel.
  await expect(page.locator(".board-draft")).toHaveCount(0);
  await expect(button(page, "Edit")).toHaveAttribute("aria-pressed", "false");
  await pressAsDrawn(page, "first", ".react-resizable-handle", 2 * column, 0);
  await expect(button(page, "Save")).toBeVisible();
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(2);
  expect(tight(puts(world)[1].body!)).toContain('"grid":{"x":2,"y":0,"w":8,"h":4}');
});

test("a drag writes only what it moved from where it began, though a check lands while it is held", async ({ page, context }) => {
  const one = dashboard("standin", "Mine", [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "First" })]);
  const { world, api, hold, letGo } = holding([one]);
  await serve(context, api);
  await open(page, FOLLOWING);
  await editPanel(page, "first");
  hold();
  await editor(page).getByRole("region", { name: "Place on the grid" }).getByLabel("w", { exact: true }).fill("8");
  const grid = (await page.locator(".board-grid").boundingBox())!;
  const column = (grid.width - 2 * 16 - 23 * 12) / 24 + 12;
  // Picked up while the grid shows 6 wide; the check of 8 lands during the drag; then dropped two columns on.
  const from = centre((await panel(page, "first").locator(".panel-grip").boundingBox())!);
  await page.mouse.move(from.x, from.y);
  await page.mouse.down();
  for (let i = 1; i <= 5; i++) await page.mouse.move(from.x + (column * i) / 5, from.y);
  letGo();
  await expect(button(page, "Save")).toBeVisible();
  for (let i = 6; i <= 10; i++) await page.mouse.move(from.x + (column * i) / 5, from.y);
  await page.mouse.up();
  const place = editor(page).getByRole("region", { name: "Place on the grid" });
  await expect(place.getByLabel("x", { exact: true })).toHaveValue("2");
  await expect(place.getByLabel("w", { exact: true })).toHaveValue("8");
  await expect(button(page, "Save")).toBeVisible();
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  expect(tight(puts(world)[0].body!)).toContain('"grid":{"x":2,"y":0,"w":8,"h":4}');
});

test("a resize writes only the size it changed, though a check of a new place lands while it is held", async ({ page, context }) => {
  const one = dashboard("standin", "Mine", [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "First" })]);
  const { world, api, hold, letGo } = holding([one]);
  await serve(context, api);
  await open(page, FOLLOWING);
  await editPanel(page, "first");
  hold();
  const place = editor(page).getByRole("region", { name: "Place on the grid" });
  await place.getByLabel("x", { exact: true }).fill("4");
  const grid = (await page.locator(".board-grid").boundingBox())!;
  const column = (grid.width - 2 * 16 - 23 * 12) / 24 + 12;
  // Its corner taken while the grid shows it at column 0; the check of column 4 lands; two columns wider.
  const corner = page.locator(".board-grid .board-cell", { has: page.locator('[data-panel="first"]') }).locator(".react-resizable-handle");
  const from = centre((await corner.boundingBox())!);
  await page.mouse.move(from.x, from.y);
  await page.mouse.down();
  for (let i = 1; i <= 5; i++) await page.mouse.move(from.x + (column * i) / 5, from.y);
  letGo();
  await expect(button(page, "Save")).toBeVisible();
  for (let i = 6; i <= 10; i++) await page.mouse.move(from.x + (column * i) / 5, from.y);
  await page.mouse.up();
  await expect(place.getByLabel("x", { exact: true })).toHaveValue("4");
  await expect(place.getByLabel("w", { exact: true })).toHaveValue("8");
  await expect(button(page, "Save")).toBeVisible();
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  expect(tight(puts(world)[0].body!)).toContain('"grid":{"x":4,"y":0,"w":8,"h":4}');
});

const cellOf = (page: Page, id: string) => page.locator(".board-grid .board-cell", { has: page.locator(`[data-panel="${id}"]`) });
const cornerOf = (page: Page, id: string) => cellOf(page, id).locator(".react-resizable-handle");
const columnOf = async (page: Page) => ((await page.locator(".board-grid").boundingBox())!.width - 2 * 16 - 23 * 12) / 24 + 12;

async function boardAtColumn12(page: Page, context: BrowserContext) {
  const one = dashboard("standin", "Mine", [stat("first", { x: 12, y: 0, w: 6, h: 4 }, { title: "First" })]);
  const { world, api } = boards({ dashboards: { standin: { overview: [one] } } });
  await serve(context, api);
  await open(page, FOLLOWING);
  await editPanel(page, "first");
  return world;
}

async function pressGrid(page: Page, gesture: "drag" | "resize") {
  const handle = gesture === "drag" ? panel(page, "first").locator(".panel-grip") : cornerOf(page, "first");
  const from = centre((await handle.boundingBox())!);
  await page.mouse.move(from.x, from.y);
  await page.mouse.down();
  return from;
}

async function resizeWindow(page: Page, width: number) {
  await page.setViewportSize({ width, height: 900 });
  // Let the board's ResizeObserver see the new area and the browser paint it.
  await page.evaluate(() => new Promise<void>((done) => requestAnimationFrame(() => requestAnimationFrame(() => done()))));
}

for (const gesture of ["drag", "resize"] as const) {
  for (const [change, width, columns] of [["narrows", 1240, 0], ["widens", 1740, 3]] as const) {
    test(`a ${gesture} keeps its columns when the grid ${change} under the pointer`, async ({ page, context }) => {
      const world = await boardAtColumn12(page, context);
      if (change === "narrows") await page.keyboard.press("Escape");
      const column = await columnOf(page);
      const from = await pressGrid(page, gesture);
      if (change === "narrows") {
        // Open the side editor from the keyboard while the mouse is down, then narrow the window again.
        await panel(page, "first").locator(".panel-grip").press("Enter");
        await expect(editor(page)).toHaveAttribute("data-panel", "first");
      }
      await resizeWindow(page, width);
      const measured = await columnOf(page);
      expect(change === "narrows" ? measured < column : measured > column).toBe(true);
      const guide = await page.locator(".board-grid").evaluate((el) => parseFloat(getComputedStyle(el).getPropertyValue("--column")));
      expect.soft(guide + 12).toBeCloseTo(column);
      if (columns) await page.mouse.move(from.x + columns * column, from.y, { steps: 5 });
      await page.mouse.up();
      const x = 12 + (gesture === "drag" ? columns : 0);
      const w = 6 + (gesture === "resize" ? columns : 0);
      const place = editor(page).getByRole("region", { name: "Place on the grid" });
      await expect(place.getByLabel("x", { exact: true })).toHaveValue(String(x));
      await expect(place.getByLabel("w", { exact: true })).toHaveValue(String(w));
      await expect(cellOf(page, "first")).toHaveCSS("width", `${Math.round(w * measured - 12)}px`);
      if (columns === 0) {
        await expect(page.locator(".board-draft")).toHaveText("Nothing to save");
        expect(puts(world)).toHaveLength(0);
      } else {
        await button(page, "Save").click();
        await expect.poll(() => puts(world).length).toBe(1);
        expect(JSON.parse(puts(world)[0].body!).panels[0].grid).toEqual({ x, y: 0, w, h: 4 });
      }
    });
  }
}

for (const [gesture, cancel] of [["drag", "Escape"], ["resize", "pointercancel"]] as const) {
  test(`a ${gesture} cancelled by ${cancel} takes the new grid width and leaves the draft alone`, async ({ page, context }) => {
    const world = await boardAtColumn12(page, context);
    const column = await columnOf(page);
    const from = await pressGrid(page, gesture);
    await page.mouse.move(from.x + 2 * column, from.y, { steps: 5 });
    const cell = cellOf(page, "first");
    const active = gesture === "drag" ? /react-draggable-dragging/ : /resizing/;
    await expect(cell).toHaveClass(active);
    await resizeWindow(page, 1240);
    if (cancel === "Escape") await page.keyboard.press("Escape");
    else await cell.dispatchEvent("pointercancel", { pointerId: 1, pointerType: "mouse" });
    const measured = await columnOf(page);
    await expect(cell).not.toHaveClass(active);
    await expect(cell).toHaveCSS("width", `${Math.round(6 * measured - 12)}px`);
    await expect.poll(() => placeOf(cell)).toEqual({ x: Math.round(16 + 12 * measured), y: 16 });
    await page.mouse.up();
    await expect(page.locator(".board-draft")).toHaveText("Nothing to save");
    expect(puts(world)).toHaveLength(0);
  });
}

test("the grid takes the window width at once between gestures", async ({ page, context }) => {
  await boardAtColumn12(page, context);
  await resizeWindow(page, 1240);
  const column = await columnOf(page);
  expect((await cellOf(page, "first").boundingBox())!.width).toBe(Math.round(6 * column - 12));
});

test("a corner taken as the side editor opens is taken where it is drawn", async ({ page, context }) => {
  const one = dashboard("standin", "Mine", [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "First" })]);
  const { world, api } = boards({ dashboards: { standin: { overview: [one] } } });
  await serve(context, api);
  await open(page, FOLLOWING);
  await editPanel(page, "first");
  // The grid is narrowed for the editor: its corner is read at once and pressed a moment later,
  // as a reader's hand would; it must not have slid from under the press meanwhile.
  const from = centre((await cornerOf(page, "first").boundingBox())!);
  const column = await columnOf(page);
  await page.waitForTimeout(250);
  await page.mouse.move(from.x, from.y);
  await page.mouse.down();
  for (let i = 1; i <= 10; i++) await page.mouse.move(from.x + (2 * column * i) / 10, from.y);
  await page.mouse.up();
  await expect(editor(page).getByRole("region", { name: "Place on the grid" }).getByLabel("w", { exact: true })).toHaveValue("8");
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  expect(tight(puts(world)[0].body!)).toContain('"grid":{"x":0,"y":0,"w":8,"h":4}');
});

/** Where in a held gesture a late result lands: after the press, before the first move; half way; after the last move, before the release. */
const LANDS = ["before the first move", "half way", "just before the release"] as const;

/**
 * A gesture from the centre of `handle`, `dx` across in ten moves, with `land` run where `when`
 * says. The page's place of `held`, the cell under the pointer, is read at the press and after
 * each step until the release: a late result must not move it. The page is at its top, where the
 * browser's scroll anchoring takes up nothing that grows above the grid.
 */
async function landingIn(page: Page, handle: Locator, held: Locator, dx: number, when: (typeof LANDS)[number], land: () => Promise<void>) {
  await page.evaluate(() => window.scrollTo(0, 0));
  const from = centre((await handle.boundingBox())!);
  const at = when === "before the first move" ? 0 : when === "half way" ? 5 : 10;
  const places: { x: number; y: number }[] = [];
  const read = async () => {
    const b = (await held.boundingBox())!;
    places.push({ x: Math.round(b.x), y: Math.round(b.y) });
  };
  await page.mouse.move(from.x, from.y);
  await page.mouse.down();
  await read();
  for (let i = 0; i <= 10; i++) {
    if (i > 0) await page.mouse.move(from.x + (dx * i) / 10, from.y);
    if (i === at) await land();
    await read();
  }
  await page.mouse.up();
  return places;
}

for (const when of LANDS) {
  test(`a resize holds its panel where it began and writes only its size, though a check of a new place lands ${when}`, async ({ page, context }) => {
    const one = dashboard("standin", "Mine", [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "First" })]);
    const { world, api, hold, letGo } = holding([one]);
    await serve(context, api);
    await open(page, FOLLOWING);
    await editPanel(page, "first");
    hold();
    const place = editor(page).getByRole("region", { name: "Place on the grid" });
    await place.getByLabel("x", { exact: true }).fill("4");
    const places = await landingIn(page, cornerOf(page, "first"), cellOf(page, "first"), 2 * (await columnOf(page)), when, async () => {
      letGo();
      await expect(button(page, "Save")).toBeVisible();
    });
    // Held at column 0, where it was taken, until the release.
    expect(new Set(places.map((p) => `${p.x},${p.y}`)).size, JSON.stringify(places)).toBe(1);
    await expect(place.getByLabel("x", { exact: true })).toHaveValue("4");
    await expect(place.getByLabel("w", { exact: true })).toHaveValue("8");
    await expect(button(page, "Save")).toBeVisible();
    await button(page, "Save").click();
    await expect.poll(() => puts(world).length).toBe(1);
    expect(tight(puts(world)[0].body!)).toContain('"grid":{"x":4,"y":0,"w":8,"h":4}');
  });

  test(`a drag writes only what it moved from where it began, though a check lands ${when}`, async ({ page, context }) => {
    const one = dashboard("standin", "Mine", [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "First" })]);
    const { world, api, hold, letGo } = holding([one]);
    await serve(context, api);
    await open(page, FOLLOWING);
    await editPanel(page, "first");
    hold();
    const place = editor(page).getByRole("region", { name: "Place on the grid" });
    await place.getByLabel("w", { exact: true }).fill("8");
    const places = await landingIn(page, panel(page, "first").locator(".panel-grip"), cellOf(page, "first"), 2 * (await columnOf(page)), when, async () => {
      letGo();
      await expect(button(page, "Save")).toBeVisible();
    });
    // The cell follows the pointer across and nothing else: it never jumps back or down.
    for (const [i, p] of places.entries()) if (i > 0) expect(p.x >= places[i - 1].x && p.y === places[0].y, JSON.stringify(places)).toBe(true);
    await expect(place.getByLabel("x", { exact: true })).toHaveValue("2");
    await expect(place.getByLabel("w", { exact: true })).toHaveValue("8");
    await expect(button(page, "Save")).toBeVisible();
    await button(page, "Save").click();
    await expect.poll(() => puts(world).length).toBe(1);
    expect(tight(puts(world)[0].body!)).toContain('"grid":{"x":2,"y":0,"w":8,"h":4}');
  });

  test(`a resize of one panel writes its size alone, though a check that moves another lands ${when}`, async ({ page, context }) => {
    const two = dashboard("standin", "Mine", [stat("first", { x: 6, y: 0, w: 6, h: 4 }, { title: "First" }), stat("second", { x: 12, y: 0, w: 6, h: 4 }, { title: "Second" })]);
    const { world, api, hold, letGo } = holding([two]);
    await serve(context, api);
    await open(page, FOLLOWING);
    await editPanel(page, "second");
    hold();
    // Second is moved to the row's start, before first in grid order, its check held.
    const place = editor(page).getByRole("region", { name: "Place on the grid" });
    await place.getByLabel("x", { exact: true }).fill("0");
    const places = await landingIn(page, cornerOf(page, "first"), cellOf(page, "first"), 2 * (await columnOf(page)), when, async () => {
      letGo();
      await expect(button(page, "Save")).toBeVisible();
    });
    expect(new Set(places.map((p) => `${p.x},${p.y}`)).size, JSON.stringify(places)).toBe(1);
    await expect(button(page, "Save")).toBeVisible();
    await button(page, "Save").click();
    await expect.poll(() => puts(world).length).toBe(1);
    const sent = tight(puts(world)[0].body!);
    expect(sent).toContain('"id":"first","type":"stat","title":"First","grid":{"x":6,"y":0,"w":8,"h":4}');
    expect(sent).toContain('"id":"second","type":"stat","title":"Second","grid":{"x":0,"y":0,"w":6,"h":4}');
  });

  test(`a resize on a following board holds its panel and writes only its size, though the 30 s refresh lands ${when}`, async ({ page, context }) => {
    const one = dashboard("standin", "Mine", [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "First" })]);
    const { world, api } = boards({ dashboards: { standin: { overview: [one] } } });
    await serve(context, api);
    await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
    await open(page, FOLLOWING);
    await editPanel(page, "first");
    // Another writer moves the panel: the refresh finds it while the corner is held.
    world.write("standin", "overview", one.replace('"x": 0', '"x": 4'), "editor-b");
    const places = await landingIn(page, cornerOf(page, "first"), cellOf(page, "first"), 2 * (await columnOf(page)), when, async () => {
      await page.clock.fastForward(30_000);
      await expect(page.locator(".board-said")).toContainText("Version 2");
    });
    expect(new Set(places.map((p) => `${p.x},${p.y}`)).size, JSON.stringify(places)).toBe(1);
    const place = editor(page).getByRole("region", { name: "Place on the grid" });
    // The draft stays of version 1, which the grid draws: its x as it was, the width the corner made, the height untouched.
    await expect(place.getByLabel("x", { exact: true })).toHaveValue("0");
    await expect(place.getByLabel("w", { exact: true })).toHaveValue("8");
    await expect(place.getByLabel("h", { exact: true })).toHaveValue("4");
  });
}

test("a part nudged is the part shown, over an edit not yet checked", async ({ page, context }) => {
  const { world, api, hold, letGo } = holding();
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  await editPanel(page, "flow");
  hold();
  // web is taken out of the newest revision; the preview still draws it first.
  await editor(page).getByLabel("Draw web", { exact: true }).uncheck();
  await expect(part(page, "flow", "web")).toHaveCount(1);
  await part(page, "flow", "store").locator("button").focus();
  await page.keyboard.press("ArrowRight");
  letGo();
  await expect(button(page, "Save")).toBeVisible();
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  const parts = (JSON.parse(puts(world)[0].body!) as { panels: { id: string; options: { parts: { part: string; x: number; y: number }[] } }[] }).panels.find((p) => p.id === "flow")!.options.parts;
  expect(parts.map((p) => [p.part, p.x, p.y])).toEqual([
    ["store", 410, 0],
    ["landing", 400, 150],
    ["curated", 800, 150],
    ["output", 1200, 150],
  ]);
});

test("a part nudged twice by keyboard, a check landing between, keeps its focus and both nudges", async ({ page, context }) => {
  const { world, api, hold, letGo } = holding();
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  await editPanel(page, "flow");
  hold();
  await editor(page).getByLabel("Draw web", { exact: true }).uncheck();
  const store = part(page, "flow", "store").locator("button");
  await store.focus();
  await page.keyboard.press("ArrowRight");
  // The check of web taken out lands, and the drawing is drawn again without web, store still focused.
  letGo();
  await expect(button(page, "Save")).toBeVisible();
  await expect(part(page, "flow", "web")).toHaveCount(0);
  await expect(store).toBeFocused();
  await page.keyboard.press("ArrowDown");
  await expect(button(page, "Save")).toBeVisible();
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  const parts = (JSON.parse(puts(world)[0].body!) as { panels: { id: string; options: { parts: { part: string; x: number; y: number }[] } }[] }).panels.find((p) => p.id === "flow")!.options.parts;
  expect(parts.map((p) => [p.part, p.x, p.y])).toEqual([
    ["store", 410, 10],
    ["landing", 400, 150],
    ["curated", 800, 150],
    ["output", 1200, 150],
  ]);
});

test("a part nudged or dragged along one axis writes that axis alone, the other as written", async ({ page, context }) => {
  const doc = drawing({
    parts: [
      { part: "a", x: 100, y: 20.5 },
      { part: "b", x: 400.25, y: 0 },
      { part: "c", x: 700, y: 300.5 },
    ],
    edges: [],
  });
  const { world, api } = boards({ projects: { standin: [workloadsProject(["a", "b", "c"])] }, dashboards: { standin: { overview: [doc] } } });
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  await button(page, "Edit").click();
  await part(page, "flow", "a").locator("button").focus();
  await page.keyboard.press("ArrowRight");
  await part(page, "flow", "b").locator("button").focus();
  await page.keyboard.press("ArrowDown");
  // A drag straight across: its row is not moved.
  await drag(page, part(page, "flow", "c"), 60, 0);
  await expect(button(page, "Save")).toBeVisible();
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  const body = puts(world)[0].body!;
  const parts = (JSON.parse(body) as { panels: { options: { parts: { part: string; x: number; y: number }[] } }[] }).panels[0].options.parts;
  expect(parts.slice(0, 2).map((p) => [p.part, p.x, p.y])).toEqual([
    ["a", 110, 20.5],
    ["b", 400.25, 10],
  ]);
  expect(parts[2].x).toBeGreaterThan(700);
  expect(parts[2].y).toBe(300.5);
});

test("Arrange gives way to a part moved while it works, and its view jumps under reduced motion asked meanwhile", async ({ page, context }) => {
  await holdElk(page);
  const { world, api } = boards();
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  await button(page, "Edit").click();
  const landingPart = part(page, "flow", "landing");

  await page.evaluate(() => ((window as unknown as { __elkHeld: boolean }).__elkHeld = true));
  await panel(page, "flow").getByRole("button", { name: "Arrange" }).click();
  await landingPart.locator("button").focus();
  await page.keyboard.press("ArrowRight");
  await expect.poll(() => placeOf(landingPart)).toEqual({ x: 410, y: 150 });
  await page.evaluate(() => (window as unknown as { __elkGo: () => void }).__elkGo());
  await expect(panel(page, "flow").getByRole("button", { name: "Arrange" })).toBeEnabled();
  await page.waitForTimeout(400);
  expect(await placeOf(landingPart)).toEqual({ x: 410, y: 150 });
  expect(await placeOf(part(page, "flow", "web"))).toEqual({ x: 0, y: 60 });

  // Arranged again, with reduced motion asked while ELK works: the layout is one change, and the view jumps.
  await page.evaluate(() => ((window as unknown as { __elkHeld: boolean }).__elkHeld = true));
  await panel(page, "flow").getByRole("button", { name: "Arrange" }).click();
  await page.emulateMedia({ reducedMotion: "reduce" });
  const before = await viewport(page);
  await page.evaluate(() => (window as unknown as { __elkGo: () => void }).__elkGo());
  await expect.poll(() => viewport(page), { intervals: [10] }).not.toBe(before);
  const after = await viewport(page);
  await page.waitForTimeout(60);
  expect(await viewport(page)).toBe(after);
  await expect.poll(() => placeOf(part(page, "flow", "web"))).not.toEqual({ x: 0, y: 60 });
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
});

// Arrange is laid out from the drawing shown; the newest revision, typed in JSON and not yet
// checked, may no longer have that drawing, or all its parts: then it is written nowhere.
const twoParts = { parts: [{ part: "a", x: 0, y: 0 }, { part: "b", x: 400, y: 0 }], edges: [{ from_part: "a", to_part: "b" }] };
const ARRANGED_OVER: [string, unknown][] = [
  ["a stat in the drawing's place", stat("flow", { x: 0, y: 0, w: 24, h: 10 }, { title: "Drawing" })],
  ["a part taken out", { id: "flow", type: "living-drawing", title: "Drawing", grid: { x: 0, y: 0, w: 24, h: 10 }, options: { parts: [{ part: "a", x: 0, y: 0 }], edges: [] }, queries: [] }],
  ["its parts not a list", { id: "flow", type: "living-drawing", title: "Drawing", grid: { x: 0, y: 0, w: 24, h: 10 }, options: { parts: {}, edges: [] }, queries: [] }],
];
for (const [what, replacement] of ARRANGED_OVER) {
  test(`Arrange on the drawing shown writes nothing when the newest revision has ${what}`, async ({ page, context }) => {
    const gate: { now: ReturnType<typeof held> | null } = { now: null };
    const { world, api } = boards({ projects: { standin: [project("standin", "Stand-in", "overview", ["a", "b"].map((n) => ({ id: n, workload: { authority: "cluster:lab", kind: "K8s", namespace: "shop", name: n } })))] }, dashboards: { standin: { overview: [dashboard("standin", "Drawing", [{ id: "flow", type: "living-drawing", title: "Drawing", grid: { x: 0, y: 0, w: 24, h: 10 }, options: twoParts, queries: [] }])] } } }, async (url) => {
      if (url.pathname === "/v1/check/dashboard" && gate.now) await gate.now.until;
      return undefined;
    });
    await serve(context, api);
    await open(page, FOLLOWING);
    await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
    await button(page, "Edit").click();
    await button(page, "{ } JSON").click();
    const text = page.getByRole("textbox", { name: "The dashboard's JSON" });
    gate.now = held();
    const typed = dashboard("standin", "Drawing", [replacement]);
    await text.fill(typed);
    // Its check held: the grid still draws the drawing, and Arrange lays it out.
    await panel(page, "flow").getByRole("button", { name: "Arrange" }).click();
    await expect(panel(page, "flow").getByRole("button", { name: "Arrange" })).toBeEnabled();
    await page.waitForTimeout(400);
    expect(await text.inputValue()).toBe(typed);
    gate.now.letGo();
    expect(world.of("/v1/projects/standin/dashboards/overview").filter((a) => a.method === "PUT")).toEqual([]);
  });
}

test("Arrange fits a long chain into the drawing's place, no two cards on one another", async ({ page, context }) => {
  const names = Array.from({ length: 50 }, (_, i) => `p${i}`);
  const parts = names.map((p, i) => ({ part: p, x: (i % 10) * 240, y: Math.floor(i / 10) * 200 }));
  const edges = names.slice(1).map((p, i) => ({ from_part: names[i], to_part: p }));
  const doc = dashboard("standin", "Chain", [{ id: "flow", type: "living-drawing", title: "Chain", grid: { x: 0, y: 0, w: 24, h: 12 }, options: { parts, edges }, queries: [] }]);
  const projectText = project("standin", "Stand-in", "overview", names.map((n) => ({ id: n, workload: { authority: "cluster:lab", kind: "K8s", namespace: "shop", name: n } })));
  const { world, api } = boards({ projects: { standin: [projectText] }, dashboards: { standin: { overview: [doc] } } });
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  await button(page, "Edit").click();
  await panel(page, "flow").getByRole("button", { name: "Arrange" }).click();
  await expect(button(page, "Save")).toBeVisible();
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  const saved = (JSON.parse(puts(world)[0].body!) as { panels: { options: { parts: { part: string; x: number; y: number }[] } }[] }).panels[0].options.parts;
  expect(saved.map((p) => p.part)).toEqual(names);
  for (const p of saved) expect(p.x >= 0 && p.x <= 10_000 && p.y >= 0 && p.y <= 10_000 && Number.isInteger(p.x) && Number.isInteger(p.y)).toBe(true);
  // A card is 184 wide and at least 70 high: no two lie on one another.
  for (const [i, a] of saved.entries()) for (const b of saved.slice(i + 1)) expect(Math.abs(a.x - b.x) >= 184 || Math.abs(a.y - b.y) >= 70, `${a.part} and ${b.part}`).toBe(true);
});

test("a layout too wide for the drawing is wrapped into bands, each card kept apart", () => {
  const chain = Array.from({ length: 200 }, (_, i) => ({ id: `p${i}`, x: 40 + i * 280, y: 40, width: 184, height: 90 }));
  const fitted = fitPlaces(chain, 10_000);
  expect(fitted.size).toBe(200);
  const all = [...fitted.values()];
  for (const p of all) expect(p.x >= 0 && p.x + 184 <= 10_000 && p.y >= 0 && p.y <= 10_000).toBe(true);
  for (const [i, a] of all.entries()) for (const b of all.slice(i + 1)) expect(Math.abs(a.x - b.x) >= 184 || Math.abs(a.y - b.y) >= 90).toBe(true);
  // One that fits is left as ELK laid it.
  expect(fitPlaces(chain.slice(0, 3), 10_000).get("p2")).toEqual({ x: 600, y: 40 });
});

test("an unchecked grid height leaves no place to put a panel, and says so", async ({ page, context }) => {
  // In Node: a full-width panel a trillion rows high is answered at once, with no place.
  const started = Date.now();
  expect(freePlace([{ id: "a", type: "stat", grid: { x: 0, y: 0, w: 24, h: 1_000_000_000_000 } }], 6, 4)).toBeNull();
  expect(Date.now() - started).toBeLessThan(100);
  // The first free place, row by row, as before.
  const first = [{ id: "a", type: "stat", grid: { x: 0, y: 0, w: 6, h: 4 } }];
  expect(freePlace([], 6, 4)).toEqual({ x: 0, y: 0, w: 6, h: 4 });
  expect(freePlace(first, 6, 4)).toEqual({ x: 6, y: 0, w: 6, h: 4 });
  expect(freePlace(first, 24, 8)).toEqual({ x: 0, y: 4, w: 24, h: 8 });
  expect(freePlace([...first, { id: "b", type: "stat", grid: { x: 6, y: 2, w: 18, h: 1 } }], 18, 2)).toEqual({ x: 6, y: 0, w: 18, h: 2 });

  test.setTimeout(20_000);
  const { api } = boards({ dashboards: { standin: { overview: [dashboard("standin", "Tall", [stat("first", { x: 0, y: 0, w: 24, h: 4 }, { title: "First" })])] } } });
  await serve(context, api);
  await open(page, FOLLOWING);
  await editPanel(page, "first");
  await editor(page).getByRole("region", { name: "Place on the grid" }).getByLabel("h", { exact: true }).fill("1000000000000");
  await editor(page).getByRole("button", { name: "Duplicate" }).click();
  await expect(live(page)).toContainText("There is no free place on the grid", { timeout: 3000 });
  await expect(page.locator(".board-grid [data-panel]")).toHaveCount(1);
});

// ---- The drawing's evidence. ----

const workload = (name: string) => ({ authority: "cluster:lab", kind: "K8s", namespace: "shop", name });
const mapEdge = (client: unknown, server: unknown, connections: number, possible = 0, direction_known = true) => ({ client, client_container: null, server, server_container: null, connections, possible, class: "Ordinary", basis: "flows", direction_known });
const drawing = (options: unknown, queries: unknown[] = []) => dashboard("standin", "Drawing", [{ id: "flow", type: "living-drawing", title: "Drawing", grid: { x: 0, y: 0, w: 24, h: 10 }, options, queries }]);
const workloadsProject = (names: string[]) => project("standin", "Stand-in", "overview", names.map((n) => ({ id: n, workload: workload(n) })));

test("a part the project does not have shows the check's words, and no figure, health or dots", async ({ page, context }) => {
  const rate = { value: { query: "rate" }, unit: "req/s", failing_above: 1 };
  const doc = drawing(
    {
      parts: [
        { part: "web", x: 0, y: 0, figures: [rate] },
        { part: "store", x: 400, y: 0, figures: [rate] },
      ],
      edges: [{ from_part: "web", to_part: "store", rate }],
    },
    [{ id: "rate", kind: "app-series", name: "requests_total", fn: "rate" }],
  );
  const { world, api } = boards({ projects: { standin: [workloadsProject(["store"])] }, dashboards: { standin: { overview: [doc] } } }, (url) => {
    if (url.pathname === "/v1/app/series") return seriesAnswer(url, [{ value: () => 2.5 }]);
    if (url.pathname === "/v1/graph") return mapAnswer(url, [partState("store", "workload", "running")]);
    return undefined;
  });
  world.check = (text) => (text.includes('"web"') ? [{ at: "/panels/0/options/parts/0/part", why: "no part web in project standin: its parts are store" }] : []);
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  await expect(page.locator('[data-figure="flow/store/0"]')).toHaveAttribute("data-value", "2.5");
  const web = page.locator('[data-figure="flow/web/0"]');
  await expect(web).not.toHaveAttribute("data-value", /.*/);
  await expect(web).toContainText("no part web in project standin");
  await expect(part(page, "flow", "web").locator("button")).toHaveAttribute("data-state", "unknown");
  await expect(edge(page, "web>store").locator("circle.dot")).toHaveCount(0);
  await expect(edge(page, "web>store")).not.toHaveAttribute("data-value", /.*/);
  // Said where it is, on the figure and the edge, so not again on the panel outside the drawing.
  const words = "no part web in project standin: its parts are store";
  await expect(panel(page, "flow").locator(".drawing").getByText(words)).not.toHaveCount(0);
  expect(await panel(page, "flow").getByText(words).count()).toBe(await panel(page, "flow").locator(".drawing").getByText(words).count());
  await expect(panel(page, "flow").locator(".drawing-said")).toHaveCount(1);
  await expect(panel(page, "flow").locator(".drawing-said")).not.toContainText(words);
});

/** A drawing of web and store, each with one rate, and an edge of a rate between them. */
function webAndStore(more: { opens?: string[] } = {}) {
  const rate = { value: { query: "rate" }, unit: "req/s", failing_above: 10 };
  return drawing(
    {
      parts: [
        { part: "web", x: 0, y: 0, figures: [rate], ...(more.opens ? { opens: more.opens } : {}) },
        { part: "store", x: 400, y: 0, figures: [rate] },
      ],
      edges: [{ from_part: "web", to_part: "store", rate }],
    },
    [{ id: "rate", kind: "app-series", name: "requests_total", fn: "rate" }],
  );
}

test("a part the pinned project does not have reads nothing, when the check could not be had", async ({ page, context }) => {
  const { world, api } = boards({ projects: { standin: [workloadsProject(["store"])] }, dashboards: { standin: { overview: [webAndStore()] } } }, (url) => {
    if (url.pathname === "/v1/app/series") return seriesAnswer(url, [{ value: () => 2.5 }]);
    if (url.pathname === "/v1/graph") return mapAnswer(url, [partState("store", "workload", "running")]);
    return undefined;
  });
  world.check = () => new Status(503, "the check is busy");
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  await expect(page.locator('[data-figure="flow/store/0"]')).toHaveAttribute("data-value", "2.5");
  const web = page.locator('[data-figure="flow/web/0"]');
  await expect(web).not.toHaveAttribute("data-value", /.*/);
  await expect(web).toContainText("the project has no part web");
  await expect(part(page, "flow", "web").locator("button")).toHaveAttribute("data-state", "unknown");
  await expect(edge(page, "web>store").locator("circle.dot")).toHaveCount(0);
  await expect(edge(page, "web>store")).not.toHaveAttribute("data-value", /.*/);
});

test("a problem at a part's opens or place leaves its figures, health and rates as read", async ({ page, context }) => {
  const { world, api } = boards({ projects: { standin: [workloadsProject(["web", "store"])] }, dashboards: { standin: { overview: [webAndStore({ opens: ["gone"] })] } } }, (url) => {
    if (url.pathname === "/v1/app/series") return seriesAnswer(url, [{ value: () => 2.5 }]);
    if (url.pathname === "/v1/graph") return mapAnswer(url, [partState("web", "workload", "running"), partState("store", "workload", "running")]);
    return undefined;
  });
  world.check = () => [
    { at: "/panels/0/options/parts/0/opens/0", why: "no panel gone in this dashboard" },
    { at: "/panels/0/options/parts/1/x", why: "x is past the drawing" },
  ];
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  await expect(page.locator('[data-figure="flow/web/0"]')).toHaveAttribute("data-value", "2.5");
  await expect(page.locator('[data-figure="flow/store/0"]')).toHaveAttribute("data-value", "2.5");
  await expect(part(page, "flow", "web").locator("button")).toHaveAttribute("data-state", "fine");
  await expect(part(page, "flow", "store").locator("button")).toHaveAttribute("data-state", "fine");
  await expect(edge(page, "web>store")).toHaveAttribute("data-value", "2.5");
  await expect(edge(page, "web>store").locator("circle.dot")).not.toHaveCount(0);
  // Each is still said, once, on the panel.
  await expect(panel(page, "flow").getByText("no panel gone in this dashboard")).toHaveCount(1);
  await expect(panel(page, "flow").getByText("x is past the drawing")).toHaveCount(1);
});

test("one map observation with no direction is said once, between reciprocal edges", async ({ page, context }) => {
  const [A, B] = [workload("a"), workload("b")];
  const doc = drawing({
    parts: [
      { part: "a", x: 0, y: 0 },
      { part: "b", x: 400, y: 0 },
      { part: "c", x: 0, y: 260 },
      { part: "d", x: 400, y: 260 },
    ],
    edges: [
      { from_part: "a", to_part: "b" },
      { from_part: "b", to_part: "a" },
      // The same edge twice: the map's directed count is said on one of them.
      { from_part: "c", to_part: "d" },
      { from_part: "c", to_part: "d" },
    ],
  });
  const { api } = boards({ projects: { standin: [workloadsProject(["a", "b", "c", "d"])] }, dashboards: { standin: { overview: [doc] } } }, (url) => {
    if (url.pathname === "/v1/graph") return mapAnswer(url, ["a", "b", "c", "d"].map((p) => partState(p, "workload", "running")), [mapEdge({ Workload: A }, { Workload: B }, 4, 0, false), mapEdge({ Workload: workload("c") }, { Workload: workload("d") }, 3)]);
    return undefined;
  });
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  // Listed both ways, it is said on the first edge between them, its direction not known; nothing is drawn apart.
  await expect(page.locator("[data-edge]").filter({ hasText: "4 open" })).toHaveCount(1);
  await expect(edge(page, "a>b")).toContainText("4 open");
  await expect(edge(page, "a>b")).toContainText("direction not known");
  await expect(edge(page, "b>a")).not.toContainText("open");
  await expect(page.locator("[data-edge]").filter({ hasText: "3 open" })).toHaveCount(1);
  await expect(page.locator("[data-edge]")).toHaveCount(4);
});

test("observations of pairs the document lists both ways are said on its edges, and none passes the bound", async ({ page, context }) => {
  // 15 parts; 101 pairs listed both ways (202 edges), each seen once with no direction.
  const names = Array.from({ length: 15 }, (_, i) => `p${i}`);
  const pairs = names.flatMap((a, i) => names.slice(i + 1).map((b) => [a, b] as const)).slice(0, 101);
  const doc = drawing({
    parts: names.map((part, i) => ({ part, x: (i % 5) * 260, y: Math.floor(i / 5) * 180 })),
    edges: pairs.flatMap(([a, b]) => [
      { from_part: a, to_part: b },
      { from_part: b, to_part: a },
    ]),
  });
  const { api } = boards({ projects: { standin: [workloadsProject(names)] }, dashboards: { standin: { overview: [doc] } } }, (url) => {
    if (url.pathname === "/v1/graph") return mapAnswer(url, names.map((p) => partState(p, "workload", "running")), pairs.map(([a, b]) => mapEdge({ Workload: workload(a) }, { Workload: workload(b) }, 2, 0, false)));
    return undefined;
  });
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  await expect(page.locator("[data-edge]")).toHaveCount(202);
  await expect(page.locator("[data-edge].from-map")).toHaveCount(0);
  await expect(page.locator("[data-edge]").filter({ hasText: "not listed here" })).toHaveCount(0);
  await expect(page.locator("[data-edge]").filter({ hasText: "direction not known" })).toHaveCount(101);
  await expect(edge(page, "p0>p1")).toContainText("2 open");
  await expect(edge(page, "p1>p0")).not.toContainText("open");
});

test("a pair listed both ways takes its own observations of each kind, and one not listed is drawn apart", async ({ page, context }) => {
  const [A, B, C] = [workload("a"), workload("b"), workload("c")];
  const doc = drawing({
    parts: [
      { part: "a", x: 0, y: 100 },
      { part: "b", x: 400, y: 0 },
      { part: "c", x: 400, y: 260 },
    ],
    edges: [
      { from_part: "b", to_part: "a" },
      { from_part: "a", to_part: "b" },
      { from_part: "a", to_part: "c" },
    ],
  });
  const { api } = boards({ projects: { standin: [workloadsProject(["a", "b", "c"])] }, dashboards: { standin: { overview: [doc] } } }, (url) => {
    if (url.pathname === "/v1/graph") return mapAnswer(url, ["a", "b", "c"].map((p) => partState(p, "workload", "running")), [mapEdge({ Workload: A }, { Workload: B }, 5, 0, false), mapEdge({ Workload: B }, { Workload: A }, 7), mapEdge({ Workload: C }, { Workload: A }, 6)]);
    return undefined;
  });
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  // b → a, the first edge between them, takes what goes from b to a and what is seen with no direction.
  await expect(edge(page, "b>a")).toContainText("7 open");
  await expect(edge(page, "b>a")).toContainText("5 open");
  await expect(edge(page, "b>a")).toContainText("direction not known");
  await expect(edge(page, "a>b")).not.toContainText("open");
  // c → a is not listed: it is drawn apart, as the map's.
  await expect(edge(page, "c>a")).toHaveClass(/from-map/);
  await expect(edge(page, "c>a")).toContainText("6 open");
  await expect(page.locator("[data-edge].from-map")).toHaveCount(1);
});

test("a map's evidence keeps its direction, and each pair is counted once", async ({ page, context }) => {
  const [A, B, C] = [workload("a"), workload("b"), workload("c")];
  const doc = drawing({
    parts: [
      { part: "a", x: 0, y: 100 },
      { part: "b", x: 400, y: 0 },
      { part: "c", x: 400, y: 260 },
    ],
    edges: [
      { from_part: "a", to_part: "b" },
      { from_part: "a", to_part: "c" },
    ],
  });
  const { api } = boards({ projects: { standin: [workloadsProject(["a", "b", "c"])] }, dashboards: { standin: { overview: [doc] } } }, (url) => {
    if (url.pathname === "/v1/graph") return mapAnswer(url, ["a", "b", "c"].map((p) => partState(p, "workload", "running")), [mapEdge({ Workload: B }, { Workload: A }, 4), mapEdge({ Workload: A }, { Workload: C }, 3), mapEdge({ Workload: A }, { Workload: C }, 2, 0, false)]);
    return undefined;
  });
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  // a → b does not borrow b → a, which is drawn as the map's own.
  await expect(edge(page, "b>a")).toHaveClass(/from-map/);
  await expect(edge(page, "b>a")).toContainText("4 open");
  await expect(edge(page, "a>b")).not.toContainText("open");
  // a → c says both what is known to go from a to c and what is seen with no direction.
  await expect(edge(page, "a>c")).toContainText("3 open");
  await expect(edge(page, "a>c")).toContainText("2 open");
  await expect(page.locator("[data-edge]")).toHaveCount(3);
});

test("a part named unsure is a part like any other", () => {
  const doc = JSON.parse(workloadsProject(["api", "unsure"])) as Project;
  const at: PartsAt = { parts: [], edges: [mapEdge({ Workload: workload("api") }, { Workload: workload("unsure") }, 3), mapEdge({ Workload: workload("api") }, { Holders: [workload("x")] }, 2)] as PartsAt["edges"], lookbackS: 300 };
  const join = joined(at, doc, ["api", "unsure"]);
  expect(join.pairs).toEqual([{ from: "api", to: "unsure", open: 3, possible: 0, directed: true }]);
  expect([...join.unsure]).toEqual([["api", 2]]);
});

test("each figure and edge says its own state", async ({ page, context }) => {
  const doc = drawing(
    {
      parts: [
        { part: "a", x: 0, y: 0, figures: [{ value: { query: "fail" }, unit: "%", failing_above: 0.05, label: "failed" }, { value: { query: "p95" }, unit: "s", slow_above: 1, label: "p95" }] },
        { part: "b", x: 400, y: 0 },
      ],
      edges: [{ from_part: "a", to_part: "b", rate: { value: { query: "rate" }, unit: "req/s", slow_above: 2 } }],
    },
    [
      { id: "fail", kind: "app-series", name: "fail", fn: "rate" },
      { id: "p95", kind: "app-series", name: "p95", fn: "rate" },
      { id: "rate", kind: "app-series", name: "rate", fn: "rate" },
    ],
  );
  const { api } = boards({ projects: { standin: [workloadsProject(["a", "b"])] }, dashboards: { standin: { overview: [doc] } } }, (url) => {
    const name = url.searchParams.get("name");
    if (url.pathname === "/v1/app/series") return seriesAnswer(url, [{ value: () => (name === "fail" ? 0.088 : name === "p95" ? 1.46 : 2.5) }]);
    if (url.pathname === "/v1/graph") return mapAnswer(url, [partState("a", "workload", "running"), partState("b", "workload", "running")]);
    return undefined;
  });
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  await expect(part(page, "flow", "a").locator("button")).toHaveAccessibleName("a: failing, 8.8% failed (failing, over 5.0%), p95 1.46 s (slow, over 1.00 s).");
  await expect(edge(page, "a>b").locator("title")).toHaveText("a to b: 2.50/s (slow, over 2.00/s)");
});

// ---- The drawer: of the board it was opened on. ----

test("a click on a drawing kept from the dashboard before opens nothing on the one now open", async ({ page, context }) => {
  // The copy's panel `answered` is another panel under the same id, and its drawing asks other questions.
  const doc = JSON.parse(example("standin.dashboard.json")) as { title: string; panels: { id: string; title: string; queries?: { name?: string }[] }[] };
  doc.title = "Copy";
  doc.panels.find((p) => p.id === "answered")!.title = "Another panel";
  const flow = doc.panels.find((p) => p.id === "flow")!;
  flow.queries![0].name = `${flow.queries![0].name}_copy`;
  const gate: { now: ReturnType<typeof held> | null } = { now: null };
  const { api } = boards({ dashboards: { standin: { copy: [`${JSON.stringify(doc, null, 2)}\n`] } } }, async (url) => {
    if (gate.now && (url.pathname === "/v1/graph" || url.pathname.startsWith("/v1/app/"))) await gate.now.until;
    return undefined;
  });
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  gate.now = held();
  await page.getByTestId("dashboard").click();
  await page.getByRole("link", { name: /^Copy/ }).click();
  await expect(page.getByTestId("dashboard")).toContainText("Copy");
  // The landing's drawing is kept, held, while the copy's is read: its part is the landing's.
  await expect(panel(page, "flow")).not.toHaveAttribute("data-drawn", "yes");
  await expect(part(page, "flow", "web")).toHaveCount(1);
  await part(page, "flow", "web").locator("button").click();
  await page.waitForTimeout(400);
  await expect(page.getByRole("complementary", { name: "Panels of web" })).toHaveCount(0);
  await expect(page.getByRole("complementary").getByText("Another panel")).toHaveCount(0);
  // The copy's own drawing opens the copy's panels.
  gate.now.letGo();
  gate.now = null;
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  await part(page, "flow", "web").locator("button").click();
  await expect(page.getByRole("complementary", { name: "Panels of web" })).toBeVisible();
  await expect(page.getByRole("complementary", { name: "Panels of web" }).getByText("Another panel")).not.toHaveCount(0);
});

test("the drawer closes with its dashboard, and gives focus to what is still there", async ({ page, context }) => {
  const copy = example("standin.dashboard.json").replace(/"title": "[^"]*"/, '"title": "Copy"');
  const { world, api } = boards({ dashboards: { standin: { copy: [copy] } } });
  await serve(context, api);
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await open(page, FOLLOWING);
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  await part(page, "flow", "web").locator("button").click();
  const drawer = page.getByRole("complementary", { name: "Panels of web" });
  await expect(drawer).toBeVisible();
  await page.getByTestId("dashboard").click();
  await page.getByRole("link", { name: /^Copy/ }).click();
  await expect(page.getByTestId("dashboard")).toContainText("Copy");
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  await expect(drawer).toHaveCount(0);

  // Back on the landing, another writer takes web out while the drawer is open: the drawer closes
  // with the version it was opened on, and focus goes to the board.
  await page.goBack();
  await expect(page.getByTestId("dashboard")).not.toContainText("Copy");
  await expect(part(page, "flow", "web")).toHaveCount(1);
  await part(page, "flow", "web").locator("button").click();
  await expect(drawer).toBeVisible();
  const text = JSON.parse(world.head("standin", "overview").text) as { panels: { type: string; options: { parts: { part: string }[]; edges: { from_part: string; to_part: string }[] } }[] };
  const flow = text.panels.find((p) => p.type === "living-drawing")!;
  flow.options.parts = flow.options.parts.filter((p) => p.part !== "web");
  flow.options.edges = flow.options.edges.filter((e) => e.from_part !== "web" && e.to_part !== "web");
  world.write("standin", "overview", `${JSON.stringify(text, null, 2)}\n`, "editor-b");
  await page.clock.fastForward(30_000);
  await expect(part(page, "flow", "web")).toHaveCount(0);
  await page.keyboard.press("Escape");
  await expect(drawer).toHaveCount(0);
  expect(await page.evaluate(() => document.activeElement !== null && document.activeElement !== document.body && document.activeElement.isConnected)).toBe(true);
});

/** The landing's next version, by another writer: its panel `answered` is another panel under the same id, and its drawing asks other questions. */
function nextVersion(world: BoardWorld) {
  const doc = JSON.parse(world.head("standin", "overview").text) as { panels: { id: string; title: string; queries?: { name?: string }[] }[] };
  doc.panels.find((p) => p.id === "answered")!.title = "Another panel";
  const flow = doc.panels.find((p) => p.id === "flow")!;
  flow.queries![0].name = `${flow.queries![0].name}_next`;
  return world.write("standin", "overview", `${JSON.stringify(doc, null, 2)}\n`, "editor-b");
}

test("a click on a drawing kept from the version before opens nothing on the version now read", async ({ page, context }) => {
  const gate: { now: ReturnType<typeof held> | null } = { now: null };
  const { world, api } = boards({}, async (url) => {
    if (gate.now && (url.pathname === "/v1/graph" || url.pathname.startsWith("/v1/app/"))) await gate.now.until;
    return undefined;
  });
  await serve(context, api);
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await open(page, FOLLOWING);
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  gate.now = held();
  const next = nextVersion(world);
  await page.clock.fastForward(30_000);
  await expect(page.locator(".board-version")).toContainText(`Version ${next}`);
  // The version before's drawing is kept, held, while the next's is read: its part opens nothing of the next.
  await expect(panel(page, "flow")).not.toHaveAttribute("data-drawn", "yes");
  await part(page, "flow", "web").locator("button").click();
  await page.waitForTimeout(400);
  await expect(page.getByRole("complementary", { name: "Panels of web" })).toHaveCount(0);
  gate.now.letGo();
  gate.now = null;
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  await part(page, "flow", "web").locator("button").click();
  await expect(page.getByRole("complementary", { name: "Panels of web" }).getByText("Another panel")).not.toHaveCount(0);
});

test("a drawer open on one version closes when the board is drawn at another, and gives focus back", async ({ page, context }) => {
  const { world, api } = boards();
  await serve(context, api);
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await open(page, FOLLOWING);
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  await part(page, "flow", "web").locator("button").click();
  const drawer = page.getByRole("complementary", { name: "Panels of web" });
  await expect(drawer).toBeVisible();
  await expect(drawer.getByRole("button", { name: "Close" })).toBeFocused();
  const next = nextVersion(world);
  await page.clock.fastForward(30_000);
  await expect(page.locator(".board-version")).toContainText(`Version ${next}`);
  await expect(drawer).toHaveCount(0);
  await expect(page.getByRole("complementary").getByText("Another panel")).toHaveCount(0);
  await expect(page.locator("main#main")).toBeFocused();
});
