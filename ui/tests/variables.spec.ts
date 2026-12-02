import { expect, test, type Page } from "@playwright/test";
import { boards, dashboard, held, stat } from "./boards";
import { HOUR, ORIGIN, SECOND, Status, open, serve, violations, type Answerer } from "./mock";

// Variables, and what the page will not draw: a variable can be any, keeps its value when its
// list changes, and is read in the order it is declared; a document or a panel the page cannot
// draw is said, and left alone.
test.use({ timezoneId: "UTC" });

const V = 1_800_000_000_000_000_000n + 21_731n * SECOND;
const F = V - HOUR;
const heldAt = (more = "") => `?view=board&project=standin&dash=overview&dv=1&pv=2&from=${F}&to=${V}&v=${V}&k=7${more}`;
const params = (page: Page) => new URL(page.url()).searchParams;
const panel = (page: Page, id: string) => page.locator(`[data-panel="${id}"]`);
const figure = (page: Page, at: string) => page.locator(`[data-figure="${at}"]`);
const variable = (page: Page, name: string) => page.getByTestId(`variable-${name}`);
/** A variable's menu, open. */
async function menu(page: Page, name: string) {
  await variable(page, name).click();
  return page.getByRole("group", { name: `Values of ${name}` });
}

const ROUTE = { name: "route", query: { kind: "label-values", metric: "requests_total", label: "route" } };
/** A stat whose one query has the conditions given. */
const reading = (id: string, x: number, where: string[], name = "requests_total") => stat(id, { x, y: 0, w: 6, h: 4 }, { options: { figure: { value: { query: "q" } } }, queries: [{ id: "q", kind: "app-series", name, fn: "rate", where }] });
/** The label values a list question gets: each value with its streams. */
const labelValues = (url: URL, values: string[], truncated = false) => ({ k: BigInt(url.searchParams.get("k")!), from: BigInt(url.searchParams.get("from")!), to: BigInt(url.searchParams.get("to")!), metric: url.searchParams.get("metric"), label: url.searchParams.get("label"), values: values.map((value, i) => ({ value, streams: i + 1 })), truncated, project: { name: "standin", version: 2n } });
const landing = (text: string, also?: Answerer) => boards({ dashboards: { standin: { overview: [text] } } }, also);
const series = (w: ReturnType<typeof boards>["world"]) => w.of("/v1/app/series");

test("any leaves the condition out, and a choice puts it in", async ({ page, context }) => {
  const doc = dashboard("standin", "Any", [reading("rate", 0, ["label.route!=/healthz", "label.route=$route"]), reading("other", 6, [], "other_total")], { variables: [{ ...ROUTE, any: true }] });
  const { world, api } = landing(doc, (url) => (url.pathname === "/v1/app/metrics/values" ? labelValues(url, ["/a b", "/b"]) : undefined));
  await serve(context, api);
  await open(page, heldAt());
  await expect(panel(page, "rate")).toHaveAttribute("data-drawn", "yes");
  // Bare: any, and the condition that names it is left out.
  await expect(variable(page, "route")).toContainText("any");
  expect(series(world).filter((a) => a.url.searchParams.get("name") === "requests_total").map((a) => a.url.searchParams.getAll("where"))).toEqual([["label.route!=/healthz"]]);
  expect(series(world)[0].url.search).toContain("where=label.route%21%3D%2Fhealthz&from=");
  const bare = await panel(page, "rate").getAttribute("data-snapshot");
  // One value: the condition is put in, and the address holds it.
  let values = await menu(page, "route");
  await expect(values).toContainText("1 panel reads it.");
  await values.getByRole("button", { name: "/a b", exact: true }).click();
  await expect(variable(page, "route")).toContainText("/a b");
  expect(params(page).get("var.route")).toBe("/a b");
  expect(page.url()).toContain("var.route=%2Fa+b");
  await expect(panel(page, "rate")).toHaveAttribute("data-drawn", "yes");
  expect(series(world).at(-1)!.url.search).toContain("where=label.route%21%3D%2Fhealthz&where=label.route%3D%2Fa+b&from=");
  // Any again: the bare question, and no word of it in the address, as any is this variable's own.
  values = await menu(page, "route");
  await values.getByRole("button", { name: "any", exact: true }).click();
  await expect(variable(page, "route")).toContainText("any");
  expect([params(page).get("var.route"), params(page).getAll("any")]).toEqual([null, []]);
  await expect(panel(page, "rate")).toHaveAttribute("data-drawn", "yes");
  await expect(panel(page, "rate")).toHaveAttribute("data-snapshot", bare!);
  // The panel that does not read it asked once.
  expect(series(world).filter((a) => a.url.searchParams.get("name") === "other_total")).toHaveLength(1);
  expect(await violations(page)).toEqual([]);
});

test("any against a default is written in the address", async ({ page, context }) => {
  const doc = dashboard("standin", "Default", [reading("rate", 0, ["label.route=$route"])], { variables: [{ ...ROUTE, any: true, default: "/b" }] });
  const { world, api } = landing(doc, (url) => (url.pathname === "/v1/app/metrics/values" ? labelValues(url, ["/a", "/b"]) : undefined));
  await serve(context, api);
  await open(page, heldAt());
  await expect(variable(page, "route")).toContainText("/b");
  await expect(panel(page, "rate")).toHaveAttribute("data-drawn", "yes");
  expect(series(world).map((a) => a.url.searchParams.getAll("where"))).toEqual([["label.route=/b"]]);
  const values = await menu(page, "route");
  await values.getByRole("button", { name: "any", exact: true }).click();
  await expect.poll(() => params(page).getAll("any")).toEqual(["route"]);
  expect(params(page).get("var.route")).toBeNull();
  await expect(panel(page, "rate")).toHaveAttribute("data-drawn", "yes");
  expect(series(world).at(-1)!.url.searchParams.getAll("where")).toEqual([]);
});

test("a variable with no value waits for one", async ({ page, context }) => {
  const doc = dashboard("standin", "Waits", [reading("rate", 0, ["label.route=$route"]), reading("other", 6, [], "other_total")], { variables: [ROUTE] });
  const { world, api } = landing(doc, (url) => (url.pathname === "/v1/app/metrics/values" ? labelValues(url, ["/a", "/b"]) : undefined));
  await serve(context, api);
  await open(page, heldAt());
  await expect(panel(page, "other")).toHaveAttribute("data-drawn", "yes");
  await expect(figure(page, "rate/figure")).toHaveText("Choose a value for route above: this panel reads $route.");
  await expect(variable(page, "route")).toContainText("choose a value");
  expect(series(world).map((a) => a.url.searchParams.get("name"))).toEqual(["other_total"]);
  // Chosen, it is asked.
  const values = await menu(page, "route");
  await values.getByRole("button", { name: "/a", exact: true }).click();
  await expect(figure(page, "rate/figure")).toHaveText("2");
  expect(series(world).at(-1)!.url.searchParams.getAll("where")).toEqual(["label.route=/a"]);
  expect(await violations(page)).toEqual([]);
});

for (const second of ["gone", "truncated", "failed"] as const) {
  test(`a value the range no longer lists is kept, and said as far as is known: ${second}`, async ({ page, context }) => {
    const doc = dashboard("standin", "Kept", [reading("rate", 0, ["label.route=$route"])], { variables: [ROUTE] });
    const { world, api } = landing(doc, (url) => {
      if (url.pathname !== "/v1/app/metrics/values") return undefined;
      if (url.searchParams.get("k") === "4242") return labelValues(url, ["/a", "/b"]);
      if (second === "gone") return labelValues(url, ["/b"]);
      if (second === "truncated") return labelValues(url, Array.from({ length: 100 }, (_, i) => `/r${String(i).padStart(3, "0")}`), true);
      return new Status(503, "too many questions at once: ask again");
    });
    await serve(context, api);
    await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
    await page.clock.pauseAt(new Date("2027-01-15T09:00:01Z"));
    await open(page, "?view=board&project=standin&var.route=%2Fa");
    await expect(panel(page, "rate")).toHaveAttribute("data-drawn", "yes");
    let values = await menu(page, "route");
    await expect(values.getByRole("button", { name: "/a", exact: true })).toHaveAttribute("aria-pressed", "true");
    await expect(values.getByRole("button")).toHaveText(["/a1 stream", "/b2 streams"]);
    await page.keyboard.press("Escape");
    // The next refresh's list.
    world.end = 4250n;
    await page.clock.runFor(30_000);
    await expect(page.getByTestId("shown-k")).toHaveText("K 4,250");
    await expect.poll(() => world.of("/v1/app/metrics/values").length).toBe(2);
    values = await menu(page, "route");
    if (second === "gone") await expect(values).toContainText("/a: not seen in this range");
    if (second === "truncated") await expect(values).toContainText("/a: not among the first 100 values of this range");
    if (second === "failed") {
      // The first list is kept, and the value, and why the list is not new.
      await expect(values.getByRole("button")).toHaveText(["/a1 stream", "/b2 streams"]);
      await expect(values).toContainText("The server is busy: too many questions at once: ask again");
      // And the frame it was read at.
      await expect(values).toContainText(/Listed at V \d\d:\d\d:\d\d, K 4,242: an earlier list, kept until this one is read\./);
    }
    await expect(variable(page, "route")).toContainText("/a");
    // The panels still ask with it.
    await expect(panel(page, "rate")).toHaveAttribute("data-drawn", "yes");
    expect(series(world).at(-1)!.url.searchParams.getAll("where")).toEqual(["label.route=/a"]);
    expect(series(world).at(-1)!.url.searchParams.get("k")).toBe("4250");
    expect(params(page).get("var.route")).toBe("/a");
  });
}

test("variables are read in the order they are declared", async ({ page, context }) => {
  const stage = { name: "stage", query: { kind: "log-values", field: "attr.stage", where: ["attr.route=$route"] } };
  const doc = dashboard("standin", "Order", [reading("rate", 0, ["label.route=$route", "label.stage=$stage"])], { variables: [ROUTE, stage] });
  const routes = held();
  let holdRoutes = false;
  const { world, api } = landing(doc, async (url) => {
    if (url.pathname === "/v1/app/metrics/values") {
      if (holdRoutes) await routes.until;
      return labelValues(url, ["/a", "/b"]);
    }
    if (url.pathname === "/v1/app/logs/values") {
      const route = url.searchParams.getAll("where").find((w) => w.startsWith("attr.route="))!.slice("attr.route=".length);
      return { k: 7n, from: F, to: V, available_from: 0, field: "attr.stage", values: [{ value: `${route}-landing`, count: 3 }], truncated: false, ties: [], project: { name: "standin", version: 2n } };
    }
    return undefined;
  });
  await serve(context, api);
  // With no route chosen, stage's values are not asked: they depend on it.
  await open(page, heldAt());
  await expect(variable(page, "route")).toContainText("choose a value");
  await expect(variable(page, "stage")).toContainText("choose a value");
  let values = await menu(page, "stage");
  await expect(values).toContainText("Choose a value for route first: these values depend on it.");
  await page.keyboard.press("Escape");
  expect(world.of("/v1/app/logs/values")).toEqual([]);
  values = await menu(page, "route");
  await values.getByRole("button", { name: "/b", exact: true }).click();
  await expect.poll(() => world.of("/v1/app/logs/values").map((a) => a.url.searchParams.getAll("where"))).toEqual([["attr.route=/b"]]);
  values = await menu(page, "stage");
  await expect(values.getByRole("button", { name: "/b-landing", exact: true })).toBeVisible();
  await page.keyboard.press("Escape");

  // A link with route chosen: route's list is asked first, as declared; stage's is asked with its value, and lands first.
  world.asked.length = 0;
  holdRoutes = true;
  await open(page, heldAt("&var.route=%2Fa"));
  await expect.poll(() => world.of(/^\/v1\/app\/(metrics|logs)\/values/).map((a) => a.url.pathname)).toEqual(["/v1/app/metrics/values", "/v1/app/logs/values"]);
  values = await menu(page, "stage");
  await expect(values.getByRole("button", { name: "/a-landing", exact: true })).toBeVisible();
  await page.keyboard.press("Escape");
  routes.letGo();
  values = await menu(page, "route");
  await expect(values.getByRole("button", { name: "/a", exact: true })).toHaveAttribute("aria-pressed", "true");
  expect(world.of("/v1/app/logs/values")[0].url.searchParams.getAll("where")).toEqual(["attr.route=/a"]);
});

test("a value too long to ask is not asked", async ({ page, context }) => {
  const doc = dashboard("standin", "Long", [reading("rate", 0, ["label.route=$route"])], { variables: [ROUTE] });
  const { world, api } = landing(doc, (url) => (url.pathname === "/v1/app/metrics/values" ? labelValues(url, ["/a"]) : undefined));
  await serve(context, api);
  // 2,049 é: 4,098 bytes of UTF-8.
  await open(page, heldAt(`&var.route=${encodeURIComponent("é".repeat(2049))}`));
  await expect(figure(page, "rate/figure")).toHaveText("with its variables put in, this is longer than 4 KiB");
  expect(series(world)).toEqual([]);
  expect(await violations(page)).toEqual([]);
});

test("a type this page does not draw is kept, and never touched", async ({ page, context }) => {
  const doc = dashboard("standin", "Undrawn", [
    reading("rate", 0, []),
    { id: "rows", type: "pivot", title: "Rows", grid: { x: 6, y: 0, w: 6, h: 4 }, options: { query: "q" }, queries: [{ id: "q", kind: "app-logs" }] },
    { id: "custom", type: "sankey", title: "Custom", grid: { x: 12, y: 0, w: 6, h: 4 }, options: { html: '<p id="planted">x</p><script>window.planted = 1</script>' } },
  ]);
  const { world, api } = landing(doc);
  await serve(context, api);
  await open(page, heldAt());
  await expect(panel(page, "rate")).toHaveAttribute("data-drawn", "yes");
  await expect(panel(page, "rows")).toContainText("This page does not draw pivot panels yet. The panel is kept in the document as it is.");
  await expect(panel(page, "custom")).toContainText("This page does not draw sankey panels yet. The panel is kept in the document as it is.");
  // Its place on the grid is kept.
  const box = (await panel(page, "rows").boundingBox())!;
  expect(box.height).toBeCloseTo(4 * 30 + 3 * 12, 0);
  expect(world.of("/v1/app/logs")).toEqual([]);
  await expect(page.locator("#planted")).toHaveCount(0);
  await expect(page.locator("iframe")).toHaveCount(0);
  expect(await page.evaluate(() => (window as unknown as { planted?: unknown }).planted)).toBeUndefined();
  expect(await violations(page)).toEqual([]);
});

test("a document of another schema, or none, says so and nothing more", async ({ page, context }) => {
  const errors: string[] = [];
  page.on("console", (m) => {
    if (m.type() === "error") errors.push(m.text());
  });
  page.on("pageerror", (e) => errors.push(e.message));
  for (const [text, words] of [
    ['{ "schema": "infrensic.dashboard/2", "heading": "x", "tiles": [] }', "This page reads infrensic.dashboard/1; this dashboard is infrensic.dashboard/2."],
    ["null", "This is not a dashboard document."],
    ["[]", "This is not a dashboard document."],
  ]) {
    if (page.url() !== "about:blank") expect(await violations(page)).toEqual([]);
    const { world, api } = landing(text);
    await context.unrouteAll();
    await serve(context, api);
    // The same address with only its fragment changed would not load the page again.
    await page.goto("about:blank");
    await open(page, heldAt());
    await expect(page.locator(".board")).toContainText(words);
    await expect(page.locator(".board")).toHaveAttribute("aria-busy", "false");
    await page.waitForTimeout(100);
    expect(world.asked.filter((a) => /^\/v1\/(app\/|metrics|graph|check)/.test(a.url.pathname)), text).toEqual([]);
    await expect(page.locator("[data-panel]")).toHaveCount(0);
  }
  expect(errors).toEqual([]);
  expect(await violations(page)).toEqual([]);
});

test("a panel that cannot be drawn fails alone", async ({ page, context }) => {
  // The harness page is the page itself, with one more type listed: one whose drawing throws.
  const doc = dashboard("standin", "Fails", [
    reading("rate", 0, []),
    { id: "bare", type: "stat", title: "Bare", grid: { x: 6, y: 0, w: 6, h: 4 }, options: {}, queries: [{ id: "q", kind: "app-series", name: "bare_total", fn: "rate" }] },
    { id: "throws", type: "throws", title: "Throws", grid: { x: 12, y: 0, w: 6, h: 4 }, options: {}, queries: [{ id: "q", kind: "app-series", name: "throws_total", fn: "rate" }] },
  ]);
  const { world, api } = landing(doc);
  // The check fails: the board is drawn as stored, and the bare stat's options reach its type's guard.
  world.check = () => new Status(500, "the check could not be made");
  await serve(context, api);
  await page.goto(`${ORIGIN}/harness/board${heldAt()}#token=test-token`);
  await expect(page.getByText("Drawn as stored: the document could not be checked")).toBeVisible();
  await expect(panel(page, "bare")).toContainText("This panel's options cannot be drawn: a stat needs a figure, and its options have none");
  await expect(panel(page, "throws")).toContainText("This panel could not be drawn: this type was made to fail");
  await expect(panel(page, "rate")).toHaveAttribute("data-drawn", "yes");
  await expect(figure(page, "rate/figure")).toHaveText("2");
  // A panel whose options cannot be drawn is not asked.
  expect(series(world).map((a) => a.url.searchParams.get("name")).sort()).toEqual(["requests_total", "throws_total"]);
  expect(await violations(page)).toEqual([]);
});
