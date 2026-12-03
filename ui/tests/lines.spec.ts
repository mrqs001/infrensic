import { expect, test, type Locator, type Page } from "@playwright/test";
import { boards, dashboard, held, hostAnswer, seriesAnswer, statsAnswer, workloadAnswer, type Drawn, type Group } from "./boards";
import { rgb } from "./colour";
import { pixel, runs } from "./drawn";
import { MINUTE, SECOND, Status, open, serve, violations, type Answerer } from "./mock";

// Lines and bars. Each line has its colour, its dash, and its value at V in the legend, read by
// its answer's own shape; past five lines the rest are listed; a line keeps its slot while it is
// there. A click sets V, a drag sets the range, and the keys read a chart step by step. Bars are
// ranked as the server ranked them, and wear a state only over a threshold.
test.use({ timezoneId: "UTC" });

const SERIES = ["#3b9eff", "#a3e635", "#e879f9", "#22d3ee", "#fb923c"];
const DASHES = [null, "8 4", "1 4", "10 3 2 3", "4 3"];
const FINE = "#3ee0c4";
const SLOW = "#ffb84d";
const FAILING = "#ff5c8a";
const INK = "#e9eef5";
const VIOLET = "#a78bfa";
/** V's line, on every chart. */
const V_LINE = "#8b97a6";
const PANEL = "#10151d";
/** How far apart two colours are, channel by channel. */
const near = (a: string, b: string) => Math.hypot(...[1, 3, 5].map((i) => parseInt(a.slice(i, i + 2), 16) - parseInt(b.slice(i, i + 2), 16)));

/** 14:02:00 UTC, past 2^53, in the middle of the range: steps 15 s apart, V's the 121st. */
const V = 1_800_000_000_000_000_000n + 21_720n * SECOND;
const F = V - 30n * MINUTE;
const T = V + 30n * MINUTE;
const at = (i: number) => F + BigInt(i) * 15n * SECOND;
const heldAt = (more: { from?: bigint; to?: bigint; v?: bigint } = {}) => `?view=board&project=standin&dash=overview&dv=1&pv=2&from=${more.from ?? F}&to=${more.to ?? T}&v=${more.v ?? V}&k=7`;

const panel = (page: Page, id: string) => page.locator(`[data-panel="${id}"]`);
const chart = (page: Page, id: string) => panel(page, id).locator("figure.chart");
const legend = (page: Page, id: string) => chart(page, id).locator(".legend li[data-line]");

type Grid = { x: number; y: number; w: number; h: number };
const lines = (id: string, grid: Grid, queries: unknown[], options: Record<string, unknown> = { unit: "req/s" }) => ({ id, type: "timeseries", title: id, grid, options, queries });
const bars = (id: string, grid: Grid, queries: unknown[], options: Record<string, unknown> = {}) => ({ id, type: "bars", title: id, grid, options, queries });
const byStatus = (id: string, name = "requests_total") => ({ id, kind: "app-series", name, fn: "rate", by: ["label.status_code"] });

/** A world whose stand-in landing is the dashboard given, its app series answered by metric name. */
function landing(doc: string, also: Answerer) {
  return boards({ dashboards: { standin: { overview: [doc] } } }, also);
}
const byName =
  (answers: Record<string, (url: URL) => unknown>): Answerer =>
  (url) =>
    url.pathname === "/v1/app/series" ? answers[url.searchParams.get("name") ?? ""]?.(url) : undefined;
const status = (code: string, value: Drawn["value"]): Drawn => ({ labels: { "label.status_code": code }, value });
const flat = (v: number) => () => v;

/** A chart's plot, as its figure says it: its edges on its canvas, and its axis's ends. */
async function plotOf(page: Page, id: string) {
  const figure = chart(page, id);
  const [left, top, right, bottom] = (await figure.getAttribute("data-plot"))!.split(",").map(Number);
  const [max, min] = [Number(await figure.getAttribute("data-y-max")), Number(await figure.getAttribute("data-y-min"))];
  const canvas = figure.locator("canvas").first();
  return { left, top, right, bottom, max, min, canvas, y: (v: number) => bottom - ((v - min) / (max - min)) * (bottom - top), x: (t: bigint, from = F, to = T) => left + (Number(t - from) / Number(to - from)) * (right - left) };
}

/** The row nearest a value's height where a colour is most along the plot: the row its line covers whole. */
async function lineRow(plot: Awaited<ReturnType<typeof plotOf>>, value: number, colour: string) {
  let best = { row: -1, count: -1, runs: [] as { colour: string; length: number }[] };
  for (let row = Math.round(plot.y(value)) - 2; row <= Math.round(plot.y(value)) + 2; row++) {
    const r = await runs(plot.canvas, row, plot.left + 2, plot.right - 2);
    const count = r.filter((x) => x.colour === colour).reduce((n, x) => n + x.length, 0);
    if (count > best.count) best = { row, count, runs: r };
  }
  return best;
}

test("every line has its colour, its dash and its value at V", async ({ page, context }) => {
  const doc = dashboard("standin", "Lines", [lines("status", { x: 0, y: 0, w: 12, h: 6 }, [byStatus("q")])]);
  // Given out of order, and 503 with no value for nine steps around V's.
  const { api } = landing(doc, byName({ requests_total: (url) => seriesAnswer(url, [status("500", flat(0.4)), status("503", (i) => (i >= 116 && i <= 124 ? null : 0.2)), status("404", flat(0.6))]) }));
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt());
  await expect(panel(page, "status")).toHaveAttribute("data-drawn", "yes");
  // In the order of their labels, each with its value at V.
  await expect(legend(page, "status")).toHaveText(["404 0.60/s", "500 0.40/s", "503 no value"]);
  for (let i = 0; i < 3; i++) {
    const swatch = legend(page, "status").nth(i).locator("svg.swatch line");
    await expect(swatch).toHaveAttribute("stroke", SERIES[i]);
    if (DASHES[i] === null) await expect(swatch).not.toHaveAttribute("stroke-dasharray", /./);
    else await expect(swatch).toHaveAttribute("stroke-dasharray", DASHES[i]!);
  }
  const plot = await plotOf(page, "status");
  // 404, solid: one unbroken run along its row.
  const solid = await lineRow(plot, 0.6, SERIES[0]);
  expect(solid.runs.map((r) => `${r.colour}×${r.length}`)).toEqual([`${SERIES[0]}×${plot.right - plot.left - 4}`]);
  // 500, dashed: runs of 8 px with 4 px between.
  const dashed = await lineRow(plot, 0.4, SERIES[1]);
  const on = dashed.runs.slice(1, -1).filter((r) => r.colour === SERIES[1]);
  const off = dashed.runs.slice(1, -1).filter((r) => r.colour !== SERIES[1]);
  expect(on.length).toBeGreaterThan(20);
  for (const r of on) expect(r.length, dashed.runs.map((x) => `${x.colour}×${x.length}`).join(" ")).toBe(8);
  // Between two dashes, the pixels are not the line's: what is under it, in one run or more.
  let gap = 0;
  const gaps: number[] = [];
  for (const r of dashed.runs.slice(1, -1)) {
    if (r.colour === SERIES[1]) {
      if (gap > 0) gaps.push(gap);
      gap = 0;
    } else gap += r.length;
  }
  expect(off.length).toBeGreaterThan(0);
  expect(new Set(gaps)).toEqual(new Set([4]));
  // 503, dotted, stops at a gap around V. A dot that falls between two pixels shares them: a
  // pixel is the line's when it is nearer the line's colour than the panel's or V's.
  const dotted = await lineRow(plot, 0.2, SERIES[2]);
  const inked: boolean[] = [];
  for (const r of dotted.runs) for (let i = 0; i < r.length; i++) inked.push(near(r.colour, SERIES[2]) <= Math.min(near(r.colour, PANEL), near(r.colour, V_LINE)));
  const spaces: { from: number; length: number }[] = [];
  let since: number | null = null;
  inked.forEach((ink, i) => {
    const x = plot.left + 2 + i;
    if (!ink) return;
    if (since !== null && x - since > 0) spaces.push({ from: since, length: x - since });
    since = x + 1;
  });
  const vx = plot.x(V);
  const around = spaces.filter((s) => s.from <= vx && s.from + s.length >= vx);
  expect(around, JSON.stringify(spaces)).toHaveLength(1);
  // Ten steps of the plot, some 14 px at this width: far more than the dots' 5 px apart, whatever
  // pixel the dots fall on.
  expect(around[0].length).toBeGreaterThanOrEqual(12);
  for (const s of spaces.filter((s) => s !== around[0])) expect(s.length).toBeLessThanOrEqual(5);
  expect(await violations(page)).toEqual([]);
});

test("two charts keep their own scales", async ({ page, context }) => {
  const doc = dashboard("standin", "Scales", [lines("answered", { x: 0, y: 0, w: 8, h: 5 }, [{ id: "a", kind: "app-series", name: "answered_total", fn: "rate" }]), lines("errors", { x: 8, y: 0, w: 6, h: 5 }, [byStatus("e", "errors_total")])]);
  const { api } = landing(doc, byName({ answered_total: (url) => seriesAnswer(url, [{ value: flat(6) }]), errors_total: (url) => seriesAnswer(url, [status("404", flat(0.6)), status("500", flat(0.3))]) }));
  await serve(context, api);
  await open(page, heldAt());
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(2);
  expect(Number(await chart(page, "answered").getAttribute("data-y-max"))).toBeGreaterThanOrEqual(6);
  expect(Number(await chart(page, "errors").getAttribute("data-y-max"))).toBeLessThanOrEqual(1);
  expect(await violations(page)).toEqual([]);
});

test("lines that mean a state wear it", async ({ page, context }) => {
  const doc = dashboard("standin", "State", [
    lines(
      "answered",
      { x: 0, y: 0, w: 12, h: 6 },
      [
        { id: "answered", kind: "app-series", name: "requests_total", fn: "rate", where: ["label.status_code!~5.."] },
        { id: "failed", kind: "app-series", name: "requests_total", fn: "rate", where: ["label.status_code=~5.."] },
      ],
      {
        unit: "req/s",
        series: [
          { query: "answered", label: "answered, 2xx to 4xx", state: "fine" },
          { query: "failed", label: "failed, 5xx", state: "failing" },
        ],
      },
    ),
  ]);
  const { api } = landing(doc, byName({ requests_total: (url) => seriesAnswer(url, [{ value: flat(url.searchParams.getAll("where").some((w) => w.includes("=~5")) ? 1.02 : 5.77) }]) }));
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt());
  await expect(panel(page, "answered")).toHaveAttribute("data-drawn", "yes");
  await expect(legend(page, "answered").locator(".name")).toHaveText(["answered, 2xx to 4xx", "failed, 5xx"]);
  await expect(legend(page, "answered").nth(0).locator(".state-icon")).toHaveAttribute("data-state", "fine");
  await expect(legend(page, "answered").nth(1).locator(".state-icon")).toHaveAttribute("data-state", "failing");
  // The state is in the words a screen reader reads, not in the icon alone, which it does not.
  await expect(legend(page, "answered")).toHaveText(["answered, 2xx to 4xx, fine 5.77/s", "failed, 5xx, failing 1.02/s"]);
  await expect(legend(page, "answered").nth(1)).toMatchAriaSnapshot(`- listitem: failed, 5xx , failing 1.02/s`);
  const plot = await plotOf(page, "answered");
  for (const [value, colour] of [
    [5.77, FINE],
    [1.02, FAILING],
  ] as const) {
    const row = await lineRow(plot, value, colour);
    expect(row.count, `${colour} along its row`).toBeGreaterThan((plot.right - plot.left) * 0.9);
  }
  expect(await violations(page)).toEqual([]);
});

test("lines are named by their query when a panel has two", async ({ page, context }) => {
  const doc = dashboard("standin", "Errors", [
    lines("failures", { x: 0, y: 0, w: 12, h: 6 }, [{ ...byStatus("client"), where: ["label.status_code=~4.."] }, { ...byStatus("server"), where: ["label.status_code=~5.."] }], {
      unit: "req/s",
      series: [
        { query: "client", label: "client error" },
        { query: "server", label: "server error" },
      ],
    }),
  ]);
  const { api } = landing(doc, byName({ requests_total: (url) => seriesAnswer(url, url.searchParams.getAll("where").some((w) => w.includes("=~4")) ? [status("404", flat(0.6))] : [status("500", flat(0.4)), status("503", flat(0.2))]) }));
  await serve(context, api);
  await open(page, heldAt());
  await expect(panel(page, "failures")).toHaveAttribute("data-drawn", "yes");
  // What tells the lines apart comes first: a name cut at its end still says which line it is.
  await expect(legend(page, "failures").locator(".name")).toHaveText(["404, client error", "500, server error", "503, server error"]);
  expect(await violations(page)).toEqual([]);
});

test("a legend beside the chart leaves the plot 60% of the panel and every name whole, and goes under the plot in a narrow panel", async ({ page, context }) => {
  const queries = [
    { ...byStatus("client"), where: ["label.status_code=~4.."] },
    { ...byStatus("server"), where: ["label.status_code=~5.."] },
  ];
  const options = { unit: "req/s", series: [{ query: "client", label: "client error, as the browser was told" }, { query: "server", label: "server error, as the backend logged it" }] };
  // About 690 px wide, and about 340.
  const doc = dashboard("standin", "Errors", [lines("wide", { x: 0, y: 0, w: 12, h: 6 }, queries, options), lines("narrow", { x: 12, y: 0, w: 6, h: 6 }, queries, options)]);
  const { api } = landing(doc, byName({ requests_total: (url) => seriesAnswer(url, url.searchParams.getAll("where").some((w) => w.includes("=~4")) ? [status("404", flat(0.6))] : [status("500", flat(0.4)), status("503", flat(0.2))]) }));
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt());
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(2);
  const names = ["404, client error, as the browser was told", "500, server error, as the backend logged it", "503, server error, as the backend logged it"];
  for (const id of ["wide", "narrow"]) {
    await expect(legend(page, id).locator(".name")).toHaveText(names);
    // Every name is shown whole: wrapped, never cut.
    const cut = await legend(page, id)
      .locator(".name")
      .evaluateAll((els) => els.filter((e) => e.scrollWidth > e.clientWidth + 1 || e.scrollHeight > e.clientHeight + 1).map((e) => e.textContent));
    expect(cut, `names cut in ${id}`).toEqual([]);
  }
  const box = async (id: string, selector: string) => (await panel(page, id).locator(selector).boundingBox())!;
  // Wide: the legend beside the plot, and the plot at least 60% of the panel's width.
  const [wide, widePlot, wideSide] = [await box("wide", ".panel-body"), await box("wide", ".chart-plot"), await box("wide", ".chart-side")];
  expect(widePlot.width / wide.width, "the plot's share of a wide panel").toBeGreaterThanOrEqual(0.6);
  expect(wideSide.x).toBeGreaterThanOrEqual(widePlot.x + widePlot.width);
  // Narrow: the legend under the plot, and the plot the panel's width.
  const [narrow, narrowPlot, narrowSide] = [await box("narrow", ".panel-body"), await box("narrow", ".chart-plot"), await box("narrow", ".chart-side")];
  expect(narrow.width).toBeLessThan(420);
  expect(narrowSide.y, "the legend under the plot").toBeGreaterThanOrEqual(narrowPlot.y + narrowPlot.height);
  expect(narrowPlot.width / narrow.width, "the plot's share of a narrow panel").toBeGreaterThanOrEqual(0.95);
  expect(narrowPlot.height, "the plot's height in a narrow panel").toBeGreaterThanOrEqual(60);
  expect(await violations(page)).toEqual([]);
});

test("log stats, a workload and a host are each read by their own shape", async ({ page, context }) => {
  const P95 = "quantile:attr.duration_ms:0.95";
  const doc = dashboard("standin", "Shapes", [
    lines("logs", { x: 0, y: 0, w: 8, h: 5 }, [{ id: "q", kind: "log-stats", agg: ["count", P95] }], { unit: "ms", series: [{ query: "q", field: P95, label: "p95" }] }),
    lines("cpu", { x: 8, y: 0, w: 8, h: 5 }, [{ id: "w", kind: "workload-metrics", workload: { authority: "cluster:lab", kind: "K8s", namespace: "shop", name: "backend" } }], { unit: "cores", min: 0, max: 2, series: [{ query: "w", field: "cpu_cores", label: "backend" }] }),
    lines("host", { x: 16, y: 0, w: 8, h: 5 }, [{ id: "h", kind: "host-metrics", host: "0123456789abcdef0123456789abcdef" }], { unit: "cores", series: [{ query: "h", field: "cpu_busy_cores", label: "busy" }] }),
  ]);
  const { api } = landing(doc, (url) => {
    if (url.pathname === "/v1/app/logs/stats") return statsAnswer(url, [{ values: { count: 100, [P95]: 250 } }]);
    // Two contributors; the second has no value in bucket 100.
    if (url.pathname === "/v1/metrics") return workloadAnswer(url, { cpu_cores: (i, c) => (c === 1 && i === 100 ? null : 0.5) }, ["0000000000000000000000000000a1fa", "0000000000000000000000000000be7a"]);
    if (url.pathname === "/v1/metrics/host") return hostAnswer(url, { cpu_busy_cores: () => 1.25 });
    return undefined;
  });
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt());
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(3);
  // The aggregate its series entry names, not the count.
  await expect(legend(page, "logs")).toHaveText(["p95 250 ms"]);
  // The workload's two contributors added, with a gap where one had no value, and said.
  await expect(legend(page, "cpu")).toHaveText(["backend 1.00 cores"]);
  await expect(chart(page, "cpu").locator(".notes")).toContainText("1 of 2 contributors had no value");
  await expect(chart(page, "cpu")).toHaveAttribute("data-y-max", "2");
  await expect(chart(page, "cpu")).toHaveAttribute("data-y-min", "0");
  await expect(legend(page, "host")).toHaveText(["busy 1.25 cores"]);
  const plot = await plotOf(page, "cpu");
  const row = await lineRow(plot, 1, SERIES[0]);
  const coloured = row.runs.filter((r) => r.colour === SERIES[0]);
  expect(coloured.length, "the line breaks where a contributor had no value").toBe(2);
  expect(await violations(page)).toEqual([]);
});

test("a resource chart reads V in the server's buckets, and at the range's end, as its stat does", async ({ page, context }) => {
  const host = { id: "h", kind: "host-metrics", host: "0123456789abcdef0123456789abcdef" };
  const doc = dashboard("standin", "Host", [
    lines("host", { x: 0, y: 0, w: 12, h: 5 }, [host], { unit: "cores", series: [{ query: "h", field: "cpu_busy_cores", label: "busy" }] }),
    { id: "now", type: "stat", title: "now", grid: { x: 12, y: 0, w: 6, h: 4 }, options: { figure: { value: { query: "h", field: "cpu_busy_cores" }, unit: "cores" } }, queries: [host] },
  ]);
  // Read every second: the hour is the server's 360 buckets of 10 s.
  const { api } = landing(doc, (url) => (url.pathname === "/v1/metrics/host" ? hostAnswer(url, { cpu_busy_cores: (i) => 1 + i / 100 }) : undefined));
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  // Five seconds into the bucket at V, the 181st; then at the range's end, in the last.
  for (const [v, want] of [
    [V + 5n * SECOND, "busy 2.80 cores"],
    [T, "busy 4.59 cores"],
  ] as const) {
    await open(page, heldAt({ v }));
    await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(2);
    await expect(legend(page, "host")).toHaveText([want]);
    await expect(panel(page, "now").locator("[data-figure='now/figure']")).toHaveText(want.replace("busy ", ""));
  }
  expect(await violations(page)).toEqual([]);
});

test("every series entry of a query is drawn, and two streams of the same labels are two lines", async ({ page, context }) => {
  const doc = dashboard("standin", "Entries", [
    lines("host", { x: 0, y: 0, w: 12, h: 5 }, [{ id: "h", kind: "host-metrics", host: "0123456789abcdef0123456789abcdef" }], { unit: "cores", series: [{ query: "h", field: "cpu_busy_cores", label: "busy" }, { query: "h", field: "cpus" }] }),
    lines("senders", { x: 12, y: 0, w: 12, h: 5 }, [{ id: "q", kind: "app-series", name: "requests_total", fn: "rate", agg: "none" }]),
  ]);
  const { api } = landing(doc, (url) => {
    if (url.pathname === "/v1/metrics/host") return hostAnswer(url, { cpu_busy_cores: () => 1.25, cpus: () => 4 });
    // Two senders' streams with the same labels: the server keeps them apart.
    return byName({ requests_total: (u) => seriesAnswer(u, [{ labels: { "label.route": "/a" }, value: flat(1) }, { labels: { "label.route": "/a" }, value: flat(2) }]) })(url);
  });
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt());
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(2);
  await expect(legend(page, "host")).toHaveText(["busy 1.25 cores", "cpus 4.00 cores"]);
  await expect(legend(page, "senders")).toHaveText(["/a, stream 1 1.00/s", "/a, stream 2 2.00/s"]);
  const keys = await legend(page, "senders").evaluateAll((els) => els.map((e) => e.getAttribute("data-line")));
  expect(new Set(keys).size).toBe(2);
  const strokes = await legend(page, "senders").locator("svg.swatch line").evaluateAll((els) => els.map((e) => `${e.getAttribute("stroke")} ${e.getAttribute("stroke-dasharray")}`));
  expect(new Set(strokes).size).toBe(2);
  expect(await violations(page)).toEqual([]);
});

test("a slot follows its series, and is given back", async ({ page, context }) => {
  const doc = dashboard("standin", "Slots", [lines("status", { x: 0, y: 0, w: 12, h: 6 }, [byStatus("q")])]);
  let refresh = 0;
  const sets: string[][] = [["404", "500", "503"], ["500", "503"], ...Array.from({ length: 10 }, (_, n) => Array.from({ length: 5 }, (_, j) => `r${n}-${j}`))];
  const { world, api } = landing(doc, byName({ requests_total: (url) => seriesAnswer(url, sets[Math.min(refresh, sets.length - 1)].map((code, j) => status(code, flat(1 + j / 10)))) }));
  await serve(context, api);
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await page.clock.pauseAt(new Date("2027-01-15T09:00:01Z"));
  await open(page, "?view=board&project=standin");
  await expect(legend(page, "status")).toHaveCount(3);
  const swatch = (i: number) => legend(page, "status").nth(i).locator("svg.swatch line");
  await expect(swatch(1)).toHaveAttribute("stroke", SERIES[1]);
  // 404 is gone: 500 and 503 keep their colours and dashes.
  refresh = 1;
  world.end += 1n;
  await page.clock.runFor(30_000);
  await expect(legend(page, "status").locator(".name")).toHaveText(["500", "503"]);
  await expect(swatch(0)).toHaveAttribute("stroke", SERIES[1]);
  await expect(swatch(0)).toHaveAttribute("stroke-dasharray", DASHES[1]!);
  await expect(swatch(1)).toHaveAttribute("stroke", SERIES[2]);
  // Ten refreshes of five new series each: never a colour outside the five slots, never two lines in one.
  for (let n = 0; n < 10; n++) {
    refresh = 2 + n;
    world.end += 1n;
    await page.clock.runFor(30_000);
    await expect(legend(page, "status").locator(".name").first()).toHaveText(`r${n}-0`);
    const strokes = await legend(page, "status").locator("svg.swatch line").evaluateAll((els) => els.map((e) => e.getAttribute("stroke")));
    expect(strokes).toHaveLength(5);
    expect(new Set(strokes)).toEqual(new Set(SERIES));
  }
  expect(await violations(page)).toEqual([]);
});

test("past five lines, others sum the remaining rates and route names stay whole in the table", async ({ page, context }) => {
  const route = (j: number) => `/r${j}/${"a-very-long-route-name-".repeat(9)}`.slice(0, 200);
  const doc = dashboard("standin", "Routes", [
    lines("forty", { x: 0, y: 0, w: 12, h: 6 }, [{ id: "q", kind: "app-series", name: "forty_total", fn: "rate", by: ["label.route"] }]),
    lines("ninety", { x: 12, y: 0, w: 12, h: 6 }, [{ id: "q", kind: "app-series", name: "ninety_total", fn: "rate", by: ["label.route"] }]),
  ]);
  const routes = (n: number) => (url: URL) => seriesAnswer(url, Array.from({ length: n }, (_, j) => ({ labels: { "label.route": route(j) }, value: flat(j + 1) })));
  const { api } = landing(doc, byName({ forty_total: routes(40), ninety_total: routes(90) }));
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt());
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(2);
  const height = 6 * 30 + 5 * 12;
  const names = legend(page, "forty").locator(".name");
  await expect(names).toHaveCount(6);
  for (const [i,j] of [35,36,37,38,39].entries()) {
    await expect(names.nth(i)).toHaveAttribute("title", route(j));
    expect((await names.nth(i).innerText()).length).toBeLessThan(32);
  }
  await expect(legend(page,"forty").last()).toContainText("Others");
  await expect(legend(page,"forty").last().locator(".value")).toHaveText("630.0/s");
  await chart(page,"forty").getByRole("button",{name:"Table"}).click();
  await expect(chart(page,"forty").getByRole("columnheader",{name:route(0),exact:true})).toBeVisible();
  for (const id of ["forty", "ninety"]) expect((await panel(page, id).boundingBox())!.height).toBeCloseTo(height, 0);
  expect(await violations(page)).toEqual([]);
});

test("a click sets V to the step's own time, a drag sets the range, and the keys move V", async ({ page, context }) => {
  const X = 1_800_000_000_123_456_789n;
  const [from, to] = [X - 30n * MINUTE, X + 30n * MINUTE];
  const doc = dashboard("standin", "Click", [lines("a", { x: 0, y: 0, w: 12, h: 6 }, [byStatus("q")]), lines("b", { x: 12, y: 0, w: 12, h: 6 }, [byStatus("q", "other_total")])]);
  const { api } = landing(doc, (url) => (url.pathname === "/v1/app/series" ? seriesAnswer(url, [status("200", flat(2)), status("500", flat(1))]) : undefined));
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt({ from, to, v: to }));
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(2);
  const address = () => new URL(page.url()).searchParams;
  let plot = await plotOf(page, "a");
  const box = (await plot.canvas.boundingBox())!;
  // A click above the step at X, the middle of the range: V is that step's own time, to the nanosecond.
  await page.mouse.click(box.x + plot.x(X, from, to), box.y + plot.top + 10);
  await expect.poll(() => address().get("v")).toBe(String(X));
  expect(address().get("dash")).toBe("overview");
  expect(address().get("dv")).toBe("1");
  expect(address().get("pv")).toBe("2");
  expect(address().get("from")).toBe(String(from));
  // A drag across a quarter to three quarters sets the range to the steps there.
  plot = await plotOf(page, "a");
  const quarter = (f: number) => box.x + plot.left + f * (plot.right - plot.left);
  await page.mouse.move(quarter(0.25), box.y + plot.top + 20);
  await page.mouse.down();
  for (let i = 1; i <= 10; i++) await page.mouse.move(quarter(0.25 + (0.5 * i) / 10), box.y + plot.top + 20);
  await page.mouse.up();
  await expect.poll(() => address().get("from")).not.toBe(String(from));
  const [chosenFrom, chosenTo] = [BigInt(address().get("from")!), BigInt(address().get("to")!)];
  const near = (t: bigint, want: bigint) => (t > want ? t - want : want - t) <= 15n * SECOND;
  expect(near(chosenFrom, from + 15n * MINUTE), `${chosenFrom}`).toBe(true);
  expect(near(chosenTo, from + 45n * MINUTE), `${chosenTo}`).toBe(true);
  // Each end is a step's own time.
  expect((chosenFrom - from) % (15n * SECOND)).toBe(0n);
  // z returns.
  await page.keyboard.press("z");
  await expect.poll(() => address().get("from")).toBe(String(from));
  expect(address().get("v")).toBe(String(X));
  // ] moves V one step.
  await page.keyboard.press("]");
  await expect.poll(() => address().get("v")).toBe(String(X + 15n * SECOND));
  // V's line is at V's place on every chart.
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(2);
  for (const id of ["a", "b"]) {
    const p = await plotOf(page, id);
    const vx = Math.round(p.x(X + 15n * SECOND, from, to));
    const seen = await Promise.all([vx - 1, vx, vx + 1].map((x) => pixel(p.canvas, x, p.top + 2)));
    expect(seen, `${id}'s V line near x ${vx}`).toContain(V_LINE);
  }
  expect(await violations(page)).toEqual([]);
});

test("a chart kept from the board before changes no address while another project opens", async ({ page, context }) => {
  const doc = dashboard("standin", "Click", [lines("a", { x: 0, y: 0, w: 12, h: 6 }, [byStatus("q")])]);
  const gate = held();
  const { world, api } = landing(doc, async (url) => {
    // The other project's landing is held back: the stand-in's board is kept, dimmed, meanwhile.
    if (url.pathname === "/v1/projects/orchard/dashboards/overview") await gate.until;
    return url.pathname === "/v1/app/series" ? seriesAnswer(url, [status("200", flat(2))]) : undefined;
  });
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt());
  await expect(panel(page, "a")).toHaveAttribute("data-drawn", "yes");
  const address = () => new URL(page.url()).searchParams;
  await page.evaluate(() => {
    window.history.pushState(null, "", "?view=board&project=orchard");
    window.dispatchEvent(new PopStateEvent("popstate"));
  });
  await expect.poll(() => world.of("/v1/projects/orchard/dashboards/overview").length).toBeGreaterThan(0);
  // The stand-in's chart is still there; a click and a drag on it are not the other project's.
  const plot = await plotOf(page, "a");
  const box = (await plot.canvas.boundingBox())!;
  await page.mouse.click(box.x + plot.x(V), box.y + plot.top + 10);
  await page.mouse.move(box.x + plot.left + 40, box.y + plot.top + 20);
  await page.mouse.down();
  for (let i = 1; i <= 10; i++) await page.mouse.move(box.x + plot.left + 40 + i * 30, box.y + plot.top + 20);
  await page.mouse.up();
  await page.waitForTimeout(200);
  expect(Object.fromEntries(address())).toEqual({ view: "board", project: "orchard" });
  gate.letGo();
  await expect(page.locator("[data-testid=dashboard]")).toContainText("How users feel it");
  expect(address().get("project")).toBe("orchard");
  expect(address().get("pv")).not.toBe("2");
  expect(await violations(page)).toEqual([]);
});

test("a chart kept from another dashboard changes no address while the project's landing opens", async ({ page, context }) => {
  const doc = dashboard("standin", "Click", [lines("a", { x: 0, y: 0, w: 12, h: 6 }, [byStatus("q")])]);
  const gate = held();
  const { world, api } = boards({ dashboards: { standin: { overview: [dashboard("standin", "The landing")], click: [doc] } } }, async (url) => {
    // The landing is held back: the other dashboard's chart is kept, dimmed, meanwhile.
    if (url.pathname === "/v1/projects/standin/dashboards/overview") await gate.until;
    return url.pathname === "/v1/app/series" ? seriesAnswer(url, [status("200", flat(2))]) : undefined;
  });
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt().replace("dash=overview", "dash=click"));
  await expect(panel(page, "a")).toHaveAttribute("data-drawn", "yes");
  const address = () => new URL(page.url()).searchParams;
  await page.evaluate(() => {
    window.history.pushState(null, "", "?view=board&project=standin");
    window.dispatchEvent(new PopStateEvent("popstate"));
  });
  await expect.poll(() => world.of("/v1/projects/standin/dashboards/overview").length).toBeGreaterThan(0);
  const plot = await plotOf(page, "a");
  const box = (await plot.canvas.boundingBox())!;
  await page.mouse.click(box.x + plot.x(V), box.y + plot.top + 10);
  await page.mouse.move(box.x + plot.left + 40, box.y + plot.top + 20);
  await page.mouse.down();
  for (let i = 1; i <= 10; i++) await page.mouse.move(box.x + plot.left + 40 + i * 30, box.y + plot.top + 20);
  await page.mouse.up();
  await page.waitForTimeout(200);
  expect(Object.fromEntries(address())).toEqual({ view: "board", project: "standin" });
  gate.letGo();
  await expect(page.locator("[data-testid=dashboard]")).toContainText("The landing");
  expect(address().get("dash")).toBeNull();
  expect(await violations(page)).toEqual([]);
});

test("a chart of the landing changes no address once the project's new version names another landing, while that one opens", async ({ page, context }) => {
  const doc = dashboard("standin", "Click", [lines("a", { x: 0, y: 0, w: 12, h: 6 }, [byStatus("q")])]);
  const gate = held();
  const { world, api } = boards({ dashboards: { standin: { overview: [doc] } } }, async (url) => {
    // The new landing is held back: the old landing's chart is kept, dimmed, meanwhile.
    if (url.pathname === "/v1/projects/standin/dashboards/flow-check") await gate.until;
    return url.pathname === "/v1/app/series" ? seriesAnswer(url, [status("200", flat(2))]) : undefined;
  });
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await open(page, "?view=board&project=standin&range=1h");
  await expect(panel(page, "a")).toHaveAttribute("data-drawn", "yes");
  const address = () => new URL(page.url()).searchParams;
  const standin = JSON.parse(world.projects.get("standin")!.at(-1)!.text) as Record<string, unknown>;
  world.change("standin", JSON.stringify({ ...standin, landing: "flow-check" }), "editor-a");
  // The clock's next answer names version 3 of the project, whose landing is flow-check.
  await page.clock.fastForward(30_000);
  await expect.poll(() => world.of("/v1/projects/standin/dashboards/flow-check").length).toBeGreaterThan(0);
  const plot = await plotOf(page, "a");
  const box = (await plot.canvas.boundingBox())!;
  await page.mouse.click(box.x + plot.left + 60, box.y + plot.top + 10);
  await page.mouse.move(box.x + plot.left + 40, box.y + plot.top + 20);
  await page.mouse.down();
  for (let i = 1; i <= 10; i++) await page.mouse.move(box.x + plot.left + 40 + i * 30, box.y + plot.top + 20);
  await page.mouse.up();
  await page.waitForTimeout(200);
  expect(Object.fromEntries(address())).toEqual({ view: "board", project: "standin", range: "1h" });
  gate.letGo();
  await expect(page.locator("[data-testid=dashboard]")).toContainText("Flow check");
  expect(address().get("pv")).toBeNull();
  expect(await violations(page)).toEqual([]);
});

test("the board's charts share one crosshair", async ({ page, context }) => {
  const doc = dashboard("standin", "Crosshair", [lines("a", { x: 0, y: 0, w: 12, h: 6 }, [byStatus("q")]), lines("b", { x: 12, y: 0, w: 12, h: 6 }, [byStatus("q", "other_total")])]);
  const { api } = landing(doc, (url) => (url.pathname === "/v1/app/series" ? seriesAnswer(url, [status("200", flat(2))]) : undefined));
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt());
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(2);
  const plot = await plotOf(page, "a");
  const box = (await plot.canvas.boundingBox())!;
  // Over step 60 of chart a, 13:47:00.
  await page.mouse.move(box.x + plot.x(at(60)), box.y + plot.top + 20);
  await expect(chart(page, "a").locator(".readout")).toContainText("13:47:00: 200 2.00/s");
  await expect(chart(page, "b").locator(".readout")).toContainText("13:47:00: 200 2.00/s");
  await expect(chart(page, "b").locator(".crosshair")).toBeVisible();
  expect(await violations(page)).toEqual([]);
});

test("a chart is read by keys, and its table is paged", async ({ page, context }) => {
  const doc = dashboard("standin", "Keys", [lines("status", { x: 0, y: 0, w: 12, h: 6 }, [byStatus("q")]), lines("many", { x: 12, y: 0, w: 12, h: 6 }, [{ id: "q", kind: "app-series", name: "many_total", fn: "rate", by: ["label.route"] }])]);
  const steps = Array.from({ length: 240 }, (_, i) => at(i));
  const { api } = landing(
    doc,
    byName({
      requests_total: (url) => seriesAnswer(url, [status("404", flat(0.6)), status("500", flat(0.4)), status("503", (i) => (i === 121 ? null : 0.2))]),
      many_total: (url) => seriesAnswer(url, Array.from({ length: 40 }, (_, j) => ({ labels: { "label.route": `/r${String(j).padStart(2, "0")}` }, value: (i: number) => (j === 0 && i === 0 ? null : j + i / 100) })), { steps }),
    }),
  );
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt());
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(2);
  const plot = chart(page, "status").locator(".chart-plot");
  await plot.focus();
  await page.keyboard.press("ArrowRight");
  await expect(chart(page, "status").locator(".readout")).toHaveText("14:02:15: 404 0.60/s, 500 0.40/s, 503 no value");
  await page.keyboard.press("ArrowLeft");
  await expect(chart(page, "status").locator(".readout")).toHaveText("14:02:00: 404 0.60/s, 500 0.40/s, 503 0.20/s");
  // The page's keys still move V while a chart has focus.
  await page.keyboard.press("[");
  await expect.poll(() => new URL(page.url()).searchParams.get("v")).toBe(String(V - 15n * SECOND));
  // The table: 100 rows and 20 series a page.
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(2);
  await chart(page, "many").getByRole("button", { name: "Table" }).click();
  const table = chart(page, "many").locator("table");
  await expect(table.locator("tbody tr")).toHaveCount(100);
  await expect(table.locator("thead th")).toHaveCount(21);
  await expect(chart(page, "many")).toContainText("Rows 1 to 100 of 240");
  await expect(chart(page, "many")).toContainText("Series 1 to 20 of 40");
  await expect(table.locator("tbody tr").first().locator("td").first()).toHaveText("no value");
  await chart(page, "many").getByRole("button", { name: "Later rows" }).click();
  await expect(chart(page, "many")).toContainText("Rows 101 to 200 of 240");
  await chart(page, "many").getByRole("button", { name: "More series" }).click();
  await expect(chart(page, "many")).toContainText("Series 21 to 40 of 40");
  await expect(table.locator("thead th")).toHaveCount(21);
  expect(await violations(page)).toEqual([]);
});

test("a stacked total needs every series", async ({ page, context }) => {
  const doc = dashboard("standin", "Stacked", [lines("stack", { x: 0, y: 0, w: 12, h: 6 }, [byStatus("q")], { unit: "req/s", stacked: true })]);
  // Seven series, 1 to 7 a second; the smallest, not drawn, has no value at the step after V's.
  const { api } = landing(doc, byName({ requests_total: (url) => seriesAnswer(url, Array.from({ length: 7 }, (_, j) => status(String(200 + j), (i) => (j === 0 && i === 121 ? null : j + 1)))) }));
  await serve(context, api);
  await open(page, heldAt());
  await expect(panel(page, "stack")).toHaveAttribute("data-drawn", "yes");
  await expect(legend(page, "stack")).toHaveCount(6);
  await expect(chart(page, "stack").locator(".legend .total")).toHaveText("total 28.0/s");
  await chart(page, "stack").locator(".chart-plot").focus();
  await page.keyboard.press("ArrowRight");
  await expect(chart(page, "stack").locator(".readout")).toContainText("total: 6 of 7 series: 1 had no value");
  expect(await violations(page)).toEqual([]);
});

test("a stacked total is not known while a query or a stream of it has no answer", async ({ page, context }) => {
  const doc = dashboard("standin", "Totals", [
    lines("two", { x: 0, y: 0, w: 12, h: 6 }, [{ id: "a", kind: "app-series", name: "a_total", fn: "rate" }, { id: "b", kind: "app-series", name: "b_total", fn: "rate" }], { unit: "req/s", stacked: true }),
    lines("refused", { x: 12, y: 0, w: 12, h: 6 }, [byStatus("q")], { unit: "req/s", stacked: true }),
  ]);
  const { api } = landing(
    doc,
    byName({
      a_total: (url) => seriesAnswer(url, [{ value: flat(3) }]),
      b_total: () => new Status(503, "too many questions at once"),
      requests_total: (url) => seriesAnswer(url, [status("200", flat(2)), status("500", flat(1))], { refused: [{ why: "the histogram has 300 bounds, more than 200 this answers" }] }),
    }),
  );
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt());
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(2);
  // The lines that have an answer are drawn, each with its value; their total is a gap, and why.
  await expect(legend(page, "two")).toHaveText(["a 3.00/s"]);
  await expect(chart(page, "two").locator(".legend .total")).toHaveText(/^total: not known: b: The server is busy/);
  await expect(legend(page, "refused")).toHaveText(["200 2.00/s", "500 1.00/s"]);
  await expect(chart(page, "refused").locator(".legend .total")).toHaveText("total: not known: a stream of the answer was refused: the histogram has 300 bounds, more than 200 this answers");
  await chart(page, "refused").locator(".chart-plot").focus();
  await page.keyboard.press("ArrowRight");
  await expect(chart(page, "refused").locator(".readout")).toContainText("total: not known: a stream of the answer was refused");
  expect(await violations(page)).toEqual([]);
});

test("a stacked total is not known while a query's answer has no series", async ({ page, context }) => {
  const doc = dashboard("standin", "Totals", [lines("two", { x: 0, y: 0, w: 12, h: 6 }, [{ id: "a", kind: "app-series", name: "a_total", fn: "rate" }, { id: "b", kind: "app-series", name: "b_total", fn: "rate" }], { unit: "req/s", stacked: true })]);
  const { api } = landing(doc, byName({ a_total: (url) => seriesAnswer(url, [{ value: flat(3) }]), b_total: (url) => seriesAnswer(url, []) }));
  await serve(context, api);
  await open(page, heldAt());
  await expect(panel(page, "two")).toHaveAttribute("data-drawn", "yes");
  await expect(legend(page, "two")).toHaveText(["a 3.00/s"]);
  await expect(chart(page, "two").locator(".legend .total")).toHaveText("total: not known: b: its answer has no lines");
  expect(await violations(page)).toEqual([]);
});

test("a complete count of no groups is a measured zero in a stacked total; an average of none, or a count of rows gone, is not", async ({ page, context }) => {
  const logs = (id: string, agg: string) => ({ id, kind: "log-stats", agg: [agg], text: id });
  const doc = dashboard("standin", "Totals", [
    lines("zero", { x: 0, y: 0, w: 8, h: 6 }, [logs("a", "count"), logs("none", "count")], { stacked: true }),
    lines("avg", { x: 8, y: 0, w: 8, h: 6 }, [logs("a", "avg:attr.ms"), logs("noavg", "avg:attr.ms")], { stacked: true }),
    lines("gone", { x: 16, y: 0, w: 8, h: 6 }, [logs("a", "count"), logs("gone", "count")], { stacked: true }),
  ]);
  const { api } = landing(doc, (url) => {
    if (url.pathname !== "/v1/app/logs/stats") return undefined;
    const text = url.searchParams.get("text");
    if (text === "a") return statsAnswer(url, [{ values: { [url.searchParams.get("agg")!]: 3 } }]);
    return statsAnswer(url, [], text === "gone" ? { availableFrom: BigInt(url.searchParams.get("to")!) } : {});
  });
  await serve(context, api);
  await open(page, heldAt());
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(3);
  await expect(chart(page, "zero").locator(".legend .total")).toHaveText("total 3");
  await expect(chart(page, "avg").locator(".legend .total")).toHaveText("total: not known: noavg: its answer has no lines");
  await expect(chart(page, "gone").locator(".legend .total")).toHaveText(/^total: not known: gone: /);
});

test("a count of no groups is a measured zero in each bucket the server holds whole, and not known in one it does not", async ({ page, context }) => {
  const logs = (id: string) => ({ id, kind: "log-stats", agg: ["count"], text: id });
  const doc = dashboard("standin", "Totals", [
    // Rows held from 10 minutes into the range: V's bucket is whole, and the empty count is 0 there.
    lines("after", { x: 0, y: 0, w: 8, h: 6 }, [logs("a"), logs("after")], { stacked: true }),
    // Rows held from 5 s into V's bucket: that bucket is not whole, and what the empty count counts there is not known.
    lines("within", { x: 8, y: 0, w: 8, h: 6 }, [logs("a"), logs("within")], { stacked: true }),
  ]);
  const { api } = landing(doc, (url) => {
    if (url.pathname !== "/v1/app/logs/stats") return undefined;
    const text = url.searchParams.get("text");
    if (text === "a") return statsAnswer(url, [{ values: { count: 3 } }]);
    return statsAnswer(url, [], { availableFrom: text === "after" ? F + 10n * MINUTE : V + 5n * SECOND });
  });
  await serve(context, api);
  await open(page, heldAt());
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(2);
  await expect(chart(page, "after").locator(".legend .total")).toHaveText("total 3");
  await expect(chart(page, "within").locator(".legend .total")).toHaveText(/^total: not known: within: /);
});

test("a stack of lines read at two cadences adds readings of the same time", async ({ page, context }) => {
  const doc = dashboard("standin", "Stacked", [
    lines("stack", { x: 0, y: 0, w: 12, h: 6 }, [{ id: "a", kind: "app-series", name: "requests_total", fn: "rate" }, { id: "h", kind: "host-metrics", host: "0123456789abcdef0123456789abcdef" }], { unit: "cores", stacked: true, series: [{ query: "h", field: "cpu_busy_cores", label: "host" }] }),
  ]);
  // The app series every 15 s, the host in its 360 buckets of 10 s.
  const { api } = landing(doc, (url) => {
    if (url.pathname === "/v1/metrics/host") return hostAnswer(url, { cpu_busy_cores: () => 2 });
    return byName({ requests_total: (u) => seriesAnswer(u, [{ value: flat(1) }]) })(url);
  });
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt());
  await expect(panel(page, "stack")).toHaveAttribute("data-drawn", "yes");
  await expect(chart(page, "stack").locator(".legend .total")).toHaveText("total 3.00 cores");
  // The host, drawn on top, is at 3 along the whole plot: never on an app value of another time.
  const plot = await plotOf(page, "stack");
  const colour = await legend(page, "stack").nth(1).locator("svg.swatch line").getAttribute("stroke");
  const quarter = Math.round(plot.right - (plot.right - plot.left) / 4);
  const at = async (value: number) => {
    let most = 0;
    for (let row = Math.round(plot.y(value)) - 2; row <= Math.round(plot.y(value)) + 2; row++) most = Math.max(most, (await runs(plot.canvas, row, quarter, plot.right - 2)).filter((r) => r.colour === colour).reduce((n, r) => n + r.length, 0));
    return most;
  };
  expect(await at(3), `${colour} at 3 in the plot's last quarter`).toBeGreaterThan((plot.right - 2 - quarter) * 0.3);
  expect(await at(2), `${colour} at 2 in the plot's last quarter`).toBe(0);
  expect(await violations(page)).toEqual([]);
});

test("what an answer cannot support is said beside the chart", async ({ page, context }) => {
  const AVG = "avg:attr.size";
  const begins = F + 20n * MINUTE;
  const doc = dashboard("standin", "Short", [
    lines("refused", { x: 0, y: 0, w: 8, h: 5 }, [{ id: "q", kind: "app-series", name: "refused_total", fn: "rate" }]),
    lines("cut", { x: 8, y: 0, w: 8, h: 5 }, [{ id: "q", kind: "log-stats", agg: [AVG] }], { unit: "bytes" }),
    lines("gone", { x: 16, y: 0, w: 8, h: 5 }, [{ id: "q", kind: "app-series", name: "gone_total", fn: "rate" }]),
  ]);
  const { api } = landing(doc, (url) => {
    if (url.searchParams.get("name") === "refused_total") return seriesAnswer(url, [{ value: flat(1) }], { refused: [{ why: "the histogram has 300 bounds, more than 200 this answers" }] });
    if (url.searchParams.get("name") === "gone_total") return seriesAnswer(url, [{ value: (_, t) => (t < begins ? null : 1) }], { availableFrom: begins });
    if (url.pathname === "/v1/app/logs/stats") return statsAnswer(url, [{ values: { [AVG]: 2048 }, left_out: { [AVG]: 12 } }], { truncated: true });
    return undefined;
  });
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt());
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(3);
  await expect(chart(page, "refused").locator(".notes")).toContainText("a stream of the answer was refused: the histogram has 300 bounds, more than 200 this answers");
  await expect(chart(page, "cut").locator(".notes")).toContainText("the answer was cut short");
  await expect(chart(page, "cut").locator(".notes")).toContainText("12 lines left out: their field was not a number");
  await expect(chart(page, "gone").locator(".notes")).toContainText("rows begin at 13:52:00: earlier ones are past retention");
  // Nothing is drawn before the rows begin.
  const plot = await plotOf(page, "gone");
  const row = await lineRow(plot, 1, SERIES[0]);
  const starts = plot.x(begins);
  let x = plot.left + 2;
  for (const r of row.runs) {
    if (r.colour === SERIES[0]) expect(x, "the line's first pixel").toBeGreaterThanOrEqual(Math.floor(starts) - 1);
    x += r.length;
  }
  expect(row.count).toBeGreaterThan(0);
  expect(await violations(page)).toEqual([]);
});

test("a line is never read past where its answer ends", async ({ page, context }) => {
  const doc = dashboard("standin", "Ends", [lines("early", { x: 0, y: 0, w: 12, h: 6 }, [{ id: "q", kind: "app-series", name: "early_total", fn: "rate" }])]);
  // Its steps end five minutes before the range does; V is the range's end.
  const steps = Array.from({ length: 221 }, (_, i) => at(i));
  const { api } = landing(doc, byName({ early_total: (url) => seriesAnswer(url, [{ value: flat(3) }], { steps }) }));
  await serve(context, api);
  await open(page, heldAt({ v: T }));
  await expect(panel(page, "early")).toHaveAttribute("data-drawn", "yes");
  await expect(legend(page, "early")).toHaveText(["early_total V is outside the times this answer has"]);
  await expect(legend(page, "early")).not.toContainText("3");
  expect(await violations(page)).toEqual([]);
});

test("charts stop moving when it is asked for, while the page is open", async ({ page, context }) => {
  const doc = dashboard("standin", "Still", [lines("rate", { x: 0, y: 0, w: 12, h: 6 }, [{ id: "q", kind: "app-series", name: "requests_total", fn: "rate" }])]);
  let value = 2;
  const { world, api } = landing(doc, byName({ requests_total: (url) => seriesAnswer(url, [{ value: flat(value) }]) }));
  await serve(context, api);
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await page.clock.pauseAt(new Date("2027-01-15T09:00:01Z"));
  await open(page, "?view=board&project=standin");
  await expect(legend(page, "rate")).toHaveText(["requests_total 2.00/s"]);
  await page.emulateMedia({ reducedMotion: "reduce" });
  value = 1;
  world.end += 1n;
  await page.clock.runFor(30_000);
  await expect(legend(page, "rate")).toHaveText(["requests_total 1.00/s"]);
  // Where 1 is, as the chart says now. While the refresh was read, the panel showed its earlier
  // snapshot under a held line; the legend is written as that line goes, and the plot takes its
  // room at the next measure, a render later: its place and its canvas follow the legend.
  const read = async () => {
    const plot = await plotOf(page, "rate");
    const [x, y] = [Math.round((plot.left + plot.right) / 2), Math.round(plot.y(1))];
    return Promise.all([y - 1, y, y + 1].map((r) => pixel(plot.canvas, x, r)));
  };
  // Once the new line is there, it does not move.
  await expect.poll(read).toContain(SERIES[0]);
  const first = await read();
  await page.waitForTimeout(50);
  const second = await read();
  expect(second).toEqual(first);
  expect(first).toContain(SERIES[0]);
  expect(await violations(page)).toEqual([]);
});

test("bars are ranked by the server, wear states over their thresholds, and violet only by their document", async ({ page, context }) => {
  const P95 = "quantile:attr.duration_ms:0.95";
  const g = (x: number, y: number) => ({ x, y, w: 8, h: 5 });
  const routes = (q: Record<string, unknown>) => ({ id: "q", kind: "log-stats", by: ["attr.route"], ...q });
  const doc = dashboard("standin", "Bars", [
    bars("slowest", g(0, 0), [routes({ agg: [P95], sort: `${P95}:asc`, limit: 20 })], { unit: "ms", slow_above: 1000, limit: 6 }),
    bars("traffic", g(8, 0), [routes({ agg: ["count"], sort: "count:desc", limit: 20, text: "traffic" })], { tone: "traffic", limit: 6 }),
    bars("plain", g(16, 0), [routes({ agg: ["count"], sort: "count:desc", limit: 20, text: "plain" })], { limit: 6 }),
    bars("twenty", g(0, 5), [routes({ agg: ["count"], sort: "count:desc", limit: 20, text: "twenty" })], { limit: 6 }),
    bars("cut", g(8, 5), [routes({ agg: ["count"], sort: "count:desc", limit: 6, text: "cut" })], { limit: 6 }),
    bars("unsorted", g(16, 5), [routes({ agg: ["count"], limit: 6, text: "unsorted" })], { limit: 6 }),
    bars("gone", g(0, 10), [routes({ agg: ["count"], sort: "count:desc", limit: 20, text: "gone" })], { limit: 6 }),
  ]);
  const group = (route: string, values: Record<string, number>): Group => ({ by: { "attr.route": route }, values });
  const { api } = landing(doc, (url) => {
    if (url.pathname !== "/v1/app/logs/stats") return undefined;
    const text = url.searchParams.get("text");
    if (url.searchParams.get("agg") === P95) return statsAnswer(url, [group("/c", { [P95]: 300 }), group("/b", { [P95]: 900 }), group("/a", { [P95]: 1460 })]);
    if (text === "twenty") return statsAnswer(url, Array.from({ length: 20 }, (_, j) => group(`/r${j}`, { count: 200 - j })));
    if (text === "cut" || text === "unsorted") return statsAnswer(url, Array.from({ length: 6 }, (_, j) => group(`/r${j}`, { count: 60 - j })), { truncated: true });
    if (text === "gone") return statsAnswer(url, [group("/a", { count: 5 })], { availableFrom: F + MINUTE });
    return statsAnswer(url, [group("/a", { count: 30 }), group("/b", { count: 12 })]);
  });
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt());
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(7);
  const bar = (id: string) => panel(page, id).locator(".bar[data-bar]");
  // The answer's order, kept: its sort was ascending.
  await expect(bar("slowest").locator(".bar-name")).toHaveText(["/c", "/b", "/a"]);
  const slow = bar("slowest").nth(2);
  await expect(slow.locator(".bar-value")).toHaveText("1.46 s slow");
  await expect(slow).toHaveAttribute("data-state", "slow");
  await expect(slow.locator(".state-icon")).toHaveAttribute("data-state", "slow");
  await expect(slow.locator(".bar-fill")).toHaveCSS("background-color", rgb(SLOW));
  await expect(bar("slowest").nth(0).locator(".bar-fill")).toHaveCSS("background-color", rgb(FINE));
  // Violet by the document, ink without it.
  await expect(bar("traffic").first().locator(".bar-fill")).toHaveCSS("background-color", rgb(VIOLET));
  await expect(bar("plain").first().locator(".bar-fill")).toHaveCSS("background-color", rgb(INK));
  await expect(bar("plain").first().locator(".state-icon")).toHaveCount(0);
  await expect(bar("traffic").locator(".bar-value")).toHaveText(["30", "12"]);
  // Twenty asked, six shown.
  await expect(bar("twenty")).toHaveCount(6);
  await expect(panel(page, "twenty").locator(".bars-more")).toHaveText("14 more");
  // Cut short, with a sort and without one.
  await expect(panel(page, "cut")).toContainText("More routes than shown: the answer was cut at 6.");
  await expect(panel(page, "unsorted")).toContainText("These are the first 6 routes by name, not the largest: give the query a sort.");
  // A range before retention: no bars, and why.
  await expect(bar("gone")).toHaveCount(0);
  await expect(panel(page, "gone")).toContainText("rows before the server's retention are gone");
  expect(await violations(page)).toEqual([]);
});

test("bars of several queries are ranked together before the panel's limit", async ({ page, context }) => {
  const doc = dashboard("standin", "Two", [
    bars("two", { x: 0, y: 0, w: 8, h: 5 }, [{ id: "a", kind: "app-series", name: "a_total", fn: "rate" }, { id: "b", kind: "app-series", name: "b_total", fn: "rate" }], { limit: 1 }),
    // Of two aggregates: not one ranking, so each query is ranked, and cut, on its own.
    bars("apart", { x: 8, y: 0, w: 8, h: 5 }, [{ id: "n", kind: "log-stats", by: ["attr.route"], agg: ["count"], sort: "count:desc" }, { id: "p", kind: "log-stats", by: ["attr.route"], agg: ["avg:attr.ms"], sort: "avg:attr.ms:desc" }], { limit: 1 }),
  ]);
  const { api } = landing(doc, (url) => {
    if (url.pathname === "/v1/app/logs/stats") {
      const agg = url.searchParams.get("agg")!;
      return statsAnswer(url, [{ by: { "attr.route": "/x" }, values: { [agg]: agg === "count" ? 50 : 900 } }, { by: { "attr.route": "/y" }, values: { [agg]: agg === "count" ? 40 : 800 } }]);
    }
    return byName({ a_total: (u) => seriesAnswer(u, [{ value: flat(1) }]), b_total: (u) => seriesAnswer(u, [{ value: flat(100) }]) })(url);
  });
  await serve(context, api);
  await open(page, heldAt());
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(2);
  await expect(panel(page, "two").locator(".bar[data-bar] .bar-name")).toHaveText(["b"]);
  await expect(panel(page, "two").locator(".bars-more")).toHaveText("1 more");
  await expect(panel(page, "apart").locator(".bar[data-bar] .bar-name")).toHaveText(["n /x", "p /x"]);
  await expect(panel(page, "apart").locator(".bars-more")).toHaveText("2 more");
  expect(await violations(page)).toEqual([]);
});

test("bars of queries sorted by a bare aggregate are ranked least first, as the server sorts them", async ({ page, context }) => {
  const doc = dashboard("standin", "Least", [
    bars("least", { x: 0, y: 0, w: 8, h: 5 }, [{ id: "a", kind: "log-stats", by: ["attr.route"], agg: ["count"], sort: "count", text: "a" }, { id: "b", kind: "log-stats", by: ["attr.route"], agg: ["count"], sort: "count", text: "b" }], { limit: 1 }),
  ]);
  const { api } = landing(doc, (url) => {
    if (url.pathname !== "/v1/app/logs/stats") return undefined;
    // Each answer least first, as the server sorts `count`.
    const groups = url.searchParams.get("text") === "a" ? [["/y", 4], ["/x", 50]] : [["/z", 2], ["/w", 90]];
    return statsAnswer(url, groups.map(([route, count]) => ({ by: { "attr.route": route as string }, values: { count: count as number } })));
  });
  await serve(context, api);
  await open(page, heldAt());
  await expect(panel(page, "least")).toHaveAttribute("data-drawn", "yes");
  await expect(panel(page, "least").locator(".bar[data-bar] .bar-name")).toHaveText(["b /z"]);
  await expect(panel(page, "least").locator(".bars-more")).toHaveText("3 more");
  expect(await violations(page)).toEqual([]);
});

test("a threshold or an end of the axis past 2^53, or a whole number written 6.0, is a number to the panel", async ({ page, context }) => {
  // The document's own text: 9007199254740993 cannot be written by JSON.stringify.
  const doc = dashboard("standin", "Numbers", [
    bars("routes", { x: 0, y: 0, w: 8, h: 5 }, [{ id: "q", kind: "log-stats", by: ["attr.route"], agg: ["count"], sort: "count:desc", limit: 20 }], { slow_above: 1234567, limit: 6 }),
    lines("rate", { x: 8, y: 0, w: 8, h: 5 }, [{ id: "q", kind: "app-series", name: "requests_total", fn: "rate" }], { unit: "req/s", min: 0, max: 7654321 }),
  ])
    .replace("1234567", "9007199254740993")
    .replace('"limit": 6\n', '"limit": 6.0\n')
    .replace("7654321", "9007199254740993");
  expect(doc).toContain('"slow_above": 9007199254740993');
  expect(doc).toContain('"limit": 6.0');
  const { api } = landing(doc, (url) => {
    if (url.pathname === "/v1/app/logs/stats") return statsAnswer(url, [{ by: { "attr.route": "/a" }, values: { count: 30 } }]);
    return byName({ requests_total: (u) => seriesAnswer(u, [{ value: flat(2) }]) })(url);
  });
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt());
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(2);
  await expect(panel(page, "routes").locator(".bar[data-bar]")).toHaveCount(1);
  await expect(panel(page, "routes").locator(".bar").first()).toHaveAttribute("data-state", "fine");
  await expect(chart(page, "rate")).toHaveAttribute("data-y-max", "9007199254740992");
  expect(await violations(page)).toEqual([]);
});

test("sparse route percentiles show their last observed time and group by highest latency", async ({ page, context }) => {
  const name = "http_request_duration_seconds";
  const doc = dashboard("standin", "Latency", [lines("p95", { x: 0, y: 0, w: 12, h: 8 },
    [{ id: "p95", kind: "app-series", name, fn: "quantile", q: 0.95, by: ["label.route"] }], { unit: "ms" })]);
  const { api } = landing(doc, byName({ [name]: (url) => seriesAnswer(url,
    Array.from({ length: 8 }, (_, j) => ({ labels: { "label.route": "/r" + j }, value: (i) => j === 0 || i > 230 ? null : 10 * j }))) }));
  await serve(context, api);
  await open(page, heldAt({ v: T }));
  const items = legend(page, "p95");
  await expect(items).toHaveCount(6);
  await expect(items.last()).toContainText("Others (highest)");
  await expect(items.last().locator(".value")).toHaveText(/20 ms at \d\d:\d\d/);
  await expect(items.first().locator(".value")).toHaveText(/30 ms at \d\d:\d\d/);
});
