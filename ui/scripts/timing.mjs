// How long the page takes, through Chromium, against the timing targets: first figures (the
// band and Hosts' strip) within 1 s, every visible panel of Hosts and of a service's page within
// 3 s, the map within 1 s. Each view is opened cold (a new browser context) and then
// warm (opened again in the same context).
//
// A project's board is timed too, in a browser context of its own: cold, then warm in that
// context, on `?view=board&project=P&range=1h`. Each gives, in ms from asking for the address:
// - `opening`: the end of the check's answer (`/v1/check/dashboard`);
// - `first figures`: the grid's N cells there and every drawing among them
//   (`[data-type=living-drawing]`) drawn, with everything expected of the drawings shown, each
//   with its value (`data-value`);
// - `every panel`: exactly N `[data-panel][data-drawn=yes]`, then settled (nothing reading for a
//   second); the board must have exactly N panels;
// - `requests`: each `/v1/` request's path, `start` and length (`ms`), from the browser's resource
//   timings, in the order asked.
//
// usage: node scripts/timing.mjs LINK_FILE OUT_JSON [SERVICE_SEL] [--project P] [--panels N]
//        [--want WANT_FILE | --figures ID,ID,...] [--held "from=F&to=T&v=V&k=K"]
// --held times every view and the board held on that hour, in place of a following page's
// `range=1h`: a kept hour replayed (lab/tests/page_replay.sh) has nothing in the last hour of now.
// SERVICE_SEL is a workload as the address takes it; without it, the first Services lists.
// P is the project whose landing is timed: `--project`, else the link's own `project=`; with
// neither, no board is timed. N is 12 unless given.
// What is expected are the figures `--figures` names ("flow/web/0,flow/store/0"), else WANT_FILE's
// (board-check.mjs's want) `figures` and the `edges` it holds to a value (a `value`, or dots of
// "dotsOf"), each shown with its value. Every figure `--figures` names counts, whatever its
// panel's type; of a want's, every one counts but those of a panel the grid has as another type
// than a drawing. One of a panel the grid does not have holds the mark back for good. With neither, `first figures` is null (not timed), and stderr says so: a figure a
// drawing shows later cannot be told from one it will never show. A gate gives one of them.
// No word printed carries the link's token.
// First, before Playwright reads DEBUG (navigation.mjs).
import { failsInWords, goto } from "./navigation.mjs";
import { chromium } from "@playwright/test";
import { readFileSync, writeFileSync } from "node:fs";
import { settled } from "./settled.mjs";

const args = process.argv.slice(2);
const flag = (name) => {
  const at = args.indexOf(name);
  if (at < 0) return null;
  const value = args[at + 1];
  if (value === undefined || value.startsWith("--")) throw new Error(`timing.mjs: ${name} needs a value`);
  args.splice(at, 2);
  return value;
};
const projectGiven = flag("--project");
const panels = Number(flag("--panels") ?? 12);
if (!Number.isInteger(panels) || panels < 1) throw new Error("timing.mjs: --panels takes a whole number above 0");
const figuresGiven = flag("--figures");
const heldGiven = flag("--held");
if (heldGiven !== null && !/^from=\d+&to=\d+&v=\d+&k=\d+$/.test(heldGiven)) throw new Error("timing.mjs: --held takes from=F&to=T&v=V&k=K");
/** What each timed address is of: the last hour, following, or the hour held. */
const span = heldGiven ?? "range=1h";
const wantFile = flag("--want");
if (figuresGiven !== null && wantFile !== null) throw new Error("timing.mjs: --figures or --want, not both");
/** What the drawings must show with its value: a figure ("flow/web/0") or an edge ("flow/web>store"), by its panel. */
const expectedOf = (name, kind, named = false) => {
  const slash = name.indexOf("/");
  return { panel: slash < 0 ? name : name.slice(0, slash), kind, name, edge: kind === "edge" ? name.slice(slash + 1) : null, named };
};
/** A want's figures, and its edges held to a value (a value bound, or dots of the rate shown). */
function expectedOfWant(want) {
  const edges = Object.entries(want.edges ?? {}).filter(([, held]) => held && typeof held === "object" && (held.value !== undefined || held.dots === "dotsOf"));
  return [...Object.keys(want.figures ?? {}).map((f) => expectedOf(f, "figure")), ...edges.map(([e]) => expectedOf(e, "edge"))];
}
const expected =
  figuresGiven !== null
    ? figuresGiven.split(",").map((f) => f.trim()).filter((f) => f).map((f) => expectedOf(f, "figure", true))
    : wantFile !== null
      ? expectedOfWant(JSON.parse(readFileSync(wantFile, "utf8")))
      : null;
if (expected !== null && expected.length === 0) throw new Error("timing.mjs: the figures expected are none");
const [linkFile, outFile, given] = args;
if (!linkFile || !outFile) throw new Error("usage: timing.mjs LINK_FILE OUT_JSON [SERVICE_SEL] [--project P] [--panels N] [--want WANT_FILE | --figures ID,ID,...]");
const linkText = readFileSync(linkFile, "utf8").trim();
// Never the token: whatever fails from here, its words are printed without it.
failsInWords(linkText);
const link = new URL(linkText);
// The link's origin and path; its own search, if any, only names the project.
const base = `${link.origin}${link.pathname}`;
const fragment = link.hash.slice(1);
const project = projectGiven ?? link.searchParams.get("project");

/** Milliseconds from asking for SEARCH until each of MARKS holds; "settled" is the last panel done reading (settled.mjs). */
async function time(page, search, marks) {
  const start = Date.now();
  await goto(page, `${base}${search}#${fragment}`, linkText);
  const out = {};
  for (const [name, selector] of marks) {
    if (selector === "settled") {
      out[name] = Math.round((await settled(page)) - start);
    } else {
      await page.locator(selector).first().waitFor({ timeout: 60000 });
      out[name] = Date.now() - start;
    }
  }
  return out;
}

/**
 * Watches a board from before its first script, every 10 ms: when the grid's drawings first had
 * all they are expected to show, when N panels were first drawn, how many are drawn now, and
 * since when nothing reads. Installed on a context, it runs only on a board's address.
 *
 * The drawings are every living drawing of the grid, once it has its N cells, each drawn. They
 * must show every one EXPECTED of their panels, each with its value: a figure by its data-figure,
 * an edge by its data-edge's data-value or its figure's (as board-readout.mjs reads it); those of
 * a panel the grid has as another type are not the drawings', and those of a panel it does not
 * have are never shown. With none expected there is no first figures mark: what a
 * drawing has not shown yet cannot be waited for.
 */
function watchBoard({ n, expected }) {
  if (!/[?&]view=board(&|$)/.test(location.search)) return;
  performance.setResourceTimingBufferSize(5000);
  const marks = { first: null, all: null, drawn: 0, total: 0, quietFrom: null };
  window.__boardMarks = marks;
  const valued = (drawing, e) => {
    const named = (name) => [...drawing.querySelectorAll("[data-figure]")].some((f) => f.getAttribute("data-figure") === name && f.hasAttribute("data-value"));
    if (e.kind === "figure") return named(e.name);
    return [...drawing.querySelectorAll("[data-edge]")].some((g) => g.getAttribute("data-edge") === e.edge && g.hasAttribute("data-value")) || named(e.name);
  };
  /**
   * Whether the grid's drawings show, each with its value, every one expected of them. A figure
   * named (--figures) is required in its panel whatever that panel's type. Of a want's, only one of
   * a panel the grid has as another type (a stat's figure) is not the drawings'; one of a panel the
   * grid does not have is expected all the same, and never shown.
   */
  const figuresShown = () => {
    const cells = [...document.querySelectorAll(".board-cell [data-panel]")];
    const drawings = cells.filter((p) => p.getAttribute("data-type") === "living-drawing");
    if (cells.length < n || drawings.length === 0 || !drawings.every((d) => d.getAttribute("data-drawn") === "yes" && d.hasAttribute("data-values"))) return false;
    const byId = new Map(cells.map((c) => [c.getAttribute("data-panel"), c]));
    const others = new Set(cells.filter((p) => p.getAttribute("data-type") !== "living-drawing").map((p) => p.getAttribute("data-panel")));
    const mine = expected.filter((e) => e.named || !others.has(e.panel));
    return mine.length > 0 && mine.every((e) => byId.has(e.panel) && valued(byId.get(e.panel), e));
  };
  setInterval(() => {
    const now = performance.now();
    if (expected !== null && marks.first === null && figuresShown()) marks.first = now;
    marks.drawn = document.querySelectorAll('[data-panel][data-drawn="yes"]').length;
    marks.total = document.querySelectorAll("[data-panel]").length;
    // At least N: a board of more is told apart once it has settled, by its count.
    if (marks.all === null && marks.drawn >= n) marks.all = now;
    const reading = !document.querySelector("main#main") || document.querySelector(".waiting, [aria-busy=true]") !== null;
    if (reading) marks.quietFrom = null;
    else marks.quietFrom ??= now;
  }, 10);
}

/** A board's marks and requests, in ms from asking for SEARCH. */
async function timeBoard(page, search) {
  const start = Date.now();
  await goto(page, `${base}${search}#${fragment}`, linkText);
  await page
    .waitForFunction(
      (figures) => {
        const m = window.__boardMarks;
        return m && (m.first !== null || !figures) && m.all !== null && m.quietFrom !== null && performance.now() - m.quietFrom >= 1000;
      },
      expected !== null,
      { timeout: 60_000, polling: 50 },
    )
    .catch(async () => {
      const m = await page.evaluate(() => window.__boardMarks ?? null);
      throw new Error(`the board ${search} did not come within 60 s: ${JSON.stringify(m)}`);
    });
  const seen = await page.evaluate(() => ({
    marks: window.__boardMarks,
    origin: performance.timeOrigin,
    requests: performance
      .getEntriesByType("resource")
      .map((e) => ({ url: new URL(e.name), start: e.startTime, ms: e.duration, end: e.responseEnd }))
      .filter((e) => e.url.pathname.startsWith("/v1/"))
      .map((e) => ({ path: e.url.pathname + e.url.search, start: e.start, ms: e.ms, end: e.end })),
  }));
  const { marks } = seen;
  if (marks.drawn !== panels || marks.total !== panels) throw new Error(`the board ${search} has ${marks.total} panels, ${marks.drawn} drawn: not exactly ${panels}`);
  const at = (t) => Math.round(seen.origin + t - start);
  const check = seen.requests.find((r) => r.path.startsWith("/v1/check/dashboard"));
  return {
    opening: check ? at(check.end) : null,
    "first figures": marks.first === null ? null : at(marks.first),
    "every panel": at(Math.max(marks.all, marks.quietFrom)),
    requests: seen.requests.map((r) => ({ path: r.path, start: at(r.start), ms: Math.round(r.ms) })),
  };
}

const browser = await chromium.launch();
const results = {};
let sel = given;
for (const pass of ["cold", "warm"]) {
  const context = pass === "cold" ? await browser.newContext({ viewport: { width: 1440, height: 900 } }) : results._context;
  results._context = context;
  const page = await context.newPage();
  results[`hosts ${pass}`] = await time(page, `?view=hosts&${span}`, [["first figures", "[data-testid=strip-busy]"], ["every panel", "settled"]]);
  if (!sel) {
    await time(page, `?view=services&${span}`, [["listed", "settled"]]);
    sel = await page.evaluate(() => new URLSearchParams(document.querySelector('main a[href*="sel="]')?.getAttribute("href")?.split("?")[1] ?? "").get("sel"));
  }
  if (sel) results[`service ${pass}`] = await time(page, `?view=services&${span}&sel=${encodeURIComponent(sel)}`, [["first panel", "figure.chart"], ["every panel", "settled"]]);
  results[`map ${pass}`] = await time(page, `?view=map&${span}`, [["drawn", ".map-stage[data-laid-ms]"]]);
  await page.close();
}
await results._context.close();
delete results._context;
results.service = sel ?? null;

// The board: cold in a context of its own, then warm in it.
if (project) {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  if (expected === null) console.error("timing.mjs: no figures expected (--want or --figures): first figures is not timed, as what the drawings have not shown yet cannot be waited for");
  await context.addInitScript(watchBoard, { n: panels, expected });
  const search = `?view=board&project=${encodeURIComponent(project)}&${span}`;
  for (const pass of ["cold", "warm"]) {
    const page = await context.newPage();
    results[`board ${pass}`] = await timeBoard(page, search);
    await page.close();
  }
  await context.close();
  const names = (kind) => (expected === null ? null : expected.filter((e) => e.kind === kind).map((e) => e.name));
  results.board = { project, panels, figures: names("figure"), edges: names("edge") };
} else {
  console.error("timing.mjs: no project given (--project P, or project= in the link): no board timed");
  results.board = null;
}
await browser.close();
writeFileSync(outFile, JSON.stringify(results, null, 2));
console.log(JSON.stringify(results));
