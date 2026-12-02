import { expect, test, type Locator, type Page } from "@playwright/test";
import { boards, held, project } from "./boards";
import { END, HOUR, MINUTE, SECOND, Status, graph, open, serve, violations, type Answerer } from "./mock";

// Logs, Traces and Platform by project. Every question of the three views is asked
// with the scope's parameters, and with `part` when one is chosen; an answer is drawn only for the
// scope, project version and part it answers; a refusal is said in its words in place of the
// lines; Everything else asks `unclaimed=yes`, and a trace by its ID is asked there of everything,
// which the page says. Lines and the waterfall fill the view.
//
// The signals routes are answered here as crates/infr-server answers them (api.rs's `asking`, and
// questions.rs's unclaimed rules): a part not in the project at its version, or one that reads no
// rows, is a 400 in words; every scoped answer names its project, its version and its part.
test.use({ timezoneId: "UTC" });

const F = END - HOUR;
const V = END - MINUTE;
const HELD = `from=${F}&to=${END}&v=${V}&k=4000`;
const search = (page: Page) => new URL(page.url()).search;

const BACKEND = { id: "backend", workload: { authority: "cluster:lab", kind: "K8s", namespace: "orchard", name: "backend" } };
const FRONTEND = { id: "frontend", title: "The shop's pages", source: { "service.name": "orchard-frontend" } };
const PIPELINE = { id: "pipeline", title: "Nightly import" };
const PROJECTS = {
  // Version 2 of orchard has no frontend.
  orchard: [project("orchard", "Orchard", "overview", [BACKEND, FRONTEND, PIPELINE]), project("orchard", "Orchard", "overview", [BACKEND, PIPELINE])],
  "lab-stack": [project("lab-stack", "The lab", "overview", [{ id: "collector", workload: { authority: "cluster:lab", kind: "K8s", namespace: "orchard", name: "otel-collector" } }])],
};
const docs = Object.fromEntries(Object.entries(PROJECTS).map(([name, texts]) => [name, texts.map((t) => JSON.parse(t) as { parts: { id: string; workload?: unknown; source?: unknown }[] })]));

const registry = {
  projects: Object.entries(PROJECTS).map(([name, versions]) => ({ name, version: versions.length })),
  moment: "00000000000000000000000000000002.00000000000000000000000000000001",
};

/** What the lines and traces of a question are of, as words its rows carry: the part, the project, or the scope. */
function labelOf(q: URLSearchParams): string {
  const p = q.get("project");
  if (p !== null) return q.get("part") ?? p;
  return q.get("unclaimed") === "yes" ? "unclaimed" : "everything";
}

const line = (label: string, i: number) => ({ time_ns: END - BigInt(i + 1) * SECOND, observed_ns: 0, severity: "INFO", severity_number: 9, event_name: "", body: `a line of ${label}, ${i}`, attrs: { request_id: `req-${label}-${i}` }, resource: {}, service: label, source_id: "1", trace_id: `t${label.replace(/\W/g, "")}${i}`, span_id: "s", k: 100 - i, ordinal: 0 });
const span = (trace: string, id: string, parent: string, at: number, service: string) => ({ trace_id: trace, span_id: id, parent_span_id: parent, name: `op ${id}`, kind: "server", service, start_ns: END - 60n * SECOND + BigInt(at) * 1_000_000n, duration_ns: BigInt(40 - at * 4) * 1_000_000n, status: "ok", status_message: "", attrs: {}, events: [] });

/**
 * The signals routes as the server answers them. `lines` is how many lines a page holds, a
 * cursor following while there are more (`pages` pages in all).
 */
function signals(lines = 30, pages = 1): Answerer {
  return (url) => {
    const q = url.searchParams;
    if (url.pathname === "/v1/graph" && q.has("unclaimed")) return { ...graph(BigInt(q.get("at")!), BigInt(q.get("k")!)), outside: [], ...registry };
    const trace = /^\/v1\/app\/traces\/(\w+)$/.exec(url.pathname)?.[1];
    if (!trace && !["/v1/app/logs", "/v1/app/logs/stats", "/v1/app/logs/values", "/v1/app/traces"].includes(url.pathname)) return undefined;
    const name = q.get("project");
    const part = q.get("part");
    if (q.get("unclaimed") === "yes" && (name !== null || part !== null)) return new Status(400, "unclaimed=yes asks what no project claims: ask it without project and part");
    if (trace && q.get("unclaimed") === "yes") return new Status(400, "this route does not answer unclaimed=yes: what no project claims is asked of /v1/graph, /v1/workload, /v1/metrics, /v1/service, /v1/app/sources, /v1/app/series, /v1/app/metrics, and the logs and traces routes");
    let said: Record<string, unknown> = q.has("unclaimed") ? registry : {};
    if (name !== null) {
      const versions = docs[name];
      if (!versions) return new Status(404, `no project ${name}`);
      const version = Number(q.get("project_version") ?? versions.length);
      const doc = versions[version - 1];
      if (!doc) return new Status(404, `the project ${name} has no version ${version}`);
      if (part !== null) {
        const p = doc.parts.find((x) => x.id === part);
        if (!p) return new Status(400, `no part ${part} in project ${name} at version ${version}`);
        if (!p.workload && !p.source) return new Status(400, `the part ${part} reads no rows by itself: ask the project with the conditions that pick its rows`);
      }
      said = { project: { name, version: BigInt(version), ...(part === null ? {} : { part }) } };
    }
    const label = labelOf(q);
    const k = BigInt(q.get("k") ?? "4000");
    const window = { k, from: BigInt(q.get("from") ?? "0"), to: BigInt(q.get("to") ?? "0"), available_from: 0 };
    if (trace) return { k, trace_id: trace, available_from: 0, missing_root: false, spans: [span(trace, "root", "", 0, label), span(trace, "db", "root", 2, `${label}-store`), span(trace, "cache", "root", 5, `${label}-cache`)], ties: [], ...said };
    switch (url.pathname) {
      case "/v1/app/logs": {
        const page = q.get("cursor") ? Number(q.get("cursor")!.split(":")[1]) : 0;
        const size = Math.min(lines, Number(q.get("limit") ?? "100"));
        const rows = Array.from({ length: size }, (_, i) => line(label, page * size + i));
        return { ...window, lines: rows, cursor: page + 1 < pages ? `c:${page + 1}` : null, ties: [], ...said };
      }
      case "/v1/app/logs/stats":
        return { ...window, step_s: null, steps: [window.from], aggs: q.getAll("agg"), groups: [{ by: {}, values: Object.fromEntries(q.getAll("agg").map((a) => [a, lines * pages])), left_out: {} }], truncated: false, ties: [], ...said };
      case "/v1/app/logs/values":
        return { ...window, field: q.get("field"), values: [{ value: label, count: lines }], truncated: false, ties: [], ...said };
      default:
        return { ...window, order: q.get("order"), traces: Array.from({ length: 12 }, (_, i) => ({ trace_id: `t${label.replace(/\W/g, "")}${i}`, start_ns: END - BigInt(i + 2) * MINUTE, root_name: `GET /${label}/${i}`, root_service: label, root_duration_ns: BigInt(40 - i) * 1_000_000n, spans: 3, errors: i === 3 ? 1 : 0, missing_root: false })), truncated: false, ties: [], note: "a trace is picked by its spans in the window", ...said };
    }
  };
}

/** The world: boards.ts's, with orchard and lab-stack as above, the signals answered as the server does, and `first` before them. */
function signalWorld(first?: Answerer, lines = 30, pages = 1) {
  const s = signals(lines, pages);
  return boards({ projects: PROJECTS }, async (url, request) => (first ? await first(url, request) : undefined) ?? s(url, request));
}

const SIGNALS = /^\/v1\/app\/(logs|traces)/;
const params = (u: URL) => [u.pathname, u.searchParams.get("project"), u.searchParams.get("project_version"), u.searchParams.get("part"), u.searchParams.get("unclaimed")];
const logs = (page: Page) => page.getByRole("region", { name: "Log lines" });
/** What a trace opened from orchard's part backend says it shows. */
const WHOLE = "The whole request in orchard, every part it touched, not backend's spans alone: each span names its service.";

test("each question of Logs carries the scope's parameters and the part, and a board's part link is chosen in the menu", async ({ page, context }) => {
  const { world, api } = signalWorld();
  await serve(context, api);
  const address = `?view=logs&project=orchard&pv=1&${HELD}&part=backend`;
  await open(page, address);
  await expect(page.locator("table.lines tbody tr")).toHaveCount(30);
  await expect(page.locator("table.lines td.body").first()).toHaveText("a line of backend, 0");
  // The menu lists orchard's parts that read rows at version 1, and the whole project; the pipeline reads none.
  const menu = page.getByTestId("part");
  await expect(menu).toHaveValue("backend");
  await expect(menu.locator("option")).toHaveText(["all of orchard", "backend", "frontend: The shop's pages"]);
  await expect(page.getByTestId("scope-note")).toHaveText("Lines of orchard's part backend alone");
  await expect(page.getByTestId("lines-count")).toHaveText("30 lines in the range");
  const asked = world.asked.map((a) => a.url).filter((u) => SIGNALS.test(u.pathname));
  expect(new Set(asked.map((u) => u.pathname))).toEqual(new Set(["/v1/app/logs", "/v1/app/logs/stats", "/v1/app/logs/values"]));
  for (const u of asked) expect(params(u)).toEqual([u.pathname, "orchard", "1", "backend", null]);
  for (const u of asked) expect([u.searchParams.get("from"), u.searchParams.get("to"), u.searchParams.get("k")]).toEqual([String(F), String(END), "4000"]);
  // A held address stays held, and as it was given.
  expect(search(page)).toBe(address);
  // A request opened: its lines are the part's; its trace is the whole request in orchard, with no part, and says so.
  await page.getByRole("button", { name: "Its request" }).first().click();
  await expect(page.locator(".request .waterfall li")).toHaveCount(3);
  await expect(page.locator(".request").getByTestId("trace-scope")).toHaveText(WHOLE);
  const all = world.asked.map((a) => a.url).filter((u) => SIGNALS.test(u.pathname));
  for (const u of all.filter((u) => !u.pathname.startsWith("/v1/app/traces/"))) expect(params(u)).toEqual([u.pathname, "orchard", "1", "backend", null]);
  expect(all.filter((u) => u.pathname.startsWith("/v1/app/traces/")).map(params)).toEqual([["/v1/app/traces/tbackend0", "orchard", "1", null, null]]);
  expect(await violations(page)).toEqual([]);
});

test("a logs panel's search opens Logs at its text, where and or, of its project", async ({ page, context }) => {
  const { world, api } = signalWorld();
  await serve(context, api);
  const address = `?view=logs&project=orchard&pv=1&${HELD}&where=service%3Dorchard-api&or=severity%3DERROR&or=attr.status_code%3E%3D500&text=timeout`;
  await open(page, address);
  await expect(page.locator("table.lines tbody tr")).toHaveCount(30);
  await expect(logs(page).getByLabel("Text in the line")).toHaveValue("timeout");
  await expect(page.locator(".chips li")).toHaveText([/service=orchard-api/, /or severity=ERROR/, /or attr\.status_code>=500/]);
  const first = world.asked.map((a) => a.url).find((u) => u.pathname === "/v1/app/logs")!;
  expect([first.searchParams.getAll("where"), first.searchParams.getAll("or"), first.searchParams.get("text"), first.searchParams.get("project"), first.searchParams.get("part")]).toEqual([["service=orchard-api"], ["severity=ERROR", "attr.status_code>=500"], "timeout", "orchard", null]);
  await expect(page.getByTestId("part")).toHaveValue("");
  expect(search(page)).toBe(address);
});

test("another part chosen is asked, held, and the part before's lines are never shown under it", async ({ page, context }) => {
  const gate = held();
  const { world, api } = signalWorld(async (url) => {
    if (url.pathname === "/v1/app/logs" && url.searchParams.get("part") === "frontend") await gate.until;
    return undefined;
  });
  await serve(context, api);
  await open(page, `?view=logs&project=orchard&pv=1&${HELD}&part=backend`);
  await expect(page.locator("table.lines td.body").first()).toHaveText("a line of backend, 0");
  await page.getByTestId("part").selectOption("frontend");
  expect(search(page)).toBe(`?view=logs&project=orchard&pv=1&${HELD}&part=frontend`);
  // backend's lines, kept while frontend's are read, would be backend's under frontend's name.
  await expect(page.locator("table.lines")).toHaveCount(0);
  await page.waitForTimeout(300);
  await expect(page.locator("table.lines")).toHaveCount(0);
  gate.letGo();
  await expect(page.locator("table.lines td.body").first()).toHaveText("a line of frontend, 0");
  const last = world.asked.map((a) => a.url).filter((u) => u.pathname === "/v1/app/logs").at(-1)!;
  expect(params(last)).toEqual(["/v1/app/logs", "orchard", "1", "frontend", null]);
  // The whole project again: no part asked.
  await page.getByTestId("part").selectOption("");
  await expect(page.locator("table.lines td.body").first()).toHaveText("a line of orchard, 0");
  expect(search(page)).toBe(`?view=logs&project=orchard&pv=1&${HELD}`);
  await expect(page.getByTestId("scope-note")).toHaveCount(0);
});

test("a part not in the project at its version, and a placement cut by its bounds, are refusals said in place of the lines", async ({ page, context }) => {
  const { api } = signalWorld((url) => (url.pathname === "/v1/app/traces" && url.searchParams.get("project") === "lab-stack" ? new Status(400, "finding the project's sources would read more than 5000000 rows: ask a shorter window") : undefined));
  await serve(context, api);
  // Version 2 of orchard has no frontend: the address keeps it, the menu says it, and the server's words are shown.
  await open(page, `?view=logs&project=orchard&pv=2&${HELD}&part=frontend`);
  await expect(page.getByTestId("lines-refused")).toHaveText("The lines could not be read: no part frontend in project orchard at version 2");
  await expect(page.getByTestId("part")).toHaveValue("frontend");
  await expect(page.getByTestId("part").locator("option")).toHaveText(["all of orchard", "backend", "frontend"]);
  await expect(page.locator("table.lines")).toHaveCount(0);
  await expect(logs(page).locator(".empty")).toHaveCount(0);
  await expect(page.getByTestId("lines-count")).toHaveCount(0);
  // A part that reads no rows by itself.
  await open(page, `?view=traces&project=orchard&pv=2&${HELD}&part=pipeline`);
  await expect(page.getByTestId("traces-refused")).toHaveText("The traces could not be read: the part pipeline reads no rows by itself: ask the project with the conditions that pick its rows");
  await expect(page.locator("table.traces")).toHaveCount(0);
  // A placement past its bounds.
  await open(page, `?view=traces&project=lab-stack&pv=1&${HELD}`);
  await expect(page.getByTestId("traces-refused")).toHaveText("The traces could not be read: finding the project's sources would read more than 5000000 rows: ask a shorter window");
  await expect(page.locator(".traces .empty")).toHaveCount(0);
});

test("an answer of another version, or of another part, is said and not drawn", async ({ page, context }) => {
  const s = signals();
  const { api } = signalWorld(async (url, request) => {
    if (url.pathname === "/v1/app/logs" && url.searchParams.get("part") === null) {
      const a = (await s(url, request)) as Record<string, unknown>;
      return { ...a, project: { name: "orchard", version: 1n } };
    }
    if (url.pathname === "/v1/app/traces" && url.searchParams.get("part") === "backend") {
      const a = (await s(url, request)) as Record<string, unknown>;
      return { ...a, project: { name: "orchard", version: 2n, part: "frontend" } };
    }
    // A trace by its ID answered of version 1 whatever version is asked.
    if (url.pathname.startsWith("/v1/app/traces/")) {
      const a = (await s(url, request)) as Record<string, unknown>;
      return { ...a, project: { name: "orchard", version: 1n } };
    }
    return undefined;
  });
  await serve(context, api);
  await open(page, `?view=logs&project=orchard&pv=2&${HELD}`);
  await expect(page.getByTestId("lines-refused")).toHaveText("This answer is of version 1, not the 2 shown: reading it again");
  await expect(page.locator("table.lines")).toHaveCount(0);
  await open(page, `?view=traces&project=orchard&pv=2&${HELD}&part=backend`);
  await expect(page.getByTestId("traces-refused")).toHaveText("This answer is of the part frontend, not of the part backend: reading it again");
  await expect(page.locator("table.traces")).toHaveCount(0);
  // The whole request, opened from a part's traces, is drawn only for the version shown.
  await open(page, `?view=traces&project=orchard&pv=2&${HELD}&part=backend&open=tbackend1`);
  const trace = page.getByRole("region", { name: "Trace tbackend1" });
  await expect(trace.locator(".problem")).toHaveText("This answer is of version 1, not the 2 shown: reading it again");
  await expect(trace.locator(".waterfall")).toHaveCount(0);
});

test("under Everything else, lines made at other projects' versions than the scope line says are said and not drawn", async ({ page, context }) => {
  // The map says version 2 of orchard and version 1 of lab-stack; the lines are answered at `made`.
  const at = [
    { name: "orchard", version: 2 },
    { name: "lab-stack", version: 1 },
  ];
  let made = [{ name: "orchard", version: 1 }, at[1]];
  const s = signals();
  const { api } = signalWorld(async (url, request) => {
    const unclaimed = url.searchParams.get("unclaimed") === "yes";
    if (url.pathname === "/v1/graph" && unclaimed) return { ...graph(BigInt(url.searchParams.get("at")!), BigInt(url.searchParams.get("k")!)), ...registry, projects: at };
    if (url.pathname === "/v1/app/logs" && unclaimed) return { ...((await s(url, request)) as Record<string, unknown>), projects: made, moment: made.some((p) => p.name === "orchard" && p.version === 1) ? registry.moment.replace("2.", "1.") : registry.moment };
    return undefined;
  });
  await serve(context, api);
  await open(page, `?view=logs&unclaimed=yes&${HELD}`);
  await expect(page.getByTestId("scope-words")).toHaveText("Everything else: no project claims these, at version 2 of orchard and version 1 of lab-stack");
  await expect(page.getByTestId("lines-refused")).toHaveText("This answer is of version 1 of orchard and version 1 of lab-stack, not of version 2 of orchard and version 1 of lab-stack shown: reading it again");
  await expect(page.locator("table.lines")).toHaveCount(0);
  // The same versions, in another order, are this moment's: drawn.
  made = [at[1], at[0]];
  await page.goto("about:blank");
  await open(page, `?view=logs&unclaimed=yes&${HELD}`);
  await expect(page.locator("table.lines td.body").first()).toHaveText("a line of unclaimed, 0");
  await expect(page.getByTestId("lines-refused")).toHaveCount(0);
});

test("older lines belong to their first page's question: another part, or another scope, drops them", async ({ page, context }) => {
  const { world, api } = signalWorld(undefined, 10, 3);
  await serve(context, api);
  await open(page, `?view=logs&project=orchard&pv=1&${HELD}&part=backend`);
  await logs(page).getByLabel("Lines a page").selectOption("10");
  await expect(page.locator("table.lines tbody tr")).toHaveCount(10);
  await logs(page).getByRole("button", { name: "Older lines" }).click();
  await expect(page.getByTestId("paging")).toContainText("Lines 11 to 20");
  await expect(page.locator("table.lines td.body").first()).toHaveText("a line of backend, 10");
  // Another part: the first page of its own question, not page 2 of backend's question asked of it.
  const before = world.asked.length;
  await page.getByTestId("part").selectOption("frontend");
  await expect(page.locator("table.lines td.body").first()).toHaveText("a line of frontend, 0");
  await expect(page.getByTestId("paging")).toHaveCount(0);
  const since = world.asked.slice(before).map((a) => a.url).filter((u) => u.pathname === "/v1/app/logs");
  expect(since.map((u) => [u.searchParams.get("part"), u.searchParams.get("cursor")])).toEqual([["frontend", null]]);
  // Paged again, then another scope: dropped too.
  await logs(page).getByRole("button", { name: "Older lines" }).click();
  await expect(page.getByTestId("paging")).toContainText("Lines 11 to 20");
  await page.getByTestId("scope").click();
  await page.getByRole("navigation", { name: "Scope" }).getByRole("link", { name: "Everything else" }).click();
  await expect(page.locator("table.lines td.body").first()).toHaveText("a line of unclaimed, 0");
  await expect(page.getByTestId("paging")).toHaveCount(0);
});

test("Everything else asks unclaimed=yes, and a trace opened there is asked of everything, which the page says", async ({ page, context }) => {
  const { world, api } = signalWorld();
  await serve(context, api);
  await open(page, `?view=traces&unclaimed=yes&${HELD}`);
  await expect(page.locator("table.traces tbody tr")).toHaveCount(12);
  await expect(page.getByTestId("scope-note")).toHaveText("Traces of the sources no project claims");
  await expect(page.getByTestId("part")).toHaveCount(0);
  await page.getByRole("button", { name: "Open trace tunclaimed2", exact: true }).click();
  const trace = page.getByRole("region", { name: "Trace tunclaimed2" });
  await expect(trace.locator(".waterfall li")).toHaveCount(3);
  await expect(trace.getByTestId("trace-scope")).toHaveText("A trace by its ID is asked of everything: the server takes no scope for one trace, so it holds the spans a project's sources sent too.");
  const asked = world.asked.map((a) => a.url).filter((u) => SIGNALS.test(u.pathname));
  for (const u of asked.filter((u) => u.pathname === "/v1/app/traces")) expect(params(u)).toEqual([u.pathname, null, null, null, "yes"]);
  expect(asked.filter((u) => u.pathname.startsWith("/v1/app/traces/")).map(params)).toEqual([["/v1/app/traces/tunclaimed2", null, null, null, null]]);
  expect(search(page)).toBe(`?view=traces&unclaimed=yes&${HELD}&open=tunclaimed2`);

  // Logs of Everything else: every question unclaimed=yes; a line's request's trace of everything.
  const before = world.asked.length;
  await open(page, `?view=logs&unclaimed=yes&${HELD}`);
  await expect(page.locator("table.lines td.body").first()).toHaveText("a line of unclaimed, 0");
  await expect(page.getByTestId("scope-note")).toHaveText("Lines of the sources no project claims");
  await page.getByRole("button", { name: "Its request" }).first().click();
  await expect(page.locator(".request .waterfall li")).toHaveCount(3);
  await expect(page.locator(".request").getByTestId("trace-scope")).toBeVisible();
  const again = world.asked.slice(before).map((a) => a.url).filter((u) => SIGNALS.test(u.pathname));
  for (const u of again.filter((u) => !u.pathname.startsWith("/v1/app/traces/"))) expect(params(u)).toEqual([u.pathname, null, null, null, "yes"]);
  expect(again.filter((u) => u.pathname.startsWith("/v1/app/traces/")).map(params)).toEqual([["/v1/app/traces/tunclaimed0", null, null, null, null]]);
});

test("a trace opened from a part's traces is the whole request in the project: asked with no part, and said so", async ({ page, context }) => {
  const { world, api } = signalWorld();
  await serve(context, api);
  await open(page, `?view=traces&project=orchard&pv=1&${HELD}&part=backend`);
  await expect(page.getByTestId("part")).toHaveValue("backend");
  await page.getByRole("button", { name: "Open trace tbackend1", exact: true }).click();
  const trace = page.getByRole("region", { name: "Trace tbackend1" });
  await expect(trace.locator(".waterfall li")).toHaveCount(3);
  await expect(trace.getByTestId("trace-scope")).toHaveText(WHOLE);
  // The list keeps the part; the trace is of orchard at version 1, with no part.
  const all = world.asked.map((a) => a.url).filter((u) => SIGNALS.test(u.pathname));
  for (const u of all.filter((u) => u.pathname === "/v1/app/traces")) expect(params(u)).toEqual([u.pathname, "orchard", "1", "backend", null]);
  expect(all.filter((u) => u.pathname.startsWith("/v1/app/traces/")).map(params)).toEqual([["/v1/app/traces/tbackend1", "orchard", "1", null, null]]);
  // With the whole project chosen, the trace is asked the same, and says nothing more.
  await open(page, `?view=traces&project=orchard&pv=1&${HELD}&open=torchard1`);
  await expect(page.getByRole("region", { name: "Trace torchard1" }).locator(".waterfall li")).toHaveCount(3);
  await expect(page.getByTestId("trace-scope")).toHaveCount(0);
  await open(page, `?view=traces&project=orchard&pv=1&${HELD}&part=backend&open=tbackend1`);
  await expect(trace.locator(".waterfall li")).toHaveCount(3);
  // From Traces to Logs the part is kept.
  await page.getByRole("navigation", { name: "Views" }).getByRole("link", { name: "Logs", exact: true }).click();
  await expect(page.locator("table.lines td.body").first()).toHaveText("a line of backend, 0");
  expect(search(page)).toBe(`?view=logs&project=orchard&pv=1&${HELD}&part=backend`);
});

test("a scope changed shows nothing of the one before while its own lines are read", async ({ page, context }) => {
  const gate = held();
  let holding = false;
  const { api } = signalWorld(async (url) => {
    if (holding && url.pathname === "/v1/app/logs" && url.searchParams.get("unclaimed") === "yes") await gate.until;
    return undefined;
  });
  await serve(context, api);
  await open(page, `?view=logs&${HELD}`);
  await expect(page.locator("table.lines td.body").first()).toHaveText("a line of everything, 0");
  holding = true;
  await page.getByTestId("scope").click();
  await page.getByRole("navigation", { name: "Scope" }).getByRole("link", { name: "Everything else" }).click();
  // Everything's lines name no project, as Everything else's do: they are still not drawn under it.
  await expect(page.locator("table.lines")).toHaveCount(0);
  await page.waitForTimeout(300);
  await expect(page.locator("table.lines")).toHaveCount(0);
  gate.letGo();
  await expect(page.locator("table.lines td.body").first()).toHaveText("a line of unclaimed, 0");
});

test("under Everything else, older lines refused because a project or a token changed start again from the first page, and say so once", async ({ page, context }) => {
  const refuse = { next: "" };
  const { world, api } = signalWorld((url) => {
    if (url.pathname !== "/v1/app/logs" || url.searchParams.get("cursor") === null || refuse.next === "") return undefined;
    const words = refuse.next;
    refuse.next = "";
    return new Status(400, words);
  }, 30, 3);
  await serve(context, api);
  await open(page, `?view=logs&unclaimed=yes&${HELD}`);
  const older = logs(page).getByRole("button", { name: "Older lines" });
  for (const [what, words] of [
    ["a project", "A project changed since the first page: the lines were read again from the start."],
    ["a token", "A token changed since the first page: the lines were read again from the start."],
  ] as const) {
    await expect(page.locator("table.lines td.body").first()).toHaveText("a line of unclaimed, 0");
    refuse.next = `${what} changed since the first page: ask again from the start`;
    await older.click();
    await expect(page.getByTestId("lines-restarted")).toHaveText(words);
    await expect(page.locator("table.lines td.body").first()).toHaveText("a line of unclaimed, 0");
    await expect(page.getByTestId("paging")).toHaveCount(0);
    await expect(page.getByTestId("lines-refused")).toHaveCount(0);
    // Paging again goes on from the new first page, and the words are not said again.
    await older.click();
    await expect(page.getByTestId("paging")).toContainText("Lines 101 to 130");
    await expect(page.getByTestId("lines-restarted")).toHaveCount(0);
    await logs(page).getByRole("button", { name: "Back to the newest" }).click();
  }
  const asked = world.asked.map((x) => x.url).filter((u) => u.pathname === "/v1/app/logs");
  for (const u of asked) expect(u.searchParams.get("unclaimed")).toBe("yes");
});

test("the line count is drawn only for its own question: another text or another range says it is counting, never the count before", async ({ page, context }) => {
  let gate = held();
  let holding = false;
  const quarter = (u: URL) => BigInt(u.searchParams.get("to")!) - BigInt(u.searchParams.get("from")!) === 15n * MINUTE;
  const { api } = signalWorld(async (url) => {
    if (url.pathname !== "/v1/app/logs/stats" || !url.searchParams.getAll("agg").includes("count")) return undefined;
    if (holding) await gate.until;
    const q = url.searchParams;
    const n = quarter(url) ? 12 : q.get("text") === "timeout" ? 7 : 30;
    return { k: BigInt(q.get("k")!), from: BigInt(q.get("from")!), to: BigInt(q.get("to")!), available_from: 0, step_s: null, steps: [BigInt(q.get("from")!)], aggs: ["count"], groups: [{ by: {}, values: { count: n }, left_out: {} }], truncated: false, ties: [] };
  });
  await serve(context, api);
  await open(page, `?view=logs&${HELD}`);
  const count = page.getByTestId("lines-count");
  await expect(count).toHaveText("30 lines in the range");
  holding = true;
  await logs(page).getByLabel("Text in the line").fill("timeout");
  await logs(page).getByLabel("Text in the line").press("Enter");
  await expect(count).toHaveText("Counting the lines in the range");
  await page.waitForTimeout(300);
  await expect(count).not.toContainText("30");
  holding = false;
  gate.letGo();
  await expect(count).toHaveText("7 lines in the range");
  // Another range: the count of the hour is not drawn beside the quarter's lines.
  gate = held();
  holding = true;
  await page.getByRole("group", { name: "Range" }).getByRole("button", { name: "15 min" }).click();
  await expect(count).toHaveText("Counting the lines in the range");
  holding = false;
  gate.letGo();
  await expect(count).toHaveText("12 lines in the range");
});

test("Platform asks its questions of the project, and says where the collectors are when none is the project's; under Everything else it says it shows everything", async ({ page, context }) => {
  const { world, api } = signalWorld((url) => {
    // Under orchard no collector target is found: the series are empty.
    if (url.pathname === "/v1/app/series" && url.searchParams.get("project") === "orchard") {
      const from = BigInt(url.searchParams.get("from")!);
      return { k: 4000n, from, to: BigInt(url.searchParams.get("to")!), step_s: 15, available_from: 0, steps: [from], series: [], refused: [], ties: [], project: { name: "orchard", version: 1n } };
    }
    return undefined;
  });
  await serve(context, api);
  await open(page, `?view=platform&project=orchard&pv=1&${HELD}`);
  await expect(page.getByTestId("plat-collector-note")).toHaveText("No collector target is in orchard: Platform of everything shows them.");
  await expect(page.getByTestId("plat-throughput-note")).toHaveText("No collector target is in orchard: Platform of everything shows them.");
  await expect(page.getByTestId("scope-note")).toContainText("of orchard's sources alone");
  const asked = world.asked.map((a) => a.url).filter((u) => u.pathname === "/v1/app/series" || u.pathname === "/v1/app/logs");
  expect(asked.length).toBe(11);
  for (const u of asked) expect(params(u)).toEqual([u.pathname, "orchard", "1", null, null]);
  // Platform of everything, one click away.
  await page.getByRole("link", { name: "Platform of everything" }).click();
  expect(search(page)).toBe(`?view=platform&${HELD}`);
  await expect(page.locator("figure.chart").first()).toBeVisible();
  await expect(page.getByText("No collector target", { exact: false })).toHaveCount(0);

  const before = world.asked.length;
  await open(page, `?view=platform&unclaimed=yes&${HELD}`);
  await expect(page.getByTestId("scope-note")).toHaveText("No project claims the collector's figures apart from its sources, so under Everything else Platform shows the collector and the targets it scrapes, of every source received.");
  await expect(page.locator("figure.chart").first()).toBeVisible();
  await expect.poll(() => world.asked.slice(before).filter((a) => a.url.pathname === "/v1/app/series").length).toBe(10);
  for (const u of world.asked.slice(before).map((a) => a.url).filter((u) => u.pathname === "/v1/app/series" || u.pathname === "/v1/app/logs")) expect(params(u)).toEqual([u.pathname, null, null, null, null]);
});

test("choosing another trace withholds the previous waterfall until that ID answers", async ({ page, context }) => {
  const gate = held();
  const { api } = signalWorld(async (url) => {
    if (url.pathname.endsWith("/teverything1")) await gate.until;
    return undefined;
  });
  await serve(context, api);
  await open(page, `?view=traces&${HELD}&open=teverything0`);
  await expect(page.locator(".waterfall li")).toHaveCount(3);
  await page.getByRole("button", { name: "Open trace teverything1", exact: true }).click();
  const selected = page.getByRole("region", { name: "Trace teverything1", exact: true });
  await expect(selected).toBeVisible();
  await expect(selected.locator(".waterfall li")).toHaveCount(0);
  gate.letGo();
  await expect(selected.locator(".waterfall li")).toHaveCount(3);
});

test("successful traces disappear while the failed filter is being read", async ({ page, context }) => {
  const gate = held();
  const { api } = signalWorld(async (url) => {
    if (url.pathname !== "/v1/app/traces" || !url.searchParams.has("where")) return undefined;
    await gate.until;
    return { k: 4000, from: F, to: END, available_from: 0, order: url.searchParams.get("order") ?? "newest", traces: [], truncated: false, ties: [], note: "a trace is picked by its spans in the window" };
  });
  await serve(context, api);
  await open(page, `?view=traces&${HELD}`);
  await expect(page.locator("table.traces tbody tr")).toHaveCount(12);
  await page.getByRole("button", { name: "Failed", exact: true }).click();
  await expect(page.locator("table.traces tbody tr")).toHaveCount(0);
  await expect(page.getByText("No trace in this range failed.")).toHaveCount(0);
  gate.letGo();
  await expect(page.getByText("No trace in this range failed.")).toBeVisible();
});

test("choosing another request withholds the previous lines and their derived trace", async ({ page, context }) => {
  const gate = held();
  const { api } = signalWorld(async (url) => {
    const condition = url.searchParams.get("where");
    if (url.pathname !== "/v1/app/logs" || !condition?.startsWith("attr.request_id=")) return undefined;
    const i = Number(condition.split("-").at(-1));
    if (i === 1) await gate.until;
    return { k: 4000, from: F, to: END, available_from: 0, lines: [line("everything", i)], cursor: null, ties: [] };
  });
  await serve(context, api);
  await open(page, `?view=logs&${HELD}&open=req-everything-0`);
  await expect(page.locator(".request .waterfall li")).toHaveCount(3);
  await page.getByRole("button", { name: "Its request" }).nth(1).click();
  const selected = page.getByRole("region", { name: "Request req-everything-1" });
  await expect(selected).toBeVisible();
  await expect(selected.locator("tbody tr")).toHaveCount(0);
  await expect(selected).not.toContainText("teverything0");
  gate.letGo();
  await expect(selected).toContainText("a line of everything, 1");
  await expect(selected).toContainText("teverything1");
});

// ---- The box: lines and the waterfall fill the view, and the menu and the notes sit in the bar. ----

/** The content box of an element: its border box less its borders and padding. */
async function content(box: Locator) {
  return box.evaluate((el) => {
    const r = el.getBoundingClientRect();
    const c = getComputedStyle(el);
    const n = (v: string) => Number.parseFloat(v) || 0;
    return { left: r.left + n(c.borderLeftWidth) + n(c.paddingLeft), right: r.right - n(c.borderRightWidth) - n(c.paddingRight), top: r.top, bottom: r.bottom };
  });
}

async function fillsAcross(inner: Locator, box: Locator) {
  const b = await content(box);
  const i = (await inner.boundingBox())!;
  expect(Math.abs(i.x - b.left), "its left").toBeLessThanOrEqual(4);
  expect(Math.abs(i.x + i.width - b.right), "its right").toBeLessThanOrEqual(4);
}

/** The view's section takes the view's whole width, and what it lists reaches past its foot: the view scrolls, with no dead space below. */
async function fillsView(page: Page, section: Locator, list: Locator) {
  const body = (await page.locator(".view-body").boundingBox())!;
  const s = (await section.boundingBox())!;
  expect(Math.abs(s.x - body.x)).toBeLessThanOrEqual(4);
  expect(Math.abs(s.x + s.width - (body.x + body.width))).toBeLessThanOrEqual(4);
  await fillsAcross(list, section);
  // The view's foot: main's, where it scrolls in the window, else the window's, where the page scrolls.
  const main = (await page.locator("main.view").boundingBox())!;
  const foot = Math.min(main.y + main.height, page.viewportSize()!.height);
  const l = (await list.boundingBox())!;
  expect(l.y + l.height, "the list reaches the view's foot").toBeGreaterThanOrEqual(foot - 4);
}

for (const [width, height] of [
  [1280, 800],
  [390, 844],
] as const) {
  test(`at ${width}×${height}, the lines and the waterfall fill the view, and the part menu and the notes sit in the bars`, async ({ page, context }) => {
    await page.setViewportSize({ width, height });
    const { api } = signalWorld(undefined, 100);
    await serve(context, api);

    // Logs with a part chosen.
    await open(page, `?view=logs&project=orchard&pv=1&${HELD}&part=backend`);
    await expect(page.locator("table.lines tbody tr")).toHaveCount(100);
    await fillsView(page, logs(page), page.locator(".logs .signals-scroll"));
    // The part menu is in the filters' bar, on a line with the service's; the notes in the lines' head.
    const filters = (await page.locator("form.filters").boundingBox())!;
    const menu = (await page.getByTestId("part").boundingBox())!;
    expect(menu.y).toBeGreaterThanOrEqual(filters.y - 1);
    expect(menu.y + menu.height).toBeLessThanOrEqual(filters.y + filters.height + 1);
    if (width > 760) expect(Math.abs(menu.y - (await logs(page).getByLabel("Service", { exact: true }).boundingBox())!.y)).toBeLessThanOrEqual(4);
    const head = (await page.locator(".lines-head").boundingBox())!;
    for (const id of ["scope-note", "lines-count"]) {
      const n = (await page.getByTestId(id).boundingBox())!;
      expect(n.y >= head.y - 1 && n.y + n.height <= head.y + head.height + 1, `${id} is in the lines' head`).toBe(true);
    }
    await page.screenshot({ path: test.info().outputPath(`logs-orchard-backend-${width}.png`) });

    // Traces under a project, a trace open: its waterfall takes the trace's box, which takes the view's.
    await open(page, `?view=traces&project=orchard&pv=1&${HELD}&open=torchard1`);
    const trace = page.getByRole("region", { name: "Trace torchard1" });
    await expect(trace.locator(".waterfall li")).toHaveCount(3);
    // The list takes the view's width; at a narrow width a table wider than it scrolls in its own box.
    await fillsAcross(page.locator(".traces .signals-scroll"), page.locator("section.traces"));
    const list = (await page.locator(".traces .signals-scroll").boundingBox())!;
    expect((await page.locator("table.traces").boundingBox())!.width).toBeGreaterThanOrEqual(list.width - 4);
    await fillsAcross(trace, page.locator("section.traces"));
    await fillsAcross(trace.locator(".waterfall"), trace);
    const bar = (await page.getByRole("group", { name: "Which traces" }).boundingBox())!;
    const traceMenu = (await page.getByTestId("part").boundingBox())!;
    expect(traceMenu.y >= bar.y - 1 && traceMenu.y + traceMenu.height <= bar.y + bar.height + 1, "the part menu is in the orders' bar").toBe(true);
    await page.screenshot({ path: test.info().outputPath(`traces-orchard-${width}.png`), fullPage: true });

    // Logs under Everything else.
    await open(page, `?view=logs&unclaimed=yes&${HELD}`);
    await expect(page.locator("table.lines tbody tr")).toHaveCount(100);
    await fillsView(page, logs(page), page.locator(".logs .signals-scroll"));
    await page.screenshot({ path: test.info().outputPath(`logs-else-${width}.png`) });

    // Platform under orchard.
    await open(page, `?view=platform&project=orchard&pv=1&${HELD}`);
    await expect(page.locator("figure.chart").first()).toBeVisible();
    await page.screenshot({ path: test.info().outputPath(`platform-orchard-${width}.png`) });
  });
}
