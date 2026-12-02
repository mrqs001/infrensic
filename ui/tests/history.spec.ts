import { expect, test, type Page } from "@playwright/test";
import { boards, dashboard, example, held, stat, type BoardWorld, type Kept } from "./boards";
import { HOUR, SECOND, Status, open, serve, violations } from "./mock";

// Restore, removal and navigation use the version and history entry selected by the reader.
test.use({ timezoneId: "UTC", viewport: { width: 1440, height: 900 } });

const FOLLOWING = "?view=board&project=standin";
const DOC = "/v1/projects/standin/dashboards/overview";
const VERSIONS = `${DOC}/versions`;
const GONE = "/v1/projects/standin/dashboards/gone";
const V = 1_800_000_000_000_000_000n + 21_731n * SECOND;
const F = V - HOUR;
const heldOf = (dash: string, dv: number | null, more = "") => `?view=board&project=standin&dash=${dash}${dv === null ? "" : `&dv=${dv}&pv=2`}&from=${F}&to=${V}&v=${V}&k=7${more}`;

const panel = (page: Page, id: string) => page.locator(`[data-panel="${id}"]`);
const editor = (page: Page) => page.locator("aside.editor");
const history = (page: Page) => page.locator("aside.history");
const row = (page: Page, version: number) => history(page).locator(`li[data-version="${version}"]`);
const rows = (page: Page) => history(page).locator("li[data-version]").evaluateAll((els) => els.map((e) => Number((e as HTMLElement).dataset.version)));
const live = (page: Page) => page.locator(".board-live");
const button = (page: Page, name: string | RegExp) => page.getByRole("button", { name, exact: typeof name === "string" });
const params = (page: Page) => new URL(page.url()).searchParams;
const restores = (world: BoardWorld, path: string) => world.asked.filter((a) => a.method === "POST" && a.url.pathname.startsWith(`${path}/versions/`));

/** Another entry of the page's history, as a link followed elsewhere reaches one: no reload. */
async function enter(page: Page, at: string) {
  await page.evaluate((s) => {
    window.history.pushState(null, "", s);
    window.dispatchEvent(new PopStateEvent("popstate"));
  }, at);
}

const GONE_TEXTS = [1, 2, 3, 4, 5].map((n) => dashboard("standin", `Gone ${n}`, [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "First" })]));
const MINE = dashboard("standin", "Mine", [stat("mine", { x: 0, y: 0, w: 6, h: 4 }, { title: "Mine" })]);

test("the history of a removed dashboard opened after another is its own, and restoring it opens it", async ({ page, context }) => {
  const { world, api } = boards({ dashboards: { standin: { overview: [MINE], gone: GONE_TEXTS } } });
  world.remove("standin", "gone", "editor-a");
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "mine")).toHaveAttribute("data-drawn", "yes");
  await enter(page, `${FOLLOWING}&dash=gone`);
  await expect(page.locator(".board")).toContainText("the dashboard gone was removed at version 6");
  await button(page, "History").click();
  // The history is the removed dashboard's, not the one opened before it.
  await expect(history(page)).toContainText("History of gone");
  await expect(row(page, 6)).toContainText("removed");
  await row(page, 5).getByRole("button", { name: "Restore" }).click();
  await expect.poll(() => restores(world, GONE).length).toBe(1);
  expect(restores(world, GONE)[0].headers["if-match"]).toBe('"6"');
  expect(restores(world, DOC)).toHaveLength(0);
  expect(world.head("standin", "overview").version).toBe(1n);
  await expect(live(page)).toHaveText("Restored as version 7");
  // Still on its removal: the restored dashboard is opened, not left on its 404 until a refresh.
  await expect(page.getByTestId("version")).toHaveText("Version 7");
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  await expect(page.locator(".board [role=alert]")).toHaveCount(0);
  expect(params(page).get("dash")).toBe("gone");
  expect(await violations(page)).toEqual([]);
});

test("a held removal restored from its history is held on the restored version", async ({ page, context }) => {
  const { world, api } = boards({ dashboards: { standin: { overview: [MINE], gone: GONE_TEXTS } } });
  world.remove("standin", "gone", "editor-a");
  await serve(context, api);
  await open(page, heldOf("gone", 6));
  await expect(page.locator(".board")).toContainText("the dashboard gone was removed at version 6");
  await button(page, "History").click();
  await row(page, 5).getByRole("button", { name: "Restore" }).click();
  await expect(live(page)).toHaveText("Restored as version 7");
  await expect.poll(() => params(page).get("dv")).toBe("7");
  await expect(page.getByTestId("version")).toHaveText("Version 7, held, with version 2 of the project");
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  expect(await violations(page)).toEqual([]);
});

// ---- A restore's completion is its target's. ----

test("a restore that lands after the page moved to another dashboard changes nothing there", async ({ page, context }) => {
  const gate = held();
  const { world, api } = boards({}, async (url) => {
    if (url.pathname === `${VERSIONS}/3/restore`) await gate.until;
    return undefined;
  });
  await serve(context, api);
  await open(page, heldOf("overview", 3));
  await expect(page.getByTestId("version")).toHaveText("Version 3, held, with version 2 of the project");
  await button(page, "History").click();
  await expect(row(page, 5)).toBeVisible();
  await row(page, 3).getByRole("button", { name: "Restore" }).click();
  await expect.poll(() => restores(world, DOC).length).toBe(1);
  // Held B, while A's restore flies.
  const b = heldOf("flow-check", 1);
  await enter(page, b);
  await expect(page.getByTestId("dashboard")).toHaveText("Flow check");
  await expect(history(page)).toContainText("History of Flow check");
  await expect.poll(() => rows(page)).toEqual([1]);
  gate.letGo();
  await expect.poll(() => world.head("standin", "overview").version).toBe(6n);
  await page.waitForTimeout(400);
  // B is not moved to A's new version, B's history is not replaced by A's, and A's words are not said on B.
  await expect(live(page)).toHaveText("");
  expect(new URL(page.url()).search).toBe(b);
  await expect(page.getByTestId("version")).toHaveText("Version 1, held, with version 2 of the project");
  expect(await rows(page)).toEqual([1]);
  expect(await violations(page)).toEqual([]);
});

// ---- A held version is editable only once it is known to be the head. ----

for (const end of ["fails", "is old"] as const) {
  test(`a held version is not editable while its head is unknown: the head read ${end}`, async ({ page, context }) => {
    const gate = held();
    const { api } = boards({}, async (url) => {
      if (url.pathname === VERSIONS && url.searchParams.get("limit") === "1" && !url.searchParams.has("before")) {
        await gate.until;
        if (end === "fails") return new Status(503, "too many questions at once: ask again");
      }
      return undefined;
    });
    await serve(context, api);
    await open(page, heldOf("overview", 3));
    await expect(page.getByTestId("version")).toHaveText("Version 3, held, with version 2 of the project");
    await expect(page.locator(".board")).toContainText("This dashboard has no panels yet");
    await page.waitForTimeout(300);
    for (const name of ["Edit", "{ } JSON", "+ Panel"]) await expect(button(page, name)).toBeDisabled();
    gate.letGo();
    if (end === "fails") await expect(page.locator(".board-said")).toContainText("Whether version 3 is the newest could not be read");
    else await expect(page.locator(".board-said")).toContainText("Version 3 of 5");
    await page.waitForTimeout(200);
    for (const name of ["Edit", "{ } JSON", "+ Panel"]) await expect(button(page, name)).toBeDisabled();
    expect(await violations(page)).toEqual([]);
  });
}

test("a held version is editable once it is known to be the head", async ({ page, context }) => {
  const gate = held();
  const { api } = boards({}, async (url) => {
    if (url.pathname === VERSIONS && url.searchParams.get("limit") === "1" && !url.searchParams.has("before")) await gate.until;
    return undefined;
  });
  await serve(context, api);
  await open(page, heldOf("overview", 5));
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  await expect(button(page, "Edit")).toBeDisabled();
  gate.letGo();
  for (const name of ["Edit", "{ } JSON", "+ Panel"]) await expect(button(page, name)).toBeEnabled();
  expect(await violations(page)).toEqual([]);
});

// ---- A removal removes the version the reader confirmed. ----

test("a removal confirmed on one version does not remove a newer one", async ({ page, context }) => {
  const NIGHT = "/v1/projects/standin/dashboards/night";
  const { world, api } = boards({ dashboards: { standin: { overview: [MINE], night: [dashboard("standin", "Night jobs")] } } });
  await serve(context, api);
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await open(page, `${FOLLOWING}&dash=night`);
  await expect(page.getByTestId("version")).toHaveText("Version 1");
  await page.getByTestId("dashboard").click();
  await button(page, "Remove this dashboard").click();
  const menu = page.locator(".menu");
  await expect(menu).toContainText("Remove Night jobs? Version 1 is the one removed.");
  // Another writer saves while the question is open, and a refresh reads it.
  world.write("standin", "night", dashboard("standin", "Night jobs, batch update"), "editor-b");
  await page.clock.fastForward(30_000);
  await expect(page.getByTestId("version")).toHaveText("Version 2");
  await expect(menu).toContainText("Remove Night jobs? Version 1 is the one removed.");
  await button(page, "Remove it").click();
  await expect.poll(() => world.of(NIGHT).filter((a) => a.method === "DELETE").length).toBe(1);
  expect(world.of(NIGHT).find((a) => a.method === "DELETE")!.headers["if-match"]).toBe('"1"');
  expect(world.head("standin", "night").removed).toBe(false);
  // A 412 asks for a new decision: the question is gone, and asked again of the newer version.
  await expect(menu).toContainText("Version 2 was saved after this page read the dashboard");
  await expect(button(page, "Remove it")).toHaveCount(0);
  await button(page, "Remove this dashboard").click();
  await expect(menu).toContainText("Remove Night jobs, batch update? Version 2 is the one removed.");
  await button(page, "Remove it").click();
  await expect.poll(() => world.of(NIGHT).filter((a) => a.method === "DELETE").length).toBe(2);
  expect(world.of(NIGHT).filter((a) => a.method === "DELETE")[1].headers["if-match"]).toBe('"2"');
  expect(world.head("standin", "night").removed).toBe(true);
  expect(await violations(page)).toEqual([]);
});

// ---- A new held link that names no versions reads the current ones. ----

test("a held link with no versions, from an old version of the same dashboard, opens the current ones", async ({ page, context }) => {
  const { world, api } = boards();
  await serve(context, api);
  await open(page, heldOf("overview", 3));
  await expect(page.getByTestId("version")).toHaveText("Version 3, held, with version 2 of the project");
  const before = world.of(DOC).length;
  await enter(page, heldOf("overview", null));
  await expect.poll(() => params(page).get("dv")).toBe("5");
  expect(params(page).get("pv")).toBe("2");
  await expect(page.getByTestId("version")).toHaveText("Version 5, held, with version 2 of the project");
  await expect(panel(page, "flow")).toHaveAttribute("data-drawn", "yes");
  expect(world.of(DOC).slice(before).some((a) => a.method === "GET" && !a.url.searchParams.has("version"))).toBe(true);
  expect(await violations(page)).toEqual([]);
});

// ---- Another version at the same frame lists the same values. ----

test("a variable's menu keeps its list when another version with the same query opens at the same frame", async ({ page, context }) => {
  const SERVICE = { name: "service", query: { kind: "label-values", metric: "requests_total", label: "service" }, default: "a" };
  const reading = stat("rate", { x: 0, y: 0, w: 6, h: 4 }, { options: { figure: { value: { query: "q" } } }, queries: [{ id: "q", kind: "app-series", name: "requests_total", fn: "rate", where: ["label.service=$service"] }] });
  const texts = ["One", "Two"].map((title) => dashboard("standin", title, [reading], { variables: [SERVICE] }));
  const { world, api } = boards({ dashboards: { standin: { overview: texts } } }, (url) => {
    if (url.pathname !== "/v1/app/metrics/values") return undefined;
    const q = url.searchParams;
    return { k: BigInt(q.get("k")!), from: BigInt(q.get("from")!), to: BigInt(q.get("to")!), metric: q.get("metric"), label: q.get("label"), values: ["a", "b"].map((value, i) => ({ value, streams: i + 1 })), truncated: false, project: { name: "standin", version: 2n } };
  });
  await serve(context, api);
  await open(page, heldOf("overview", 1));
  await expect(panel(page, "rate")).toHaveAttribute("data-drawn", "yes");
  await page.getByTestId("variable-service").click();
  const menu = page.getByRole("group", { name: "Values of service" });
  await expect(menu.getByRole("button", { name: "b", exact: true })).toBeVisible();
  await page.keyboard.press("Escape");
  const asked = world.of("/v1/app/metrics/values").length;
  await enter(page, heldOf("overview", 2));
  await expect(page.getByTestId("dashboard")).toHaveText("Two");
  await page.getByTestId("variable-service").click();
  await expect(menu.getByRole("button", { name: "a", exact: true })).toBeVisible();
  await expect(menu.getByRole("button", { name: "b", exact: true })).toBeVisible();
  expect(world.of("/v1/app/metrics/values").length).toBe(asked);
  expect(await violations(page)).toEqual([]);
});

// ---- History paging: a bounded window of pages, with the way back to newer ones. ----

test("the history keeps a bounded window of pages, and goes back to newer ones", async ({ page, context }) => {
  let world: BoardWorld | null = null;
  // Pages of three rows, so that five pages are fifteen versions.
  const made = boards({}, (url) => {
    if (url.pathname !== VERSIONS || url.searchParams.get("limit") !== "50") return undefined;
    const before = url.searchParams.get("before");
    const kept: Kept[] = world!.dashboards.get("standin")!.get("overview")!;
    const older = kept.filter((k) => before === null || k.version < BigInt(before)).reverse();
    const cut = older.slice(0, 3);
    return { project: "standin", dashboard: "overview", versions: cut.map((k) => ({ version: k.version, author: k.author, note: k.note, at_ns: k.at_ns, bytes: Buffer.byteLength(k.text), removed: k.removed })), next: older.length > 3 ? cut[2].version : null };
  });
  world = made.world;
  for (let n = 6; n <= 15; n++) world.write("standin", "overview", dashboard("standin", `Draft ${n}`), "editor-a");
  await serve(context, made.api);
  await open(page, FOLLOWING);
  await expect(page.getByTestId("version")).toHaveText("Version 15");
  await button(page, "History").click();
  await expect.poll(() => rows(page)).toEqual([15, 14, 13]);
  const older = history(page).getByRole("button", { name: "Show older versions" });
  const newer = history(page).getByRole("button", { name: "Show newer versions" });
  await expect(newer).toHaveCount(0);
  for (const want of [[15, 14, 13, 12, 11, 10], [15, 14, 13, 12, 11, 10, 9, 8, 7], [15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4]]) {
    await older.click();
    await expect.poll(() => rows(page)).toEqual(want);
  }
  // The fifth page: the first is let go, and the way back to it is offered.
  await older.click();
  await expect.poll(() => rows(page)).toEqual([12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1]);
  await expect(older).toHaveCount(0);
  await expect(newer).toBeVisible();
  await newer.click();
  await expect.poll(() => rows(page)).toEqual([15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4]);
  await expect(newer).toHaveCount(0);
  await expect(older).toBeVisible();
  await expect(row(page, 15)).toContainText("newest");
  expect(await violations(page)).toEqual([]);
});

// ---- Declining Back or Forward leaves history as it was. ----

test("declining Back or Forward from a draft leaves history as it was", async ({ page, context }) => {
  const { api } = boards({ dashboards: { standin: { overview: [MINE], other: [dashboard("standin", "Other")], third: [dashboard("standin", "Third")] } } });
  await serve(context, api);
  await open(page, `${FOLLOWING}&dash=other`);
  await expect(page.locator(".board")).toContainText("This dashboard has no panels yet");
  await expect.poll(() => params(page).get("range")).toBe("1h");
  const a = page.url();
  // [A, B, C], each a new entry; then Back to B.
  await page.getByTestId("dashboard").click();
  await page.getByRole("link", { name: /^Mine/ }).click();
  await expect(panel(page, "mine")).toHaveAttribute("data-drawn", "yes");
  // Each address as the board settles it, its range written.
  await expect.poll(() => new URL(page.url()).search).toBe(`${FOLLOWING}&range=1h`);
  const b = page.url();
  await page.getByTestId("dashboard").click();
  await page.getByRole("link", { name: "Third" }).click();
  await expect(page.getByTestId("dashboard")).toHaveText("Third");
  await expect.poll(() => new URL(page.url()).search).toBe(`${FOLLOWING}&dash=third&range=1h`);
  const c = page.url();
  await page.goBack();
  await expect.poll(() => page.url()).toBe(b);
  await expect(panel(page, "mine")).toHaveAttribute("data-drawn", "yes");

  // A draft with changes on B.
  await button(page, "Edit").click();
  await panel(page, "mine").locator(".panel-grip").click();
  await expect(editor(page)).toHaveAttribute("data-panel", "mine");
  await editor(page).getByLabel("Title").fill("Not saved");
  await page.keyboard.press("Escape");
  let answer = false;
  const asked: string[] = [];
  page.on("dialog", (d) => {
    asked.push(d.message());
    void (answer ? d.accept() : d.dismiss());
  });
  const stays = async (n: number) => {
    await expect.poll(() => asked.length).toBe(n);
    await page.waitForTimeout(300);
    expect(page.url()).toBe(b);
    await expect(panel(page, "mine").locator(".panel-head h2")).toHaveText("Not saved");
  };

  // Forward declined, twice: C is still B's Forward.
  await page.evaluate(() => window.history.forward());
  await stays(1);
  await page.evaluate(() => window.history.forward());
  await stays(2);
  // Back declined: A is still B's Back, and C its Forward.
  await page.evaluate(() => window.history.back());
  await stays(3);
  await page.evaluate(() => window.history.forward());
  await stays(4);
  expect(asked.every((m) => m === "Leave without saving your changes to Mine?")).toBe(true);
  // Back accepted: A. Then Forward twice: B, then C, with no draft to ask for.
  answer = true;
  await page.evaluate(() => window.history.back());
  await expect.poll(() => page.url()).toBe(a);
  await expect(page.locator(".board")).toContainText("This dashboard has no panels yet");
  expect(asked).toHaveLength(5);
  await page.evaluate(() => window.history.forward());
  await expect.poll(() => page.url()).toBe(b);
  await expect(panel(page, "mine").locator(".panel-head h2")).toHaveText("Mine");
  await page.evaluate(() => window.history.forward());
  await expect.poll(() => page.url()).toBe(c);
  await expect(page.getByTestId("dashboard")).toHaveText("Third");
  expect(asked).toHaveLength(5);
  expect(await violations(page)).toEqual([]);
});

// A late answer applies only to the entry, opening, head check or restore that requested it.

/** A version of the stand-in project whose landing is the dashboard given. */
const landingIs = (slug: string) => `${JSON.stringify({ ...JSON.parse(example("standin.project.json")), landing: slug }, null, 2)}\n`;
const heldAt = (more: string) => `?view=board&project=standin${more}&from=${F}&to=${V}&v=${V}&k=7`;
const FLOW = "/v1/projects/standin/dashboards/flow-check";
const gets = (world: BoardWorld, path: string) => world.of(path).filter((a) => a.method === "GET");

// The landing a place names is resolved at the project version it asks for.
for (const end of ["delayed", "refused"] as const) {
  test(`the history of the landing asked for is not the landing kept from another project version: its opening ${end}`, async ({ page, context }) => {
    const gate = held();
    const { world, api } = boards({}, async (url, request) => {
      if (url.pathname === FLOW && request.method() === "GET") {
        if (end === "refused") return new Status(503, "too many questions at once: ask again");
        await gate.until;
      }
      return undefined;
    });
    await serve(context, api);
    await open(page, FOLLOWING);
    await expect(page.getByTestId("version")).toHaveText("Version 5");
    // Version 3 of the project makes flow-check its landing; the page asks for that version's landing.
    world.change("standin", landingIs("flow-check"), "editor-a");
    await enter(page, heldAt("&pv=3"));
    await expect.poll(() => gets(world, FLOW).length).toBeGreaterThan(0);
    await page.waitForTimeout(300);
    // The board kept is overview, the landing of version 2: its history is not this place's.
    await expect(button(page, "History")).toBeDisabled();
    if (end === "delayed") {
      gate.letGo();
      await expect(page.getByTestId("dashboard")).toHaveText("Flow check");
      await button(page, "History").click();
      await expect(history(page)).toContainText("History of Flow check");
    }
    expect(await violations(page)).toEqual([]);
  });
}

test("Open in the history of a dashboard named while it opens holds it at the project version asked for", async ({ page, context }) => {
  const gate = held();
  const { world, api } = boards({}, async (url, request) => {
    if (url.pathname === FLOW && request.method() === "GET") await gate.until;
    return undefined;
  });
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(page.getByTestId("version")).toHaveText("Version 5");
  world.change("standin", landingIs("overview"), "editor-a");
  // flow-check at version 3 of the project, while the board kept is overview at version 2.
  await enter(page, heldAt("&dash=flow-check&pv=3"));
  await expect.poll(() => gets(world, FLOW).length).toBeGreaterThan(0);
  await button(page, "History").click();
  await expect(history(page)).toContainText("History of flow-check");
  await row(page, 1).getByRole("button", { name: "Open version 1" }).click();
  await expect.poll(() => params(page).get("dv")).toBe("1");
  expect(params(page).get("dash")).toBe("flow-check");
  expect(params(page).get("pv")).toBe("3");
  gate.letGo();
  await expect(page.getByTestId("version")).toHaveText("Version 1, held, with version 3 of the project");
  expect(await violations(page)).toEqual([]);
});

// The entry the page was opened at is marked, so that a declined Back to it is undone
// the right way, whether or not the browser has the Navigation API.
for (const nav of ["with", "without"] as const) {
  test(`declining Back to the entry the page was opened at, which it never wrote to, stays on the draft: ${nav} the Navigation API`, async ({ page, context }) => {
    const { api } = boards({ dashboards: { standin: { overview: [MINE], other: [dashboard("standin", "Other")], third: [dashboard("standin", "Third")] } } });
    await serve(context, api);
    if (nav === "without") await page.addInitScript(() => Object.defineProperty(window, "navigation", { value: undefined, configurable: true }));
    // A canonical address: the board writes nothing to its entry.
    await open(page, `${FOLLOWING}&dash=other&range=1h`);
    await expect(page.locator(".board")).toContainText("This dashboard has no panels yet");
    if (nav === "without") expect(await page.evaluate(() => (window as { navigation?: unknown }).navigation)).toBeUndefined();
    // Two entries pushed by another hand, the page told of each.
    await enter(page, `${FOLLOWING}&dash=third&range=1h`);
    await expect(page.getByTestId("dashboard")).toHaveText("Third");
    const b = `${FOLLOWING}&range=1h`;
    await enter(page, b);
    await expect(panel(page, "mine")).toHaveAttribute("data-drawn", "yes");
    await button(page, "Edit").click();
    await panel(page, "mine").locator(".panel-grip").click();
    await editor(page).getByLabel("Title").fill("Not saved");
    await page.keyboard.press("Escape");
    const asked: string[] = [];
    page.on("dialog", (d) => {
      asked.push(d.message());
      void d.dismiss();
    });
    const stays = async (n: number) => {
      await expect.poll(() => asked.length).toBe(n);
      await page.waitForTimeout(300);
      expect(new URL(page.url()).search).toBe(b);
      await expect(panel(page, "mine").locator(".panel-head h2")).toHaveText("Not saved");
    };
    // Back to the one before, then two back, to the entry the page was opened at.
    await page.evaluate(() => window.history.back());
    await stays(1);
    await page.evaluate(() => window.history.go(-2));
    await stays(2);
    expect(await violations(page)).toEqual([]);
  });
}

// A restore's completion is of the entry it began on, and of the restore asked last.
test("a restore begun on one version, landing after another version of it was opened, changes nothing there", async ({ page, context }) => {
  const gate = held();
  const { world, api } = boards({}, async (url) => {
    if (url.pathname === `${VERSIONS}/3/restore`) await gate.until;
    return undefined;
  });
  await serve(context, api);
  await open(page, heldOf("overview", 3));
  await expect(page.getByTestId("version")).toHaveText("Version 3, held, with version 2 of the project");
  await button(page, "History").click();
  await row(page, 3).getByRole("button", { name: "Restore" }).click();
  await expect.poll(() => restores(world, DOC).length).toBe(1);
  await row(page, 4).getByRole("button", { name: "Open version 4" }).click();
  await expect(page.getByTestId("version")).toHaveText("Version 4, held, with version 2 of the project");
  const four = new URL(page.url()).search;
  gate.letGo();
  await expect.poll(() => world.head("standin", "overview").version).toBe(6n);
  await page.waitForTimeout(400);
  expect(new URL(page.url()).search).toBe(four);
  await expect(page.getByTestId("version")).toHaveText("Version 4, held, with version 2 of the project");
  await expect(live(page)).toHaveText("");
  expect(await violations(page)).toEqual([]);
});

test("a restore that lands after the page moved leaves the other dashboard's conflict and its actions", async ({ page, context }) => {
  const gate = held();
  const { world, api } = boards({ dashboards: { standin: { "flow-check": [MINE] } } }, async (url) => {
    if (url.pathname === `${VERSIONS}/3/restore`) await gate.until;
    return undefined;
  });
  await serve(context, api);
  await open(page, heldOf("overview", 3));
  await expect(page.getByTestId("version")).toHaveText("Version 3, held, with version 2 of the project");
  await button(page, "History").click();
  await row(page, 3).getByRole("button", { name: "Restore" }).click();
  await expect.poll(() => restores(world, DOC).length).toBe(1);
  await history(page).getByRole("button", { name: "Close" }).click();
  await enter(page, `${FOLLOWING}&dash=flow-check`);
  await expect(panel(page, "mine")).toHaveAttribute("data-drawn", "yes");
  await button(page, "Edit").click();
  await panel(page, "mine").locator(".panel-grip").click();
  await editor(page).getByLabel("Title").fill("Not saved");
  await page.keyboard.press("Escape");
  world.write("standin", "flow-check", dashboard("standin", "Another's"), "editor-b");
  await button(page, "Save").click();
  await expect(live(page)).toContainText("Version 2 was saved after you began");
  await expect(button(page, "Save mine over it")).toBeVisible();
  gate.letGo();
  await expect.poll(() => world.head("standin", "overview").version).toBe(6n);
  await page.waitForTimeout(400);
  await expect(live(page)).toContainText("Version 2 was saved after you began");
  await expect(button(page, "Save mine over it")).toBeVisible();
  expect(await violations(page)).toEqual([]);
});

// Section 2: an earlier restore's read never stands over a later restore's.
test("a restore's read that lands after a later restore's does not show the earlier version", async ({ page, context }) => {
  const gate = held();
  let armed = false;
  let caught = false;
  const { world, api } = boards({}, async (url, request) => {
    if (url.pathname === `${VERSIONS}/3/restore`) armed = true;
    // The first read of the dashboard after the first restore is held back.
    else if (armed && !caught && url.pathname === DOC && request.method() === "GET") {
      caught = true;
      await gate.until;
    }
    return undefined;
  });
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(page.getByTestId("version")).toHaveText("Version 5");
  await button(page, "History").click();
  await row(page, 3).getByRole("button", { name: "Restore" }).click();
  await expect(live(page)).toHaveText("Restored as version 6");
  await expect.poll(() => caught).toBe(true);
  await expect(row(page, 6)).toBeVisible();
  await row(page, 2).getByRole("button", { name: "Restore" }).click();
  await expect(live(page)).toHaveText("Restored as version 7");
  await expect(page.getByTestId("version")).toHaveText("Version 7");
  expect(world.head("standin", "overview").version).toBe(7n);
  gate.letGo();
  await page.waitForTimeout(500);
  await expect(page.getByTestId("version")).toHaveText("Version 7");
  await expect(page.getByTestId("dashboard")).toHaveText("The stand-in, draft 2");
  expect(await violations(page)).toEqual([]);
});

// A head is known for one held opening, and a draft is offered Save only while it is.
test("a head verified on an earlier visit does not make a later visit editable before its own read", async ({ page, context }) => {
  const gate = held();
  let hold = false;
  const { world, api } = boards({}, async (url) => {
    if (hold && url.pathname === VERSIONS && url.searchParams.get("limit") === "1" && !url.searchParams.has("before")) await gate.until;
    return undefined;
  });
  await serve(context, api);
  await open(page, heldOf("overview", 5));
  await expect(button(page, "Edit")).toBeEnabled();
  await button(page, "Follow").click();
  await expect(page.getByTestId("version")).toHaveText("Version 5");
  world.write("standin", "overview", dashboard("standin", "Another's"), "editor-b");
  hold = true;
  await page.evaluate(() => window.history.back());
  await expect(page.getByTestId("version")).toHaveText("Version 5, held, with version 2 of the project");
  await page.waitForTimeout(300);
  for (const name of ["Edit", "{ } JSON", "+ Panel"]) await expect(button(page, name)).toBeDisabled();
  gate.letGo();
  await expect(page.locator(".board-said")).toContainText("Version 5 of 6");
  for (const name of ["Edit", "{ } JSON", "+ Panel"]) await expect(button(page, name)).toBeDisabled();
  expect(await violations(page)).toEqual([]);
});

test("a draft is not offered Save once its page is held at a version not known to be the newest", async ({ page, context }) => {
  const gate = held();
  let hold = false;
  const { world, api } = boards({ dashboards: { standin: { overview: [MINE] } } }, async (url) => {
    if (hold && url.pathname === VERSIONS && url.searchParams.get("limit") === "1" && !url.searchParams.has("before")) await gate.until;
    return undefined;
  });
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "mine")).toHaveAttribute("data-drawn", "yes");
  await button(page, "Edit").click();
  await panel(page, "mine").locator(".panel-grip").click();
  await editor(page).getByLabel("Title").fill("Not saved");
  await page.keyboard.press("Escape");
  await expect(button(page, "Save")).toBeVisible();
  world.write("standin", "overview", dashboard("standin", "Another's"), "editor-b");
  hold = true;
  // Held where it is: version 1, not yet known to be the newest, and then known not to be.
  await button(page, "Follow").click();
  await expect(page.getByTestId("version")).toHaveText("Version 1, held, with version 2 of the project");
  await page.waitForTimeout(300);
  await expect(button(page, "Save")).toHaveCount(0);
  gate.letGo();
  await expect(page.locator(".board-said")).toContainText("Version 1 of 2");
  await page.waitForTimeout(200);
  await expect(button(page, "Save")).toHaveCount(0);
  await expect(page.locator(".board-draft")).toHaveText("Changes not saved, made from version 1");
  expect(await violations(page)).toEqual([]);
});

// Held opening: a held link with no versions is satisfied only by its own entry's opening.
test("a new held link with no versions, made where an earlier one was in history, reads the current versions", async ({ page, context }) => {
  const { world, api } = boards();
  await serve(context, api);
  // An address with no V, which the board writes in: the page's first entry is marked, index 0.
  await open(page, heldOf("overview", 5).replace(`&v=${V}`, ""));
  await expect.poll(() => new URL(page.url()).search).toBe(heldOf("overview", 5));
  await expect(page.getByTestId("version")).toHaveText("Version 5, held, with version 2 of the project");
  // Index 1, resolved to version 5.
  await enter(page, heldOf("overview", null));
  await expect.poll(() => params(page).get("dv")).toBe("5");
  await page.evaluate(() => window.history.back());
  await expect.poll(() => new URL(page.url()).search).toBe(heldOf("overview", 5));
  world.write("standin", "overview", dashboard("standin", "Another's"), "editor-b");
  const before = gets(world, DOC).length;
  // A new entry where the earlier one was: the same place in history, another entry.
  await enter(page, heldOf("overview", null));
  await expect.poll(() => params(page).get("dv")).toBe("6");
  await expect(page.getByTestId("dashboard")).toHaveText("Another's");
  expect(gets(world, DOC).slice(before).some((a) => !a.url.searchParams.has("version"))).toBe(true);
  expect(await violations(page)).toEqual([]);
});

// History paging: a page read again after the head moved joins the window, or replaces it.
test("the history read again after a save meanwhile leaves out no version", async ({ page, context }) => {
  let world: BoardWorld | null = null;
  // Pages of three rows, whatever the limit asked.
  const made = boards({}, (url) => {
    if (url.pathname !== VERSIONS || url.searchParams.get("limit") !== "50") return undefined;
    const before = url.searchParams.get("before");
    const kept: Kept[] = world!.dashboards.get("standin")!.get("overview")!;
    const older = kept.filter((k) => before === null || k.version < BigInt(before)).reverse();
    const cut = older.slice(0, 3);
    return { project: "standin", dashboard: "overview", versions: cut.map((k) => ({ version: k.version, author: k.author, note: k.note, at_ns: k.at_ns, bytes: Buffer.byteLength(k.text), removed: k.removed })), next: older.length > 3 ? cut[2].version : null };
  });
  world = made.world;
  for (let n = 6; n <= 15; n++) world.write("standin", "overview", dashboard("standin", `Draft ${n}`), "editor-a");
  await serve(context, made.api);
  await open(page, FOLLOWING);
  await expect(page.getByTestId("version")).toHaveText("Version 15");
  await button(page, "History").click();
  await expect.poll(() => rows(page)).toEqual([15, 14, 13]);
  const older = history(page).getByRole("button", { name: "Show older versions" });
  const newer = history(page).getByRole("button", { name: "Show newer versions" });
  for (const last of [10, 7, 4, 1]) {
    await older.click();
    await expect.poll(async () => (await rows(page)).at(-1)).toBe(last);
  }
  await expect.poll(() => rows(page)).toEqual([12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1]);
  // Another writer saves version 16; the newest page, read again, does not join the window at 12.
  world.write("standin", "overview", dashboard("standin", "Draft 16"), "editor-b");
  await newer.click();
  await expect.poll(async () => (await rows(page))[0]).toBe(16);
  const unbroken = (seen: number[]) => seen.every((v, i) => i === 0 || seen[i - 1] - v === 1);
  expect(unbroken(await rows(page))).toBe(true);
  await expect(row(page, 16)).toContainText("newest");
  await older.click();
  await expect.poll(async () => (await rows(page)).includes(13)).toBe(true);
  expect(unbroken(await rows(page))).toBe(true);
  expect(await violations(page)).toEqual([]);
});
