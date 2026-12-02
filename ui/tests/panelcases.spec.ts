import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { expect, test } from "@playwright/test";
import { boards, dashboard } from "./boards";
import { open, serve, violations, type Answerer } from "./mock";

// The page beside infr's `dashboard verify`: each case of
// schema/examples/panels.cases.json is one panel and its answers, with what the page draws of it,
// its data-values. crates/infr-cli/tests/verify.rs holds verify to the same file: a panel it says is
// answered is one the page draws a value for, and one the page draws nothing for is never answered.
test.use({ timezoneId: "UTC" });

interface Case {
  name: string;
  panel: { id: string; queries: { id: string; kind: string; name?: string; where?: string[] }[] } & Record<string, unknown>;
  answers: Record<string, unknown>;
  v: number;
  page: { values: number };
}

const cases = JSON.parse(readFileSync(resolve(import.meta.dirname, "../../schema/examples/panels.cases.json"), "utf8")) as Case[];
const [from, to] = [1_000_000_000_000n, 1_120_000_000_000n];
const heldAt = `?view=board&project=standin&dash=overview&dv=1&pv=2&from=${from}&to=${to}&v=${to}&k=7`;

/** Each case's answer, by the query that asks it: an app series by its name, log stats by their `where`. */
function answerer(): Answerer {
  const byName = new Map<string, unknown>();
  const byWhere = new Map<string, unknown>();
  for (const c of cases)
    for (const q of c.panel.queries) {
      const answer = c.answers[q.id];
      if (answer === undefined) continue;
      if (q.kind === "app-series" && q.name !== undefined) byName.set(q.name, answer);
      else if (q.where !== undefined) byWhere.set(q.where[0], answer);
    }
  // Each answer says the project it is of, as the server's do.
  const of = (url: URL, answer: unknown) => (answer === undefined ? undefined : { ...(answer as object), project: { name: url.searchParams.get("project"), version: BigInt(url.searchParams.get("project_version")!) } });
  return (url) => {
    if (url.pathname === "/v1/app/series") return of(url, byName.get(url.searchParams.get("name") ?? ""));
    if (url.pathname === "/v1/app/logs/stats") return of(url, url.searchParams.getAll("where").map((w) => byWhere.get(w)).find((a) => a !== undefined));
    return undefined;
  };
}

test("every panel case draws what the cases say the page draws", async ({ page, context }) => {
  const panels = cases.map((c, i) => ({ ...c.panel, grid: { x: (i % 2) * 12, y: Math.floor(i / 2) * 6, w: 12, h: 6 } }));
  const { api } = boards({ dashboards: { standin: { overview: [dashboard("standin", "Cases", panels)] } } }, answerer());
  await serve(context, api);
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, heldAt);
  await expect(page.locator("[data-panel][data-drawn=yes]")).toHaveCount(cases.length);
  for (const c of cases) {
    const frame = page.locator(`[data-panel="${c.panel.id}"]`);
    await expect(frame, c.name).toHaveAttribute("data-values", String(c.page.values));
  }
  expect(await violations(page)).toEqual([]);
});
