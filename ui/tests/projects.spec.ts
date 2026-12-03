import { expect, test, type Page } from "@playwright/test";
import { boards, dashboard, held } from "./boards";
import { END, HOUR, MINUTE, ORIGIN, SECOND, Status, open, serve, violations } from "./mock";

// The project as the page's top level: an address names one board whole, the clock is the
// server's, a held link's K is the one the server used, and the token stays in memory. The
// answers are a world of projects and dashboards (tests/boards.ts). Times are shown in UTC.
test.use({ timezoneId: "UTC" });

const params = (page: Page) => new URL(page.url()).searchParams;
const search = (page: Page) => new URL(page.url()).search;
const bar = (page: Page) => page.locator(".board-bar");
/** The board is open on a dashboard: its title is in the bar. */
async function opened(page: Page, title: string) {
  await expect(bar(page).getByTestId("dashboard")).toHaveText(title);
  await expect(page.locator(".board")).toHaveAttribute("aria-busy", "false");
}

/** Every address the page writes, in order, from before its first script. */
async function recordAddresses(page: Page) {
  await page.addInitScript(() => {
    const written: string[] = [];
    (window as unknown as { __written: string[] }).__written = written;
    for (const how of ["pushState", "replaceState"] as const) {
      const real = window.history[how].bind(window.history);
      window.history[how] = (state: unknown, unused: string, url?: string | URL | null) => {
        real(state, unused, url);
        // A write of the entry's state alone (state.ts's marks) writes no address.
        if (url !== undefined && url !== null) written.push(`${how} ${window.location.search}`);
      };
    }
  });
}
const written = (page: Page) => page.evaluate(() => (window as unknown as { __written: string[] }).__written);

test("the page opens on the first project's landing, at its own range", async ({ page, context }) => {
  const { api } = boards({ dashboards: { orchard: { overview: [dashboard("orchard", "How users feel it", [], { time: { default: "6h" } })] } } });
  await serve(context, api);
  await recordAddresses(page);
  await open(page);
  await opened(page, "How users feel it");
  await expect(bar(page).getByTestId("project")).toHaveText("orchard");
  expect(search(page)).toBe("?view=board&project=orchard&range=6h");
  // The token is taken out first; then the address is written once, after the dashboard is read.
  expect(await written(page)).toEqual(["replaceState ", "replaceState ?view=board&project=orchard&range=6h"]);
  await expect(bar(page).getByRole("group", { name: "Range" }).getByRole("button", { name: "6 h" })).toHaveAttribute("aria-pressed", "true");
  await expect(page.getByText("the page shows at most")).toHaveCount(0);
  expect(await violations(page)).toEqual([]);
});

test("a default longer than 30 days is cut to 30 days, and said", async ({ page, context }) => {
  const { api } = boards({ dashboards: { orchard: { overview: [dashboard("orchard", "How users feel it", [], { time: { default: "90d" } })] } } });
  await serve(context, api);
  await open(page);
  await opened(page, "How users feel it");
  expect(search(page)).toBe("?view=board&project=orchard&range=30d");
  await expect(page.getByRole("status").filter({ hasText: "90d" })).toHaveText("This dashboard asks for 90d; the page shows at most 30 days.");
});

for (const [size, viewport] of [["wide", { width: 1280, height: 800 }], ["narrow", { width: 390, height: 844 }]] as const) {
  test(`a server with no project opens the map of everything and says how to make one, ${size}`, async ({ page, context }) => {
    // A server just installed: no project, and no place on the map kept yet.
    const { api } = boards({ projects: {} }, (url) => (url.pathname === "/v1/map-places" ? new Status(404, "Everything's map has no kept places yet: make them with PUT and If-None-Match: *") : undefined));
    await serve(context, api);
    await page.setViewportSize(viewport);
    await recordAddresses(page);
    await open(page);
    const main = page.getByRole("main", { name: "Map" });
    await expect(main).toBeVisible();
    const note = main.getByRole("status").filter({ hasText: "No project is kept yet" });
    await expect(note).toHaveText("No project is kept yet. Make one through the API: PUT /v1/projects/NAME with its document. Everything the server holds is in Explore.");
    // The map of everything, drawn under the note: never a page of words alone.
    await expect(page.getByTestId("scope")).toHaveText("Everything");
    await expect(main.locator(".react-flow__node").first()).toBeVisible();
    expect(search(page)).toBe("?view=map&range=1h");
    // Written in the entry the page opened in: Back leaves the page, not a board that never was.
    expect((await written(page)).filter((w) => !w.startsWith("replaceState"))).toEqual([]);
    expect((await written(page)).at(-1)).toBe("replaceState ?view=map&range=1h");
    const dir = process.env.S10_SHOTS;
    if (dir) await page.screenshot({ path: `${dir}/no-project-${size}.png`, fullPage: true });
    // The note stands over the map, edge to edge with its stage; the map fills the view under it, within 4 px.
    await expect(main.locator(".map-stage")).toHaveAttribute("data-laid-ms", /\d/);
    const [view, shownNote, body, stage] = await Promise.all([main, note, main.locator(".map-body"), main.locator(".map-stage")].map(async (l) => (await l.boundingBox())!));
    expect(Math.abs(shownNote.x - stage.x), "the note begins where the map's stage does").toBeLessThanOrEqual(4);
    expect(Math.abs(shownNote.x + shownNote.width - (stage.x + stage.width)), "the note ends where the map's stage does").toBeLessThanOrEqual(4);
    expect(Math.abs(body.x + body.width - (view.x + view.width)), "the map reaches the view's right edge").toBeLessThanOrEqual(4);
    expect(Math.abs(body.y + body.height - (view.y + view.height)), "the map reaches the view's foot").toBeLessThanOrEqual(4);
    // Nothing on the page is a refusal: a first page is not an error.
    await expect(page.getByRole("alert")).toHaveCount(0);
    expect(await violations(page)).toEqual([]);
  });
}

test("the opening reads come in order, each with the token", async ({ page, context }) => {
  const { world, api } = boards();
  await serve(context, api);
  await open(page, "?view=board&project=orchard");
  await opened(page, "How users feel it");
  const first = world.asked.slice(0, 4);
  expect(first.map((a) => `${a.method} ${a.url.pathname}${a.url.search}`)).toEqual([
    "GET /v1/now?project=orchard",
    "GET /v1/projects/orchard?version=1",
    "GET /v1/projects/orchard/dashboards/overview",
    "POST /v1/check/dashboard?project=orchard&project_version=1",
  ]);
  // The check is of the dashboard's text, byte for byte.
  expect(first[3].body).toBe(world.head("orchard", "overview").text);
  for (const a of world.asked) expect(a.headers.authorization, `${a.method} ${a.url.pathname}`).toBe("Bearer test-token");
  expect(await violations(page)).toEqual([]);
});

test("the switchers move between projects and their dashboards, page by page", async ({ page, context }) => {
  const many = Object.fromEntries(Array.from({ length: 150 }, (_, i) => [`d-${String(i).padStart(3, "0")}`, [dashboard("standin", `Dashboard ${i}`)]]));
  const { world, api } = boards({ dashboards: { standin: many } });
  await serve(context, api);
  await open(page, "?view=board&project=orchard");
  await opened(page, "How users feel it");
  // The project menu lists the projects, by name.
  await bar(page).getByTestId("project").click();
  const projects = page.getByRole("navigation", { name: "Projects" });
  await expect(projects.getByRole("link")).toHaveText(["orchard", "standin"]);
  await projects.getByRole("link", { name: "standin" }).click();
  await opened(page, "The stand-in");
  expect(search(page)).toBe("?view=board&project=standin&range=1h");
  // The dashboard menu: the landing first, then the rest by slug, a page at a time.
  await bar(page).getByTestId("dashboard").click();
  const menu = page.getByRole("navigation", { name: "Dashboards of standin" });
  // The landing, which is not among the first hundred by slug, and those hundred.
  await expect(menu.getByRole("link")).toHaveCount(101);
  await expect(menu.getByRole("link").first()).toHaveText("The stand-in, the landing");
  const firstPage = world.of("/v1/projects/standin/dashboards");
  expect(firstPage.map((a) => a.url.search)).toEqual([""]);
  await menu.getByRole("button", { name: "Show more dashboards" }).click();
  await expect(menu.getByRole("link")).toHaveCount(153);
  // 153 dashboards by slug: the hundredth is d-099.
  expect(world.of("/v1/projects/standin/dashboards").map((a) => a.url.search)).toEqual(["", "?after=d-099"]);
  await expect(menu.getByRole("button", { name: "Show more dashboards" })).toHaveCount(0);
  await menu.getByRole("link", { name: "Flow check" }).click();
  await opened(page, "Flow check");
  expect(search(page)).toBe("?view=board&project=standin&dash=flow-check&range=1h");
  // Back: a dashboard is an entry of its own.
  await page.goBack();
  await opened(page, "The stand-in");
  expect(search(page)).toBe("?view=board&project=standin&range=1h");
  // Explore is in the project menu: its views there are of everything, not of the project.
  await bar(page).getByTestId("project").click();
  const before = world.asked.length;
  await page.getByRole("navigation", { name: "Explore" }).getByRole("link", { name: "Logs" }).click();
  await expect(page.getByRole("main", { name: "Logs" })).toBeVisible();
  expect(params(page).get("view")).toBe("logs");
  await expect.poll(() => world.asked.slice(before).some((a) => a.url.pathname === "/v1/app/logs")).toBe(true);
  for (const a of world.asked.slice(before).filter((a) => a.url.pathname.startsWith("/v1/app/"))) expect(a.url.searchParams.get("project")).toBeNull();
  // Under standin, chosen in Explore's scope menu, its navigation leads back to standin's dashboards.
  await page.getByTestId("scope").click();
  await page.getByRole("navigation", { name: "Scope" }).getByRole("link", { name: "standin" }).click();
  await expect(page.getByTestId("scope-words")).toHaveText("standin, version 2");
  await page.getByRole("navigation", { name: "Views" }).getByRole("link", { name: "Dashboards of standin" }).click();
  await opened(page, "The stand-in");
  expect(await violations(page)).toEqual([]);
});

test("a following page follows the server's clock when no host scans", async ({ page, context }) => {
  const { world, api } = boards();
  world.clock = () => ({ v: END, basis: "telemetry", hosts_last_scan_ns: null });
  await serve(context, api);
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await page.clock.pauseAt(new Date("2027-01-15T09:00:01Z"));
  await open(page, "?view=board&project=standin");
  await opened(page, "The stand-in");
  await expect(page.getByTestId("basis")).toHaveText("following the server's clock: no host of standin has scanned");
  await expect(bar(page).getByTestId("shown-v")).toHaveText("V 09:00:00");
  await expect(bar(page).getByTestId("shown-k")).toHaveText("K 4,242");
  expect(world.of("/v1/now").map((a) => a.url.search)).toEqual(["?project=standin"]);
  // The next refresh, 30 s on: the clock is asked again, and the board is of its V and K.
  world.clock = () => ({ v: END + 30n * SECOND, basis: "telemetry", hosts_last_scan_ns: END - HOUR });
  world.end = 4250n;
  await page.clock.runFor(30_000);
  await expect(page.getByTestId("basis")).toHaveText("following the server's clock: standin's hosts last scanned at 08:00:00");
  await expect(bar(page).getByTestId("shown-v")).toHaveText("V 09:00:30");
  await expect(bar(page).getByTestId("shown-k")).toHaveText("K 4,250");
  expect(world.of("/v1/now").map((a) => a.url.search)).toEqual(["?project=standin", "?project=standin"]);
  // With hosts that scan, the basis is theirs.
  world.clock = () => ({ v: END + 60n * SECOND, basis: "hosts", hosts_last_scan_ns: END + 60n * SECOND });
  await page.clock.runFor(30_000);
  await expect(page.getByTestId("basis")).toHaveText("following standin's hosts");
  // The board never asks the map for the newest scan: that is the clock's to say.
  expect(world.asked.filter((a) => a.url.pathname === "/v1/graph" && a.url.searchParams.get("at") === "newest")).toEqual([]);
});

const FROM = END - HOUR;
const HELD = `from=${FROM}&to=${END}&v=${END - MINUTE}&k=7`;

test("the bar says the version and its time in one line, and what V and K are", async ({ page, context }) => {
  const { api } = boards();
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  const FROM = END - HOUR;
  await open(page, `?view=board&project=standin&dash=overview&dv=5&pv=2&from=${FROM}&to=${END}&v=${END}&k=4242`);
  await opened(page, "The stand-in");
  // One line: the version, then the range it is held at, to the minute.
  const version = bar(page).getByTestId("version");
  const basis = bar(page).getByTestId("basis");
  await expect(basis).toHaveText("08:00 to 09:00, held");
  await expect(version).toHaveAttribute("title", "Version 5 of this dashboard, drawn with version 2 of the project standin");
  const [a, b] = [(await version.boundingBox())!, (await basis.boundingBox())!];
  expect(Math.abs(a.y - b.y), "the version and its time on one line").toBeLessThanOrEqual(2);
  expect(b.x).toBeGreaterThan(a.x + a.width);
  // The range is said once: no other line says it again.
  await expect(page.getByText(/^Held: /)).toHaveCount(0);
  // V and K each say what they are.
  await expect(bar(page).getByTestId("shown-v").locator("abbr")).toHaveAttribute("title", "V, the time every figure on the page is read at");
  await expect(bar(page).getByTestId("shown-k").locator("abbr")).toHaveAttribute("title", "K, the place in the server's log that every answer on the page is read as of");
  expect(await violations(page)).toEqual([]);
});

test("a held address names its board whole", async ({ page, context }) => {
  const { world, api } = boards();
  await serve(context, api);
  // A link with neither dashboard nor versions: the project's version now, its landing, and that dashboard's version now.
  await open(page, `?view=board&project=standin&${HELD}`);
  await opened(page, "The stand-in");
  // The times are past 2^53, and unchanged to the nanosecond.
  expect(search(page)).toBe(`?view=board&project=standin&dash=overview&dv=5&pv=2&from=${FROM}&to=${END}&v=${END - MINUTE}&k=7`);
  await expect(bar(page).getByTestId("version")).toHaveText("Version 5, held, with version 2 of the project");
  await expect(bar(page).getByTestId("shown-k")).toHaveText("K 7");
  await expect(bar(page).getByTestId("shown-v")).toHaveText("V 08:59:00");

  // The same link from when the project was at version 1: the landing of then.
  await open(page, `?view=board&project=standin&pv=1&${HELD}`);
  await opened(page, "The first landing");
  expect(search(page)).toBe(`?view=board&project=standin&dash=first&dv=1&pv=1&${HELD}`);
  expect(world.of("/v1/projects/standin").map((a) => a.url.search)).toContain("?version=1");

  // A link that names all of it asks for exactly those versions, whatever is current.
  world.asked.length = 0;
  await open(page, `?view=board&project=standin&dash=overview&dv=3&pv=1&${HELD}`);
  await opened(page, "The stand-in, draft 3");
  expect(world.asked.slice(0, 4).map((a) => `${a.method} ${a.url.pathname}${a.url.search}`)).toEqual([
    "GET /v1/now?project=standin",
    "GET /v1/projects/standin?version=1",
    "GET /v1/projects/standin/dashboards/overview?version=3",
    "POST /v1/check/dashboard?project=standin&project_version=1",
  ]);
  await expect(bar(page).getByTestId("version")).toContainText("Version 3, held");
  expect(search(page)).toBe(`?view=board&project=standin&dash=overview&dv=3&pv=1&${HELD}`);
  expect(await violations(page)).toEqual([]);
});

test("a held link's K is resolved once", async ({ page, context }) => {
  const { world, api } = boards();
  world.end = 10n;
  await serve(context, api);
  await open(page, `?view=board&project=standin&dash=overview&dv=5&pv=2&from=${FROM}&to=${END}&v=${END}&k=4242`);
  await opened(page, "The stand-in");
  expect(params(page).get("k")).toBe("10");
  await expect(bar(page).getByTestId("shown-k")).toHaveText("K 10");
  await expect(page.getByRole("status").filter({ hasText: "This link asked" })).toHaveText("This link asked for K 4,242. The server's log ends at K 10, which is what is shown.");
  // Rows arrive: the log's end moves, and the page stays at the K it resolved.
  world.end = 12n;
  await page.keyboard.press("[");
  await expect(bar(page).getByTestId("shown-v")).toHaveText("V 08:59:45");
  expect(params(page).get("k")).toBe("10");
  await expect(bar(page).getByTestId("shown-k")).toHaveText("K 10");
  expect(world.of("/v1/now")).toHaveLength(1);

  // K 0 is a K: the server's first.
  await open(page, `?view=board&project=standin&dash=overview&dv=5&pv=2&from=${FROM}&to=${END}&v=${END}&k=0`);
  await opened(page, "The stand-in");
  expect(params(page).get("k")).toBe("0");
  await expect(bar(page).getByTestId("shown-k")).toHaveText("K 0");
  await expect(page.getByText("This link asked")).toHaveCount(0);
});

test("holding a following page writes its board", async ({ page, context }) => {
  const { api } = boards();
  await serve(context, api);
  await open(page, "?view=board&project=standin");
  await opened(page, "The stand-in");
  await expect(bar(page).getByTestId("version")).toHaveText("Version 5");
  const follow = bar(page).getByRole("button", { name: "Follow" });
  await expect(follow).toHaveAttribute("aria-pressed", "true");
  await follow.click();
  // Held: the dashboard's own slug, never "the landing", with both versions, the range, V and K.
  expect(search(page)).toBe(`?view=board&project=standin&dash=overview&dv=5&pv=2&from=${FROM}&to=${END}&v=${END}&k=4242`);
  await expect(bar(page).getByTestId("version")).toHaveText("Version 5, held, with version 2 of the project");
  await expect(page.getByTestId("basis")).toHaveText("08:00 to 09:00, held");
  // Following again shows the current versions, so the address names none.
  await follow.click();
  expect(search(page)).toBe("?view=board&project=standin&dash=overview&range=1h");
  await expect(bar(page).getByTestId("version")).toHaveText("Version 5");
});

test("Back restores a board whole, and a zoom keeps V", async ({ page, context }) => {
  const { api } = boards();
  await serve(context, api);
  await open(page, "?view=board&project=standin");
  await opened(page, "The stand-in");
  // The landing, held at V1.
  await bar(page).getByRole("button", { name: "Follow" }).click();
  await page.keyboard.press("[");
  const first = search(page);
  expect(params(page).get("v")).toBe(String(END - 15n * SECOND));
  // Another dashboard, held at V2.
  await bar(page).getByTestId("dashboard").click();
  await page.getByRole("navigation", { name: "Dashboards of standin" }).getByRole("link", { name: "Flow check" }).click();
  await opened(page, "Flow check");
  await bar(page).getByRole("button", { name: "Follow" }).click();
  await page.keyboard.press("[");
  await page.keyboard.press("[");
  const second = search(page);
  expect(params(page).get("dash")).toBe("flow-check");
  expect(params(page).get("v")).toBe(String(END - 30n * SECOND));
  // Back and Forward restore each board whole, with its own V and versions.
  await page.goBack();
  await opened(page, "The stand-in");
  expect(search(page)).toBe(first);
  await expect(bar(page).getByTestId("shown-v")).toHaveText("V 08:59:45");
  await page.goForward();
  await opened(page, "Flow check");
  expect(search(page)).toBe(second);
  await expect(bar(page).getByTestId("shown-v")).toHaveText("V 08:59:30");

  // On one board, a zoom is an entry: Back restores the range, and V stays where it was moved to.
  await page.keyboard.press("z");
  expect([params(page).get("from"), params(page).get("to")]).toEqual([String(END - 90n * MINUTE), String(END + 30n * MINUTE)]);
  // V's step is now 30 s.
  await page.keyboard.press("[");
  expect(params(page).get("v")).toBe(String(END - 60n * SECOND));
  await page.goBack();
  await expect.poll(() => [params(page).get("from"), params(page).get("to"), params(page).get("v")]).toEqual([String(FROM), String(END), String(END - 60n * SECOND)]);
  expect(params(page).get("dash")).toBe("flow-check");
  await expect(bar(page).getByTestId("shown-v")).toHaveText("V 08:59:00");
});

test("the token stays in memory, and a reload asks for the link again", async ({ page, context }) => {
  const { world, api } = boards();
  await serve(context, api);
  await open(page, "?view=board&project=orchard");
  await opened(page, "How users feel it");
  // A switch, and a hold.
  await bar(page).getByTestId("project").click();
  await page.getByRole("navigation", { name: "Projects" }).getByRole("link", { name: "standin" }).click();
  await opened(page, "The stand-in");
  await bar(page).getByRole("button", { name: "Follow" }).click();
  await expect(bar(page).getByTestId("version")).toContainText("held");
  const address = page.url();
  expect(address).not.toContain("token");
  expect(await page.evaluate(() => [window.localStorage.length, window.sessionStorage.length, document.cookie, window.location.hash])).toEqual([0, 0, "", ""]);
  // A reload has no token: the page asks for its link, and asks the server nothing.
  world.asked.length = 0;
  await page.reload();
  await expect(page.getByRole("alert")).toContainText("Choose the console.token file listed on your install receipt. This page also opens from its link.");
  expect(world.asked).toEqual([]);
  // The link pasted there opens the same board, and its questions carry the token.
  await page.getByLabel("The link infr-server ui-link printed").fill(`${ORIGIN}/#token=test-token`);
  await page.getByRole("button", { name: "Open here" }).click();
  await opened(page, "The stand-in");
  expect(page.url()).toBe(address);
  expect(world.asked.length).toBeGreaterThan(3);
  for (const a of world.asked) expect(a.headers.authorization).toBe("Bearer test-token");
  expect(await page.evaluate(() => [window.localStorage.length, window.sessionStorage.length, document.cookie])).toEqual([0, 0, ""]);
});

test("a board the server cannot open says the server's words", async ({ page, context }) => {
  const { api } = boards();
  await serve(context, api);
  await open(page, "?view=board&project=nope");
  await expect(page.getByRole("alert")).toHaveText("no project named nope");
  await open(page, "?view=board&project=standin&dash=nope");
  await expect(page.getByRole("alert")).toHaveText("no dashboard nope in the project standin");
  // The project menu still leads elsewhere.
  await bar(page).getByTestId("project").click();
  await page.getByRole("navigation", { name: "Projects" }).getByRole("link", { name: "orchard" }).click();
  await opened(page, "How users feel it");
});

test("nothing else is asked until the clock answers", async ({ page, context }) => {
  const gate = held();
  const { world, api } = boards({}, async (url) => {
    if (url.pathname === "/v1/now") await gate.until;
    return undefined;
  });
  await serve(context, api);
  await open(page, "?view=board&project=standin");
  await expect(page.locator(".board")).toHaveAttribute("aria-busy", "true");
  await expect.poll(() => world.asked.length).toBe(1);
  await page.waitForTimeout(200);
  expect(world.asked.map((a) => a.url.pathname)).toEqual(["/v1/now"]);
  gate.letGo();
  await opened(page, "The stand-in");
});
