// A gate's check of one board: opens it, waits at most 15 s for every wanted panel to be drawn,
// reads what the board says of itself (board-readout.mjs), and prints the judge's lines
// (board-judge.mjs), one a line: "ok ID" or "FAIL ID: WHY". Exits 1 unless every line is ok.
// usage: node scripts/board-check.mjs LINK_FILE SEARCH WANT_FILE [READOUT_FILE]
// LINK_FILE holds the page's link with its token, as `infr-server ui-link` gives it; SEARCH is the
// board's address ("?view=board&project=P&dash=S&dv=…"); WANT_FILE is the want, as JSON (see
// board-judge.mjs); READOUT_FILE, when given, is where the readout judged is written, as JSON, for
// a gate to set each figure the board showed beside its truth. Runs the Chromium under
// target/ms-playwright (PLAYWRIGHT_BROWSERS_PATH).
// First, before Playwright reads DEBUG (navigation.mjs).
import { failsInWords, goto, wordsOf } from "./navigation.mjs";
import { chromium } from "@playwright/test";
import { readFileSync, writeFileSync } from "node:fs";
import { judge, readWant } from "./board-judge.mjs";
import { addressOf, readout, waitForBoard } from "./board-readout.mjs";

const [linkFile, search, wantFile, readoutFile] = process.argv.slice(2);
if (!linkFile || search === undefined || !wantFile) {
  console.error("usage: board-check.mjs LINK_FILE SEARCH WANT_FILE");
  process.exit(1);
}
const link = readFileSync(linkFile, "utf8").trim();
// Never the token: whatever fails from here and is not caught below, its words are printed without it.
failsInWords(link);
const want = readWant(readFileSync(wantFile, "utf8"));

const browser = await chromium.launch();
let ok = false;
try {
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1 });
  await goto(page, addressOf(link, search), link);
  await waitForBoard(page, want.panels ?? [], 15_000);
  const read = await readout(page);
  if (readoutFile) writeFileSync(readoutFile, `${JSON.stringify(read, null, 2)}\n`);
  const judged = judge(read, want);
  for (const line of judged.lines) console.log(line);
  ok = judged.ok;
} catch (e) {
  // Never the token: a failed navigation's words name the address it was given.
  console.log(`FAIL board: ${wordsOf(e, link)}`);
} finally {
  await browser.close();
}
process.exit(ok ? 0 : 1);
