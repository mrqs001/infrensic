import { expect, test, type Locator, type Page } from "@playwright/test";
import { boards, dashboard, held, seriesAnswer, statsAnswer } from "./boards";
import { HOUR, MINUTE, SECOND, Status, open, serve, violations, type Answerer } from "./mock";

// The table: rows from any query it reads, each kind with its own columns; values
// shown as given, formatted only by their field's name; a sort of the rows held that says so;
// refused, cut and empty answers in words; and a row that opens panels, setting the variables
// they read, or opens Traces at its trace.
test.use({ timezoneId: "UTC", viewport: { width: 1440, height: 900 } });

const V = 1_800_000_000_000_000_000n + 21_731n * SECOND;
const F = V - HOUR;
const heldAt = (more = "") => `?view=board&project=standin&dash=overview&dv=1&pv=2&from=${F}&to=${V}&v=${V}&k=7${more}`;
const params = (page: Page) => new URL(page.url()).searchParams;
const panel = (page: Page, id: string) => page.locator(`section.panel-frame[data-panel="${id}"]`);
const heads = (p: Locator) => p.locator("thead th");
const rows = (p: Locator) => p.locator("tbody tr");
const cells = (p: Locator, i: number) => rows(p).nth(i).locator("td");
const notes = (p: Locator) => p.locator(".table-notes");

/** What every board answer says of its project: the held link's standin, at version 2. */
const of = (url: URL) => ({ k: BigInt(url.searchParams.get("k")!), from: BigInt(url.searchParams.get("from")!), to: BigInt(url.searchParams.get("to")!), project: { name: "standin", version: 2n } });

const id = (n: number) => `${n.toString(16).padStart(2, "0")}${"c0ffee".repeat(5)}`;
interface Trace {
  trace_id: string;
  start_ns: bigint;
  root_name: string | null;
  root_service: string | null;
  root_duration_ns: number | null;
  spans: number;
  errors: number;
  missing_root: boolean;
}
const trace = (n: number, ms: number | null, more: Partial<Trace> = {}): Trace => ({ trace_id: id(n), start_ns: F + BigInt(n) * MINUTE + 123_000_000n, root_name: `GET /api/${n}`, root_service: "orchard-api", root_duration_ns: ms === null ? null : Math.round(ms * 1e6), spans: 1, errors: 0, missing_root: false, ...more });
/** Three traces, slowest first, as the server ranks them by duration. */
const THREE = [trace(3, 1482, { root_name: "GET /api/orders", spans: 4, errors: 1 }), trace(7, 312.4, { root_name: "POST /api/basket" }), trace(1, 4.56, { root_name: "GET /healthz", root_service: "orchard-front" })];
const tracesAnswer = (url: URL, traces: Trace[], truncated = false) => ({ ...of(url), available_from: 0, order: url.searchParams.get("order") ?? "newest", traces, truncated, ties: [], note: "a trace is picked by its spans in the window" });

const line = (i: number, more: Record<string, unknown> = {}) => ({ time_ns: F + BigInt(i) * SECOND + 7_000_000n, severity: i % 3 === 0 ? "ERROR" : "INFO", service: "orchard-api", body: `request ${i} completed`, attrs: { route: "/api/orders", status_code: "200" }, resource: { "service.name": "orchard-api" }, trace_id: i % 2 === 0 ? id(i) : "", span_id: i % 2 === 0 ? "00f067aa0ba902b7" : "", k: 7, ordinal: i, source_id: "1", ...more });
const logsAnswer = (url: URL, lines: unknown[], cursor: string | null = null) => ({ ...of(url), available_from: 0, lines, cursor, ties: [] });

const sourcesAnswer = (url: URL) => ({
  ...of(url),
  examined_rows: 120,
  sources: [
    { source: { source_id: "1", sender_id: "s1", sender: "collector", service: "orchard-api", resource: { "service.name": "orchard-api" }, log_path: null, signals: ["metrics", "logs", "traces"], rows: 41915, first_ns: F, last_ns: V }, part: "api", in_project: true, why: "its service.name is orchard-api" },
    { source: { source_id: "2", sender_id: "s1", sender: "collector", service: "orchard-front", resource: { "service.name": "orchard-front" }, log_path: null, signals: ["logs"], rows: 812, first_ns: F, last_ns: V }, part: "web", in_project: true, why: "its service.name is orchard-front" },
  ],
});

/** The world's answers by route; `traces` is what a traces question gets. */
function answers(given: { traces?: (url: URL) => unknown; logs?: (url: URL) => unknown } = {}): Answerer {
  return (url) => {
    const q = url.searchParams;
    switch (url.pathname) {
      case "/v1/app/traces":
        return given.traces ? given.traces(url) : tracesAnswer(url, THREE);
      case "/v1/app/logs":
        return given.logs ? given.logs(url) : logsAnswer(url, [line(4), line(3)]);
      case "/v1/app/logs/stats":
        return statsAnswer(url, [
          { by: { "attr.route": "/api/orders" }, values: { count: 12345, "avg:attr.duration_ms": 12.3456 } },
          { by: { "attr.route": "/api/basket" }, values: { count: 980, "avg:attr.duration_ms": null } },
        ]);
      case "/v1/app/series":
        return seriesAnswer(url, [
          { labels: { "label.route": "/api/orders" }, value: () => 6.4 },
          { labels: { "label.route": "/api/basket" }, value: () => 0.125 },
        ]);
      case "/v1/app/sources":
        return sourcesAnswer(url);
      case "/v1/app/metrics/values":
        return { ...of(url), metric: q.get("metric"), label: q.get("label"), values: [{ value: "/api/orders", streams: 3 }, { value: "/healthz", streams: 1 }], truncated: false };
      case "/v1/app/logs/values":
        return { ...of(url), available_from: 0, field: q.get("field"), values: [{ value: "PT", count: 1820 }, { value: "BR", count: 410 }], truncated: false, ties: [] };
      default:
        return undefined;
    }
  };
}

const table = (pid: string, grid: { x: number; y: number; w: number; h: number }, query: Record<string, unknown>, options?: Record<string, unknown>) => ({ id: pid, type: "table", title: pid, grid, ...(options ? { options } : {}), queries: [{ id: "a", ...query }] });
const SLOWEST = { kind: "traces", order: "duration", limit: 20 };

async function board(page: Page, context: Parameters<typeof serve>[0], panels: unknown[], also: Answerer = answers(), more: Record<string, unknown> = {}, at = heldAt()) {
  const made = boards({ dashboards: { standin: { overview: [dashboard("standin", "Tables", panels, more)] } } }, also);
  await serve(context, made.api);
  await open(page, at);
  return made.world;
}

test("each kind's rows, under its own columns", async ({ page, context }) => {
  const kinds: [string, Record<string, unknown>, string[], string[]][] = [
    ["traces", SLOWEST, ["Request", "Service", "Took", "Spans", "Errors", "Began"], ["GET /api/orders", "orchard-api", "1.48 s", "4", "1", "13:05:11.123"]],
    ["logs", { kind: "app-logs" }, ["Time", "Severity", "Service", "Body"], ["13:02:15.007", "INFO", "orchard-api", "request 4 completed"]],
    ["stats", { kind: "log-stats", by: ["attr.route"], agg: ["count", "avg:attr.duration_ms"] }, ["attr.route", "count", "avg:attr.duration_ms"], ["/api/orders", "12,345", "12.3456"]],
    ["series", { kind: "app-series", name: "requests_total", fn: "rate", by: ["label.route"] }, ["label.route", "Value at V"], ["/api/orders", "6.4"]],
    ["sources", { kind: "sources" }, ["Part", "Service", "Sender", "Signals", "Rows", "Why"], ["api", "orchard-api", "collector", "metrics, logs, traces", "41915", "its service.name is orchard-api"]],
    ["labels", { kind: "label-values", metric: "requests_total", label: "route" }, ["Value", "Streams"], ["/api/orders", "3"]],
    ["values", { kind: "log-values", field: "attr.geo.country.iso_code" }, ["Value", "Lines"], ["PT", "1,820"]],
  ];
  await board(page, context, kinds.map(([k, q], i) => table(k, { x: (i % 2) * 12, y: Math.floor(i / 2) * 6, w: 12, h: 6 }, q)));
  await page.setViewportSize({ width: 1440, height: 1600 });
  for (const [k, , columns, first] of kinds) {
    const p = panel(page, k);
    await expect(p, k).toHaveAttribute("data-drawn", "yes");
    await expect(heads(p), k).toHaveText(columns);
    await expect(cells(p, 0), k).toHaveText(first);
    await expect(rows(p), k).toHaveCount(2 + (k === "traces" ? 1 : 0));
    await expect(p, k).toHaveAttribute("data-values", String(k === "traces" ? 3 : 2));
  }
  // A value the series answer does not round: as given.
  await expect(cells(panel(page, "series"), 1).nth(1)).toHaveText("0.125");
  // A group with no value of an aggregate: a dash, and named once.
  await expect(cells(panel(page, "stats"), 1).nth(2)).toHaveText("–");
  await expect(notes(panel(page, "stats"))).toHaveText("avg:attr.duration_ms is missing in 1 of the 2 rows: shown as –.");
  expect(await violations(page)).toEqual([]);
});

test("named columns, and a field a row lacks shown as – and named once", async ({ page, context }) => {
  const columns = [{ field: "time_ns", title: "When" }, { field: "attr.route", title: "Route" }, { field: "attr.region" }, { field: "trace_id", title: "Trace" }, { field: "body" }];
  await board(page, context, [table("mine", { x: 0, y: 0, w: 24, h: 6 }, { kind: "app-logs" }, { columns })], answers({ logs: (url) => logsAnswer(url, [line(4, { attrs: { route: "/api/orders", region: "eu" } }), line(3), line(2)]) }));
  const p = panel(page, "mine");
  await expect(p).toHaveAttribute("data-drawn", "yes");
  await expect(heads(p)).toHaveText(["When", "Route", "attr.region", "Trace", "body"]);
  await expect(cells(p, 0)).toHaveText(["13:02:15.007", "/api/orders", "eu", id(4), "request 4 completed"]);
  await expect(cells(p, 1)).toHaveText(["13:02:14.007", "/api/orders", "–", "–", "request 3 completed"]);
  await expect(cells(p, 2).nth(2)).toHaveText("–");
  // Each missing field once, however many rows lack it.
  await expect(notes(p).locator("li")).toHaveText(["attr.region is missing in 2 of the 3 rows: shown as –.", "trace_id is missing in 1 of the 3 rows: shown as –."]);
  expect(JSON.parse((await p.getAttribute("data-said"))!)).toEqual(["attr.region is missing in 2 of the 3 rows: shown as –.", "trace_id is missing in 1 of the 3 rows: shown as –."]);
  expect(await violations(page)).toEqual([]);
});

test("values are formatted by their field's name, and anything else is as given", async ({ page, context }) => {
  const columns = [{ field: "attr.queue_ns" }, { field: "attr.duration_ns" }, { field: "time_ns" }, { field: "attr.count_retries" }, { field: "attr.ratio" }, { field: "attr.wait_ns" }];
  const lines = [
    line(1, { attrs: { queue_ns: "850", duration_ns: "12300", count_retries: "1234567", ratio: "0.333333333", wait_ns: "4560000" } }),
    line(2, { attrs: { queue_ns: "75000000000", duration_ns: "3723000000000", count_retries: "2.5", ratio: "1e3", wait_ns: "not a number" } }),
  ];
  await board(page, context, [table("formats", { x: 0, y: 0, w: 24, h: 6 }, { kind: "app-logs" }, { columns })], answers({ logs: (url) => logsAnswer(url, lines) }));
  const p = panel(page, "formats");
  await expect(p).toHaveAttribute("data-drawn", "yes");
  // Durations by `_ns`, clock times by `time_ns`, counts by `count`, the rest as given.
  await expect(cells(p, 0)).toHaveText(["850 ns", "12.3 µs", "13:02:12.007", "1,234,567", "0.333333333", "4.56 ms"]);
  await expect(cells(p, 1)).toHaveText(["1 min 15 s", "1 h 02 min", "13:02:13.007", "2.5", "1e3", "not a number"]);
  // The exact value is under each formatted one.
  await expect(cells(p, 0).nth(0)).toHaveAttribute("title", "850 ns");
  await expect(cells(p, 1).nth(1)).toHaveAttribute("title", "3,723,000,000,000 ns");
  await expect(cells(p, 0).nth(2)).toHaveAttribute("title", /13:02:12\.007000000$/);
  // Numbers on the right, text on the left.
  await expect(cells(p, 0).nth(0)).toHaveClass(/num/);
  await expect(cells(p, 0).nth(4)).not.toHaveClass(/num/);
  expect(await violations(page)).toEqual([]);
});

test("a header sorts the rows held, and says so; a third click gives the server's order back", async ({ page, context }) => {
  await board(page, context, [table("slowest", { x: 0, y: 0, w: 24, h: 6 }, SLOWEST)]);
  const p = panel(page, "slowest");
  await expect(p).toHaveAttribute("data-drawn", "yes");
  const first = () => rows(p).locator("td:first-child");
  await expect(first()).toHaveText(["GET /api/orders", "POST /api/basket", "GET /healthz"]);
  await expect(notes(p)).toHaveCount(0);
  const by = (name: string) => p.getByRole("button", { name: `Sort by ${name}` });
  await by("Took").click();
  await expect(first()).toHaveText(["GET /api/orders", "POST /api/basket", "GET /healthz"]);
  await expect(notes(p)).toHaveText("Sorted here by Took, longest first, of the 3 rows held: not the server's order.");
  await expect(p.locator('th[aria-sort="descending"]')).toHaveText("Took");
  await by("Took").click();
  await expect(first()).toHaveText(["GET /healthz", "POST /api/basket", "GET /api/orders"]);
  await expect(notes(p)).toHaveText("Sorted here by Took, shortest first, of the 3 rows held: not the server's order.");
  await by("Took").click();
  await expect(first()).toHaveText(["GET /api/orders", "POST /api/basket", "GET /healthz"]);
  await expect(notes(p)).toHaveCount(0);
  await expect(p.locator("th[aria-sort]")).toHaveCount(0);
  // Text from A, times newest first.
  await by("Request").click();
  await expect(first()).toHaveText(["GET /api/orders", "GET /healthz", "POST /api/basket"]);
  await expect(notes(p)).toHaveText("Sorted here by Request, A to Z, of the 3 rows held: not the server's order.");
  await by("Began").click();
  await expect(first()).toHaveText(["POST /api/basket", "GET /api/orders", "GET /healthz"]);
  await expect(notes(p)).toHaveText("Sorted here by Began, newest first, of the 3 rows held: not the server's order.");
  expect(await violations(page)).toEqual([]);
});

test("a sort keeps a missing value last, and a cut answer still says it was cut", async ({ page, context }) => {
  const traces = [trace(3, 900), trace(5, null, { root_name: null, root_service: null, missing_root: true }), trace(1, 12)];
  await board(page, context, [table("slowest", { x: 0, y: 0, w: 24, h: 6 }, SLOWEST)], answers({ traces: (url) => tracesAnswer(url, traces, true) }));
  const p = panel(page, "slowest");
  await expect(p).toHaveAttribute("data-drawn", "yes");
  await expect(notes(p).locator("li")).toHaveText(["The answer was cut at 3: these are the first 3 by root duration, longest first.", "1 trace's root span was not received: its Request, Service and Took are –."]);
  await p.getByRole("button", { name: "Sort by Took" }).click();
  await p.getByRole("button", { name: "Sort by Took" }).click();
  await expect(rows(p).locator("td:nth-child(3)")).toHaveText(["12.0 ms", "900 ms", "–"]);
  await expect(notes(p).locator("li")).toHaveText([
    "The answer was cut at 3: these are the first 3 by root duration, longest first.",
    "1 trace's root span was not received: its Request, Service and Took are –.",
    "Sorted here by Took, shortest first, of the 3 rows held: not the server's order.",
  ]);
  expect(await violations(page)).toEqual([]);
});

test("501 rows give 500, and a note", async ({ page, context }) => {
  const lines = Array.from({ length: 501 }, (_, i) => line(i));
  await board(page, context, [table("many", { x: 0, y: 0, w: 24, h: 6 }, { kind: "app-logs", limit: 501 })], answers({ logs: (url) => logsAnswer(url, lines) }));
  const p = panel(page, "many");
  await expect(p).toHaveAttribute("data-drawn", "yes");
  await expect(rows(p)).toHaveCount(500);
  await expect(p).toHaveAttribute("data-values", "500");
  await expect(notes(p)).toHaveText("1 more row is held: narrow the query.");
  // A sort is of all the rows held: the last line, held and not drawn, comes first.
  await p.getByRole("button", { name: "Sort by Time" }).click();
  await expect(rows(p).first().locator("td").nth(3)).toHaveText("request 500 completed");
  await expect(notes(p).locator("li")).toHaveText(["Sorted here by Time, newest first, of the 501 rows held: not the server's order.", "1 more row is held: narrow the query."]);
  expect(await violations(page)).toEqual([]);
});

test("a refused answer, a cut one and an empty one are said in words; the refused and the empty draw no row", async ({ page, context }) => {
  const also: Answerer = (url) => {
    if (url.pathname === "/v1/app/traces") {
      const order = url.searchParams.get("order");
      if (order === "errors") return new Status(400, "where takes a condition such as status=error, not \"status\"");
      if (order === "newest") return tracesAnswer(url, []);
      return tracesAnswer(url, THREE, true);
    }
    if (url.pathname === "/v1/app/logs") return logsAnswer(url, [line(4), line(3)], "next");
    if (url.pathname === "/v1/app/logs/stats") return statsAnswer(url, [{ by: { "attr.route": "/b" }, values: { count: 3 } }], { truncated: true });
    if (url.pathname === "/v1/app/logs/values") return { ...of(url), available_from: 0, field: url.searchParams.get("field"), values: [], truncated: false, ties: [] };
    return undefined;
  };
  await board(page, context, [
    table("refused", { x: 0, y: 0, w: 12, h: 5 }, { kind: "traces", order: "errors" }),
    table("empty", { x: 12, y: 0, w: 12, h: 5 }, { kind: "traces", order: "newest" }),
    table("cut", { x: 0, y: 5, w: 12, h: 5 }, SLOWEST),
    table("lines", { x: 12, y: 5, w: 12, h: 5 }, { kind: "app-logs", limit: 2 }),
    table("groups", { x: 0, y: 10, w: 12, h: 5 }, { kind: "log-stats", by: ["attr.route"], agg: ["count"], limit: 1 }),
    table("none", { x: 12, y: 10, w: 12, h: 5 }, { kind: "log-values", field: "attr.route" }),
  ], also);
  for (const pid of ["refused", "empty", "cut", "lines", "groups", "none"]) await expect(panel(page, pid), pid).toHaveAttribute("data-drawn", "yes");
  await expect(panel(page, "refused").locator(".panel-said")).toHaveText('where takes a condition such as status=error, not "status"');
  await expect(rows(panel(page, "refused"))).toHaveCount(0);
  await expect(panel(page, "refused")).toHaveAttribute("data-values", "0");
  await expect(panel(page, "empty").locator(".panel-said")).toHaveText("No rows in this range.");
  await expect(rows(panel(page, "empty"))).toHaveCount(0);
  await expect(panel(page, "none").locator(".panel-said")).toHaveText("No rows in this range.");
  await expect(rows(panel(page, "none"))).toHaveCount(0);
  // Cut: the rows held, and what they are the first of.
  await expect(rows(panel(page, "cut"))).toHaveCount(3);
  await expect(notes(panel(page, "cut"))).toHaveText("The answer was cut at 3: these are the first 3 by root duration, longest first.");
  await expect(notes(panel(page, "lines"))).toHaveText("The answer was cut at 2: these are the first 2 by time, newest first.");
  await expect(notes(panel(page, "groups"))).toHaveText("The answer was cut at 1: these are the first 1 by attr.route, A to Z.");
  expect(JSON.parse((await panel(page, "cut").getAttribute("data-said"))!)).toEqual(["The answer was cut at 3: these are the first 3 by root duration, longest first."]);
  expect(await violations(page)).toEqual([]);
});

// An empty table says why when its answer does: every stream refused, or a range past what the
// server keeps. Only a whole answer that holds nothing has "No rows in this range."
test("a table with no rows says why when the answer does: its streams refused, or retention", async ({ page, context }) => {
  const kept = F + 20n * MINUTE;
  const also: Answerer = (url) => {
    const q = url.searchParams;
    if (url.pathname === "/v1/app/series") return seriesAnswer(url, [], q.get("name") === "refused_total" ? { refused: [{ why: "the stream web-2 is not kept" }, { why: "the stream web-3 is not kept" }] } : { availableFrom: kept });
    if (url.pathname === "/v1/app/traces") return { ...tracesAnswer(url, []), available_from: q.get("order") === "newest" ? kept : 0 };
    if (url.pathname === "/v1/app/logs") return { ...logsAnswer(url, []), available_from: kept };
    return undefined;
  };
  await board(page, context, [
    table("refused", { x: 0, y: 0, w: 12, h: 4 }, { kind: "app-series", name: "refused_total", fn: "rate" }),
    table("series", { x: 12, y: 0, w: 12, h: 4 }, { kind: "app-series", name: "kept_total", fn: "rate" }),
    table("traces", { x: 0, y: 4, w: 12, h: 4 }, { kind: "traces", order: "newest" }),
    table("lines", { x: 12, y: 4, w: 12, h: 4 }, { kind: "app-logs" }),
    table("whole", { x: 0, y: 8, w: 12, h: 4 }, SLOWEST),
  ], also);
  for (const pid of ["refused", "series", "traces", "lines", "whole"]) await expect(panel(page, pid), pid).toHaveAttribute("data-drawn", "yes");
  const words = {
    refused: ["A stream of the answer was refused: the stream web-2 is not kept.", "A stream of the answer was refused: the stream web-3 is not kept."],
    series: ["Rows begin at 13:22:11: earlier ones are past retention."],
    traces: ["Rows before 13:22:11 are past the server's retention: none is kept that far back."],
    lines: ["Rows before 13:22:11 are past the server's retention: none is kept that far back."],
    whole: ["No rows in this range."],
  };
  for (const [pid, said] of Object.entries(words)) {
    await expect(panel(page, pid).locator(".panel-said"), pid).toHaveText(said);
    await expect(rows(panel(page, pid)), pid).toHaveCount(0);
    expect(JSON.parse((await panel(page, pid).getAttribute("data-said"))!), pid).toEqual(said);
  }
  expect(await violations(page)).toEqual([]);
});

const TRACE_VAR = { name: "trace", title: "Trace", query: { kind: "log-values", field: "trace_id" } };
const request = { id: "request", type: "trace", title: "The request", grid: { x: 12, y: 0, w: 12, h: 6 }, queries: [{ id: "a", kind: "trace", trace_id: "$trace" }] };

test("a row opens the request panel, setting trace to its trace_id; a held link keeps its V and K", async ({ page, context }) => {
  const world = await board(page, context, [table("slowest", { x: 0, y: 0, w: 12, h: 6 }, SLOWEST, { opens: ["request"] }), request], answers(), { variables: [TRACE_VAR] });
  const p = panel(page, "slowest");
  await expect(p).toHaveAttribute("data-drawn", "yes");
  const before = params(page);
  expect(before.get("var.trace")).toBeNull();
  // Each row is a link, by mouse and by key.
  await expect(rows(p).nth(1)).toHaveAttribute("tabindex", "0");
  await rows(p).nth(1).click();
  await expect.poll(() => params(page).get("var.trace")).toBe(id(7));
  const after = params(page);
  for (const name of ["from", "to", "v", "k", "dv", "pv"]) expect(after.get(name), name).toBe(before.get(name));
  const drawer = page.getByRole("complementary");
  await expect(drawer).toBeVisible();
  await expect(drawer.locator('[data-panel="request"]')).toHaveAttribute("data-drawn", "yes");
  await expect.poll(() => world.of(`/v1/app/traces/${id(7)}`).length).toBeGreaterThan(0);
  expect(world.of(`/v1/app/traces/${id(7)}`).every((a) => a.url.searchParams.get("k") === "7")).toBe(true);
  // The table is not asked again: its question does not read $trace.
  expect(world.of("/v1/app/traces").length).toBe(1);
  // Another row, by Enter: the value moves, and the frame stays.
  await page.keyboard.press("Escape");
  await expect(drawer).toHaveCount(0);
  await rows(p).nth(2).focus();
  await page.keyboard.press("Enter");
  await expect.poll(() => params(page).get("var.trace")).toBe(id(1));
  for (const name of ["from", "to", "v", "k"]) expect(params(page).get(name), name).toBe(before.get(name));
  await expect(page.getByRole("complementary").locator('[data-panel="request"]')).toBeVisible();
  // The value is the address's: the link opened again opens with it.
  await open(page, new URL(page.url()).search);
  await expect(page.getByTestId("variable-trace")).toContainText(id(1));
  expect(await violations(page)).toEqual([]);
});

test("a row sets only the variables an opened panel uses as a whole parameter", async ({ page, context }) => {
  const logsOf = { id: "spans", type: "table", title: "Its lines", grid: { x: 0, y: 6, w: 12, h: 6 }, queries: [{ id: "a", kind: "app-logs", where: ["trace_id=$trace", "attr.route=$route"] }] };
  const values = { id: "routes", type: "table", title: "Routes", grid: { x: 12, y: 6, w: 12, h: 6 }, queries: [{ id: "a", kind: "log-values", field: "$route" }] };
  const route = { name: "route", query: { kind: "log-values", field: "attr.route" }, default: "/a" };
  await board(page, context, [table("slowest", { x: 0, y: 0, w: 12, h: 6 }, SLOWEST, { opens: ["request", "spans", "routes"] }), request, logsOf, values], answers(), { variables: [TRACE_VAR, route] });
  const p = panel(page, "slowest");
  await expect(p).toHaveAttribute("data-drawn", "yes");
  await rows(p).nth(0).click();
  await expect.poll(() => params(page).get("var.trace")).toBe(id(3));
  // `field: "$route"` is whole, but a trace row has no field named field: route keeps its default.
  expect(params(page).get("var.route")).toBeNull();
  await expect(page.getByTestId("variable-route")).toContainText("/a");
  expect(await violations(page)).toEqual([]);
});

test("with no opens, a row with a trace opens Traces at it; a row with none is no link", async ({ page, context }) => {
  const also: Answerer = (url) => {
    if (url.pathname.startsWith("/v1/app/traces/")) return { trace_id: url.pathname.split("/").pop(), available_from: 0, missing_root: false, spans: [] };
    return answers()(url, undefined as never);
  };
  await board(page, context, [table("slowest", { x: 0, y: 0, w: 12, h: 6 }, SLOWEST), table("values", { x: 12, y: 0, w: 12, h: 6 }, { kind: "log-values", field: "attr.route" })], also);
  const values = panel(page, "values");
  await expect(values).toHaveAttribute("data-drawn", "yes");
  await expect(rows(values).first()).not.toHaveAttribute("tabindex");
  await expect(rows(values).first()).not.toHaveClass(/opens/);
  await rows(values).first().click();
  expect(params(page).get("view")).toBe("board");
  const p = panel(page, "slowest");
  await expect(rows(p).first()).toHaveClass(/opens/);
  await rows(p).nth(1).click();
  await expect.poll(() => params(page).get("view")).toBe("traces");
  expect(params(page).get("open")).toBe(id(7));
  await expect(page.getByRole("region", { name: `Trace ${id(7)}` })).toBeVisible();
  // Back returns to the board.
  await page.goBack();
  await expect.poll(() => params(page).get("view")).toBe("board");
  await expect(panel(page, "slowest")).toHaveAttribute("data-drawn", "yes");
  expect(await violations(page)).toEqual([]);
});

// A row acts for the snapshot it was drawn from, or not at all. While another project's board is
// read, this board's rows are kept on screen, dimmed: a click on one is neither that project's
// variable nor a trace of this one at the page's clock.
test("a row of the board kept on screen while another project's opens does nothing: no variable, no drawer, no Traces", async ({ page, context }) => {
  const gate = held();
  const made = boards({ dashboards: { standin: { overview: [dashboard("standin", "Tables", [table("slowest", { x: 0, y: 0, w: 12, h: 6 }, SLOWEST, { opens: ["request"] }), request, table("plain", { x: 0, y: 6, w: 12, h: 6 }, SLOWEST)], { variables: [TRACE_VAR] })] } } }, async (url, r) => {
    // The other project's landing is held back: the stand-in's board is kept, dimmed, meanwhile.
    if (url.pathname === "/v1/projects/orchard/dashboards/overview") await gate.until;
    return answers()(url, r);
  });
  await serve(context, made.api);
  await open(page, heldAt());
  for (const pid of ["slowest", "plain"]) await expect(panel(page, pid)).toHaveAttribute("data-drawn", "yes");
  await page.evaluate(() => {
    window.history.pushState(null, "", "?view=board&project=orchard");
    window.dispatchEvent(new PopStateEvent("popstate"));
  });
  await expect.poll(() => made.world.of("/v1/projects/orchard/dashboards/overview").length).toBeGreaterThan(0);
  await expect(panel(page, "slowest")).toHaveClass(/held/);
  // A row that opens panels, and one that opens Traces: neither acts.
  await rows(panel(page, "slowest")).nth(1).click();
  await rows(panel(page, "plain")).nth(1).click();
  await rows(panel(page, "plain")).nth(2).focus();
  await page.keyboard.press("Enter");
  await page.waitForTimeout(200);
  expect(Object.fromEntries(params(page))).toEqual({ view: "board", project: "orchard" });
  await expect(page.getByRole("complementary")).toHaveCount(0);
  gate.letGo();
  await expect(page.locator("[data-testid=dashboard]")).toContainText("How users feel it");
  expect(params(page).get("var.trace")).toBeNull();
  expect(params(page).get("view")).toBe("board");
  expect(await violations(page)).toEqual([]);
});

// The same on a settled board: a row of an earlier snapshot, kept dimmed while the board's new
// question is read, does nothing; once the new one is drawn, its rows open Traces at its V and K.
test("a row of an earlier snapshot, kept while the board's new values are read, does nothing; a row drawn now opens Traces at its V and K", async ({ page, context }) => {
  const gate = held();
  let gating = false;
  const route = { name: "route", title: "Route", query: { kind: "log-values", field: "attr.route" }, default: "PT" };
  const made = boards({ dashboards: { standin: { overview: [dashboard("standin", "Tables", [table("plain", { x: 0, y: 0, w: 12, h: 6 }, { ...SLOWEST, where: ["attr.route=$route"] })], { variables: [route] })] } } }, async (url, r) => {
    if (url.pathname.startsWith("/v1/app/traces/")) return { trace_id: url.pathname.split("/").pop(), available_from: 0, missing_root: false, spans: [] };
    if (gating && url.pathname === "/v1/app/traces" && url.searchParams.getAll("where").includes("attr.route=BR")) await gate.until;
    return answers()(url, r);
  });
  await serve(context, made.api);
  await open(page, heldAt());
  const p = panel(page, "plain");
  await expect(p).toHaveAttribute("data-drawn", "yes");
  gating = true;
  await page.getByTestId("variable-route").click();
  await page.getByRole("group", { name: "Values of route" }).getByRole("button", { name: "BR", exact: true }).click();
  await expect.poll(() => params(page).get("var.route")).toBe("BR");
  await expect(p).toHaveClass(/held/);
  const before = Object.fromEntries(params(page));
  await rows(p).nth(1).click();
  await page.waitForTimeout(200);
  expect(Object.fromEntries(params(page))).toEqual(before);
  gate.letGo();
  await expect(p).toHaveAttribute("data-drawn", "yes");
  await rows(p).nth(1).click();
  await expect.poll(() => params(page).get("view")).toBe("traces");
  expect(params(page).get("open")).toBe(id(7));
  for (const name of ["from", "to", "v", "k", "pv"]) expect(params(page).get(name), name).toBe(before[name]);
  expect(await violations(page)).toEqual([]);
});

test("the rows' box fills the panel's body, less the notes, at heights 4 and 8", async ({ page, context }) => {
  const twenty = Array.from({ length: 20 }, (_, i) => trace(i + 1, 2000 - i * 90));
  await board(
    page,
    context,
    [table("short", { x: 0, y: 0, w: 12, h: 4 }, SLOWEST), table("tall", { x: 12, y: 0, w: 12, h: 8 }, SLOWEST), table("few", { x: 0, y: 8, w: 12, h: 8 }, { kind: "log-values", field: "attr.route" })],
    answers({ traces: (url) => tracesAnswer(url, twenty, true) }),
  );
  for (const pid of ["short", "tall", "few"]) {
    const p = panel(page, pid);
    await expect(p).toHaveAttribute("data-drawn", "yes");
    const body = (await p.locator(".panel-body").boundingBox())!;
    const box = (await p.locator(".table-rows").boundingBox())!;
    const said = (await notes(p).count()) > 0 ? (await notes(p).boundingBox())! : null;
    const room = body.height - (said ? said.height + (said.y - (box.y + box.height)) : 0);
    expect(Math.abs(box.y - body.y), pid).toBeLessThanOrEqual(4);
    expect(Math.abs(box.height - room), pid).toBeLessThanOrEqual(4);
    expect(Math.abs(box.width - body.width), pid).toBeLessThanOrEqual(4);
    // The notes sit under the rows, inside the body.
    if (said) expect(said.y + said.height, pid).toBeLessThanOrEqual(body.y + body.height + 1);
  }
  // The rows scroll under a header that stays.
  const tall = panel(page, "tall");
  await tall.locator(".table-rows").evaluate((el) => (el.scrollTop = 200));
  const head = (await tall.locator("thead th").first().boundingBox())!;
  const box = (await tall.locator(".table-rows").boundingBox())!;
  expect(Math.abs(head.y - box.y)).toBeLessThanOrEqual(1);
  expect(await violations(page)).toEqual([]);
});

test("a claimed trace source is shown by the project part title", async ({page,context}) => {
  const doc = dashboard("standin", "Requests", [table("slowest", {x:0,y:0,w:24,h:6}, {...SLOWEST, part:"web"})]);
  const project = JSON.stringify({schema:"infrensic.project/1", name:"standin", title:"Stand-in", landing:"overview", parts:[{id:"web", title:"Public API", source:{"service.name":"sender-api"}}]});
  const made = boards({projects:{standin:[project,project]}, dashboards:{standin:{overview:[doc]}}}, answers({traces:url=>tracesAnswer(url,[trace(1,12,{root_service:"sender-api"})])}));
  await serve(context,made.api);
  await open(page, heldAt());
  await expect(cells(panel(page,"slowest"),0).nth(1)).toHaveText("Public API");
});
