import { expect, test, type Page } from "@playwright/test";
import { parse } from "lossless-json";
import { atRisk, checkedOf, dirty, draftOf, step, type Draft } from "../src/dash/draft";
import { placeOf, positionsOf } from "../src/dash/positions";
import { boards, dashboard, held, stat, type Asked, type BoardWorld } from "./boards";
import { Reply, Status, open, serve, violations, type Answerer } from "./mock";

// The draft's identity: each save, check and preview belongs to exactly the draft, revision,
// dashboard and project version it is of.
test.use({ timezoneId: "UTC", viewport: { width: 1440, height: 900 } });

const FOLLOWING = "?view=board&project=standin";
const DOC = "/v1/projects/standin/dashboards/overview";
const OTHER = "/v1/projects/standin/dashboards/other";

const ONE = dashboard("standin", "Mine", [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "First" })]);
const TWO = dashboard("standin", "Other", [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "Other first" })]);
const FIVE = [1, 2, 3, 4, 5].map((n) => dashboard("standin", `Mine ${n}`, [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "First" })]));

const two = (also?: Answerer) => boards({ dashboards: { standin: { overview: [ONE], other: [TWO] } } }, also);
const landing = (texts: string[], also?: Answerer) => boards({ dashboards: { standin: { overview: texts } } }, also);

const panel = (page: Page, id: string) => page.locator(`[data-panel="${id}"]`);
const title = (page: Page, id: string) => panel(page, id).locator(".panel-head h2");
const editor = (page: Page) => page.locator("aside.editor");
const live = (page: Page) => page.locator(".board-live");
const draftWords = (page: Page) => page.locator(".board-draft");
const button = (page: Page, name: string | RegExp) => page.getByRole("button", { name, exact: typeof name === "string" });
const puts = (world: BoardWorld, path = DOC): Asked[] => world.of(path).filter((a) => a.method === "PUT");
const titleOf = (a: Asked) => (parse(a.body!) as { panels: { title: string }[] }).panels[0].title;
const search = (page: Page) => new URL(page.url()).searchParams;

async function editPanel(page: Page, id: string) {
  if ((await button(page, "Edit").getAttribute("aria-pressed")) !== "true") await button(page, "Edit").click();
  await panel(page, id).locator(".panel-grip").click();
  await expect(editor(page)).toHaveAttribute("data-panel", id);
}

async function toOther(page: Page) {
  await page.getByTestId("dashboard").click();
  await page.getByRole("link", { name: /^Other/ }).click();
}

/** A PUT to a path held until let go, the first one only. */
function holdFirstPut(path: string) {
  const flying = held();
  let first = true;
  const also: Answerer = async (url, request) => {
    if (url.pathname === path && request.method() === "PUT" && first) {
      first = false;
      await flying.until;
    }
    return undefined;
  };
  return { flying, also };
}

const TEXT = `${JSON.stringify({ schema: "infrensic.dashboard/1", title: "T", project: "p", panels: [] })}\n`;

// ---- A late save of one dashboard is never another's. ----

test("a check, a save and a base are taken only by the draft they are of", () => {
  // Two projects, each with an overview at version 5, each at revision 1.
  const a = step(draftOf("overview", 5n, TEXT, 2n, "a"), { do: "set", pointer: "/title", value: "One" })!;
  const b = step(draftOf("overview", 5n, TEXT, 2n, "b"), { do: "set", pointer: "/title", value: "One" })!;
  expect([a.rev, b.rev]).toEqual([1, 1]);
  expect(a.id).not.toBe(b.id);
  expect(step(b, { do: "checked", of: checkedOf(a), problems: [] })).toBe(b);
  // The same dashboard discarded and opened again is another draft.
  const again = step(draftOf("overview", 5n, TEXT, 2n, "a"), { do: "set", pointer: "/title", value: "One" })!;
  expect(step(again, { do: "checked", of: checkedOf(a), problems: [] })).toBe(again);
  // A check against another version of the project is not the draft's.
  expect(step(a, { do: "checked", of: { ...checkedOf(a), projectVersion: 3n }, problems: [] })).toBe(a);
  expect(step(a, { do: "checked", of: checkedOf(a), problems: [] })!.preview).toMatchObject({ rev: 1, doc: { title: "One" } });

  // A's save lands on B, at revision 1 and at revision 2: B is neither ended nor moved to A's version.
  const sentA = step(a, { do: "sending" })!;
  const save = sentA.sending!.id;
  expect(step(b, { do: "saved", save, version: 6n })).toBe(b);
  const b2: Draft = step(b, { do: "set", pointer: "/title", value: "Two" })!;
  expect(step(b2, { do: "saved", save, version: 6n })).toBe(b2);
  const flyingB = step(b2, { do: "sending" })!;
  expect(step(flyingB, { do: "saved", save, version: 6n })).toBe(flyingB);
  expect(step(flyingB, { do: "unsent", save })).toBe(flyingB);
  // A save over another's version names it on its PUT alone: the base is the draft's until it is stored.
  const over = step(b, { do: "sending", over: 9n })!;
  expect([over.base, over.sending!.base]).toEqual([5n, 9n]);
  expect(step(over, { do: "unsent", save: over.sending!.id })!.base).toBe(5n);
  // Its own save ends A.
  expect(step(sentA, { do: "saved", save, version: 6n })).toBeNull();
});

test("a late save of one dashboard is never taken by another's draft", async ({ page, context }) => {
  const { flying, also } = holdFirstPut(DOC);
  const { world, api } = two(also);
  await serve(context, api);
  await open(page, FOLLOWING);
  await editPanel(page, "first");
  await editor(page).getByLabel("Title").fill("A1");
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);

  // To B while A's save flies, leaving A if asked, and a revision of B.
  page.on("dialog", (d) => void d.accept());
  await toOther(page);
  await expect(title(page, "first")).toHaveText("Other first");
  expect(search(page).get("dash")).toBe("other");
  await editPanel(page, "first");
  await editor(page).getByLabel("Title").fill("B1");
  await expect(title(page, "first")).toHaveText("B1");

  // A's save lands: B's draft is as it was, and the address stays B's.
  flying.letGo();
  await expect.poll(() => world.head("standin", "overview").version).toBe(2n);
  await page.waitForTimeout(300);
  await expect(editor(page).getByLabel("Title")).toHaveValue("B1");
  await expect(button(page, "Save")).toBeVisible();
  await expect(draftWords(page)).toHaveText("Changes not saved, made from version 1");
  await expect(live(page)).not.toContainText("Saved as version 2");
  expect(search(page).get("dash")).toBe("other");
  expect(search(page).get("dv")).toBeNull();

  // B's own save names B's base.
  await editor(page).getByLabel("Title").fill("B2");
  await button(page, "Save").click();
  await expect.poll(() => puts(world, OTHER).length).toBe(1);
  expect(puts(world, OTHER)[0].headers["if-match"]).toBe('"1"');
  expect(titleOf(puts(world, OTHER)[0])).toBe("B2");
  await expect(live(page)).toHaveText("Saved as version 2");
  expect(await violations(page)).toEqual([]);
});

// ---- A change back to the base while a save flies. ----

test("a change back to the base while a save flies is a change", () => {
  const base = draftOf("s", 5n, TEXT, 2n, "p");
  const sent = step(step(base, { do: "set", pointer: "/title", value: "B" })!, { do: "sending" })!;
  const back = step(sent, { do: "set", pointer: "/title", value: "T" })!;
  expect(dirty(back)).toBe(true);
  expect(dirty(step(sent, { do: "set", pointer: "/title", value: "B" })!)).toBe(false);
  // A save that did not land: the base's text is what it is held to again.
  expect(dirty(step(back, { do: "unsent", save: sent.sending!.id })!)).toBe(false);
});

test("an undo made while a save flies is kept, through Close and leaving", async ({ page, context }) => {
  const { flying, also } = holdFirstPut(DOC);
  const { world, api } = two(also);
  await serve(context, api);
  await open(page, FOLLOWING);
  await editPanel(page, "first");
  await editor(page).getByLabel("Title").fill("B");
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  expect(titleOf(puts(world)[0])).toBe("B");
  // Back to the base's title while B flies.
  await editor(page).getByLabel("Title").fill("First");

  // Closing edit mode keeps the draft.
  await button(page, "Edit").click();
  await expect(editor(page)).toHaveCount(0);
  await expect(draftWords(page)).toBeVisible();

  // Leaving asks.
  const asked: string[] = [];
  page.on("dialog", (d) => {
    asked.push(d.message());
    void d.dismiss();
  });
  await toOther(page);
  await expect.poll(() => asked).toEqual(["Leave without saving your changes to Mine?"]);
  expect(search(page).get("dash")).toBeNull();

  // B lands; the undo is a change from it, and is saved over it.
  flying.letGo();
  await expect(draftWords(page)).toHaveText("Changes not saved, made from version 2");
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(2);
  expect(puts(world)[1].headers["if-match"]).toBe('"2"');
  expect(titleOf(puts(world)[1])).toBe("First");
  await expect.poll(() => world.head("standin", "overview").version).toBe(3n);
  expect(await violations(page)).toEqual([]);
});

// ---- Every way to send keeps the rules of Save. ----

test("a conflict's actions send only a checked text within 1 MiB, one at a time, of their own draft", async ({ page, context }) => {
  let hold: ReturnType<typeof held> | null = null;
  const { world, api } = landing(FIVE, async (url, request) => {
    if (url.pathname === DOC && request.method() === "PUT" && hold) await hold.until;
    return undefined;
  });
  await serve(context, api);
  await open(page, FOLLOWING);
  await editPanel(page, "first");
  await editor(page).getByLabel("Title").fill("Local edit");
  await expect(button(page, "Save")).toBeVisible();
  world.write("standin", "overview", dashboard("standin", "Remote edit", [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "Remote title" })]), "editor-b");
  await button(page, "Save").click();
  await expect(button(page, "Save mine over it")).toBeVisible();
  expect(puts(world)).toHaveLength(1);

  // More than 1 MiB in JSON: "Save mine over it" sends nothing.
  await button(page, "{ } JSON").click();
  const text = page.getByRole("textbox", { name: "The dashboard's JSON" });
  const localText = await text.inputValue();
  const big = localText.replace('"title": "Local edit"', `"title": "${"é".repeat(530_000)}"`);
  await text.fill(big);
  await expect(page.locator("aside.json-pane")).toContainText("larger than 1 MiB");
  await button(page, "Save mine over it").click();
  await expect(live(page)).toHaveText("This text is larger than 1 MiB, the most the server takes: it is not sent.");
  await page.waitForTimeout(300);
  expect(puts(world)).toHaveLength(1);

  // A refusal's "Save again", clicked while that save flies, sends it once.
  await text.fill(localText.replace('"title": "Local edit"', '"title": "Local edit, again"'));
  await expect(button(page, "Save")).toBeVisible();
  world.busy = true;
  await button(page, "Save").click();
  await expect(button(page, "Save again")).toBeVisible();
  expect(puts(world)).toHaveLength(2);
  world.busy = false;
  hold = held();
  await button(page, "Save again").dblclick();
  await expect.poll(() => puts(world).length).toBe(3);
  // While it flies, the actions of the save before it are retired.
  await expect(button(page, "Save again")).toHaveCount(0);
  await page.waitForTimeout(300);
  expect(puts(world)).toHaveLength(3);
  hold.letGo();
  hold = null;
  await expect(button(page, "Save mine over it")).toBeVisible();

  // Discarded, the draft's actions go with it.
  await button(page, "Discard changes").click();
  await expect(button(page, "Save mine over it")).toHaveCount(0);
  await expect(button(page, "Open version 6")).toHaveCount(0);
  expect(puts(world)).toHaveLength(3);
  expect(await violations(page)).toEqual([]);
});

// ---- The form on a panel whose JSON it cannot edit. ----

test("the form opened on JSON it cannot edit keeps the draft and offers the JSON to mend", async ({ page, context }) => {
  const { world, api } = landing([ONE]);
  // The server's check, as far as this test needs it: a panel's queries are a list.
  world.check = (t) => (JSON.parse(t) as { panels: { queries?: unknown }[] }).panels.flatMap((p, i) => (p.queries === undefined || Array.isArray(p.queries) ? [] : [{ at: `/panels/${i}/queries`, why: "a panel's queries are a list" }]));
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  await button(page, "{ } JSON").click();
  const text = page.getByRole("textbox", { name: "The dashboard's JSON" });
  const stored = await text.inputValue();
  // Its id and grid still good: the panel can be chosen.
  const broken = stored.replace(/"queries": \[[^\]]*\]/, '"queries": {}');
  expect(broken).not.toBe(stored);
  await text.fill(broken);
  await expect(page.locator(".json-problems")).toContainText("a panel's queries are a list");
  await page.locator("aside.json-pane").getByRole("button", { name: "Close" }).click();

  await editPanel(page, "first");
  await expect(editor(page)).toContainText("The form cannot edit this panel as its JSON is now: its queries are not a list.");
  await expect(editor(page).getByLabel("The JSON of First")).toContainText('"queries": {}');
  await expect(title(page, "first")).toHaveText("First");
  await expect(draftWords(page)).toHaveText("Changes not saved, made from version 1");
  await editor(page).getByRole("button", { name: "Mend it in { } JSON" }).click();
  await expect(text).toHaveValue(broken);
  await text.fill(stored.replace('"title": "First"', '"title": "Mended"'));
  await expect(title(page, "first")).toHaveText("Mended");
  await expect(button(page, "Save")).toBeVisible();
  expect(puts(world)).toEqual([]);
  expect(await violations(page)).toEqual([]);
});

test("a panel's title that is not words is not drawn by the form, and the draft stays", async ({ page, context }) => {
  const { world, api } = landing([ONE]);
  world.check = (t) => (JSON.parse(t) as { panels: { title?: unknown }[] }).panels.flatMap((p, i) => (p.title === undefined || typeof p.title === "string" ? [] : [{ at: `/panels/${i}/title`, why: "a title is a string" }]));
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  await button(page, "{ } JSON").click();
  const text = page.getByRole("textbox", { name: "The dashboard's JSON" });
  const stored = await text.inputValue();
  // A title that is not a string, which no form field draws.
  const odd = stored.replace('"title": "First"', '"title": { "words": "First" }');
  await text.fill(odd);
  await page.locator("aside.json-pane").getByRole("button", { name: "Close" }).click();
  await editPanel(page, "first");
  await expect(editor(page)).toContainText("The form cannot edit this panel as its JSON is now: its title is not a string.");
  await expect(draftWords(page)).toHaveText("Changes not saved, made from version 1");
  await expect(title(page, "first")).toHaveText("First");
  expect(await violations(page)).toEqual([]);
});

// ---- A problem is shown only on the revision it was found in, and placed by one index a text. ----

/** A check held while `hold` is set, then answered by the world. */
function holdChecks() {
  const box: { hold: ReturnType<typeof held> | null } = { hold: null };
  const also: Answerer = async (url) => {
    if (url.pathname === "/v1/check/dashboard" && box.hold) await box.hold.until;
    return undefined;
  };
  return { box, also };
}

test("the JSON pane offers a problem only in the text it was found in", async ({ page, context }) => {
  const a = (w: number) => stat("a", { x: 0, y: 0, w, h: 4 }, { title: "A" });
  const b = stat("b", { x: 0, y: 4, w: 6, h: 4 }, { title: "B" });
  const { box, also } = holdChecks();
  const { world, api } = landing([dashboard("standin", "Two", [a(6), b])], also);
  world.check = (t) => (JSON.parse(t) as { panels: { grid: { w: number } }[] }).panels.flatMap((p, i) => (p.grid.w > 24 ? [{ at: `/panels/${i}/grid/w`, why: "a panel is 24 columns wide at most" }] : []));
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "a")).toHaveAttribute("data-drawn", "yes");
  await button(page, "{ } JSON").click();
  const text = page.getByRole("textbox", { name: "The dashboard's JSON" });
  const problems = page.locator("aside.json-pane .json-problems");
  await text.fill(dashboard("standin", "Two", [a(30), b]));
  await expect(problems.getByRole("button")).toHaveCount(1);
  await expect(problems).toContainText("/panels/0/grid/w");

  // The panels reordered, its check held: /panels/0 is now B, and the old problem is not put on it.
  box.hold = held();
  const reordered = dashboard("standin", "Two", [b, a(30)]);
  await text.fill(reordered);
  await page.waitForTimeout(500);
  await expect(problems.getByRole("button")).toHaveCount(0);
  await expect(page.locator("aside.json-pane")).toContainText("Checking this text.");
  box.hold.letGo();
  box.hold = null;
  await expect(problems).toContainText("/panels/1/grid/w");
  const at = reordered.indexOf('"w": 30') + '"w": '.length;
  await problems.getByRole("button").click();
  expect(await text.evaluate((t) => (t as HTMLTextAreaElement).selectionStart)).toBe(at);
  expect(await violations(page)).toEqual([]);
});

test("the side editor says a problem only of the revision it was found in", async ({ page, context }) => {
  const { box, also } = holdChecks();
  const { world, api } = landing([ONE], also);
  world.check = (t) => (JSON.parse(t) as { panels: { queries: { name?: string }[] }[] }).panels.flatMap((p, i) => p.queries.flatMap((q, j) => (q.name === "" ? [{ at: `/panels/${i}/queries/${j}/name`, why: "a metric's name has 1 character at least" }] : [])));
  await serve(context, api);
  await open(page, FOLLOWING);
  await editPanel(page, "first");
  await editor(page).getByLabel("Metric name").fill("");
  const field = editor(page).locator('[data-problem="/panels/0/queries/0/name"]');
  await expect(field).toHaveText("a metric's name has 1 character at least");
  box.hold = held();
  await editor(page).getByLabel("Metric name").fill("requests_total");
  await expect(field).toHaveCount(0);
  box.hold.letGo();
  box.hold = null;
  await expect(button(page, "Save")).toHaveCount(0);
  expect(await violations(page)).toEqual([]);
});

test("one index of a text places every problem without reading the text again", () => {
  const panels = Array.from({ length: 1500 }, (_, i) => ({ id: `p${i}`, type: "stat", title: `Panel ${i} ${"x".repeat(400)}`, grid: { x: 0, y: i * 4, w: 6, h: 4 }, queries: [{ id: "a", kind: "app-series", name: "requests_total", fn: "rate" }] }));
  const text = `${JSON.stringify({ schema: "infrensic.dashboard/1", title: "Large", project: "standin", panels }, null, 2)}\n`;
  expect(text.length).toBeGreaterThan(900_000);
  const pointers = Array.from({ length: 50 }, (_, i) => `/panels/${i * 30}/grid/w`);
  // Warmed, then timed: one placeOf reads the text once.
  placeOf(text, pointers[0]);
  let t = performance.now();
  placeOf(text, pointers[1]);
  const one = performance.now() - t;
  t = performance.now();
  const at = positionsOf(text);
  const places = pointers.map((p) => at(p));
  const all = performance.now() - t;
  expect(places.map((p) => p && text.slice(p.start, p.end))).toEqual(pointers.map(() => "6"));
  expect(places[49]).toEqual(placeOf(text, pointers[49]));
  // Fifty places by one index cost about one reading, not fifty.
  expect(all).toBeLessThan(one * 5 + 20);
});

test("one index of a one-line text places every problem, its column counted in characters, without walking the line again", () => {
  // Written on one line, with characters beyond one UTF-16 unit before the values.
  const panels = Array.from({ length: 1800 }, (_, i) => ({ id: `p${i}`, type: "stat", title: `Panel ${i} 🌍 ${"x".repeat(400)}`, grid: { x: 0, y: i * 4, w: 6, h: 4 }, queries: [{ id: "a", kind: "app-series", name: "requests_total", fn: "rate" }] }));
  const text = `${JSON.stringify({ schema: "infrensic.dashboard/1", title: "Large", project: "standin", panels })}\n`;
  expect(text.length).toBeGreaterThan(950_000);
  expect(text.indexOf("\n")).toBe(text.length - 1);
  const pointers = Array.from({ length: 50 }, (_, i) => `/panels/${i * 30}/grid/w`);
  placeOf(text, pointers[0]);
  let t = performance.now();
  placeOf(text, pointers[1]);
  const one = performance.now() - t;
  // The index is read by the first lookup; the other 49, timed alone, walk nothing of the line.
  const at = positionsOf(text);
  const first = at(pointers[0]);
  t = performance.now();
  const places = [first, ...pointers.slice(1).map((p) => at(p))];
  const lookups = performance.now() - t;
  expect(places.map((p) => p && text.slice(p.start, p.end))).toEqual(pointers.map(() => "6"));
  // The column is the characters before the value on its line, each globe one character.
  for (const p of [places[0], places[25], places[49]]) expect(p).toMatchObject({ line: 1, column: [...text.slice(0, p!.start)].length + 1 });
  expect(lookups).toBeLessThan(one / 2);
});

// ---- A local save stands for its own navigation alone. ----

test("a version opened from the history after a local save is that version, and Back is the save", async ({ page, context }) => {
  const texts = [1, 2, 3].map((n) => dashboard("standin", `Mine ${n}`, [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: `First ${n}` })]));
  const { world, api } = landing(texts);
  await serve(context, api);
  await open(page, FOLLOWING);
  await editPanel(page, "first");
  await editor(page).getByLabel("Title").fill("Saved");
  await button(page, "Save").click();
  await expect(live(page)).toHaveText("Saved as version 4");
  await expect(title(page, "first")).toHaveText("Saved");
  await expect(page.getByTestId("version")).toHaveText("Version 4");

  await button(page, "History").click();
  await page.locator('aside.history li[data-version="2"]').getByRole("button", { name: "Open" }).click();
  await expect.poll(() => search(page).get("dv")).toBe("2");
  await expect.poll(() => world.of(DOC).some((a) => a.method === "GET" && a.url.searchParams.get("version") === "2")).toBe(true);
  await expect(title(page, "first")).toHaveText("First 2");
  await expect(page.getByTestId("version")).toContainText("Version 2, held");
  await page.waitForTimeout(300);
  expect(search(page).get("dv")).toBe("2");

  await page.goBack();
  await expect.poll(() => search(page).get("dv")).toBeNull();
  await expect(title(page, "first")).toHaveText("Saved");
  await expect(page.getByTestId("version")).toHaveText("Version 4");
  expect(await violations(page)).toEqual([]);
});

// ---- A preview asks for its data as the draft's checked document says. ----

const ROUTE = { name: "route", query: { kind: "label-values", metric: "requests_total", label: "route" } };
const byRoute = (url: URL) =>
  url.pathname === "/v1/app/metrics/values"
    ? { k: BigInt(url.searchParams.get("k")!), from: BigInt(url.searchParams.get("from")!), to: BigInt(url.searchParams.get("to")!), metric: "requests_total", label: "route", values: [{ value: "/a", streams: 1 }, { value: "/b", streams: 1 }], truncated: false, project: { name: "standin", version: BigInt(url.searchParams.get("project_version")!) } }
    : undefined;
const routes = (world: BoardWorld) => world.of("/v1/app/series").flatMap((a) => a.url.searchParams.getAll("where"));

test("a checked preview asks for its data by the draft's own variables", async ({ page, context }) => {
  const reading = stat("rate", { x: 0, y: 0, w: 6, h: 4 }, { options: { figure: { value: { query: "q" } } }, queries: [{ id: "q", kind: "app-series", name: "requests_total", fn: "rate", where: ["label.route=$route"] }] });
  const doc = dashboard("standin", "By route", [reading], { variables: [{ ...ROUTE, default: "/a" }] });
  const { world, api } = landing([doc], byRoute);
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "rate")).toHaveAttribute("data-drawn", "yes");
  expect(routes(world)).toEqual(["label.route=/a"]);
  await button(page, "{ } JSON").click();
  await page.getByRole("textbox", { name: "The dashboard's JSON" }).fill(doc.replace('"default": "/a"', '"default": "/b"'));
  await expect.poll(() => routes(world)).toContain("label.route=/b");
  await expect(page.getByTestId("variable-route")).toContainText("/b");
  expect(await violations(page)).toEqual([]);
});

test("a draft's preview asks at the project version the draft is checked against", async ({ page, context }) => {
  const { world, api } = landing([ONE]);
  await serve(context, api);
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await open(page, FOLLOWING);
  await editPanel(page, "first");
  await editor(page).getByLabel("Unit").fill("ms");
  await expect(page.locator('[data-figure="first/figure"]')).toContainText("ms");
  // The project changes; a refresh reads it under the draft.
  const kept = world.projects.get("standin")!;
  world.change("standin", kept[kept.length - 1].text, "editor-b");
  await page.clock.fastForward(30_000);
  await expect.poll(() => world.of("/v1/check/dashboard").some((a) => a.url.searchParams.get("project_version") === "3")).toBe(true);
  // A change that asks anew: still at version 2, as the draft's checks are.
  await editor(page).getByLabel("Function").selectOption("increase");
  await expect.poll(() => world.of("/v1/app/series").some((a) => a.url.searchParams.get("fn") === "increase")).toBe(true);
  await page.waitForTimeout(300);
  expect([...new Set(world.of("/v1/app/series").map((a) => a.url.searchParams.get("project_version")))]).toEqual(["2"]);
  expect([...new Set(world.of("/v1/check/dashboard").filter((a) => a.method === "POST" && a.body !== ONE).map((a) => a.url.searchParams.get("project_version")))]).toEqual(["2"]);
  expect(await violations(page)).toEqual([]);
});

// ---- With a draft open, the token's words alone. ----

const NO_TOKEN = "The server did not take this page's token. Run infr-server ui-link again and open the new address.";

for (const how of ["Edit", "JSON"] as const) {
  test(`a data route that does not take the token stops the board with a draft open: ${how}`, async ({ page, context }) => {
    let revoked = false;
    const { api } = landing([ONE], (url) => (revoked && url.pathname === "/v1/app/series" ? new Status(401, "the API answers only with its token, in a header `Authorization: Bearer TOKEN`") : undefined));
    await serve(context, api);
    await open(page, FOLLOWING);
    await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
    revoked = true;
    if (how === "Edit") {
      await editPanel(page, "first");
      await editor(page).getByLabel("Function").selectOption("increase");
    } else {
      await button(page, "{ } JSON").click();
      await page.getByRole("textbox", { name: "The dashboard's JSON" }).fill(ONE.replace('"fn": "rate"', '"fn": "increase"'));
    }
    await expect(page.getByRole("alert")).toHaveText(NO_TOKEN);
    await expect(page.locator("[data-panel]")).toHaveCount(0);
    await expect(page.locator("aside")).toHaveCount(0);
    // The draft is kept in memory: the bar still says it.
    await expect(draftWords(page)).toHaveText("Changes not saved, made from version 1");
    expect(await violations(page)).toEqual([]);
  });
}

// ---- A check is of its draft, its project's version and its revision. ----

test("a check is of its draft, its project's version and its revision", async ({ page, context }) => {
  let wrong = false;
  const { world, api } = landing([ONE], (url) => {
    if (url.pathname !== "/v1/check/dashboard" || !wrong) return undefined;
    return { ok: true, schema: "infrensic.dashboard/1", project_version: 1 };
  });
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");

  // A check answered for version 1 of the project, when the draft is checked against version 2.
  wrong = true;
  const before = world.of("/v1/check/dashboard").length;
  await editPanel(page, "first");
  await editor(page).getByLabel("Title").fill("One");
  await expect.poll(() => world.of("/v1/check/dashboard").length).toBe(before + 1);
  await expect(live(page)).toHaveText("These changes could not be checked: the server answered for version 1 of the project standin, not version 2, the draft's.");
  await page.waitForTimeout(300);
  await expect(button(page, "Save")).toHaveCount(0);
  await expect(title(page, "first")).toHaveText("First");

  // Discarded and begun again: the new draft's revision 1 is checked, whatever the last draft's was.
  wrong = false;
  await button(page, "Discard changes").click();
  await editPanel(page, "first");
  await editor(page).getByLabel("Title").fill("One");
  await expect.poll(() => world.of("/v1/check/dashboard").length).toBe(before + 2);
  await expect(button(page, "Save")).toBeVisible();
  await expect(title(page, "first")).toHaveText("One");
  expect(puts(world)).toEqual([]);
  expect(await violations(page)).toEqual([]);
});

// ---- The conflicting writer's version is another board. ----

test("opening the other writer's version leaves the draft only when asked", async ({ page, context }) => {
  const { world, api } = landing(FIVE);
  await serve(context, api);
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await open(page, FOLLOWING);
  await editPanel(page, "first");
  await editor(page).getByLabel("Title").fill("Local edit");
  await expect(button(page, "Save")).toBeVisible();
  world.write("standin", "overview", dashboard("standin", "Remote edit", [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "Remote title" })]), "editor-b");
  // A refresh reads version 6 under the draft.
  await page.clock.fastForward(30_000);
  await expect(page.locator(".board-said")).toContainText("Version 6 was saved by editor-b");
  await button(page, "Save").click();
  await expect(button(page, "Open version 6")).toBeVisible();

  const asked: string[] = [];
  let accept = false;
  page.on("dialog", (d) => {
    asked.push(d.message());
    void (accept ? d.accept() : d.dismiss());
  });
  // Declined: the address and the draft stay.
  await button(page, "Open version 6").click();
  await expect.poll(() => asked).toEqual(["Leave without saving your changes to Mine 5?"]);
  expect(search(page).get("dv")).toBeNull();
  await expect(editor(page).getByLabel("Title")).toHaveValue("Local edit");
  await expect(title(page, "first")).toHaveText("Local edit");

  // Accepted: version 6 is shown, held, and the draft is gone.
  accept = true;
  await button(page, "Open version 6").click();
  await expect.poll(() => asked.length).toBe(2);
  await expect.poll(() => search(page).get("dv")).toBe("6");
  await expect(title(page, "first")).toHaveText("Remote title");
  await expect(draftWords(page)).toHaveCount(0);
  expect(puts(world)).toHaveLength(1);
  expect(await violations(page)).toEqual([]);
});

/** Whether closing the tab now would be asked about: the page's beforeunload refuses it. */
const unloadAsks = (page: Page) =>
  page.evaluate(() => {
    const e = new Event("beforeunload", { cancelable: true });
    window.dispatchEvent(e);
    return e.defaultPrevented;
  });

test("bytes sent and not acknowledged are a change until the server says they are stored", () => {
  const base = draftOf("s", 5n, TEXT, 2n, "p");
  const sent = step(step(base, { do: "set", pointer: "/title", value: "B" })!, { do: "sending" })!;
  // Nothing typed since the save began: nothing to save, and still something to lose.
  expect(dirty(sent)).toBe(false);
  expect(atRisk(sent)).toBe(true);
  expect(atRisk(base)).toBe(false);
  // The save refused: the edit is what there is to lose, as before it was sent.
  const back = step(sent, { do: "unsent", save: sent.sending!.id })!;
  expect(atRisk(back)).toBe(true);
  expect(atRisk(step(back, { do: "set", pointer: "/title", value: "T" })!)).toBe(false);
});

test("leaving while a save flies asks, even with no edit since, and its conflict lands on the draft kept", async ({ page, context }) => {
  const { flying, also } = holdFirstPut(DOC);
  const { world, api } = two(also);
  await serve(context, api);
  await open(page, FOLLOWING);
  await editPanel(page, "first");
  await editor(page).getByLabel("Title").fill("B");
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  await expect(draftWords(page)).toHaveText("Saving");

  // Closing the tab asks.
  expect(await unloadAsks(page)).toBe(true);
  // Another dashboard asks; declined, the page and the draft stay.
  const asked: string[] = [];
  page.on("dialog", (d) => {
    asked.push(d.message());
    void d.dismiss();
  });
  await toOther(page);
  await expect.poll(() => asked).toEqual(["Leave without saving your changes to Mine?"]);
  expect(search(page).get("dash")).toBeNull();

  // Another writer got there first: the save's 412 is said of the draft, which is still there.
  world.write("standin", "overview", dashboard("standin", "Remote edit", [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "Remote title" })]), "editor-b");
  flying.letGo();
  await expect(button(page, "Save mine over it")).toBeVisible();
  await expect(editor(page).getByLabel("Title")).toHaveValue("B");
  await expect(draftWords(page)).toHaveText("Changes not saved, made from version 1");
  expect(await unloadAsks(page)).toBe(true);
  expect(await violations(page)).toEqual([]);
});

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

test("the project's unnamed landing, chosen from a held draft, is another board until it is read", async ({ page, context }) => {
  const { world, api } = landing([ONE]);
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  // Held on the landing, at version 2 of the project.
  await button(page, "Follow").click();
  await expect.poll(() => search(page).get("pv")).toBe("2");
  await expect(button(page, "Edit")).toBeEnabled();
  await editPanel(page, "first");
  await editor(page).getByLabel("Title").fill("Mine, held");
  await expect(button(page, "Save")).toBeVisible();
  // Version 3 makes `first` the landing.
  landingMoves(world);

  const box = dialogs(page);
  await page.getByTestId("project").click();
  await page.getByRole("navigation", { name: "Projects" }).getByRole("link", { name: "standin" }).click();
  await expect.poll(() => box.asked).toEqual(["Leave without saving your changes to Mine?"]);
  expect(search(page).get("dash")).toBe("overview");
  await expect(title(page, "first")).toHaveText("Mine, held");

  // Accepted: the landing read is `first`, and no draft of overview is on it.
  box.accept = true;
  await page.getByTestId("project").click();
  await page.getByRole("navigation", { name: "Projects" }).getByRole("link", { name: "standin" }).click();
  await expect.poll(() => box.asked.length).toBe(2);
  await expect(page.getByTestId("dashboard")).toHaveText("The first landing");
  await expect(draftWords(page)).toHaveCount(0);
  await expect(button(page, "Save")).toHaveCount(0);
  expect(puts(world)).toEqual([]);
  expect(await violations(page)).toEqual([]);
});

test("Back to an unnamed landing from a held draft asks, as the landing may be another dashboard now", async ({ page, context }) => {
  const { world, api } = landing([ONE]);
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  // A held entry of its own, pushed by the history's Open.
  await button(page, "History").click();
  await page.getByRole("button", { name: "Open version 1" }).click();
  await expect.poll(() => search(page).get("dv")).toBe("1");
  await expect(button(page, "Edit")).toBeEnabled();
  await editPanel(page, "first");
  await editor(page).getByLabel("Title").fill("Mine, held");
  await expect(button(page, "Save")).toBeVisible();
  landingMoves(world);

  const box = dialogs(page);
  await page.goBack();
  await expect.poll(() => box.asked).toEqual(["Leave without saving your changes to Mine?"]);
  await expect.poll(() => search(page).get("dv")).toBe("1");
  await expect(title(page, "first")).toHaveText("Mine, held");
  await expect(button(page, "Save")).toBeVisible();
  expect(await violations(page)).toEqual([]);
});

test("a save over another's version names it on that PUT alone, and the draft's base moves only once it is stored", async ({ page, context }) => {
  let hold: ReturnType<typeof held> | null = null;
  const { world, api } = landing(FIVE, async (url, request) => {
    if (url.pathname === DOC && request.method() === "PUT" && hold) await hold.until;
    return undefined;
  });
  await serve(context, api);
  await open(page, FOLLOWING);
  await editPanel(page, "first");
  await editor(page).getByLabel("Title").fill("Local edit");
  await expect(button(page, "Save")).toBeVisible();
  world.write("standin", "overview", dashboard("standin", "Remote edit", [stat("first", { x: 0, y: 0, w: 6, h: 4 }, { title: "Remote title" })]), "editor-b");
  await button(page, "Save").click();
  const conflict = page.locator(".board-live-actions");
  await expect(conflict.getByRole("button", { name: "Save mine over it" })).toBeVisible();

  // Mine over 6, held: it names 6, and while it flies the conflict's actions are gone.
  hold = held();
  await conflict.getByRole("button", { name: "Save mine over it" }).click();
  await expect.poll(() => puts(world).length).toBe(2);
  expect(puts(world)[1].headers["if-match"]).toBe('"6"');
  await expect(conflict.getByRole("button")).toHaveCount(0);
  // Version 6 opened another way is still another board than the draft's, made from 5.
  const box = dialogs(page);
  await button(page, "History").click();
  await page.locator("aside.history").getByRole("button", { name: "Open version 6" }).click();
  await expect.poll(() => box.asked).toEqual(["Leave without saving your changes to Mine 5?"]);
  expect(search(page).get("dv")).toBeNull();

  // The PUT refused as busy: the draft is made from 5 still, and its Save again names 5.
  world.busy = true;
  hold.letGo();
  hold = null;
  await expect(conflict.getByRole("button", { name: "Save again" })).toBeVisible();
  await expect(draftWords(page)).toHaveText("Changes not saved, made from version 5");
  world.busy = false;
  await conflict.getByRole("button", { name: "Save again" }).click();
  await expect.poll(() => puts(world).length).toBe(3);
  expect(puts(world)[2].headers["if-match"]).toBe('"5"');
  await expect(conflict.getByRole("button", { name: "Save mine over it" })).toBeVisible();
  expect(world.head("standin", "overview").version).toBe(6n);
  expect(await violations(page)).toEqual([]);
});

test("a save the server refuses against a newer project is the save's refusal, not the draft's check", async ({ page, context }) => {
  const { world, api } = landing([ONE]);
  // Version 3 of the project has no requests_total; version 2, which the draft is checked against, has.
  world.check = (_text, _project, version) => (version === 3n ? [{ at: "/panels/0/queries/0/name", why: "no metric requests_total in this version of the project" }] : []);
  await serve(context, api);
  await open(page, FOLLOWING);
  await editPanel(page, "first");
  await editor(page).getByLabel("Title").fill("Saved");
  await expect(button(page, "Save")).toBeVisible();
  const kept = world.projects.get("standin")!;
  world.change("standin", kept[kept.length - 1].text, "editor-b");
  await button(page, "Save").click();
  await expect.poll(() => puts(world).length).toBe(1);
  await expect(live(page)).toHaveText(
    "Not saved: the server checks a save against the project as it is now, not version 2 as these changes were checked, and found 1 problem: no metric requests_total in this version of the project (/panels/0/queries/0/name).",
  );
  // The draft's own check, of version 2, stands: its preview is drawn, and no problem is put on its text.
  await expect(title(page, "first")).toHaveText("Saved");
  await expect(editor(page).locator("[data-problem]")).toHaveCount(0);
  await expect(button(page, "Save")).toHaveCount(0);
  await editor(page).getByRole("button", { name: "Close" }).click();
  await button(page, "{ } JSON").click();
  await expect(page.locator("aside.json-pane .json-status")).toHaveText("This text checked: the grid shows it.");
  await expect(page.locator("aside.json-pane .json-problems")).toHaveCount(0);
  expect(await violations(page)).toEqual([]);
});

test("a check that failed is said only while its revision is the draft's newest", async ({ page, context }) => {
  const gates: ReturnType<typeof held>[] = [];
  let n = 0;
  const { world, api } = landing([ONE], async (url) => {
    if (url.pathname !== "/v1/check/dashboard" || gates.length === 0) return undefined;
    const mine = n++;
    await gates[mine]?.until;
    return mine === 0 ? new Status(503, "busy: send it again") : undefined;
  });
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  gates.push(held(), held());
  await editPanel(page, "first");
  await editor(page).getByLabel("Title").fill("One");
  await expect.poll(() => n).toBe(1);
  await editor(page).getByLabel("Title").fill("Two");
  // Revision 1's check fails while revision 2 waits for its own.
  gates[0].letGo();
  await expect.poll(() => n).toBe(2);
  await page.waitForTimeout(300);
  await expect(live(page)).not.toContainText("could not be checked");
  gates[1].letGo();
  await expect(button(page, "Save")).toBeVisible();
  await expect(title(page, "first")).toHaveText("Two");
  expect(world.of("/v1/check/dashboard").length).toBeGreaterThan(0);
  expect(await violations(page)).toEqual([]);
});

/** The first check asked after `arm()` is held, and never answered; the rest are answered. Counts the checks asked since. */
function firstCheckHung() {
  const box = { armed: false, asked: 0 };
  const also: Answerer = async (url) => {
    if (url.pathname !== "/v1/check/dashboard" || !box.armed) return undefined;
    if (box.asked++ === 0) await new Promise<never>(() => {});
    return undefined;
  };
  return { box, also };
}

// The check's one flight was held by a check no draft wanted any more: revision 2's check waited
// for revision 1's to land, and one that never landed kept Save from being offered for good,
// with nothing said.
test("a check that never answers keeps no later revision's check from being asked and taken", async ({ page, context }) => {
  const { box, also } = firstCheckHung();
  const { api } = landing([ONE], also);
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  box.armed = true;
  await editPanel(page, "first");
  await editor(page).getByLabel("Title").fill("One");
  await expect.poll(() => box.asked).toBe(1);
  await editor(page).getByLabel("Title").fill("Two");
  await expect(button(page, "Save")).toBeVisible();
  await expect(title(page, "first")).toHaveText("Two");
  expect(box.asked).toBe(2);
  await expect(live(page)).not.toContainText("could not be checked");
  expect(await violations(page)).toEqual([]);
});

// Not reported: the check left flying belonged to a draft discarded since.
test("a check of a discarded draft that never answers keeps the next draft's check from nothing", async ({ page, context }) => {
  const { box, also } = firstCheckHung();
  const { api } = landing([ONE], also);
  await serve(context, api);
  await open(page, FOLLOWING);
  await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
  box.armed = true;
  await editPanel(page, "first");
  await editor(page).getByLabel("Title").fill("Discarded");
  await expect.poll(() => box.asked).toBe(1);
  await button(page, "Discard changes").click();
  await expect(button(page, "Edit")).toHaveAttribute("aria-pressed", "false");
  await editPanel(page, "first");
  await editor(page).getByLabel("Title").fill("Kept");
  await expect(button(page, "Save")).toBeVisible();
  await expect(title(page, "first")).toHaveText("Kept");
  expect(await violations(page)).toEqual([]);
});

/** A following draft at version 2 of the project, then a refresh that reads version 3, whose parts are others. */
async function draftUnderNewerProject(page: Page, context: import("@playwright/test").BrowserContext) {
  const { world, api } = landing([ONE]);
  await serve(context, api);
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  await open(page, FOLLOWING);
  await editPanel(page, "first");
  await editor(page).getByLabel("Title").fill("Mine, edited");
  await expect(button(page, "Save")).toBeVisible();
  const kept = world.projects.get("standin")!;
  const doc = JSON.parse(kept[kept.length - 1].text) as { parts: { id: string }[] };
  world.change("standin", `${JSON.stringify({ ...doc, parts: [{ id: "only-in-three" }] }, null, 2)}\n`, "editor-b");
  await page.clock.fastForward(30_000);
  await expect.poll(() => world.of("/v1/check/dashboard").some((a) => a.url.searchParams.get("project_version") === "3")).toBe(true);
  return { world, partsOfTwo: doc.parts.map((p) => p.id) };
}

test("a panel added to a draft starts from the project version the draft is checked against", async ({ page, context }) => {
  const { partsOfTwo } = await draftUnderNewerProject(page, context);
  await button(page, "+ Panel").click();
  await page.getByRole("dialog", { name: "Add a panel" }).getByRole("button", { name: /^The living drawing/ }).click();
  await editor(page).getByRole("button", { name: "Close" }).click();
  await button(page, "{ } JSON").click();
  const text = JSON.parse(await page.getByRole("textbox", { name: "The dashboard's JSON" }).inputValue()) as { panels: { type: string; options: { parts: { part: string }[] } }[] };
  const added = text.panels.find((p) => p.type === "living-drawing")!;
  expect(added.options.parts.map((p) => p.part)).toEqual(partsOfTwo.slice(0, 200));
  expect(await violations(page)).toEqual([]);
});

test("the bar's keys, Follow and version are of the draft's frame, not of the project version read since", async ({ page, context }) => {
  await draftUnderNewerProject(page, context);
  const box = dialogs(page);
  // V moved by a key: the page is held on the draft's board, and nothing asks to leave it.
  await page.locator("main#main").focus();
  await page.keyboard.press("[");
  await expect.poll(() => search(page).get("pv")).toBe("2");
  expect(search(page).get("dv")).toBe("1");
  await expect(page.getByTestId("version")).toHaveText("Version 1, held, with version 2 of the project");
  // Following again, then held by Follow: the same board.
  await button(page, "Follow").click();
  await expect.poll(() => search(page).get("pv")).toBeNull();
  await button(page, "Follow").click();
  await expect.poll(() => search(page).get("pv")).toBe("2");
  expect(box.asked).toEqual([]);
  await expect(button(page, "Save")).toBeVisible();
  expect(await violations(page)).toEqual([]);
});

for (const version of ["1.5", "1e400"]) {
  test(`a check answered with project_version ${version} is one check that could not be had, not asked again`, async ({ page, context }) => {
    let wrong = false;
    const { world, api } = landing([ONE], (url) =>
      url.pathname === "/v1/check/dashboard" && wrong ? new Reply(200, {}, `{"ok":true,"schema":"infrensic.dashboard/1","project_version":${version}}`) : undefined,
    );
    await serve(context, api);
    await open(page, FOLLOWING);
    await expect(panel(page, "first")).toHaveAttribute("data-drawn", "yes");
    wrong = true;
    const before = world.of("/v1/check/dashboard").length;
    await editPanel(page, "first");
    await editor(page).getByLabel("Title").fill("One");
    await expect(live(page)).toHaveText("These changes could not be checked: the server answered for no version of the project standin, not version 2, the draft's.");
    await page.waitForTimeout(1200);
    expect(world.of("/v1/check/dashboard").length).toBe(before + 1);
    await expect(button(page, "Save")).toHaveCount(0);
    expect(await violations(page)).toEqual([]);
  });
}
