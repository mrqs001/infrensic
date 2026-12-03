import { expect, test, type Page, type Request } from "@playwright/test";
import { boards, dashboard, held, seriesAnswer, stat, statsAnswer } from "./boards";
import { rgb } from "./colour";
import { pixel, runs } from "./drawn";
import { END, Gone, HOUR, MINUTE, ORIGIN, SECOND, Status, open, serve, violations, type Answerer } from "./mock";

// The board: a dashboard drawn from its document by a registry of types, each panel from one
// snapshot of what it asked, verified against the frame it was asked by, within stated bounds.
// The answers are a world of projects and dashboards (tests/boards.ts), with each panel's answers
// given here. Times are shown in UTC.
test.use({ timezoneId: "UTC" });

const INK = "#e9eef5";
const SLOW = "#ffb84d";
const VIOLET = "#a78bfa";
const PANEL = "#10151d";

/** 14:02:11 UTC, past 2^53: V of the held links here. */
const V = 1_800_000_000_000_000_000n + 21_731n * SECOND;
const F = V - HOUR;
/** A held link to the stand-in's landing at version `dv`, V at the range's end. */
const heldAt = (dv: number | bigint, more: { from?: bigint; to?: bigint; v?: bigint; k?: bigint | number } = {}) =>
  `?view=board&project=standin&dash=overview&dv=${dv}&pv=2&from=${more.from ?? F}&to=${more.to ?? V}&v=${more.v ?? more.to ?? V}&k=${more.k ?? 7}`;

const data = (a: { url: URL }) => /^\/v1\/(app\/|metrics|graph)/.test(a.url.pathname);
const panel = (page: Page, id: string) => page.locator(`[data-panel="${id}"]`);
const figure = (page: Page, at: string) => page.locator(`[data-figure="${at}"]`);

/** An app series answered for its URL: one series, its value at each step `value(i, t)`. Steps every `everyS` seconds, the asked step by default. */
function series(url: URL, value: (i: number, t: bigint) => number | null, more: { everyS?: number; steps?: bigint[]; k?: bigint; version?: bigint } = {}) {
  const q = url.searchParams;
  const [from, to] = [BigInt(q.get("from")!), BigInt(q.get("to")!)];
  const stepS = more.everyS ?? Number(q.get("step_s"));
  const steps = more.steps ?? [];
  if (!more.steps) for (let t = from; t <= to; t += BigInt(stepS) * SECOND) steps.push(t);
  return {
    k: more.k ?? BigInt(q.get("k")!),
    from,
    to,
    step_s: stepS,
    available_from: 0,
    steps,
    series: [{ labels: {}, values: steps.map((t, i) => value(i, t)) }],
    refused: [],
    ties: [],
    project: { name: q.get("project"), version: more.version ?? BigInt(q.get("project_version")!) },
  };
}

/** The answer each app series gets, by its metric's name. */
function byName(answers: Record<string, (url: URL) => unknown>): Answerer {
  return (url) => {
    if (url.pathname !== "/v1/app/series") return undefined;
    const answer = answers[url.searchParams.get("name") ?? ""];
    return answer ? answer(url) : undefined;
  };
}

/** A world whose stand-in landing is the dashboard given, at version 1, or at each version given. */
function landing(texts: string | string[], also?: Answerer) {
  return boards({ dashboards: { standin: { overview: Array.isArray(texts) ? texts : [texts] } } }, also);
}

/** A stat of one app series, by its metric's name, with its figure's options. */
const one = (id: string, grid: { x: number; y: number; w: number; h: number }, name: string, figure: Record<string, unknown> = {}, more: Record<string, unknown> = {}) =>
  stat(id, grid, { options: { figure: { value: { query: "q" }, ...figure }, ...more }, queries: [{ id: "q", kind: "app-series", name, fn: "rate" }] });

/** Every state each panel has been seen in, from before the page's first script: its snapshot, the one wanted, and whether it is drawn. */
async function watchPanels(page: Page) {
  await page.addInitScript(() => {
    const seen: string[] = [];
    (window as unknown as { __panels: string[] }).__panels = seen;
    const look = () => {
      for (const el of document.querySelectorAll<HTMLElement>("[data-panel]")) {
        const figures = [...el.querySelectorAll<HTMLElement>("[data-figure]")].map((f) => `${f.dataset.figure}=${f.textContent}@${f.dataset.state ?? ""}`).join(";");
        seen.push(`${el.dataset.panel}|${el.dataset.drawn ?? "no"}|${el.dataset.snapshot ?? ""}|${el.dataset.wanted ?? ""}|${figures}`);
      }
    };
    new MutationObserver(look).observe(document, { subtree: true, childList: true, attributes: true, characterData: true });
  });
}
const seen = (page: Page) => page.evaluate(() => (window as unknown as { __panels: string[] }).__panels);
/** No panel was ever drawn but from the snapshot it wanted. */
async function drawnOnlyAsWanted(page: Page) {
  for (const s of await seen(page)) {
    const [id, drawn, snapshot, wanted] = s.split("|");
    if (drawn === "yes") expect(snapshot, `${id} drawn`).toBe(wanted);
  }
}

test("the landing is drawn on its grid", async ({ page, context }) => {
  const grids = [
    { x: 0, y: 0, w: 6, h: 4 },
    { x: 6, y: 0, w: 6, h: 4 },
    { x: 12, y: 0, w: 12, h: 4 },
    { x: 0, y: 4, w: 24, h: 5 },
    { x: 3, y: 9, w: 5, h: 3 },
  ];
  const { api } = landing(dashboard("standin", "Grid", grids.map((g, i) => one(`p${i}`, g, "requests_total"))));
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt(1));
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(5);
  const grid = (await page.locator(".board-grid").boundingBox())!;
  const column = (grid.width - 2 * 16 - 23 * 12) / 24;
  for (const [i, g] of grids.entries()) {
    const box = (await panel(page, `p${i}`).boundingBox())!;
    expect(Math.abs(box.x - grid.x - (16 + g.x * (column + 12))), `p${i}'s left edge`).toBeLessThanOrEqual(1);
    expect(Math.abs(box.width - (g.w * column + (g.w - 1) * 12)), `p${i}'s width`).toBeLessThanOrEqual(1);
    expect(Math.abs(box.height - (g.h * 30 + (g.h - 1) * 12)), `p${i}'s height`).toBeLessThanOrEqual(1);
  }
  expect(await violations(page)).toEqual([]);
});

test("nothing is asked before the check answers", async ({ page, context }) => {
  const times: { path: string; at: number }[] = [];
  let answered = 0;
  // Declared out of order: the grid's order is by row, then by column.
  const doc = dashboard("standin", "Order", [one("c", { x: 0, y: 4, w: 6, h: 4 }, "third"), one("b", { x: 12, y: 0, w: 6, h: 4 }, "second"), one("a", { x: 0, y: 0, w: 6, h: 4 }, "first")]);
  const { world, api } = landing(doc, async (url) => {
    times.push({ path: url.pathname + url.search, at: Date.now() });
    if (url.pathname === "/v1/check/dashboard") {
      await new Promise((r) => setTimeout(r, 500));
      answered = Date.now();
    }
    return undefined;
  });
  await serve(context, api);
  await open(page, heldAt(1));
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(3);
  const asked = times.filter((t) => data({ url: new URL(t.path, ORIGIN) }));
  expect(asked).toHaveLength(3);
  for (const t of asked) expect(t.at, t.path).toBeGreaterThanOrEqual(answered);
  // The panels ask in grid order, top row first.
  expect(world.asked.filter(data).map((a) => a.url.searchParams.get("name"))).toEqual(["first", "second", "third"]);
  expect(await violations(page)).toEqual([]);
});

test("each kind is asked by its own binding, with the token", async ({ page, context }) => {
  const g = (x: number) => ({ x, y: 0, w: 6, h: 4 });
  const doc = dashboard("standin", "Kinds", [
    stat("series", g(0), { options: { figure: { value: { query: "q" }, unit: "req/s" } }, queries: [{ id: "q", kind: "app-series", name: "requests_total", fn: "rate" }] }),
    stat("stats", g(6), { options: { figure: { value: { query: "q" } } }, queries: [{ id: "q", kind: "log-stats", agg: ["count"] }] }),
    stat("workload", g(12), { options: { figure: { value: { query: "q", field: "cpu_cores" }, unit: "cores" } }, queries: [{ id: "q", kind: "workload-metrics", workload: { authority: "cluster:lab", kind: "K8s", namespace: "shop", name: "backend" } }] }),
    stat("host", g(18), { options: { figure: { value: { query: "q", field: "cpu_busy_cores" }, unit: "cores" } }, queries: [{ id: "q", kind: "host-metrics", host: "0123456789abcdef0123456789abcdef" }] }),
  ]);
  const { world, api } = landing(doc);
  await serve(context, api);
  await open(page, heldAt(1));
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(4);
  const asked = world.asked.filter(data);
  expect(asked.map((a) => a.url.pathname + a.url.search)).toEqual([
    `/v1/app/series?name=requests_total&fn=rate&from=${F}&to=${V}&k=7&project=standin&project_version=2&step_s=15`,
    `/v1/app/logs/stats?agg=count&from=${F}&to=${V}&k=7&project=standin&project_version=2`,
    `/v1/metrics?authority=cluster%3Alab&kind=K8s&namespace=shop&name=backend&from=${F}&to=${V}&k=7&project=standin&project_version=2&members_at=${V}&hosts=no&devices=no`,
    `/v1/metrics/host?producers=0123456789abcdef0123456789abcdef&from=${F}&to=${V}&k=7`,
  ]);
  for (const a of asked) expect(a.headers.authorization).toBe("Bearer test-token");
  expect(await violations(page)).toEqual([]);
});

test("a stat reads its figure at V and draws its area over a gradient", async ({ page, context }) => {
  const doc = dashboard("standin", "Stats", [
    one("requests", { x: 0, y: 0, w: 6, h: 4 }, "requests_total", { unit: "req/s" }),
    one("traffic", { x: 6, y: 0, w: 6, h: 4 }, "requests_total", { unit: "req/s", tone: "traffic" }),
    stat("latency", { x: 12, y: 0, w: 8, h: 6 }, {
      options: { figure: { value: { query: "p95" }, unit: "s", slow_above: 1 }, also: [{ value: { query: "p50" }, unit: "s", label: "half under" }], area: { query: "p95" } },
      queries: [
        { id: "p95", kind: "app-series", name: "duration_seconds", fn: "quantile", q: 0.95 },
        { id: "p50", kind: "app-series", name: "duration_seconds", fn: "quantile", q: 0.5 },
      ],
    }),
  ]);
  const { world, api } = landing(
    doc,
    byName({
      requests_total: (url) => series(url, () => 6.78),
      // Every five minutes, with no value at the middle step.
      duration_seconds: (url) => series(url, (i) => (url.searchParams.get("q") === "0.5" ? 0.073 : i === 6 ? null : 1.46), { everyS: 300 }),
    }),
  );
  await serve(context, api);
  await open(page, heldAt(1));
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(3);
  // One question asked once, though two panels read it; the stat with an area asks over time.
  expect(world.asked.filter((a) => a.url.searchParams.get("name") === "requests_total")).toHaveLength(1);
  // In ink with no threshold, and violet only because its document says so.
  await expect(figure(page, "requests/figure")).toHaveText("6.78/s");
  await expect(figure(page, "requests/figure")).toHaveCSS("color", rgb(INK));
  await expect(figure(page, "requests/figure")).toHaveAttribute("data-value", "6.78");
  await expect(figure(page, "traffic/figure")).toHaveText("6.78/s");
  await expect(figure(page, "traffic/figure")).toHaveCSS("color", rgb(VIOLET));
  await expect(panel(page, "requests").locator(".state-icon")).toHaveCount(0);
  // Over its threshold: amber, with its icon and its word.
  await expect(figure(page, "latency/figure")).toHaveText("1.46 s");
  await expect(figure(page, "latency/figure")).toHaveCSS("color", rgb(SLOW));
  await expect(panel(page, "latency").locator(".figure-state")).toHaveText("slow, over 1.00 s");
  await expect(panel(page, "latency").locator(".figure-state .state-icon")).toHaveAttribute("data-state", "slow");
  await expect(figure(page, "latency/also/0")).toHaveText("half under 73 ms");
  await expect(figure(page, "latency/also/0")).toHaveCSS("color", rgb(INK));

  // The area, by its pixels: its line in the figure's tone, over a gradient that fades to the panel.
  const canvas = panel(page, "latency").locator("canvas").first();
  const [width, height] = await canvas.evaluate((c: HTMLCanvasElement) => [c.width, c.height]);
  const column = Math.floor(width / 8);
  const down = await Promise.all(Array.from({ length: height }, (_, y) => pixel(canvas, column, y)));
  const line = down.indexOf(SLOW);
  expect(line, `a pixel of ${SLOW} in column ${column}: ${down.join(" ")}`).toBeGreaterThanOrEqual(0);
  const distance = (a: string, b: string) => Math.hypot(...[1, 3, 5].map((i) => parseInt(a.slice(i, i + 2), 16) - parseInt(b.slice(i, i + 2), 16)));
  const under = down[line + 4];
  const low = down[height - 1 - 4];
  expect(distance(under, SLOW)).toBeLessThan(distance(low, SLOW));
  for (const i of [1, 3, 5]) expect(Math.abs(parseInt(low.slice(i, i + 2), 16) - parseInt(PANEL.slice(i, i + 2), 16)), `${low} near ${PANEL}`).toBeLessThanOrEqual(6);
  // Where a step has no value, the area has a gap: a run of the panel's own colour across its middle.
  const row = await runs(canvas, line + 3, 0, width);
  const gaps = row.filter((r, i) => r.colour === PANEL && i > 0 && i < row.length - 1);
  expect(gaps.length, row.map((r) => `${r.colour}×${r.length}`).join(" ")).toBe(1);
  expect(gaps[0].length).toBeGreaterThanOrEqual(10);
  expect(await violations(page)).toEqual([]);
});

test("a small figure over its threshold says its state in words, not by its icon alone", async ({ page, context }) => {
  const doc = dashboard("standin", "Latency", [
    stat("latency", { x: 0, y: 0, w: 8, h: 6 }, {
      options: { figure: { value: { query: "p50" }, unit: "s" }, also: [{ value: { query: "p95" }, unit: "s", label: "p95", failing_above: 1 }] },
      queries: [
        { id: "p50", kind: "app-series", name: "duration_seconds", fn: "quantile", q: 0.5 },
        { id: "p95", kind: "app-series", name: "duration_seconds", fn: "quantile", q: 0.95 },
      ],
    }),
  ]);
  const { api } = landing(doc, byName({ duration_seconds: (url) => series(url, () => (url.searchParams.get("q") === "0.5" ? 0.073 : 1.46)) }));
  await serve(context, api);
  await open(page, heldAt(1));
  await expect(panel(page, "latency")).toHaveAttribute("data-drawn", "yes");
  await expect(figure(page, "latency/also/0").locator(".state-icon")).toHaveAttribute("data-state", "failing");
  await expect(figure(page, "latency/also/0")).toHaveText("p95 1.46 s failing");
  await expect(figure(page, "latency/also/0")).toMatchAriaSnapshot(`- listitem: p95 1.46 s failing`);
  expect(await violations(page)).toEqual([]);
});

test("a stat's area that adds its series is not drawn while a stream of them was refused", async ({ page, context }) => {
  const doc = dashboard("standin", "Rates", [one("rate", { x: 0, y: 0, w: 8, h: 6 }, "requests_total", { unit: "req/s" }, { area: { query: "q" } })]);
  const why = "the histogram has 300 bounds, more than 200 this answers";
  const { api } = landing(doc, byName({ requests_total: (url) => seriesAnswer(url, [{ labels: { "label.status_code": "200" }, value: () => 3 }], { refused: [{ why }] }) }));
  await serve(context, api);
  await open(page, heldAt(1));
  await expect(panel(page, "rate")).toHaveAttribute("data-drawn", "yes");
  // The figure is a total too: it has no value, and says why.
  await expect(figure(page, "rate/figure")).toHaveText(`a stream of the answer was refused: ${why}`);
  await expect(panel(page, "rate").locator(".stat-area")).toHaveCount(0);
  await expect(panel(page, "rate").locator(".area-why")).toHaveText(`the area's total is not known: a stream of the answer was refused: ${why}`);
  expect(await violations(page)).toEqual([]);
});

test("a stat's area of a count draws nothing before the server's rows begin", async ({ page, context }) => {
  const held = F + 30n * MINUTE;
  const doc = dashboard("standin", "Lines", [stat("lines", { x: 0, y: 0, w: 8, h: 6 }, { options: { figure: { value: { query: "n" } }, area: { query: "n" } }, queries: [{ id: "n", kind: "log-stats", agg: ["count"] }] })]);
  const { api } = landing(doc, (url) => {
    if (url.pathname !== "/v1/app/logs/stats") return undefined;
    const [from, to, step] = [BigInt(url.searchParams.get("from")!), BigInt(url.searchParams.get("to")!), BigInt(Number(url.searchParams.get("step_s")) * 1e9)];
    const buckets: ({ count: number } | null)[] = [];
    // No line in the buckets before the rows the server holds: they are gone, not empty.
    for (let t = from; t <= to; t += step) buckets.push(t < held ? null : { count: 30 });
    return statsAnswer(url, [{ values: { count: 30 * buckets.filter(Boolean).length }, buckets }], { availableFrom: held });
  });
  await serve(context, api);
  await open(page, heldAt(1));
  await expect(panel(page, "lines")).toHaveAttribute("data-drawn", "yes");
  await expect(figure(page, "lines/figure")).toHaveText("30");
  const canvas = panel(page, "lines").locator(".stat-area canvas").first();
  const [width, height] = await canvas.evaluate((c: HTMLCanvasElement) => [c.width, c.height]);
  const distance = (a: string, b: string) => Math.hypot(...[1, 3, 5].map((i) => parseInt(a.slice(i, i + 2), 16) - parseInt(b.slice(i, i + 2), 16)));
  const inked = async (x: number) => (await Promise.all(Array.from({ length: height }, (_, y) => pixel(canvas, x, y)))).filter((p) => p.length === 7 && distance(p, INK) < 60).length;
  // Before the rows begin: no line, not one at 0. After: the line.
  for (const f of [0.1, 0.25, 0.4]) expect(await inked(Math.floor(width * f)), `column at ${f} of the area`).toBe(0);
  expect(await inked(Math.floor(width * 0.75))).toBeGreaterThan(0);
  expect(await violations(page)).toEqual([]);
});

test("a count is written as a whole number, with thousands apart", async ({ page, context }) => {
  const doc = dashboard("standin", "Counts", [
    stat("people", { x: 0, y: 0, w: 8, h: 4 }, {
      options: { figure: { value: { query: "n", field: "count_distinct:attr.client_ip" } }, also: [{ value: { query: "n", field: "count" }, label: "requests" }, { value: { query: "n", field: "avg:attr.size" }, label: "mean size" }] },
      queries: [{ id: "n", kind: "log-stats", agg: ["count_distinct:attr.client_ip", "count", "avg:attr.size"] }],
    }),
  ]);
  const { api } = landing(doc, (url) => (url.pathname === "/v1/app/logs/stats" ? statsAnswer(url, [{ values: { "count_distinct:attr.client_ip": 7, count: 12345, "avg:attr.size": 2.5 } }]) : undefined));
  await serve(context, api);
  await open(page, heldAt(1));
  await expect(panel(page, "people")).toHaveAttribute("data-drawn", "yes");
  await expect(figure(page, "people/figure")).toHaveText("7");
  await expect(figure(page, "people/also/0")).toHaveText("requests 12,345");
  // A number that is not whole keeps its decimals.
  await expect(figure(page, "people/also/1")).toHaveText("mean size 2.50");
  expect(await violations(page)).toEqual([]);
});

test("a following stat stays whole through refreshes: its state, its small figures and its area", async ({ page, context }) => {
  const doc = dashboard("standin", "Latency", [
    stat("latency", { x: 0, y: 0, w: 8, h: 6 }, {
      options: { figure: { value: { query: "p95" }, unit: "s", slow_above: 1 }, also: [{ value: { query: "p50" }, unit: "s", label: "half under" }], area: { query: "p95" } },
      queries: [
        { id: "p95", kind: "app-series", name: "duration_seconds", fn: "quantile", q: 0.95 },
        { id: "p50", kind: "app-series", name: "duration_seconds", fn: "quantile", q: 0.5 },
      ],
    }),
  ]);
  // Each refresh answers new values at a new K.
  let refresh = 0;
  const { world, api } = landing(doc, byName({ duration_seconds: (url) => series(url, (i) => (url.searchParams.get("q") === "0.5" ? [0.073, 0.069, 0.071][refresh] : [1.46, 1.19, 1.31][refresh] + (i % 4) * 0.01)) }));
  await serve(context, api);
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await page.clock.pauseAt(new Date("2027-01-15T09:00:01Z"));
  await open(page, "?view=board&project=standin");
  const text = ["1.46 s", "1.19 s", "1.31 s"];
  const half = ["half under 73 ms", "half under 69 ms", "half under 71 ms"];
  for (refresh = 0; refresh < 3; refresh++) {
    if (refresh > 0) {
      world.end += 1n;
      await page.clock.runFor(30_000);
    }
    await expect(figure(page, "latency/figure")).toHaveText(text[refresh]);
    await expect(panel(page, "latency").locator(".figure-state")).toHaveText("slow, over 1.00 s");
    await expect(figure(page, "latency/also/0")).toHaveText(half[refresh]);
    await expect(figure(page, "latency/also/0")).toBeVisible();
    const [box, small] = await Promise.all([panel(page, "latency").boundingBox(), figure(page, "latency/also/0").boundingBox()]);
    expect(small!.y + small!.height, "the small figure inside its panel").toBeLessThanOrEqual(box!.y + box!.height);
    // The figure stays at the panel's left edge, with no rule beside it.
    const [inner, shown] = await Promise.all([panel(page, "latency").locator(".stat").boundingBox(), figure(page, "latency/figure").boundingBox()]);
    expect(Math.abs(shown!.x - inner!.x), `the figure's left edge after ${refresh} refreshes`).toBeLessThanOrEqual(1);
    await expect(figure(page, "latency/figure")).toHaveCSS("border-left-width", "0px");
    // The area: its line in the figure's tone, and its gradient under it.
    const canvas = panel(page, "latency").locator(".stat-area canvas").first();
    await expect(canvas).toBeVisible();
    const [width, height] = await canvas.evaluate((c: HTMLCanvasElement) => [c.width, c.height]);
    expect(height, "the area's height").toBeGreaterThanOrEqual(28);
    const down = await Promise.all(Array.from({ length: height }, (_, y) => pixel(canvas, Math.floor(width / 2), y)));
    const line = down.indexOf(SLOW);
    expect(line, `a pixel of ${SLOW} down the middle of the area after ${refresh} refreshes: ${down.join(" ")}`).toBeGreaterThanOrEqual(0);
    expect(down[line + 3], "the gradient under the line").not.toBe(PANEL);
  }
  expect(await violations(page)).toEqual([]);
});

test("a panel is never an old answer under a new document", async ({ page, context }) => {
  const stated = (unit: string, slow: number) => dashboard("standin", "Latency", [stat("latency", { x: 0, y: 0, w: 6, h: 4 }, { options: { figure: { value: { query: "p95" }, unit, slow_above: slow } }, queries: [{ id: "p95", kind: "app-series", name: "duration_seconds", fn: "quantile", q: 0.95 }] })]);
  const gate = held();
  const v5 = [1, 2, 3, 4].map(() => stated("s", 1));
  const { world, api } = landing([...v5, stated("s", 1), stated("ms", 2000)], async (url) => {
    if (url.pathname.endsWith("/dashboards/overview") && url.searchParams.get("version") === "6") await gate.until;
    if (url.searchParams.get("name") === "duration_seconds") return series(url, () => 1.46);
    return undefined;
  });
  await serve(context, api);
  await watchPanels(page);
  await open(page, heldAt(5));
  await expect(panel(page, "latency")).toHaveAttribute("data-drawn", "yes");
  await expect(figure(page, "latency/figure")).toHaveText("1.46 s");
  await expect(figure(page, "latency/figure")).toHaveAttribute("data-state", "slow");
  const at5 = await panel(page, "latency").getAttribute("data-snapshot");
  // Version 6, at the same V and K, through the page's history, with no reload.
  const six = heldAt(6);
  await page.evaluate((search) => {
    window.history.pushState(null, "", search);
    window.dispatchEvent(new PopStateEvent("popstate"));
  }, six);
  // While version 6's text is held back, version 5 is shown whole, dimmed, and says what it is of.
  await expect(panel(page, "latency")).not.toHaveAttribute("data-drawn", "yes");
  await expect(panel(page, "latency")).toHaveAttribute("data-snapshot", at5!);
  await expect(panel(page, "latency")).toHaveClass(/held/);
  await expect(panel(page, "latency").locator(".held-line")).toHaveText("Of version 5, V 14:02:11, K 7: an earlier answer, kept until the page's is read.");
  await expect(figure(page, "latency/figure")).toHaveText("1.46 s");
  gate.letGo();
  await expect(panel(page, "latency")).toHaveAttribute("data-drawn", "yes");
  await expect(figure(page, "latency/figure")).toHaveText("1.5 ms");
  await expect(figure(page, "latency/figure")).toHaveAttribute("data-state", "fine");
  await expect(panel(page, "latency").locator(".held-line")).toHaveCount(0);
  // Never version 5's state under version 6's unit.
  for (const s of await seen(page)) expect(s).not.toMatch(/latency\/figure=1\.5 ms@slow/);
  await drawnOnlyAsWanted(page);
  // The two versions ask the same question, once.
  expect(world.asked.filter((a) => a.url.searchParams.get("name") === "duration_seconds")).toHaveLength(1);
  expect(await violations(page)).toEqual([]);
});

test("answers that land in reverse still make whole snapshots", async ({ page, context }) => {
  // Three panels of one question each, and a fourth that reads all three: its snapshot is whole only with all three.
  const all = stat("all", { x: 18, y: 0, w: 6, h: 4 }, { options: { figure: { value: { query: "a" } }, also: [{ value: { query: "b" }, label: "b" }, { value: { query: "c" }, label: "c" }] }, queries: ["a", "b", "c"].map((id) => ({ id, kind: "app-series", name: `m${id}`, fn: "rate" })) });
  const four = (title: string) => dashboard("standin", title, [...["a", "b", "c"].map((id, i) => one(id, { x: i * 6, y: 0, w: 6, h: 4 }, `m${id}`)), all]);
  let holding = false;
  const gates = { text: held(), check: held(), a: held(), b: held(), c: held() };
  const flying = new Set<string>();
  const answered: string[] = [];
  // At the refresh's K each question has its own value: a 1.11, b 2.22, c 3.33. Before it, 4.24.
  const after: Record<string, number> = { ma: 1.11, mb: 2.22, mc: 3.33 };
  const { world, api } = landing(four("Before"), async (url) => {
    const name = url.searchParams.get("name");
    if (holding) {
      if (url.pathname === "/v1/projects/standin/dashboards/overview") await gates.text.until;
      if (url.pathname === "/v1/check/dashboard") await gates.check.until;
      if (name === "ma" || name === "mb" || name === "mc") {
        flying.add(name);
        await gates[name.slice(1) as "a" | "b" | "c"].until;
        answered.push(name);
      }
    }
    if (name?.startsWith("m")) return series(url, () => (url.searchParams.get("k") === "4250" ? after[name] : 4.24));
    return undefined;
  });
  await serve(context, api);
  await watchPanels(page);
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await page.clock.pauseAt(new Date("2027-01-15T09:00:01Z"));
  await open(page, "?view=board&project=standin");
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(4);
  await expect(figure(page, "a/figure")).toHaveText("4.24");
  // A refresh: a new version, at a new K. Its text and its check are let go first.
  world.write("standin", "overview", four("After"), "editor-b");
  world.end = 4250n;
  holding = true;
  await page.clock.runFor(30_000);
  await expect.poll(() => world.of("/v1/projects/standin/dashboards/overview").length).toBe(2);
  gates.text.letGo();
  gates.check.letGo();
  // The three questions of the new K are all in flight before any is answered.
  await expect.poll(() => [...flying].sort()).toEqual(["ma", "mb", "mc"]);
  await expect(page.locator(".board")).toHaveAttribute("aria-label", "After");
  const drawn = (id: string) => panel(page, id);
  // c first: c is drawn at the new K; a, b and the panel of all three are held whole at the old.
  gates.c.letGo();
  await expect(figure(page, "c/figure")).toHaveText("3.33");
  await expect(drawn("c")).toHaveAttribute("data-drawn", "yes");
  for (const id of ["a", "b", "all"]) await expect(drawn(id)).toHaveClass(/held/);
  await expect(figure(page, "all/figure")).toHaveText("4.24");
  await expect(figure(page, "all/also/1")).toHaveText("c 4.24");
  await drawnOnlyAsWanted(page);
  // Then b.
  gates.b.letGo();
  await expect(figure(page, "b/figure")).toHaveText("2.22");
  await expect(drawn("b")).toHaveAttribute("data-drawn", "yes");
  for (const id of ["a", "all"]) await expect(drawn(id)).toHaveClass(/held/);
  await expect(figure(page, "all/also/0")).toHaveText("b 4.24");
  await drawnOnlyAsWanted(page);
  // Then a: the panel of all three is whole at last, every figure of the new K.
  gates.a.letGo();
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(4);
  await expect(figure(page, "a/figure")).toHaveText("1.11");
  await expect(figure(page, "all/figure")).toHaveText("1.11");
  await expect(figure(page, "all/also/0")).toHaveText("b 2.22");
  await expect(figure(page, "all/also/1")).toHaveText("c 3.33");
  // The three answers were sent in reverse.
  expect(answered).toEqual(["mc", "mb", "ma"]);
  await drawnOnlyAsWanted(page);
  // Never a figure of the new K beside one of the old in the panel of all three.
  for (const s of await seen(page)) if (s.startsWith("all|")) expect(s).not.toMatch(/all\/figure=4\.24.*(2\.22|3\.33)|all\/figure=1\.11.*4\.24/);
  expect(await violations(page)).toEqual([]);
});

test("an answer that ignores its cancelling is dropped", async ({ page, context }) => {
  let late = 0;
  const { api } = landing(dashboard("standin", "Late", [one("rate", { x: 0, y: 0, w: 6, h: 4 }, "requests_total")]), async (url) => {
    if (url.searchParams.get("name") !== "requests_total") return undefined;
    const from = BigInt(url.searchParams.get("from")!);
    // The first range's question is answered a second late, cancelled or not.
    if (from === F) {
      await new Promise((r) => setTimeout(r, 1000));
      late += 1;
      return series(url, () => 1.11);
    }
    return series(url, () => 2.22);
  });
  await serve(context, api);
  await watchPanels(page);
  await open(page, heldAt(1));
  await expect(panel(page, "rate")).toHaveAttribute("aria-busy", "true");
  // Another range while the question flies: z widens it.
  await page.keyboard.press("z");
  await expect(figure(page, "rate/figure")).toHaveText("2.22");
  await expect.poll(() => late).toBe(1);
  await page.waitForTimeout(300);
  await expect(figure(page, "rate/figure")).toHaveText("2.22");
  for (const s of await seen(page)) expect(s).not.toContain("1.11");
  expect(await violations(page)).toEqual([]);
});

test("the K shown is the K answered", async ({ page, context }) => {
  const doc = dashboard("standin", "K", [one("other-k", { x: 0, y: 0, w: 6, h: 4 }, "kk"), one("other-version", { x: 6, y: 0, w: 6, h: 4 }, "vv"), one("fine", { x: 12, y: 0, w: 6, h: 4 }, "ok")]);
  const { world, api } = landing(
    doc,
    byName({
      kk: (url) => series(url, () => 3, { k: 11n }),
      vv: (url) => series(url, () => 3, { version: 1n }),
      ok: (url) => series(url, () => 3),
    }),
  );
  world.end = 10n;
  await serve(context, api);
  await open(page, heldAt(1, { k: 10 }));
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(3);
  await expect(figure(page, "other-k/figure")).toHaveText("This answer is of K 11, not the page's K 10, so it is not shown.");
  await expect(figure(page, "other-version/figure")).toHaveText("This answer is of version 1 of the project, not the page's version 2, so it is not shown.");
  await expect(figure(page, "fine/figure")).toHaveText("3");
  for (const id of ["other-k", "other-version"]) await expect(figure(page, `${id}/figure`)).not.toHaveAttribute("data-value");

  // A held link past the log's end, while rows arrive: every question asks at the K resolved once.
  const { world: second, api: moving } = landing(doc, async (url) => {
    if (!data({ url })) return undefined;
    second.end = 12n;
    return series(url, () => 3);
  });
  second.end = 10n;
  await context.unrouteAll();
  await serve(context, moving);
  await open(page, heldAt(1, { k: 4242 }));
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(3);
  const asked = second.asked.filter(data);
  expect(asked).toHaveLength(3);
  for (const a of asked) expect(a.url.searchParams.get("k")).toBe("10");
  expect(new URL(page.url()).searchParams.get("k")).toBe("10");
  expect(await violations(page)).toEqual([]);
});

test("a figure is never shown under a V it does not answer", async ({ page, context }) => {
  // Steps 15 s apart, the last at V; each step's value is its index over 100.
  let shape: "plain" | "short" | "null" = "plain";
  const { api } = landing(dashboard("standin", "V", [one("rate", { x: 0, y: 0, w: 6, h: 4 }, "requests_total")]), (url) => {
    if (url.searchParams.get("name") !== "requests_total") return undefined;
    const steps: bigint[] = [];
    for (let t = F; t <= V; t += 15n * SECOND) steps.push(t);
    if (shape === "null") return series(url, (i) => (i === steps.length - 1 ? null : i === steps.length - 2 ? 0.3 : 1), { steps });
    return series(url, (i) => i / 100, { steps });
  });
  await serve(context, api);
  // V on the last step: its value.
  await open(page, heldAt(1));
  await expect(figure(page, "rate/figure")).toHaveText("2.40");
  // One nanosecond before: the step before.
  await open(page, heldAt(1, { v: V - 1n }));
  await expect(figure(page, "rate/figure")).toHaveText("2.39");
  // A step after the last, in a range that reaches it: the answer has nothing of V.
  await open(page, heldAt(1, { from: F + 15n * SECOND, to: V + 15n * SECOND }));
  await expect(figure(page, "rate/figure")).toHaveText("V is outside the times this answer has");
  await expect(figure(page, "rate/figure")).not.toHaveAttribute("data-value");
  // V's step has no value, the one before has 0.3: no value, never the step before's.
  shape = "null";
  await open(page, heldAt(1));
  await expect(figure(page, "rate/figure")).toHaveText("no value at V's step");
  await expect(panel(page, "rate")).not.toContainText("0.30");
  expect(await violations(page)).toEqual([]);
});

test("a dashboard drawn after its project changed draws what resolves", async ({ page, context }) => {
  const doc = dashboard("standin", "Moved", [one("a", { x: 0, y: 0, w: 6, h: 4 }, "first"), stat("b", { x: 6, y: 0, w: 6, h: 4 }, { options: { figure: { value: { query: "q" } } }, queries: [{ id: "q", kind: "app-series", name: "second", fn: "rate", part: "web" }] }), one("c", { x: 12, y: 0, w: 6, h: 4 }, "third")]);
  const { world, api } = landing(doc);
  world.check = () => [{ at: "/panels/1/queries/0/part", why: "no part web in project standin" }];
  await serve(context, api);
  await open(page, heldAt(1));
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(3);
  expect(world.asked.filter(data).map((a) => a.url.searchParams.get("name"))).toEqual(["first", "third"]);
  await expect(figure(page, "b/figure")).toHaveText("no part web in project standin");
  await expect(figure(page, "a/figure")).toHaveText("2");
  await expect(figure(page, "c/figure")).toHaveText("2");
  expect(await violations(page)).toEqual([]);
});

test("one question wanted twice is asked once, and outlives one of its panels", async ({ page, context }) => {
  const both = dashboard("standin", "Both", [one("a", { x: 0, y: 0, w: 6, h: 4 }, "shared"), one("b", { x: 6, y: 0, w: 6, h: 4 }, "shared")]);
  const gate = held();
  let hold = false;
  const failed: string[] = [];
  const { world, api } = landing(both, async (url) => {
    if (url.searchParams.get("name") !== "shared") return undefined;
    if (hold) await gate.until;
    return series(url, () => 5);
  });
  await serve(context, api);
  page.on("requestfailed", (r: Request) => failed.push(r.url()));
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await page.clock.pauseAt(new Date("2027-01-15T09:00:01Z"));
  await open(page, "?view=board&project=standin");
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(2);
  expect(world.asked.filter(data)).toHaveLength(1);
  // A new range: one question again, for both, held in flight.
  hold = true;
  await page.getByTestId("shown-range").click();
  await page.getByRole("group", { name: "Range" }).getByRole("button", { name: "15 min" }).click();
  await expect.poll(() => world.asked.filter(data).length).toBe(2);
  // While it flies, a refresh brings a version without b, at the same K.
  world.write("standin", "overview", dashboard("standin", "One", [one("a", { x: 0, y: 0, w: 6, h: 4 }, "shared")]), "editor-b");
  await page.clock.runFor(30_000);
  await expect(panel(page, "b")).toHaveCount(0);
  gate.letGo();
  await expect(panel(page, "a")).toHaveAttribute("data-drawn", "yes");
  expect(world.asked.filter(data)).toHaveLength(2);
  expect(failed.filter((u) => u.includes("/v1/app/"))).toEqual([]);
  expect(await violations(page)).toEqual([]);
});

test("an earlier snapshot is kept, dimmed, with what it is of", async ({ page, context }) => {
  const gate = held();
  const { world, api } = landing(dashboard("standin", "Kept", [one("rate", { x: 0, y: 0, w: 6, h: 4 }, "requests_total")]), async (url) => {
    if (url.searchParams.get("name") !== "requests_total") return undefined;
    if (url.searchParams.get("k") === "4250") await gate.until;
    return series(url, () => Number(url.searchParams.get("k")) / 1000);
  });
  await serve(context, api);
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await page.clock.pauseAt(new Date("2027-01-15T09:00:01Z"));
  await open(page, "?view=board&project=standin");
  await expect(figure(page, "rate/figure")).toHaveText("4.24");
  world.end = 4250n;
  world.clock = () => ({ v: END + 30n * SECOND, basis: "hosts", hosts_last_scan_ns: END + 30n * SECOND });
  await page.clock.runFor(30_000);
  await expect(page.getByTestId("shown-k")).toHaveText("K 4,250");
  await expect(panel(page, "rate")).toHaveClass(/held/);
  await expect(panel(page, "rate")).not.toHaveAttribute("data-drawn", "yes");
  await expect(panel(page, "rate").locator(".held-line")).toHaveText("Of version 1, V 09:00:00, K 4,242: an earlier answer, kept until the page's is read.");
  await expect(figure(page, "rate/figure")).toHaveText("4.24");
  gate.letGo();
  await expect(panel(page, "rate")).toHaveAttribute("data-drawn", "yes");
  await expect(panel(page, "rate")).not.toHaveClass(/held/);
  await expect(figure(page, "rate/figure")).toHaveText("4.25");
  await expect(panel(page, "rate").locator(".held-line")).toHaveCount(0);
  expect(await violations(page)).toEqual([]);
});

/** The board's work: in flight, waiting, answers kept, and their bytes. */
async function work(page: Page): Promise<number[]> {
  // Before the board has its asker, it says nothing of its work yet: a poll then reads again.
  return ((await page.locator(".board").getAttribute("data-work")) ?? "").split("/").map(Number);
}

test("the board stays within its bounds: 12 in flight, 256 waiting", async ({ page, context }) => {
  // 100 panels of three questions each: 300 distinct.
  const panels = Array.from({ length: 100 }, (_, i) =>
    stat(`p${i}`, { x: (i % 4) * 6, y: Math.floor(i / 4) * 2, w: 6, h: 2 }, {
      options: { figure: { value: { query: "a" } }, also: [{ value: { query: "b" }, label: "b" }, { value: { query: "c" }, label: "c" }] },
      queries: ["a", "b", "c"].map((id) => ({ id, kind: "app-series", name: `m${i}${id}`, fn: "rate" })),
    }),
  );
  let flying = 0;
  let most = 0;
  const { world, api } = landing(dashboard("standin", "Many", panels), async (url) => {
    if (url.pathname !== "/v1/app/series") return undefined;
    flying += 1;
    most = Math.max(most, flying);
    await new Promise((r) => setTimeout(r, 15));
    flying -= 1;
    return series(url, () => 1);
  });
  await serve(context, api);
  await open(page, heldAt(1));
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(100, { timeout: 15_000 });
  await expect.poll(() => work(page)).toEqual([0, 0, 256, expect.any(Number)]);
  expect(most).toBeLessThanOrEqual(12);
  expect(world.asked.filter(data)).toHaveLength(256);
  // The last 44 in grid order found no room, and say so where their figures would be.
  await expect(page.locator("[data-figure]", { hasText: "This dashboard asks more than 256 questions at once: this one was not asked." })).toHaveCount(44);
  await expect(figure(page, "p85/figure")).toHaveText("1");
  await expect(figure(page, "p85/also/0")).toContainText("This dashboard asks more than 256 questions at once");
  expect(await violations(page)).toEqual([]);
});

test("a refresh drops the questions of the refresh before it from the queue", async ({ page, context }) => {
  const panels = Array.from({ length: 70 }, (_, i) => stat(`p${i}`, { x: (i % 4) * 6, y: Math.floor(i / 4) * 2, w: 6, h: 2 }, { options: { figure: { value: { query: "a" } } }, queries: ["a", "b", "c"].map((id) => ({ id, kind: "app-series", name: `m${i}${id}`, fn: "rate" })) }));
  const never = held();
  const { world, api } = landing(dashboard("standin", "Queue", panels), async (url) => {
    if (url.pathname !== "/v1/app/series") return undefined;
    // The first refresh's questions are never answered.
    if (url.searchParams.get("k") === "4242") await never.until;
    return series(url, () => 1);
  });
  await serve(context, api);
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await page.clock.pauseAt(new Date("2027-01-15T09:00:01Z"));
  await open(page, "?view=board&project=standin");
  // 12 in flight, and the other 198 wait.
  await expect.poll(() => work(page)).toEqual([12, 198, 0, 0]);
  const before = world.asked.filter(data).length;
  expect(before).toBe(12);
  world.end = 4250n;
  await page.clock.runFor(30_000);
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(70, { timeout: 15_000 });
  // None of the first refresh's was asked after the refresh.
  expect(world.asked.filter(data).filter((a) => a.url.searchParams.get("k") === "4242")).toHaveLength(before);
  expect(world.asked.filter(data).filter((a) => a.url.searchParams.get("k") === "4250")).toHaveLength(210);
  never.letGo();
  expect(await violations(page)).toEqual([]);
});

test("answers kept stay within 256 and 64 MiB, and leaving the board lets them all go", async ({ page, context }) => {
  // Six panels, each its own question, each answer about 256 KiB: 50 ranges ask 300 of them, 75 MiB.
  const pad = "x".repeat(256 * 1024);
  const panels = Array.from({ length: 6 }, (_, i) => one(`p${i}`, { x: (i % 3) * 8, y: Math.floor(i / 3) * 4, w: 8, h: 4 }, `m${i}`, {}, i === 0 ? { area: { query: "q" } } : {}));
  const { world, api } = landing(dashboard("standin", "Kept", panels), (url) => (url.pathname === "/v1/app/series" ? { ...series(url, () => 1), pad } : undefined));
  await serve(context, api);
  await open(page, heldAt(1));
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(6);
  let last = "";
  for (let n = 1; n <= 50; n++) {
    last = heldAt(1, { from: F - BigInt(n) * MINUTE, to: V - BigInt(n) * MINUTE });
    await page.evaluate((search) => {
      window.history.pushState(null, "", search);
      window.dispatchEvent(new PopStateEvent("popstate"));
    }, last);
    await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(6);
    const [, , kept, bytes] = await work(page);
    expect(kept).toBeLessThanOrEqual(256);
    expect(bytes).toBeLessThanOrEqual(64 * 1024 * 1024);
  }
  const [, , kept] = await work(page);
  expect(kept).toBeGreaterThanOrEqual(6);
  expect(kept).toBeLessThan(306);
  expect(world.asked.filter(data)).toHaveLength(306);
  await expect(page.locator("canvas")).toHaveCount(1);
  // Leaving for Explore: no chart of the board is left, and nothing it kept.
  await page.getByTestId("project").click();
  await page.getByRole("navigation", { name: "Explore" }).getByRole("link", { name: "Logs" }).click();
  await expect(page.getByRole("main", { name: "Logs" })).toBeVisible();
  await expect(page.locator("canvas")).toHaveCount(0);
  await expect(page.locator("[data-panel]")).toHaveCount(0);
  // Back on the board, its questions are asked again: nothing was kept.
  await page.goBack();
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(6);
  expect(world.of("/v1/app/series")).toHaveLength(312);
  expect(await violations(page)).toEqual([]);
});

test("a following page shows a version saved elsewhere", async ({ page, context }) => {
  const { world, api } = landing(dashboard("standin", "Before", [one("rate", { x: 0, y: 0, w: 6, h: 4 }, "requests_total")]));
  await serve(context, api);
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await page.clock.pauseAt(new Date("2027-01-15T09:00:01Z"));
  await open(page, "?view=board&project=standin");
  await expect(page.locator(".board")).toHaveAttribute("aria-label", "Before");
  const v = world.write("standin", "overview", dashboard("standin", "After", [one("rate", { x: 0, y: 0, w: 6, h: 4 }, "requests_total")]), "editor-b");
  expect(v).toBe(2n);
  await page.clock.runFor(30_000);
  await expect(page.locator(".board")).toHaveAttribute("aria-label", "After");
  await expect(page.getByTestId("version")).toHaveText("v2");
  const at = world.head("standin", "overview").at_ns;
  const hhmmss = new Date(Number(at / 1_000_000n)).toISOString().slice(11, 19);
  await expect(page.getByRole("status").filter({ hasText: "saved by" })).toHaveText(`Version 2 was saved by editor-b at ${hhmmss}.`);
  expect(world.of("/v1/projects/standin/dashboards/overview/versions").map((a) => a.url.search)).toEqual(["?before=3&limit=1"]);
  expect(await violations(page)).toEqual([]);
});

test.describe("the server's refusals are said in its words", () => {
  const doc = dashboard("standin", "Refused", [one("rate", { x: 0, y: 0, w: 6, h: 4 }, "requests_total")]);
  /** No figure shows a number. */
  async function noNumber(page: Page) {
    await expect(page.locator("[data-figure][data-value]")).toHaveCount(0);
  }

  test("a query refused with 400", async ({ page, context }) => {
    const { api } = landing(doc, byName({ requests_total: () => new Status(400, "fn=rate needs a counter: requests_total is a gauge") }));
    await serve(context, api);
    await open(page, heldAt(1));
    await expect(figure(page, "rate/figure")).toHaveText("fn=rate needs a counter: requests_total is a gauge");
    await noNumber(page);
    expect(await violations(page)).toEqual([]);
  });

  test("a busy server", async ({ page, context }) => {
    const { api } = landing(doc, byName({ requests_total: () => new Status(503, "too many questions at once: ask again") }));
    await serve(context, api);
    await open(page, heldAt(1));
    await expect(figure(page, "rate/figure")).toHaveText("The server is busy: too many questions at once: ask again");
    await noNumber(page);
  });

  test("a check that fails draws the board as stored", async ({ page, context }) => {
    const { world, api } = landing(doc);
    world.check = () => new Status(500, "the check could not be made");
    await serve(context, api);
    await open(page, heldAt(1));
    await expect(page.getByText("Drawn as stored: the document could not be checked: the check could not be made")).toBeVisible();
    await expect(figure(page, "rate/figure")).toHaveText("2");
    expect(world.asked.filter(data)).toHaveLength(1);
  });

  test("a lost token", async ({ page, context }) => {
    const { world, api } = landing(doc);
    world.check = () => new Status(401, "the API answers only with its token, in a header `Authorization: Bearer TOKEN`");
    await serve(context, api);
    await open(page, heldAt(1));
    await expect(page.getByRole("alert")).toHaveText("The server did not take this page's token. Run infr-server ui-link again and open the new address.");
    await page.waitForTimeout(200);
    expect(world.asked.filter(data)).toEqual([]);
    await expect(page.locator("[data-panel]")).toHaveCount(0);
  });

  test("a dashboard removed while it is open", async ({ page, context }) => {
    const { world, api } = landing(doc);
    await serve(context, api);
    await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
    await page.clock.pauseAt(new Date("2027-01-15T09:00:01Z"));
    await open(page, "?view=board&project=standin&dash=overview");
    await expect(panel(page, "rate")).toHaveAttribute("data-drawn", "yes");
    world.remove("standin", "overview", "editor-b");
    await page.clock.runFor(30_000);
    await expect(page.getByRole("alert")).toHaveText("the dashboard overview was removed at version 2");
    await expect(page.locator("[data-panel]")).toHaveCount(0);
    // Its history is offered: the version before the removal.
    await page.getByRole("button", { name: "Open version 1, the last before it was removed" }).click();
    await expect(panel(page, "rate")).toHaveAttribute("data-drawn", "yes");
    expect(new URL(page.url()).searchParams.get("dv")).toBe("1");
  });

  test("a network that is gone", async ({ page, context }) => {
    const { api } = landing(doc, byName({ requests_total: () => new Gone() }));
    await serve(context, api);
    await open(page, heldAt(1));
    await expect(figure(page, "rate/figure")).toHaveText("The server could not be reached.");
    await noNumber(page);
  });
});

test("a dashboard with no panels says how to add one", async ({ page, context }) => {
  const { api } = landing(dashboard("standin", "Empty"));
  await serve(context, api);
  await open(page, heldAt(1));
  await expect(page.locator(".board")).toContainText("This dashboard has no panels yet. Add one with + Panel, or write the document in { } JSON.");
  expect(await violations(page)).toEqual([]);
});
