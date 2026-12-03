import AxeBuilder from "@axe-core/playwright";
import { expect, test } from "@playwright/test";
import type { Figure } from "../src/dash/document";
import type { Reading } from "../src/dash/figures";
import { DASHES, PEOPLE_RAMP, SERIES, STATE, SURFACE, TONE, TRAFFIC, WORD, toneOf } from "../src/dash/palette";
import { ratio, rgb } from "./colour";
import { boards } from "./boards";
import { ORIGIN, open, serve, violations, world } from "./mock";

// The page's custom properties are palette.ts's values,
// every colour that writes reads on the surface under it, a figure's colour is its state's or its
// document's and nothing else's, the ground has depth, and motion follows the reader's
// preference while the page is open.

test("the page and canvas share the same colour tokens", async ({ page, context }) => {
  await serve(context, world().api);
  await open(page, "?view=hosts");
  await expect(page.locator(".strip .tile").first()).toBeVisible();
  const want: Record<string, string> = {
    "--ground": SURFACE.ground,
    "--panel": SURFACE.panel,
    "--raised": SURFACE.raised,
    "--rule": SURFACE.rule,
    "--grid": SURFACE.grid,
    "--ink": SURFACE.ink,
    "--ink-2": SURFACE.ink2,
    "--ink-3": SURFACE.ink3,
    "--state-fine": STATE.fine,
    "--state-slow": STATE.slow,
    "--state-failing": STATE.failing,
    "--state-unknown": STATE.unknown,
    "--traffic": TRAFFIC,
    ...Object.fromEntries(SERIES.map((colour, i) => [`--s${i + 1}`, colour])),
  };
  const got = await page.evaluate((names) => {
    const style = getComputedStyle(document.documentElement);
    return Object.fromEntries(names.map((n) => [n, style.getPropertyValue(n).trim()]));
  }, [...Object.keys(want), "--s6", "--panel-raised"]);
  // The one palette is five: the sixth series colour and the old raised panel are gone.
  expect(got).toEqual({ ...want, "--s6": "", "--panel-raised": "" });
  expect(SERIES).toEqual(["#3b9eff", "#a3e635", "#e879f9", "#22d3ee", "#fb923c"]);
  expect(DASHES).toEqual([null, [8, 4], [1, 4], [10, 3, 2, 3], [4, 3]]);
  expect(PEOPLE_RAMP).toEqual(["#513f83", "#6851a5", "#8065c9", "#9b7fed", "#b5a0fc"]);
  // Explore's chart draws with the same five, each with the same dash.
  await page.goto(`${ORIGIN}/harness/look`);
  await expect(page.locator("body[data-ready=look]")).toHaveCount(1);
  expect(await page.evaluate(() => window.look.chart)).toEqual({ series: [...SERIES], dashes: DASHES.map((d) => (d === null ? null : d.join(" "))), same: true });
  expect(await violations(page)).toEqual([]);
});

test("every colour that writes reads on the surface under it", () => {
  for (const ink of [SURFACE.ink, SURFACE.ink2, SURFACE.ink3]) {
    for (const under of [SURFACE.panel, SURFACE.raised, SURFACE.ground]) expect(ratio(ink, under), `${ink} on ${under}`).toBeGreaterThanOrEqual(4.5);
  }
  // A state's colour and violet write large figures.
  for (const colour of [STATE.fine, STATE.slow, STATE.failing, TRAFFIC]) expect(ratio(colour, SURFACE.panel), `${colour} on the panel`).toBeGreaterThanOrEqual(4.5);
  // Unknown marks and fills, and never writes.
  expect(ratio(STATE.unknown, SURFACE.panel)).toBeGreaterThanOrEqual(3);
  for (const colour of SERIES) expect(ratio(colour, SURFACE.panel), `${colour} on the panel`).toBeGreaterThanOrEqual(3);
  // The contrast of each ink on the panel, to one decimal.
  expect([SURFACE.ink, SURFACE.ink2, SURFACE.ink3, STATE.failing].map((c) => Math.round(ratio(c, SURFACE.panel) * 10) / 10)).toEqual([15.7, 9.6, 6.2, 6.2]);
});

test("a figure wears its state, violet by its document, or ink", () => {
  const got = (value: number | null, state: Reading["state"]): Reading => ({ value, state, incomplete: false, why: value === null ? "no value at V's step" : null });
  const p95: Figure = { value: { query: "p95" }, unit: "s", slow_above: 1 };
  expect(toneOf(got(1.46, "slow"), p95)).toBe("slow");
  expect(toneOf(got(0.4, "fine"), p95)).toBe("fine");
  expect(toneOf(got(0.4, "failing"), { value: { query: "f" }, failing_above: 0.05 })).toBe("failing");
  // With no threshold, a figure is in ink, whatever state its reading has.
  const rate: Figure = { value: { query: "rate" }, unit: "req/s" };
  expect(toneOf(got(6.78, "fine"), rate)).toBe("ink");
  expect(toneOf(got(6.78, "fine"), { ...rate, tone: "traffic" })).toBe("traffic");
  // No value: muted, whatever the document asks.
  expect(toneOf(got(null, "unknown"), p95)).toBe("unknown");
  expect(toneOf(got(null, "unknown"), { ...rate, tone: "traffic" })).toBe("unknown");
  expect(TONE).toEqual({ fine: STATE.fine, slow: STATE.slow, failing: STATE.failing, unknown: SURFACE.ink3, traffic: TRAFFIC, ink: SURFACE.ink });
  expect(WORD).toEqual({ fine: "fine", slow: "slow", failing: "failing", unknown: "unknown" });
});

test("the ground has depth", async ({ page, context }) => {
  // The board panel uses the shared panel surface.
  await serve(context, boards().api);
  await open(page, "?view=board&project=standin");
  const card = page.locator("section.panel-frame[data-type=stat]").first();
  await expect(card).toBeVisible();
  const body = await page.evaluate(() => {
    const s = getComputedStyle(document.body);
    return { image: s.backgroundImage, attachment: s.backgroundAttachment, colour: s.backgroundColor };
  });
  expect(body.image).toBe(`radial-gradient(1200px 420px at 25% 0%, ${rgb(SURFACE.glow)} 0%, ${rgb(SURFACE.ground)} 62%)`);
  expect(body.attachment).toBe("fixed");
  expect(body.colour).toBe(rgb(SURFACE.ground));
  // A panel sits above it: a light edge inside its top, and a shadow under it.
  const panel = await card.evaluate((el) => {
    const s = getComputedStyle(el);
    return { shadow: s.boxShadow, image: s.backgroundImage, radius: s.borderTopLeftRadius, border: s.borderTopColor };
  });
  // The board's glass: a white edge 1 px inside its top, and a black shadow cast below it.
  expect(panel.shadow).toMatch(/rgba\(255, 255, 255, 0\.0\d\) 0px 1px 0px 0px inset/);
  expect(panel.shadow).toMatch(/rgba\(0, 0, 0, 0\.\d+\) 0px [1-9]\d*px [1-9]\d*px -\d+px(,|$)/);
  expect(panel.image).toMatch(/gradient\(/);
  expect(panel.radius).toBe("12px");
  expect(await violations(page)).toEqual([]);
});

test("motion follows the preference while the page is open", async ({ page, context }) => {
  await serve(context, world().api);
  await page.goto(`${ORIGIN}/harness/look`);
  const probe = page.locator("#motion");
  await expect(probe).toHaveText("moving");
  await page.emulateMedia({ reducedMotion: "reduce" });
  await expect(probe).toHaveText("still");
  await page.emulateMedia({ reducedMotion: "no-preference" });
  await expect(probe).toHaveText("moving");
  // The state icons: one shape a state, drawn with presentation attributes alone.
  const icons = await page.locator("#icons svg").evaluateAll((all) => all.map((svg) => ({ state: svg.getAttribute("data-state"), shape: svg.firstElementChild!.tagName, style: svg.querySelectorAll("[style]").length + (svg.hasAttribute("style") ? 1 : 0), fill: svg.firstElementChild!.getAttribute("fill"), stroke: svg.firstElementChild!.getAttribute("stroke") })));
  expect(icons).toEqual([
    { state: "fine", shape: "circle", style: 0, fill: STATE.fine, stroke: null },
    { state: "slow", shape: "path", style: 0, fill: STATE.slow, stroke: null },
    { state: "failing", shape: "rect", style: 0, fill: STATE.failing, stroke: null },
    { state: "unknown", shape: "circle", style: 0, fill: "none", stroke: STATE.unknown },
  ]);
  expect(await violations(page)).toEqual([]);
});

test("Explore views have no serious accessibility violations", async ({ page, context }) => {
  await serve(context, world().api);
  await open(page, "?view=hosts");
  await expect(page.locator(".strip .tile").first()).toBeVisible();
  for (const [view, linkName] of [
    ["Hosts", null],
    ["Services", "Services"],
    ["Logs", "Explore"],
    ["Data & Storage", "Data & Storage"],
  ] as const) {
    if (linkName) await page.getByRole("link", { name: linkName, exact: true }).click();
    await expect(page.locator("main")).not.toBeEmpty();
    await expect(page.locator("main")).toHaveAttribute("aria-busy", "false");
    const found = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa"]).analyze();
    expect(found.violations.filter((v) => v.impact === "serious" || v.impact === "critical").map((v) => `${view}: ${v.id}: ${v.nodes.map((n) => n.target).join(" ")}`)).toEqual([]);
  }
  expect(await violations(page)).toEqual([]);
});

declare global {
  interface Window {
    look: { chart: { series: string[]; dashes: (string | null)[]; same: boolean } };
  }
}
