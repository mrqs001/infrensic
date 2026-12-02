import { expect, test, type Locator, type Page } from "@playwright/test";
import { boards, dashboard } from "./boards";
import { HOUR, SECOND, Status, open, serve, violations, type Answerer } from "./mock";
import { STATE } from "../src/dash/palette";

// The logs panel: lines of one app-logs query, each its time, its severity as a word
// with its tone, its service and its body, then the panel's fields as pairs. A search filters the
// lines held, in the page, and a link searches every line in Explore's Logs. A line opens the
// panels named, or Traces at its trace, or itself in place. More lines than shown, a refusal and
// an empty answer are said in words; the lines fill the body.
test.use({ timezoneId: "UTC", viewport: { width: 1440, height: 900 } });

const V = 1_800_000_000_000_000_000n + 21_731n * SECOND;
const F = V - HOUR;
const heldAt = (more = "") => `?view=board&project=standin&dash=overview&dv=1&pv=2&from=${F}&to=${V}&v=${V}&k=7${more}`;
const params = (page: Page) => new URL(page.url()).searchParams;
const panel = (page: Page, id: string) => page.locator(`section.panel-frame[data-panel="${id}"]`);
const lines = (p: Locator) => p.locator(".logs-line");
const notes = (p: Locator) => p.locator(".logs-notes");
const search = (p: Locator) => p.getByRole("searchbox", { name: "Search the lines held" });
const said = async (p: Locator) => JSON.parse((await p.getAttribute("data-said"))!) as string[];

const of = (url: URL) => ({ k: BigInt(url.searchParams.get("k")!), from: BigInt(url.searchParams.get("from")!), to: BigInt(url.searchParams.get("to")!), project: { name: "standin", version: 2n } });
const id = (n: number) => `${n.toString(16).padStart(2, "0")}${"c0ffee".repeat(5)}`;

const ROUTES = ["/api/orders", "/api/basket", "/api/search", "/customers/{id}"];
/** Line i of orchard's backend: every third an error of 500, the odd ones with no trace. */
const line = (i: number, more: Record<string, unknown> = {}) => ({
  time_ns: V - BigInt(i) * SECOND - 7_000_000n,
  observed_ns: V - BigInt(i) * SECOND,
  severity: i % 3 === 0 ? "ERROR" : "INFO",
  severity_number: i % 3 === 0 ? 17 : 9,
  event_name: "http_request_completed",
  service: "orchard-api",
  body: i % 3 === 0 ? `request ${i} failed: upstream timed out` : `request ${i} completed`,
  attrs: { route: ROUTES[i % ROUTES.length], status_code: i % 3 === 0 ? "500" : "200", duration_ms: String(10 + i) },
  resource: { "service.name": "orchard-api", "k8s.pod.name": "backend-7d9f" },
  trace_id: i % 2 === 0 ? id(i) : "",
  span_id: i % 2 === 0 ? "00f067aa0ba902b7" : "",
  k: 7,
  ordinal: i,
  source_id: "1",
  ...more,
});
const logsAnswer = (url: URL, held: unknown[], cursor: string | null = null, availableFrom: bigint = 0n) => ({ ...of(url), available_from: availableFrom, lines: held, cursor, ties: [] });
const SIX = [0, 1, 2, 3, 4, 5].map((i) => line(i));

function answers(logs: (url: URL) => unknown = (url) => logsAnswer(url, SIX)): Answerer {
  return (url) => {
    if (url.pathname === "/v1/app/logs") return logs(url);
    if (url.pathname.startsWith("/v1/app/traces/")) return { trace_id: url.pathname.split("/").pop(), available_from: 0, missing_root: false, spans: [] };
    if (url.pathname === "/v1/app/logs/values") return { ...of(url), available_from: 0, field: url.searchParams.get("field"), values: [{ value: id(4), count: 3 }], truncated: false, ties: [] };
    return undefined;
  };
}

const logs = (pid: string, grid: { x: number; y: number; w: number; h: number }, query: Record<string, unknown> = {}, options?: Record<string, unknown>) => ({ id: pid, type: "logs", title: pid, grid, ...(options ? { options } : {}), queries: [{ id: "a", kind: "app-logs", ...query }] });
const FIELDS = { fields: ["attr.route", "attr.status_code", "attr.region"] };

async function board(page: Page, context: Parameters<typeof serve>[0], panels: unknown[], also: Answerer = answers(), more: Record<string, unknown> = {}, at = heldAt()) {
  const made = boards({ dashboards: { standin: { overview: [dashboard("standin", "Lines", panels, more)] } } }, also);
  await serve(context, made.api);
  await open(page, at);
  return made.world;
}

test("each line is its time, its severity as a word with its tone, its service, its body and its fields", async ({ page, context }) => {
  const held = [line(0, { attrs: { route: "/api/orders", status_code: "500", region: "eu" } }), line(1), line(2, { severity: "", severity_number: 13 }), line(4, { severity: "", severity_number: 0 })];
  await board(page, context, [logs("lines", { x: 0, y: 0, w: 24, h: 6 }, {}, FIELDS)], answers((url) => logsAnswer(url, held)));
  const p = panel(page, "lines");
  await expect(p).toHaveAttribute("data-drawn", "yes");
  await expect(lines(p)).toHaveCount(4);
  await expect(p).toHaveAttribute("data-values", "4");
  const first = lines(p).nth(0);
  await expect(first.locator(".logs-time")).toHaveText("14:02:10.993");
  await expect(first.locator(".logs-time")).toHaveAttribute("title", /14:02:10\.993000000$/);
  await expect(first.locator(".logs-sev")).toHaveText("ERROR");
  await expect(first.locator(".logs-service")).toHaveText("orchard-api");
  await expect(first.locator(".logs-body")).toHaveText("request 0 failed: upstream timed out");
  // The fields, as pairs in the order named: each key and its value.
  await expect(first.locator(".logs-field")).toHaveText(["route/api/orders", "status_code500", "regioneu"]);
  await expect(first.locator(".logs-field .key")).toHaveText(["route", "status_code", "region"]);
  // A field a line lacks is left out, not drawn as empty.
  await expect(lines(p).nth(1).locator(".logs-field .key")).toHaveText(["route", "status_code"]);
  // A severity is a word: from its number when the line gives no text, and said as having none when it has neither.
  await expect(lines(p).nth(2).locator(".logs-sev")).toHaveText("WARN");
  await expect(lines(p).nth(3).locator(".logs-sev")).toHaveText("–");
  await expect(lines(p).nth(3).locator(".logs-sev")).toHaveAttribute("title", "This line has no severity.");
  // Its tone: an error wears the failing mark beside its word; an info or a warning line wears no state colour.
  await expect(first).toHaveAttribute("data-tone", "error");
  await expect(first.locator(".logs-sev .state-icon[data-state=failing]")).toHaveCount(1);
  for (const i of [1, 2, 3]) {
    const l = lines(p).nth(i);
    await expect(l.locator(".state-icon")).toHaveCount(0);
    const colours = await l.evaluate((el) => [el, ...el.querySelectorAll("*")].flatMap((e) => { const s = getComputedStyle(e); return [s.color, s.backgroundColor, s.borderLeftColor, s.boxShadow]; }).join(" "));
    for (const state of [STATE.fine, STATE.slow, STATE.failing]) {
      const [r, g, b] = [1, 3, 5].map((j) => parseInt(state.slice(j, j + 2), 16));
      expect(colours, `line ${i}`).not.toContain(`rgb(${r}, ${g}, ${b})`);
    }
  }
  await expect(lines(p).nth(1)).toHaveAttribute("data-tone", "info");
  await expect(lines(p).nth(2)).toHaveAttribute("data-tone", "warn");
  // The word is in ink: the colour is on the mark alone.
  const ink = await first.locator(".logs-sev").evaluate((el) => getComputedStyle(el).color);
  expect(ink).not.toBe("rgb(255, 92, 138)");
  expect(await violations(page)).toEqual([]);
});

test("the server's order is kept, and with no fields named a line has no pairs", async ({ page, context }) => {
  const held = [line(3), line(0), line(5)];
  await board(page, context, [logs("slowest", { x: 0, y: 0, w: 24, h: 6 }, { order: "attr.duration_ms:desc" })], answers((url) => logsAnswer(url, held)));
  const p = panel(page, "slowest");
  await expect(p).toHaveAttribute("data-drawn", "yes");
  await expect(lines(p).locator(".logs-body")).toHaveText(["request 3 failed: upstream timed out", "request 0 failed: upstream timed out", "request 5 completed"]);
  await expect(p.locator(".logs-field")).toHaveCount(0);
  expect(await said(p)).toEqual([]);
  expect(await violations(page)).toEqual([]);
});

test("the search filters the lines held, in the page, and its link searches every line in Logs", async ({ page, context }) => {
  const query = { where: ["service=orchard-api", "attr.route!=/healthz"], or: ["severity=ERROR", "attr.status_code>=500"] };
  const world = await board(page, context, [logs("lines", { x: 0, y: 0, w: 24, h: 6 }, query, FIELDS)]);
  const p = panel(page, "lines");
  await expect(p).toHaveAttribute("data-drawn", "yes");
  await expect(p.locator(".logs-count")).toHaveText("6 lines held");
  const asked = world.of("/v1/app/logs").length;
  expect(asked).toBe(1);
  // The link, before any search: the question's conditions and the range, held at its K.
  const link = p.getByRole("link", { name: "Search every line in Logs" });
  const before = new URLSearchParams((await link.getAttribute("href"))!);
  expect(before.get("view")).toBe("logs");
  for (const [name, value] of [["from", F], ["to", V], ["v", V], ["k", 7n]] as const) expect(before.get(name), name).toBe(String(value));
  expect(before.getAll("where")).toEqual(query.where);
  expect(before.getAll("or")).toEqual(query.or);
  expect(before.get("text")).toBeNull();
  // Text in the body, as the server finds it: by its case.
  await search(p).fill("failed");
  await expect(lines(p)).toHaveCount(2);
  await expect(lines(p).locator(".logs-body")).toHaveText(["request 0 failed: upstream timed out", "request 3 failed: upstream timed out"]);
  await expect(p.locator(".logs-count")).toHaveText("2 of the 6 lines held match");
  await expect(p).toHaveAttribute("data-values", "2");
  expect(await said(p)).toEqual(["2 of the 6 lines held match"]);
  await search(p).fill("Failed");
  await expect(p.locator(".logs-count")).toHaveText("0 of the 6 lines held match");
  await expect(lines(p)).toHaveCount(0);
  await expect(p.locator(".logs-none")).toHaveText("No line held has “Failed” in its body.");
  await search(p).fill("completed");
  await expect(p.locator(".logs-count")).toHaveText("4 of the 6 lines held match");
  // The link carries the text, and the range and conditions as before.
  const after = new URLSearchParams((await link.getAttribute("href"))!);
  expect(after.get("text")).toBe("completed");
  for (const name of ["view", "from", "to", "v", "k"]) expect(after.get(name), name).toBe(before.get(name));
  expect(after.getAll("where")).toEqual(query.where);
  // The search never asks the server again.
  await page.waitForTimeout(300);
  expect(world.of("/v1/app/logs").length).toBe(asked);
  // Emptied, every line is back.
  await search(p).fill("");
  await expect(lines(p)).toHaveCount(6);
  await expect(p.locator(".logs-count")).toHaveText("6 lines held");
  // The link opens Logs with that text and range, and Back returns to the board.
  await search(p).fill("completed");
  await link.click();
  await expect.poll(() => params(page).get("view")).toBe("logs");
  expect(params(page).get("text")).toBe("completed");
  expect(params(page).get("from")).toBe(String(F));
  expect(params(page).get("k")).toBe("7");
  await page.goBack();
  await expect.poll(() => params(page).get("view")).toBe("board");
  await expect(panel(page, "lines")).toHaveAttribute("data-drawn", "yes");
  expect(await violations(page)).toEqual([]);
});

test("the search's link takes the query's own text when the search has none", async ({ page, context }) => {
  await board(page, context, [logs("lines", { x: 0, y: 0, w: 24, h: 6 }, { text: "request" })]);
  const p = panel(page, "lines");
  await expect(p).toHaveAttribute("data-drawn", "yes");
  const href = () => p.getByRole("link", { name: "Search every line in Logs" }).getAttribute("href");
  expect(new URLSearchParams((await href())!).get("text")).toBe("request");
  await search(p).fill("failed");
  expect(new URLSearchParams((await href())!).get("text")).toBe("failed");
  expect(await violations(page)).toEqual([]);
});

const TRACE_VAR = { name: "trace", title: "Trace", query: { kind: "log-values", field: "trace_id" } };
const request = { id: "request", type: "trace", title: "The request", grid: { x: 12, y: 0, w: 12, h: 6 }, queries: [{ id: "a", kind: "trace", trace_id: "$trace" }] };

test("a line opens the request panel, setting trace to its trace_id; a held link keeps its V and K", async ({ page, context }) => {
  const world = await board(page, context, [logs("lines", { x: 0, y: 0, w: 12, h: 6 }, {}, { opens: ["request"] }), request], answers(), { variables: [TRACE_VAR] });
  const p = panel(page, "lines");
  await expect(p).toHaveAttribute("data-drawn", "yes");
  const before = params(page);
  expect(before.get("var.trace")).toBeNull();
  await expect(lines(p).nth(2)).toHaveAttribute("tabindex", "0");
  await expect(lines(p).nth(2)).toHaveAttribute("data-opens", "panels");
  await lines(p).nth(2).click();
  await expect.poll(() => params(page).get("var.trace")).toBe(id(2));
  for (const name of ["from", "to", "v", "k", "dv", "pv"]) expect(params(page).get(name), name).toBe(before.get(name));
  const drawer = page.getByRole("complementary");
  await expect(drawer).toBeVisible();
  await expect(drawer.locator('[data-panel="request"]')).toHaveAttribute("data-drawn", "yes");
  // The panel is not asked again: its question does not read $trace.
  expect(world.of("/v1/app/logs").length).toBe(1);
  // Another line, by Enter.
  await page.keyboard.press("Escape");
  await expect(drawer).toHaveCount(0);
  await lines(p).nth(4).focus();
  await page.keyboard.press("Enter");
  await expect.poll(() => params(page).get("var.trace")).toBe(id(4));
  for (const name of ["from", "to", "v", "k"]) expect(params(page).get(name), name).toBe(before.get(name));
  expect(await violations(page)).toEqual([]);
});

// A line acts for what it holds: one with no trace never opens the request with the trace chosen
// before, even right after a line that had one. The drawer says the line names none.
test("with opens, a line with no trace opens the panels, says it names no trace, and shows nothing of the one chosen before", async ({ page, context }) => {
  // The request panel is opened alone, in the drawer: it is not on the grid.
  const drawerOnly = { ...request, grid: { x: 0, y: 12, w: 12, h: 6 } };
  await board(page, context, [logs("lines", { x: 0, y: 0, w: 12, h: 6 }, {}, { opens: ["request"] }), drawerOnly], answers(), { variables: [TRACE_VAR] }, heldAt(`&var.trace=${id(4)}`));
  const p = panel(page, "lines");
  await expect(p).toHaveAttribute("data-drawn", "yes");
  await expect(lines(p).nth(1)).toHaveAttribute("data-opens", "panels");
  await expect(lines(p).nth(1)).not.toHaveAttribute("aria-expanded");
  // Which lines carry a trace is marked, for a click that must open one.
  await expect(lines(p).nth(1)).not.toHaveAttribute("data-traced");
  await expect(lines(p).nth(2)).toHaveAttribute("data-traced", "yes");
  const drawer = page.getByRole("complementary");
  const words = "The request: this line names no trace_id, which the panel reads as $trace. Nothing of an earlier trace is shown.";
  // From the address's choice: the line with none.
  await lines(p).nth(1).click();
  await expect(drawer.locator("[data-unbound=request]")).toHaveText(words);
  await expect(drawer.locator('[data-panel="request"]')).toHaveCount(0);
  // It does not open in place: the panels named are what it opens.
  await expect(p.locator(".logs-detail")).toHaveCount(0);
  // A line with a trace opens it; the line after, with none, shows nothing of it.
  await page.keyboard.press("Escape");
  await lines(p).nth(2).click();
  await expect.poll(() => params(page).get("var.trace")).toBe(id(2));
  await expect(drawer.locator('[data-panel="request"]')).toHaveAttribute("data-drawn", "yes");
  await page.keyboard.press("Escape");
  await expect(drawer).toHaveCount(0);
  await lines(p).nth(3).click();
  await expect(drawer.locator("[data-unbound=request]")).toHaveText(words);
  await expect(drawer.locator('[data-panel="request"]')).toHaveCount(0);
  await expect(drawer).not.toContainText(id(2));
  expect(await violations(page)).toEqual([]);
});

test("with no opens, a line with a trace opens Traces at it; a line with none opens in place with all its attributes", async ({ page, context }) => {
  const held = [...SIX.slice(0, 5), line(5, { observed_ns: 0, severity_number: 0, attrs: { note: "a\nb" } })];
  await board(page, context, [logs("lines", { x: 0, y: 0, w: 24, h: 8 }, {}, FIELDS)], answers((url) => logsAnswer(url, held)));
  const p = panel(page, "lines");
  await expect(p).toHaveAttribute("data-drawn", "yes");
  // An observed time and a severity number of 0 are none, and are not listed; two lines are listed apart.
  await lines(p).nth(5).click();
  await expect(p.locator(".logs-detail dt")).toHaveText(["time_ns", "severity", "event_name", "service", "source_id", "attr.note", "resource.k8s.pod.name", "resource.service.name", "body"]);
  await expect(p.locator(".logs-detail dd").nth(5)).toHaveText("a\nb");
  await lines(p).nth(5).click();
  // A line with no trace: in place, by mouse, and closed again; then by key.
  const lone = lines(p).nth(1);
  await expect(lone).toHaveAttribute("data-opens", "place");
  await expect(lone).toHaveAttribute("aria-expanded", "false");
  await lone.click();
  await expect(lone).toHaveAttribute("aria-expanded", "true");
  const detail = p.locator(".logs-detail");
  await expect(detail).toHaveCount(1);
  const pairs = await detail.locator("dt").allTextContents();
  expect(pairs).toEqual(["time_ns", "observed_ns", "severity", "severity_number", "event_name", "service", "source_id", "attr.duration_ms", "attr.route", "attr.status_code", "resource.k8s.pod.name", "resource.service.name", "body"]);
  await expect(detail.locator("dd").nth(pairs.indexOf("attr.duration_ms"))).toHaveText("11");
  await expect(detail.locator("dd").nth(pairs.indexOf("time_ns"))).toHaveText(/14:02:09\.993000000$/);
  expect(params(page).get("view")).toBe("board");
  await lone.click();
  await expect(detail).toHaveCount(0);
  await lone.focus();
  await page.keyboard.press("Enter");
  await expect(lone).toHaveAttribute("aria-expanded", "true");
  await page.keyboard.press("Enter");
  await expect(lone).toHaveAttribute("aria-expanded", "false");
  // A line with a trace: Traces, at it; Back returns to the board.
  const traced = lines(p).nth(2);
  await expect(traced).toHaveAttribute("data-opens", "trace");
  await expect(traced).not.toHaveAttribute("aria-expanded");
  await traced.click();
  await expect.poll(() => params(page).get("view")).toBe("traces");
  expect(params(page).get("open")).toBe(id(2));
  await page.goBack();
  await expect.poll(() => params(page).get("view")).toBe("board");
  await expect(panel(page, "lines")).toHaveAttribute("data-drawn", "yes");
  expect(await violations(page)).toEqual([]);
});

test("more lines than shown, a refusal, an empty answer and retention are each said in words", async ({ page, context }) => {
  const also: Answerer = (url) => {
    if (url.pathname !== "/v1/app/logs") return undefined;
    const text = url.searchParams.get("text");
    const order = url.searchParams.get("order");
    if (text === "refused") return new Status(400, "order takes newest, or FIELD:desc or FIELD:asc, not \"slowest\"");
    if (text === "none") return logsAnswer(url, []);
    if (text === "kept") return logsAnswer(url, [line(1)], null, F + 20n * 60n * SECOND);
    if (order) return logsAnswer(url, [line(3), line(0)], "next");
    return logsAnswer(url, [line(0), line(1)], "next");
  };
  await board(page, context, [
    logs("more", { x: 0, y: 0, w: 12, h: 5 }, { limit: 2, where: ["service=orchard-api"] }),
    logs("slowest", { x: 12, y: 0, w: 12, h: 5 }, { limit: 2, order: "attr.duration_ms:desc" }),
    logs("refused", { x: 0, y: 5, w: 12, h: 5 }, { text: "refused" }),
    logs("empty", { x: 12, y: 5, w: 12, h: 5 }, { text: "none" }),
    logs("kept", { x: 0, y: 10, w: 12, h: 5 }, { text: "kept" }),
  ], also);
  for (const pid of ["more", "slowest", "refused", "empty", "kept"]) await expect(panel(page, pid), pid).toHaveAttribute("data-drawn", "yes");
  const more = panel(page, "more");
  await expect(lines(more)).toHaveCount(2);
  await expect(notes(more)).toHaveText("More lines than shown: the newest 2. Open them in Logs.");
  expect(await said(more)).toEqual(["More lines than shown: the newest 2."]);
  // Its link opens the question's lines in Logs, with no search's text.
  await search(more).fill("failed");
  const open = new URLSearchParams((await notes(more).getByRole("link", { name: "Open them in Logs" }).getAttribute("href"))!);
  expect(open.get("view")).toBe("logs");
  expect(open.getAll("where")).toEqual(["service=orchard-api"]);
  expect(open.get("text")).toBeNull();
  expect(open.get("k")).toBe("7");
  // Another order: what the lines are the first of.
  await expect(notes(panel(page, "slowest"))).toHaveText("More lines than shown: the first 2 by attr.duration_ms, largest first. Open them in Logs.");
  // Refused: its words, and no line.
  const refused = panel(page, "refused");
  await expect(refused.locator(".panel-said")).toHaveText('order takes newest, or FIELD:desc or FIELD:asc, not "slowest"');
  await expect(lines(refused)).toHaveCount(0);
  await expect(refused).toHaveAttribute("data-values", "0");
  // Empty.
  const empty = panel(page, "empty");
  await expect(empty.locator(".panel-said")).toHaveText("No lines in this range match.");
  await expect(lines(empty)).toHaveCount(0);
  expect(await said(empty)).toEqual(["No lines in this range match."]);
  // Before what the server keeps.
  await expect(notes(panel(page, "kept"))).toHaveText("Lines before 13:22:11 are past the server's retention: none is kept that far back.");
  expect(await violations(page)).toEqual([]);
});

test("no line, asked before what the server keeps, says retention and not that no line matched", async ({ page, context }) => {
  const kept = F + 20n * 60n * SECOND;
  const also: Answerer = (url) => (url.pathname === "/v1/app/logs" ? logsAnswer(url, [], null, url.searchParams.get("text") === "gone" ? kept : 0n) : undefined);
  await board(page, context, [logs("gone", { x: 0, y: 0, w: 12, h: 5 }, { text: "gone" }), logs("whole", { x: 12, y: 0, w: 12, h: 5 }, { text: "whole" })], also);
  for (const pid of ["gone", "whole"]) await expect(panel(page, pid), pid).toHaveAttribute("data-drawn", "yes");
  const gone = panel(page, "gone");
  await expect(gone.locator(".panel-said")).toHaveText("Lines before 13:22:11 are past the server's retention: none is kept that far back.");
  expect(await said(gone)).toEqual(["Lines before 13:22:11 are past the server's retention: none is kept that far back."]);
  await expect(lines(gone)).toHaveCount(0);
  // A whole answer with no line: none matched.
  await expect(panel(page, "whole").locator(".panel-said")).toHaveText("No lines in this range match.");
  expect(await violations(page)).toEqual([]);
});

test("the search sits in one line, and the lines fill the rest of the body, at heights 4 and 8", async ({ page, context }) => {
  const many = Array.from({ length: 60 }, (_, i) => line(i));
  await board(
    page,
    context,
    [logs("short", { x: 0, y: 0, w: 12, h: 4 }, { limit: 60 }, FIELDS), logs("tall", { x: 12, y: 0, w: 12, h: 8 }, { limit: 60 }, FIELDS), logs("cut", { x: 0, y: 4, w: 12, h: 4 }, { limit: 60, text: "request" })],
    answers((url) => logsAnswer(url, many, url.searchParams.get("text") ? "next" : null)),
  );
  for (const pid of ["short", "tall", "cut"]) {
    const p = panel(page, pid);
    await expect(p).toHaveAttribute("data-drawn", "yes");
    const body = (await p.locator(".panel-body").boundingBox())!;
    const head = (await p.locator(".logs-head").boundingBox())!;
    const box = (await p.locator(".logs-lines").boundingBox())!;
    const foot = (await notes(p).count()) > 0 ? (await notes(p).boundingBox())! : null;
    // The search is one line at the top.
    expect(Math.abs(head.y - body.y), pid).toBeLessThanOrEqual(2);
    expect(head.height, pid).toBeLessThanOrEqual(30);
    // The lines take every other px of the body, its whole width.
    const bottom = foot ? foot.y - (foot.y - (box.y + box.height)) : body.y + body.height;
    expect(box.y - (head.y + head.height), pid).toBeLessThanOrEqual(8);
    expect(Math.abs(box.y + box.height - bottom), pid).toBeLessThanOrEqual(4);
    if (!foot) expect(Math.abs(box.y + box.height - (body.y + body.height)), pid).toBeLessThanOrEqual(4);
    expect(Math.abs(box.width - body.width), pid).toBeLessThanOrEqual(4);
    // Sixty lines overflow it, and it scrolls.
    expect(await p.locator(".logs-lines").evaluate((el) => el.scrollHeight > el.clientHeight), pid).toBe(true);
    // Each line is one dense row.
    const row = (await lines(p).first().boundingBox())!;
    expect(row.height, pid).toBeLessThanOrEqual(24);
  }
  expect(await violations(page)).toEqual([]);
});
