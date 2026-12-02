import { expect, test, type Page } from "@playwright/test";
import { SCHEMAS } from "../src/dash/schemas.gen";
import { boards, dashboard, stat, type Asked, type BoardWorld } from "./boards";
import { open, serve, violations } from "./mock";

// The panel menu follows schema order and declares each starter variable once in the draft.
test.use({ timezoneId: "UTC", viewport: { width: 1440, height: 900 } });

const FOLLOWING = "?view=board&project=standin";
const DOC = "/v1/projects/standin/dashboards/overview";
const ORDER = ["living-drawing", "stat", "ring", "health", "timeseries", "bars", "table", "logs", "trace", "geo", "heatmap", "html"];
// Registered panel types that display a placeholder in their grid cell.
const PLACEHOLDER_TYPES: string[] = [];
const PANELS = SCHEMAS["infrensic.dashboard/1"].panels as Record<string, { title: string; description: string }>;

const landing = (text: string) => boards({ dashboards: { standin: { overview: [text] } } });
const ONE = dashboard("standin", "Mine", [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "First" })]);

const panel = (page: Page, id: string) => page.locator(`section.panel-frame[data-panel="${id}"]`);
const button = (page: Page, name: string) => page.getByRole("button", { name, exact: true });
const adding = (page: Page) => page.getByRole("dialog", { name: "Add a panel" });
const puts = (world: BoardWorld): Asked[] => world.of(DOC).filter((a) => a.method === "PUT");
const sent = (a: Asked) => JSON.parse(a.body!) as { panels: { id: string; type: string; queries?: { kind: string; trace_id?: string }[] }[]; variables?: { name: string; query: Record<string, unknown> }[] };

/** Adds a panel of the type whose schema title is given, by "+ Panel". */
async function addType(page: Page, type: string) {
  await button(page, "+ Panel").click();
  await adding(page).getByRole("button", { name: new RegExp(`^${PANELS[type].title.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}`) }).click();
}

test('"+ Panel" lists the twelve types, in their order', async ({ page, context }, info) => {
  const { api } = landing(ONE);
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  await button(page, "+ Panel").click();
  const titles = adding(page).locator(".add-panel-title");
  await expect(titles).toHaveText(ORDER.map((t) => PANELS[t].title));
  await expect(adding(page).locator(".add-panel-about")).toHaveText(ORDER.map((t) => PANELS[t].description));
  await page.screenshot({ path: info.outputPath("add-panel.png") });
  expect(await violations(page)).toEqual([]);
});

test("each panel type without a renderer shows a placeholder, in a panel that fills its cell", async ({ page, context }) => {
  const { api } = landing(ONE);
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  await button(page, "Edit").click();
  for (const type of PLACEHOLDER_TYPES) {
    await addType(page, type);
    const frame = panel(page, type);
    await expect(frame).toHaveAttribute("data-type", type);
    await expect(frame.locator(".panel-body")).toHaveText("This type is not drawn yet.");
    await expect(frame).toHaveAttribute("data-said", JSON.stringify(["This type is not drawn yet."]));
    // The frame fills its grid cell, and the stub fills the frame's body.
    const cell = (await page.locator(".react-grid-item", { has: frame }).boundingBox())!;
    const box = (await frame.boundingBox())!;
    const body = (await frame.locator(".panel-body").boundingBox())!;
    const stub = (await frame.locator(".panel-body > .type-not-drawn").boundingBox())!;
    for (const [a, b] of [
      [cell, box],
      [body, stub],
    ]) {
      expect(Math.abs(a.x - b.x), `${type}: x`).toBeLessThanOrEqual(1);
      expect(Math.abs(a.y - b.y), `${type}: y`).toBeLessThanOrEqual(1);
      expect(Math.abs(a.width - b.width), `${type}: width`).toBeLessThanOrEqual(1);
      expect(Math.abs(a.height - b.height), `${type}: height`).toBeLessThanOrEqual(1);
    }
    // The body is most of the frame: the stub is not a line at its top.
    expect(stub.height, type).toBeGreaterThan(box.height / 2);
    await page.getByRole("button", { name: "Close the side editor" }).click();
  }
  expect(await violations(page)).toEqual([]);
});

test('"+ Panel → trace" declares the trace variable once, and a second trace panel declares nothing new', async ({ page, context }) => {
  const { world, api } = landing(ONE);
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");

  await addType(page, "trace");
  // A trace goes in the drawer: its row under the grid.
  await expect(page.locator('[data-drawer-panel="trace"]')).toBeVisible();
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  const first = sent(puts(world)[0]);
  expect(first.panels.find((p) => p.id === "trace")?.queries).toEqual([{ id: "a", kind: "trace", trace_id: "$trace" }]);
  expect(first.variables).toEqual([{ name: "trace", title: "Trace", query: { kind: "log-values", field: "trace_id" } }]);
  await expect(page.locator(".board-bar")).toContainText("Saved as version 2");

  await addType(page, "trace");
  await expect(page.locator('[data-drawer-panel="trace-2"]')).toBeVisible();
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(2);
  const second = sent(puts(world)[1]);
  expect(second.panels.map((p) => p.id)).toEqual(["first", "trace", "trace-2"]);
  expect(second.variables).toEqual(first.variables);
  expect(await violations(page)).toEqual([]);
});

test("a variable the draft declares already is kept as it is, whatever the starter's says", async ({ page, context }) => {
  const own = { name: "trace", title: "Mine", query: { kind: "label-values", name: "requests_total", label: "trace_id" } };
  const { world, api } = landing(dashboard("standin", "Mine", [stat("first", { x: 0, y: 0, w: 6, h: 4 })], { variables: [own] }));
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  await addType(page, "trace");
  // A trace goes in the drawer: its row under the grid.
  await expect(page.locator('[data-drawer-panel="trace"]')).toBeVisible();
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  expect(sent(puts(world)[0]).variables).toEqual([own]);
  expect(await violations(page)).toEqual([]);
});
