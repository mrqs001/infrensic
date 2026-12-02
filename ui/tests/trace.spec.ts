import { expect, test, type Page } from "@playwright/test";
import { boards, dashboard, held, type BoardWorld } from "./boards";
import { HOUR, MINUTE, SECOND, Status, open, serve, violations, type Answerer } from "./mock";

// The trace panel: one trace's spans as a waterfall under one header line. Waiting,
// not found and refused are each said in their own words; orphans, copies and loops are said as
// the Traces view's waterfall says them; at most 2,000 spans are drawn; a new `$trace` is asked
// again, and the trace before is never shown as the new one.
test.use({ timezoneId: "UTC", viewport: { width: 1440, height: 900 } });

const V = 1_800_000_000_000_000_000n + 21_731n * SECOND;
const F = V - HOUR;
const heldAt = (more = "") => `?view=board&project=standin&dash=overview&dv=1&pv=2&from=${F}&to=${V}&v=${V}&k=7${more}`;
const params = (page: Page) => new URL(page.url()).searchParams;

const A = "4bf92f3577b34da6a3ce929d0e0e4736";
const B = "00f067aa0ba902b7a3ce929d0e0e4736";
const C = "c0ffee00c0ffee00c0ffee00c0ffee00";
const WAITING = "Choose a trace, or open one from a table or a logs panel.";
const NOT_FOUND = "No span of this trace is kept.";

/** When the trace's spans begin: twenty minutes before V. */
const T0 = V - 20n * MINUTE;
interface Span {
  trace_id: string;
  span_id: string;
  parent_span_id: string;
  name: string;
  kind: string;
  service: string;
  start_ns: bigint;
  duration_ns: bigint;
  status: string;
  status_message: string;
  attrs: Record<string, string>;
  events: unknown[];
}
const ns = (ms: number) => BigInt(Math.round(ms * 1e6));
function span(trace: string, id: string, parent: string, name: string, service: string, startMs: number, tookMs: number, more: Partial<Span> = {}): Span {
  return { trace_id: trace, span_id: id, parent_span_id: parent, name, kind: "server", service, start_ns: T0 + ns(startMs), duration_ns: ns(tookMs), status: "ok", status_message: "", attrs: {}, events: [], ...more };
}

/**
 * A request through three levels: the frontend's page, the backend's API under it, the database
 * and the pricing call under that. The pricing call failed, and the pricing service's own span
 * came with a parent that was never received.
 */
const ORDER = (trace: string): Span[] => [
  span(trace, "a000000000000001", "", "GET /orders/{id}", "frontend", 0, 412, { attrs: { "http.route": "/orders/{id}" } }),
  span(trace, "a000000000000002", "a000000000000001", "GET /api/orders/{id}", "backend", 18, 362, { kind: "server" }),
  span(trace, "a000000000000003", "a000000000000002", "SELECT orders", "backend", 30, 65, { kind: "client" }),
  span(trace, "a000000000000004", "a000000000000002", "SELECT order_items", "backend", 100, 60, { kind: "client" }),
  span(trace, "a000000000000005", "a000000000000002", "POST /pricing/quote", "backend", 170, 190, { kind: "client", status: "error", status_message: "deadline exceeded" }),
  span(trace, "a000000000000006", "a000000000000002", "cache.set order:42", "backend", 362, 6, { kind: "client" }),
  span(trace, "a000000000000007", "a000000000000001", "render order page", "frontend", 382, 23, { kind: "internal" }),
  span(trace, "a000000000000008", "ffffffffffff0001", "pricing.compute", "pricing", 175, 150, { kind: "server" }),
];

/** A trace's answer, for the URL that asked it, as `/v1/app/traces/{id}?project=` answers. */
function traceAnswer(url: URL, spans: Span[], more: { trace?: string } = {}) {
  const q = url.searchParams;
  return { k: BigInt(q.get("k")!), trace_id: more.trace ?? url.pathname.split("/").pop(), available_from: 0, missing_root: !spans.some((s) => s.parent_span_id === ""), spans, ties: [], project: { name: q.get("project"), version: BigInt(q.get("project_version")!) } };
}

/** The values of a log field, as the variable's list asks them. */
const logValues = (url: URL, values: string[]) => ({ k: BigInt(url.searchParams.get("k")!), from: F, to: V, available_from: 0, field: url.searchParams.get("field"), values: values.map((value) => ({ value, count: 1 })), truncated: false, ties: [], project: { name: "standin", version: 2n } });

const TRACE_VARIABLE = { name: "trace", title: "Trace", query: { kind: "log-values", field: "trace_id" } };
const tracePanel = (id: string, grid = { x: 0, y: 0, w: 24, h: 8 }, traceId = "$trace") => ({ id, type: "trace", title: "The request", grid, queries: [{ id: "a", kind: "trace", trace_id: traceId }] });
const doc = (panels: unknown[]) => dashboard("standin", "One request", panels, { variables: [TRACE_VARIABLE] });

/** The trace a URL asks, or null for another question. */
const asking = (url: URL): string | null => /^\/v1\/app\/traces\/([^/]+)$/.exec(url.pathname)?.[1] ?? null;
const traceAsks = (world: BoardWorld) => world.of(/^\/v1\/app\/traces\//).map((a) => asking(a.url));

async function board(page: Page, context: Parameters<typeof serve>[0], panels: unknown[], also: Answerer, more = "") {
  const { world, api } = boards({ dashboards: { standin: { overview: [doc(panels)] } } }, async (url, request) => {
    if (url.pathname === "/v1/app/logs/values") return logValues(url, [A, B]);
    return also(url, request);
  });
  await serve(context, api);
  await open(page, heldAt(more));
  return world;
}

const panel = (page: Page, id = "request") => page.locator(`section.panel-frame[data-panel="${id}"]`);
const rows = (page: Page, id = "request") => panel(page, id).locator(".waterfall > li");
const head = (page: Page, id = "request") => panel(page, id).locator(".trace-head");
const said = async (page: Page, id = "request") => JSON.parse((await panel(page, id).getAttribute("data-said")) ?? "null") as string[];

test("a three-level trace: each span under its parent, its failed span and its orphan said, under one header line", async ({ page, context }, info) => {
  const world = await board(page, context, [tracePanel("request")], (url) => (asking(url) === A ? traceAnswer(url, ORDER(A)) : undefined), `&var.trace=${A}`);
  await expect(panel(page)).toHaveAttribute("data-drawn", "yes");
  expect(traceAsks(world)).toEqual([A]);
  // The header: the root's name and service, the trace's length, its spans, and its failed spans as a word.
  await expect(head(page).locator(".trace-root")).toHaveText("GET /orders/{id}");
  await expect(head(page).locator(".trace-service")).toHaveText("frontend");
  await expect(head(page).locator(".trace-took")).toHaveText("412 ms");
  await expect(head(page).locator(".trace-spans")).toHaveText("8 spans");
  await expect(head(page).locator(".trace-failed")).toHaveText("1 failed");
  await expect(head(page).locator(".trace-failed .state-icon")).toHaveAttribute("data-state", "failing");
  await expect(head(page).locator(".trace-id")).toHaveAttribute("title", A);
  // Each span under its parent, children by start: three levels, and the orphan a tree of its own.
  await expect(rows(page)).toHaveCount(8);
  const names = await rows(page).locator(".span-name").evaluateAll((els) => els.map((e) => [e.firstChild?.textContent?.trim(), (e as HTMLElement).style.paddingLeft]));
  expect(names).toEqual([
    ["GET /orders/{id}", "0rem"],
    ["GET /api/orders/{id}", "1.1rem"],
    ["SELECT orders", "2.2rem"],
    ["SELECT order_items", "2.2rem"],
    ["POST /pricing/quote", "2.2rem"],
    ["cache.set order:42", "2.2rem"],
    ["render order page", "1.1rem"],
    ["pricing.compute", "0rem"],
  ]);
  const failed = rows(page).filter({ hasText: "POST /pricing/quote" });
  await expect(failed).toHaveClass(/failed/);
  await expect(failed.locator(".span-status")).toHaveText("failed: deadline exceeded");
  await expect(rows(page).filter({ hasText: "pricing.compute" }).locator(".span-note")).toHaveText("its parent span was not received");
  // The bars are on the trace's own time: the root's is the whole track, the orphan's from 175 ms of 412.
  const bar = async (name: string) => rows(page).filter({ hasText: name }).locator(".span-bar").evaluate((track) => {
    const [t, b] = [track.getBoundingClientRect(), track.querySelector(".bar")!.getBoundingClientRect()];
    return { left: (b.left - t.left) / t.width, width: b.width / t.width };
  });
  expect((await bar("GET /orders/{id}")).width).toBeCloseTo(1, 2);
  const orphan = await bar("pricing.compute");
  expect(orphan.left).toBeCloseTo(175 / 412, 2);
  expect(orphan.width).toBeCloseTo(150 / 412, 2);
  // The axis's ticks are the trace's own time.
  await expect(panel(page).locator(".trace-axis .trace-tick")).toHaveText(["0 ms", "103 ms", "206 ms", "309 ms", "412 ms"]);
  expect(await said(page)).toEqual([]);
  await expect(panel(page)).toHaveAttribute("data-values", "8");
  await page.screenshot({ path: info.outputPath("trace.png") });
  expect(await violations(page)).toEqual([]);
});

test("2,001 spans draw the first 2,000 by start, and say how many more, with a way to Traces", async ({ page, context }) => {
  const many = [span(A, "b000000000000000", "", "GET /export", "backend", 0, 5000), ...Array.from({ length: 2000 }, (_, i) => span(A, `c${String(i).padStart(15, "0")}`, "b000000000000000", `row ${i}`, "backend", 1 + i * 2, 1.5))];
  // The server's order is not the start's: the last to start is listed first.
  many.push(many.splice(1500, 1)[0]);
  const last = many.pop()!;
  many.unshift(last);
  await board(page, context, [tracePanel("request")], (url) => (asking(url) === A ? traceAnswer(url, many) : undefined), `&var.trace=${A}`);
  await expect(panel(page)).toHaveAttribute("data-drawn", "yes");
  await expect(rows(page)).toHaveCount(2000);
  // The one left out is the last to start, wherever the server listed it.
  await expect(rows(page).filter({ hasText: "row 1999" })).toHaveCount(0);
  await expect(rows(page).filter({ hasText: "row 1998" })).toHaveCount(1);
  await expect(head(page).locator(".trace-spans")).toHaveText("2,001 spans");
  const note = panel(page).locator(".trace-notes");
  await expect(note).toHaveText("1 more span: open the trace in Traces.");
  expect(await said(page)).toEqual(["1 more span: open the trace in Traces."]);
  await expect(panel(page)).toHaveAttribute("data-values", "2000");
  const link = note.getByRole("link", { name: "open the trace in Traces" });
  expect(new URLSearchParams((await link.getAttribute("href"))!).get("open")).toBe(A);
  await link.click();
  await expect.poll(() => params(page).get("view")).toBe("traces");
  expect(params(page).get("open")).toBe(A);
  await expect(page.getByRole("region", { name: `Trace ${A}` })).toBeVisible();
});

test("a span ID seen twice and a loop of parents are said as the waterfall says them, not hidden", async ({ page, context }) => {
  const odd = [
    span(A, "d000000000000001", "", "GET /cart", "frontend", 0, 100),
    span(A, "d000000000000002", "d000000000000001", "GET /api/cart", "backend", 10, 50),
    span(A, "d000000000000002", "d000000000000001", "GET /api/cart", "backend", 12, 40),
    span(A, "d000000000000003", "d000000000000003", "retry", "backend", 70, 5),
    span(A, "d000000000000004", "d000000000000005", "left", "worker", 80, 5),
    span(A, "d000000000000005", "d000000000000004", "right", "worker", 81, 5),
  ];
  await board(page, context, [tracePanel("request")], (url) => (asking(url) === A ? traceAnswer(url, odd) : undefined), `&var.trace=${A}`);
  await expect(panel(page)).toHaveAttribute("data-drawn", "yes");
  await expect(rows(page)).toHaveCount(6);
  await expect(rows(page).locator(".span-note")).toHaveText(["another row with this span's ID", "it names itself as its parent", "its parents loop back to it"]);
  await expect(head(page).locator(".trace-spans")).toHaveText("6 spans");
  await expect(head(page).locator(".trace-failed")).toHaveText("none failed");
});

test("a trace whose root was not received says so, as the waterfall says it, and names what it begins with", async ({ page, context }) => {
  const rootless = ORDER(A).filter((s) => s.parent_span_id !== "");
  await board(page, context, [tracePanel("request")], (url) => (asking(url) === A ? traceAnswer(url, rootless) : undefined), `&var.trace=${A}`);
  await expect(panel(page)).toHaveAttribute("data-drawn", "yes");
  await expect(panel(page).locator(".waterfall-note")).toHaveText("Its root span was not received: the trace is drawn from the 7 spans held, and may be longer than shown.");
  await expect(head(page).locator(".trace-root")).toHaveText("root not received");
  await expect(head(page).locator(".trace-service")).toHaveText("backend");
  await expect(rows(page)).toHaveCount(7);
});

test("a trace of one span says plainly what it shows: the span, its service, its length, and what it holds", async ({ page, context }) => {
  const one = [span(A, "e000000000000001", "", "GET /api/orders", "orchard-api", 0, 41.75, { attrs: { "http.route": "/api/orders", "http.response.status_code": "200", "http.request.method": "GET" } })];
  await board(page, context, [tracePanel("request")], (url) => (asking(url) === A ? traceAnswer(url, one) : undefined), `&var.trace=${A}`);
  await expect(panel(page)).toHaveAttribute("data-drawn", "yes");
  await expect(rows(page)).toHaveCount(1);
  await expect(head(page).locator(".trace-spans")).toHaveText("1 span");
  const alone = panel(page).locator(".trace-alone");
  await expect(alone.locator("p")).toHaveText("One span is kept of this trace: GET /api/orders, of orchard-api, 42 ms. No span under it was received.");
  await expect(alone.locator("dt")).toHaveText(["kind", "status", "http.request.method", "http.response.status_code", "http.route"]);
  await expect(alone.locator("dd")).toHaveText(["server", "ok", "GET", "200", "/api/orders"]);
  expect(await said(page)).toEqual([]);
});

test("waiting for a trace, it says how to choose one, and asks nothing", async ({ page, context }) => {
  const world = await board(page, context, [tracePanel("request")], () => undefined);
  await expect(panel(page)).toHaveAttribute("data-drawn", "yes");
  await expect(panel(page).locator(".panel-body")).toHaveText(WAITING);
  expect(await said(page)).toEqual([WAITING]);
  await expect(panel(page)).toHaveAttribute("data-values", "0");
  await expect(rows(page)).toHaveCount(0);
  await expect(head(page)).toHaveCount(0);
  expect(traceAsks(world)).toEqual([]);
  expect(await violations(page)).toEqual([]);
});

test("a trace with no span kept says so, in other words than a refusal", async ({ page, context }) => {
  const why = "no span of this trace held at this K is the project standin's at version 2";
  await board(page, context, [tracePanel("request")], (url) => (asking(url) === C ? new Status(404, why) : undefined), `&var.trace=${C}`);
  await expect(panel(page)).toHaveAttribute("data-drawn", "yes");
  await expect(panel(page).locator(".trace-said")).toHaveText(NOT_FOUND);
  await expect(panel(page).locator(".trace-why")).toHaveText(`The server: ${why}.`);
  expect(await said(page)).toEqual([NOT_FOUND]);
  await expect(panel(page)).toHaveAttribute("data-values", "0");
  await expect(rows(page)).toHaveCount(0);
});

test("a refused trace says the refusal's own words, and draws nothing", async ({ page, context }) => {
  const why = "the trace has more than 10000 spans: ask a window of it with from and to";
  await board(page, context, [tracePanel("request")], (url) => (asking(url) === A ? new Status(400, why) : undefined), `&var.trace=${A}`);
  await expect(panel(page)).toHaveAttribute("data-drawn", "yes");
  await expect(panel(page).locator(".trace-said")).toHaveText(why);
  expect(await said(page)).toEqual([why]);
  await expect(panel(page)).toHaveAttribute("data-values", "0");
  await expect(rows(page)).toHaveCount(0);
  await expect(panel(page).locator(".trace-said")).not.toHaveText(NOT_FOUND);
});

test("a value that is no trace ID is refused by the server, in its words, not as waiting or not found", async ({ page, context }) => {
  const why = "trace_id: a trace ID is 32 hexadecimal digits";
  await board(page, context, [tracePanel("request")], (url) => (asking(url) === "not-a-trace" ? new Status(400, why) : undefined), "&var.trace=not-a-trace");
  await expect(panel(page)).toHaveAttribute("data-drawn", "yes");
  await expect(rows(page)).toHaveCount(0);
  await expect(panel(page).locator(".trace-said")).toHaveText(why);
  expect(await said(page)).toEqual([why]);
});

test("an answer of another trace than the one asked is not shown", async ({ page, context }) => {
  await board(page, context, [tracePanel("request")], (url) => (asking(url) === A ? traceAnswer(url, ORDER(B), { trace: B }) : undefined), `&var.trace=${A}`);
  await expect(panel(page)).toHaveAttribute("data-drawn", "yes");
  await expect(rows(page)).toHaveCount(0);
  await expect(panel(page).locator(".trace-said")).toHaveText(`This answer is of the trace ${B}, not ${A}, so it is not shown.`);
});

test("a trace ID written in the query is asked with no variable", async ({ page, context }) => {
  const world = await board(page, context, [tracePanel("request", undefined, A)], (url) => (asking(url) === A ? traceAnswer(url, ORDER(A)) : undefined));
  await expect(panel(page)).toHaveAttribute("data-drawn", "yes");
  await expect(rows(page)).toHaveCount(8);
  expect(traceAsks(world)).toEqual([A]);
});

test("the trace is asked again when $trace changes, and the trace before is never shown as the new one", async ({ page, context }) => {
  const second = held();
  const world = await board(
    page,
    context,
    [tracePanel("request")],
    async (url) => {
      if (asking(url) === A) return traceAnswer(url, ORDER(A));
      if (asking(url) === B) {
        await second.until;
        return traceAnswer(url, [span(B, "f000000000000001", "", "POST /checkout", "backend", 0, 88)]);
      }
      return undefined;
    },
    `&var.trace=${A}`,
  );
  await expect(panel(page)).toHaveAttribute("data-drawn", "yes");
  await expect(rows(page)).toHaveCount(8);
  await page.getByTestId("variable-trace").click();
  await page.getByRole("group", { name: "Values of trace" }).getByRole("button", { name: B, exact: true }).click();
  await expect.poll(() => params(page).get("var.trace")).toBe(B);
  await expect.poll(() => traceAsks(world)).toEqual([A, B]);
  // While B is read, A's snapshot is the one kept, and none of it is drawn as B's.
  await expect(panel(page)).toHaveAttribute("aria-busy", "true");
  await expect(rows(page)).toHaveCount(0);
  await expect(panel(page)).not.toContainText("GET /orders/{id}");
  await expect(panel(page).locator(".trace-said")).toHaveText(`Reading the trace ${B}: the one before is not shown.`);
  await expect(head(page)).toHaveCount(0);
  second.letGo();
  await expect(panel(page)).toHaveAttribute("data-drawn", "yes");
  await expect(head(page).locator(".trace-root")).toHaveText("POST /checkout");
  await expect(rows(page)).toHaveCount(1);
  await expect(head(page).locator(".trace-id")).toHaveAttribute("title", B);
  // Back to A: its answer is kept, and drawn at once as A's.
  await page.getByTestId("variable-trace").click();
  await page.getByRole("group", { name: "Values of trace" }).getByRole("button", { name: A, exact: true }).click();
  await expect(head(page).locator(".trace-id")).toHaveAttribute("title", A);
  await expect(rows(page)).toHaveCount(8);
  expect(await violations(page)).toEqual([]);
});

for (const h of [4, 8]) {
  test(`it fills its panel at height ${h}: one header line, the waterfall in the rest, the time axis the panel's width`, async ({ page, context }) => {
    const deep = [...ORDER(A), ...Array.from({ length: 24 }, (_, i) => span(A, `9${String(i).padStart(15, "0")}`, "a000000000000002", `step ${i}`, "backend", 20 + i * 14, 10))];
    await board(page, context, [tracePanel("request", { x: 0, y: 0, w: 12, h })], (url) => (asking(url) === A ? traceAnswer(url, deep) : undefined), `&var.trace=${A}`);
    await expect(panel(page)).toHaveAttribute("data-drawn", "yes");
    const box = await panel(page).evaluate((frame) => {
      const r = (s: string) => frame.querySelector(s)!.getBoundingClientRect();
      const body = r(".panel-body");
      const lineHeight = parseFloat(getComputedStyle(frame.querySelector(".trace-head")!).lineHeight);
      const scroll = frame.querySelector(".trace-scroll") as HTMLElement;
      return { body, head: r(".trace-head"), lineHeight, scroll: r(".trace-scroll"), scrolls: scroll.scrollHeight > scroll.clientHeight, overflow: getComputedStyle(scroll).overflowY, track: r(".waterfall > li .span-bar"), axis: r(".trace-axis .trace-ticks") };
    });
    // One header line, at the body's top.
    expect(Math.abs(box.head.top - box.body.top)).toBeLessThanOrEqual(4);
    expect(box.head.height).toBeLessThanOrEqual(box.lineHeight + 4);
    // The waterfall from under it to the body's bottom, scrolling what does not fit.
    expect(Math.abs(box.scroll.top - box.head.bottom)).toBeLessThanOrEqual(4);
    expect(Math.abs(box.scroll.bottom - box.body.bottom)).toBeLessThanOrEqual(4);
    expect(box.overflow).toBe("auto");
    expect(box.scrolls).toBe(true);
    // The time axis: most of the panel's width, and the axis's ticks on the bars' own track.
    expect(box.track.width).toBeGreaterThan(box.body.width * 0.45);
    expect(Math.abs(box.axis.left - box.track.left)).toBeLessThanOrEqual(2);
    expect(Math.abs(box.axis.right - box.track.right)).toBeLessThanOrEqual(2);
    // Each bar is drawn inside its track, never as tall as a row.
    const heights = await rows(page).locator(".span-bar").evaluateAll((tracks) => tracks.map((t) => [t.getBoundingClientRect().height, t.querySelector(".bar")!.getBoundingClientRect().height]));
    for (const [track, bar] of heights) expect(bar).toBeLessThanOrEqual(track + 0.5);
    // The axis stays in view as the spans scroll under it.
    await panel(page).locator(".trace-scroll").evaluate((s) => (s.scrollTop = s.scrollHeight));
    const after = await panel(page).evaluate((frame) => [frame.querySelector(".trace-axis")!.getBoundingClientRect().top, frame.querySelector(".trace-scroll")!.getBoundingClientRect().top]);
    expect(Math.abs(after[0] - after[1])).toBeLessThanOrEqual(2);
  });
}
