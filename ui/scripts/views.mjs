// Every view of the page as a picture, at 1440x900.
// usage: node scripts/views.mjs LINK_FILE OUT_DIR [NAME::SEARCH::WAIT_FOR[::WIDTHxHEIGHT[::CLICKS[::OPENS[::LANDS]]]]] ...]
// Without shots given, the page's views as the fixture holds them. SEARCH is the address's query;
// WAIT_FOR a selector to wait for before the picture, or "settled": drawn, and no panel reading
// for a second. "Ns+WAIT_FOR" first lets the page run for N seconds, so that a following page
// has refreshed: "65s+settled" is after two of its 30 s refreshes. WIDTHxHEIGHT, 1440x900 when
// not given or empty, is the window's size. CLICKS are selectors joined by "&&", clicked in
// order once WAIT_FOR holds, before the picture:
//   "board-edit::?view=board&project=orchard::settled::::role=button[name=Edit]&&[data-panel=failed]"
// A wait that runs out, a selector not found or a click that fails ends the run with status 1,
// for every shot, and that shot is not pictured. Each shot pictured prints "NAME: pictured".
// Each shot is taken on a page of its own, so nothing a shot before opened is in it. Before the
// picture, after the last click, the page must show what the shot asks, or the run ends:
// - its address says every part SEARCH names as SEARCH says it (view=, project=, dash=, dv=, …:
//   a board that settled on dv=5 when dv=3 was asked is refused); parts it adds are not judged.
//   LANDS, when given, is judged in its place: an old address the page rewrites, such as
//   `?view=overview`, is pictured on what it must land on;
// - with no clicks, no drawer or editor is open;
// - with clicks, the last click shows what was not shown just before it: OPENS, a selector, when
//   given ("aside.editor"); without it, something open over the view (a drawer, a panel's
//   editor, a sheet, the Add dialog). A last click that opens nothing is not pictured, though a
//   click before it opened something.
// No word printed carries the link's token.
// Runs the Chromium under target/ms-playwright (PLAYWRIGHT_BROWSERS_PATH).
// First, before Playwright reads DEBUG (navigation.mjs).
import { failsInWords, goto, wordsOf } from "./navigation.mjs";
import { chromium } from "@playwright/test";
import { readFileSync, mkdirSync } from "node:fs";
import { resolve } from "node:path";
import { settled } from "./settled.mjs";

const [linkFile, outDir, ...given] = process.argv.slice(2);
if (!linkFile || !outDir) throw new Error("usage: views.mjs LINK_FILE OUT_DIR [NAME::SEARCH::WAIT_FOR[::WIDTHxHEIGHT[::CLICKS[::OPENS[::LANDS]]]]] ...]");
mkdirSync(outDir, { recursive: true });
const link = readFileSync(linkFile, "utf8").trim();
// Never the token: whatever fails from here and is not caught below, its words are printed without it.
failsInWords(link);
const shots = given.length
  ? given.map((g) => g.split("::"))
  : [
      ["services", "?view=services", ".services table"],
      ["map", "?view=map", ".map-stage[data-laid-ms]"],
      ["logs", "?view=logs", "table.lines"],
      ["traces", "?view=traces", ".traces table"],
      ["platform", "?view=platform", "figure.chart"],
      ["ports", "?view=ports", ".ports table"],
      ["hosts", "?view=hosts", "figure.chart"],
    ];
// A service's page, and a view with something open, when the fixture's services are there.
const sel = encodeURIComponent("host:00000000000000000000000000000001,Unit,-,web.service");
if (!given.length)
  shots.push(
    ["service", `?view=services&sel=${sel}`, "[data-testid=req-routes-latest]"],
    ["map-selected", `?view=map&sel=${sel}`, "[data-testid=cpu-latest]"],
    ["logs-preset", "?view=logs&preset=routes&where=service%3Dorchard-api&where=attr.event_name%3Dhttp_request_completed&where=attr.route!%3D%2Fhealthz&where=attr.route!%3D%2Freadyz", "table.preset-table"],
    ["logs-request", "?view=logs&open=req-04", ".request .waterfall li"],
    ["traces-waterfall", "?view=traces&order=slowest&open=0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b", ".waterfall li"],
  );
for (const [name, , , size] of shots) {
  if (size && !/^\d+x\d+$/.test(size)) {
    console.error(`${name}: the size is WIDTHxHEIGHT, such as 1440x900, not "${size}"`);
    process.exit(1);
  }
}

/** What the page opens over a view: a part's drawer, a panel's editor, a sheet (JSON, History), the Add dialog. */
const SURFACES = ".drawer, aside.editor, aside.sheet, .add-panel, [role=dialog]";

/** What ends the run: the shot's name and what went wrong. */
class Stop extends Error {}
const stop = (why) => () => {
  throw new Stop(why);
};

const browser = await chromium.launch();
let failed = null;
try {
  for (const [name, search, wait, size, clicks, expect, lands] of shots) {
    const [width, height] = (size || "1440x900").split("x").map(Number);
    // A page of its own: the same address again would be a navigation within the last shot's document.
    const page = await browser.newPage({ viewport: { width, height }, deviceScaleFactor: 1 });
    await goto(page, link.replace("/#", `/${search}#`), link);
    const after = /^(\d+)s\+(.*)$/.exec(wait ?? "");
    if (after) await page.waitForTimeout(Number(after[1]) * 1000);
    const until = after ? after[2] : wait;
    if (until === "settled") {
      await settled(page).catch((e) => {
        throw new Stop(`${name}: not settled: ${e.message}`);
      });
    } else if (until) {
      await page.locator(until).first().waitFor({ timeout: 15_000 }).catch(stop(`${name}: ${until} not seen within 15 s`));
    }
    const clicked = (clicks ?? "").split("&&").map((c) => c.trim()).filter((c) => c);
    // What the last click must open: OPENS, else any surface over the view.
    const surface = expect || SURFACES;
    for (const [i, click] of clicked.entries()) {
      const target = page.locator(click).first();
      await target.waitFor({ state: "visible", timeout: 15_000 }).catch(stop(`${name}: ${click} not found within 15 s`));
      // What is shown just before the last click: that click must show something else.
      if (i === clicked.length - 1) await page.evaluate((s) => (window.__openBefore = new Set([...document.querySelectorAll(s)].filter((el) => el.checkVisibility() && el.getBoundingClientRect().width > 0))), surface);
      await target.click({ timeout: 5_000 }).catch((e) => {
        throw new Stop(`${name}: the click on ${click} failed: ${e.message.split("\n")[0]}`);
      });
      await page.waitForTimeout(300);
    }
    await page.waitForTimeout(700);
    // The surface asked, before its picture: the view and every part of SEARCH as asked, and what the clicks open.
    const asked = new URLSearchParams(lands || search);
    const shown = await page.evaluate((s) => {
      const seen = (el) => el.checkVisibility() && el.getBoundingClientRect().width > 0;
      const before = window.__openBefore ?? new Set();
      return {
        search: location.search,
        open: document.querySelector(".drawer, aside.editor") !== null,
        opened: [...document.querySelectorAll(s)].some((el) => !before.has(el) && seen(el)),
      };
    }, surface);
    const is = new URLSearchParams(shown.search);
    const view = asked.get("view");
    if (view !== null && is.get("view") !== view) throw new Stop(`${name}: the page is on view ${is.get("view") ?? "none"}, not ${view}`);
    const differs = [...new Set(asked.keys())].flatMap((k) => {
      const [want, got] = [asked.getAll(k).join(", "), is.getAll(k).join(", ")];
      if (!is.has(k)) return [`it does not say ${k}, asked as ${want}`];
      return got === want ? [] : [`the page shows ${k}=${got}, not ${k}=${want}, the one asked`];
    });
    if (differs.length > 0) throw new Stop(`${name}: ${differs.join("; ")}`);
    if (clicked.length === 0 && shown.open) throw new Stop(`${name}: a drawer or an editor is open, and the shot clicks nothing`);
    if (clicked.length > 0 && expect) {
      if (!(await page.locator(expect).first().isVisible())) throw new Stop(`${name}: after its last click, ${expect} is not shown`);
      if (!shown.opened) throw new Stop(`${name}: after its last click, no ${expect} is shown that was not before it`);
    } else if (clicked.length > 0 && !shown.opened) {
      throw new Stop(`${name}: after its last click, nothing is open over the view that was not before it (${SURFACES})`);
    }
    await page.screenshot({ path: resolve(outDir, `${name}.png`) });
    await page.screenshot({ path: resolve(outDir, `${name}-full.png`), fullPage: true });
    console.log(`${name}: pictured`);
    await page.close();
  }
} catch (e) {
  // Never the token: a failed navigation's words name the address it was given.
  failed = e instanceof Stop ? wordsOf(e, link) : `views.mjs: ${wordsOf(e, link)}`;
} finally {
  await browser.close();
}
if (failed !== null) {
  console.error(failed);
  process.exit(1);
}
