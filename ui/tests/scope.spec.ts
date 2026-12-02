import { expect, test, type Page } from "@playwright/test";
import { boards, dashboard, held } from "./boards";
import { END, HOUR, MINUTE, ORIGIN, graph, open, serve, violations } from "./mock";

// Explore's scope: a project, everything, or what no project claims, kept in the
// address and asked by every question of the page's frame; an answer of another scope or project
// version is never drawn under this one's name; a board's link into Explore carries its project,
// its held time and its project version, and Back returns to the board.
//
// The clock, map, agents and host metrics all use the same frame scope.
test.use({ timezoneId: "UTC" });

const F = END - HOUR;
const V = END - MINUTE;
const HELD = `from=${F}&to=${END}&v=${V}&k=4000`;
const search = (page: Page) => new URL(page.url()).search;
/** The questions the page itself asks of its frame: its clock, the map, the agents and the band's hosts. */
const FRAME = ["/v1/now", "/v1/graph", "/v1/producers", "/v1/metrics/host"];
const services = (page: Page) => page.getByRole("region", { name: "Services at V" });

test("a held K beyond publication resolves once before dependent reads, captions and links", async ({ page, context }) => {
  const clock = held();
  let published = 20;
  const { world: w, api } = boards({}, async (url) => {
    if (url.pathname !== "/v1/now") return undefined;
    const k = published;
    await clock.until;
    return { k, v: END, basis: "hosts", hosts_last_scan_ns: END, settle_ns: 0 };
  });
  await serve(context, api);
  await open(page, `?view=services&from=${F}&to=${END}&v=${V}&k=100`);
  await expect.poll(() => w.of("/v1/now").length).toBe(1);
  expect(w.of("/v1/graph")).toHaveLength(0);
  await expect(page.locator("main.view")).toHaveAttribute("aria-busy", "true");
  clock.letGo();
  await expect(page.getByTestId("shown-k")).toHaveText("K 20");
  published = 35;
  await page.getByTestId("compare").click();
  await expect(page.getByTestId("changed-times")).toContainText("as known by K 20");
  await expect(page.getByTestId("changed")).toBeVisible();
  expect(w.asked.filter((a) => a.url.searchParams.has("k")).map((a) => a.url.searchParams.get("k"))).toEqual(expect.arrayContaining(["20"]));
  expect(w.asked.filter((a) => a.url.searchParams.has("k") && a.url.searchParams.get("k") !== "20")).toHaveLength(0);
  expect(new URL(page.url()).searchParams.get("k")).toBe("20");
  await expect(page.getByRole("link", { name: "Ports", exact: true })).toHaveAttribute("href", /[?&]k=20(?:&|$)/);
});

test.describe("the scope in the address", () => {
  for (const address of [
    "?view=services&project=orchard&range=1h",
    `?view=logs&project=standin&pv=1&${HELD}&part=backend`,
    `?view=map&unclaimed=yes&${HELD}`,
    "?view=traces&unclaimed=yes&range=6h",
    `?view=hosts&${HELD}`,
  ]) {
    test(`${address} is read back and written again unchanged`, async ({ page, context }) => {
      const { api } = boards();
      await serve(context, api);
      await open(page, address);
      await expect(page.getByTestId("scope-words")).toBeVisible();
      await expect(page.locator("main.view")).toBeVisible();
      await page.waitForTimeout(200);
      expect(search(page)).toBe(address);
    });
  }

  test("a held page of a project that names no version writes the one it shows; a following one writes none", async ({ page, context }) => {
    const { world, api } = boards();
    await serve(context, api);
    await open(page, `?view=services&project=standin&${HELD}`);
    await expect.poll(() => search(page)).toBe(`?view=services&project=standin&pv=2&${HELD}`);
    await expect(page.getByTestId("scope-words")).toHaveText("standin, version 2");
    // Following again drops the version: a following page shows the current one.
    await page.getByRole("button", { name: "Follow" }).click();
    await expect.poll(() => search(page)).toBe("?view=services&project=standin&range=1h");
    expect(world.of("/v1/now").at(-1)!.url.search).toBe("?project=standin");
  });

  test("a part is of a project, and of Logs and Traces alone", async ({ page, context }) => {
    const { api } = boards();
    await serve(context, api);
    await open(page, "?view=services&project=orchard&part=backend&range=1h");
    await expect(services(page)).toBeVisible();
    expect(search(page)).toBe("?view=services&project=orchard&range=1h");
    await open(page, "?view=logs&unclaimed=yes&part=backend&range=1h");
    await expect(page.getByRole("main", { name: "Logs" })).toBeVisible();
    expect(search(page)).toBe("?view=logs&unclaimed=yes&range=1h");
    // A project and Everything else at once: the project is shown.
    await open(page, "?view=logs&project=orchard&unclaimed=yes&range=1h");
    await expect(page.getByTestId("scope-words")).toHaveText("orchard, version 1");
    expect(search(page)).toBe("?view=logs&project=orchard&range=1h");
  });
});

test("a held page with pv asks every question of its frame with that project_version", async ({ page, context }) => {
  const { world, api } = boards();
  await serve(context, api);
  await open(page, `?view=hosts&project=standin&pv=1&${HELD}`);
  await expect(page.getByTestId("scope-words")).toHaveText("standin, version 1");
  await expect.poll(() => world.of("/v1/metrics/host").length).toBeGreaterThan(0);
  const asked = world.asked.filter((a) => FRAME.includes(a.url.pathname));
  expect(new Set(asked.map((a) => a.url.pathname))).toEqual(new Set(FRAME));
  for (const a of asked) expect([a.url.pathname, a.url.searchParams.get("project"), a.url.searchParams.get("project_version")]).toEqual([a.url.pathname, "standin", "1"]);
  // At the held V and K.
  for (const a of asked.filter((a) => a.url.pathname === "/v1/graph" || a.url.pathname === "/v1/producers")) expect([a.url.searchParams.get("at"), a.url.searchParams.get("k")]).toEqual([String(V), "4000"]);
  expect(await violations(page)).toEqual([]);
});

test("Everything asks with no scope, and Everything else asks the map with unclaimed=yes and the hosts of everything", async ({ page, context }) => {
  const { world, api } = boards();
  await serve(context, api);
  await open(page, `?view=services&${HELD}`);
  await expect(services(page)).toBeVisible();
  for (const a of world.asked.filter((a) => FRAME.includes(a.url.pathname))) expect([a.url.pathname, a.url.searchParams.get("project"), a.url.searchParams.get("unclaimed")]).toEqual([a.url.pathname, null, null]);
  const before = world.asked.length;
  await open(page, `?view=services&unclaimed=yes&${HELD}`);
  await expect(page.getByTestId("scope-words")).toHaveText("Everything else: no project claims these");
  await expect.poll(() => world.asked.slice(before).filter((a) => a.url.pathname === "/v1/metrics/host").length).toBeGreaterThan(0);
  const asked = world.asked.slice(before);
  expect(asked.filter((a) => a.url.pathname === "/v1/graph").map((a) => a.url.searchParams.get("unclaimed"))).toEqual(["yes"]);
  for (const path of ["/v1/now", "/v1/producers", "/v1/metrics/host"]) for (const a of asked.filter((a) => a.url.pathname === path)) expect([path, a.url.searchParams.get("unclaimed"), a.url.searchParams.get("project")]).toEqual([path, null, null]);
});

test("an answer of another version is said and not drawn", async ({ page, context }) => {
  // The map answers standin at version 1 whatever version it is asked at.
  const { api } = boards({}, (url) => (url.pathname === "/v1/graph" && url.searchParams.get("project") === "standin" ? { ...graph(BigInt(url.searchParams.get("at")!), BigInt(url.searchParams.get("k")!)), project: { name: "standin", version: 1n }, parts: [] } : undefined));
  await serve(context, api);
  await open(page, `?view=services&project=standin&pv=2&${HELD}`);
  await expect(page.getByRole("alert")).toHaveText("This answer is of version 1, not the 2 shown: reading it again");
  await expect(services(page)).toHaveCount(0);
  // At version 1 it is that version's, and is drawn.
  await open(page, `?view=services&project=standin&pv=1&${HELD}`);
  await expect(services(page).locator("tbody tr")).toHaveCount(3);
  await expect(page.getByRole("alert")).toHaveCount(0);
});

test("a scope changed shows nothing of the one before while its own answers are read", async ({ page, context }) => {
  const gate = held();
  let holding = false;
  const { api } = boards({}, async (url) => {
    if (holding && url.pathname === "/v1/graph" && url.searchParams.get("project") === "standin") await gate.until;
    return undefined;
  });
  await serve(context, api);
  await open(page, `?view=services&project=orchard&${HELD}`);
  await expect(services(page).locator("tbody tr")).toHaveCount(3);
  holding = true;
  await page.getByTestId("scope").click();
  await page.getByRole("navigation", { name: "Scope" }).getByRole("link", { name: "standin" }).click();
  await expect(page.getByTestId("scope-words")).toHaveText("standin, version 2");
  // orchard's services, kept on screen while standin's are read, would be orchard's under standin's name.
  await expect(services(page)).toHaveCount(0);
  await page.waitForTimeout(300);
  await expect(services(page)).toHaveCount(0);
  gate.letGo();
  await expect(services(page).locator("tbody tr")).toHaveCount(3);
});

test("the menu lists the projects, Everything and Everything else, and choosing one keeps the view", async ({ page, context }) => {
  const { api } = boards();
  await serve(context, api);
  await page.setViewportSize({ width: 1280, height: 800 });
  await open(page, `?view=services&${HELD}`);
  await expect(services(page)).toBeVisible();
  await expect(page.getByTestId("scope")).toHaveText("Everything");
  await expect(page.getByTestId("scope-words")).toHaveText("Everything");
  await page.getByTestId("scope").click();
  const menu = page.getByRole("navigation", { name: "Scope" });
  await expect(menu.getByRole("link")).toHaveText(["orchard", "standin", "Everything", "Everything else"]);
  await expect(menu.getByRole("link", { name: "Everything", exact: true })).toHaveAttribute("aria-current", "page");
  await page.screenshot({ path: test.info().outputPath("scope-menu.png") });
  await menu.getByRole("link", { name: "orchard" }).click();
  await expect(page.getByTestId("scope-words")).toHaveText("orchard, version 1");
  expect(search(page)).toBe(`?view=services&project=orchard&pv=1&${HELD}`);
  await expect(page.getByRole("link", { name: "Dashboards of orchard" })).toBeVisible();
  // Another view keeps the scope.
  await page.getByRole("navigation", { name: "Views" }).getByRole("link", { name: "Logs", exact: true }).click();
  await expect(page.getByRole("main", { name: "Logs" })).toBeVisible();
  expect(search(page)).toBe(`?view=logs&project=orchard&pv=1&${HELD}`);
  await page.getByTestId("scope").click();
  await page.getByRole("navigation", { name: "Scope" }).getByRole("link", { name: "Everything else" }).click();
  await expect(page.getByTestId("scope-words")).toHaveText("Everything else: no project claims these");
  expect(search(page)).toBe(`?view=logs&unclaimed=yes&${HELD}`);
  // Another scope is a new entry: Back returns to orchard's Logs.
  await page.goBack();
  await expect(page.getByTestId("scope-words")).toHaveText("orchard, version 1");
  expect(search(page)).toBe(`?view=logs&project=orchard&pv=1&${HELD}`);
  expect(await violations(page)).toEqual([]);
});

test("a board's part link opens Logs with project, part, the held times and pv, and Back returns to the board", async ({ page, context }) => {
  const doc = dashboard("standin", "Links", [{ id: "links", type: "part-links", title: "Links", grid: { x: 0, y: 0, w: 6, h: 4 }, options: {} }]);
  const { api } = boards({ dashboards: { standin: { links: [doc] } } });
  await serve(context, api);
  const board = `?view=board&project=standin&dash=links&dv=1&pv=2&${HELD}`;
  // The board harness: the page, with a panel type that links a part as a board's drawer will.
  await page.goto(`${ORIGIN}/harness/board${board}#token=test-token`);
  const link = page.getByRole("link", { name: "Logs of backend" });
  await expect(link).toHaveAttribute("href", `?view=logs&project=standin&pv=2&${HELD}&part=backend`);
  await link.click();
  await expect(page.getByRole("main", { name: "Logs" })).toBeVisible();
  expect(search(page)).toBe(`?view=logs&project=standin&pv=2&${HELD}&part=backend`);
  await expect(page.getByTestId("scope-words")).toHaveText("standin, version 2");
  await page.goBack();
  await expect(page.locator(".board")).toHaveAttribute("aria-label", "Links");
  expect(search(page)).toBe(board);
  expect(await violations(page)).toEqual([]);
});

test("the board's project menu opens Everything and Everything else at the board's time", async ({ page, context }) => {
  const { api } = boards();
  await serve(context, api);
  await open(page, `?view=board&project=standin&dash=overview&dv=5&pv=2&${HELD}`);
  await expect(page.locator(".board")).toBeVisible();
  await page.getByTestId("project").click();
  const explore = page.getByRole("navigation", { name: "Explore" });
  await expect(explore.getByRole("link", { name: "Everything", exact: true })).toHaveAttribute("href", `?view=services&${HELD}`);
  await explore.getByRole("link", { name: "Everything else" }).click();
  await expect(page.getByTestId("scope-words")).toHaveText("Everything else: no project claims these");
  expect(search(page)).toBe(`?view=services&unclaimed=yes&${HELD}`);
});
