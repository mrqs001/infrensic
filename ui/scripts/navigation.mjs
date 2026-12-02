// What the gate's scripts that open a page share: the page's address is given with its token in the
// fragment, and nothing they print may carry it. Playwright's errors name the address they failed
// on ("net::ERR_CONNECTION_REFUSED at http://…/#token=…", "navigating to …"), so every word a
// script prints goes through `redact`, every navigation through `goto`, and whatever fails and is
// not caught through `failsInWords`.
//
// Playwright's own debugging (DEBUG=pw:…) prints before any of that can redact it: pw:api says
// each address navigated to, fragment and all, and pw:channel, pw:protocol and pw:server each
// message to the browser, the token among them. So this module, which every script that opens a
// page imports before Playwright, turns those off in DEBUG while Playwright has not yet read it,
// and says so on stderr; the rest of what DEBUG asks (pw:browser, pw:install, anything not
// Playwright's) is left on.

/** Playwright's debug names that print what the page is given: its address, or the messages to it. */
const CARRIERS = ["pw:api", "pw:channel*", "pw:protocol", "pw:server*", "pw:error", "pw:recorder"];
if (process.env.DEBUG) {
  process.env.DEBUG = [process.env.DEBUG, ...CARRIERS.map((n) => `-${n}`)].join(",");
  const name = (process.argv[1] ?? "").split("/").pop();
  console.error(`${name}: Playwright's ${CARRIERS.join(", ")} are off: they print the page's address, which holds the token`);
}

/** The secrets of a link: its fragment, and each value in it, as given and as URLs encode them. */
function secretsOf(link) {
  const at = link.indexOf("#");
  if (at < 0) return [];
  const fragment = link.slice(at + 1);
  const values = [...new URLSearchParams(fragment).values()];
  const out = new Set([fragment, ...values, ...values.map(encodeURIComponent)].filter((s) => s.length > 0));
  // The longest first, so that the fragment goes whole before its values.
  return [...out].sort((a, b) => b.length - a.length);
}

/** TEXT with every secret of LINK replaced by "…". */
export function redact(text, link) {
  let out = String(text);
  for (const s of secretsOf(link)) out = out.split(s).join("…");
  return out;
}

/** An error's words, with LINK's secrets out of them. */
export function wordsOf(e, link) {
  return redact(e instanceof Error ? e.message : String(e), link);
}

/**
 * From here on, whatever fails and is not caught (a throw, a rejection, a top-level await) is said
 * on stderr as "SCRIPT: WORDS", with LINK's secrets out of its words, and the script ends with
 * status 1: never Node's own report, which prints the error, its stack and its source line whole.
 * Every script that opens a page with the link calls it once it has read the link.
 */
export function failsInWords(link) {
  const name = (process.argv[1] ?? "").split("/").pop();
  const fail = (e) => {
    console.error(`${name}: ${wordsOf(e, link)}`);
    process.exit(1);
  };
  process.on("uncaughtException", fail);
  process.on("unhandledRejection", fail);
}

/** `page.goto(address)`; a failure is thrown again with LINK's secrets out of its words, and no stack. */
export async function goto(page, address, link, options) {
  try {
    return await page.goto(address, options);
  } catch (e) {
    const clean = new Error(wordsOf(e, link));
    clean.stack = clean.message;
    throw clean;
  }
}
