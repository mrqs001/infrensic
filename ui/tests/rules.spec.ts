import { expect, test, type BrowserContext, type Page } from "@playwright/test";
import { placeOf, problemLines } from "../src/dash/positions";
import { boards, dashboard, held, seriesAnswer, stat, type BoardWorld } from "./boards";
import { Gone, HOUR, Reply, SECOND, Status, json, open, serve, violations } from "./mock";

// Editing and navigation preserve four invariants.
// 1. a draft is pinned to one project, one resolved slug, its base and its project version, and is
//    kept through a navigation only to a place provably of that identity;
// 2. every history entry has an identity no other entry shares, whoever pushed it;
// 3. every answer that lands late is taken only while what asked for it is still current;
// 4. what the page shows decides what an action means.
test.use({ timezoneId: "UTC", viewport: { width: 1440, height: 900 } });

const FOLLOWING = "?view=board&project=standin";
const DOC = "/v1/projects/standin/dashboards/overview";
const VERSIONS = `${DOC}/versions`;
const V = 1_800_000_000_000_000_000n + 21_731n * SECOND;
const F = V - HOUR;
const heldOf = (dash: string, dv: number | null, more = "") => `?view=board&project=standin&dash=${dash}${dv === null ? "" : `&dv=${dv}&pv=2`}&from=${F}&to=${V}&v=${V}&k=7${more}`;
const MINE = dashboard("standin", "Mine", [stat("mine", { x: 0, y: 0, w: 6, h: 4 }, { title: "Mine" })]);

const panel = (page: Page, id: string) => page.locator(`[data-panel="${id}"]`);
const editor = (page: Page) => page.locator("aside.editor");
const history = (page: Page) => page.locator("aside.history");
const row = (page: Page, version: number) => history(page).locator(`li[data-version="${version}"]`);
const live = (page: Page) => page.locator(".board-live");
const button = (page: Page, name: string | RegExp) => page.getByRole("button", { name, exact: typeof name === "string" });
const params = (page: Page) => new URL(page.url()).searchParams;
const restores = (world: BoardWorld, path: string) => world.asked.filter((a) => a.method === "POST" && a.url.pathname.startsWith(`${path}/versions/`));
const gets = (world: BoardWorld, path: string) => world.of(path).filter((a) => a.method === "GET");

/** Without the browser's Navigation API: the page's own marks are all it has. */
const withoutNavigation = (page: Page) => page.addInitScript(() => Object.defineProperty(window, "navigation", { value: undefined, configurable: true }));

/** An entry pushed by another hand that copies the state of the entry the page is on, marks and all, and tells the page. */
async function copyInto(page: Page, at: string) {
  await page.evaluate((s) => {
    window.history.pushState(window.history.state, "", s);
    window.dispatchEvent(new PopStateEvent("popstate"));
  }, at);
}

async function draftOn(page: Page, id: string, words = "Not saved") {
  await button(page, "Edit").click();
  await panel(page, id).locator(".panel-grip").click();
  await editor(page).getByLabel("Title").fill(words);
  await page.keyboard.press("Escape");
  await expect(panel(page, id).locator(".panel-head h2")).toHaveText(words);
}

// ---- Rule 2: an entry's identity is its own. ----

for (const nav of ["with", "without"] as const) {
  test(`an entry pushed with this entry's marks copied is another entry: declining it goes back to the draft, ${nav} the Navigation API`, async ({ page, context }) => {
    const { api } = boards({ dashboards: { standin: { overview: [MINE], other: [dashboard("standin", "Other")] } } });
    await serve(context, api);
    if (nav === "without") await withoutNavigation(page);
    await open(page, `${FOLLOWING}&range=1h`);
    await expect(panel(page, "mine")).toHaveAttribute("data-drawn", "yes");
    await draftOn(page, "mine");
    const asked: string[] = [];
    page.on("dialog", (d) => {
      asked.push(d.message());
      void d.dismiss();
    });
    await copyInto(page, `${FOLLOWING}&dash=other&range=1h`);
    await expect.poll(() => asked).toEqual(["Leave without saving your changes to Mine?"]);
    await expect.poll(() => new URL(page.url()).search).toBe(`${FOLLOWING}&range=1h`);
    await expect(panel(page, "mine").locator(".panel-head h2")).toHaveText("Not saved");
    expect(await violations(page)).toEqual([]);
  });

  test(`a held link with no versions, pushed with the marks of a held entry copied, reads the current versions: ${nav} the Navigation API`, async ({ page, context }) => {
    const { world, api } = boards();
    await serve(context, api);
    if (nav === "without") await withoutNavigation(page);
    await open(page, heldOf("overview", null));
    await expect.poll(() => params(page).get("dv")).toBe("5");
    await expect(page.getByTestId("version")).toHaveText("Version 5, held, with version 2 of the project");
    world.write("standin", "overview", dashboard("standin", "Another's"), "editor-b");
    // The same link again, in an entry of its own whose state was copied from this one.
    await copyInto(page, heldOf("overview", null));
    await expect.poll(() => params(page).get("dv")).toBe("6");
    await expect(page.getByTestId("dashboard")).toHaveText("Another's");
    expect(await violations(page)).toEqual([]);
  });

  // Not reported: a restore is of the entry it began on, and an entry another hand pushed at the
  // same address with the marks copied is not that entry, though it names the same board.
  test(`a restore begun on one entry does not settle an entry pushed at the same address with its marks copied: ${nav} the Navigation API`, async ({ page, context }) => {
    const gate = held();
    const { world, api } = boards({}, async (url) => {
      if (url.pathname === `${VERSIONS}/3/restore`) await gate.until;
      return undefined;
    });
    await serve(context, api);
    if (nav === "without") await withoutNavigation(page);
    await open(page, heldOf("overview", 3));
    await expect(page.getByTestId("version")).toHaveText("Version 3, held, with version 2 of the project");
    await button(page, "History").click();
    await row(page, 3).getByRole("button", { name: "Restore" }).click();
    await expect.poll(() => restores(world, DOC).length).toBe(1);
    const here = new URL(page.url()).search;
    await copyInto(page, here);
    gate.letGo();
    await expect.poll(() => world.head("standin", "overview").version).toBe(6n);
    await page.waitForTimeout(400);
    expect(new URL(page.url()).search).toBe(here);
    await expect(live(page)).toHaveText("");
    expect(gets(world, DOC).length).toBeGreaterThan(0);
    expect(await violations(page)).toEqual([]);
  });
}

/** An entry pushed by another hand at an address, carrying marks the page wrote for another entry, and the page told of it. */
async function pushWith(page: Page, state: unknown, at: string) {
  await page.evaluate(([s, a]) => {
    window.history.pushState(s, "", a);
    window.dispatchEvent(new PopStateEvent("popstate"));
  }, [state, at] as const);
}

for (const nav of ["with", "without"] as const) {
  // Part 5's #12: C pushed with the marks of A, the entry before B. Declined, the page went the
  // distance from A's place to B's, forward, past the end of history: the address stayed on C.
  test(`an entry pushed with an older entry's marks is another entry: declining it goes back to the draft, ${nav} the Navigation API`, async ({ page, context }) => {
    const { api } = boards({ dashboards: { standin: { overview: [MINE], other: [dashboard("standin", "Other")], third: [dashboard("standin", "Third")] } } });
    await serve(context, api);
    if (nav === "without") await withoutNavigation(page);
    await open(page, `${FOLLOWING}&dash=other&range=1h`);
    await expect(page.locator(".board")).toContainText("This dashboard has no panels yet");
    const a = await page.evaluate(() => window.history.state as unknown);
    await page.getByTestId("dashboard").click();
    await page.getByRole("link", { name: /^Mine/ }).click();
    await expect(panel(page, "mine")).toHaveAttribute("data-drawn", "yes");
    const b = `${FOLLOWING}&range=1h`;
    await expect.poll(() => new URL(page.url()).search).toBe(b);
    await draftOn(page, "mine");
    const box = dialogs(page);
    await pushWith(page, a, `${FOLLOWING}&dash=third&range=1h`);
    await expect.poll(() => box.asked).toEqual(["Leave without saving your changes to Mine?"]);
    await expect.poll(() => new URL(page.url()).search).toBe(b);
    await expect(panel(page, "mine").locator(".panel-head h2")).toHaveText("Not saved");
    // C is still B's Forward, and A its Back: each declined, the page stays on B.
    await page.evaluate(() => window.history.forward());
    await expect.poll(() => box.asked.length).toBe(2);
    await page.waitForTimeout(300);
    expect(new URL(page.url()).search).toBe(b);
    await page.evaluate(() => window.history.back());
    await expect.poll(() => box.asked.length).toBe(3);
    await page.waitForTimeout(300);
    expect(new URL(page.url()).search).toBe(b);
    await expect(panel(page, "mine").locator(".panel-head h2")).toHaveText("Not saved");
    expect(await violations(page)).toEqual([]);
  });

  // Not reported: the marks of an entry history no longer has (B, left by Back and replaced by D),
  // pushed again at B's own address, name D's place in history. Declined, the page took C for an
  // entry at its own place and went nowhere: the address stayed on C.
  test(`an entry pushed with the marks of an entry history let go is another entry: declining it goes back to the draft, ${nav} the Navigation API`, async ({ page, context }) => {
    const { api } = boards({ dashboards: { standin: { overview: [MINE], other: [dashboard("standin", "Other")], third: [dashboard("standin", "Third")] } } });
    await serve(context, api);
    if (nav === "without") await withoutNavigation(page);
    await open(page, `${FOLLOWING}&dash=other&range=1h`);
    await expect(page.locator(".board")).toContainText("This dashboard has no panels yet");
    await page.getByTestId("dashboard").click();
    await page.getByRole("link", { name: "Third" }).click();
    await expect.poll(() => new URL(page.url()).search).toBe(`${FOLLOWING}&dash=third&range=1h`);
    const b = await page.evaluate(() => window.history.state as unknown);
    await page.goBack();
    await expect(page.getByTestId("dashboard")).toHaveText("Other");
    await page.getByTestId("dashboard").click();
    await page.getByRole("link", { name: /^Mine/ }).click();
    await expect(panel(page, "mine")).toHaveAttribute("data-drawn", "yes");
    const d = `${FOLLOWING}&range=1h`;
    await expect.poll(() => new URL(page.url()).search).toBe(d);
    await draftOn(page, "mine");
    const box = dialogs(page);
    await pushWith(page, b, `${FOLLOWING}&dash=third&range=1h`);
    await expect.poll(() => box.asked).toEqual(["Leave without saving your changes to Mine?"]);
    await expect.poll(() => new URL(page.url()).search).toBe(d);
    await expect(panel(page, "mine").locator(".panel-head h2")).toHaveText("Not saved");
    expect(await violations(page)).toEqual([]);
  });
}

// ---- Rule 1: a draft is pinned, and the landing is no slug until it is read. ----

/** Version 3 of standin's project: its landing is now `first`. */
function landingMoves(world: BoardWorld) {
  const kept = world.projects.get("standin")!;
  const doc = JSON.parse(kept[kept.length - 1].text) as { landing: string };
  world.change("standin", `${JSON.stringify({ ...doc, landing: "first" }, null, 2)}\n`, "editor-b");
}

/** Every dialog's words, each answered as `accept` says when it is asked. */
function dialogs(page: Page) {
  const box = { asked: [] as string[], accept: false };
  page.on("dialog", (d) => {
    box.asked.push(d.message());
    void (box.accept ? d.accept() : d.dismiss());
  });
  return box;
}

/** The project's reads at version 3 held until let go: the page's clock says 3 is current, and nothing at 3 has been read. */
function heldAtThree() {
  const gate = held();
  let asked = 0;
  const also = async (url: URL) => {
    if (url.pathname === "/v1/projects/standin" && url.searchParams.get("version") === "3") {
      asked++;
      await gate.until;
    }
    return undefined;
  };
  return { gate, also, asked: () => asked };
}

/** A following draft of overview, named, while it is the landing (version 2 of the project); then the clock says version 3, whose landing is `first`, and its reads are held. */
async function namedDraftUnderNewLanding(page: Page, context: BrowserContext, start: "named" | "landing first") {
  const three = heldAtThree();
  const { world, api } = boards({ dashboards: { standin: { overview: [MINE] } } }, three.also);
  await serve(context, api);
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  if (start === "named") await open(page, `${FOLLOWING}&dash=overview`);
  else {
    await open(page, FOLLOWING);
    await expect(panel(page, "mine")).toHaveAttribute("data-drawn", "yes");
    // A link that names it, followed in this tab.
    await page.evaluate((s) => {
      window.history.pushState(null, "", s);
      window.dispatchEvent(new PopStateEvent("popstate"));
    }, `${FOLLOWING}&dash=overview`);
    await expect.poll(() => params(page).get("dash")).toBe("overview");
  }
  await expect(panel(page, "mine")).toHaveAttribute("data-drawn", "yes");
  await draftOn(page, "mine");
  landingMoves(world);
  await page.clock.fastForward(30_000);
  await expect.poll(() => three.asked()).toBeGreaterThan(0);
  return { world, three };
}

test("the unnamed landing chosen from a draft of the dashboard named is another board when the clock has moved to a version not yet read", async ({ page, context }) => {
  const { world, three } = await namedDraftUnderNewLanding(page, context, "named");
  const box = dialogs(page);
  await page.getByTestId("project").click();
  await page.getByRole("navigation", { name: "Projects" }).getByRole("link", { name: "standin" }).click();
  await expect.poll(() => box.asked).toEqual(["Leave without saving your changes to Mine?"]);
  expect(params(page).get("dash")).toBe("overview");
  await expect(panel(page, "mine").locator(".panel-head h2")).toHaveText("Not saved");
  // Accepted: the landing is `first`, and no draft of overview is on it.
  box.accept = true;
  await page.getByTestId("project").click();
  await page.getByRole("navigation", { name: "Projects" }).getByRole("link", { name: "standin" }).click();
  await expect.poll(() => box.asked.length).toBe(2);
  three.gate.letGo();
  await expect(page.getByTestId("dashboard")).toHaveText("The first landing");
  await expect(page.locator(".board-draft")).toHaveCount(0);
  await expect(button(page, "Save")).toHaveCount(0);
  expect(world.of(DOC).filter((a) => a.method === "PUT")).toEqual([]);
  expect(await violations(page)).toEqual([]);
});

// Not reported: Back to an entry of the unnamed landing is the same question as choosing it.
test("Back from a draft of the dashboard named to the unnamed landing asks when the clock has moved to a version not yet read", async ({ page, context }) => {
  await namedDraftUnderNewLanding(page, context, "landing first");
  const box = dialogs(page);
  await page.evaluate(() => window.history.back());
  await expect.poll(() => box.asked).toEqual(["Leave without saving your changes to Mine?"]);
  await expect.poll(() => params(page).get("dash")).toBe("overview");
  await expect(panel(page, "mine").locator(".panel-head h2")).toHaveText("Not saved");
  expect(await violations(page)).toEqual([]);
});

// Section 2: the base a save made is the held page's, and staying is the same entry alone.
test("a save from a held page, stored with an edit made since, holds the page on the version it made, and opening the old one asks", async ({ page, context }) => {
  // A 412 marks the held version stale and leaves the edit unsaved.
  let hold: ReturnType<typeof held> | null = null;
  const { world, api } = boards({ dashboards: { standin: { overview: [MINE] } } }, async (url, request) => {
    if (url.pathname === DOC && request.method() === "PUT" && hold) await hold.until;
    return undefined;
  });
  await serve(context, api);
  await open(page, heldOf("overview", 1));
  await expect(button(page, "Edit")).toBeEnabled();
  await draftOn(page, "mine", "Mine, held");
  await expect(button(page, "Save")).toBeVisible();
  hold = held();
  await button(page, "Save").click();
  await expect.poll(() => world.of(DOC).filter((a) => a.method === "PUT").length).toBe(1);
  // An edit while it flies.
  await panel(page, "mine").locator(".panel-grip").click();
  await editor(page).getByLabel("Title").fill("Later");
  await page.keyboard.press("Escape");
  hold.letGo();
  hold = null;
  await expect.poll(() => world.head("standin", "overview").version).toBe(2n);
  // Held on version 2, the draft's base now, and Save is offered for the edit made since.
  await expect.poll(() => params(page).get("dv")).toBe("2");
  await expect(page.getByTestId("version")).toHaveText("Version 2, held, with version 2 of the project");
  await expect(button(page, "Save")).toBeVisible();
  // Version 1, opened from the history, is another board than the draft's.
  const box = dialogs(page);
  await button(page, "History").click();
  await row(page, 1).getByRole("button", { name: "Open version 1" }).click();
  await expect.poll(() => box.asked).toEqual(["Leave without saving your changes to Mine?"]);
  expect(params(page).get("dv")).toBe("2");
  expect(await violations(page)).toEqual([]);
});

// ---- Rule 3: what comes back is taken only by what asked for it, while it is current. ----

/** The head's read (the history's newest row) held while `hold` says so. */
function headHeld() {
  const gate = held();
  const box = { hold: false };
  const also = async (url: URL) => {
    if (box.hold && url.pathname === VERSIONS && url.searchParams.get("limit") === "1" && !url.searchParams.has("before")) await gate.until;
    return undefined;
  };
  return { gate, box, also };
}

// The head is verified for one visit.
test("a held version opened again in an entry of its own is verified again: another's save meanwhile makes it old", async ({ page, context }) => {
  const { world, api } = boards();
  await serve(context, api);
  await open(page, heldOf("overview", 5));
  await expect(button(page, "Edit")).toBeEnabled();
  world.write("standin", "overview", dashboard("standin", "Another's"), "editor-b");
  await button(page, "History").click();
  await row(page, 5).getByRole("button", { name: "Open version 5" }).click();
  await expect(page.locator(".board-said")).toContainText("Version 5 of 6");
  for (const name of ["Edit", "{ } JSON", "+ Panel"]) await expect(button(page, name)).toBeDisabled();
  expect(await violations(page)).toEqual([]);
});

test("Save again is not sent while the held version is not known to be the newest, and no edit is made meanwhile", async ({ page, context }) => {
  const head = headHeld();
  const { world, api } = boards({ dashboards: { standin: { overview: [MINE] } } }, head.also);
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "mine")).toHaveAttribute("data-drawn", "yes");
  await draftOn(page, "mine");
  await expect(button(page, "Save")).toBeVisible();
  world.busy = true;
  await button(page, "Save").click();
  const actions = page.locator(".board-live-actions");
  await expect(actions.getByRole("button", { name: "Save again" })).toBeVisible();
  world.busy = false;
  world.write("standin", "overview", dashboard("standin", "Another's"), "editor-b");
  // Held where it is: version 1, its head not yet read.
  head.box.hold = true;
  await button(page, "Follow").click();
  await expect(page.getByTestId("version")).toHaveText("Version 1, held, with version 2 of the project");
  const puts = () => world.of(DOC).filter((a) => a.method === "PUT").length;
  await actions.getByRole("button", { name: "Save again" }).click();
  await expect(live(page)).toHaveText("Version 1 is read only until it is known to be the newest: these changes are not sent.");
  // An edit in the side editor is not made either.
  await panel(page, "mine").locator(".panel-grip").click();
  await editor(page).getByLabel("Title").fill("Typed while it is read");
  await page.waitForTimeout(500);
  await expect(panel(page, "mine").locator(".panel-head h2")).toHaveText("Not saved");
  expect(puts()).toBe(1);
  head.gate.letGo();
  await expect(page.locator(".board-said")).toContainText("Version 1 of 2");
  await page.waitForTimeout(300);
  expect(puts()).toBe(1);
  await expect(button(page, "Save")).toHaveCount(0);
  expect(await violations(page)).toEqual([]);
});

/** A restore of version 3 that is stored at once, as version 6, and answered only when let go. */
function restoreStoredLate(world: () => BoardWorld) {
  const gate = held();
  const also = async (url: URL) => {
    if (url.pathname !== `${VERSIONS}/3/restore`) return undefined;
    const w = world();
    const made = w.write("standin", "overview", w.dashboards.get("standin")!.get("overview")![2].text, "editor-a", "restored version 3");
    await gate.until;
    return new Reply(200, { ETag: `"${made}"` }, json({ version: made }));
  };
  return { gate, also };
}

// A restore is of the board, the versions and the following or held page it began on.
for (const after of ["held there", "following"] as const) {
  test(`a restore that lands after a following page read another's later version, ${after}, changes nothing and says nothing`, async ({ page, context }) => {
    let w: BoardWorld | null = null;
    const late = restoreStoredLate(() => w!);
    const made = boards({}, late.also);
    w = made.world;
    await serve(context, made.api);
    await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
    await open(page, FOLLOWING);
    await expect(page.getByTestId("version")).toHaveText("Version 5");
    await button(page, "History").click();
    await row(page, 3).getByRole("button", { name: "Restore" }).click();
    await expect.poll(() => w!.head("standin", "overview").version).toBe(6n);
    w.write("standin", "overview", dashboard("standin", "Another's"), "editor-b");
    await page.clock.fastForward(30_000);
    await expect(page.getByTestId("version")).toHaveText("Version 7");
    if (after === "held there") {
      await button(page, "Follow").click();
      await expect.poll(() => params(page).get("dv")).toBe("7");
    }
    const here = new URL(page.url()).search;
    late.gate.letGo();
    await page.waitForTimeout(500);
    expect(new URL(page.url()).search).toBe(here);
    await expect(page.getByTestId("version")).toHaveText(after === "held there" ? "Version 7, held, with version 2 of the project" : "Version 7");
    await expect(live(page)).toHaveText("");
    expect(await violations(page)).toEqual([]);
  });
}

// Not reported: a removal's answer is of the page it was asked on.
test("a removal that lands after the page moved to another dashboard opens no landing and says nothing", async ({ page, context }) => {
  const NIGHT = "/v1/projects/standin/dashboards/night";
  const gate = held();
  const { world, api } = boards({ dashboards: { standin: { overview: [MINE], night: [dashboard("standin", "Night jobs")] } } }, async (url, request) => {
    if (url.pathname === NIGHT && request.method() === "DELETE") await gate.until;
    return undefined;
  });
  await serve(context, api);
  await open(page, `${FOLLOWING}&dash=night`);
  await expect(page.getByTestId("version")).toHaveText("Version 1");
  await page.getByTestId("dashboard").click();
  await button(page, "Remove this dashboard").click();
  await button(page, "Remove it").click();
  await expect.poll(() => world.of(NIGHT).filter((a) => a.method === "DELETE").length).toBe(1);
  // Another dashboard, by a link followed in this tab, while the removal flies.
  await page.evaluate((s) => {
    window.history.pushState(null, "", s);
    window.dispatchEvent(new PopStateEvent("popstate"));
  }, `${FOLLOWING}&dash=overview&range=1h`);
  await expect(panel(page, "mine")).toHaveAttribute("data-drawn", "yes");
  gate.letGo();
  await expect.poll(() => world.head("standin", "night").removed).toBe(true);
  await page.waitForTimeout(400);
  expect(new URL(page.url()).search).toBe(`${FOLLOWING}&dash=overview&range=1h`);
  await expect(live(page)).toHaveText("");
  expect(await violations(page)).toEqual([]);
});

// A conflict's notice is of the save that met it.
test("a conflict's notice read late is not put back once a later save has begun", async ({ page, context }) => {
  const meta = held();
  let hold: ReturnType<typeof held> | null = null;
  let metaAsked = false;
  const { world, api } = boards({ dashboards: { standin: { overview: [MINE] } } }, async (url, request) => {
    if (url.pathname === VERSIONS && url.searchParams.get("before") === "3" && !metaAsked) {
      metaAsked = true;
      await meta.until;
    }
    if (url.pathname === DOC && request.method() === "PUT" && hold) await hold.until;
    return undefined;
  });
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "mine")).toHaveAttribute("data-drawn", "yes");
  await draftOn(page, "mine");
  await expect(button(page, "Save")).toBeVisible();
  const puts = () => world.of(DOC).filter((a) => a.method === "PUT").length;
  world.write("standin", "overview", dashboard("standin", "Another's"), "editor-b");
  await button(page, "Save").click();
  // Its 412 names version 2; who saved it is being read.
  await expect.poll(() => metaAsked).toBe(true);
  world.write("standin", "overview", dashboard("standin", "Another's again"), "editor-b");
  await button(page, "Save").click();
  const actions = page.locator(".board-live-actions");
  await expect(actions.getByRole("button", { name: "Save mine over it" })).toBeVisible();
  await expect(live(page)).toContainText("Version 3 was saved after you began");
  hold = held();
  await actions.getByRole("button", { name: "Save mine over it" }).click();
  await expect.poll(puts).toBe(3);
  // The first notice's read lands while the overwrite flies: nothing of it is shown.
  meta.letGo();
  await page.waitForTimeout(400);
  await expect(actions.getByRole("button")).toHaveCount(0);
  await expect(live(page)).not.toContainText("Version 2");
  hold.letGo();
  await expect(live(page)).toHaveText("Saved as version 4");
  expect(await violations(page)).toEqual([]);
});

// A refusal is of the project version it was made against.
test("a save the server refused against one project version is offered again once the page reads a newer one", async ({ page, context }) => {
  const { world, api } = boards({ dashboards: { standin: { overview: [MINE] } } });
  // Version 3 of the project has no requests_total; versions 2 and 4 have.
  world.check = (_text, _project, version) => (version === 3n ? [{ at: "/panels/0/queries/0/name", why: "no metric requests_total in this version of the project" }] : []);
  await serve(context, api);
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await open(page, FOLLOWING);
  await expect(panel(page, "mine")).toHaveAttribute("data-drawn", "yes");
  await draftOn(page, "mine", "Saved at last");
  await expect(button(page, "Save")).toBeVisible();
  const again = () => {
    const kept = world.projects.get("standin")!;
    world.change("standin", kept[kept.length - 1].text, "editor-b");
  };
  const reads = (v: string) => world.of("/v1/projects/standin").some((a) => a.url.searchParams.get("version") === v);
  again();
  await page.clock.fastForward(30_000);
  await expect.poll(() => reads("3")).toBe(true);
  await button(page, "Save").click();
  await expect(live(page)).toContainText("Not saved: the server checks a save against the project as it is now");
  await expect(button(page, "Save")).toHaveCount(0);
  // Version 4 has the metric again: the same revision is offered, and stored.
  again();
  await page.clock.fastForward(30_000);
  await expect.poll(() => reads("4")).toBe(true);
  await expect(button(page, "Save")).toBeVisible();
  await button(page, "Save").click();
  await expect(live(page)).toHaveText("Saved as version 2");
  expect(await violations(page)).toEqual([]);
});

// A text is read once for all of its problems.
test("the problems of a restore refused at fifty places are placed by one reading of its text", () => {
  const panels = Array.from({ length: 1800 }, (_, i) => ({ id: `p${i}`, type: "stat", title: `Panel ${i} ${"x".repeat(400)}`, grid: { x: 0, y: i * 4, w: 6, h: 4 }, queries: [{ id: "a", kind: "app-series", name: "requests_total", fn: "rate" }] }));
  const text = `${JSON.stringify({ schema: "infrensic.dashboard/1", title: "Large", project: "standin", panels })}\n`;
  expect(text.length).toBeGreaterThan(900_000);
  const problems = Array.from({ length: 50 }, (_, i) => ({ at: `/panels/${i * 30}/grid/w`, why: "too wide" }));
  // Warmed, then timed: one place by itself, and fifty problems in words.
  placeOf(text, problems[0].at);
  let t = performance.now();
  placeOf(text, problems[1].at);
  const one = performance.now() - t;
  t = performance.now();
  const lines = problemLines(text, problems);
  const all = performance.now() - t;
  const at = placeOf(text, problems[49].at)!;
  expect(lines[49]).toBe(`Line 1, column ${at.column}: /panels/1470/grid/w: too wide`);
  expect(problemLines("not json", [{ at: "/panels/0", why: "w" }])).toEqual(["/panels/0: w"]);
  expect(all).toBeLessThan(one * 5 + 20);
});

// ---- Rule 4: what the page shows decides what an action means. ----

/** A following draft at version 2 of the project, then a refresh that reads version 3. */
async function draftUnderNewerProject(page: Page, context: BrowserContext) {
  const { world, api } = boards({ dashboards: { standin: { overview: [MINE] } } });
  await serve(context, api);
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await open(page, FOLLOWING);
  await expect(panel(page, "mine")).toHaveAttribute("data-drawn", "yes");
  await draftOn(page, "mine", "Mine, edited");
  await expect(button(page, "Save")).toBeVisible();
  const kept = world.projects.get("standin")!;
  world.change("standin", kept[kept.length - 1].text, "editor-b");
  await page.clock.fastForward(30_000);
  await expect.poll(() => world.of("/v1/check/dashboard").some((a) => a.url.searchParams.get("project_version") === "3")).toBe(true);
  return world;
}

// History's Open and the conflict's Open hold the page at the frame drawn, the draft's.
test("History's Open, under a draft of an earlier project version, holds the page at the draft's project version", async ({ page, context }) => {
  await draftUnderNewerProject(page, context);
  const box = dialogs(page);
  await button(page, "History").click();
  await row(page, 1).getByRole("button", { name: "Open version 1" }).click();
  await expect.poll(() => params(page).get("dv")).toBe("1");
  expect(params(page).get("pv")).toBe("2");
  expect(box.asked).toEqual([]);
  await expect(panel(page, "mine").locator(".panel-head h2")).toHaveText("Mine, edited");
  expect(await violations(page)).toEqual([]);
});

test("the conflict's Open, under a draft of an earlier project version, holds the page at the draft's project version", async ({ page, context }) => {
  const world = await draftUnderNewerProject(page, context);
  world.write("standin", "overview", dashboard("standin", "Another's", [stat("mine", { x: 0, y: 0, w: 6, h: 4 }, { title: "Theirs" })]), "editor-b");
  await button(page, "Save").click();
  const box = dialogs(page);
  box.accept = true;
  await page.locator(".board-live-actions").getByRole("button", { name: "Open version 2" }).click();
  await expect.poll(() => params(page).get("dv")).toBe("2");
  expect(params(page).get("pv")).toBe("2");
  expect(await violations(page)).toEqual([]);
});

// Stale chart interaction: a chart's actions are of the board, project version and revision it drew.
const lines = (id: string) => ({ id, type: "timeseries", title: id, grid: { x: 0, y: 0, w: 12, h: 6 }, options: { unit: "req/s" }, queries: [{ id: "q", kind: "app-series", name: "requests_total", fn: "rate", by: ["label.status_code"] }] });
const heldBoard = (dash: string, from: bigint, to: bigint) => `?view=board&project=standin&dash=${dash}&dv=1&pv=2&from=${from}&to=${to}&v=${to}&k=7`;

/** A held board `click` with a chart, then another held board `overview` with a chart of the same panel id at a range half an hour earlier, opened while its series are held: the first board's chart is kept. */
async function chartKeptWhileAnotherOpens(page: Page, context: BrowserContext) {
  const [from, to] = [V - HOUR, V];
  const [bFrom, bTo] = [from - HOUR / 2n, to - HOUR / 2n];
  const gate = held();
  const { world, api } = boards({ dashboards: { standin: { overview: [dashboard("standin", "Board B", [lines("a")])], click: [dashboard("standin", "Board A", [lines("a")])] } } }, async (url) => {
    if (url.pathname !== "/v1/app/series") return undefined;
    if (url.searchParams.get("from") === String(bFrom)) await gate.until;
    return seriesAnswer(url, [{ labels: { "label.status_code": "200" }, value: () => 2 }]);
  });
  await serve(context, api);
  await open(page, heldBoard("click", from, to));
  await expect(panel(page, "a")).toHaveAttribute("data-drawn", "yes");
  const b = heldBoard("overview", bFrom, bTo);
  await page.evaluate((s) => {
    window.history.pushState(null, "", s);
    window.dispatchEvent(new PopStateEvent("popstate"));
  }, b);
  await expect(page.getByTestId("dashboard")).toHaveText("Board B");
  await expect.poll(() => world.of("/v1/app/series").some((a) => a.url.searchParams.get("from") === String(bFrom))).toBe(true);
  const figure = panel(page, "a").locator("figure.chart");
  const [left, top, right] = (await figure.getAttribute("data-plot"))!.split(",").map(Number);
  const box = (await figure.locator("canvas").first().boundingBox())!;
  return { b, gate, left, top, right, box };
}

test("a click on a chart kept from the board before, once another board's document is open, changes no address", async ({ page, context }) => {
  const { b, gate, left, top, right, box } = await chartKeptWhileAnotherOpens(page, context);
  await page.mouse.click(box.x + left + (right - left) / 4, box.y + top + 10);
  await page.waitForTimeout(200);
  expect(new URL(page.url()).search).toBe(b);
  gate.letGo();
  await expect(panel(page, "a")).toHaveAttribute("data-drawn", "yes");
  expect(await violations(page)).toEqual([]);
});

// Not reported: a range dragged on that chart is as much its own as a click.
test("a range dragged on a chart kept from the board before, once another board's document is open, changes no address", async ({ page, context }) => {
  const { b, gate, left, top, box } = await chartKeptWhileAnotherOpens(page, context);
  await page.mouse.move(box.x + left + 40, box.y + top + 20);
  await page.mouse.down();
  for (let i = 1; i <= 10; i++) await page.mouse.move(box.x + left + 40 + i * 30, box.y + top + 20);
  await page.mouse.up();
  await page.waitForTimeout(200);
  expect(new URL(page.url()).search).toBe(b);
  gate.letGo();
  await expect(panel(page, "a")).toHaveAttribute("data-drawn", "yes");
  expect(await violations(page)).toEqual([]);
});

/** A held board whose chart reads `$route`, drawn at /a; then /b chosen while its series are held: the chart drawn at /a is kept. */
async function chartKeptWhileAVariableChanges(page: Page, context: BrowserContext) {
  const gate = held();
  const chart = { ...lines("a"), queries: [{ id: "q", kind: "app-series", name: "requests_total", fn: "rate", by: ["label.status_code"], where: ["label.route=$route"] }] };
  const doc = dashboard("standin", "By route", [chart], { variables: [{ name: "route", default: "/a", query: { kind: "label-values", metric: "requests_total", label: "route" } }] });
  const { api } = boards({ dashboards: { standin: { overview: [doc] } } }, async (url) => {
    if (url.pathname === "/v1/app/metrics/values") return { k: BigInt(url.searchParams.get("k")!), from: BigInt(url.searchParams.get("from")!), to: BigInt(url.searchParams.get("to")!), metric: "requests_total", label: "route", values: [{ value: "/a", streams: 1 }, { value: "/b", streams: 1 }], truncated: false, project: { name: "standin", version: 2n } };
    if (url.pathname !== "/v1/app/series") return undefined;
    if (url.searchParams.getAll("where").includes("label.route=/b")) await gate.until;
    return seriesAnswer(url, [{ labels: { "label.status_code": "200" }, value: () => 2 }]);
  });
  await serve(context, api);
  const at = heldBoard("overview", V - HOUR, V);
  await open(page, at);
  await expect(panel(page, "a")).toHaveAttribute("data-drawn", "yes");
  await page.getByTestId("variable-route").click();
  await page.getByRole("group", { name: "Values of route" }).getByRole("button", { name: "/b", exact: true }).click();
  await expect.poll(() => params(page).get("var.route")).toBe("/b");
  // The chart drawn at /a stays, while /b's series are held.
  await expect(panel(page, "a")).not.toHaveAttribute("data-drawn", "yes");
  await expect(panel(page, "a").locator("figure.chart canvas").first()).toBeVisible();
  const now = new URL(page.url()).search;
  const figure = panel(page, "a").locator("figure.chart");
  const [left, top, right] = (await figure.getAttribute("data-plot"))!.split(",").map(Number);
  const box = (await figure.locator("canvas").first().boundingBox())!;
  return { now, gate, left, top, right, box };
}

// Part 5's stale chart: the frame guard compared the board and the revision a chart drew, not the
// variables it was asked with. A click on the chart drawn at /a held the page at its point, at /b.
test("a click on a chart kept from before a variable changed changes no address", async ({ page, context }) => {
  const { now, gate, left, top, right, box } = await chartKeptWhileAVariableChanges(page, context);
  await page.mouse.click(box.x + left + (right - left) / 4, box.y + top + 10);
  await page.waitForTimeout(200);
  expect(new URL(page.url()).search).toBe(now);
  // Drawn at /b, the same click is the chart's own: it moves V.
  gate.letGo();
  await expect(panel(page, "a")).toHaveAttribute("data-drawn", "yes");
  await page.mouse.click(box.x + left + (right - left) / 4, box.y + top + 10);
  await expect.poll(() => params(page).get("v")).not.toBe(String(V));
  expect(params(page).get("var.route")).toBe("/b");
  expect(await violations(page)).toEqual([]);
});

// Not reported: a range dragged on that chart is as much its own as a click.
test("a range dragged on a chart kept from before a variable changed changes no address", async ({ page, context }) => {
  const { now, gate, left, top, box } = await chartKeptWhileAVariableChanges(page, context);
  await page.mouse.move(box.x + left + 40, box.y + top + 20);
  await page.mouse.down();
  for (let i = 1; i <= 10; i++) await page.mouse.move(box.x + left + 40 + i * 30, box.y + top + 20);
  await page.mouse.up();
  await page.waitForTimeout(200);
  expect(new URL(page.url()).search).toBe(now);
  gate.letGo();
  await expect(panel(page, "a")).toHaveAttribute("data-drawn", "yes");
  expect(await violations(page)).toEqual([]);
});

// Section 2, Arrange: it lays out the drawing shown, and writes only where that drawing is the draft's newest revision.
test("Arrange on a drawing of an earlier revision writes nothing into the newest, though it keeps the type and every part", async ({ page, context }) => {
  const gate: { now: ReturnType<typeof held> | null } = { now: null };
  const drawing = (options: unknown) => ({ id: "flow", type: "living-drawing", title: "Drawing", grid: { x: 0, y: 0, w: 24, h: 10 }, options, queries: [] });
  const parts = (n: string) => ({ id: n, workload: { authority: "cluster:lab", kind: "K8s", namespace: "shop", name: n } });
  const { world, api } = boards(
    {
      projects: { standin: [`${JSON.stringify({ schema: "infrensic.project/1", name: "standin", title: "Stand-in", parts: [parts("a"), parts("b")], landing: "overview" }, null, 2)}\n`] },
      dashboards: { standin: { overview: [dashboard("standin", "Drawing", [drawing({ parts: [{ part: "a", x: 0, y: 0 }, { part: "b", x: 400, y: 0 }], edges: [{ from_part: "a", to_part: "b" }] })])] } },
    },
    async (url) => {
      if (url.pathname === "/v1/check/dashboard" && gate.now) await gate.now.until;
      return undefined;
    },
  );
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(page.locator(`.board-grid [data-panel="flow"]`)).toHaveAttribute("data-drawn", "yes");
  await button(page, "Edit").click();
  await button(page, "{ } JSON").click();
  const text = page.getByRole("textbox", { name: "The dashboard's JSON" });
  // The same type and parts, an edge the other way, and a at 700: its check held.
  gate.now = held();
  const typed = dashboard("standin", "Drawing", [drawing({ parts: [{ part: "a", x: 700, y: 0 }, { part: "b", x: 400, y: 0 }], edges: [{ from_part: "b", to_part: "a" }] })]);
  await text.fill(typed);
  const arrange = page.locator(`.board-grid [data-panel="flow"]`).getByRole("button", { name: "Arrange" });
  await arrange.click();
  await expect(arrange).toBeEnabled();
  await page.waitForTimeout(400);
  expect(await text.inputValue()).toBe(typed);
  gate.now.letGo();
  expect(world.of(DOC).filter((a) => a.method === "PUT")).toEqual([]);
  expect(await violations(page)).toEqual([]);
});

// A draft of the unnamed landing is pinned to the slug it resolved to, and History and
// the menu's removal are of the board drawn.
const FIRST = "/v1/projects/standin/dashboards/first";
/** A following draft of the unnamed landing overview (two versions); then version 3 of the project makes `first` (three versions) the landing, and a refresh reads it. */
async function landingDraftUnderNewLanding(page: Page, context: BrowserContext) {
  const { world, api } = boards({ dashboards: { standin: { overview: [dashboard("standin", "Mine, first"), MINE], first: [dashboard("standin", "First one"), dashboard("standin", "First two"), dashboard("standin", "First three")] } } });
  await serve(context, api);
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await open(page, FOLLOWING);
  await expect(panel(page, "mine")).toHaveAttribute("data-drawn", "yes");
  await draftOn(page, "mine");
  landingMoves(world);
  await page.clock.fastForward(30_000);
  await expect.poll(() => world.of("/v1/now").length).toBeGreaterThan(1);
  await page.waitForTimeout(300);
  await expect(panel(page, "mine").locator(".panel-head h2")).toHaveText("Not saved");
  return world;
}

test("History of a draft of the unnamed landing, once another dashboard is the landing, restores the draft's dashboard", async ({ page, context }) => {
  const world = await landingDraftUnderNewLanding(page, context);
  await button(page, "History").click();
  await expect(history(page)).toContainText("History of Mine");
  await row(page, 1).getByRole("button", { name: "Restore version 1" }).click();
  await expect.poll(() => world.asked.filter((a) => a.method === "POST" && a.url.pathname.includes("/versions/")).length).toBe(1);
  const posted = world.asked.find((a) => a.method === "POST" && a.url.pathname.includes("/versions/"))!;
  expect(posted.url.pathname).toBe(`${VERSIONS}/1/restore`);
  expect(posted.headers["if-match"]).toBe('"2"');
  expect(restores(world, FIRST)).toEqual([]);
  expect(await violations(page)).toEqual([]);
});

// Not reported: the menu's removal, in the same state, is of the draft's dashboard too.
test("Remove this dashboard, from a draft of the unnamed landing once another is the landing, names the draft's dashboard", async ({ page, context }) => {
  const world = await landingDraftUnderNewLanding(page, context);
  await page.getByTestId("dashboard").click();
  await button(page, "Remove this dashboard").click();
  await expect(page.locator(".menu")).toContainText("Remove Mine? Version 2 is the one removed.");
  await button(page, "Remove it").click();
  await expect.poll(() => world.asked.filter((a) => a.method === "DELETE").length).toBe(1);
  const removed = world.asked.find((a) => a.method === "DELETE")!;
  expect([removed.url.pathname, removed.headers["if-match"]]).toEqual([DOC, '"2"']);
  expect(await violations(page)).toEqual([]);
});

// A write whose outcome is not known keeps what it sent until the stored head says.
/** A world whose first PUT of overview is held, then stored or not as `stores` says, and answered by no HTTP answer at all. */
function putLost(stores: boolean) {
  const gate = held();
  let w: BoardWorld | null = null;
  let first = true;
  const made = boards({ dashboards: { standin: { overview: [MINE] } } }, async (url, request) => {
    if (url.pathname !== DOC || request.method() !== "PUT" || !first) return undefined;
    first = false;
    await gate.until;
    if (stores) w!.write("standin", "overview", request.postData() ?? "", "editor-a");
    return new Gone();
  });
  w = made.world;
  return { gate, world: made.world, api: made.api };
}

/** Whether closing the tab now would be asked about: the page's beforeunload refuses it. */
const unloadAsks = (page: Page) =>
  page.evaluate(() => {
    const e = new Event("beforeunload", { cancelable: true });
    window.dispatchEvent(e);
    return e.defaultPrevented;
  });

async function saveBThenBack(page: Page, context: BrowserContext, lost: ReturnType<typeof putLost>) {
  await serve(context, lost.api);
  await open(page, FOLLOWING);
  await expect(panel(page, "mine")).toHaveAttribute("data-drawn", "yes");
  await draftOn(page, "mine", "B");
  await expect(button(page, "Save")).toBeVisible();
  await button(page, "Save").click();
  await expect.poll(() => lost.world.of(DOC).filter((a) => a.method === "PUT").length).toBe(1);
  // Back to the base's own title while the PUT flies.
  await panel(page, "mine").locator(".panel-grip").click();
  await editor(page).getByLabel("Title").fill("Mine");
  await page.keyboard.press("Escape");
  lost.gate.letGo();
}

test("a save stored by the server whose answer is lost moves the draft's base to it, and the edit made since is kept against it", async ({ page, context }) => {
  const lost = putLost(true);
  await saveBThenBack(page, context, lost);
  await expect.poll(() => lost.world.head("standin", "overview").version).toBe(2n);
  await expect(page.locator(".board-draft")).toHaveText("Changes not saved, made from version 2");
  await expect(panel(page, "mine").locator(".panel-head h2")).toHaveText("Mine");
  expect(await unloadAsks(page)).toBe(true);
  // Leaving asks: the edit back to "Mine" is a change against version 2, which says B.
  const box = dialogs(page);
  await page.getByTestId("dashboard").click();
  await page.getByRole("link", { name: /^Flow check/ }).click();
  await expect.poll(() => box.asked).toEqual(["Leave without saving your changes to Mine?"]);
  await expect(button(page, "Save")).toBeVisible();
  expect(await violations(page)).toEqual([]);
});

test("a save the server did not store, whose answer is lost, is as if it was not sent, and says so", async ({ page, context }) => {
  const lost = putLost(false);
  await saveBThenBack(page, context, lost);
  await expect(live(page)).toHaveText("The server did not answer this save, and it has not stored it: your changes are kept here.");
  expect(lost.world.head("standin", "overview").version).toBe(1n);
  await expect(page.locator(".board-draft")).toHaveText("Nothing to save");
  expect(await violations(page)).toEqual([]);
});

// A revision's name is its draft's alone.
test("Arrange on a drawing kept from a discarded draft writes nothing into another draft's revision of the same number", async ({ page, context }) => {
  const hold: { now: ReturnType<typeof held> | null } = { now: null };
  const drawing = (options: unknown) => ({ id: "flow", type: "living-drawing", title: "Drawing", grid: { x: 0, y: 0, w: 24, h: 10 }, options, queries: [] });
  const part = (n: string) => ({ id: n, workload: { authority: "cluster:lab", kind: "K8s", namespace: "shop", name: n } });
  const { world, api } = boards(
    {
      projects: { standin: [`${JSON.stringify({ schema: "infrensic.project/1", name: "standin", title: "Stand-in", parts: [part("a"), part("b")], landing: "overview" }, null, 2)}\n`] },
      dashboards: { standin: { overview: [dashboard("standin", "Drawing", [drawing({ parts: [{ part: "a", x: 0, y: 0 }, { part: "b", x: 400, y: 0 }], edges: [] })])] } },
    },
    async (url) => {
      // Once armed, every data question is held: what is drawn stays as it was.
      const data = !url.pathname.startsWith("/v1/projects") && !url.pathname.startsWith("/v1/check") && url.pathname !== "/v1/now";
      if (data && hold.now) await hold.now.until;
      return undefined;
    },
  );
  await serve(context, api);
  // Wide enough that the grid beside the JSON pane is never stacked: the drawing's cell stays mounted throughout.
  await page.setViewportSize({ width: 2200, height: 900 });
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await open(page, FOLLOWING);
  const flow = page.locator(`.board-grid [data-panel="flow"]`);
  await expect(flow).toHaveAttribute("data-drawn", "yes");
  await button(page, "Edit").click();
  await button(page, "{ } JSON").click();
  const text = page.getByRole("textbox", { name: "The dashboard's JSON" });
  // The first draft's revision 1: a to b, drawn.
  await text.fill(dashboard("standin", "Drawing", [drawing({ parts: [{ part: "a", x: 0, y: 0 }, { part: "b", x: 400, y: 0 }], edges: [{ from_part: "a", to_part: "b" }] })]));
  await expect(button(page, "Save")).toBeVisible();
  await expect(flow).toHaveAttribute("data-drawn", "yes");
  // From here every answer is held, and a refresh wants new ones: the first draft's drawing stays.
  hold.now = held();
  world.end += 1n;
  await page.clock.fastForward(30_000);
  await expect.poll(() => world.asked.some((q) => q.url.searchParams.get("k") === String(world.end))).toBe(true);
  await button(page, "Discard changes").click();
  await button(page, "Edit").click();
  await button(page, "{ } JSON").click();
  // The first draft's drawing is still the one shown.
  await expect(flow.getByRole("img", { name: "Edge from a to b" })).toBeVisible();
  // The second draft's revision 1: b to a, and a at 700. Its check passes.
  const typed = dashboard("standin", "Drawing", [drawing({ parts: [{ part: "a", x: 700, y: 0 }, { part: "b", x: 400, y: 0 }], edges: [{ from_part: "b", to_part: "a" }] })]);
  await text.fill(typed);
  await expect(button(page, "Save")).toBeVisible();
  await flow.getByRole("button", { name: "Arrange" }).click();
  await expect(flow.getByRole("button", { name: "Arrange" })).toBeEnabled();
  await page.waitForTimeout(400);
  expect(await text.inputValue()).toBe(typed);
  hold.now.letGo();
  expect(world.of(DOC).filter((a) => a.method === "PUT")).toEqual([]);
  expect(await violations(page)).toEqual([]);
});

// A 412 naming a newer version proves the held version old.
test("a held version a save's 412 has proved old takes no ordinary Save and no edit, though its head was read as the newest", async ({ page, context }) => {
  const { world, api } = boards({ dashboards: { standin: { overview: [MINE] } } });
  await serve(context, api);
  await open(page, heldOf("overview", 1));
  await expect(button(page, "Edit")).toBeEnabled();
  await draftOn(page, "mine", "Mine, held");
  world.write("standin", "overview", dashboard("standin", "Another's"), "editor-b");
  await expect(button(page, "Save")).toBeVisible();
  await button(page, "Save").click();
  await expect(page.locator(".board-live-actions").getByRole("button", { name: "Save mine over it" })).toBeVisible();
  await expect(button(page, "Save")).toHaveCount(0);
  await panel(page, "mine").locator(".panel-grip").click();
  await editor(page).getByLabel("Title").fill("Typed after the 412");
  await page.waitForTimeout(400);
  await expect(panel(page, "mine").locator(".panel-head h2")).toHaveText("Mine, held");
  expect(await violations(page)).toEqual([]);
});

// The draft's frame is the frame drawn while the board's own is not yet read.
test("History's Open, from a draft followed again while the newer project version opens, holds the page at the draft's project version", async ({ page, context }) => {
  const three = heldAtThree();
  const { world, api } = boards({ dashboards: { standin: { overview: [MINE] } } }, three.also);
  await serve(context, api);
  await open(page, heldOf("overview", 1));
  await expect(button(page, "Edit")).toBeEnabled();
  await draftOn(page, "mine", "Mine, held");
  const kept = world.projects.get("standin")!;
  world.change("standin", kept[kept.length - 1].text, "editor-b");
  await button(page, "Follow").click();
  await expect.poll(() => three.asked()).toBeGreaterThan(0);
  await expect(panel(page, "mine").locator(".panel-head h2")).toHaveText("Mine, held");
  const box = dialogs(page);
  await button(page, "History").click();
  await row(page, 1).getByRole("button", { name: "Open version 1" }).click();
  await expect.poll(() => params(page).get("dv")).toBe("1");
  expect(params(page).get("pv")).toBe("2");
  expect(box.asked).toEqual([]);
  expect(await violations(page)).toEqual([]);
});

// A restore is of the visit it began on: Back to its entry is another visit.
test("a restore that lands after the page went to Explore and Back to its entry changes nothing there", async ({ page, context }) => {
  const gate = held();
  const { world, api } = boards({}, async (url) => {
    if (url.pathname === `${VERSIONS}/3/restore`) await gate.until;
    return undefined;
  });
  await serve(context, api);
  await open(page, heldOf("overview", 5));
  await expect(page.getByTestId("version")).toHaveText("Version 5, held, with version 2 of the project");
  await button(page, "History").click();
  await row(page, 3).getByRole("button", { name: "Restore" }).click();
  await expect.poll(() => restores(world, DOC).length).toBe(1);
  await page.getByTestId("project").click();
  await page.getByRole("navigation", { name: "Explore" }).getByRole("link", { name: "Logs" }).click();
  await expect(page.getByRole("main", { name: "Logs" })).toBeVisible();
  await page.goBack();
  await expect(page.getByTestId("version")).toHaveText("Version 5, held, with version 2 of the project");
  const here = new URL(page.url()).search;
  gate.letGo();
  await expect.poll(() => world.head("standin", "overview").version).toBe(6n);
  await page.waitForTimeout(400);
  expect(new URL(page.url()).search).toBe(here);
  expect(await violations(page)).toEqual([]);
});

// A refusal is of the project version the save was sent against.
test("a save refused late, after the page read a newer project version, is offered again at that version", async ({ page, context }) => {
  const gate = held();
  const { world, api } = boards({ dashboards: { standin: { overview: [MINE] } } }, async (url, request) => {
    if (url.pathname !== DOC || request.method() !== "PUT") return undefined;
    await gate.until;
    return new Status(422, "the dashboard is not taken: 1 problem", { problems: [{ at: "/panels/0/queries/0/name", why: "no metric requests_total in version 2 of the project" }] });
  });
  await serve(context, api);
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await open(page, FOLLOWING);
  await expect(panel(page, "mine")).toHaveAttribute("data-drawn", "yes");
  await draftOn(page, "mine", "Saved at last");
  await button(page, "Save").click();
  await expect.poll(() => world.of(DOC).filter((a) => a.method === "PUT").length).toBe(1);
  // Version 3 is read while the refusal of the save sent against version 2 is held.
  const kept = world.projects.get("standin")!;
  world.change("standin", kept[kept.length - 1].text, "editor-b");
  await page.clock.fastForward(30_000);
  await expect.poll(() => world.of("/v1/projects/standin").some((a) => a.url.searchParams.get("version") === "3")).toBe(true);
  gate.letGo();
  await expect(live(page)).toContainText("Not saved");
  await expect(button(page, "Save")).toBeVisible();
  expect(await violations(page)).toEqual([]);
});

// Held overwrite settlement: the address settled is the entry the save was sent from.
test("a save over another's version, stored after its version was opened in an entry of its own, leaves that entry as it is", async ({ page, context }) => {
  let hold: ReturnType<typeof held> | null = null;
  const { world, api } = boards({ dashboards: { standin: { overview: [MINE] } } }, async (url, request) => {
    if (url.pathname === DOC && request.method() === "PUT" && hold) await hold.until;
    return undefined;
  });
  await serve(context, api);
  await open(page, heldOf("overview", 1));
  await expect(button(page, "Edit")).toBeEnabled();
  await draftOn(page, "mine", "Mine, held");
  world.write("standin", "overview", dashboard("standin", "Another's"), "editor-b");
  await expect(button(page, "Save")).toBeVisible();
  await button(page, "Save").click();
  const conflict = page.locator(".board-live-actions");
  await expect(conflict.getByRole("button", { name: "Save mine over it" })).toBeVisible();
  hold = held();
  await conflict.getByRole("button", { name: "Save mine over it" }).click();
  await expect.poll(() => world.of(DOC).filter((a) => a.method === "PUT").length).toBe(2);
  // Version 1 in an entry of its own: the draft's own board, kept.
  const entries = await window(page);
  await button(page, "History").click();
  await row(page, 1).getByRole("button", { name: "Open version 1" }).click();
  await expect.poll(() => window(page)).toBe(entries + 1);
  hold.letGo();
  await expect.poll(() => world.head("standin", "overview").version).toBe(3n);
  await page.waitForTimeout(400);
  expect(params(page).get("dv")).toBe("1");
  expect(await violations(page)).toEqual([]);
});
/** How many entries the tab's history has. */
const window = (page: Page) => page.evaluate(() => history.length);
