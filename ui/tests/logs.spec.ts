import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Locator, type Page } from "@playwright/test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { END, SECOND, open, serve, world } from "./mock";

// The Logs view with its chips, paging and Orchard's query presets; the Traces view; the Platform
// view. On the fixture server, every count is checked against telemetry.json.

const FIXTURE = resolve(import.meta.dirname, "../../target/ui-fixture");
const read = (name: string) => readFileSync(resolve(FIXTURE, name), "utf8").trim();
const at = (search: string) => read("link").replace("/#", `/${search}#`);
const params = (page: Page) => new URL(page.url()).searchParams;
const MIB = 1024 * 1024;

async function rows(table: Locator): Promise<string[][]> {
  await expect(table.locator("tbody tr").first()).toBeVisible();
  // Not an earlier question's rows, kept on screen while a newer one is answered.
  await expect(table).not.toHaveClass(/waiting/);
  return table.locator("tbody tr").evaluateAll((trs) => trs.map((tr) => [...tr.querySelectorAll("td, th")].map((c) => (c.textContent ?? "").trim())));
}

const sorted = (x: string[][]) => [...x].map((r) => r.join(" | ")).sort();

test.describe("on the fixture server", () => {
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  let truth: any;
  test.beforeAll(() => {
    truth = JSON.parse(read("telemetry.json"));
  });

  test("chips make the where and or conditions, are kept in the address, and choose the lines", async ({ page, context }) => {
    await page.goto(at("?view=logs"));
    const logs = page.getByRole("region", { name: "Log lines" });
    await logs.getByLabel("Service", { exact: true }).selectOption("orchard-api");
    await expect.poll(() => params(page).getAll("where")).toEqual(["service=orchard-api"]);
    await logs.getByLabel("Event", { exact: true }).selectOption("http_request_completed");
    await expect.poll(() => params(page).getAll("where")).toEqual(["service=orchard-api", "attr.event_name=http_request_completed"]);
    await logs.getByLabel("Condition", { exact: true }).fill("attr.status_code>=500");
    await logs.getByLabel("one of these is enough").check();
    await logs.getByRole("button", { name: "Apply" }).click();
    await expect.poll(() => params(page).getAll("or")).toEqual(["attr.status_code>=500"]);
    // The address, opened in another tab, reopens the same chips and the lines they choose: req-04's completion alone.
    const again = await context.newPage();
    await again.goto(at(new URL(page.url()).search));
    await expect(again.locator(".chips li")).toHaveText([/service=orchard-api/, /attr\.event_name=http_request_completed/, /or attr\.status_code>=500/]);
    const fives = truth.logs.lines.filter((l: { event_name: string; status_code: number | null }) => l.event_name === "http_request_completed" && (l.status_code ?? 0) >= 500);
    await expect(again.locator("table.lines:not(.waiting) tbody tr")).toHaveCount(fives.length);
    const shown = await rows(again.locator("table.lines"));
    expect(shown.map((r) => r[4])).toEqual(fives.map((l: { request_id: string }) => l.request_id));
    // A chip taken away is taken out of the address.
    await again.getByRole("button", { name: "Remove or attr.status_code>=500" }).click();
    await expect.poll(() => params(again).getAll("or")).toEqual([]);
  });

  test("paging holds the question: every line once, ties in time included, while the page follows", async ({ page }) => {
    await page.goto(at("?view=logs"));
    const logs = page.getByRole("region", { name: "Log lines" });
    await logs.getByLabel("Lines a page").selectOption("10");
    const all = truth.logs.lines.length + truth.frontend.lines.length + 1;
    const seen: string[] = [];
    const key = async () => (await page.locator("table.lines tbody tr").evaluateAll((trs) => trs.map((tr) => tr.getAttribute("data-key")!))) as string[];
    await expect(page.locator("table.lines tbody tr")).toHaveCount(10);
    seen.push(...(await key()));
    await logs.getByRole("button", { name: "Older lines" }).click();
    await expect(page.getByTestId("paging")).toContainText("Lines 11 to");
    await expect(page.locator("table.lines tbody tr")).toHaveCount(all - 10);
    seen.push(...(await key()));
    expect(new Set(seen).size).toBe(all);
    await expect(logs.getByRole("button", { name: "Older lines" })).toHaveCount(0);
    await logs.getByRole("button", { name: "Back to the newest" }).click();
    await expect(page.locator("table.lines tbody tr")).toHaveCount(10);
  });

  test("the Orchard log presets show the fixture's counts, means, clients and countries", async ({ page }) => {
    const L = truth.logs;
    const preset = async (name: string) => {
      await page.goto(at("?view=logs"));
      await page.getByRole("group", { name: "Saved log queries" }).getByRole("button", { name }).click();
      return page.getByRole("region", { name });
    };
    let p = await preset("Requests by route and status");
    expect(sorted(await rows(p.locator("table")))).toEqual(sorted(L.by_route_status.map((g: { route: string; status_code: number; count: number; mean_duration_ms: number }) => [g.route, String(g.status_code), String(g.count), `${g.mean_duration_ms.toFixed(1)} ms`])));
    p = await preset("Errors and 5xx");
    await expect(page.locator("table.lines tbody tr")).toHaveCount(L.errors_or_5xx.length + truth.frontend.errors_or_5xx.length);
    p = await preset("Countries");
    expect(sorted(await rows(p.locator("table")))).toEqual(sorted(L.places.map((x: { country: string; city: string; lat: string; lon: string; count: number }) => [x.country, x.city, x.lat, x.lon, String(x.count)])));
    p = await preset("Routes by country");
    expect(sorted(await rows(p.locator("table")))).toEqual(sorted(L.routes_by_country.map((x: { country: string; route: string; count: number }) => [x.country, x.route, String(x.count)])));
    p = await preset("User agents");
    expect(sorted(await rows(p.locator("table")))).toEqual(sorted(Object.entries(L.user_agents).map(([a, n]) => [a, String(n)])));
    p = await preset("Clients");
    expect(sorted(await rows(p.locator("table")))).toEqual(sorted(Object.entries(L.clients).map(([c, n]) => [c, String(n)])));
    await expect(p.getByTestId("distinct-clients")).toHaveText(`${L.distinct_clients} distinct clients`);
    p = await preset("Frontend p95");
    await expect(p.getByTestId("frontend-p95")).toHaveText(`p95 ${truth.frontend.p95_request_time_s.toFixed(3)} s`);
    // The route selector, from the values route: a route chosen narrows the countries.
    p = await preset("Countries");
    await page.getByRole("region", { name: "Log lines" }).getByLabel("Route", { exact: true }).selectOption("/api/search");
    await expect.poll(() => params(page).getAll("where")).toContain("attr.route=/api/search");
    const search = L.places.flatMap((x: { country: string; city: string; lat: string; lon: string }) => {
      const n = L.routes_by_country.find((r: { country: string; route: string }) => r.country === x.country && r.route === "/api/search")?.count;
      return n ? [[x.country, x.city, x.lat, x.lon, String(n)]] : [];
    });
    await expect(p.locator("table tbody tr")).toHaveCount(search.length);
    expect(sorted(await rows(p.locator("table")))).toEqual(sorted(search));
    await expect(page.getByRole("region", { name: "Log lines" }).getByLabel("Client", { exact: true })).toBeVisible();
  });

  test("a line's request opens the lines and spans that share its ID", async ({ page }) => {
    await page.goto(at(`?view=logs&where=${encodeURIComponent("attr.request_id=req-04")}&where=${encodeURIComponent("attr.event_name=http_request_completed")}`));
    await expect(page.locator("table.lines tbody tr")).toHaveCount(1);
    await page.locator("table.lines tbody tr").first().getByRole("button", { name: "Its request" }).click();
    const req = page.getByRole("region", { name: "Request req-04" });
    await expect(req.locator("table.request-lines tbody tr")).toHaveCount(truth.logs.lines_by_request_id["req-04"]);
    const trace = truth.traces.list.find((t: { request_id: string }) => t.request_id === "req-04");
    await expect(req.locator(".waterfall li")).toHaveCount(trace.spans);
    await expect(req).toContainText(trace.trace_id);
    await expect.poll(() => params(page).get("open")).toBe("req-04");
  });

  test("traces: the slowest, the newest, and only the failed one when failed is asked; a waterfall says its root is missing", async ({ page }) => {
    const T = truth.traces;
    const ids = async () => (await page.locator("table.traces tbody tr").evaluateAll((trs) => trs.map((tr) => tr.getAttribute("data-trace")))) as string[];
    await page.goto(at("?view=traces"));
    const tabs = page.getByRole("group", { name: "Which traces" });
    await tabs.getByRole("button", { name: "Slowest" }).click();
    await expect(page.locator("table.traces tbody tr")).toHaveCount(T.list.length);
    expect(await ids()).toEqual(T.by_duration);
    await tabs.getByRole("button", { name: "Failed" }).click();
    await expect.poll(() => params(page).get("order")).toBe("failed");
    await expect(page.locator("table.traces tbody tr")).toHaveCount(T.failed.length);
    expect(await ids()).toEqual(T.failed);
    await expect(page.locator("table.traces tbody tr").first()).toContainText("failed");
    await tabs.getByRole("button", { name: "Newest" }).click();
    await expect(page.locator("table.traces tbody tr")).toHaveCount(T.list.length);
    const rootless = T.list.find((t: { missing_root: boolean }) => t.missing_root);
    await page.locator(`table.traces tr[data-trace="${rootless.trace_id}"]`).getByRole("button").click();
    const w = page.getByRole("region", { name: `Trace ${rootless.trace_id}` });
    await expect(w).toContainText("Its root span was not received");
    await expect(w.locator(".waterfall li")).toHaveCount(rootless.spans);
    const failed = T.list.find((t: { outcome: string }) => t.outcome === "failed");
    await page.goto(at(`?view=traces&order=slowest&open=${failed.trace_id}`));
    const f = page.getByRole("region", { name: `Trace ${failed.trace_id}` });
    await expect(f.locator(".waterfall li")).toHaveCount(failed.spans);
    await expect(f.locator(".waterfall li.failed")).toHaveCount(failed.errors);
    await expect(f.locator(".waterfall li").first()).toContainText(failed.root);
    await expect(f.locator(".waterfall li").first()).toContainText(`${failed.root_duration_ms} ms`);
  });

  test("the platform view shows the collector and its targets, whatever is tied", async ({ page }) => {
    const P = truth.metrics.platform;
    await page.goto(at("?view=platform"));
    const latest = (id: string) => page.getByTestId(`${id}-latest`);
    await expect(latest("plat-collector")).toHaveText(`${P.collector_rss_bytes / MIB} MiB at V`);
    // A chart that draws says nothing of an empty answer.
    await expect(page.locator('[data-chart="plat-collector"]')).not.toContainText("No collector reported");
    for (const t of P.targets) {
      await expect(latest("plat-targets")).toContainText(`${t.service} ${t.resident_bytes / MIB} MiB at V`);
      await expect(latest("plat-up")).toContainText(`${t.service} ${t.up_at_end} at V`);
    }
    await expect(latest("plat-up-total")).toHaveText(`${P.up_total_at_end} at V`);
    await expect(latest("plat-failed")).toHaveText(`${P.failed_log_records.rate_per_s_at_end.toFixed(2)}/s at V`);
    await expect(latest("plat-failed-hour")).toHaveText(`${P.failed_log_records.increase} at V`);
    for (const [name, v] of Object.entries(P.throughput_per_s)) await expect(latest("plat-throughput")).toContainText(`${(name as string).replace(/^otelcol_/, "").replace(/_total$/, "").replace(/_/g, " ")} ${(v as number).toFixed(2)}/s at V`);
    const errs = await rows(page.locator("table.ops-errors"));
    expect(errs.map((r) => r[1]).sort()).toEqual(P.operational_errors.map((e: { request_id: string }) => e.request_id).sort());
  });
});

// ---- With answers given by the test. ----

test.describe("with answers given by the test", () => {
  test("paging while following neither repeats nor skips, and its question stays frozen", async ({ page, context }) => {
    let tick = 0;
    // Lines one second apart, newest first; each tick adds ten newer ones.
    const line = (i: number) => ({ time_ns: END - 1000n * SECOND + BigInt(i) * SECOND, observed_ns: 0, severity: "INFO", severity_number: 9, event_name: "", body: `line ${i}`, attrs: {}, resource: {}, service: "web", source_id: "1", trace_id: "", span_id: "", k: i, ordinal: 0 });
    const asked: URL[] = [];
    const { api } = world(
      () => ({ at: END + BigInt(tick) * 30n * SECOND, k: 1000n + BigInt(tick) }),
      (url) => {
        if (url.pathname !== "/v1/app/logs") return undefined;
        asked.push(url);
        const k = Number(url.searchParams.get("k"));
        const limit = Number(url.searchParams.get("limit"));
        const newest = 250 + (k - 1000) * 10;
        const cursor = url.searchParams.get("cursor");
        const below = cursor ? Number(cursor.split(":")[1]) : newest;
        const lines = [];
        for (let i = below - 1; i >= 0 && lines.length < limit; i--) lines.push(line(i));
        return { k: BigInt(k), from: 0n, to: 0n, available_from: 0, lines, cursor: lines.length && lines[lines.length - 1].k > 0 ? `c:${lines[lines.length - 1].k}` : null, ties: [] };
      },
    );
    await serve(context, api);
    await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
    await page.clock.pauseAt(new Date("2027-01-15T09:00:01Z"));
    await open(page, "?view=logs");
    const logs = page.getByRole("region", { name: "Log lines" });
    await logs.getByLabel("Lines a page").selectOption("100");
    await expect(page.locator("table.lines tbody tr")).toHaveCount(100);
    const bodies = async () => (await page.locator("table.lines td.body").allTextContents()) as string[];
    const seen = await bodies();
    expect(seen[0]).toBe("line 249");
    await logs.getByRole("button", { name: "Older lines" }).click();
    await expect(page.getByTestId("paging")).toContainText("Lines 101 to 200");
    // The page follows on: newer lines arrive, and the page being read does not move.
    tick = 1;
    await page.clock.runFor(30_000);
    await expect(page.getByTestId("shown-k")).toHaveText("K 1,001");
    seen.push(...(await bodies()));
    await logs.getByRole("button", { name: "Older lines" }).click();
    await expect(page.getByTestId("paging")).toContainText("Lines 201 to 250");
    seen.push(...(await bodies()));
    expect(seen.length).toBe(250);
    expect(new Set(seen).size).toBe(250);
    const paged = asked.filter((u) => u.searchParams.get("cursor"));
    expect(paged.length).toBe(2);
    const first = asked.find((u) => !u.searchParams.get("cursor") && u.searchParams.get("limit") === "100")!;
    for (const u of paged) for (const p of ["from", "to", "k"]) expect(u.searchParams.get(p)).toBe(first.searchParams.get(p));
    // Back to the newest: the question follows again, at the newest K.
    await logs.getByRole("button", { name: "Back to the newest" }).click();
    await expect(page.locator("table.lines td.body").first()).toHaveText("line 259");
  });

  test("a waterfall shows each span it holds once, says which are copies, loops or orphans, and never fails", async ({ page, context }) => {
    const span = (id: string, parent: string, at: number) => ({ trace_id: "t", span_id: id, parent_span_id: parent, name: `op ${id}`, kind: "server", service: "web", start_ns: END - 60n * SECOND + BigInt(at) * 1_000_000n, duration_ns: 5_000_000n, status: "ok", status_message: "", attrs: {}, events: [] });
    // Twelve levels, each span received twice: 24 rows held.
    const chain = Array.from({ length: 12 }, (_, i) => span(`s${i}`, i === 0 ? "" : `s${i - 1}`, i));
    const traces: Record<string, ReturnType<typeof span>[]> = {
      twice: [...chain, ...chain.map((s) => ({ ...s }))],
      // A span that names itself as its parent, and nothing else.
      itself: [span("a", "a", 0)],
      // A root and its child; two spans each the other's parent; one whose parent was not received.
      mixed: [span("r", "", 0), span("c", "r", 1), span("x", "y", 2), span("y", "x", 3), span("o", "gone", 4)],
    };
    const { api } = world(undefined, (url) => {
      const id = url.pathname.match(/^\/v1\/app\/traces\/(\w+)$/)?.[1];
      return id ? { trace_id: id, available_from: 0, missing_root: id === "mixed", spans: traces[id] } : undefined;
    });
    await serve(context, api);
    const errors: string[] = [];
    page.on("pageerror", (e) => errors.push(e.message));
    const waterfall = async (id: string) => {
      await open(page, `?view=traces&open=${id}`);
      const w = page.getByRole("region", { name: `Trace ${id}` });
      await expect(w).toBeVisible();
      return w.locator(".waterfall li");
    };

    const twice = await waterfall("twice");
    await expect(twice).toHaveCount(24);
    // Each span under its parent, its second row beside it and said to be another copy.
    await expect(twice.filter({ hasText: "another row with this span's ID" })).toHaveCount(12);
    await expect(twice.nth(0)).toContainText("op s0");
    await expect(twice.nth(1)).toContainText("op s0");
    await expect(twice.nth(23)).toContainText("op s11");

    const itself = await waterfall("itself");
    await expect(itself).toHaveCount(1);
    await expect(itself).toContainText("it names itself as its parent");

    const mixed = await waterfall("mixed");
    await expect(mixed).toHaveCount(5);
    await expect(mixed.filter({ hasText: "its parents loop back to it" })).toHaveCount(1);
    await expect(mixed.filter({ hasText: "its parent span was not received" })).toHaveCount(1);
    expect(await mixed.locator(".span-name").allTextContents()).toEqual(["op r web", "op c web", "op o web", "op x web", "op y web"]);
    expect(errors).toEqual([]);
  });

  test("axe finds nothing serious on the Logs, Traces and Platform views", async ({ page, context }) => {
    await serve(context, world().api);
    for (const view of ["logs", "traces", "platform"]) {
      await open(page, `?view=${view}`);
      await expect(page.locator("main")).not.toBeEmpty();
      if (view === "logs") await expect(page.getByRole("group", { name: "Saved log queries" })).toBeVisible();
      await page.waitForTimeout(300);
      const found = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa"]).analyze();
      expect(found.violations.filter((v) => v.impact === "serious" || v.impact === "critical").map((v) => `${view}: ${v.id}: ${v.nodes.map((n) => n.target).join(" ")}`)).toEqual([]);
    }
  });
});
