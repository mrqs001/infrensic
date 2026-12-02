import { expect, test, type Page } from "@playwright/test";
import { boards, dashboard, project, stat, type BoardWorld } from "./boards";
import { END, MINUTE, Reply, SECOND, Status, json, open, serve, violations } from "./mock";

// The page's generator requests. A following board
// of a landing whose `/state` gives a starter POSTs `…/generate` once on opening, and again when V
// has moved 10 minutes; it then follows to the version written. A held link and a user-edited landing
// never POST. A refused POST is said in the page's foot, and the board stays.
//
// GENERATING_SHOTS=DIR pictures the board the generator wrote, and a refusal in the foot, into DIR.
test.use({ timezoneId: "UTC" });

const shot = async (page: Page, name: string) => {
  if (process.env.GENERATING_SHOTS) await page.screenshot({ path: `${process.env.GENERATING_SHOTS}/${name}.png`, fullPage: true });
};

const STARTER = dashboard("orchard", "Orchard");
const MADE = dashboard("orchard", "Orchard", [stat("requests", { x: 0, y: 0, w: 24, h: 4 }, { title: "Requests" })]);
const GENERATE = "/v1/projects/orchard/generate";
const STATE = "/v1/projects/orchard/state";

/**
 * Orchard, whose landing `overview` is its starter, by infrensic. `/state` gives the starter while
 * the landing's head is by infrensic, as the server does; `…/generate` writes MADE, or answers
 * what `refuse` gives.
 */
function world(refuse: () => Status | null = () => null) {
  const made = boards({ projects: { orchard: [project("orchard", "Orchard", "overview", [{ id: "backend", source: { "service.name": "backend" } }])] }, dashboards: { orchard: { overview: [STARTER] } } }, (url, request) => {
    if (url.pathname === STATE) {
      const head = w.head("orchard", "overview");
      const starter = head.author === "infrensic" ? { slug: "overview", version: head.version, made: head.note === "made with the project" ? "with the project" : "from evidence" } : null;
      return { name: "orchard", version: 1, landing: "overview", ready: true, lacks: [], tokens: 1, dashboards: 1, starter };
    }
    if (url.pathname === GENERATE && request.method() === "POST") {
      const refused = refuse();
      if (refused) return refused;
      const head = w.head("orchard", "overview");
      if (head.text === MADE) return new Reply(200, { ETag: `"${head.version}"` }, json({ landing: "overview", version: head.version, unchanged: true, k: w.end, from: END - 60n * MINUTE, to: END }));
      const version = w.write("orchard", "overview", MADE, "infrensic", `made from what the project sent, at K ${w.end}`);
      return new Reply(200, { ETag: `"${version}"` }, json({ landing: "overview", version, panels: 1, made: "from evidence", k: w.end, from: END - 60n * MINUTE, to: END }));
    }
    return undefined;
  });
  const w: BoardWorld = made.world;
  const first = w.head("orchard", "overview");
  first.author = "infrensic";
  first.note = "made with the project";
  return made;
}

const posts = (w: BoardWorld) => w.of(GENERATE).filter((a) => a.method === "POST");
const version = (page: Page) => page.getByTestId("version");
const FOLLOWING = "?view=board&project=orchard";
const HELD = `?view=board&project=orchard&dash=overview&dv=1&pv=1&from=${END - 60n * MINUTE}&to=${END}&v=${END}&k=4242`;

async function following(page: Page) {
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await page.clock.pauseAt(new Date("2027-01-15T09:00:01Z"));
  await open(page, FOLLOWING);
}

test("a following landing with a starter POSTs once, moves to the new version and draws it", async ({ page, context }) => {
  const { world: w, api } = world();
  await serve(context, api);
  await following(page);
  await expect(version(page)).toHaveText("Version 2");
  await expect(page.locator('[data-panel="requests"][data-drawn=yes]')).toBeVisible();
  expect(posts(w)).toHaveLength(1);
  // With no window: the server reads the hour before its own V.
  expect(posts(w)[0].url.search).toBe("");
  // Who saved it is said, as of any version a following page moves to.
  await expect(page.getByText(/^Version 2 was saved by infrensic at /)).toBeVisible();
  await expect(page.getByTestId("generating")).toHaveCount(0);
  await shot(page, "generated");

  // A refresh with V moved less than 10 minutes calls nothing.
  w.clock = () => ({ v: END + 9n * MINUTE, basis: "hosts", hosts_last_scan_ns: END + 9n * MINUTE });
  w.end += 1n;
  await page.clock.runFor(30_000);
  await expect(page.getByTestId("shown-k")).toHaveText("K 4,243");
  expect(posts(w)).toHaveLength(1);
  // V moved 10 minutes since the last call: called again, and it is unchanged.
  w.clock = () => ({ v: END + 10n * MINUTE, basis: "hosts", hosts_last_scan_ns: END + 10n * MINUTE });
  w.end += 1n;
  await page.clock.runFor(30_000);
  await expect.poll(() => posts(w).length).toBe(2);
  await expect(version(page)).toHaveText("Version 2");
  expect(w.head("orchard", "overview").version).toBe(2n);
  expect(await violations(page)).toEqual([]);
});

for (const how of ["held", "drafted"] as const) {
  test(`a /state check in flight sends no POST once the board is ${how}, and is asked again once it is followed undrafted`, async ({ page, context }) => {
    const { world: w, api } = world();
    await serve(context, api);
    // The first /state check waits until the test lets it answer.
    let answer = () => {};
    const answered = new Promise<void>((resolve) => (answer = resolve));
    let checks = 0;
    await context.route(`**${STATE}`, async (route) => {
      checks += 1;
      if (checks === 1) await answered;
      await route.fallback().catch(() => {});
    });
    await following(page);
    await expect.poll(() => checks).toBe(1);
    const toggle = how === "held" ? page.locator("button.follow") : page.getByRole("button", { name: "Edit", exact: true });
    await toggle.click();
    await expect(toggle).toHaveAttribute("aria-pressed", how === "held" ? "false" : "true");
    answer();
    await page.waitForTimeout(500);
    expect(posts(w)).toHaveLength(0);
    await expect(version(page)).toHaveText(how === "held" ? /^Version 1, held/ : "Version 1");
    // Followed again, with no draft: the call that was let go is due, and made once.
    await toggle.click();
    await expect.poll(() => posts(w).length).toBe(1);
    await expect(version(page)).toHaveText("Version 2");
    expect(checks).toBe(2);
  });
}

test("what the landing's panels could not hold is said in the foot, and the board follows", async ({ page, context }) => {
  const { world: w, api } = world();
  await serve(context, api);
  const left = "the drawing reads at most 16 queries: p95 of part f is left out";
  await context.route(`**${GENERATE}`, async (route) => {
    w.asked.push({ method: "POST", url: new URL(route.request().url()), headers: route.request().headers(), body: null });
    const version = w.write("orchard", "overview", MADE, "infrensic", `made from what the project sent, at K ${w.end}`);
    return route.fulfill({ status: 200, headers: { ETag: `"${version}"`, "Content-Type": "application/json" }, body: json({ landing: "overview", version, panels: 1, made: "from evidence", left_out: [left], k: w.end, from: END - 60n * MINUTE, to: END }) });
  });
  await following(page);
  await expect(version(page)).toHaveText("Version 2");
  await expect(page.getByTestId("generating")).toHaveText(`The generator left out what its panels could not hold: ${left}.`);
  expect(posts(w)).toHaveLength(1);
});

test("a held link never POSTs", async ({ page, context }) => {
  const { world: w, api } = world();
  await serve(context, api);
  await open(page, HELD);
  await expect(version(page)).toHaveText("Version 1, held, with version 1 of the project");
  await expect(page.locator(".board")).toHaveAttribute("aria-busy", "false");
  await page.waitForTimeout(500);
  expect(posts(w)).toHaveLength(0);
  expect(w.of(STATE)).toHaveLength(0);
});

test("a user-edited landing never POSTs", async ({ page, context }) => {
  const { world: w, api } = world();
  // A user-edited landing has no starter in /state.
  w.write("orchard", "overview", dashboard("orchard", "Local edit"), "editor-a");
  await serve(context, api);
  await following(page);
  await expect(version(page)).toHaveText("Version 2");
  await expect.poll(() => w.of(STATE).length).toBe(1);
  await page.waitForTimeout(500);
  expect(posts(w)).toHaveLength(0);
  // Nor once V has moved 10 minutes.
  w.clock = () => ({ v: END + 20n * MINUTE, basis: "hosts", hosts_last_scan_ns: END + 20n * MINUTE });
  w.end += 1n;
  await page.clock.runFor(30_000);
  await expect.poll(() => w.of(STATE).length).toBe(2);
  expect(posts(w)).toHaveLength(0);
  await expect(page.getByTestId("generating")).toHaveCount(0);
});

test("a refused POST is said in the page's foot, and the board stays", async ({ page, context }) => {
  const { world: w, api } = world(() => new Status(409, "the landing is the owner's since version 2: the generator does not change it", { since: 2 }));
  await serve(context, api);
  await following(page);
  await expect(page.getByTestId("generating")).toHaveText("The generator could not write this landing: the landing is the owner's since version 2: the generator does not change it.");
  await expect(version(page)).toHaveText("Version 1");
  await expect(page.locator(".board")).toHaveAttribute("aria-busy", "false");
  await expect(page.getByRole("alert")).toHaveCount(0);
  // It is at the foot of the page: under the board.
  const [board, foot] = await Promise.all([page.locator("main.board").boundingBox(), page.getByTestId("generating").boundingBox()]);
  expect(foot!.y).toBeGreaterThanOrEqual(board!.y + board!.height - 1);
  expect(posts(w)).toHaveLength(1);
  await shot(page, "refused");
});

test("a busy server and a run that wrote nothing are said too, of the board they were of", async ({ page, context }) => {
  // The first call is busy; the next, 10 minutes of V later, reads incomplete evidence.
  let busy = true;
  const { world: w, api } = world(() => null);
  await serve(context, api);
  // Registered after the world's, so it answers first.
  await context.route(`**${GENERATE}`, async (route) => {
    w.asked.push({ method: "POST", url: new URL(route.request().url()), headers: route.request().headers(), body: null });
    if (busy) return route.fulfill({ status: 503, headers: { "Retry-After": "5", "Content-Type": "application/json" }, body: json({ error: "too many changes at once: send it again" }) });
    return route.fulfill({ status: 200, headers: { ETag: '"1"', "Content-Type": "application/json" }, body: json({ landing: "overview", version: 1, unchanged: true, none: "what the project sent could not all be read, and nothing is written from part of it: the map was refused" }) });
  });
  await following(page);
  await expect(page.getByTestId("generating")).toHaveText("The generator could not write this landing: too many changes at once: send it again.");
  busy = false;
  w.clock = () => ({ v: END + 10n * MINUTE + SECOND, basis: "hosts", hosts_last_scan_ns: END + 10n * MINUTE });
  w.end += 1n;
  await page.clock.runFor(30_000);
  await expect(page.getByTestId("generating")).toHaveText("The generator wrote nothing: what the project sent could not all be read, and nothing is written from part of it: the map was refused.");
  await expect(version(page)).toHaveText("Version 1");
  expect(posts(w)).toHaveLength(2);
});
