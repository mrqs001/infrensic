import { expect, test, type Locator, type Page } from "@playwright/test";
import { HEAT_RAMP } from "../src/dash/palette";
import { boards, dashboard, seriesAnswer, type Drawn } from "./boards";
import { MINUTE, SECOND, Status, open, serve, violations, type Answerer } from "./mock";

// A heatmap: a histogram's buckets over the range, from fn=bucket_rate. Each cell's
// colour is its bucket's observations a second at its step, from 0 to the answer's largest cell,
// on HEAT_RAMP. A measured zero is the ramp's first step; a cell with no value is not drawn, and
// counted. An answer that leaves something out (a refused stream, a cut, several groups) draws
// nothing at all: its other buckets would read too low. Under the chart, V's column in words.
test.use({ timezoneId: "UTC" });

/** 14:02:00 UTC, past 2^53, in the middle of the range: steps 15 s apart, V's the 121st. */
const V = 1_800_000_000_000_000_000n + 21_720n * SECOND;
const F = V - 30n * MINUTE;
const T = V + 30n * MINUTE;
const STEPS = 241;
const heldAt = (more: { v?: bigint } = {}) => `?view=board&project=standin&dash=overview&dv=1&pv=2&from=${F}&to=${T}&v=${more.v ?? V}&k=7`;

const panel = (page: Page, id: string) => page.locator(`[data-panel="${id}"]`);
const chart = (page: Page, id: string) => panel(page, id).locator("figure.heatmap");
const readout = (page: Page, id: string) => chart(page, id).locator(".heat-readout li");

type Grid = { x: number; y: number; w: number; h: number };
const DURATIONS = { id: "d", kind: "app-series", name: "request_duration_seconds", fn: "bucket_rate" };
const heatmap = (id: string, grid: Grid, query: Record<string, unknown> = DURATIONS, options: Record<string, unknown> = { unit: "s" }) => ({ id, type: "heatmap", title: id, grid, options, queries: [query] });

/** One bucket of a bucket_rate answer: its bound, other labels, and its rate at each step. */
const bucket = (le: string, value: Drawn["value"], labels: Record<string, string> = {}): Drawn => ({ labels: { ...labels, le }, value });
const flat = (v: number) => () => v;

function landing(panels: unknown[], also: Answerer) {
  return boards({ dashboards: { standin: { overview: [dashboard("standin", "Heat", panels)] } } }, also);
}
const series = (answer: (url: URL) => unknown): Answerer => (url) => (url.pathname === "/v1/app/series" ? answer(url) : undefined);

/** The chart's plot as its figure says it, and the place of a cell's middle on its canvas. */
async function plotOf(page: Page, id: string) {
  const figure = chart(page, id);
  const [left, top, right, bottom] = (await figure.getAttribute("data-plot"))!.split(",").map(Number);
  const [steps, buckets] = [Number(await figure.getAttribute("data-steps")), Number(await figure.getAttribute("data-buckets"))];
  const canvas = figure.locator("canvas").first();
  const cell = (step: number, b: number) => ({ x: left + ((step + 0.5) * (right - left)) / steps, y: bottom - ((b + 0.5) * (bottom - top)) / buckets });
  return { left, top, right, bottom, steps, buckets, canvas, canvases: figure, cell };
}

/**
 * The colour a chart shows at (x, y) of its canvases, from their top left: `#rrggbb`, or
 * `#rrggbbaa` where it is not opaque. ECharts 6 draws a heatmap's cells on a layer of their own,
 * a canvas over the axes' and under V's line: what is seen is those canvases laid one on another
 * in their order, as tests/drawn.ts reads one. Read at a device pixel ratio of 1.
 */
async function pixel(figure: Locator, x: number, y: number): Promise<string> {
  return figure.locator("canvas").evaluateAll(
    (canvases, [x, y]) => {
      const out = document.createElement("canvas");
      [out.width, out.height] = [1, 1];
      const context = out.getContext("2d")!;
      for (const c of canvases as HTMLCanvasElement[]) {
        if (c.width !== c.clientWidth) throw new Error(`the canvas is ${c.width} px wide and shown ${c.clientWidth} px wide: its pixels are not the page's`);
        context.drawImage(c, x, y, 1, 1, 0, 0, 1, 1);
      }
      const d = context.getImageData(0, 0, 1, 1).data;
      const two = (n: number) => n.toString(16).padStart(2, "0");
      return `#${two(d[0])}${two(d[1])}${two(d[2])}${d[3] === 255 ? "" : two(d[3])}`;
    },
    [Math.floor(x), Math.floor(y)] as const,
  );
}

/** How far apart two colours are, channel by channel. */
const near = (a: string, b: string) => Math.hypot(...[1, 3, 5].map((i) => parseInt(a.slice(i, i + 2), 16) - parseInt(b.slice(i, i + 2), 16)));

test("each cell is drawn in its rate's colour: a measured zero the ramp's first step, the largest its last, and a cell with no value not at all", async ({ page, context }) => {
  // Four buckets. ≤ 5 ms: a measured 0. 5–10 ms: 2 a second, two fifths of the largest. 10–25 ms:
  // 5, the largest. Over 25 ms: rising, and no value for ten steps.
  const { api } = landing(
    [heatmap("durations", { x: 0, y: 0, w: 24, h: 8 })],
    series((url) => seriesAnswer(url, [bucket("0.005", flat(0)), bucket("0.01", flat(2)), bucket("0.025", flat(5)), bucket("+Inf", (i) => (i >= 40 && i < 50 ? null : i / 100))])),
  );
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt());
  await expect(panel(page, "durations")).toHaveAttribute("data-drawn", "yes");
  const plot = await plotOf(page, "durations");
  expect([plot.steps, plot.buckets]).toEqual([STEPS, 4]);
  // Three known rates, read from what the canvas shows, at steps across the range (V's line is on step 120).
  for (const step of [3, 119, 230]) {
    for (const [b, colour] of [
      [0, HEAT_RAMP[0]],
      [1, HEAT_RAMP[2]],
      [2, HEAT_RAMP[HEAT_RAMP.length - 1]],
    ] as const) {
      const { x, y } = plot.cell(step, b);
      const seen = await pixel(plot.canvases, x, y);
      expect(near(seen, colour), `step ${step}, bucket ${b}: ${seen} for ${colour}`).toBeLessThanOrEqual(3);
    }
  }
  // A measured zero is not the background: it is drawn.
  const zero = await pixel(plot.canvases, plot.cell(60, 0).x, plot.cell(60, 0).y);
  expect(zero.length, "a zero cell is opaque").toBe(7);
  // Rising: a cell of 2.30 a second is lighter than one of 0.30.
  const lum = (hex: string) => [1, 3, 5].reduce((n, i) => n + parseInt(hex.slice(i, i + 2), 16), 0);
  expect(lum(await pixel(plot.canvases, plot.cell(230, 3).x, plot.cell(230, 3).y))).toBeGreaterThan(lum(await pixel(plot.canvases, plot.cell(30, 3).x, plot.cell(30, 3).y)));
  // No value: nothing is drawn, and the panel's face shows; the cells are counted.
  for (const step of [40, 45, 49]) expect(await pixel(plot.canvases, plot.cell(step, 3).x, plot.cell(step, 3).y), `step ${step}`).toBe("#00000000");
  await expect(chart(page, "durations").locator(".notes")).toHaveText("10 cells have no value");
  await expect(panel(page, "durations")).toHaveAttribute("data-said", JSON.stringify(["10 cells have no value"]));
  // The legend: from 0 to the largest cell.
  await expect(chart(page, "durations").locator(".heat-scale")).toHaveText("0 to 5.00/s observations a second");
  expect(await violations(page)).toEqual([]);
});

test("each bucket is labelled by its range in the panel's unit, +Inf as over the last bound", async ({ page, context }) => {
  const SECONDS = ["0.005", "0.01", "0.025", "0.05", "0.1", "0.25", "0.5", "1", "2.5", "5", "10", "+Inf"];
  const MS = ["5", "10", "250", "1000", "2500", "+Inf"];
  const { api } = landing([heatmap("seconds", { x: 0, y: 0, w: 24, h: 8 }), heatmap("ms", { x: 0, y: 8, w: 6, h: 6 }, { ...DURATIONS, name: "took_ms" }, { unit: "ms" })], (url) => {
    if (url.pathname !== "/v1/app/series") return undefined;
    // Given out of their order: they are drawn in the order of their bounds.
    const les = url.searchParams.get("name") === "took_ms" ? MS : SECONDS;
    return seriesAnswer(url, [...les].reverse().map((le, j) => bucket(le, flat(j / 10))));
  });
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 1000 });
  await open(page, heldAt());
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(2);
  await expect(readout(page, "seconds").locator(".name")).toHaveText(["≤ 5 ms", "5–10 ms", "10–25 ms", "25–50 ms", "50–100 ms", "100–250 ms", "250–500 ms", "500 ms–1 s", "1–2.5 s", "2.5–5 s", "5–10 s", "over 10 s"]);
  await expect(readout(page, "ms").locator(".name")).toHaveText(["≤ 5 ms", "5–10 ms", "10–250 ms", "250 ms–1 s", "1–2.5 s", "over 2.5 s"]);
  // The axis says the same, lowest at the foot: its labels are the figure's.
  await expect(chart(page, "ms")).toHaveAttribute("data-labels", JSON.stringify(["≤ 5 ms", "5–10 ms", "10–250 ms", "250 ms–1 s", "1–2.5 s", "over 2.5 s"]));
  // In a wide panel and a narrow one, no range is cut short.
  for (const id of ["seconds", "ms"]) {
    const cut = await readout(page, id)
      .locator(".name")
      .evaluateAll((els) => els.filter((e) => e.scrollWidth > e.clientWidth + 1).map((e) => e.textContent));
    expect(cut, `ranges cut in ${id}`).toEqual([]);
  }
  expect(await violations(page)).toEqual([]);
});

test("the readout gives V's column as text, and moves with V", async ({ page, context }) => {
  // Over 25 ms rises a hundredth a step; 10–25 ms has no value at V's step.
  const { api } = landing(
    [heatmap("durations", { x: 0, y: 0, w: 24, h: 8 })],
    series((url) => seriesAnswer(url, [bucket("0.005", flat(0)), bucket("0.01", flat(0.004)), bucket("0.025", (i) => (i === 120 ? null : 3)), bucket("+Inf", (i) => i / 100)])),
  );
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt());
  await expect(panel(page, "durations")).toHaveAttribute("data-drawn", "yes");
  await expect(chart(page, "durations").locator(".heat-at")).toHaveText("At V, 14:02:00");
  // A small rate is written with its figures, never rounded to a zero it is not.
  await expect(readout(page, "durations")).toHaveText(["≤ 5 ms 0/s", "5–10 ms 0.0040/s", "10–25 ms no value", "over 25 ms 1.20/s"]);
  // ] moves V a step: the readout follows.
  await page.keyboard.press("]");
  await expect.poll(() => new URL(page.url()).searchParams.get("v")).toBe(String(V + 15n * SECOND));
  await expect(chart(page, "durations").locator(".heat-at")).toHaveText("At V, 14:02:15");
  await expect(readout(page, "durations")).toHaveText(["≤ 5 ms 0/s", "5–10 ms 0.0040/s", "10–25 ms 3.00/s", "over 25 ms 1.21/s"]);
  // V's line is drawn at V, at its column's beginning: V is step 121's time.
  const plot = await plotOf(page, "durations");
  const vx = Math.round(plot.left + (121 * (plot.right - plot.left)) / plot.steps);
  const seen = await Promise.all([vx - 1, vx, vx + 1].map((x) => pixel(plot.canvases, x, plot.top + 2)));
  expect(seen.some((c) => near(c, "#8b97a6") <= 3), `V's line near x ${vx}: ${seen}`).toBe(true);
  // A click on the chart sets V to the step under it.
  const box = (await plot.canvas.boundingBox())!;
  await page.mouse.click(box.x + plot.cell(60, 0).x, box.y + plot.top + 10);
  await expect.poll(() => new URL(page.url()).searchParams.get("v")).toBe(String(F + 60n * 15n * SECOND));
  await expect(chart(page, "durations").locator(".heat-at")).toHaveText("At V, 13:47:00");
  expect(await violations(page)).toEqual([]);
});

// One interval of a step, from its time to the next, is each cell's, the pointer's and the
// readout's: V 12 s after a step is in that step's cell, its line drawn there and its rate read.
test("V's line, the readout and a click read one interval: a cell is its step's time to the next", async ({ page, context }) => {
  const at = F + 120n * 15n * SECOND + 12n * SECOND;
  const { api } = landing([heatmap("durations", { x: 0, y: 0, w: 24, h: 8 })], series((url) => seriesAnswer(url, [bucket("0.005", (i) => i / 100), bucket("+Inf", flat(1))])));
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt({ v: at }));
  await expect(panel(page, "durations")).toHaveAttribute("data-drawn", "yes");
  // The readout: step 120's cell holds V.
  await expect(chart(page, "durations").locator(".heat-at")).toHaveText("At V, 14:02:00");
  await expect(readout(page, "durations").first()).toHaveText("≤ 5 ms 1.20/s");
  // V's line is drawn inside that cell: between its left edge and its right one.
  const plot = await plotOf(page, "durations");
  const edge = (i: number) => plot.left + (i * (plot.right - plot.left)) / plot.steps;
  const columns = await Promise.all(Array.from({ length: Math.ceil(edge(122) - edge(119)) + 1 }, (_, d) => Math.floor(edge(119)) + d).map(async (x) => [x, await pixel(plot.canvases, x, plot.top + 2)] as const));
  const drawn = columns.filter(([, c]) => near(c, "#8b97a6") <= 3).map(([x]) => x);
  expect(drawn.length, `V's line near cells 119 to 121: ${JSON.stringify(columns)}`).toBeGreaterThan(0);
  for (const x of drawn) {
    expect(x, "V's line is in step 120's cell").toBeGreaterThanOrEqual(Math.floor(edge(120)));
    expect(x, "V's line is in step 120's cell").toBeLessThan(Math.ceil(edge(121)));
  }
  // A click in the right part of a cell sets V to that cell's step, not the next.
  const box = (await plot.canvas.boundingBox())!;
  await page.mouse.click(box.x + edge(60) + 0.8 * (edge(61) - edge(60)), box.y + plot.top + 10);
  await expect.poll(() => new URL(page.url()).searchParams.get("v")).toBe(String(F + 60n * 15n * SECOND));
  await expect(chart(page, "durations").locator(".heat-at")).toHaveText("At V, 13:47:00");
  await expect(readout(page, "durations").first()).toHaveText("≤ 5 ms 0.60/s");
  expect(await violations(page)).toEqual([]);
});

/** A heatmap that draws nothing: no canvas, and its words. */
async function saysOnly(page: Page, id: string, words: string) {
  await expect(panel(page, id)).toHaveAttribute("data-drawn", "yes");
  await expect(panel(page, id).locator(".heat-said")).toHaveText(words);
  await expect(panel(page, id).locator("canvas")).toHaveCount(0);
  await expect(panel(page, id).locator(".heat-readout")).toHaveCount(0);
  await expect(panel(page, id)).toHaveAttribute("data-values", "0");
  await expect(panel(page, id)).toHaveAttribute("data-said", JSON.stringify([words]));
}

test("an answer that leaves something out draws nothing, and says why: several groups, a refused stream, a cut answer", async ({ page, context }) => {
  const grid = (i: number) => ({ x: (i % 2) * 12, y: Math.floor(i / 2) * 6, w: 12, h: 6 });
  const doc = [
    heatmap("groups", grid(0), { ...DURATIONS, name: "by_route", by: ["label.route"] }),
    heatmap("refused", grid(1), { ...DURATIONS, name: "refused" }),
    heatmap("topk", grid(2), { ...DURATIONS, name: "topk", topk: 3 }),
    heatmap("truncated", grid(3), { ...DURATIONS, name: "truncated" }),
    heatmap("failed", grid(4), { ...DURATIONS, name: "failed" }),
  ];
  const three = (labels: Record<string, string> = {}) => [bucket("0.1", flat(1), labels), bucket("1", flat(2), labels), bucket("+Inf", flat(0.5), labels)];
  const { api } = landing(
    doc,
    series((url) => {
      switch (url.searchParams.get("name")) {
        case "by_route":
          return seriesAnswer(url, [...three({ "label.route": "/a" }), ...three({ "label.route": "/b" }), ...three({ "label.route": "/c" })]);
        case "refused":
          return seriesAnswer(url, three(), { refused: [{ why: "the histogram has 80 buckets with +Inf, and a heatmap reads at most 64 buckets" }] });
        case "topk":
          return seriesAnswer(url, three());
        case "truncated":
          return { ...seriesAnswer(url, three()), truncated: true };
        case "failed":
          return new Status(503, "too many questions at once");
        default:
          return undefined;
      }
    }),
  );
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt());
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(5);
  await saysOnly(page, "groups", "This answer has 3 groups: a heatmap draws one. Pick one with where, or ask without by.");
  await saysOnly(page, "refused", "A stream of this answer was refused: the histogram has 80 buckets with +Inf, and a heatmap reads at most 64 buckets. A heatmap without it would draw its other buckets too low, so nothing is drawn.");
  await saysOnly(page, "topk", "This answer keeps the 3 busiest buckets at each step (topk): a heatmap of part of it would draw the others too low, so nothing is drawn.");
  await saysOnly(page, "truncated", "The answer was cut short: a heatmap of part of it would draw its buckets too low, so nothing is drawn.");
  // A refusal of the whole question, in the server's words.
  await expect(panel(page, "failed").locator(".heat-said")).toContainText("The server");
  await expect(panel(page, "failed").locator("canvas")).toHaveCount(0);
  expect(await violations(page)).toEqual([]);
});

test("two senders' streams of the same labels are two groups; an empty answer has no observations, and buckets with no rate or past retention say so", async ({ page, context }) => {
  const doc = [
    heatmap("senders", { x: 0, y: 0, w: 12, h: 6 }, { ...DURATIONS, name: "senders", agg: "none" }),
    heatmap("empty", { x: 12, y: 0, w: 12, h: 6 }, { ...DURATIONS, name: "empty" }),
    heatmap("nothing", { x: 0, y: 6, w: 12, h: 6 }, { ...DURATIONS, name: "nothing" }),
    heatmap("gone", { x: 12, y: 6, w: 12, h: 6 }, { ...DURATIONS, name: "gone" }),
    heatmap("gone-empty", { x: 0, y: 12, w: 12, h: 6 }, { ...DURATIONS, name: "gone_empty" }),
  ];
  const { api } = landing(
    doc,
    series((url) => {
      const name = url.searchParams.get("name");
      if (name === "senders") return seriesAnswer(url, [bucket("1", flat(1)), bucket("+Inf", flat(1)), bucket("1", flat(2)), bucket("+Inf", flat(2))]);
      if (name === "empty") return seriesAnswer(url, []);
      // One cumulative sample of each bucket, however many observations it holds: no rate yet.
      if (name === "nothing") return seriesAnswer(url, [bucket("1", () => null), bucket("+Inf", () => null)]);
      // Rates the server sent, every one before what it keeps.
      if (name === "gone") return seriesAnswer(url, [bucket("1", flat(1)), bucket("+Inf", flat(2))], { availableFrom: T + MINUTE });
      if (name === "gone_empty") return seriesAnswer(url, [], { availableFrom: T + MINUTE });
      return undefined;
    }),
  );
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 1200 });
  await open(page, heldAt());
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(5);
  await saysOnly(page, "senders", "This answer has 2 groups: a heatmap draws one. Pick one with where, or ask without by.");
  await saysOnly(page, "empty", "No observations in this range.");
  await saysOnly(page, "nothing", "The answer has 2 buckets and no rate at any step: a rate needs two samples of a bucket in its window, and this range holds fewer. That is not a count of no observations.");
  await saysOnly(page, "gone", "Rows begin at 14:33:00: earlier ones are past retention. No cell of this range is held.");
  await saysOnly(page, "gone-empty", "Rows begin at 14:33:00: earlier ones are past retention. No bucket of this range is held.");
  expect(await violations(page)).toEqual([]);
});

test("a query whose fn is not bucket_rate is not asked, and the check's words are said", async ({ page, context }) => {
  const WHY = "a heatmap reads fn=bucket_rate: one series a bucket, of each bucket's observations a second";
  const { world, api } = landing([heatmap("rate", { x: 0, y: 0, w: 12, h: 6 }, { ...DURATIONS, fn: "rate" })], series((url) => seriesAnswer(url, [bucket("+Inf", flat(1))])));
  world.check = (text) => (text.includes('"rate"') ? [{ at: "/panels/0/queries/0/fn", why: WHY }] : []);
  await serve(context, api);
  await open(page, heldAt());
  await saysOnly(page, "rate", WHY);
  expect(world.of("/v1/app/series")).toHaveLength(0);
  expect(await violations(page)).toEqual([]);
});

test("a heatmap whose check passed but whose fn is not bucket_rate draws nothing", async ({ page, context }) => {
  // The check is the server's: this page does not draw what the check should have stopped.
  const { api } = landing([heatmap("rate", { x: 0, y: 0, w: 12, h: 6 }, { ...DURATIONS, fn: "rate" })], series((url) => seriesAnswer(url, [{ value: flat(1) }])));
  await serve(context, api);
  await open(page, heldAt());
  await saysOnly(page, "rate", "a heatmap reads fn=bucket_rate: one series a bucket, of each bucket's observations a second");
});

test("rows past retention are not drawn, and said", async ({ page, context }) => {
  const held = F + 10n * MINUTE;
  const { api } = landing([heatmap("gone", { x: 0, y: 0, w: 24, h: 6 })], series((url) => seriesAnswer(url, [bucket("0.1", flat(1)), bucket("+Inf", flat(2))], { availableFrom: held })));
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt());
  await expect(panel(page, "gone")).toHaveAttribute("data-drawn", "yes");
  // Forty steps of two buckets before the rows begin.
  await expect(chart(page, "gone").locator(".notes li")).toHaveText(["rows begin at 13:42:00: earlier ones are past retention", "80 cells have no value"]);
  const plot = await plotOf(page, "gone");
  expect(await pixel(plot.canvases, plot.cell(10, 0).x, plot.cell(10, 0).y)).toBe("#00000000");
  expect(near(await pixel(plot.canvases, plot.cell(100, 1).x, plot.cell(100, 1).y), HEAT_RAMP[HEAT_RAMP.length - 1])).toBeLessThanOrEqual(3);
});

/** The chart's height, the room its body has for it, and what is left under the lowest thing drawn. */
function roomOf(page: Page, id: string) {
  return page.evaluate((id) => {
    const frame = document.querySelector(`[data-panel="${id}"]`)!;
    const body = frame.querySelector(".panel-body") as HTMLElement;
    const figure = frame.querySelector("figure.heatmap") as HTMLElement;
    const plot = frame.querySelector(".heat-plot") as HTMLElement;
    const outer = (e: Element) => {
      const s = getComputedStyle(e);
      return e.getBoundingClientRect().height + parseFloat(s.marginTop) + parseFloat(s.marginBottom);
    };
    const s = getComputedStyle(body);
    const inner = body.getBoundingClientRect().height - parseFloat(s.paddingTop) - parseFloat(s.paddingBottom);
    const gap = parseFloat(getComputedStyle(figure).rowGap) || 0;
    const others = [...figure.children].filter((c) => c !== plot && c.getBoundingClientRect().height > 0);
    const beside = others.reduce((sum, c) => sum + outer(c), 0) + gap * others.length;
    const lowest = Math.max(...[...body.querySelectorAll("*")].filter((e) => e.getBoundingClientRect().height > 0).map((e) => e.getBoundingClientRect().bottom));
    return { plot: plot.getBoundingClientRect().height, room: inner - beside, under: body.getBoundingClientRect().bottom - parseFloat(s.paddingBottom) - lowest, readout: frame.querySelector(".heat-readout")!.getBoundingClientRect().height };
  }, id);
}

test("the chart and its readout fill the panel's body, at heights 4 and 8", async ({ page, context }) => {
  const les = ["0.005", "0.01", "0.025", "0.05", "0.1", "0.25", "0.5", "1", "2.5", "+Inf"];
  const doc = [heatmap("short", { x: 0, y: 0, w: 12, h: 4 }), heatmap("tall", { x: 12, y: 0, w: 12, h: 8 }), heatmap("wide", { x: 0, y: 8, w: 24, h: 4 })];
  const { api } = landing(doc, series((url) => seriesAnswer(url, les.map((le, j) => bucket(le, (i) => (i === 7 && j === 2 ? null : ((i + j * 9) % 30) / 10))))));
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt());
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(3);
  await page.waitForTimeout(300);
  const rooms = { short: await roomOf(page, "short"), tall: await roomOf(page, "tall"), wide: await roomOf(page, "wide") };
  for (const [id, r] of Object.entries(rooms)) {
    expect(Math.abs(r.plot - r.room), `${id}: its chart is ${r.plot} px of ${r.room}`).toBeLessThanOrEqual(2);
    expect(r.under, `${id}: nothing is drawn in the body's last ${r.under} px`).toBeLessThanOrEqual(2);
    expect(r.plot, `${id}: the chart is a chart`).toBeGreaterThanOrEqual(40);
  }
  // Four rows more of panel are four rows more of chart: the readout keeps its size.
  expect(Math.abs(rooms.tall.plot - rooms.short.plot - 4 * 42), `grew ${rooms.tall.plot - rooms.short.plot}`).toBeLessThanOrEqual(2);
  expect(Math.abs(rooms.tall.readout - rooms.short.readout)).toBeLessThanOrEqual(1);
  // The canvas is the chart's box, so its pixels are the page's.
  for (const id of ["short", "tall"]) {
    const [box, canvas] = [(await panel(page, id).locator(".heat-plot").boundingBox())!, (await panel(page, id).locator("canvas").first().boundingBox())!];
    expect(Math.abs(box.height - canvas.height)).toBeLessThanOrEqual(1);
    expect(Math.abs(box.width - canvas.width)).toBeLessThanOrEqual(1);
  }
  expect(await violations(page)).toEqual([]);
});
