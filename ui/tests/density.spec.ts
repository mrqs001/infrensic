import { expect, test, type Page } from "@playwright/test";
import { boards, dashboard, mapAnswer, partState, seriesAnswer, statsAnswer } from "./boards";
import { HOUR, SECOND, open, serve, type Answerer } from "./mock";

// What a panel shows fills the panel. A plot (a timeseries, a stat's area, a ring, a map) takes
// all the height its panel's body has left after the head, the figure and the legend, at any
// panel height. A list (bars, health tiles, the busiest places) spaces its rows through the room
// it has, up to a largest row; then its bars thicken to their limit; the rest stays empty. A lone
// figure is sized to its panel, within a smallest and a largest size.
test.use({ timezoneId: "UTC" });

const V = 1_800_000_000_000_000_000n + 21_731n * SECOND;
const F = V - HOUR;
const heldAt = `?view=board&project=standin&dash=overview&dv=1&pv=2&from=${F}&to=${V}&v=${V}&k=7`;

/** A grid row and its gap, in px: a panel h rows tall is h * 30 + (h - 1) * 12. */
const ROW = 42;
/** The largest a list's row grows to, and the thickest its bar. */
const LARGEST_ROW = 32;
const THICKEST_BAR = 12;
const LARGEST_TILE = 44;
const FIGURE = { smallest: 30, largest: 72 };

const wave = (i: number, k = 0) => Math.sin((i + k) / 9) * 0.6 + Math.cos((i + k * 3) / 23) * 0.4;
const ROUTES = ["/api/search", "/lab/{slug}", "/api/orders", "/customers/{id}", "/", "/api/autocomplete"];

const answers: Answerer = (url) => {
  const q = url.searchParams;
  const wh = q.getAll("where").join(" ");
  if (url.pathname === "/v1/enrichers") return { geo: { file: "x", kind: "DBIP-City-Lite", built: "2026-11-01", credit: { text: "IP Geolocation by DB-IP", link: "https://db-ip.com" }, rows: 3 }, user_agent: {} };
  if (url.pathname === "/v1/graph") return mapAnswer(url, [partState("web", "workload", "running"), partState("store", "workload", "running")]);
  if (url.pathname === "/v1/app/series") {
    const name = q.get("name") ?? "";
    if (name.includes("duration")) {
      if (q.getAll("by").length > 0) return seriesAnswer(url, ROUTES.map((r, j) => ({ labels: { "label.route": r }, value: (i: number) => [1.4, 0.9, 0.5, 0.32, 0.12, 0.08][j] * (1 + wave(i, j * 5) * 0.25) })));
      return seriesAnswer(url, [{ value: (i) => (q.get("q") === "0.5" ? 0.073 : 1.25 + wave(i) * 0.25) }]);
    }
    if (wh.includes("=~5")) return seriesAnswer(url, [{ value: (i) => 0.6 * (1 + wave(i, 4) * 0.3) }]);
    if (wh.includes("!~5")) return seriesAnswer(url, [{ value: (i) => 5.77 * (1 + wave(i) * 0.12) }]);
    return seriesAnswer(url, [{ value: (i) => 6.4 * (1 + wave(i) * 0.12) }]);
  }
  if (url.pathname === "/v1/app/logs/stats") {
    const agg = q.getAll("agg")[0];
    const by = q.getAll("by")[0];
    if (by === "attr.route") return statsAnswer(url, ROUTES.map((r, j) => ({ by: { "attr.route": r }, values: { [agg]: [9120, 6120, 3020, 2210, 980, 410][j] } })));
    if (by?.includes("country")) return statsAnswer(url, [["PT", 1820], ["BR", 410], ["ES", 160], ["FR", 72], ["GB", 41], ["", 12]].map(([c, v]) => ({ by: { [by]: String(c) }, values: { count: Number(v) } })));
    return statsAnswer(url, [{ values: { [agg]: 214 } }]);
  }
  return undefined;
};

const rate = { id: "rate", kind: "app-series", name: "requests_total", fn: "rate" };
const answered = { id: "answered", kind: "app-series", name: "requests_total", fn: "rate", where: ["label.status_code!~5.."] };
const failed = { id: "failed", kind: "app-series", name: "requests_total", fn: "rate", where: ["label.status_code=~5.."] };
const p95 = { id: "p95", kind: "app-series", name: "request_duration_seconds", fn: "quantile", q: 0.95 };
const p50 = { id: "p50", kind: "app-series", name: "request_duration_seconds", fn: "quantile", q: 0.5 };
const share = { value: { ratio: ["failed", "rate"] }, unit: "%", failing_above: 0.05 };

/** Each kind of panel, without its place: it is drawn twice, 5 rows tall and 8. */
const KINDS: Record<string, { type: string; options: unknown; queries: unknown[] }> = {
  answered: { type: "timeseries", options: { unit: "req/s", series: [{ query: "answered", label: "answered", state: "fine" }, { query: "failed", label: "failed", state: "failing" }] }, queries: [answered, failed] },
  "by-route": { type: "timeseries", options: { unit: "s" }, queries: [{ ...p95, by: ["label.route"] }] },
  requests: { type: "stat", options: { figure: { value: { query: "rate" }, unit: "req/s", tone: "traffic" }, area: { query: "rate" } }, queries: [rate] },
  latency: { type: "stat", options: { figure: { value: { query: "p95" }, unit: "s", slow_above: 1 }, also: [{ value: { query: "p50" }, unit: "s", label: "half under" }], area: { query: "p95" } }, queries: [p95, p50] },
  failed: { type: "ring", options: { figure: share, of: 1 }, queries: [failed, rate] },
  places: { type: "geo", options: { by: "country", unit: "requests" }, queries: [{ id: "countries", kind: "log-stats", by: ["attr.geo.country.iso_code"], agg: ["count"], sort: "count:desc", limit: 250 }] },
  routes: { type: "bars", options: { limit: 6, tone: "traffic" }, queries: [{ id: "q", kind: "log-stats", by: ["attr.route"], agg: ["count"], sort: "count:desc", limit: 20 }] },
  parts: { type: "health", options: { tiles: [{ part: "web", figures: [share] }, { part: "store", figures: [share] }] }, queries: [failed, rate] },
  people: { type: "stat", options: { figure: { value: { query: "clients" }, tone: "traffic" } }, queries: [{ id: "clients", kind: "log-stats", agg: ["count_distinct:attr.client_ip"] }] },
};
const SHORT = 5;
const TALL = 8;
const panels = Object.entries(KINDS).flatMap(([id, k], i) => [
  { id: `${id}-${SHORT}`, title: id, grid: { x: 0, y: i * TALL, w: 12, h: SHORT }, ...k },
  { id: `${id}-${TALL}`, title: id, grid: { x: 12, y: i * TALL, w: 12, h: TALL }, ...k },
]);

async function landing(page: Page, context: Parameters<typeof serve>[0]) {
  const { api } = boards({ dashboards: { standin: { overview: [dashboard("standin", "Room", panels)] } } }, answers);
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: Object.keys(KINDS).length * TALL * ROW + 300 });
  await open(page, heldAt);
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(panels.length, { timeout: 15000 });
  // The canvases are drawn at the box they are given: wait for the last resize to settle.
  await page.waitForTimeout(400);
}

interface Room {
  /** The plot's height, and the room its panel's body has left for it: the body's height less everything beside the plot. */
  plot: number;
  room: number;
  /** The body's bottom less the lowest thing drawn in it. */
  under: number;
}

/** The plot of a panel, and the room it has: at each column it sits in, what is beside it is taken off. */
function roomOf(page: Page, id: string, plot: string): Promise<Room> {
  return page.evaluate(
    ([id, plot]) => {
      const frame = document.querySelector(`[data-panel="${id}"]`)!;
      const body = frame.querySelector(".panel-body") as HTMLElement;
      const el = frame.querySelector(plot) as HTMLElement;
      const outer = (e: Element) => {
        const s = getComputedStyle(e);
        if (s.display === "none" || s.position === "absolute" || s.position === "fixed") return 0;
        return e.getBoundingClientRect().height + parseFloat(s.marginTop) + parseFloat(s.marginBottom);
      };
      let beside = 0;
      for (let at: HTMLElement = el; at !== body; at = at.parentElement!) {
        const parent = at.parentElement!;
        const s = getComputedStyle(parent);
        const column = (s.display === "flex" && s.flexDirection === "column") || s.display === "block";
        if (!column) continue;
        const gap = parseFloat(s.rowGap) || 0;
        const shown = [...parent.children].filter((c) => outer(c) > 0);
        beside += shown.filter((c) => c !== at).reduce((sum, c) => sum + outer(c), 0) + gap * Math.max(0, shown.length - 1);
        // Its own margin is the gap to what is beside it; at the body's edge it is room lost.
        const own = getComputedStyle(at);
        const place = shown.indexOf(at);
        if (place > 0) beside += parseFloat(own.marginTop);
        if (place >= 0 && place < shown.length - 1) beside += parseFloat(own.marginBottom);
      }
      const s = getComputedStyle(body);
      const inner = body.getBoundingClientRect().height - parseFloat(s.paddingTop) - parseFloat(s.paddingBottom);
      const lowest = Math.max(...[...body.querySelectorAll("*")].filter((e) => getComputedStyle(e).position !== "absolute" && e.getBoundingClientRect().height > 0).map((e) => e.getBoundingClientRect().bottom));
      return { plot: el.getBoundingClientRect().height, room: inner - beside, under: body.getBoundingClientRect().bottom - parseFloat(s.paddingBottom) - lowest };
    },
    [id, plot] as const,
  );
}

test("a plot takes all the height its panel has left, at any panel height", async ({ page, context }) => {
  await landing(page, context);
  const plots: [string, string][] = [
    ["answered", ".chart-plot"],
    ["by-route", ".chart-plot"],
    ["requests", ".stat-area"],
    ["latency", ".stat-area"],
    ["failed", ".ring-dial"],
    ["places", ".geo-map"],
  ];
  for (const [id, plot] of plots) {
    const [short, tall] = [await roomOf(page, `${id}-${SHORT}`, plot), await roomOf(page, `${id}-${TALL}`, plot)];
    for (const [h, r] of [[SHORT, short], [TALL, tall]] as const) {
      expect(Math.abs(r.plot - r.room), `${id} at ${h} rows: its plot is ${r.plot} px of ${r.room}`).toBeLessThanOrEqual(2);
      expect(r.under, `${id} at ${h} rows: nothing is drawn in the body's last ${r.under} px`).toBeLessThanOrEqual(2);
    }
    // Three rows more of panel are three rows more of plot.
    expect(Math.abs(tall.plot - short.plot - (TALL - SHORT) * ROW), `${id}: its plot grew ${tall.plot - short.plot} px`).toBeLessThanOrEqual(2);
  }
  // The ring is as large as its dial lets it be: three rows more of panel, three rows more of radius.
  const radius = async (id: string) => Number((await page.locator(`[data-panel="${id}"] [data-arc]`).getAttribute("data-arc"))!.split(",")[2]);
  expect(Math.abs((await radius(`failed-${TALL}`)) - (await radius(`failed-${SHORT}`)) - (TALL - SHORT) * ROW)).toBeLessThanOrEqual(2);
});

/** Each row of a list, its top, its bottom and its bar's thickness, and the list's body's bottom. */
function rowsOf(page: Page, id: string, row: string, bar: string) {
  return page.evaluate(
    ([id, row, bar]) => {
      const frame = document.querySelector(`[data-panel="${id}"]`)!;
      const body = frame.querySelector(".panel-body")!.getBoundingClientRect();
      const rows = [...frame.querySelectorAll(row)].map((r) => {
        const b = r.getBoundingClientRect();
        const t = r.querySelector(bar)?.getBoundingClientRect();
        return { top: b.top, bottom: b.bottom, height: b.height, bar: t ? t.height : 0 };
      });
      return { top: body.top, bottom: body.bottom, rows };
    },
    [id, row, bar] as const,
  );
}

test("a list spaces its rows through its room, up to a largest row, and thickens its bars", async ({ page, context }) => {
  await landing(page, context);
  for (const h of [SHORT, TALL]) {
    const { bottom, rows } = await rowsOf(page, `routes-${h}`, ".bar", ".bar-track");
    expect(rows).toHaveLength(6);
    const last = rows[rows.length - 1];
    // The rows reach the body's foot, or each is as tall as a row grows.
    if (rows.every((r) => Math.abs(r.height - LARGEST_ROW) <= 1)) expect(bottom - last.bottom, `routes at ${h} rows`).toBeGreaterThanOrEqual(0);
    else expect(Math.abs(bottom - last.bottom), `routes at ${h} rows: its rows end ${bottom - last.bottom} px over the body's foot`).toBeLessThanOrEqual(2);
    // Rows evenly spaced, the bars of one thickness, thicker with the room, to their limit.
    for (const r of rows) expect(Math.abs(r.height - rows[0].height)).toBeLessThanOrEqual(1);
    expect(rows[0].bar).toBeGreaterThan(8);
    expect(rows[0].bar).toBeLessThanOrEqual(THICKEST_BAR);
  }
  const [short, tall] = [await rowsOf(page, `routes-${SHORT}`, ".bar", ".bar-track"), await rowsOf(page, `routes-${TALL}`, ".bar", ".bar-track")];
  expect(tall.rows[0].height).toBe(LARGEST_ROW);
  expect(tall.rows[0].bar).toBe(THICKEST_BAR);
  expect(short.rows[0].height).toBeGreaterThan(22);

  // The busiest places, likewise, beside the map.
  for (const h of [SHORT, TALL]) {
    const { rows } = await rowsOf(page, `places-${h}`, ".places li", ".place-bar");
    expect(rows).toHaveLength(5);
    for (const r of rows) expect(r.height, `a place at ${h} rows`).toBeGreaterThan(22);
    for (const r of rows) expect(r.height).toBeLessThanOrEqual(LARGEST_ROW);
    expect(rows[0].bar).toBeGreaterThan(8);
  }
  expect((await rowsOf(page, `places-${TALL}`, ".places li", ".place-bar")).rows[0].bar).toBe(THICKEST_BAR);

  // Health tiles grow to the room they have, to their largest.
  for (const h of [SHORT, TALL]) {
    const { rows } = await rowsOf(page, `parts-${h}`, ".health-tile", ".tile-name");
    expect(rows).toHaveLength(2);
    for (const r of rows) expect(r.height, `a tile at ${h} rows`).toBe(LARGEST_TILE);
  }
});

test("a lone figure is sized to its panel, within a smallest and a largest size", async ({ page, context }) => {
  await landing(page, context);
  const sizeOf = (id: string) =>
    page.locator(`[data-panel="${id}"] .figure`).evaluate((e) => ({ size: parseFloat(getComputedStyle(e).fontSize), cut: e.scrollWidth > e.clientWidth, bottom: e.getBoundingClientRect().bottom, body: e.closest(".panel-body")!.getBoundingClientRect().bottom }));
  const [short, tall] = [await sizeOf(`people-${SHORT}`), await sizeOf(`people-${TALL}`)];
  expect(short.size).toBeGreaterThan(FIGURE.smallest);
  expect(tall.size).toBeGreaterThanOrEqual(short.size);
  expect(tall.size).toBeLessThanOrEqual(FIGURE.largest);
  for (const f of [short, tall]) {
    expect(f.cut).toBe(false);
    expect(f.bottom).toBeLessThanOrEqual(f.body);
  }
  // A figure with an area keeps the size that reads at a glance.
  expect(await page.locator(`[data-panel="requests-${TALL}"] .figure`).evaluate((e) => parseFloat(getComputedStyle(e).fontSize))).toBe(30);
});
