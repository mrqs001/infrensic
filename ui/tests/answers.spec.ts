import { expect, test, type Page } from "@playwright/test";
import { boards, statsAnswer } from "./boards";
import { ALPHA, BETA, END, HOUR, SECOND, Status, appSeries, buckets, graph, open, producers, serve, sources, violations, workload, world, type Answerer } from "./mock";

// What each figure is of: every question asks for what the server can answer, and every figure
// says the range, V and K, the bucket and the hosts it is of. All answers are given by the test.

const GIB = 1024 ** 3;

/**
 * A host's charts as the server cuts them: buckets of the sampling interval, at most 360 of
 * them, so a long range has buckets wider than the interval. `interval_ns` is the interval.
 */
function hostAnswer(url: URL, series: (from: bigint, to: bigint, width: bigint, alpha: boolean) => Record<string, unknown>, devices: (from: bigint, to: bigint, width: bigint) => unknown[] = () => []) {
  const from = BigInt(url.searchParams.get("from")!);
  const to = BigInt(url.searchParams.get("to")!);
  const interval = 15n * SECOND;
  const span = to - from;
  let n = (span + interval - 1n) / interval;
  if (n > 360n) n = 360n;
  const width = (span + n - 1n) / n;
  const alpha = url.searchParams.get("producers") === ALPHA;
  return { k: BigInt(url.searchParams.get("k")!), from, to, interval_ns: interval, producer: url.searchParams.get("producers"), series: series(from, to, width, alpha), devices: devices(from, to, width), state: "ok", could_not_read: null };
}

test.describe("with answers given by the test", () => {
  // Platform charts use the frame's step for every series query.
  test("a range with a fraction of a second asks every question with a step for at most 240 steps", async ({ page, context }) => {
    // The server's own rule: the steps are the range over the step, rounded up, and at most 240.
    const { world: w, api } = world(undefined, (url) => {
      if (!url.searchParams.has("step_s")) return undefined;
      const span = BigInt(url.searchParams.get("to")!) - BigInt(url.searchParams.get("from")!);
      const step = BigInt(Math.round(Number(url.searchParams.get("step_s")) * 1e9));
      const n = (span + step - 1n) / step;
      return n > 240n ? new Status(400, `${n} steps is more than the 240 the server answers: ask a longer step`) : undefined;
    });
    await serve(context, api);
    const from = END - 3600n * SECOND - SECOND / 2n;
    await open(page, `?view=platform&from=${from}&to=${END}&v=${END}&k=4242`);
    await expect(page.locator("main")).toHaveAttribute("aria-busy", "false");
    await expect.poll(() => w.asked.filter((x) => x.searchParams.has("step_s")).length).toBeGreaterThan(3);
    await expect(page.locator("main figure.chart").first()).toBeVisible();
    await expect(page.getByText(/steps is more than the 240/)).toHaveCount(0);
    for (const u of w.asked.filter((x) => x.searchParams.has("step_s"))) {
      const step = BigInt(Math.round(Number(u.searchParams.get("step_s")) * 1e9));
      expect(240n * step, `${u.pathname} step_s=${u.searchParams.get("step_s")}`).toBeGreaterThanOrEqual(END - from);
    }
  });
});

test.describe("a host's readings, on the server's own buckets", () => {
  test("over 24 hours, a host read in every four-minute bucket is reporting at V, and so are its disk and mount", async ({ page, context }) => {
    const { api } = world(undefined, (url) => {
      if (url.pathname !== "/v1/metrics/host") return undefined;
      return hostAnswer(
        url,
        (from, to, width, alpha) => ({ cpu_busy_cores: buckets(from, to, width, () => (alpha ? 0.5 : 0.25)), cpus: buckets(from, to, width, () => 4), memory_total_bytes: buckets(from, to, width, () => 8 * GIB), memory_available_bytes: buckets(from, to, width, () => 6 * GIB) }),
        (from, to, width) => [
          { subject: JSON.stringify({ disk: { device: "sda" } }), series: { read_bytes: buckets(from, to, width, () => 1024), write_bytes: buckets(from, to, width, () => 2048), busy: buckets(from, to, width, () => 0.1) } },
          { subject: JSON.stringify({ mount: { path: "/", device: "/dev/sda1" } }), series: { size_bytes: buckets(from, to, width, () => 100 * GIB), available_bytes: buckets(from, to, width, () => 40 * GIB), inodes_free: buckets(from, to, width, () => 1000) } },
        ],
      );
    });
    await serve(context, api);
    await open(page, "?view=hosts&range=24h");
    const tile = (id: string) => page.locator(".hosts-view .strip").getByTestId(`strip-${id}`);
    await expect(tile("busy").locator(".figure")).toHaveText("0.75 of 8 cores busy");
    await expect(tile("busy").locator(".detail")).toHaveText("2 of 2 hosts reporting at V");
    await expect(page.getByTestId("band-busy")).toContainText("0.75 of 8.0 cores busy");
    const alpha = page.getByRole("region", { name: "Host alpha" });
    await expect(alpha.getByTestId("0000a1fa-busy-latest")).toHaveText("0.50 cores at V");
    await expect(alpha.getByTestId("0000a1fa-disk-sda-latest")).toHaveText(/^read .* at V; written .* at V$/);
    await expect(alpha.getByTestId("0000a1fa-disk-sda-busy-latest")).toHaveText("10.0% at V");
    await expect(alpha.locator("table.mounts tbody tr")).toHaveText([/^\/\s*\/dev\/sda1\s*60\.0 GiB of 100\.0 GiB\s*40\.0 GiB\s*1,000$/]);
  });
});

test.describe("a figure at V, of V's own bucket", () => {
  test("busy cores of all cores are of V's bucket and of the same hosts: before a resize, and with a host's cores not read", async ({ page, context }) => {
    // alpha goes from 4 to 16 CPUs halfway; beta's cores and free memory go unread for the last quarter.
    const { api } = world(undefined, (url) => {
      if (url.pathname !== "/v1/metrics/host") return undefined;
      return hostAnswer(url, (from, to, width, alpha) => ({
        cpu_busy_cores: buckets(from, to, width, () => (alpha ? 0.5 : 0.25)),
        cpus: buckets(from, to, width, (i) => (alpha ? (i < 120 ? 4 : 16) : i < 180 ? 2 : null)),
        memory_total_bytes: buckets(from, to, width, () => (alpha ? 8 * GIB : 4 * GIB)),
        memory_available_bytes: buckets(from, to, width, (i) => (alpha ? 6 * GIB : i < 180 ? 3 * GIB : null)),
      }));
    });
    await serve(context, api);
    const tile = (id: string) => page.locator(".hosts-view .strip").getByTestId(`strip-${id}`);
    const from = END - 3600n * SECOND;
    // Before the resize, alpha contributes four cores.
    await open(page, `?view=hosts&from=${from}&to=${END}&v=${from + 600n * SECOND}&k=4242`);
    await expect(page.getByTestId("band-busy")).toContainText("0.75 of 6.0 cores busy");
    await expect(tile("busy").locator(".figure")).toHaveText("0.75 of 6 cores busy");
    // V where beta's cores were not read: the busy cores are both hosts', and their whole is not known.
    await open(page, `?view=hosts&from=${from}&to=${END}&v=${from + 3000n * SECOND}&k=4242`);
    await expect(page.getByTestId("band-busy").locator("strong")).toHaveText("0.75 cores busy");
    await expect(tile("busy").locator(".figure")).toHaveText("0.75 cores busy");
    await expect(tile("busy").locator(".detail")).toContainText("2 of 2 hosts reporting at V");
    // Memory in use is alpha's alone there, and so is the whole it is of.
    await expect(tile("memory").locator(".figure")).toHaveText("2.0 GiB of 8.0 GiB in use");
  });

  test("a mount read before V carries its own time", async ({ page, context }) => {
    const { api } = world(undefined, (url) => {
      if (url.pathname === "/v1/metrics/host") {
        // A mount gone halfway through the range.
        return hostAnswer(
          url,
          (from, to, width) => ({ cpu_busy_cores: buckets(from, to, width, () => 0.5) }),
          (from, to, width) => [{ subject: JSON.stringify({ mount: { path: "/data", device: "/dev/sdb1" } }), series: { size_bytes: buckets(from, to, width, (i) => (i < 120 ? 100 * GIB : null)), available_bytes: buckets(from, to, width, (i) => (i < 120 ? 40 * GIB : null)), inodes_free: buckets(from, to, width, (i) => (i < 120 ? 1000 : null)) } }],
        );
      }
      return undefined;
    });
    await serve(context, api);
    await open(page, "?view=hosts");
    const mount = page.getByRole("region", { name: "Host alpha" }).locator("table.mounts tbody tr");
    await expect(mount).toContainText(/last read from \d\d:\d\d:\d\d to \d\d:\d\d:\d\d, 30 min before V/);
  });
});

test.describe("the hosts and services of the snapshot shown", () => {
  test("one host population for the top bar, the band and Hosts' strip", async ({ page, context }) => {
    // alpha reports; beta is enrolled and has never sent a scan; db's only member may be running.
    const { world: w, api } = world(undefined, (url) => {
      if (url.pathname === "/v1/graph") {
        const n = w.newest();
        const g = url.searchParams.get("at") === "newest" ? graph(n.at, n.k) : graph(BigInt(url.searchParams.get("at")!), BigInt(url.searchParams.get("k")!));
        return {
          ...g,
          graph: {
            ...g.graph,
            producers: g.graph.producers.filter((p) => p.producer === ALPHA),
            workloads: g.graph.workloads.map((x) => (x.key.name === "db.service" ? { ...x, members: x.members.map((m) => ({ ...m, producer: ALPHA, presence: "Maybe" })) } : x)),
          },
        };
      }
      if (url.pathname === "/v1/producers") {
        const p = producers(BigInt(url.searchParams.get("at")!), BigInt(url.searchParams.get("k")!));
        return { ...p, producers: p.producers.map((x) => (x.producer === BETA ? { producer: BETA, records: false, enrolled: true } : x)) };
      }
      // Nothing sent, nothing sampled.
      if (url.pathname === "/v1/metrics/host" && url.searchParams.get("producers") === BETA) return { k: 4242n, from: BigInt(url.searchParams.get("from")!), to: BigInt(url.searchParams.get("to")!), producer: BETA, series: {}, devices: [], state: "none", could_not_read: null };
      return undefined;
    });
    await serve(context, api);
    await open(page, "?view=hosts");
    await expect(page.getByTestId("summary")).toHaveText("2 hosts, 1 not covered at this time");
    const tile = (id: string) => page.locator(".hosts-view .strip").getByTestId(`strip-${id}`);
    await expect(tile("busy").locator(".detail")).toHaveText("1 of 2 hosts reporting at V; 0000be7a: its agent has sent nothing");
    await expect(page.getByTestId("band-busy")).toContainText("1 of 2 hosts reporting");
  });
});

/**
 * Log lines one second apart, newest first, each with a request ID, their text the filter's; a
 * cursor names the filter and the line below which the next page begins. `hold` keeps the
 * questions it matches waiting until `release`.
 */
function pagedLogs(newest: () => { at: bigint; k: bigint }) {
  const held: (() => void)[] = [];
  const state = { hold: null as ((u: URL) => boolean) | null, asked: [] as URL[] };
  const line = (text: string, i: number) => ({ time_ns: END - 1000n * SECOND + BigInt(i) * SECOND, observed_ns: 0, severity: "INFO", severity_number: 9, event_name: "", body: `${text || "all"} ${i}`, attrs: { request_id: `r${i}` }, resource: {}, service: "web", source_id: "1", trace_id: "", span_id: "", k: i, ordinal: 0 });
  const { world: w, api } = world(newest, async (url) => {
    if (url.pathname !== "/v1/app/logs") return undefined;
    state.asked.push(url);
    if (state.hold?.(url)) await new Promise<void>((r) => held.push(r));
    const q = url.searchParams;
    const text = q.get("text") ?? "";
    const k = BigInt(q.get("k")!);
    const request = q.getAll("where").find((c) => c.startsWith("attr.request_id="));
    if (request) return { k, from: BigInt(q.get("from")!), to: BigInt(q.get("to")!), available_from: 0, lines: [line(text, Number(request.slice("attr.request_id=r".length)))], cursor: null, ties: [] };
    const cursor = q.get("cursor");
    const below = cursor ? Number(cursor.split(":")[1]) : 250;
    const lines = [];
    for (let i = below - 1; i >= 0 && lines.length < Number(q.get("limit")); i--) lines.push(line(text, i));
    return { k, from: BigInt(q.get("from")!), to: BigInt(q.get("to")!), available_from: 0, lines, cursor: lines.length && lines[lines.length - 1].k > 0 ? `${text}:${lines[lines.length - 1].k}` : null, ties: [] };
  });
  const release = () => held.splice(0).forEach((r) => r());
  return { w, api, state, release, held };
}

test.describe("paging the log by the page answered", () => {
  test("Older lines waits for the new filter's page, and pages that filter from that page's cursor", async ({ page, context }) => {
    const { api, state, release, held } = pagedLogs(() => ({ at: END, k: 1000n }));
    await serve(context, api);
    await open(page, "?view=logs");
    const logs = page.getByRole("region", { name: "Log lines" });
    const older = logs.getByRole("button", { name: "Older lines" });
    await expect(page.locator("table.lines td.body").first()).toHaveText("all 249");
    // Another filter, its page slow: the page shown is the last filter's, and so is its cursor.
    state.hold = (u) => u.searchParams.get("text") === "B";
    await page.getByLabel("Text in the line").fill("B");
    await page.getByLabel("Text in the line").press("Enter");
    await expect.poll(() => held.length).toBe(1);
    await expect(older).toBeDisabled();
    state.hold = null;
    release();
    await expect(page.locator("table.lines td.body").first()).toHaveText("B 249");
    await older.click();
    await expect(page.getByTestId("paging")).toContainText("Lines 101 to 200");
    await expect(page.locator("table.lines td.body").first()).toHaveText("B 149");
    const paged = state.asked.filter((u) => u.searchParams.get("cursor"));
    expect(paged.map((u) => [u.searchParams.get("text"), u.searchParams.get("cursor")])).toEqual([["B", "B:150"]]);
  });

  test("two clicks during a slow page advance one page, from one cursor", async ({ page, context }) => {
    const { api, state, release } = pagedLogs(() => ({ at: END, k: 1000n }));
    await serve(context, api);
    await open(page, "?view=logs");
    const logs = page.getByRole("region", { name: "Log lines" });
    await expect(page.locator("table.lines td.body").first()).toHaveText("all 249");
    state.hold = (u) => u.searchParams.get("cursor") !== null;
    await logs.getByRole("button", { name: "Older lines" }).dblclick();
    await page.waitForTimeout(200);
    state.hold = null;
    release();
    await expect(page.locator("table.lines td.body").first()).toHaveText("all 149");
    await expect(page.getByTestId("paging")).toContainText("Lines 101 to 200");
    expect(new Set(state.asked.filter((u) => u.searchParams.get("cursor")).map((u) => u.searchParams.get("cursor")))).toEqual(new Set([":150"]));
  });

  test("the count beside a paged log and the shared held line follow the rows' original question", async ({ page, context }) => {
    let k = 1000n;
    const { api } = pagedLogs(() => ({ at: END, k }));
    await serve(context, (url, request) => {
      if (url.pathname !== "/v1/app/logs/stats") return api(url, request);
      const count = Number(url.searchParams.get("k"));
      return statsAnswer(url, [{ values: { count }, left_out: {} }]);
    });
    await page.clock.install();
    await open(page, "?view=logs");
    await expect(page.getByTestId("lines-count")).toHaveAttribute("data-value", "1000");
    await page.getByRole("button", { name: "Older lines" }).click();
    await expect(page.getByTestId("paging")).toContainText("K 1000");
    k = 1001n;
    await page.clock.fastForward(30_000);
    await expect(page.getByTestId("shown-k")).toHaveText("K 1,001");
    await expect(page.getByTestId("snapshot-held")).toContainText("K 1,000");
    await expect(page.getByTestId("lines-count")).toHaveAttribute("data-value", "1000");
    await page.getByRole("button", { name: "Back to the newest" }).click();
    await expect(page.getByTestId("lines-count")).toHaveAttribute("data-value", "1001");
    await expect(page.getByTestId("snapshot-held")).toHaveCount(0);
  });

  test("a request opened from a held page asks with that page's range and K", async ({ page, context }) => {
    let tick = 0;
    const { api, state } = pagedLogs(() => ({ at: END + BigInt(tick) * 30n * SECOND, k: 1000n + BigInt(tick) }));
    await serve(context, api);
    await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
    await page.clock.pauseAt(new Date("2027-01-15T09:00:01Z"));
    await open(page, "?view=logs");
    const logs = page.getByRole("region", { name: "Log lines" });
    await expect(page.locator("table.lines td.body").first()).toHaveText("all 249");
    await logs.getByRole("button", { name: "Older lines" }).click();
    await expect(page.getByTestId("paging")).toContainText("Lines 101 to 200");
    const held = state.asked.find((u) => u.searchParams.get("cursor"))!;
    // The page follows on; the page read is held.
    tick = 1;
    await page.clock.runFor(30_000);
    await expect(page.getByTestId("shown-k")).toHaveText("K 1,001");
    await page.locator("table.lines tr", { hasText: "all 120" }).getByRole("button", { name: "Its request" }).click();
    await expect(page.getByRole("region", { name: "Request r120" })).toContainText("all 120");
    const asked = state.asked.filter((u) => u.searchParams.getAll("where").includes("attr.request_id=r120"));
    expect(asked.length).toBeGreaterThan(0);
    for (const u of asked) for (const p of ["from", "to", "k"]) expect([p, u.searchParams.get(p)]).toEqual([p, held.searchParams.get(p)]);
  });
});

// The service document lists the metrics the workload sends in the requested range.
const WEB = { authority: `host:${ALPHA}`, kind: "Unit", namespace: "-", name: "web.service" };
const WEB_AT = `?view=services&sel=${encodeURIComponent(`host:${ALPHA},Unit,-,web.service`)}`;
const quarterOf = (u: URL) => BigInt(u.searchParams.get("to") ?? "0") - BigInt(u.searchParams.get("from") ?? "0") === 15n * 60n * SECOND;
const panelId = (name: string) => name.replace(/_/g, "-");
/** The document the server makes of web.service: one stat a metric it sent, in a row. */
const documentOf = (names: string[]) => ({
  schema: "infrensic.dashboard/1",
  title: "web.service",
  project: "everything",
  time: { default: "1h" },
  panels: names.map((name, i) => ({ id: panelId(name), type: "stat", title: name, grid: { x: i * 8, y: 0, w: 8, h: 4 }, options: { figure: { value: { query: "a" } } }, queries: [{ id: "a", kind: "app-series", name, fn: name.endsWith("_ready") ? "last" : "rate", workload: WEB }] })),
});
/** `/v1/service` and `/v1/app/series` of the names sent in the range: `names(url)`, and only those have values. */
function servicePage(names: (url: URL) => string[]): Answerer {
  return (url) => {
    const q = url.searchParams;
    if (url.pathname === "/v1/service") return { project: null, k: BigInt(q.get("k")!), from: BigInt(q.get("from")!), to: BigInt(q.get("to")!), evidence: { complete: true, said: [] }, document: documentOf(names(url)), problems: [], in_projects: [], in_everything: [WEB] };
    if (url.pathname === "/v1/app/series") return appSeries(url, (u) => (!names(u).includes(u.searchParams.get("name")!) ? null : u.searchParams.get("name")!.endsWith("_ready") ? 1 : 2));
    return undefined;
  };
}

test.describe("a service's page, by the document of the range asked", () => {
  test("a new range's document, slow to come, renames the request counter and drops a gauge: the page stays, nothing of the new range is asked by the old names, and each panel is drawn by its own answer", async ({ page, context }) => {
    // While the new range's document is read, the old document's board is
    // drawn on the frame it was asked by, and says so (views/Service.tsx's `drawnOn`), so no panel
    // asks the new range by the old names.
    const hour = ["web_http_server_requests_total", "web_database_ready", "web_active_snapshot_ready"];
    const quarter = ["web_http_requests_total", "web_database_ready"];
    const held: (() => void)[] = [];
    const answer = servicePage((u) => (quarterOf(u) ? quarter : hour));
    const { world: w, api } = world(undefined, async (url, request) => {
      // The new range's document is slow.
      if (url.pathname === "/v1/service" && quarterOf(url)) await new Promise<void>((r) => held.push(r));
      return answer(url, request);
    });
    const errors: string[] = [];
    page.on("pageerror", (e) => errors.push(e.message));
    await serve(context, api);
    await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
    await open(page, WEB_AT);
    const board = page.locator("section.workload-board");
    const drawn = (name: string) => board.locator(`section.panel-frame[data-panel="${panelId(name)}"]`);
    const figure = (name: string) => board.locator(`[data-figure="${panelId(name)}/figure"]`);
    for (const name of hour) await expect(drawn(name)).toHaveAttribute("data-drawn", "yes");
    await expect(figure("web_http_server_requests_total")).toHaveAttribute("data-value", "2");
    await page.getByRole("group", { name: "Range" }).getByRole("button", { name: "15 min" }).click();
    await expect.poll(() => held.length).toBe(1);
    await page.clock.runFor(2_000);
    const quarterly = () => w.asked.filter((u) => u.pathname === "/v1/app/series" && quarterOf(u)).map((u) => u.searchParams.get("name"));
    // Nothing is asked of the new range by a name its document does not have.
    expect(quarterly().filter((n) => !quarter.includes(n!))).toEqual([]);
    expect(errors).toEqual([]);
    await expect(page.getByRole("article", { name: "web.service" })).toBeVisible();
    held.splice(0).forEach((r) => r());
    await expect(board.locator("section.panel-frame[data-panel]")).toHaveCount(2);
    for (const name of quarter) await expect(drawn(name)).toHaveAttribute("data-drawn", "yes");
    await expect(figure("web_http_requests_total")).toHaveAttribute("data-value", "2");
    await expect(figure("web_database_ready")).toHaveAttribute("data-value", "1");
    expect(quarterly()).toContain("web_http_requests_total");
    expect(errors).toEqual([]);
  });
});

test.describe("a legacy overview address", () => {
  const HELD = `from=${END - HOUR}&to=${END}&v=${END}&k=4242`;
  /** Opens an address, and gives every address the page wrote since its first script, with how. */
  async function opened(page: Page, search: string): Promise<string[]> {
    await page.addInitScript(() => {
      const written: string[] = [];
      (window as unknown as { __written: string[] }).__written = written;
      for (const how of ["pushState", "replaceState"] as const) {
        const real = window.history[how].bind(window.history);
        window.history[how] = (state: unknown, unused: string, url?: string | URL | null) => {
          real(state, unused, url);
          if (url !== undefined && url !== null) written.push(`${how} ${window.location.search}`);
        };
      }
    });
    await open(page, search);
    await expect(page.locator(".board")).toHaveAttribute("aria-busy", "false");
    return page.evaluate(() => (window as unknown as { __written: string[] }).__written);
  }
  const search = (page: Page) => new URL(page.url()).search;

  for (const [what, asked, landed] of [
    ["alone opens the first project's landing", "?view=overview", "?view=board&project=orchard&range=1h"],
    ["of a project opens that project's landing", "?view=overview&project=standin", "?view=board&project=standin&range=1h"],
    ["of everything else opens the first project's landing", "?view=overview&unclaimed=yes", "?view=board&project=orchard&range=1h"],
    ["following a range keeps it", "?view=overview&project=standin&range=6h", "?view=board&project=standin&range=6h"],
    [
      "held, with what only Explore read, opens the landing held there at its pv, and carries none of the rest",
      `?view=overview&project=standin&pv=2&${HELD}&sel=${encodeURIComponent(`host:${ALPHA},Unit,-,web.service`)}&where=service%3Dweb&text=error&lookback=60&agents=hidden&open=req-04`,
      `?view=board&project=standin&dash=overview&dv=5&pv=2&${HELD}`,
    ],
    ["held of no project opens the first project's landing, held", `?view=overview&${HELD}`, `?view=board&project=orchard&dash=overview&dv=1&pv=1&${HELD}`],
  ] as const) {
    test(`${what}, in the entry it was opened in`, async ({ page, context }) => {
      await serve(context, boards().api);
      const written = await opened(page, asked);
      await expect.poll(() => search(page)).toBe(landed);
      // Rewritten, never pushed: Back does not return to a view that is gone.
      expect(written.filter((w) => !w.startsWith("replaceState"))).toEqual([]);
      // The token's removal writes the address as given; the very next write is the landing's.
      expect(written.slice(1).filter((w) => w.includes("view=overview"))).toEqual([]);
      expect(written[1]).toMatch(/^replaceState \?view=board(&|$)/);
      expect(await violations(page)).toEqual([]);
    });
  }

  test("the dashboard overview, orchard's and the stand-in's landing, is another thing: its slug opens it", async ({ page, context }) => {
    await serve(context, boards().api);
    await opened(page, "?view=board&project=standin&dash=overview");
    await expect.poll(() => search(page)).toBe("?view=board&project=standin&dash=overview&range=1h");
  });

  test("a view the page does not know opens the landing", async ({ page, context }) => {
    await serve(context, boards().api);
    await opened(page, "?view=nope&project=standin");
    await expect.poll(() => search(page)).toBe("?view=board&project=standin&range=1h");
  });

  test("with no project kept, an address of it opens the map of everything and says no project is configured", async ({ page, context }) => {
    await serve(context, boards({ projects: {} }).api);
    await open(page, `?view=overview&${HELD}`);
    await expect(page.getByRole("main", { name: "Map" }).getByRole("status").filter({ hasText: "No project is kept yet" })).toBeVisible();
    expect(search(page)).toBe(`?view=map&${HELD}`);
  });

  test("no link the page writes names the view: the navigation lists every other", async ({ page, context }) => {
    await serve(context, world().api);
    await open(page, "?view=hosts");
    await expect(page.getByRole("navigation", { name: "Views" }).getByRole("link")).toHaveText(["Dashboards", "Services", "Logs", "Traces", "Platform", "Map", "Ports", "Hosts"]);
    await expect(page.locator('a[href*="view=overview"]')).toHaveCount(0);
  });
});

test.describe("the address, read as the page offers it", () => {
  test("a lookback the page does not offer is read as the default, and asked as it", async ({ page, context }) => {
    const { world: w, api } = world();
    await serve(context, api);
    await open(page, "?view=map&lookback=3600");
    await expect(page.getByLabel("Connections open in the last")).toHaveValue("300");
    await expect.poll(() => w.asked.filter((u) => u.searchParams.has("lookback_s")).length).toBeGreaterThan(0);
    expect([...new Set(w.asked.filter((u) => u.searchParams.has("lookback_s")).map((u) => u.searchParams.get("lookback_s")))]).toEqual(["300"]);
    // Those it offers are kept.
    await open(page, "?view=map&lookback=900");
    await expect(page.getByLabel("Connections open in the last")).toHaveValue("900");
    expect(new URL(page.url()).searchParams.get("lookback")).toBe("900");
  });
});

test.describe("an answer of an earlier refresh, said as such", () => {
  /** A following page whose next refresh's answers are slow to come: those `slow` matches, asked by K 1,001. */
  const following = (slow: (u: URL) => boolean, also?: Answerer) => {
    let tick = 0;
    let holding = true;
    const held: (() => void)[] = [];
    const { api } = world(
      () => ({ at: END + BigInt(tick) * 30n * SECOND, k: 1000n + BigInt(tick) }),
      async (url, request) => {
        if (holding && url.searchParams.get("k") === "1001" && slow(url)) await new Promise<void>((r) => held.push(r));
        return also ? also(url, request) : undefined;
      },
    );
    const release = () => {
      holding = false;
      held.splice(0).forEach((r) => r());
    };
    return { api, next: () => (tick += 1), held, release };
  };
  const clockOf = (page: import("@playwright/test").Page, ns: bigint) => page.evaluate((ms) => new Date(ms).toTimeString().slice(0, 8), Number(ns / 1_000_000n));

  test("a refreshed map cannot show the previous workload's PIDs as current", async ({ page, context }) => {
    const f = following((u) => u.pathname === "/v1/workload", (url) => {
      if (url.pathname !== "/v1/workload") return undefined;
      const a = workload(url);
      return { ...a, workload: { ...a.workload, members: a.workload.members.map((m) => ({ ...m, process: { ...m.process, pid: Number(a.k) } })) } };
    });
    await serve(context, f.api);
    await page.clock.install();
    await open(page, WEB_AT.replace("view=services", "view=map"));
    const panel = page.locator("aside.panel");
    await expect(panel).toContainText("PID 1000");
    f.next();
    await page.clock.fastForward(30_000);
    await expect.poll(() => f.held.length).toBeGreaterThan(0);
    await expect(page.getByTestId("known-at")).toHaveText("everything stored, 1001 records");
    await expect.poll(async () => !(await panel.textContent())?.includes("PID 1000") || await page.getByTestId("snapshot-held").isVisible()).toBe(true);
    f.release();
    await expect(panel).toContainText("PID 1001");
    await expect(page.getByTestId("snapshot-held")).toHaveCount(0);
  });

  test("a services row takes telemetry from the frame of its graph", async ({ page, context }) => {
    const f = following((u) => u.pathname === "/v1/app/sources", (url) => {
      if (url.pathname !== "/v1/app/sources") return undefined;
      const a = sources(url);
      a.sources[0].source.signals = [a.k === 1000n ? "logs" : "traces"];
      return a;
    });
    await serve(context, f.api);
    await page.clock.install();
    await open(page, "?view=services");
    const cell = page.locator(".svc-main tr").filter({ hasText: "web.service" }).locator(".telemetry");
    await expect(cell).toHaveText("logs");
    f.next();
    await page.clock.fastForward(30_000);
    await expect.poll(() => f.held.length).toBeGreaterThan(0);
    await expect(page.getByTestId("known-at")).toHaveText("everything stored, 1001 records");
    await expect(cell).toHaveText("reading");
    f.release();
    await expect(cell).toHaveText("traces");
  });

  test("At V withholds earlier sockets while their new frame is being read", async ({ page, context }) => {
    const f = following((u) => u.pathname === "/v1/listeners", servicePage(() => []));
    await serve(context, f.api);
    await page.clock.install();
    await open(page, WEB_AT);
    const sockets = page.locator(".workload-at-v tr[data-port]");
    await expect(sockets).toHaveCount(1);
    f.next();
    await page.clock.fastForward(30_000);
    await expect.poll(() => f.held.length).toBeGreaterThan(0);
    await expect(page.getByTestId("known-at")).toHaveText("everything stored, 1001 records");
    await expect(sockets).toHaveCount(0);
    f.release();
    await expect(sockets).toHaveCount(1);
  });

  test("a second host on the graph invalidates the first host's CPU total", async ({ page, context }) => {
    const f = following((u) => u.pathname === "/v1/metrics/host" && u.searchParams.get("producers") === BETA, (url) => {
      const q = url.searchParams;
      if (q.get("k") !== "1000") return undefined;
      if (url.pathname === "/v1/graph") {
        const a = graph(BigInt(q.get("at")!), 1000n);
        return { ...a, graph: { ...a.graph, producers: a.graph.producers.slice(0, 1) } };
      }
      if (url.pathname === "/v1/producers") {
        const a = producers(BigInt(q.get("at")!), 1000n);
        return { ...a, producers: a.producers.slice(0, 1) };
      }
      return undefined;
    });
    await serve(context, f.api);
    await page.clock.install();
    await open(page, "?view=hosts");
    const busy = page.getByTestId("band-busy");
    await expect(busy).toContainText("1 of 1 host reporting");
    f.next();
    await page.clock.fastForward(30_000);
    await expect(page.getByTestId("summary")).toContainText("2 hosts");
    await expect.poll(() => f.held.length).toBeGreaterThan(0);
    await expect(busy).toContainText("Reading busy CPU");
    f.release();
    await expect(busy).toContainText("2 of 2 hosts reporting");
  });

  test("Hosts' strip and the band are said to be of the V and K they answer", async ({ page, context }) => {
    const f = following((u) => u.pathname === "/v1/metrics/host");
    await serve(context, f.api);
    await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
    await page.clock.pauseAt(new Date("2027-01-15T09:00:01Z"));
    await open(page, "?view=hosts");
    const busy = page.locator(".hosts-view .strip").getByTestId("strip-busy");
    await expect(busy.locator(".detail")).toHaveText("2 of 2 hosts reporting at V");
    const figure = await busy.locator(".figure").textContent();
    f.next();
    await page.clock.runFor(30_000);
    await expect(page.getByTestId("shown-k")).toHaveText("K 1,001");
    await expect.poll(() => f.held.length).toBeGreaterThan(1);
    const was = `Of V ${await clockOf(page, END)}, K 1,000`;
    await expect(busy).toContainText(was);
    await expect(page.getByTestId("band-busy")).toContainText(was);
    // The earlier answer's figure, kept and said to be its own, not V's.
    await expect(busy.locator(".figure")).toHaveText(figure!);
    f.release();
    await expect(busy.locator(".detail")).toHaveText("2 of 2 hosts reporting at V");
    await expect(page.locator(".hosts-view .strip")).not.toContainText("Of V");
  });

  test("a service's page: a panel of the earlier answer is kept whole, and says its V and K until the page's is read", async ({ page, context }) => {
    const f = following((u) => u.pathname === "/v1/app/series", servicePage(() => ["web_http_server_requests_total", "web_database_ready"]));
    await serve(context, f.api);
    await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
    await page.clock.pauseAt(new Date("2027-01-15T09:00:01Z"));
    await open(page, WEB_AT);
    const rate = page.locator(`section.workload-board section.panel-frame[data-panel="${panelId("web_http_server_requests_total")}"]`);
    await expect(rate).toHaveAttribute("data-drawn", "yes");
    await expect(rate.locator("[data-figure]")).toHaveAttribute("data-value", "2");
    f.next();
    await page.clock.runFor(30_000);
    await expect(page.getByTestId("shown-k")).toHaveText("K 1,001");
    await expect.poll(() => f.held.length).toBeGreaterThan(1);
    await expect(rate).toHaveClass(/held/);
    await expect(rate.locator(".held-line")).toContainText(`V ${await clockOf(page, END)}, K 1,000: an earlier answer, kept until the page's is read.`);
    await expect(rate.locator("[data-figure]")).toHaveAttribute("data-value", "2");
    await expect(page.getByTestId("band-busy")).not.toContainText("Of V");
    await expect(page.getByTestId("snapshot-held")).toContainText("earlier");
    f.release();
    await expect(rate).not.toHaveClass(/held/);
    await expect(page.locator("section.workload-board .held-line")).toHaveCount(0);
    await expect(page.getByTestId("snapshot-held")).toHaveCount(0);
  });
});
