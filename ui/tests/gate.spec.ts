import { expect, test, type Page } from "@playwright/test";
import { judge, readWant } from "../scripts/board-judge.mjs";
import { readout, waitForBoard } from "../scripts/board-readout.mjs";
import { boards, example, statsAnswer } from "./boards";
import { HOUR, SECOND, Status, open, serve, type Answerer } from "./mock";
import { buildName } from "../scripts/build-name.mjs";
import { execFile } from "node:child_process";
import { mkdtempSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { createServer, type Server } from "node:http";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

// The gates' judge (scripts/board-judge.mjs) and their reader of a board (scripts/board-readout.mjs),
// which scripts/board-check.mjs runs on the lab's boards. Here the reader reads the mocked
// stand-in's landing as board-check.mjs reads a board, and the judge says what holds of it. The
// judge's own cases need no browser.
test.use({ timezoneId: "UTC" });

const V = 1_800_000_000_000_000_000n + 21_731n * SECOND;
const F = V - HOUR;
const LANDING = example("standin.dashboard.json");
/** A held link to the stand-in's landing at version `dv`. */
const heldAt = (dv: number) => `?view=board&project=standin&dash=overview&dv=${dv}&pv=2&from=${F}&to=${V}&v=${V}&k=7`;
const IDS = ["flow", "requests", "failed", "parts", "answered", "routes", "places"];

/** What the stand-in's landing is held to in its gate: its ids, each named part's and edge's figure above 0, dots on its four edges. */
function standinWant(more: Record<string, unknown> = {}) {
  const above = { above: 0 };
  const edge = { value: above, dots: true };
  return {
    address: heldAt(1),
    build: buildName(),
    panels: IDS,
    figures: Object.fromEntries(["flow/web/0", "flow/web/1", "flow/store/0", "flow/landing/0", "flow/curated/0", "flow/output/0"].map((f) => [f, above])),
    edges: { "flow/web>store": edge, "flow/web>landing": edge, "flow/landing>curated": edge, "flow/curated>output": edge },
    ...more,
  };
}

/** The world's answers for the landing's rankings and its map, which the small world answers with no group. */
const places: Answerer = (url) => {
  if (url.pathname !== "/v1/app/logs/stats") return undefined;
  const by = url.searchParams.getAll("by");
  if (by.includes("attr.route")) return statsAnswer(url, [{ by: { "attr.route": "/items" }, values: { count: 900 } }, { by: { "attr.route": "/" }, values: { count: 300 } }]);
  if (by.includes("attr.geo.country.iso_code")) return statsAnswer(url, [{ by: { "attr.geo.country.iso_code": "PT" }, values: { count: 700 } }, { by: { "attr.geo.country.iso_code": "FR" }, values: { count: 200 } }]);
  return undefined;
};

/** The stand-in's landing as its versions, the world's answers, and the test's own first. */
function standin(texts: string[] = [LANDING], also?: Answerer) {
  return boards({ dashboards: { standin: { overview: texts } } }, async (url, request) => (also ? await also(url, request) : undefined) ?? places(url, request));
}

/** Opens a board and reads it as board-check.mjs does. */
async function readBoard(page: Page, search: string, want: { panels: string[] }) {
  await open(page, search);
  await waitForBoard(page, want.panels, 15_000);
  return readout(page);
}

test.describe("the stand-in's landing, read as the gate reads it", () => {
  test("the whole landing passes", async ({ page, context }) => {
    const { api } = standin();
    await serve(context, api);
    const want = standinWant();
    const { lines, ok } = judge(await readBoard(page, heldAt(1), want), want);
    expect(lines).toEqual(IDS.map((id) => `ok ${id}`));
    expect(ok).toBe(true);
  });

  test("a board short of a panel fails, by its name", async ({ page, context }) => {
    const doc = JSON.parse(LANDING) as { panels: { id: string }[] };
    doc.panels = doc.panels.filter((p) => p.id !== "places");
    const { api } = standin([`${JSON.stringify(doc, null, 2)}\n`]);
    await serve(context, api);
    const want = standinWant();
    const { lines, ok } = judge(await readBoard(page, heldAt(1), want), want);
    expect(lines).toContain("FAIL places: not on the board");
    expect(lines).toContain("ok routes");
    expect(ok).toBe(false);
  });

  test("a panel that only refuses fails", async ({ page, context }) => {
    const words = "fn=rate needs a counter: standin_http_server_requests_total is a gauge";
    const { api } = standin([LANDING], (url) => {
      const q = url.searchParams;
      if (url.pathname === "/v1/app/series" && q.get("name") === "standin_http_server_requests_total" && q.getAll("where").length === 0 && q.getAll("by").length === 0) return new Status(400, words);
      return undefined;
    });
    await serve(context, api);
    const want = standinWant();
    const { lines, ok } = judge(await readBoard(page, heldAt(1), want), want);
    const line = lines.find((l) => l.startsWith("FAIL requests:"));
    expect(line).toBeDefined();
    expect(line).toContain(words);
    expect(lines).toContain("ok answered");
    expect(ok).toBe(false);
  });

  test("a figure outside what it is held to fails", async ({ page, context }) => {
    const { api } = standin([LANDING], (url) => {
      const q = url.searchParams;
      if (url.pathname !== "/v1/app/series" || q.get("name") !== "standin_http_server_requests_total" || q.getAll("by").length > 0) return undefined;
      const failed = q.getAll("where").some((w) => w.includes("=~5"));
      return seriesOf(url, failed ? 0.4 : 2);
    });
    await serve(context, api);
    const want = standinWant({ figures: { ...standinWant().figures, "flow/web/0": { near: 0.02, within: 0.03 } } });
    const { lines, ok } = judge(await readBoard(page, heldAt(1), want), want);
    expect(lines).toContain("FAIL flow: figure flow/web/0 is 0.2, wanted 0.02 within 0.03");
    expect(ok).toBe(false);
  });

  test("an edge that should carry dots and has none fails", async ({ page, context }) => {
    const { api } = standin([LANDING], (url) => {
      const q = url.searchParams;
      if (url.pathname === "/v1/app/series" && q.getAll("where").includes("label.stage=curated")) return seriesOf(url, 0);
      return undefined;
    });
    await serve(context, api);
    const want = standinWant();
    const { lines, ok } = judge(await readBoard(page, heldAt(1), want), want);
    const line = lines.find((l) => l.startsWith("FAIL flow:"));
    expect(line).toContain("edge landing>curated has no dots, wanted some");
    expect(ok).toBe(false);
  });

  test("a page of another build fails", async ({ page, context }) => {
    const { api } = standin();
    await serve(context, api);
    const want = standinWant({ build: "abc1234" });
    const read = await readBoard(page, heldAt(1), want);
    expect(read.build).toBe(buildName());
    const { lines, ok } = judge(read, want);
    expect(lines[0]).toBe(`FAIL build: the page is ${buildName()}, wanted abc1234`);
    // Every panel holds: only the build fails.
    expect(lines.slice(1)).toEqual(IDS.map((id) => `ok ${id}`));
    expect(ok).toBe(false);
  });

  test("a page that settled on another address fails", async ({ page, context }) => {
    // Versions 1 and 2 of the landing are one text: the page held on 1 draws all it can.
    const { api } = standin([LANDING, LANDING]);
    await serve(context, api);
    const want = standinWant({ address: heldAt(2) });
    const read = await readBoard(page, heldAt(1), want);
    const { lines, ok } = judge(read, want);
    expect(lines[0]).toBe("FAIL address: dv is 1, wanted 2");
    expect(lines).toContain("ok requests");
    expect(ok).toBe(false);
  });

  test("the reader reads what each panel drew", async ({ page, context }) => {
    const { api } = standin();
    await serve(context, api);
    const read = await readBoard(page, heldAt(1), { panels: IDS });
    expect(read.address).toBe(heldAt(1));
    expect(read.panels.map((p: { id: string }) => p.id)).toEqual(IDS);
    const requests = read.panels.find((p: { id: string }) => p.id === "requests");
    expect(requests).toMatchObject({ type: "stat", drawn: true, values: 1, said: [], figures: { "requests/figure": "2" }, edges: {} });
    const failed = read.panels.find((p: { id: string }) => p.id === "failed");
    expect(failed).toMatchObject({ type: "ring", drawn: true, figures: { "failed/figure": "0.05" } });
    expect(read.panels.find((p: { id: string }) => p.id === "flow")).toMatchObject({ type: "living-drawing" });
  });

  test("a part's drawer open, the reader reads the grid's panels once and the drawer's apart", async ({ page, context }) => {
    const { api } = standin();
    await serve(context, api);
    const want = standinWant();
    await readBoard(page, heldAt(1), want);
    await page.locator('.react-flow__node[data-id="web"] button').click();
    await expect(page.locator(".drawer [data-panel]")).toHaveCount(2);
    const read = await readout(page);
    expect(read.panels.map((p: { id: string }) => p.id)).toEqual(IDS);
    expect(read.drawer.map((p: { id: string }) => p.id)).toEqual(["answered", "routes"]);
    expect(judge(read, want).lines).toEqual(IDS.map((id) => `ok ${id}`));
  });
});

test("the reader keeps every grid cell of one id, and the drawer's copies apart", async ({ page }) => {
  const panel = (drawn: string) => `<section data-panel="requests" data-type="stat" ${drawn} data-said="[]"><span data-figure="requests/figure" data-value="2"></span></section>`;
  const drawn = 'data-drawn="yes" data-values="1"';
  await page.setContent(`<div class="board-grid"><div class="board-cell">${panel(drawn)}</div><div class="board-cell">${panel('data-drawn="no"')}</div></div><aside class="drawer"><div class="drawer-cell">${panel(drawn)}</div></aside>`);
  const read = await readout(page);
  expect(read.panels.map((p: { id: string; drawn: boolean }) => [p.id, p.drawn])).toEqual([["requests", true], ["requests", false]]);
  expect(read.drawer.map((p: { id: string }) => p.id)).toEqual(["requests"]);
  expect(judge(read, { panels: ["requests"] })).toEqual({ lines: ["FAIL requests: on the board 2 times"], ok: false });
});

/** An app series of one line, `value` at every step, for the URL it answers. */
function seriesOf(url: URL, value: number) {
  const q = url.searchParams;
  const [from, to] = [BigInt(q.get("from")!), BigInt(q.get("to")!)];
  const stepS = Number(q.get("step_s"));
  const steps: bigint[] = [];
  for (let t = from; t <= to; t += BigInt(Math.round(stepS * 1e9))) steps.push(t);
  return { k: BigInt(q.get("k")!), from, to, step_s: stepS, available_from: 0, steps, series: [{ labels: {}, values: steps.map(() => value) }], refused: [], ties: [], project: { name: q.get("project"), version: BigInt(q.get("project_version")!) } };
}

// ---- The judge alone: readouts made by hand. ----

/** A readout of one drawn panel, with the figures and edges given. */
function board(panels: Record<string, unknown>[], more: Record<string, unknown> = {}) {
  return { address: "?view=board&project=p&dash=d&dv=3", build: "abc1234", panels: panels.map((p) => ({ type: "stat", drawn: true, values: 1, said: [], words: [], figures: {}, edges: {}, ...p })), ...more };
}
const want = (more: Record<string, unknown> = {}) => ({ address: "?view=board&project=p&dash=d&dv=3", build: "abc1234", panels: ["a"], ...more });

test.describe("the judge", () => {
  test("a board that holds is one ok line a panel, in the order wanted", () => {
    const r = board([{ id: "b" }, { id: "a" }]);
    expect(judge(r, want({ panels: ["a", "b"] }))).toEqual({ lines: ["ok a", "ok b"], ok: true });
  });

  test("a panel missing, and one not wanted", () => {
    const r = board([{ id: "a" }, { id: "extra" }]);
    expect(judge(r, want({ panels: ["a", "gone"] }))).toEqual({ lines: ["ok a", "FAIL gone: not on the board", "FAIL extra: on the board, but not wanted"], ok: false });
  });

  test("a panel not drawn says what it says", () => {
    const r = board([{ id: "a", drawn: false, values: null, said: null, words: ["This page does not draw table panels yet. The panel is kept in the document as it is."] }]);
    expect(judge(r, want()).lines).toEqual(["FAIL a: not drawn: This page does not draw table panels yet. The panel is kept in the document as it is."]);
    const quiet = board([{ id: "a", drawn: false, values: null, said: null }]);
    expect(judge(quiet, want()).lines).toEqual(["FAIL a: not drawn, and it says nothing"]);
  });

  test("a panel that drew no value says why", () => {
    const r = board([{ id: "a", values: 0, said: ["the route said no", "and more"] }]);
    expect(judge(r, want()).lines).toEqual(["FAIL a: drew no value: the route said no; and more"]);
    expect(judge(board([{ id: "a", values: 0 }]), want()).lines).toEqual(["FAIL a: drew no value, and said nothing"]);
  });

  test("a value within a ratio", () => {
    const at = (v: string) => judge(board([{ id: "a", figures: { "a/figure": v } }]), want({ figures: { "a/figure": { near: 100, ratio: 0.02 } } })).lines;
    expect(at("102")).toEqual(["ok a"]);
    expect(at("98")).toEqual(["ok a"]);
    expect(at("102.5")).toEqual(["FAIL a: figure a/figure is 102.5, wanted 100 within 2%"]);
  });

  test("a value within an amount", () => {
    const at = (v: string) => judge(board([{ id: "a", figures: { "a/figure": v } }]), want({ figures: { "a/figure": { near: 0.02, within: 0.03 } } })).lines;
    expect(at("0.05")).toEqual(["ok a"]);
    expect(at("0")).toEqual(["ok a"]);
    expect(at("0.2")).toEqual(["FAIL a: figure a/figure is 0.2, wanted 0.02 within 0.03"]);
  });

  test("exactly is within 0", () => {
    const at = (v: string) => judge(board([{ id: "a", figures: { "a/figure": v } }]), want({ figures: { "a/figure": { near: 214, within: 0 } } })).lines;
    expect(at("214")).toEqual(["ok a"]);
    expect(at("215")).toEqual(["FAIL a: figure a/figure is 215, wanted 214 within 0"]);
  });

  test("exactly is equal, however large", () => {
    const at = (v: string) => judge(board([{ id: "a", figures: { "a/figure": v } }]), want({ figures: { "a/figure": { near: 1_000_000_000_000, within: 0 } } })).lines;
    expect(at("1000000000000")).toEqual(["ok a"]);
    expect(at("999999999999")).toEqual(["FAIL a: figure a/figure is 999999999999, wanted 1000000000000 within 0"]);
    expect(at("1000000000001")).toEqual(["FAIL a: figure a/figure is 1000000000001, wanted 1000000000000 within 0"]);
  });

  test("every bound of no width is exact, compared digit for digit", () => {
    const at = (v: string, bound: unknown) => judge(board([{ id: "a", figures: { "a/figure": v } }]), want({ figures: { "a/figure": bound } })).lines;
    const T = 1_000_000_000_000;
    // between one value and itself is that value, at a trillion as at 1.
    expect(at("1000000000000", { between: [T, T] })).toEqual(["ok a"]);
    expect(at("1e12", { between: [T, T] })).toEqual(["ok a"]);
    expect(at("999999999999", { between: [T, T] })).toEqual(["FAIL a: figure a/figure is 999999999999, wanted between 1000000000000 and 1000000000000"]);
    // Past 2^53 a double holds two integers as one: the text decides.
    expect(at("9007199254740992", { near: 9007199254740992, within: 0 })).toEqual(["ok a"]);
    expect(at("9007199254740993", { near: 9007199254740992, within: 0 })).toEqual(["FAIL a: figure a/figure is 9007199254740993, wanted 9007199254740992 within 0"]);
    expect(at("9007199254740993", { near: 9007199254740992, ratio: 0 })).toEqual(["FAIL a: figure a/figure is 9007199254740993, wanted 9007199254740992 within 0%"]);
    // A share of nothing is no width: within 2% of 0 is 0 alone.
    expect(at("0", { near: 0, ratio: 0.02 })).toEqual(["ok a"]);
    expect(at("1e-13", { near: 0, ratio: 0.02 })).toEqual(["FAIL a: figure a/figure is 1e-13, wanted 0 within 2%"]);
    // The same number written otherwise is the same number.
    expect(at("214.0", { near: 214, within: 0 })).toEqual(["ok a"]);
    expect(at("0.10000000000000001", { near: 0.1, within: 0 })).toEqual(["FAIL a: figure a/figure is 0.10000000000000001, wanted 0.1 within 0"]);
  });

  test("a want's integer past 2^53 is kept as written", () => {
    const wanted = readWant('{"panels":["a"],"figures":{"a/figure":{"near":9007199254740993,"within":0}}}');
    expect(judge(board([{ id: "a", figures: { "a/figure": "9007199254740993" } }]), wanted).lines).toEqual(["ok a"]);
    expect(judge(board([{ id: "a", figures: { "a/figure": "9007199254740992" } }]), wanted).lines).toEqual(["FAIL a: figure a/figure is 9007199254740992, wanted 9007199254740993 within 0"]);
  });

  test("a want's number a double does not hold is kept as written, whatever its form, for an exact bound", () => {
    const at = (bound: string, v: string) => judge(board([{ id: "a", figures: { "a/figure": v } }]), readWant(`{"panels":["a"],"figures":{"a/figure":${bound}}}`)).lines;
    // An exponent past 2^53.
    expect(at('{"near":9007199254740993e0,"within":0}', "9007199254740993")).toEqual(["ok a"]);
    expect(at('{"near":9007199254740993e0,"within":0}', "9007199254740992")).toEqual(["FAIL a: figure a/figure is 9007199254740992, wanted 9007199254740993e0 within 0"]);
    // A fraction a double rounds: 0.30000000000000001 is not 0.3, though their doubles are one.
    expect(at('{"near":0.30000000000000001,"within":0}', "0.3")).toEqual(["FAIL a: figure a/figure is 0.3, wanted 0.30000000000000001 within 0"]);
    expect(at('{"between":[1.00000000000000001,1.00000000000000001]}', "1")).toEqual(["FAIL a: figure a/figure is 1, wanted between 1.00000000000000001 and 1.00000000000000001"]);
    expect(at('{"between":[1.00000000000000001,1.00000000000000001]}', "1.00000000000000001")).toEqual(["ok a"]);
    // A number a double holds as written is a number, as before.
    expect(at('{"near":2.14e2,"within":0}', "214")).toEqual(["ok a"]);
    expect(at('{"near":0.3,"ratio":0.1}', "0.31")).toEqual(["ok a"]);
    // Kept as written, a bound with width still reads its double.
    expect(at('{"near":0.30000000000000001,"within":0.05}', "0.31")).toEqual(["ok a"]);
  });

  test("a value between two values", () => {
    const at = (v: string) => judge(board([{ id: "a", figures: { "a/figure": v } }]), want({ figures: { "a/figure": { between: [1.2, 1.6] } } })).lines;
    expect(at("1.2")).toEqual(["ok a"]);
    expect(at("1.6")).toEqual(["ok a"]);
    expect(at("1.19")).toEqual(["FAIL a: figure a/figure is 1.19, wanted between 1.2 and 1.6"]);
    expect(at("1.7")).toEqual(["FAIL a: figure a/figure is 1.7, wanted between 1.2 and 1.6"]);
  });

  test("a value above a value", () => {
    const at = (v: string) => judge(board([{ id: "a", figures: { "a/figure": v } }]), want({ figures: { "a/figure": { above: 0 } } })).lines;
    expect(at("0.001")).toEqual(["ok a"]);
    expect(at("0")).toEqual(["FAIL a: figure a/figure is 0, wanted above 0"]);
    expect(at("-3")).toEqual(["FAIL a: figure a/figure is -3, wanted above 0"]);
  });

  test("a figure missing, with no value, or not a number", () => {
    const wanted = want({ figures: { "a/figure": { above: 0 } } });
    expect(judge(board([{ id: "a" }]), wanted).lines).toEqual(["FAIL a: figure a/figure is not on the board"]);
    expect(judge(board([{ id: "a", figures: { "a/figure": null } }]), wanted).lines).toEqual(["FAIL a: figure a/figure has no value"]);
    expect(judge(board([{ id: "a", figures: { "a/figure": "many" } }]), wanted).lines).toEqual(['FAIL a: figure a/figure is "many", not a number']);
  });

  test("every reason of one panel is on its one line", () => {
    const r = board([{ id: "a", figures: { "a/0": "5", "a/1": null }, edges: { "x>y": { dots: 0, value: "1" } } }]);
    const w = want({ figures: { "a/0": { above: 10 }, "a/1": { above: 0 }, "a/2": { above: 0 } }, edges: { "a/x>y": { dots: true } } });
    expect(judge(r, w).lines).toEqual(["FAIL a: figure a/0 is 5, wanted above 10; figure a/1 has no value; figure a/2 is not on the board; edge x>y has no dots, wanted some"]);
  });

  test("dots there or not, and a count of them", () => {
    const at = (dots: number, wanted: unknown) => judge(board([{ id: "a", edges: { "x>y": { dots, value: "2.5" } } }]), want({ edges: { "a/x>y": { dots: wanted } } })).lines;
    expect(at(2, true)).toEqual(["ok a"]);
    expect(at(0, true)).toEqual(["FAIL a: edge x>y has no dots, wanted some"]);
    expect(at(0, false)).toEqual(["ok a"]);
    expect(at(3, false)).toEqual(["FAIL a: edge x>y has 3 dots, wanted none"]);
    expect(at(3, 3)).toEqual(["ok a"]);
    expect(at(2, 3)).toEqual(["FAIL a: edge x>y has 2 dots, wanted 3"]);
  });

  test("dots as many as the rate shown gives", () => {
    const at = (dots: number, value: string | null) => judge(board([{ id: "a", edges: { "x>y": { dots, value } } }]), want({ edges: { "a/x>y": { dots: "dotsOf" } } })).lines;
    // min(8, 1 + floor(log2(1 + r))): 2.5 a second is 2 dots, 1000 is 8, 0 is none.
    expect(at(2, "2.5")).toEqual(["ok a"]);
    expect(at(1, "2.5")).toEqual(["FAIL a: edge x>y has 1 dot, wanted 2 for its rate of 2.5"]);
    expect(at(8, "1000")).toEqual(["ok a"]);
    expect(at(0, "0")).toEqual(["ok a"]);
    expect(at(1, "0")).toEqual(["FAIL a: edge x>y has 1 dot, wanted 0 for its rate of 0"]);
    expect(at(0, null)).toEqual(["FAIL a: edge x>y has no value, so its dots cannot be counted"]);
  });

  test("an edge's value, and an edge not drawn", () => {
    const wanted = want({ edges: { "a/x>y": { value: { near: 10, ratio: 0.2 }, dots: true } } });
    expect(judge(board([{ id: "a", edges: { "x>y": { dots: 4, value: "11" } } }]), wanted).lines).toEqual(["ok a"]);
    expect(judge(board([{ id: "a", edges: { "x>y": { dots: 4, value: "13" } } }]), wanted).lines).toEqual(["FAIL a: edge x>y is 13, wanted 10 within 20%"]);
    expect(judge(board([{ id: "a", edges: { "x>y": { dots: 4, value: null } } }]), wanted).lines).toEqual(["FAIL a: edge x>y has no value"]);
    expect(judge(board([{ id: "a" }]), wanted).lines).toEqual(["FAIL a: edge x>y is not drawn"]);
  });

  test("another build, or none", () => {
    expect(judge(board([{ id: "a" }], { build: "abc1234+" }), want())).toEqual({ lines: ["FAIL build: the page is abc1234+, wanted abc1234", "ok a"], ok: false });
    expect(judge(board([{ id: "a" }], { build: null }), want()).lines[0]).toBe("FAIL build: the page names no build, wanted abc1234");
  });

  test("another address, by each part that differs", () => {
    const at = (address: string) => judge(board([{ id: "a" }], { address }), want({ address: "?view=board&project=p&dash=d&dv=3&k=7" })).lines;
    expect(at("?view=board&project=p&dash=d&dv=3&k=7")).toEqual(["ok a"]);
    expect(at("?k=7&dv=3&dash=d&project=p&view=board")).toEqual(["ok a"]);
    expect(at("?view=board&project=p&dash=d&dv=4&k=7")).toEqual(["FAIL address: dv is 4, wanted 3", "ok a"]);
    expect(at("?view=board&project=p&dash=d&k=7")).toEqual(["FAIL address: dv is not in it, wanted 3", "ok a"]);
    expect(at("?view=board&project=p&dash=d&dv=3&k=7&var.route=%2Fa")).toEqual(["FAIL address: it also says var.route=/a", "ok a"]);
    expect(at("?view=board&project=p&dash=e&dv=4&k=7")).toEqual(["FAIL address: dash is e, wanted d; dv is 4, wanted 3", "ok a"]);
  });

  test("a want with no address or build judges neither", () => {
    expect(judge(board([{ id: "a" }], { address: "?x=1", build: null }), { panels: ["a"] })).toEqual({ lines: ["ok a"], ok: true });
  });

  test("a want the judge cannot read is refused, not judged", () => {
    expect(() => judge(board([{ id: "a" }]), want({ figures: { "a/figure": { near: 1 } } }))).toThrow("a/figure");
    expect(() => judge(board([{ id: "a" }]), want({ figures: { "b/figure": { above: 0 } } }))).toThrow("panel b");
    expect(() => judge(board([{ id: "a" }]), want({ edges: { "a/x>y": { dots: "some" } } }))).toThrow("a/x>y");
    expect(() => judge(board([{ id: "a" }]), { panels: "a" })).toThrow("panels");
  });

  test("two grid cells of one id fail, though the first holds", () => {
    const r = board([{ id: "requests" }, { id: "requests", drawn: false, values: null, said: null }]);
    expect(judge(r, want({ panels: ["requests"] }))).toEqual({ lines: ["FAIL requests: on the board 2 times"], ok: false });
    const extra = board([{ id: "a" }, { id: "x" }, { id: "x" }]);
    expect(judge(extra, want()).lines).toEqual(["ok a", "FAIL x: on the board, but not wanted"]);
  });

  test("a board with no panel at all fails every one wanted", () => {
    expect(judge(board([]), want({ panels: ["a", "b"] }))).toEqual({ lines: ["FAIL a: not on the board", "FAIL b: not on the board"], ok: false });
  });
});

// ---- The scripts that open a browser, run as the gates run them, on a throwaway server. ----

const SENTINEL = "sentinel-token-5f3a9c";

/** Runs `node scripts/NAME ARGS` from ui/, as a gate does: its status, stdout and stderr. */
function script(name: string, args: string[], env: Record<string, string> = {}): Promise<{ status: number; out: string; err: string }> {
  return new Promise((done) => {
    // The runner forces terminal colour for its own reporter. These scripts write to pipes.
    const childEnv = { ...process.env, FORCE_COLOR: undefined, ...env };
    execFile("node", [`scripts/${name}`, ...args], { timeout: 110_000, maxBuffer: 64 * 1024 * 1024, env: childEnv }, (e, out, err) => done({ status: e ? (typeof e.code === "number" ? e.code : 1) : 0, out, err }));
  });
}

/** A file holding TEXT, in a directory of its own. */
function fileOf(name: string, text: string) {
  const at = join(mkdtempSync(join(tmpdir(), "gate-")), name);
  writeFileSync(at, text);
  return at;
}

/** A server on 127.0.0.1 that answers every request with PAGE, on a port outside 8000 to 8999: its link with the sentinel token. */
async function pageServer(page: string): Promise<{ link: string; close: () => Promise<void> }> {
  for (;;) {
    const server: Server = createServer((_req, res) => {
      res.writeHead(200, { "content-type": "text/html" });
      res.end(page);
    });
    await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
    const port = (server.address() as { port: number }).port;
    const close = () => new Promise<void>((r) => server.close(() => r()));
    if (port >= 8000 && port <= 8999) {
      await close();
      continue;
    }
    return { link: `http://127.0.0.1:${port}/#token=${SENTINEL}`, close };
  }
}

/** A port nothing listens on: one listened on, then closed. */
async function refusedPort() {
  const { link, close } = await pageServer("");
  await close();
  return new URL(link).port;
}

/** Capture the map after its layout settles. */
const mapShot = (link: string) => [link, mkdtempSync(join(tmpdir(), "gate-shots-")), "map::?view=map::.map-stage[data-laid-ms]"];

test.describe("a navigation that fails never prints the token", () => {
  test.setTimeout(120_000);
  const cases: [string, (link: string) => string[], string?][] = [
    ["board-check.mjs", (l) => [l, "?view=board&project=p", fileOf("want.json", '{"panels":["a"]}')]],
    ["views.mjs", (l) => [l, mkdtempSync(join(tmpdir(), "gate-shots-")), "board::?view=board&project=p::settled"]],
    ["timing.mjs", (l) => [l, join(mkdtempSync(join(tmpdir(), "gate-")), "timing.json"), "--project", "p"]],
    ["views.mjs", mapShot, "map screenshot"],
  ];
  for (const [name, args, label = name] of cases) {
    test(`${label}, on a refused connection`, async () => {
      const link = fileOf("link", `http://127.0.0.1:${await refusedPort()}/#token=${SENTINEL}\n`);
      const { status, out, err } = await script(name, args(link));
      expect(status).not.toBe(0);
      expect(`${out}${err}`).toContain("ERR_CONNECTION_REFUSED");
      expect(out).not.toContain(SENTINEL);
      expect(err).not.toContain(SENTINEL);
    });
  }
});

test("every script that opens a page with the link opens it through navigation.mjs, and fails in words without the token", () => {
  // The scripts of the gates: those under ui/scripts and lab/tests that take a LINK_FILE.
  const dirs = [resolve(import.meta.dirname, "../scripts"), resolve(import.meta.dirname, "../../lab/tests")];
  const scripts = dirs.flatMap((d) => readdirSync(d).filter((f) => f.endsWith(".mjs")).map((f) => join(d, f)));
  const linked = scripts.filter((f) => /LINK_FILE/.test(readFileSync(f, "utf8")));
  expect(linked.map((f) => f.split("/").pop())).toEqual(expect.arrayContaining(["board-check.mjs", "timing.mjs", "views.mjs"]));
  for (const f of linked) {
    const text = readFileSync(f, "utf8");
    const name = f.split("/").pop();
    // navigation.mjs first, before Playwright; every navigation through its goto; any failure not caught, in its words.
    expect(text.indexOf('from "./navigation.mjs"'), name).toBeGreaterThanOrEqual(0);
    expect(text.indexOf('from "./navigation.mjs"'), name).toBeLessThan(text.indexOf('from "@playwright/test"'));
    expect(text, name).not.toMatch(/\bpage\.goto\(/);
    expect(text, name).toMatch(/\bfailsInWords\(/);
  }
});

const MAP = `<!doctype html><main id="main"><div class="map-stage" data-laid-ms="1">map</div></main>`;

test.describe("with Playwright's debugging asked for, no script prints the token", () => {
  test.setTimeout(120_000);
  // Each script on a page that comes, so that Playwright navigates and logs what it navigated to.
  const cases: [string, (link: string) => string[], () => string, string?][] = [
    ["board-check.mjs", (l) => [l, "?view=board&project=p", fileOf("want.json", '{"panels":["flow","requests"]}')], () => STAGGERED],
    ["views.mjs", (l) => [l, mkdtempSync(join(tmpdir(), "gate-shots-")), "board::?view=board&project=p::settled"], () => STAGGERED],
    ["timing.mjs", (l) => [l, join(mkdtempSync(join(tmpdir(), "gate-")), "timing.json"), "--project", "p", "--panels", "2", "--figures", "flow/web/0,flow/store/0"], () => STAGGERED],
    ["views.mjs", mapShot, () => MAP, "map screenshot"],
  ];
  for (const debug of ["pw:api", "pw:*", "*"]) {
    for (const [name, args, html, label = name] of cases) {
      test(`${label}, with DEBUG=${debug}, on a page that comes and on a refused connection`, async () => {
        const served = await pageServer(html());
        try {
          const came = await script(name, args(fileOf("link", served.link)), { DEBUG: debug });
          expect(came.status, came.err.slice(-2000)).toBe(0);
          expect(came.out).not.toContain(SENTINEL);
          expect(came.err).not.toContain(SENTINEL);
          // The debugging asked for, as far as it is let: what is turned off, it says.
          expect(came.err).toContain("are off: they print the page's address, which holds the token");
          if (debug !== "pw:api") expect(came.err).toContain("pw:browser");
        } finally {
          await served.close();
        }
        const refused = await script(name, args(fileOf("link", `http://127.0.0.1:${await refusedPort()}/#token=${SENTINEL}\n`)), { DEBUG: debug });
        expect(refused.status).not.toBe(0);
        expect(refused.out).not.toContain(SENTINEL);
        expect(refused.err).not.toContain(SENTINEL);
      });
    }
  }
});

test("views.mjs pictures each shot on a page of its own, and not what the shot before opened", async ({ page }) => {
  test.setTimeout(120_000);
  // The token taken out of the address as the page takes it; a button opens a red drawer over the view.
  const html = `<!doctype html><body style="margin:0;background:#000"><main id="main"><button id="open" style="width:200px;height:40px">open</button></main>
<script>history.replaceState(null, "", location.pathname + location.search);
document.getElementById("open").onclick = () => { const d = document.createElement("aside"); d.className = "drawer"; d.style.cssText = "position:fixed;inset:0;background:#f00"; document.body.append(d); };</script></body>`;
  const served = await pageServer(html);
  try {
    const dir = mkdtempSync(join(tmpdir(), "gate-shots-"));
    const { status, err } = await script("views.mjs", [fileOf("link", served.link), dir, "drawer::?view=board&project=p::settled::::#open", "board::?view=board&project=p::settled"]);
    expect(err).toBe("");
    expect(status).toBe(0);
    const red = async (png: string) => {
      await page.setContent(`<img src="data:image/png;base64,${readFileSync(join(dir, png)).toString("base64")}">`);
      return page.evaluate(async () => {
        const img = document.querySelector("img")!;
        await img.decode();
        const c = document.createElement("canvas");
        [c.width, c.height] = [img.naturalWidth, img.naturalHeight];
        const g = c.getContext("2d")!;
        g.drawImage(img, 0, 0);
        const [r, gr, b] = g.getImageData(700, 600, 1, 1).data;
        return r > 200 && gr < 50 && b < 50;
      });
    };
    expect(await red("drawer.png")).toBe(true);
    expect(await red("board.png")).toBe(false);
  } finally {
    await served.close();
  }
});

test("views.mjs refuses a shot whose page is not on the view asked", async () => {
  test.setTimeout(60_000);
  const served = await pageServer(`<!doctype html><main id="main"></main><script>history.replaceState(null, "", "/?view=map");</script>`);
  try {
    const { status, err } = await script("views.mjs", [fileOf("link", served.link), mkdtempSync(join(tmpdir(), "gate-shots-")), "board::?view=board&project=p::settled"]);
    expect(status).toBe(1);
    expect(err).toContain("board: the page is on view map, not board");
  } finally {
    await served.close();
  }
});

test("views.mjs judges an old address by where it must land: every part of LANDS, not of the address asked", async () => {
  test.setTimeout(60_000);
  // For a legacy overview address: the landing of the project named, held as it was, the view rewritten.
  const served = await pageServer(`<!doctype html><main id="main"></main><script>const q = new URLSearchParams(location.search);
if (q.get("view") === "overview") { q.set("view", "board"); q.set("dash", "overview"); }
history.replaceState(null, "", "/?" + q);</script>`);
  try {
    const run = (...shots: string[]) => script("views.mjs", [fileOf("link", served.link), mkdtempSync(join(tmpdir(), "gate-shots-")), ...shots]);
    const held = "from=1&to=2&v=2&k=7";
    const landed = await run(`overview-link::?view=overview&project=p&${held}::settled::::::::?view=board&project=p&${held}`);
    expect(landed.err).toBe("");
    expect(landed.out).toContain("overview-link: pictured");
    // Without LANDS, the address asked is judged, and the view it named is not the one shown.
    const asked = await run("overview-link::?view=overview&project=p::settled");
    expect(asked.status).toBe(1);
    expect(asked.err).toContain("overview-link: the page is on view board, not overview");
    // A part LANDS names that the page does not show is refused as any other.
    const elsewhere = await run(`overview-link::?view=overview&project=p&${held}::settled::::::::?view=board&project=q&${held}`);
    expect(elsewhere.status).toBe(1);
    expect(elsewhere.err).toContain("overview-link: the page shows project=p, not project=q, the one asked");
  } finally {
    await served.close();
  }
});

test.describe("views.mjs pictures only the board asked, with what its clicks open", () => {
  test.setTimeout(60_000);
  // The page settles its address as a board would: project "moved" on dv=5, project "other" on
  // dashboard e and no dv, any other with range=1h added. Its buttons open what their ids say: #nothing opens nothing.
  const html = `<!doctype html><main id="main"><button id="nothing">Edit</button><button id="drawer">part</button><button id="editor">grip</button></main>
<script>const q = new URLSearchParams(location.search);
if (q.get("project") === "moved") q.set("dv", "5"); else if (q.get("project") === "other") { q.set("dash", "e"); q.delete("dv"); } else q.set("range", "1h");
history.replaceState(null, "", "/?" + q);
const open = (tag, cls) => { const d = document.createElement(tag); d.className = cls; d.textContent = cls; document.body.append(d); };
document.getElementById("nothing").onclick = () => {};
document.getElementById("drawer").onclick = () => open("aside", "drawer");
document.getElementById("editor").onclick = () => open("aside", "editor");</script>`;
  const run = async (...shots: string[]) => {
    const served = await pageServer(html);
    try {
      return await script("views.mjs", [fileOf("link", served.link), mkdtempSync(join(tmpdir(), "gate-shots-")), ...shots]);
    } finally {
      await served.close();
    }
  };

  test("a board that settled on another version than the one asked is refused, by each part", async () => {
    const moved = await run("board::?view=board&project=moved&dash=d&dv=3::settled");
    expect(moved.status).toBe(1);
    expect(moved.err).toContain("board: the page shows dv=5, not dv=3, the one asked");
    // A part dropped, or another dashboard, are refused alike.
    const dropped = await run("board::?view=board&project=other&dash=d&dv=3::settled");
    expect(dropped.status).toBe(1);
    expect(dropped.err).toContain("board: the page shows dash=e, not dash=d, the one asked; it does not say dv, asked as 3");
  });

  test("parts the page adds to the address asked are not refused", async () => {
    const { status, err, out } = await run("board::?view=board&project=p&dash=d&dv=3::settled");
    expect(err).toBe("");
    expect(status).toBe(0);
    expect(out).toContain("board: pictured");
  });

  test("a last click that opens nothing is refused, and one that opens another surface than the one named", async () => {
    const nothing = await run("board-edit::?view=board&project=p::settled::::#nothing");
    expect(nothing.status).toBe(1);
    expect(nothing.err).toContain("board-edit: after its last click, nothing is open over the view");
    const other = await run("board-edit::?view=board&project=p::settled::::#drawer::aside.editor");
    expect(other.status).toBe(1);
    expect(other.err).toContain("board-edit: after its last click, aside.editor is not shown");
    const named = await run("board-edit::?view=board&project=p::settled::::#editor::aside.editor", "board-drawer::?view=board&project=p::settled::::#drawer");
    expect(named.err).toBe("");
    expect(named.status).toBe(0);
  });

  test("what the last click opens is judged against the page just before it, not before the first click", async () => {
    // The first click opens a drawer, the last nothing: the last click is refused, named or not.
    const bare = await run("board-two::?view=board&project=p::settled::::#drawer&&#nothing");
    expect(bare.status).toBe(1);
    expect(bare.err).toContain("board-two: after its last click, nothing is open over the view that was not before it");
    const named = await run("board-two::?view=board&project=p::settled::::#drawer&&#nothing::.drawer");
    expect(named.status).toBe(1);
    expect(named.err).toContain("board-two: after its last click, no .drawer is shown that was not before it");
    // Two clicks, the last of which opens the surface: pictured.
    const last = await run("board-two::?view=board&project=p::settled::::#nothing&&#editor::aside.editor", "board-three::?view=board&project=p::settled::::#drawer&&#editor");
    expect(last.err).toBe("");
    expect(last.status).toBe(0);
  });
});

/** A board that draws in steps: its drawing at 0.3 s with one figure that has no value yet, that figure's value at 1 s, the other figure at 2 s. */
const STAGGERED = `<!doctype html><main id="main"><div data-testid="strip-busy">busy</div><svg class="chart" width="40" height="20"></svg><div class="map-stage" data-laid-ms="1">map</div><figure class="chart">chart</figure><div id="board"></div></main>
<script>
if (new URLSearchParams(location.search).get("view") === "board") {
  const board = document.getElementById("board");
  board.innerHTML = '<div class="board-cell"><section data-panel="flow" data-type="living-drawing"></section></div><div class="board-cell"><section data-panel="requests" data-type="stat"></section></div>';
  const [flow, requests] = board.querySelectorAll("[data-panel]");
  setTimeout(() => {
    for (const p of [flow, requests]) { p.setAttribute("data-drawn", "yes"); p.setAttribute("data-values", "1"); }
    flow.innerHTML = '<span data-figure="flow/web/0"></span>';
  }, 300);
  setTimeout(() => { flow.innerHTML = '<span data-figure="flow/web/0" data-value="2"></span>'; }, 1000);
  setTimeout(() => { flow.innerHTML += '<span data-figure="flow/store/0" data-value="3"></span>'; }, 2000);
}
</script>`;

test.describe("timing.mjs's first figures are every figure expected, each with its value", () => {
  test.setTimeout(120_000);
  const cases: [string, () => string[]][] = [
    ["named", () => ["--figures", "flow/web/0,flow/store/0"]],
    ["from the want", () => ["--want", fileOf("want.json", JSON.stringify({ panels: ["flow", "requests"], figures: { "flow/web/0": { above: 0 }, "flow/store/0": { above: 0 }, "requests/figure": { above: 0 } } }))]],
  ];
  for (const [how, given] of cases) {
    test(`on a board drawn in steps, ${how}`, async () => {
      const served = await pageServer(STAGGERED);
      try {
        const out = join(mkdtempSync(join(tmpdir(), "gate-")), "timing.json");
        const { status, err } = await script("timing.mjs", [fileOf("link", served.link), out, "--project", "p", "--panels", "2", ...given()]);
        expect(err).toBe("");
        expect(status).toBe(0);
        const timed = JSON.parse(readFileSync(out, "utf8"));
        for (const pass of ["cold", "warm"]) {
          expect(timed[`board ${pass}`]["first figures"]).toBeGreaterThanOrEqual(2000);
          expect(timed[`board ${pass}`]["first figures"]).toBeLessThan(4000);
        }
      } finally {
        await served.close();
      }
    });
  }
});

/**
 * A board of two drawings and a stat, drawn at 0.3 s, as the project asked says:
 * - "second": flow's figure has its value at once; the second drawing's figure, shown at once, has its value only at 2 s;
 * - "edge": flow's figure has its value at once; its edge web>store is drawn at once, with its value only at 2 s.
 */
const TWO_DRAWINGS = `<!doctype html><main id="main"><div data-testid="strip-busy">busy</div><svg class="chart" width="40" height="20"></svg><div class="map-stage" data-laid-ms="1">map</div><figure class="chart">chart</figure><div id="board"></div></main>
<script>
const q = new URLSearchParams(location.search);
if (q.get("view") === "board") {
  const board = document.getElementById("board");
  board.innerHTML = ["flow:living-drawing", "routes:living-drawing", "requests:stat"].map((p) => '<div class="board-cell"><section data-panel="' + p.split(":")[0] + '" data-type="' + p.split(":")[1] + '"></section></div>').join("");
  const [flow, routes, requests] = board.querySelectorAll("[data-panel]");
  const late = q.get("project");
  setTimeout(() => {
    for (const p of [flow, routes, requests]) { p.setAttribute("data-drawn", "yes"); p.setAttribute("data-values", "1"); }
    flow.innerHTML = '<span data-figure="flow/web/0" data-value="2"></span>' + (late === "edge" ? '<svg><g data-edge="web>store" data-figure="flow/web>store"></g></svg>' : "");
    routes.innerHTML = late === "second" ? '<span data-figure="routes/a/0"></span>' : '<span data-figure="routes/a/0" data-value="1"></span>';
  }, 300);
  setTimeout(() => {
    if (late === "second") routes.innerHTML = '<span data-figure="routes/a/0" data-value="1"></span>';
    if (late === "edge") flow.querySelector("g").setAttribute("data-value", "4.5");
  }, 2000);
}
</script>`;

test.describe("timing.mjs's first figures wait for every drawing on the grid, and for valued edges", () => {
  test.setTimeout(120_000);
  const wantOf = (more: Record<string, unknown>) => fileOf("want.json", JSON.stringify({ panels: ["flow", "routes", "requests"], figures: { "flow/web/0": { above: 0 }, "requests/figure": { above: 0 } }, ...more }));
  const cases: [string, string, string, () => string[]][] = [
    ["a figure of the second drawing, named", "second", TWO_DRAWINGS, () => ["--figures", "flow/web/0,routes/a/0"]],
    ["a figure of the second drawing, from the want", "second", TWO_DRAWINGS, () => ["--want", wantOf({ figures: { "flow/web/0": { above: 0 }, "routes/a/0": { above: 0 } } })]],
    ["a valued edge of the want", "edge", TWO_DRAWINGS, () => ["--want", wantOf({ edges: { "flow/web>store": { value: { above: 0 }, dots: "dotsOf" } } })]],
  ];
  for (const [what, project, html, given] of cases) {
    test(`${what} comes at 2 s, and so do the first figures`, async () => {
      const served = await pageServer(html);
      try {
        const out = join(mkdtempSync(join(tmpdir(), "gate-")), "timing.json");
        const { status, err } = await script("timing.mjs", [fileOf("link", served.link), out, "--project", project, "--panels", "3", ...given()]);
        expect(status, err).toBe(0);
        const timed = JSON.parse(readFileSync(out, "utf8"));
        for (const pass of ["cold", "warm"]) {
          expect(timed[`board ${pass}`]["first figures"]).toBeGreaterThanOrEqual(2000);
          expect(timed[`board ${pass}`]["first figures"]).toBeLessThan(4000);
        }
      } finally {
        await served.close();
      }
    });
  }

  // A figure named is required whatever its panel's type: routes here is a stat, its figure valued at 2 s.
  test("a figure named of a panel drawn as a stat comes at 2 s, and so do the first figures", async () => {
    const html = TWO_DRAWINGS.replace('"routes:living-drawing"', '"routes:stat"');
    const served = await pageServer(html);
    try {
      const out = join(mkdtempSync(join(tmpdir(), "gate-")), "timing.json");
      const { status, err } = await script("timing.mjs", [fileOf("link", served.link), out, "--project", "second", "--panels", "3", "--figures", "flow/web/0,routes/a/0"]);
      expect(status, err).toBe(0);
      const timed = JSON.parse(readFileSync(out, "utf8"));
      for (const pass of ["cold", "warm"]) {
        expect(timed[`board ${pass}`]["first figures"]).toBeGreaterThanOrEqual(2000);
        expect(timed[`board ${pass}`]["first figures"]).toBeLessThan(4000);
      }
    } finally {
      await served.close();
    }
  });

  // Every drawing named must be on the grid, with all that is expected of it: one that is not never gives the mark.
  const absent: [string, () => string[]][] = [
    ["a figure of a drawing the grid does not have, named", () => ["--figures", "flow/web/0,routes/a/0"]],
    ["a valued edge of a drawing the grid does not have, from the want", () => ["--want", fileOf("want.json", JSON.stringify({ panels: ["flow", "routes", "requests"], figures: { "flow/web/0": { above: 0 }, "requests/figure": { above: 0 } }, edges: { "routes/a>b": { value: { above: 0 } } } }))]],
  ];
  for (const [what, given] of absent) {
    test(`${what}: the first figures never come`, async () => {
      test.setTimeout(150_000);
      const served = await pageServer(STAGGERED);
      try {
        const out = join(mkdtempSync(join(tmpdir(), "gate-")), "timing.json");
        const { status, err } = await script("timing.mjs", [fileOf("link", served.link), out, "--project", "p", "--panels", "2", ...given()]);
        expect(status, err).toBe(1);
        expect(err).toContain("did not come within 60 s");
      } finally {
        await served.close();
      }
    });
  }

  // What a drawing has not shown yet cannot be told from what it never will: with nothing expected, no mark.
  for (const [what, project, html, panels] of [["a figure shown only at 2 s", "p", STAGGERED, "2"], ["a figure of the second drawing valued at 2 s", "second", TWO_DRAWINGS, "3"]]) {
    test(`with none expected, ${what}: first figures is not timed, and stderr says so`, async () => {
      const served = await pageServer(html);
      try {
        const out = join(mkdtempSync(join(tmpdir(), "gate-")), "timing.json");
        const { status, err } = await script("timing.mjs", [fileOf("link", served.link), out, "--project", project, "--panels", panels]);
        expect(status, err).toBe(0);
        expect(err).toContain("first figures is not timed");
        const timed = JSON.parse(readFileSync(out, "utf8"));
        for (const pass of ["cold", "warm"]) {
          expect(timed[`board ${pass}`]["first figures"]).toBeNull();
          expect(timed[`board ${pass}`]["every panel"]).toBeGreaterThan(0);
        }
      } finally {
        await served.close();
      }
    });
  }
});
