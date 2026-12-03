import { expect, test, type Page } from "@playwright/test";
import { boards, dashboard, held, seriesAnswer, stat, statsAnswer, workloadAnswer } from "./boards";
import { HOUR, MINUTE, Reply, SECOND, Status, open, serve, violations, type Answerer } from "./mock";

// The frame's identity and the answer store: what a board is of, and what its answers are of.
test.use({ timezoneId: "UTC" });

const V = 1_800_000_000_000_000_000n + 21_731n * SECOND;
const F = V - HOUR;
const held_ = (dash: string, dv: number | bigint, more: { pv?: number; from?: bigint; to?: bigint; v?: bigint; k?: bigint | number } = {}) =>
  `?view=board&project=standin&dash=${dash}&dv=${dv}&pv=${more.pv ?? 2}&from=${more.from ?? F}&to=${more.to ?? V}&v=${more.v ?? more.to ?? V}&k=${more.k ?? 7}`;
const heldAt = (dv: number | bigint, more: { from?: bigint; to?: bigint; v?: bigint; k?: bigint | number } = {}) => held_("overview", dv, more);

const data = (a: { url: URL }) => /^\/v1\/(app\/|metrics|graph)/.test(a.url.pathname);
const panel = (page: Page, id: string) => page.locator(`[data-panel="${id}"]`);
const figure = (page: Page, at: string) => page.locator(`[data-figure="${at}"]`);
const search = (page: Page) => new URL(page.url()).search;
const bar = (page: Page) => page.locator(".board-bar");

/** An app series answered for its URL: one series, its value at each step. */
function series(url: URL, value: (i: number, t: bigint) => number | null, more: { k?: bigint; version?: bigint } = {}) {
  const q = url.searchParams;
  const [from, to] = [BigInt(q.get("from")!), BigInt(q.get("to")!)];
  const stepS = Number(q.get("step_s"));
  const steps: bigint[] = [];
  for (let t = from; t <= to; t += BigInt(stepS) * SECOND) steps.push(t);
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

function landing(texts: string | string[], also?: Answerer, more: Record<string, string[]> = {}) {
  return boards({ dashboards: { standin: { overview: Array.isArray(texts) ? texts : [texts], ...more } } }, also);
}

const one = (id: string, grid: { x: number; y: number; w: number; h: number }, name: string, figure: Record<string, unknown> = {}, more: Record<string, unknown> = {}) =>
  stat(id, grid, { options: { figure: { value: { query: "q" }, ...figure }, ...more }, queries: [{ id: "q", kind: "app-series", name, fn: "rate" }] });

/** Another entry of the page's history, as Back and Forward reach one: no reload. */
async function enter(page: Page, at: string) {
  await page.evaluate((s) => {
    window.history.pushState(null, "", s);
    window.dispatchEvent(new PopStateEvent("popstate"));
  }, at);
}

test("a switch whose dashboard cannot be read never makes the board before it current", async ({ page, context }) => {
  const { api } = landing(dashboard("standin", "A", [one("rate", { x: 0, y: 0, w: 6, h: 4 }, "requests_total")]), (url) => {
    if (url.pathname === "/v1/projects/standin/dashboards/flow-check") return new Status(503, "too many questions at once: ask again");
    if (url.searchParams.get("name") === "requests_total") return series(url, () => 2);
    return undefined;
  });
  await serve(context, api);
  await open(page, heldAt(1));
  await expect(panel(page, "rate")).toHaveAttribute("data-drawn", "yes");
  const b = held_("flow-check", 1);
  await enter(page, b);
  await expect(page.getByRole("alert")).toHaveText("The server is busy: too many questions at once: ask again");
  await page.waitForTimeout(300);
  // A is not B: never drawn as current under B's address, and the address still names B.
  await expect(page.locator('[data-panel="rate"][data-drawn=yes]')).toHaveCount(0);
  expect(search(page)).toBe(b);
  await expect(bar(page).getByTestId("dashboard")).not.toHaveText("A");
  await expect(bar(page).getByTestId("version")).toHaveCount(0);
  expect(await violations(page)).toEqual([]);
});

test("an answer is shown only when it says it is of the page's K, range, V and project", async ({ page, context }) => {
  const g = (x: number, y = 0) => ({ x, y, w: 4, h: 4 });
  const workloadStat = (id: string, x: number, name: string) =>
    stat(id, g(x, 4), { options: { figure: { value: { query: "q", field: "cpu_cores" }, unit: "cores" } }, queries: [{ id: "q", kind: "workload-metrics", workload: { authority: "cluster:lab", kind: "K8s", namespace: "shop", name } }] });
  const doc = dashboard("standin", "Identity", [
    one("fine", g(0), "fine"),
    one("no-k", g(4), "no_k"),
    one("no-range", g(8), "no_range"),
    one("no-project", g(12), "no_project"),
    one("other-name", g(16), "other_name"),
    workloadStat("members", 0, "same"),
    workloadStat("other-members", 4, "moved"),
    workloadStat("no-members", 8, "unsaid"),
  ]);
  const { api } = landing(doc, (url) => {
    const q = url.searchParams;
    if (url.pathname === "/v1/metrics") {
      const answer = workloadAnswer(url, { cpu_cores: () => 0.5 }, undefined, q.get("name") === "moved" ? { membersAt: V - 7n * MINUTE } : {});
      if (q.get("name") === "unsaid") {
        const { members_at: _, ...rest } = answer;
        return rest;
      }
      return answer;
    }
    if (url.pathname !== "/v1/app/series") return undefined;
    const answer = series(url, () => 2);
    switch (q.get("name")) {
      case "no_k": {
        const { k: _, ...rest } = answer;
        return rest;
      }
      case "no_range": {
        const { from: _, ...rest } = answer;
        return rest;
      }
      case "no_project": {
        const { project: _, ...rest } = answer;
        return rest;
      }
      case "other_name":
        return { ...answer, project: { name: "other", version: 2n } };
      default:
        return q.get("name") === "fine" ? answer : undefined;
    }
  });
  await serve(context, api);
  await open(page, heldAt(1));
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(8);
  await expect(figure(page, "fine/figure")).toHaveText("2");
  await expect(figure(page, "members/figure")).toHaveText("0.50 cores");
  await expect(figure(page, "no-k/figure")).toHaveText("This answer does not say which K it is of, so it is not shown.");
  await expect(figure(page, "no-range/figure")).toHaveText("This answer does not say which range it is of, so it is not shown.");
  await expect(figure(page, "no-project/figure")).toHaveText("This answer does not say which project it is of, so it is not shown.");
  await expect(figure(page, "other-name/figure")).toHaveText("This answer is of the project other, not the page's project standin, so it is not shown.");
  await expect(figure(page, "other-members/figure")).toHaveText("This answer is of another V than the page's, so it is not shown.");
  await expect(figure(page, "no-members/figure")).toHaveText("This answer does not say which V it is of, so it is not shown.");
  for (const id of ["no-k", "no-range", "no-project", "other-name", "other-members", "no-members"]) await expect(figure(page, `${id}/figure`)).not.toHaveAttribute("data-value");
  expect(await violations(page)).toEqual([]);
});

test("a snapshot kept across a change of type is drawn by its own type", async ({ page, context }) => {
  const grid = { x: 0, y: 0, w: 6, h: 4 };
  const asRing = dashboard("standin", "Share", [{ id: "p", type: "ring", title: "Share", grid, options: { figure: { value: { query: "part" } }, of: { value: { query: "whole" } } }, queries: [{ id: "part", kind: "app-series", name: "part_total", fn: "rate" }, { id: "whole", kind: "app-series", name: "whole_total", fn: "rate" }] }]);
  const asStat = dashboard("standin", "Share", [stat("p", grid, { title: "Share", options: { figure: { value: { query: "part" } } }, queries: [{ id: "part", kind: "app-series", name: "slow_total", fn: "rate" }] })]);
  const gate = held();
  const { api } = landing([asRing, asStat], async (url) => {
    const name = url.searchParams.get("name");
    if (name === "slow_total") await gate.until;
    if (name === "part_total") return series(url, () => 10);
    if (name === "whole_total") return series(url, () => 100);
    if (name === "slow_total") return series(url, () => 3);
    return undefined;
  });
  await serve(context, api);
  await open(page, heldAt(1));
  await expect(panel(page, "p")).toHaveAttribute("data-drawn", "yes");
  await expect(figure(page, "p/figure")).toHaveText("10.0%");
  // Version 2 makes it a stat of a slow question: the ring's snapshot stays, drawn as the ring it is.
  await enter(page, heldAt(2));
  await expect(panel(page, "p")).toHaveClass(/held/);
  await page.waitForTimeout(300);
  await expect(figure(page, "p/figure")).toHaveText("10.0%");
  await expect(panel(page, "p").locator(".ring-share")).toHaveCount(1);
  gate.letGo();
  await expect(panel(page, "p")).toHaveAttribute("data-drawn", "yes");
  await expect(figure(page, "p/figure")).toHaveText("3");
  expect(await violations(page)).toEqual([]);
});

test("a snapshot kept across a change of version says its own revision's panel problems", async ({ page, context }) => {
  const grid = { x: 0, y: 0, w: 6, h: 4 };
  const [OLD, NEW] = ["version 1's title is said of version 1", "version 2's title is said of version 2"];
  const v1 = dashboard("standin", "Problems", [stat("p", grid, { title: "One", options: { figure: { value: { query: "q" } } }, queries: [{ id: "q", kind: "app-series", name: "part_total", fn: "rate" }] })]);
  const v2 = dashboard("standin", "Problems", [stat("p", grid, { title: "Two", options: { figure: { value: { query: "q" } } }, queries: [{ id: "q", kind: "app-series", name: "slow_total", fn: "rate" }] })]);
  const gate = held();
  const { world, api } = landing([v1, v2], async (url) => {
    const name = url.searchParams.get("name");
    if (name === "slow_total") await gate.until;
    if (name === "part_total") return series(url, () => 10);
    if (name === "slow_total") return series(url, () => 3);
    return undefined;
  });
  world.check = (text) => [{ at: "/panels/0/title", why: text.includes("slow_total") ? NEW : OLD }];
  await serve(context, api);
  await open(page, heldAt(1));
  await expect(panel(page, "p")).toHaveAttribute("data-drawn", "yes");
  await expect(panel(page, "p").locator(".panel-problems")).toHaveText(OLD);
  // Version 2 is checked, its question slow: the snapshot kept is version 1's, and says version 1's problems.
  await enter(page, heldAt(2));
  await expect(panel(page, "p")).toHaveClass(/held/);
  await page.waitForTimeout(300);
  await expect(panel(page, "p").locator(".panel-problems")).toHaveText(OLD);
  gate.letGo();
  await expect(panel(page, "p")).toHaveAttribute("data-drawn", "yes");
  await expect(panel(page, "p").locator(".panel-problems")).toHaveText(NEW);
  expect(await violations(page)).toEqual([]);
});

test("a panel reads its answers by the query it sent, its variables put in", async ({ page, context }) => {
  const P95 = "quantile:attr.duration_ms:0.95";
  const variables = [
    { name: "dimension", query: { kind: "log-values", field: "attr.dimension" }, default: "attr.route" },
    { name: "rank", query: { kind: "log-values", field: "attr.rank" }, default: "count:desc" },
    { name: "label", query: { kind: "log-values", field: "attr.label" }, default: "label.route" },
  ];
  const doc = dashboard(
    "standin",
    "Effective",
    [
      { id: "ranked", type: "bars", title: "ranked", grid: { x: 0, y: 0, w: 8, h: 5 }, options: { limit: 6 }, queries: [{ id: "q", kind: "log-stats", by: ["$dimension"], agg: ["count", P95], sort: "$rank", limit: 20 }] },
      { id: "routes", type: "timeseries", title: "routes", grid: { x: 8, y: 0, w: 12, h: 5 }, options: { unit: "req/s" }, queries: [{ id: "q", kind: "app-series", name: "requests_total", fn: "rate", by: ["$label"] }] },
    ],
    { variables },
  );
  const { api } = landing(doc, (url) => {
    if (url.pathname === "/v1/app/logs/stats") {
      expect(url.searchParams.getAll("by")).toEqual(["attr.route"]);
      expect(url.searchParams.get("sort")).toBe("count:desc");
      return statsAnswer(url, [{ by: { "attr.route": "/a" }, values: { count: 30, [P95]: 100 } }, { by: { "attr.route": "/b" }, values: { count: 12, [P95]: 900 } }]);
    }
    if (url.pathname === "/v1/app/series") return seriesAnswer(url, [{ labels: { "label.route": "/a" }, value: () => 2 }, { labels: { "label.route": "/b" }, value: () => 1 }]);
    return undefined;
  });
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt(1));
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(2);
  // Ranked by the aggregate $rank names, and named by the field $dimension names.
  await expect(panel(page, "ranked").locator(".bar[data-bar] .bar-name")).toHaveText(["/a", "/b"]);
  await expect(panel(page, "ranked").locator(".bar[data-bar] .bar-value")).toHaveText(["30", "12"]);
  // Two routes, two names.
  const legend = panel(page, "routes").locator(".legend li[data-line]");
  await expect(legend).toHaveCount(2);
  await expect(legend.nth(0)).toContainText("/a");
  await expect(legend.nth(1)).toContainText("/b");
  expect(await violations(page)).toEqual([]);
});

test("a dependent variable's menu lists only the values of the choice it depends on", async ({ page, context }) => {
  const SERVICE = { name: "service", query: { kind: "label-values", metric: "requests_total", label: "service" }, default: "a" };
  const ROUTE = { name: "route", query: { kind: "log-values", field: "attr.route", where: ["attr.service=$service"] }, any: true };
  const doc = dashboard("standin", "Dependent", [stat("rate", { x: 0, y: 0, w: 6, h: 4 }, { options: { figure: { value: { query: "q" } } }, queries: [{ id: "q", kind: "app-series", name: "requests_total", fn: "rate", where: ["label.service=$service", "label.route=$route"] }] })], { variables: [SERVICE, ROUTE] });
  const gate = held();
  let refuseB = false;
  const values = (url: URL, list: string[]) => ({ k: BigInt(url.searchParams.get("k")!), from: BigInt(url.searchParams.get("from")!), to: BigInt(url.searchParams.get("to")!), ...(url.searchParams.get("label") ? { metric: "requests_total", label: "service" } : { field: "attr.route" }), values: list.map((value, i) => ({ value, streams: i + 1, count: i + 1 })), truncated: false, project: { name: "standin", version: 2n } });
  const { api } = landing(doc, async (url) => {
    if (url.pathname === "/v1/app/series") return series(url, () => 1);
    if (url.pathname === "/v1/app/metrics/values") return values(url, ["a", "b"]);
    if (url.pathname !== "/v1/app/logs/values") return undefined;
    const service = url.searchParams.getAll("where")[0];
    if (service === "attr.service=b") {
      await gate.until;
      if (refuseB) return new Status(503, "too many questions at once: ask again");
      return values(url, ["/b-only"]);
    }
    return values(url, ["/a-only", "/a-too"]);
  });
  await serve(context, api);
  await open(page, heldAt(1));
  await expect(panel(page, "rate")).toHaveAttribute("data-drawn", "yes");
  const menu = async (name: string) => {
    await page.getByTestId(`variable-${name}`).click();
    return page.getByRole("group", { name: `Values of ${name}` });
  };
  let routes = await menu("route");
  await expect(routes.getByRole("button", { name: "/a-only", exact: true })).toBeVisible();
  await page.keyboard.press("Escape");
  // Service b, whose routes are still being read: a's are not offered under b.
  refuseB = true;
  const services = await menu("service");
  await services.getByRole("button", { name: "b", exact: true }).click();
  await expect.poll(() => new URL(page.url()).searchParams.get("var.service")).toBe("b");
  routes = await menu("route");
  await expect(routes).toContainText("Reading its values.");
  await expect(routes.getByRole("button", { name: "/a-only", exact: true })).toHaveCount(0);
  await page.keyboard.press("Escape");
  // And when b's routes cannot be read, a's are still not offered: the refusal is said.
  gate.letGo();
  routes = await menu("route");
  await expect(routes).toContainText("The server is busy: too many questions at once: ask again");
  await expect(routes.getByRole("button", { name: "/a-only", exact: true })).toHaveCount(0);
  await expect(routes.getByRole("button", { name: "any", exact: true })).toHaveAttribute("aria-pressed", "true");
  await page.keyboard.press("Escape");
  expect(await violations(page)).toEqual([]);
});

test("what the check refuses is said where it is, and what it takes is still drawn", async ({ page, context }) => {
  const GONE = "no part gone in project standin: its parts are web, store, landing, curated, output";
  const FIELD = "an app-series answer is one value a series, with no field x: read query q without field";
  const q = [{ id: "q", kind: "app-series", name: "requests_total", fn: "rate" }];
  const figure_ = { value: { query: "q" }, label: "rate" };
  const doc = dashboard(
    "standin",
    "Checked",
    [
      { id: "parts", type: "health", title: "Parts", grid: { x: 0, y: 0, w: 6, h: 4 }, options: { tiles: [{ part: "web", figures: [figure_] }, { part: "gone", figures: [figure_] }] }, queries: q },
      stat("stat", { x: 6, y: 0, w: 6, h: 4 }, { options: { figure: { value: { query: "q" } }, also: [{ value: { query: "q" }, label: "also" }] }, queries: q }),
      { id: "lines", type: "timeseries", title: "Lines", grid: { x: 12, y: 0, w: 8, h: 4 }, options: { series: [{ query: "q", field: "x" }] }, queries: q },
    ],
    { variables: [{ name: "route", query: { kind: "label-values", metric: "requests_total", label: "route", part: "gone" }, default: "/a" }] },
  );
  const { world, api } = landing(doc, (url) => (url.pathname === "/v1/app/series" ? series(url, () => 2) : undefined));
  world.check = () => [
    { at: "/panels/0/options/tiles/1/part", why: GONE },
    { at: "/panels/1/options/figure/value", why: "a stat's figure reads this query wrongly" },
    { at: "/panels/2/options/series/0/field", why: FIELD },
    { at: "/variables/0/query/part", why: GONE },
  ];
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt(1));
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(3);
  // The tile whose part the check refused is not fine: it is not known, and says why. Its sibling is drawn.
  const tile = (part: string) => panel(page, "parts").locator(`[data-tile="${part}"]`);
  await expect(tile("web")).toHaveAttribute("data-state", "fine");
  await expect(tile("gone")).toHaveAttribute("data-state", "unknown");
  await tile("gone").focus();
  await expect(panel(page, "parts").locator(".tile-readout")).toContainText(/no part gone in project standin: its parts are web, store, landing, curated, output/i);
  // Said on the tile, not again above it.
  await expect(panel(page, "parts").locator(".panel-problems")).toHaveCount(0);
  await expect(panel(page, "parts").locator(".health-summary")).toHaveText("1 fine, 1 unknown");
  // The stat's refused figure has no value, and says the check's words; its also figure is drawn.
  await expect(figure(page, "stat/figure")).toHaveText("a stat's figure reads this query wrongly");
  await expect(figure(page, "stat/figure")).not.toHaveAttribute("data-value");
  await expect(figure(page, "stat/also/0")).toHaveAttribute("data-value", "2");
  // A problem the type does not draw at its place is said on the panel, never dropped.
  await expect(panel(page, "lines")).toContainText(FIELD);
  // The variable's list is not asked, and its menu says why.
  expect(world.of("/v1/app/metrics/values")).toEqual([]);
  await page.getByTestId("variable-route").click();
  await expect(page.getByRole("group", { name: "Values of route" })).toContainText(GONE);
  expect(await violations(page)).toEqual([]);
});

/** The board's work: in flight, waiting, answers kept, and their bytes. */
async function work(page: Page): Promise<number[]> {
  return ((await page.locator(".board").getAttribute("data-work")) ?? "").split("/").map(Number);
}

test("answers wanted at once stay within 64 MiB, and one that cannot fit says so", async ({ page, context }) => {
  // Nine panels, each its own question, each answer 8 MiB: 72 MiB wanted at once.
  const pad = "x".repeat(8 * 1024 * 1024);
  const panels = Array.from({ length: 9 }, (_, i) => one(`p${i}`, { x: (i % 3) * 8, y: Math.floor(i / 3) * 4, w: 8, h: 4 }, `m${i}`));
  const { api } = landing(dashboard("standin", "Big", panels), (url) => (url.pathname === "/v1/app/series" ? { ...series(url, () => 1), pad } : undefined));
  await serve(context, api);
  await open(page, heldAt(1));
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(9, { timeout: 20_000 });
  await expect.poll(() => work(page).then((w) => w[0] + w[1])).toBe(0);
  const [, , kept, bytes] = await work(page);
  expect(bytes).toBeLessThanOrEqual(64 * 1024 * 1024);
  const refused = page.locator("[data-figure]", { hasText: "The board keeps at most 256 answers, 64 MiB in all, and those it shows leave no room for this one: it is not shown." });
  const shown = page.locator("[data-figure][data-value]");
  // Seven answers of 8 MiB and their series fit in 64 MiB; the two that land after them do not.
  await expect(shown).toHaveCount(7);
  await expect(refused).toHaveCount(2);
  expect(kept).toBeLessThanOrEqual(256);
  expect(await violations(page)).toEqual([]);
});

test("every panel waiting on a question with no room is told so", async ({ page, context }) => {
  // 85 panels of three questions and one of one: 256. Then two panels share the 257th.
  const three = Array.from({ length: 85 }, (_, i) =>
    stat(`p${i}`, { x: (i % 4) * 6, y: Math.floor(i / 4) * 2, w: 6, h: 2 }, { options: { figure: { value: { query: "a" } }, also: [{ value: { query: "b" }, label: "b" }, { value: { query: "c" }, label: "c" }] }, queries: ["a", "b", "c"].map((id) => ({ id, kind: "app-series", name: `m${i}${id}`, fn: "rate" })) }),
  );
  const last = { y: 100 };
  const doc = dashboard("standin", "Full", [...three, one("p85", { x: 0, y: last.y, w: 6, h: 2 }, "m85"), one("y", { x: 6, y: last.y + 2, w: 6, h: 2 }, "shared"), one("z", { x: 12, y: last.y + 2, w: 6, h: 2 }, "shared")]);
  const { world, api } = landing(doc, (url) => (url.pathname === "/v1/app/series" ? series(url, () => 1) : undefined));
  await serve(context, api);
  await open(page, heldAt(1));
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(88, { timeout: 15_000 });
  expect(world.asked.filter(data)).toHaveLength(256);
  for (const id of ["y", "z"]) await expect(figure(page, `${id}/figure`)).toHaveText("This dashboard asks more than 256 questions at once: this one was not asked.");
  expect(await violations(page)).toEqual([]);
});

test("past 256 answers kept, neither one more answer nor a refusal is kept, and a refusal is kept by its words", async ({ page, context }) => {
  // 85 panels of three questions and one of one: 256 answers kept, all shown and wanted. The one
  // is refused with 8 MiB of text beside its words.
  const three = Array.from({ length: 85 }, (_, i) =>
    stat(`p${i}`, { x: (i % 4) * 6, y: Math.floor(i / 4) * 2, w: 6, h: 2 }, { options: { figure: { value: { query: "a" } }, also: [{ value: { query: "b" }, label: "b" }, { value: { query: "c" }, label: "c" }] }, queries: ["a", "b", "c"].map((id) => ({ id, kind: "app-series", name: `m${i}${id}`, fn: "rate" })) }),
  );
  const full = [...three, one("p85", { x: 0, y: 100, w: 6, h: 2 }, "refused")];
  // Version 2 wants the same 256, and two more: an answer and a refusal.
  const more = [...full, one("more", { x: 6, y: 102, w: 6, h: 2 }, "more"), one("err", { x: 12, y: 102, w: 6, h: 2 }, "err")];
  const { api } = landing([dashboard("standin", "Full", full), dashboard("standin", "Full", more)], (url) => {
    if (url.pathname !== "/v1/app/series") return undefined;
    const name = url.searchParams.get("name");
    if (name === "refused") return new Status(500, "the store refused this question", { pad: "x".repeat(8 * 1024 * 1024) });
    if (name === "err") return new Status(500, "the store refused this one too");
    return series(url, () => 1);
  });
  await serve(context, api);
  await open(page, heldAt(1));
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(86, { timeout: 15_000 });
  await expect.poll(() => work(page).then((w) => w.slice(0, 3))).toEqual([0, 0, 256]);
  await expect(figure(page, "p85/figure")).toHaveText("the store refused this question");
  // A refusal is kept as its words, not as the text it came in.
  expect((await work(page))[3]).toBeLessThan(8 * 1024 * 1024);
  await enter(page, heldAt(2));
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(88, { timeout: 15_000 });
  const noRoom = "The board keeps at most 256 answers, 64 MiB in all, and those it shows leave no room for this one: it is not shown.";
  for (const id of ["more", "err"]) await expect(figure(page, `${id}/figure`)).toHaveText(noRoom);
  await expect.poll(() => work(page).then((w) => w.slice(0, 3))).toEqual([0, 0, 256]);
  expect((await work(page))[3]).toBeLessThan(8 * 1024 * 1024);
  expect(await violations(page)).toEqual([]);
});

test("a refusal a shown snapshot holds is counted until the last snapshot showing it lets go", async ({ page, context }) => {
  test.setTimeout(60_000);
  const MiB = 1024 * 1024;
  const two = stat("two", { x: 0, y: 0, w: 6, h: 4 }, { options: { figure: { value: { query: "a" } }, also: [{ value: { query: "b" }, label: "b" }] }, queries: ["a", "b"].map((id) => ({ id, kind: "app-series", name: id, fn: "rate" })) });
  const gate = held();
  const later = F - HOUR;
  const { api } = landing(dashboard("standin", "Bounds", [two]), async (url) => {
    if (url.pathname !== "/v1/app/series") return undefined;
    const [name, first] = [url.searchParams.get("name"), BigInt(url.searchParams.get("from")!) === F];
    // The first range: a's refusal is 35 MiB of words, kept as its words.
    if (first) return name === "a" ? new Status(503, "x".repeat(35 * MiB)) : series(url, () => 1);
    // The second: a's answer is 30 MiB, and b's is held, so that the first snapshot is still shown.
    if (name === "a") return { ...series(url, () => 2), pad: "y".repeat(30 * MiB) };
    await gate.until;
    return series(url, () => 3);
  });
  await serve(context, api);
  await open(page, heldAt(1));
  await expect(panel(page, "two")).toHaveAttribute("data-drawn", "yes", { timeout: 20_000 });
  await expect(figure(page, "two/figure")).toContainText("The server is busy");
  await enter(page, heldAt(1, { from: later }));
  // a is answered and b flies: the refusal shown is still counted, and the 30 MiB has no room beside it.
  await expect.poll(() => work(page), { timeout: 20_000 }).toEqual([1, 0, expect.any(Number), expect.any(Number)]);
  const [, , , bytes] = await work(page);
  expect(bytes).toBeGreaterThanOrEqual(35 * MiB);
  expect(bytes).toBeLessThanOrEqual(64 * MiB);
  // The new snapshot shown, the refusal is let go, and with it its count.
  gate.letGo();
  await expect(panel(page, "two")).toHaveAttribute("data-drawn", "yes", { timeout: 20_000 });
  await expect.poll(() => work(page).then((w) => w[3])).toBeLessThan(MiB);
  await expect(figure(page, "two/figure")).toHaveText("The board keeps at most 256 answers, 64 MiB in all, and those it shows leave no room for this one: it is not shown.");
});

const ROUTE = { name: "route", query: { kind: "label-values", metric: "requests_total", label: "route" } };
/** The label values a list question gets: each value with its streams. */
const labelValues = (url: URL, values: string[], more: Record<string, unknown> = {}) => ({ k: BigInt(url.searchParams.get("k")!), from: BigInt(url.searchParams.get("from")!), to: BigInt(url.searchParams.get("to")!), metric: url.searchParams.get("metric"), label: url.searchParams.get("label"), values: values.map((value, i) => ({ value, streams: i + 1 })), truncated: false, project: { name: "standin", version: 2n }, ...more });
const NO_ROOM_KEPT = "The board keeps at most 256 answers, 64 MiB in all, and those it shows leave no room for this one: it is not shown.";

test("a variable's earlier list, still offered, is counted: a busy answer for the next range finds no room beside 255 shown", async ({ page, context }) => {
  // 85 panels of three questions: 255 answers shown, and the variable's list: 256 kept.
  const three = Array.from({ length: 85 }, (_, i) =>
    stat(`p${i}`, { x: (i % 4) * 6, y: Math.floor(i / 4) * 2, w: 6, h: 2 }, { options: { figure: { value: { query: "a" } }, also: [{ value: { query: "b" }, label: "b" }, { value: { query: "c" }, label: "c" }] }, queries: ["a", "b", "c"].map((id) => ({ id, kind: "app-series", name: `m${i}${id}`, fn: "rate" })) }),
  );
  const gate = held();
  const later = F - HOUR;
  const { api } = landing(dashboard("standin", "Full", three, { variables: [ROUTE] }), async (url) => {
    const first = BigInt(url.searchParams.get("from") ?? "0") === F;
    if (url.pathname === "/v1/app/metrics/values") return first ? labelValues(url, ["/a", "/b"]) : new Status(503, "too many questions at once: ask again");
    if (url.pathname !== "/v1/app/series") return undefined;
    // The next range's panel answers are held: the first range's snapshots stay shown.
    if (!first) await gate.until;
    return series(url, () => 1);
  });
  await serve(context, api);
  await open(page, heldAt(1));
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(85, { timeout: 15_000 });
  await expect.poll(() => work(page).then((w) => w.slice(0, 3))).toEqual([0, 0, 256]);
  await enter(page, heldAt(1, { from: later }));
  await page.getByTestId("variable-route").click();
  const values = page.getByRole("group", { name: "Values of route" });
  // The earlier list is still offered, and counted: the busy answer is not kept beside it.
  await expect(values).toContainText(NO_ROOM_KEPT);
  await expect(values.getByRole("button", { name: "/a", exact: true })).toBeVisible();
  await expect.poll(() => work(page).then((w) => w[2])).toBe(256);
  gate.letGo();
});

test("a variable's list of another upstream choice is let go: chosen again, it is read again, not offered from memory", async ({ page, context }) => {
  // 84 panels of three questions and two of one: 254 answers shown, and route's and stage's lists: 256 kept.
  const three = Array.from({ length: 84 }, (_, i) =>
    stat(`p${i}`, { x: (i % 4) * 6, y: Math.floor(i / 4) * 2, w: 6, h: 2 }, { options: { figure: { value: { query: "a" } }, also: [{ value: { query: "b" }, label: "b" }, { value: { query: "c" }, label: "c" }] }, queries: ["a", "b", "c"].map((id) => ({ id, kind: "app-series", name: `m${i}${id}`, fn: "rate" })) }),
  );
  const panels = [...three, one("q0", { x: 0, y: 100, w: 6, h: 2 }, "q0"), one("q1", { x: 6, y: 100, w: 6, h: 2 }, "q1")];
  const STAGE = { name: "stage", query: { kind: "log-values", field: "attr.stage", where: ["attr.route=$route"] } };
  const gate = held();
  let asksOfA = 0;
  const { api } = landing(dashboard("standin", "Full", panels, { variables: [ROUTE, STAGE] }), async (url) => {
    if (url.pathname === "/v1/app/metrics/values") return labelValues(url, ["/a", "/b"]);
    if (url.pathname === "/v1/app/logs/values") {
      const route = url.searchParams.getAll("where").find((w) => w.startsWith("attr.route="))!.slice("attr.route=".length);
      // /b's list is busy; /a's, asked again, is held.
      if (route === "/b") return new Status(503, "too many questions at once: ask again");
      if (++asksOfA > 1) await gate.until;
      return { k: 7n, from: F, to: V, available_from: 0, field: "attr.stage", values: [{ value: `${route}-landing`, count: 3 }], truncated: false, ties: [], project: { name: "standin", version: 2n } };
    }
    if (url.pathname !== "/v1/app/series") return undefined;
    return series(url, () => 1);
  });
  await serve(context, api);
  await open(page, `${heldAt(1)}&var.route=%2Fa`);
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(86, { timeout: 15_000 });
  await expect.poll(() => work(page).then((w) => w.slice(0, 3))).toEqual([0, 0, 256]);
  const menu = async (name: string) => {
    await page.getByTestId(`variable-${name}`).click();
    return page.getByRole("group", { name: `Values of ${name}` });
  };
  let stage = await menu("stage");
  await expect(stage.getByRole("button", { name: "/a-landing", exact: true })).toBeVisible();
  await page.keyboard.press("Escape");
  // Another route: stage's list of /a is no longer offered, and /b's is busy.
  await (await menu("route")).getByRole("button", { name: "/b", exact: true }).click();
  stage = await menu("stage");
  await expect(stage).toContainText("The server is busy");
  await expect(stage.getByRole("button", { name: "/a-landing", exact: true })).toHaveCount(0);
  await page.keyboard.press("Escape");
  await expect.poll(() => work(page).then((w) => w[2])).toBeLessThanOrEqual(256);
  // /a again: its list was let go, so it is read again, and nothing is offered until it is.
  await (await menu("route")).getByRole("button", { name: "/a", exact: true }).click();
  await expect.poll(() => asksOfA).toBe(2);
  stage = await menu("stage");
  await expect(stage).toContainText("Reading its values.");
  await expect(stage.getByRole("button", { name: "/a-landing", exact: true })).toHaveCount(0);
  gate.letGo();
  await expect(stage.getByRole("button", { name: "/a-landing", exact: true })).toBeVisible();
});

test("a variable's earlier list, still offered, is counted by its bytes until a new list is read", async ({ page, context }) => {
  test.setTimeout(60_000);
  const MiB = 1024 * 1024;
  const gate = held();
  const later = F - HOUR;
  const { api } = landing(dashboard("standin", "Bytes", [one("rate", { x: 0, y: 0, w: 6, h: 4 }, "requests_total")], { variables: [ROUTE] }), async (url) => {
    const first = BigInt(url.searchParams.get("from") ?? "0") === F;
    // The first list is 40 MiB; the next is held.
    if (url.pathname === "/v1/app/metrics/values") {
      if (first) return labelValues(url, ["/a", "/b"], { pad: "x".repeat(40 * MiB) });
      await gate.until;
      return labelValues(url, ["/c"]);
    }
    if (url.pathname !== "/v1/app/series") return undefined;
    // The next range's answer is 30 MiB: beside the list still offered, it has no room.
    return first ? series(url, () => 1) : { ...series(url, () => 2), pad: "y".repeat(30 * MiB) };
  });
  await serve(context, api);
  await open(page, heldAt(1));
  await expect(panel(page, "rate")).toHaveAttribute("data-drawn", "yes", { timeout: 20_000 });
  await enter(page, heldAt(1, { from: later }));
  await expect(figure(page, "rate/figure")).toHaveText(NO_ROOM_KEPT, { timeout: 20_000 });
  const [, , , bytes] = await work(page);
  expect(bytes).toBeGreaterThanOrEqual(40 * MiB);
  expect(bytes).toBeLessThanOrEqual(64 * MiB);
  await page.getByTestId("variable-route").click();
  await expect(page.getByRole("group", { name: "Values of route" }).getByRole("button", { name: "/a", exact: true })).toBeVisible();
  // The new list read, the earlier one is let go: the next range's 30 MiB answer has room in its place.
  gate.letGo();
  await expect(page.getByRole("group", { name: "Values of route" }).getByRole("button", { name: "/c", exact: true })).toBeVisible({ timeout: 20_000 });
  await page.keyboard.press("Escape");
  await enter(page, heldAt(1, { from: later - HOUR }));
  await expect(figure(page, "rate/figure")).toHaveText("2", { timeout: 20_000 });
  await expect.poll(() => work(page).then((w) => w[3]), { timeout: 20_000 }).toBeLessThanOrEqual(64 * MiB);
});

test("a data route that does not take the token stops the board", async ({ page, context }) => {
  const panels = Array.from({ length: 10 }, (_, i) => one(`p${i}`, { x: (i % 4) * 6, y: Math.floor(i / 4) * 4, w: 6, h: 4 }, `m${i}`));
  let revoked = false;
  const { world, api } = landing(dashboard("standin", "Revoked", panels), async (url) => {
    if (url.pathname !== "/v1/app/series") return undefined;
    // The token is revoked after the check: the third question is refused, and every one after it.
    if (url.searchParams.get("name") === "m2") revoked = true;
    if (revoked) return new Status(401, "the API answers only with its token, in a header `Authorization: Bearer TOKEN`");
    await new Promise((r) => setTimeout(r, url.searchParams.get("name") === "m0" ? 10 : 400));
    return series(url, () => 1);
  });
  await serve(context, api);
  await open(page, heldAt(1));
  await expect(page.getByRole("alert")).toHaveText("The server did not take this page's token. Run infr-server ui-link again and open the new address.");
  await expect(page.locator("[data-panel]")).toHaveCount(0);
  await page.waitForTimeout(800);
  // Nothing more is asked once one is refused (up to BOUNDS.inFlight = 12 may start in the first burst).
  expect(world.asked.filter(data).length).toBeLessThanOrEqual(12);
  await expect(page.locator("[data-panel]")).toHaveCount(0);
  await expect(page.getByRole("alert")).toHaveText("The server did not take this page's token. Run infr-server ui-link again and open the new address.");
  expect(await violations(page)).toEqual([]);
});

test("a busy refusal is asked again when it is wanted again", async ({ page, context }) => {
  let busy = true;
  const { world, api } = landing(dashboard("standin", "Busy", [one("rate", { x: 0, y: 0, w: 6, h: 4 }, "requests_total")]), (url) => {
    if (url.searchParams.get("name") !== "requests_total") return undefined;
    if (busy && BigInt(url.searchParams.get("from")!) === F) return new Status(503, "too many questions at once: ask again");
    return series(url, () => 2);
  });
  await serve(context, api);
  await open(page, heldAt(1));
  await expect(figure(page, "rate/figure")).toHaveText("The server is busy: too many questions at once: ask again");
  // Another range, then the server recovers, and Back to the first.
  await page.keyboard.press("z");
  await expect(figure(page, "rate/figure")).toHaveText("2");
  busy = false;
  await page.goBack();
  await expect.poll(() => new URL(page.url()).searchParams.get("from")).toBe(String(F));
  await expect(figure(page, "rate/figure")).toHaveText("2");
  expect(world.of("/v1/app/series").filter((a) => BigInt(a.url.searchParams.get("from")!) === F)).toHaveLength(2);
  expect(await violations(page)).toEqual([]);
});

test("a pinned read of another version than it asked for is refused, not opened", async ({ page, context }) => {
  const doc = dashboard("standin", "Pinned", [one("rate", { x: 0, y: 0, w: 6, h: 4 }, "requests_total")]);
  let answer: "project" | "name" | "dashboard" | "check" = "project";
  const { world, api } = landing([doc, doc, doc, doc], (url) => {
    const q = url.searchParams;
    if (answer === "project" && url.pathname === "/v1/projects/standin") return new Reply(200, { ETag: '"9"' }, world.projects.get("standin")![1].text);
    if (answer === "name" && url.pathname === "/v1/projects/standin") return new Reply(200, { ETag: '"2"' }, world.projects.get("standin")![1].text.replace('"name": "standin"', '"name": "other"'));
    if (answer === "dashboard" && url.pathname === "/v1/projects/standin/dashboards/overview") return new Reply(200, { ETag: '"4"' }, doc);
    if (answer === "check" && url.pathname === "/v1/check/dashboard") return { ok: true, schema: "infrensic.dashboard/1", project_version: 1 };
    if (q.get("name") === "requests_total") return series(url, () => 2);
    return undefined;
  });
  await serve(context, api);
  await open(page, heldAt(3));
  await expect(page.getByRole("alert")).toHaveText("The server answered version 9 of the project standin, not the version 2 asked for, so the board is not opened.");
  answer = "name";
  await page.goto("about:blank");
  await open(page, heldAt(3));
  await expect(page.getByRole("alert")).toHaveText("The server answered the project other, not standin, so the board is not opened.");
  answer = "dashboard";
  await page.goto("about:blank");
  await open(page, heldAt(3));
  await expect(page.getByRole("alert")).toHaveText("The server answered version 4 of the dashboard overview, not the version 3 asked for, so the board is not opened.");
  answer = "check";
  await page.goto("about:blank");
  await open(page, heldAt(3));
  await expect(page.getByRole("alert")).toHaveText("The server checked the dashboard against version 1 of the project, not version 2, so the board is not opened.");
  await expect(page.locator(".board")).toHaveAttribute("aria-busy", "false");
  expect(world.asked.filter(data)).toEqual([]);
  await expect(page.locator("[data-panel]")).toHaveCount(0);
  expect(await violations(page)).toEqual([]);
});

test("each held entry resolves its own K against the log's end, once", async ({ page, context }) => {
  const { world, api } = landing(dashboard("standin", "A", [one("rate", { x: 0, y: 0, w: 6, h: 4 }, "requests_total")]), (url) => (url.searchParams.get("name") === "requests_total" ? series(url, () => 2) : undefined), { "flow-check": [dashboard("standin", "B")] });
  world.end = 10n;
  await serve(context, api);
  await open(page, heldAt(1, { k: 10 }));
  await expect(panel(page, "rate")).toHaveAttribute("data-drawn", "yes");
  await expect(bar(page).getByTestId("shown-k")).toHaveText("K 10");
  expect(world.of("/v1/now")).toHaveLength(1);
  // The log moves on to 15; another entry of the same project, held at K 12.
  world.end = 15n;
  await enter(page, held_("flow-check", 1, { k: 12 }));
  await expect(bar(page).getByTestId("dashboard")).toHaveText("B");
  await expect(bar(page).getByTestId("shown-k")).toHaveText("K 12");
  expect(new URL(page.url()).searchParams.get("k")).toBe("12");
  await expect(page.getByText("This link asked")).toHaveCount(0);
  expect(world.of("/v1/now")).toHaveLength(2);
  // V moves within the entry: its end is not asked again.
  await page.keyboard.press("[");
  await expect(bar(page).getByTestId("shown-v")).toHaveText("V 14:01:56");
  expect(world.of("/v1/now")).toHaveLength(2);
  // Back to A's entry, then one of A's board at K 14, past the end A knew: asked again, and K 14 is shown.
  await page.goBack();
  await expect(bar(page).getByTestId("dashboard")).toHaveText("A");
  await expect(bar(page).getByTestId("shown-k")).toHaveText("K 10");
  await enter(page, heldAt(1, { k: 14 }));
  await expect(bar(page).getByTestId("shown-k")).toHaveText("K 14");
  expect(new URL(page.url()).searchParams.get("k")).toBe("14");
  await expect(page.getByText("This link asked")).toHaveCount(0);
  // A link past the end: said for its own entry, and not for the next.
  await enter(page, heldAt(1, { k: 99 }));
  await expect(bar(page).getByTestId("shown-k")).toHaveText("K 15");
  await expect(page.getByRole("status").filter({ hasText: "This link asked" })).toHaveText("This link asked for K 99. The server's log ends at K 15, which is what is shown.");
  await enter(page, heldAt(1, { k: 3 }));
  await expect(bar(page).getByTestId("shown-k")).toHaveText("K 3");
  await expect(page.getByText("This link asked")).toHaveCount(0);
  expect(await violations(page)).toEqual([]);
});
