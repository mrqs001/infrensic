import { expect, test, type Page } from "@playwright/test";
import { readFileSync, statSync } from "node:fs";
import { resolve } from "node:path";
import { pixel, runs } from "./drawn";
import { ORIGIN, POLICY, Status, buildOnce, serve, violations } from "./mock";

// The grid, the drawing and the charts, each drawn on a page of its own,
// served with the server's own policy. What is asserted is what is drawn: boxes, paths and pixels.

const SURFACE = "#10151d";
const SERIES = "#3987e5";
const FINE = "#3ee0c4";
const TRACK = "#202a36";
const LAND = "#18202b";
const RAMP_LAST = "#b5a0fc";

test.beforeAll(async () => {
  await buildOnce();
});

test.beforeEach(async ({ context }) => {
  await serve(context, () => new Status(404, "the harness asks nothing"));
});

/** Console errors and uncaught errors, from now on. */
function errors(page: Page): string[] {
  const seen: string[] = [];
  page.on("console", (m) => {
    if (m.type() === "error") seen.push(m.text());
  });
  page.on("pageerror", (e) => seen.push(String(e)));
  return seen;
}

async function show(page: Page, what: "grid" | "flow" | "charts", also = "") {
  await page.goto(`${ORIGIN}/harness/libraries?show=${what}${also}`);
  await expect(page.locator(`body[data-ready=${what}]`)).toHaveCount(1);
}

async function drag(page: Page, from: { x: number; y: number }, dx: number, dy: number) {
  await page.mouse.move(from.x, from.y);
  await page.mouse.down();
  for (let i = 1; i <= 10; i++) await page.mouse.move(from.x + (dx * i) / 10, from.y + (dy * i) / 10);
  await page.mouse.up();
}

const centre = (b: { x: number; y: number; width: number; height: number }) => ({ x: b.x + b.width / 2, y: b.y + b.height / 2 });

test("the recorder hears a broken policy", async ({ page }) => {
  const response = await page.goto(`${ORIGIN}/harness/policy-control`);
  expect(response!.headers()["content-security-policy"]).toBe(POLICY);
  await expect(page.locator("body[data-ready=control]")).toHaveCount(1);
  // The page added a <style> element and set a style attribute: the policy refuses both, and the recorder heard each.
  await expect.poll(() => violations(page)).toEqual(["style-src-elem inline", "style-src-attr inline"]);
  // Neither took effect: the policy is in force, not only reported.
  expect(await page.locator("#probe").evaluate((e) => getComputedStyle(e).outlineStyle)).toBe("none");
});

test("the grid moves and resizes a panel under React 19", async ({ page }) => {
  // The grid as it comes: react-draggable 4.7.2, which react-grid-layout brings, adds a <style>
  // element of its own when a drag begins, and the policy refuses it. This is why the page keeps
  // that element's place and holds its two rules in a stylesheet of its own (the harness does both).
  await show(page, "grid", "&plain");
  await drag(page, centre((await page.locator("[data-item=a] .grip").boundingBox())!), 60, 0);
  await expect.poll(() => violations(page)).toEqual(["style-src-elem inline"]);

  const seen = errors(page);
  await show(page, "grid");
  const layout = () => page.evaluate(() => window.lib.layout());
  expect(await layout()).toEqual({ a: { x: 0, y: 0, w: 4, h: 2 }, b: { x: 0, y: 4, w: 4, h: 2 } });
  // 24 columns in 1,200 px, 12 px between them and 16 px around: a column is (1200 - 2 × 16 - 23 × 12) / 24 px wide.
  const column = (1200 - 2 * 16 - 23 * 12) / 24;
  const a = page.locator("[data-item=a]");
  const before = (await a.boundingBox())!;
  expect(before.width).toBeCloseTo(4 * column + 3 * 12, 0);

  await drag(page, centre((await a.locator(".grip").boundingBox())!), 2 * (column + 12), 0);
  await expect.poll(async () => (await layout()).a).toEqual({ x: 2, y: 0, w: 4, h: 2 });
  // The grid's own stylesheet eases a dropped panel into place over 200 ms: its box is read once it is there.
  await expect.poll(async () => Math.abs((await a.boundingBox())!.x - before.x - 2 * (column + 12))).toBeLessThanOrEqual(1);
  const moved = (await a.boundingBox())!;
  expect(Math.abs(moved.y - before.y)).toBeLessThanOrEqual(1);
  expect(Math.abs(moved.width - before.width)).toBeLessThanOrEqual(1);

  await drag(page, centre((await a.locator(".react-resizable-handle").boundingBox())!), column + 12, 0);
  await expect.poll(async () => (await layout()).a).toEqual({ x: 2, y: 0, w: 5, h: 2 });
  await expect.poll(async () => Math.abs((await a.boundingBox())!.width - moved.width - (column + 12))).toBeLessThanOrEqual(1);
  const sized = (await a.boundingBox())!;
  expect(Math.abs(sized.x - moved.x)).toBeLessThanOrEqual(1);
  // The other panel stood where it was.
  expect((await layout()).b).toEqual({ x: 0, y: 4, w: 4, h: 2 });

  // No script added a <style> element, and the rule that hides a selection made while dragging is the page's own.
  expect(await page.locator("style").count()).toBe(0);
  expect(await page.evaluate(() => [...document.styleSheets].some((sheet) => [...sheet.cssRules].some((r) => r.cssText.includes(".react-draggable-transparent-selection"))))).toBe(true);
  expect(seen).toEqual([]);
  expect(await violations(page)).toEqual([]);
});

test("react flow drags a node and draws its edge", async ({ page }) => {
  const seen = errors(page);
  await show(page, "flow");
  const node = (id: string) => page.locator(`.react-flow__node[data-id=${id}]`);
  await expect(node("a")).toBeVisible();
  await expect(node("b")).toBeVisible();
  const before = (await node("b").boundingBox())!;
  await drag(page, centre(before), 100, 60);
  await expect.poll(async () => (await page.evaluate(() => window.lib.nodes())).b).toEqual({ x: 400, y: 220 });
  const after = (await node("b").boundingBox())!;
  expect(Math.abs(after.x - before.x - 100)).toBeLessThanOrEqual(1);
  expect(Math.abs(after.y - before.y - 60)).toBeLessThanOrEqual(1);

  // The edge's path, in the page's own pixels, begins at a's source handle and ends at b's target handle.
  const path = page.locator(".react-flow__edge-path");
  await expect(path).toHaveCount(1);
  const ends = await path.evaluate((p) => {
    const path = p as unknown as SVGPathElement;
    const m = path.getScreenCTM()!;
    const on = (at: number) => {
      const q = path.getPointAtLength(at).matrixTransform(m);
      return { x: q.x, y: q.y };
    };
    return { from: on(0), to: on(path.getTotalLength()) };
  });
  const away = (p: { x: number; y: number }, b: { x: number; y: number; width: number; height: number }) => Math.hypot(Math.max(b.x - p.x, 0, p.x - (b.x + b.width)), Math.max(b.y - p.y, 0, p.y - (b.y + b.height)));
  expect(away(ends.from, (await node("a").locator(".react-flow__handle.source").boundingBox())!)).toBeLessThanOrEqual(2);
  expect(away(ends.to, (await node("b").locator(".react-flow__handle.target").boundingBox())!)).toBeLessThanOrEqual(2);
  // And it is a line, not a point: as long as the nodes are apart.
  expect(Math.hypot(ends.to.x - ends.from.x, ends.to.y - ends.from.y)).toBeGreaterThan(100);

  const credit = page.getByRole("link", { name: "React Flow attribution" });
  await expect(credit).toBeVisible();
  expect(await credit.getAttribute("href")).toContain("https://reactflow.dev");

  expect(seen).toEqual([]);
  expect(await violations(page)).toEqual([]);
});

test("echarts draws lines, a ring and the world, on canvas", async ({ page }) => {
  const seen = errors(page);
  await show(page, "charts");
  const canvas = (id: string) => page.locator(`#${id} canvas`);
  const probe = (name: string) => page.evaluate((n) => window.lib.probe(n), name);
  for (const id of ["line", "ring", "world"]) await expect(canvas(id)).toHaveCount(1);
  expect(await page.evaluate(() => window.devicePixelRatio)).toBe(1);

  // A flat line at 1 through three steps, the middle one with no value: two points, and nothing between them.
  const [first, second, third] = [await probe("line.first"), await probe("line.second"), await probe("line.third")];
  expect(await pixel(canvas("line"), first.x, first.y)).toBe(SERIES);
  expect(await pixel(canvas("line"), third.x, third.y)).toBe(SERIES);
  expect(await pixel(canvas("line"), (first.x + second.x) / 2, first.y)).toBe(SURFACE);
  expect(await pixel(canvas("line"), second.x, first.y)).toBe(SURFACE);
  // Along that row the series colour is there twice, each a point's width, never a line across.
  const marks = (await runs(canvas("line"), first.y, first.x - 20, third.x + 20)).filter((r) => r.colour === SERIES);
  expect(marks).toHaveLength(2);
  for (const m of marks) expect(m.length).toBeLessThan(20);

  // A ring of 0.25: a quarter of the half circle is the figure's, the rest its track.
  const eighth = await probe("ring.0.125");
  const further = await probe("ring.0.6");
  expect(await pixel(canvas("ring"), eighth.x, eighth.y)).toBe(FINE);
  expect(await pixel(canvas("ring"), further.x, further.y)).toBe(TRACK);

  // The world, GB at 30 of 30: Britain in the ramp's last colour, France as land with no lines.
  const gb = await probe("world.54,-2");
  const fr = await probe("world.47,2");
  expect(await pixel(canvas("world"), gb.x, gb.y)).toBe(RAMP_LAST);
  expect(await pixel(canvas("world"), fr.x, fr.y)).toBe(LAND);

  // A narrower window: each canvas is as wide as its container again.
  const wide = await canvas("line").evaluate((c) => (c as HTMLCanvasElement).width);
  await page.setViewportSize({ width: 1240, height: 900 });
  for (const id of ["line", "ring", "world"]) {
    await expect.poll(() => page.locator(`#${id}`).evaluate((e) => e.querySelector("canvas")!.width - e.clientWidth)).toBe(0);
  }
  expect(await canvas("line").evaluate((c) => (c as HTMLCanvasElement).width)).toBe(wide - 200);
  // And it is drawn again at that width, not left blank.
  const again = await probe("line.third");
  await expect.poll(() => pixel(canvas("line"), again.x, again.y)).toBe(SERIES);

  expect(seen).toEqual([]);
  expect(await violations(page)).toEqual([]);
});

test("the world names the countries the enricher gives", () => {
  const file = resolve(import.meta.dirname, "../public/world-110m.json");
  expect(statSync(file).size).toBeLessThan(300 * 1024);
  const world = JSON.parse(readFileSync(file, "utf8")) as { type: string; features: { type: string; properties: Record<string, unknown>; geometry: { type: string } }[] };
  expect(world.type).toBe("FeatureCollection");
  expect(world.features.length).toBeGreaterThan(170);
  for (const f of world.features) {
    expect(Object.keys(f.properties).sort()).toEqual(["iso", "name"]);
    expect(typeof f.properties.name).toBe("string");
    expect(f.properties.iso).not.toBe("-99");
    expect(f.properties.iso).toMatch(/^([A-Z]{2})?$/);
    expect(["Polygon", "MultiPolygon"]).toContain(f.geometry.type);
  }
  for (const iso of ["GB", "US", "SE", "FR", "NO", "PT", "BR"]) expect(world.features.filter((f) => f.properties.iso === iso), iso).toHaveLength(1);
});
