import { expect, test, type Page } from "@playwright/test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { boards, mapAnswer, partState, seriesAnswer, statsAnswer } from "./boards";
import { HOUR, SECOND, open, serve, violations, type Answerer } from "./mock";

// The generator's documents, each opened on the mocked board as it is kept: every
// panel drawn, with values, and none saying a problem. The documents are the golden ones of
// crates/infr-server/tests/generated.rs, each with its project; the answers are made for each
// question from what it asks, so that a document asking what it should not draws nothing.
//
// LANDING_SHOTS=DIR pictures each board, whole, into DIR.
test.use({ timezoneId: "UTC" });

const GENERATED = resolve(import.meta.dirname, "../../crates/infr-server/tests/generated");
const read = (name: string) => readFileSync(resolve(GENERATED, name), "utf8");
const CASES = ["orchard-hour", "standin", "counter-only", "histogram-only", "logs-only", "quiet-shared", "gpu", "mixed", "union", "sources-left"];

const V = 1_800_000_000_000_000_000n + 21_731n * SECOND;
const F = V - HOUR;

interface Doc {
  project: string;
  panels: { id: string; type: string; drawer?: boolean; grid: { x: number; y: number; w: number; h: number } }[];
}
interface ProjectDoc {
  name: string;
  parts: { id: string; workload?: unknown; source?: unknown }[];
}

const wave = (i: number, k = 0) => Math.sin((i + k) / 9) * 0.6 + Math.cos((i + k * 3) / 23) * 0.4;
const ROUTES = ["/api/orders", "/api/customers/{id}", "/api/search", "/lab/{slug}", "/", "/cart"];
const STATUSES: [string, number][] = [["200", 5.2], ["404", 0.6], ["500", 0.4], ["503", 0.2]];
const COUNTRIES: [string, number][] = [["GB", 11456], ["SE", 5823], ["US", 5793], ["PT", 1820], ["BR", 410], ["ES", 160]];

/** A duration in seconds, as a field or a metric whose name says milliseconds gives it. */
const inUnit = (name: string, seconds: number) => (/_ms\b|_ms$|_ms:/.test(name) ? seconds * 1000 : seconds);

/** Answers each question of a board of `project`, by what it asks. */
function answers(project: ProjectDoc): Answerer {
  return (url) => {
    const q = url.searchParams;
    const where = q.getAll("where").join(" ");
    const by = q.getAll("by");
    switch (url.pathname) {
      case "/v1/enrichers":
        return { geo: { file: "x", kind: "DBIP-City-Lite", built: "2026-11-01", credit: { text: "IP Geolocation by DB-IP", link: "https://db-ip.com" }, rows: 3 }, user_agent: {} };
      case "/v1/graph":
        return mapAnswer(url, project.parts.map((p) => (p.workload ? partState(p.id, "workload", "running") : partState(p.id, p.source ? "source" : "none"))));
      case "/v1/app/metrics/values":
        return { k: BigInt(q.get("k")!), from: BigInt(q.get("from")!), to: BigInt(q.get("to")!), metric: q.get("metric"), label: q.get("label"), values: ROUTES.map((value, i) => ({ value, streams: 6 - i })), truncated: false };
      case "/v1/app/series": {
        const name = q.get("name") ?? "";
        const fn = q.get("fn") ?? "rate";
        if (name.includes("pg_")) {
          // A reachability gauge is 0 or 1. Hits and reads share the same five-minute window.
          const value = name === "pg_up" ? 1 : name.startsWith("~") ? 100 : name.includes("blks_hit") ? 96 :
            name.includes("size_bytes") ? 2 * 1024 ** 3 : name.includes("numbackends") ? 8 : name.includes("deadlocks") ? 0 : 1.2;
          return seriesAnswer(url, [{ value: () => value }]);
        }
        if (fn === "quantile") {
          const at = (s: number) => inUnit(name, s);
          if (by.length > 0) return seriesAnswer(url, ROUTES.map((r, j) => ({ labels: { [by[0]]: r }, value: (i: number) => at([1.4, 0.9, 0.5, 0.32, 0.12, 0.08][j] * (1 + wave(i, j * 5) * 0.25)) })));
          return seriesAnswer(url, [{ value: (i) => at(q.get("q") === "0.5" ? 0.073 : 1.25 + wave(i) * 0.25) }]);
        }
        if (fn === "max") return seriesAnswer(url, ["0", "1", "2", "3"].map((d, j) => ({ labels: by.length > 0 ? { [by[0]]: d } : {}, value: (i: number) => 60 + 25 * wave(i, j * 11) })));
        if (by.length > 0 && /status/.test(by[0])) {
          const codes = where.includes("=~4") ? STATUSES.filter(([c]) => c.startsWith("4")) : where.includes("=~5") ? STATUSES.filter(([c]) => c.startsWith("5")) : STATUSES;
          return seriesAnswer(url, codes.map(([c, v], j) => ({ labels: { [by[0]]: c }, value: (i: number) => v * (1 + wave(i, j * 7) * 0.2) })));
        }
        if (by.length > 0) return seriesAnswer(url, ROUTES.map((r, j) => ({ labels: { [by[0]]: r }, value: (i: number) => [2.4, 1.6, 1.1, 0.6, 0.4, 0.2][j] * (1 + wave(i, j * 3) * 0.2) })));
        if (where.includes("!~5")) return seriesAnswer(url, [{ value: (i) => 5.77 * (1 + wave(i) * 0.12) }]);
        if (where.includes("=~5")) return seriesAnswer(url, [{ value: (i) => 0.6 * (1 + wave(i, 4) * 0.3) }]);
        return seriesAnswer(url, [{ value: (i) => 6.4 * (1 + wave(i) * 0.12) }]);
      }
      case "/v1/app/logs/stats": {
        const aggs = q.getAll("agg");
        const value = (agg: string, j = 0) => {
          if (agg === "count") return [9120, 6120, 3020, 2210, 980, 410][j];
          if (agg.startsWith("count_distinct")) return 214;
          const seconds = agg.endsWith(":0.5") ? 0.09 : [1.46, 0.98, 0.52, 0.31, 0.12, 0.064][j];
          return inUnit(agg, seconds);
        };
        const values = (j = 0) => Object.fromEntries((aggs.length > 0 ? aggs : ["count"]).map((a) => [a, value(a, j)]));
        if (by.length > 0 && by[0].includes("country")) return statsAnswer(url, COUNTRIES.map(([c, n]) => ({ by: { [by[0]]: c }, values: { count: n } })));
        if (by[0] === "attr.status_code" || by[0] === "attr.level") {
          return statsAnswer(url, [{ by: { [by[0]]: by[0] === "attr.level" ? "ERROR" : "503" }, values: { count: 12 } }]);
        }
        if (by.length > 0) return statsAnswer(url, ROUTES.map((r, j) => ({ by: { [by[0]]: r }, values: values(j) })));
        return statsAnswer(url, [{ values: values() }]);
      }
      case "/v1/app/traces": {
        const traces = ROUTES.concat(ROUTES, ROUTES).slice(0, Number(q.get("limit") ?? 20)).map((r, i) => ({
          trace_id: (i + 1).toString(16).padStart(32, "0"),
          start_ns: F + BigInt(i) * 97n * SECOND,
          root_name: `GET ${r}`,
          root_service: q.get("part") ?? "backend",
          root_duration_ns: BigInt(Math.round((12.4 - i * 0.55) * 1e9)),
          spans: 1,
          errors: i % 5 === 2 ? 1 : 0,
          missing_root: false,
        }));
        return { k: BigInt(q.get("k")!), from: BigInt(q.get("from")!), to: BigInt(q.get("to")!), available_from: 0, order: q.get("order") ?? "newest", traces, truncated: false, ties: [], note: "", ...(q.get("project") ? { project: { name: q.get("project"), version: BigInt(q.get("project_version")!) } } : {}) };
      }
    }
    return undefined;
  };
}

/** What a panel says that is a problem: a refusal, a missing or cut answer, a reference that does not hold. */
const PROBLEM = /refus|cannot|could not|no value|not one of|names no|has no|no series|not known|missing|cut at|waiting|no rows|no lines|no observations|not drawn/i;

/** Count placeholders for panel types without a renderer. */
const stub = (page: Page, id: string) => page.locator(`section.panel-frame[data-panel="${id}"] .type-not-drawn`).count();

for (const name of CASES) {
  test(`${name}: the generated landing opens with every panel drawn, none saying a problem`, async ({ page, context }) => {
    const text = read(`${name}.dashboard.json`);
    const projectText = read(`${name}.project.json`);
    const doc = JSON.parse(text) as Doc;
    const project = JSON.parse(projectText) as ProjectDoc;
    expect(doc.project).toBe(project.name);
    const { api } = boards({ projects: { [project.name]: [projectText] }, dashboards: { [project.name]: { overview: [text] } } }, answers(project));
    await serve(context, api);
    // The whole board in view, as wide as the generator lays it out for.
    // The grid's panels: those in the drawer open beside the board, in drawer.spec.ts.
    const onGrid = doc.panels.filter((p) => p.drawer !== true);
    const rows = Math.max(...onGrid.map((p) => p.grid.y + p.grid.h));
    await page.setViewportSize({ width: 1440, height: name === "mixed" ? 2400 : rows * 42 + 200 });
    await open(page, `?view=board&project=${project.name}&dash=overview&dv=1&pv=1&from=${F}&to=${V}&v=${V}&k=7`);
    const ids = onGrid.map((p) => p.id);
    await expect(page.locator("section.panel-frame[data-panel]")).toHaveCount(ids.length);
    await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(ids.length, { timeout: 15_000 });
    // Settled: nothing is read any more.
    await expect(page.locator(".panel-said.quiet")).toHaveCount(0);
    await page.waitForTimeout(400);
    expect(await page.locator(".panel-problems").count(), "the check's problems under a panel").toBe(0);
    for (const id of ids) {
      const frame = page.locator(`section.panel-frame[data-panel="${id}"]`);
      if ((await stub(page, id)) > 0) continue;
      const said = JSON.parse((await frame.getAttribute("data-said")) ?? "[]") as string[];
      expect(said.filter((s) => PROBLEM.test(s)), `${name}/${id} says`).toEqual([]);
      expect(Number(await frame.getAttribute("data-values")), `${name}/${id} drew values`).toBeGreaterThan(0);
      await expect(frame.locator(":scope > .panel-body > .panel-said")).toHaveCount(0);
    }
    if (name === "mixed") {
      await expect(page.locator('[data-panel="log-rates"] .tile-value')).toHaveText(/lines\/s/);
      const boxes = await Promise.all((await page.locator("section.panel-frame[data-panel]").all()).map((p) => p.boundingBox()));
      expect(Math.max(...boxes.map((b) => b!.y + b!.height)), "the last concern reaches the foot of a tall landing").toBeGreaterThan(2310);
    }
    // The drawing: each part placed, none over another, and every one within the stage.
    const flow = doc.panels.find((p) => p.type === "living-drawing");
    if (flow) {
      const stage = (await page.locator(`section.panel-frame[data-panel="${flow.id}"] .drawing`).boundingBox())!;
      const cards = page.locator(`section.panel-frame[data-panel="${flow.id}"] .react-flow__node`);
      const boxes = await Promise.all((await cards.all()).map((c) => c.boundingBox()));
      expect(boxes.length).toBe((JSON.parse(text).panels.find((p: { id: string }) => p.id === flow.id).options.parts as unknown[]).length);
      const [left, right] = [Math.min(...boxes.map((b) => b!.x)), Math.max(...boxes.map((b) => b!.x + b!.width))];
      const [top, bottom] = [Math.min(...boxes.map((b) => b!.y)), Math.max(...boxes.map((b) => b!.y + b!.height))];
      expect(left).toBeGreaterThanOrEqual(stage.x - 1);
      expect(right).toBeLessThanOrEqual(stage.x + stage.width + 1);
      // The drawing fills its stage: edge to edge across it, or top to bottom down it, less the view's 24 px.
      const across = (right - left) / (stage.width - 48);
      const down = (bottom - top) / (stage.height - 48);
      expect(Math.max(across, down), `${name}: the drawing spans ${Math.round(across * 100)}% across, ${Math.round(down * 100)}% down`).toBeGreaterThan(0.9);
    }
    expect(await violations(page)).toEqual([]);
    if (process.env.LANDING_SHOTS) await page.screenshot({ path: resolve(process.env.LANDING_SHOTS, `${name}.png`) });
  });
}
