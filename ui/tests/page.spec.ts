import { expect, test, type Page, type Request } from "@playwright/test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

// The fixture: alpha, where front.service and the k3s node agent connect to web.service and
// cache.service starts at 120 s; beta, whose agent falls silent after 60 s. See
// crates/infr-resolve/examples/ui_fixture.rs. Times are T0 plus seconds.
const FIXTURE = resolve(import.meta.dirname, "../../target/ui-fixture");
const read = (name: string) => readFileSync(resolve(FIXTURE, name), "utf8").trim();
const T0 = 1_800_000_000n * 1_000_000_000n;
const at = (seconds: number) => T0 + BigInt(seconds) * 1_000_000_000n;

/** The value a datetime-local input takes for that moment, in this machine's time zone, as the browser's. */
function localInput(ns: bigint): string {
  const d = new Date(Number(ns / 1_000_000n));
  const p = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}T${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`;
}

/** The map, which these cases are of, and where the page lands with no project kept. */
async function open(page: Page) {
  await page.goto(read("link").replace("/#", "/?view=map#"));
  await expect(page.locator(".map-stage[data-laid-ms]")).toBeVisible();
}

/** The React Flow stage, and a workload on it found by search, which unfolds the group that holds it. */
const MAP = ".map-stage";
async function onMap(page: Page, name: string) {
  await page.getByLabel("Find on the map").fill(name);
  return page.locator(`${MAP} .map-box[data-label="${name}"]`);
}

test("the map of alpha shows who connects to web.service, the node agent's connection as a class apart", async ({ page }) => {
  await open(page);
  const chart = page.locator(MAP);
  await expect(chart.getByText("front.service", { exact: true })).toBeVisible();
  await expect(chart.getByText("web.service", { exact: true })).toBeVisible();
  await expect(chart.locator(".map-edge")).toHaveCount(3);
  await expect(chart.locator(".map-edge.agent")).toHaveCount(1);
  // Hidden by the switch, and back: never removed.
  await page.getByLabel("Show node agents' own connections").uncheck();
  await expect(chart.locator(".map-edge.agent")).toHaveCount(0);
  await expect(chart.locator(".map-edge")).toHaveCount(2);
  await page.getByLabel("Show node agents' own connections").check();
  await expect(chart.locator(".map-edge.agent")).toHaveCount(1);
});

test("a workload whose only connections are hidden is not drawn as having none", async ({ page }) => {
  await open(page);
  // A workload with no connection in the window is drawn as idle, in its group.
  await expect((await onMap(page, "cache.service")).and(page.locator(".idle"))).toHaveCount(1);
  // worker.service is drawn among the holders of web.service's second socket, not as idle.
  await expect((await onMap(page, "worker.service")).and(page.locator(".idle"))).toHaveCount(0);
  await page.getByLabel("Show node agents' own connections").uncheck();
  // k3s.service is drawn without its hidden connections, and not as idle.
  await expect(await onMap(page, "k3s.service")).toHaveCount(1);
  await expect((await onMap(page, "k3s.service")).and(page.locator(".idle"))).toHaveCount(0);
  await expect(page.locator(".hidden-note")).toHaveText("1 workload has connections only with node agents, which are hidden.");
});

test("at the newest scan, the host that fell silent is shown as not seen", async ({ page }) => {
  await open(page);
  await expect(page.locator(".hosts li.unsurveyed")).toContainText("beta");
  await expect(page.locator(".hosts li:not(.unsurveyed)")).toContainText("alpha");
  await expect(page.getByTestId("summary")).toHaveText("2 hosts, 1 not covered at this time");
});

test("a service that had not started yet is not on the page at an earlier time", async ({ page }) => {
  await open(page);
  await expect((await onMap(page, "cache.service")).and(page.locator(".idle"))).toHaveCount(1);
  await page.getByLabel("Exact time").fill(localInput(at(60)));
  await expect(page.getByTestId("true-at")).toContainText(":00.000000000");
  await expect(await onMap(page, "cache.service")).toHaveCount(0);
  await expect((await onMap(page, "db.service")).and(page.locator(".idle"))).toHaveCount(1);
});

test("as known before beta's records arrived, beta has sent nothing, though alpha is all there", async ({ page }) => {
  await open(page);
  await page.locator("#known-at").fill(read("k-alpha"));
  await expect(page.getByTestId("known-at")).toContainText(`the first ${read("k-alpha")} of`);
  // Nothing by this K names beta: it is the agent enrolled that has sent nothing.
  await expect(page.locator(".hosts li.unsurveyed")).toHaveCount(1);
  await expect(page.locator(".hosts li.unsurveyed")).toContainText("it has sent nothing yet");
  await expect(page.locator(".hosts li.unsurveyed")).not.toContainText("beta");
  await expect(page.locator(MAP).getByText("web.service", { exact: true })).toBeVisible();
});

test("while a chosen place in the log is being answered, the page labels the map it still shows", async ({ page }) => {
  await open(page);
  await expect(page.getByTestId("known-at")).toContainText("everything stored");
  // The answer for a chosen K is held back for two seconds.
  await page.route(/\/v1\/(graph|producers)\?.*k=/, async (route) => {
    await new Promise((r) => setTimeout(r, 2000));
    await route.continue();
  });
  await page.locator("#known-at").fill(read("k-alpha"));
  await expect(page.locator(".loading")).toHaveText("Loading the chosen time");
  await expect(page.getByTestId("known-at")).toContainText("everything stored");
  await expect(page.locator(".hosts li.unsurveyed")).toHaveCount(1);
  await expect(page.getByTestId("known-at")).toContainText(`the first ${read("k-alpha")} of`, { timeout: 10_000 });
  await expect(page.locator(".loading")).toHaveCount(0);
});

test("times are shown to the nanosecond the API gave", async ({ page, request }) => {
  await open(page);
  const answer = await request.get("/v1/graph?at=newest", { headers: { Authorization: `Bearer ${read("api-token")}` } });
  const text = await answer.text();
  const ns = BigInt(/"at":(\d+)/.exec(text)![1]);
  // Past 2^53, with a fraction a JavaScript number would round.
  expect(ns > 2n ** 53n && ns % 1_000_000_000n !== 0n).toBe(true);
  await expect(page.getByTestId("true-at")).toContainText(`.${String(ns % 1_000_000_000n).padStart(9, "0")}`);
});

test("a service opens with its members, its connections both ways, and its host's agent", async ({ page }) => {
  await open(page);
  await page.locator(MAP).getByRole("button", { name: /^web\.service / }).click();
  const panel = page.getByRole("complementary", { name: "web.service" });
  await expect(panel.getByRole("heading", { name: "Who connects to it" })).toBeVisible();
  await expect(panel).toContainText("front.service");
  await expect(panel).toContainText("the host's node agent");
  await expect(panel).toContainText("alpha: Watching");
});

test("a connection to a socket the workload holds with another is shown coming in, with the other named", async ({ page }) => {
  await open(page);
  await page.locator(MAP).getByRole("button", { name: /^web\.service / }).click();
  const web = page.getByRole("complementary", { name: "web.service" });
  const incoming = web.locator("section", { hasText: "Who connects to it" });
  await expect(incoming).toContainText("batch.service");
  await expect(incoming).toContainText("it holds the socket together with worker.service");
  await expect(web.locator("section", { hasText: "What it connects to" })).toContainText("Nothing in the last");
});

test("the first place in the log can be chosen exactly, and before any record every host is unseen, not quiet", async ({ page }) => {
  await open(page);
  await page.getByLabel("Exact place in the log").fill("0");
  await expect(page.getByTestId("known-at")).toContainText("the first 0 of");
  await expect(page.locator(".hosts li.unsurveyed")).toHaveCount(2);
  await expect(page.locator(".empty")).toContainText("and 2 hosts were not watched then");
});

test("a service's charts show what it used at V: its CPU, its memory against its limit, and its host", async ({ page }) => {
  await open(page);
  await page.locator(MAP).getByRole("button", { name: /^web\.service / }).click();
  const panel = page.getByRole("complementary", { name: "web.service" });
  await expect(panel.getByTestId("cpu-latest")).toHaveText("0.50 cores at V");
  await expect(panel.getByTestId("memory-latest")).toHaveText("200 MiB at V");
  await expect(panel.locator('[data-chart="memory"]')).toContainText("limit 256 MiB");
  await expect(panel.getByTestId("host-cpu-latest")).toHaveText("0.80 cores at V");
  // Every value is reachable without hovering.
  await panel.locator('[data-chart="cpu"] summary').click();
  await expect(panel.locator('[data-chart="cpu"] .chart-table tbody tr:not(.absent)').first()).toContainText("0.50 cores");
});

test("the charts span the page's range, to the newest moment, and moving V does not move them", async ({ page }) => {
  await open(page);
  await page.locator(MAP).getByRole("button", { name: /^web\.service / }).click();
  const panel = page.getByRole("complementary", { name: "web.service" });
  const cpu = panel.locator('[data-chart="cpu"]');
  await expect(panel.getByTestId("cpu-latest")).toHaveText("0.50 cores at V");
  const [from, to] = [BigInt((await cpu.getAttribute("data-from"))!), BigInt((await cpu.getAttribute("data-to"))!)];
  expect(to - from).toBe(3_600_000_000_000n);
  // The newest moment is the latest at which every live host had looked and its host samples had
  // arrived: alpha last scanned at 290 s, but its last samples were read at 285 s. beta, silent
  // since 60 s, is not live.
  expect(localInput(to)).toBe(localInput(at(285)));
  await page.getByLabel("Exact time").fill(localInput(at(120)));
  await expect(page.getByTestId("true-at")).toContainText(`${localInput(at(120)).slice(11)}.000000000`);
  await expect(cpu).toHaveAttribute("data-from", String(from));
  await expect(cpu).toHaveAttribute("data-to", String(to));
  await expect(panel.getByTestId("cpu-latest")).toHaveText("0.50 cores at V");
});

test("as known before any sample arrived, a chart says so and draws nothing", async ({ page }) => {
  await open(page);
  await page.locator(MAP).getByRole("button", { name: /^web\.service / }).click();
  await page.locator("#known-at").fill(read("k-records"));
  const panel = page.getByRole("complementary", { name: "web.service" });
  await expect(panel.getByTestId("cpu-note")).toContainText("no samples known at this place in the log");
  await expect(panel.locator('[data-chart="cpu"] path')).toHaveCount(0);
});

test("a chart tells a host that reads no metrics, a reading that failed, and a first reading apart", async ({ page }) => {
  await open(page);
  // front.service was read once, at the end: a rate needs a second reading.
  await page.locator(MAP).getByRole("button", { name: /^front\.service / }).click();
  await expect(page.getByRole("complementary", { name: "front.service" }).getByTestId("cpu-note")).toContainText("waiting for a second reading");
  // Nothing accounts cache.service's cgroup, and the agent said so.
  await (await onMap(page, "cache.service")).click();
  await expect(page.getByRole("complementary", { name: "cache.service" }).getByTestId("cpu-note")).toContainText("could not be read: nothing accounts it");
  // beta's agent reads no metrics: said, and no line at zero.
  await page.getByLabel("Exact time").fill(localInput(at(55)));
  await (await onMap(page, "db.service")).click();
  const db = page.getByRole("complementary", { name: "db.service" });
  await expect(db.getByTestId("cpu-note")).toContainText("its host's agent reads no metrics");
  await expect(db.locator('[data-chart="cpu"] path')).toHaveCount(0);
});

test("the ports view lists what listened at V, held by whom, and says what changed", async ({ page }) => {
  await open(page);
  await page.getByRole("link", { name: "Ports" }).click();
  const alpha = page.getByRole("region", { name: "Ports of alpha" });
  await expect(alpha.locator('tr[data-port="7001"]')).toContainText("web.service");
  await expect(alpha.locator('tr[data-port="7002"]')).toContainText("web.service, worker.service");
  await expect(page.getByText("TCP listening sockets", { exact: false })).toBeVisible();
  // Nothing listened differently on alpha in the last minute before V; beta was not watched then.
  await page.getByLabel("Changes since").selectOption("1");
  await expect(page.getByTestId("no-changes")).toHaveText("Nothing changed on the hosts watched at both times.");
  await expect(page.locator(".change", { hasText: "beta" })).toContainText("Not known");
  // An hour back is before alpha's agent watched too: what is missing then is not known to have stopped.
  await page.getByLabel("Changes since").selectOption("60");
  await expect(page.locator(".change", { hasText: "alpha" })).toContainText("Not known");
});

test("the token leaves no trace: not in the address, history, requests, referrers or storage, and a reload has none", async ({ page, context }) => {
  const token = read("api-token");
  const seen: Request[] = [];
  page.on("request", (r) => seen.push(r));
  await open(page);
  expect(page.url()).not.toContain(token);
  expect(page.url()).not.toContain("#");
  for (const r of seen) {
    expect(r.url()).not.toContain(token);
    expect((await r.allHeaders())["referer"] ?? "").not.toContain(token);
  }
  expect(await page.evaluate(() => [localStorage.length, sessionStorage.length, document.cookie])).toEqual([0, 0, ""]);
  // A tab opened from this one, and a reload, start without it.
  const [child] = await Promise.all([context.waitForEvent("page"), page.evaluate(() => window.open(window.location.href))]);
  await expect(child.getByRole("alert")).toContainText("opens from its link");
  await page.reload();
  await expect(page.getByRole("alert")).toContainText("opens from its link");
  // The link opened again in the same tab changes only the fragment: the page takes it all the same.
  await page.goto(read("link"));
  await expect(page.locator(".strip .tiles")).toBeVisible();
  expect(page.url()).not.toContain(token);
  // No entry of this tab's history holds it, so neither does a copy of the tab.
  await page.goBack();
  expect(page.url()).not.toContain(token);
  await page.goForward();
  expect(page.url()).not.toContain(token);
  await page.goBack();
  await page.goBack();
  expect(page.url()).not.toContain(token);
});
