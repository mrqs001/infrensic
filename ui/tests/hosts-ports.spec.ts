import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import { boards, held } from "./boards";
import { ALPHA, BETA, END, HOUR, MINUTE, SECOND, Status, buckets, graph, listeners, open, overview, producers, scoped, serve, violations, type Answerer } from "./mock";

// Hosts, Ports, search, the band and the top bar by project.
//
// The world: boards.ts's projects (orchard at version 1, standin at version 2, whose parts are
// sources), over three hosts. alpha and beta are orchard's; gamma is outside it and runs
// mail.service, which listens on 25. Asked of orchard, each route answers as the server does
// (crates/infr-server/tests/explore_scope.rs): its hosts alone, its workloads alone, its sockets
// alone, a socket handed between a part and an outside workload naming the outside one, and a
// host outside it refused. standin names no host: its producers are none. Under Everything else
// the host and socket routes refuse unclaimed=yes, so the page asks them of everything.
test.use({ timezoneId: "UTC" });

const GIB = 1024 ** 3;
const GAMMA = "00000000000000000000000000ca11a0";
const MAIL = { authority: `host:${GAMMA}`, kind: "Unit", namespace: "-", name: "mail.service" };
const LEGACY = { authority: `host:${ALPHA}`, kind: "Unit", namespace: "-", name: "legacy.service" };
const WEB = { authority: `host:${ALPHA}`, kind: "Unit", namespace: "-", name: "web.service" };
const DB = { authority: `host:${BETA}`, kind: "Unit", namespace: "-", name: "db.service" };
const F = END - HOUR;
const V = END - MINUTE;
const HELD = `from=${F}&to=${END}&v=${V}&k=4000`;
const HOSTS_UNCLAIMED = "no project claims a host or a socket, so what no project claims holds every one: ask this without unclaimed, for everything";

type Q = URLSearchParams;
const project = (q: Q) => q.get("project");

/** Each host's own figures: alpha 0.5 of 4 cores, 2 of 8 GiB, load 1.5, pressure 10%; beta 0.25 of 2, 1 of 4 GiB, load 3, pressure 20%; gamma busy. `silent(producer, i)` drops a bucket. */
function hostFigures(url: URL, silent: (producer: string, i: number) => boolean = () => false, wavy = false) {
  const q = url.searchParams;
  const from = BigInt(q.get("from")!);
  const to = BigInt(q.get("to")!);
  const width = (to - from) / 240n;
  const producer = q.get("producers")!;
  const of: Record<string, [number, number, number, number, number, number]> = {
    [ALPHA]: [0.5, 4, 8 * GIB, 6 * GIB, 1.5, 0.1],
    [BETA]: [0.25, 2, 4 * GIB, 3 * GIB, 3, 0.2],
    [GAMMA]: [7, 8, 16 * GIB, 1 * GIB, 9, 0.9],
  };
  const [busy, cpus, total, free, load, pressure] = of[producer];
  // For pictures: each figure moves as a working host's does; the tests' figures are flat.
  const seed = producer === ALPHA ? 0 : producer === BETA ? 17 : 31;
  const wave = (i: number) => (wavy ? 1 + 0.35 * Math.sin((i + seed) / 11) + 0.15 * Math.cos((i + seed * 3) / 4) : 1);
  const s = (v: number, moves = 1) => buckets(from, to, width, (i) => (silent(producer, i) ? null : v * (1 + (wave(i) - 1) * moves)));
  const series = { cpu_busy_cores: s(busy), cpus: s(cpus, 0), memory_total_bytes: s(total, 0), memory_available_bytes: s(free, 0.2), load1: s(load), pressure_cpu_some: s(pressure) };
  const b = (v: number) => buckets(from, to, width, (i) => v * wave(i));
  const devices = wavy
    ? [
        { subject: JSON.stringify({ disk: { device: "nvme0n1" } }), series: { read_bytes: b(2.4e6), write_bytes: b(5.1e6), busy: b(0.12) } },
        { subject: JSON.stringify({ interface: { name: "eth0" } }), series: { rx_bytes: b(1.8e6), tx_bytes: b(0.9e6), rx_errors: b(0), tx_errors: b(0), rx_dropped: b(0.02), tx_dropped: b(0) } },
        { subject: JSON.stringify({ mount: { path: "/", device: "/dev/nvme0n1p2" } }), series: { size_bytes: b(0).map((p) => ({ ...p, value: 240 * GIB })), available_bytes: b(0).map((p) => ({ ...p, value: 96 * GIB })), inodes_free: b(0).map((p) => ({ ...p, value: 12_400_000 })) } },
      ]
    : [];
  return { k: BigInt(q.get("k")!), from, to, interval_ns: width, producer, series, devices, state: "ok", could_not_read: null };
}

const listener = (producer: string, id: string, port: number, holder: typeof WEB) => ({ producer, id, netns: 1, bind: { ip: "0.0.0.0", port }, presence: "Present", holders: [{ process: { pid: port }, workload: holder }], holders_complete: true, socket_unit: null });

/** The world above; `also` answers first, when it returns something. */
function threeHosts(also?: Answerer) {
  // What a scoped answer says of its project, as the server says it.
  return boards({}, async (url, request) => {
    const given = also ? await also(url, request) : undefined;
    if (given !== undefined) return scoped(url, given);
    const mine = here(url);
    return mine === undefined ? undefined : scoped(url, mine);
  });
}

function here(url: URL): unknown {
  {
    const q = url.searchParams;
    const p = project(q);
    switch (url.pathname) {
      case "/v1/producers": {
        const at = BigInt(q.get("at")!);
        const all = producers(at, BigInt(q.get("k")!));
        if (p === "standin") return { at, k: all.k, producers: [] };
        if (p === "orchard") return all;
        return { ...all, producers: [...all.producers, { ...all.producers[0], producer: GAMMA, hostname: "gamma" }] };
      }
      case "/v1/graph": {
        if (q.get("at") === "newest") return undefined;
        const g = graph(BigInt(q.get("at")!), BigInt(q.get("k")!));
        if (p === "standin") return { ...g, graph: { workloads: [], edges: [], producers: [] }, parts: [] };
        if (p === "orchard") return undefined;
        const mail = { key: MAIL, certainty: "Exact", basis: "test", members: [{ producer: GAMMA, process: { boot_id: "b", pid: 30, start_ticks: 1 }, presence: "Present", container: null, pod: null, certainty: "Exact", basis: "test" }] };
        return { ...g, graph: { ...g.graph, workloads: [...g.graph.workloads, mail], producers: [...g.graph.producers, { ...g.graph.producers[0], producer: GAMMA }] } };
      }
      case "/v1/metrics/host": {
        const producer = q.get("producers")!;
        if (q.get("unclaimed") !== null) return new Status(400, HOSTS_UNCLAIMED);
        if (p === "orchard" && producer === GAMMA) return new Status(400, `host ${GAMMA} is not one of project orchard's hosts at version 1`);
        if (p === "standin") return new Status(400, `host ${producer} is not one of project standin's hosts at version 2`);
        return hostFigures(url);
      }
      case "/v1/metrics/overview": {
        if (q.get("unclaimed") !== null) return new Status(400, "this route does not answer unclaimed=yes");
        const o = overview(url, (name) => (name === "web.service" ? 0.5 : name === "front.service" ? 0.2 : name === "mail.service" ? 3 : name === "db.service" ? 0.1 : null));
        if (p === "standin") return { ...o, workloads: [] };
        if (p === "orchard") return o;
        const one = o.workloads[0];
        return { ...o, workloads: [...o.workloads, { ...one, workload: MAIL, contributors: [{ ...one.contributors[0], producer: GAMMA, label: "mail.service", path: "/system.slice/mail.service" }], cpu_cores: { ...one.cpu_cores, values: one.cpu_cores.values.map(() => 3) }, cpu_limit_cores: { ...one.cpu_limit_cores, values: one.cpu_cores.values.map(() => null) } }] };
      }
      case "/v1/listeners": {
        if (q.get("unclaimed") !== null) return new Status(400, HOSTS_UNCLAIMED);
        const at = BigInt(q.get("at")!);
        const mine = [listener(ALPHA, "l1", 7001, WEB), listener(BETA, "l2", 5432, DB)];
        const views = [ALPHA, BETA].map((producer) => ({ producer, coverage: "Yes", capabilities: [], pending: 0, lost: 0 }));
        if (p === "standin") return { at, k: BigInt(q.get("k")!), listeners: [], producers: [], says: "TCP listening sockets" };
        if (p === "orchard") return { at, k: BigInt(q.get("k")!), listeners: mine, producers: views, says: "TCP listening sockets" };
        return { at, k: BigInt(q.get("k")!), listeners: [...mine, listener(GAMMA, "l3", 25, MAIL)], producers: [...views, { ...views[0], producer: GAMMA }], says: "TCP listening sockets" };
      }
      case "/v1/listeners/diff": {
        if (q.get("unclaimed") !== null) return new Status(400, HOSTS_UNCLAIMED);
        const socket = listener(ALPHA, "l1", 7001, WEB);
        const handed = { socket, holders_before: [{ process: { pid: 9 }, workload: LEGACY }], holders_after: socket.holders };
        // Of orchard, the outside holder is named; of everything, nothing is outside.
        return { hosts: [{ producer: ALPHA, known: true, came: [], went: [], holders_changed: [p === "orchard" ? { ...handed, outside: [LEGACY] } : handed] }] };
      }
      default:
        return undefined;
    }
  }
}

const hostsAsked = (w: ReturnType<typeof threeHosts>["world"]) => w.of("/v1/metrics/host").map((a) => a.url.searchParams.get("producers"));
const tile = (page: Page, id: string) => page.getByTestId(`strip-${id}`);
const view = (page: Page) => page.locator("main.view");

test.describe("Hosts of a project", () => {
  test("orchard's two hosts only: gamma's figures are never asked, each host's figures are the whole host's, and its workloads alone are tabled", async ({ page, context }) => {
    const { world, api } = threeHosts();
    await serve(context, api);
    await open(page, `?view=hosts&project=orchard&${HELD}`);
    await expect(page.getByRole("region", { name: "Host alpha" })).toBeVisible();
    await expect(page.getByRole("region", { name: "Host beta" })).toBeVisible();
    await expect(page.getByRole("region", { name: "Host gamma" })).toHaveCount(0);
    await expect(page.getByTestId("scope-line")).toHaveText("orchard's 2 hosts: its clusters' nodes and the hosts its parts name. A host's figures are the whole host's, with what else runs on it.");
    for (const name of ["alpha", "beta"]) await expect(page.getByRole("region", { name: `Host ${name}` }).getByTestId("whole-host")).toHaveText("The whole host, with what else runs on it");
    // The hosts at a glance: each one's own figures at V.
    const glance = page.locator("table.hosts-glance tbody tr");
    await expect(glance).toHaveCount(2);
    await expect(glance.nth(0)).toContainText("alpha");
    await expect(glance.nth(0)).toContainText("0.50 of 4 cores");
    await expect(glance.nth(1)).toContainText("beta");
    await expect(glance.nth(1)).toContainText("3.00");
    // The namespace and pod tables are orchard's workloads alone.
    const preset = page.getByRole("region", { name: "By namespace" });
    await expect(preset.locator("table.leaders-now tbody tr")).toHaveCount(3);
    await expect(preset).not.toContainText("mail.service");
    expect(hostsAsked(world).sort()).toEqual([ALPHA, BETA]);
    // Every question of hosts is asked of orchard at its version.
    for (const path of ["/v1/producers", "/v1/metrics/host", "/v1/metrics/overview"]) {
      const asked = world.of(path);
      expect(asked.length, path).toBeGreaterThan(0);
      for (const a of asked) expect([path, a.url.searchParams.get("project"), a.url.searchParams.get("project_version")]).toEqual([path, "orchard", "1"]);
    }
    await expect(page.getByTestId("summary")).toHaveText("2 hosts of orchard, all covered");
    await expect(page.getByTestId("band-busy")).toContainText("0.75 of 6.0 cores busy");
    await expect(page.getByTestId("band-busy")).toContainText("at V, 2 of orchard's 2 hosts reporting");
    expect(await violations(page)).toEqual([]);
  });

  test("of everything, gamma is a host like the others", async ({ page, context }) => {
    const { world, api } = threeHosts();
    await serve(context, api);
    await open(page, `?view=hosts&${HELD}`);
    await expect(page.getByRole("region", { name: "Host gamma" })).toBeVisible();
    await expect(tile(page, "busy").locator(".figure")).toHaveText("7.75 of 14 cores busy");
    await expect(page.getByRole("region", { name: "By namespace" })).toContainText("mail.service");
    await expect(page.getByRole("region", { name: "Host gamma" }).getByTestId("whole-host")).toHaveCount(0);
    expect(hostsAsked(world).sort()).toEqual([ALPHA, BETA, GAMMA].sort());
    await expect(page.getByTestId("summary")).toHaveText("3 hosts, all covered");
  });

  test("the combined strip adds busy cores and memory over the hosts, gives the busiest host's load and pressure, and counts out a host silent at V", async ({ page, context }) => {
    // beta reports in the first half of the range only, with the higher load.
    const { api } = threeHosts((url) => (url.pathname === "/v1/metrics/host" && url.searchParams.get("producers") !== GAMMA ? hostFigures(url, (p, i) => p === BETA && i >= 120) : undefined));
    await serve(context, api);
    await open(page, `?view=hosts&project=orchard&from=${F}&to=${END}&v=${END - SECOND}&k=4000`);
    // At the range's end, beta is silent: alpha alone, said.
    await expect(tile(page, "busy").locator(".figure")).toHaveText("0.50 of 4 cores busy");
    await expect(tile(page, "busy").locator(".detail")).toContainText("1 of orchard's 2 hosts reporting at V; beta: no reading at V");
    await expect(tile(page, "load").locator(".figure")).toHaveText("1.50 load, one minute");
    await expect(tile(page, "load").locator(".detail")).toContainText("highest: alpha");
    // A host counted out is marked as a state, not drawn as zero.
    await expect(tile(page, "busy")).toHaveClass(/short/);
    await expect(page.locator("table.hosts-glance tr", { hasText: "beta" })).toContainText("no reading at V");
    // Early in the range both report: added up, and the highest is beta's.
    await open(page, `?view=hosts&project=orchard&from=${F}&to=${END}&v=${F + 10n * MINUTE}&k=4000`);
    await expect(tile(page, "busy").locator(".figure")).toHaveText("0.75 of 6 cores busy");
    await expect(tile(page, "busy").locator(".detail")).toHaveText("2 of orchard's 2 hosts reporting at V");
    await expect(tile(page, "busy")).not.toHaveClass(/short/);
    await expect(tile(page, "memory").locator(".figure")).toHaveText("3.0 GiB of 12.0 GiB in use");
    await expect(tile(page, "load").locator(".figure")).toHaveText("3.00 load, one minute");
    await expect(tile(page, "load").locator(".detail")).toContainText("highest: beta");
    await expect(tile(page, "pressure").locator(".figure")).toHaveText("20.0% CPU pressure");
    // The strip of Hosts opens nothing: it is the view it would open.
    await expect(tile(page, "busy").getByRole("link")).toHaveCount(0);
  });

  test("a range with no data says so in words in the strip, and draws nothing as zero", async ({ page, context }) => {
    const { api } = threeHosts((url) => (url.pathname === "/v1/metrics/host" ? { k: 0n, from: BigInt(url.searchParams.get("from")!), to: BigInt(url.searchParams.get("to")!), producer: url.searchParams.get("producers"), series: {}, devices: [], state: "none", could_not_read: null } : undefined));
    await serve(context, api);
    await open(page, `?view=hosts&project=orchard&${HELD}`);
    await expect(tile(page, "busy").locator(".figure")).toHaveText("Busy CPU not known");
    await expect(tile(page, "busy").locator(".detail")).toHaveText("0 of orchard's 2 hosts reporting at V; alpha: no readings in this range; beta: no readings in this range");
    await expect(tile(page, "busy").locator(".spark-none")).toHaveText("no readings in this range");
    await expect(page.locator(".strip svg.spark")).toHaveCount(0);
    await expect(page.locator("table.hosts-glance tbody tr").first()).toContainText("no readings in this range");
    await expect(page.locator("table.hosts-glance tbody")).not.toContainText("0.00");
  });

  test("a host enrolled that has sent nothing, and one never enrolled, are counted out and said", async ({ page, context }) => {
    const { api } = threeHosts((url) => {
      if (url.pathname === "/v1/producers" && project(url.searchParams) === "orchard") {
        const p = producers(BigInt(url.searchParams.get("at")!), BigInt(url.searchParams.get("k")!));
        return { ...p, producers: [p.producers[0], { producer: BETA, records: false, enrolled: true }, { producer: GAMMA, records: false, enrolled: false }] };
      }
      if (url.pathname === "/v1/graph" && project(url.searchParams) === "orchard" && url.searchParams.get("at") !== "newest") {
        const g = graph(BigInt(url.searchParams.get("at")!), BigInt(url.searchParams.get("k")!));
        return { ...g, graph: { ...g.graph, producers: g.graph.producers.filter((x) => x.producer === ALPHA) } };
      }
      if (url.pathname === "/v1/metrics/host" && url.searchParams.get("producers") !== ALPHA) return { k: 4000n, from: BigInt(url.searchParams.get("from")!), to: BigInt(url.searchParams.get("to")!), producer: url.searchParams.get("producers"), series: {}, devices: [], state: "none", could_not_read: null };
      return undefined;
    });
    await serve(context, api);
    await open(page, `?view=hosts&project=orchard&${HELD}`);
    await expect(page.getByTestId("summary")).toHaveText("3 hosts of orchard, 2 not covered at this time");
    await expect(tile(page, "busy").locator(".detail")).toHaveText(`1 of orchard's 3 hosts reporting at V; 0000be7a: its agent has sent nothing; ${GAMMA.slice(-8)}: no agent has enrolled as it`);
    await expect(page.getByRole("region", { name: `Host ${GAMMA.slice(-8)}` })).toContainText("named by orchard, and no agent has enrolled as it");
    await expect(page.getByRole("region", { name: "Host 0000be7a" })).toContainText("has sent nothing yet");
  });
});

test.describe("a project that names no host", () => {
  test("standin's Hosts and the band say why there is no host and no CPU; the band keeps its ruler and K rail, and no host's figures are asked", async ({ page, context }) => {
    const { world, api } = threeHosts();
    await serve(context, api);
    for (const [width, height] of [[1280, 800], [390, 844]] as const) {
      await page.setViewportSize({ width, height });
      await open(page, `?view=hosts&project=standin&${HELD}`);
      await expect(page.getByTestId("no-hosts")).toHaveText("standin names no host: its parts are sources.");
      await expect(page.getByTestId("band-busy").locator("strong")).toHaveText("No CPU to show");
      await expect(page.getByTestId("band-busy").locator("span")).toHaveText("standin names no host, so there is no host's CPU to add up");
      await expect(page.locator(".band-plot")).toBeVisible();
      await expect(page.getByLabel("As known by")).toBeVisible();
      await expect(page.getByTestId("summary")).toHaveText("standin names no host");
      // Nothing of the hosts is drawn as empty or zero.
      await expect(page.locator(".strip")).toHaveCount(0);
      await expect(page.locator(".hosts-view")).not.toContainText("Reading");
      await page.screenshot({ path: test.info().outputPath(`hosts-standin-${width}.png`) });
    }
    // Ports says it too.
    await open(page, `?view=ports&project=standin&${HELD}`);
    await expect(page.getByTestId("no-sockets")).toHaveText("No socket is held by standin's workloads: standin names no host.");
    expect(hostsAsked(world)).toEqual([]);
    // The note says where standin's telemetry and every host are.
    await expect(page.getByRole("link", { name: "standin's Logs" })).toHaveAttribute("href", `?view=logs&project=standin&pv=2&${HELD}`);
    await open(page, `?view=hosts&project=standin&${HELD}`);
    await page.getByRole("link", { name: "Hosts of Everything" }).click();
    await expect(page.getByTestId("scope-words")).toHaveText("Everything");
    await expect(page.getByRole("region", { name: "Host gamma" })).toBeVisible();
    expect(new URL(page.url()).search).toBe(`?view=hosts&${HELD}`);
  });
});

test.describe("Everything else", () => {
  test("Hosts and Ports show every host and socket, asked with no scope, and say why in one line", async ({ page, context }) => {
    const { world, api } = threeHosts();
    await serve(context, api);
    await open(page, `?view=hosts&unclaimed=yes&${HELD}`);
    await expect(page.getByTestId("scope-line")).toHaveText("No project claims a host, so Everything else shows every host, as Everything does.");
    await expect(page.getByRole("region", { name: "Host gamma" })).toBeVisible();
    await expect(tile(page, "busy").locator(".figure")).toHaveText("7.75 of 14 cores busy");
    await expect(page.getByRole("region", { name: "By namespace" })).toContainText("mail.service");
    await expect(page.getByTestId("band-busy")).toContainText("at V, 3 of 3 hosts reporting");
    await open(page, `?view=ports&unclaimed=yes&${HELD}`);
    await expect(page.getByTestId("scope-line")).toHaveText("No project claims a socket, so Everything else shows every socket, as Everything does.");
    await expect(page.getByRole("region", { name: "Ports of gamma" }).locator('tr[data-port="25"]')).toContainText("mail.service");
    await expect(page.getByRole("alert")).toHaveCount(0);
    for (const path of ["/v1/producers", "/v1/metrics/host", "/v1/metrics/overview", "/v1/listeners", "/v1/listeners/diff"]) {
      expect(world.of(path).length, path).toBeGreaterThan(0);
      for (const a of world.of(path)) expect([path, a.url.searchParams.get("unclaimed"), a.url.searchParams.get("project")]).toEqual([path, null, null]);
    }
  });
});

test.describe("Ports and search of a project", () => {
  test("orchard's sockets alone, each host's coverage, and a socket that changed hands names the holder outside orchard", async ({ page, context }) => {
    const { world, api } = threeHosts();
    await serve(context, api);
    await open(page, `?view=ports&project=orchard&${HELD}`);
    await expect(page.getByTestId("scope-line")).toHaveText("The sockets orchard's workloads hold, on its hosts. A socket whose holders are not known is left out.");
    await expect(page.getByRole("region", { name: "Ports of alpha" }).locator('tr[data-port="7001"]')).toContainText("web.service");
    await expect(page.getByRole("region", { name: "Ports of beta" }).locator('tr[data-port="5432"]')).toContainText("db.service");
    await expect(page.getByRole("region", { name: "Ports of gamma" })).toHaveCount(0);
    await expect(page.locator('tr[data-port="25"]')).toHaveCount(0);
    await expect(page.getByRole("list", { name: "Each host at V" }).locator("li")).toHaveText([/alpha\s*watched/, /beta\s*watched/]);
    const handed = page.getByTestId("handed");
    await expect(handed).toHaveText("Handed on: 0.0.0.0:7001, from legacy.service to web.service. legacy.service is outside orchard.");
    for (const path of ["/v1/listeners", "/v1/listeners/diff"]) for (const a of world.of(path)) expect([path, a.url.searchParams.get("project"), a.url.searchParams.get("project_version")]).toEqual([path, "orchard", "1"]);
    // Of everything, the same hand-over names no outside.
    await open(page, `?view=ports&${HELD}`);
    await expect(page.getByTestId("handed")).toHaveText("Handed on: 0.0.0.0:7001, from legacy.service to web.service");
  });

  for (const refused of [false, true]) {
    test(`search distinguishes a ${refused ? "refused" : "pending"} socket read from an answered-empty search`, async ({ page, context }) => {
      const gate = held();
      const { api } = threeHosts(async (url) => {
        if (url.pathname !== "/v1/listeners") return undefined;
        if (refused) return new Status(503, "socket evidence unavailable");
        await gate.until;
        return scoped(url, { ...listeners(url), listeners: [] });
      });
      await serve(context, api);
      await open(page, `?view=services&project=orchard&${HELD}`);
      const box = page.getByRole("combobox", { name: "Search services, hosts and ports" });
      await box.fill("65432");
      const menu = page.locator(".search .found");
      await expect(menu).toContainText(refused ? "socket evidence unavailable" : "Reading sockets at V");
      await expect(menu).not.toContainText("Nothing at V");
      if (!refused) {
        gate.letGo();
        await expect(menu).toHaveText("Nothing at V by that name or port.");
      }
    });
  }

  test("search finds only orchard's sockets, asked of orchard", async ({ page, context }) => {
    const { world, api } = threeHosts();
    await serve(context, api);
    await open(page, `?view=services&project=orchard&${HELD}`);
    await expect(page.getByTestId("scope-words")).toHaveText("orchard, version 1");
    const box = page.getByRole("combobox", { name: "Search services, hosts and ports" });
    await box.click();
    await box.fill("7001");
    await expect(page.getByRole("option")).toHaveText([/port 7001\s*0\.0\.0\.0:7001 on alpha, held by web\.service/]);
    await box.fill("25");
    await expect(page.getByText("Nothing at V by that name or port.")).toBeVisible();
    await box.fill("gamma");
    await expect(page.getByText("Nothing at V by that name or port.")).toBeVisible();
    for (const a of world.of("/v1/listeners")) expect([a.url.searchParams.get("project"), a.url.searchParams.get("project_version")]).toEqual(["orchard", "1"]);
    // Of everything, gamma's port is found.
    await open(page, `?view=services&${HELD}`);
    await box.click();
    await box.fill("25");
    await expect(page.getByRole("option")).toHaveText([/port 25\s*0\.0\.0\.0:25 on gamma, held by mail\.service/]);
  });
});

test.describe("answers of another version", () => {
  test("host figures and sockets of another version are said and not drawn", async ({ page, context }) => {
    // The hosts' charts and the sockets say version 2 of orchard, which is at version 1.
    const two = (url: URL, answer: object) => ({ ...answer, project: { name: "orchard", version: 2n } });
    const { api } = threeHosts((url) => {
      if (url.pathname === "/v1/metrics/host" && project(url.searchParams) === "orchard") return two(url, hostFigures(url));
      if (url.pathname === "/v1/listeners" && project(url.searchParams) === "orchard") return two(url, { at: V, k: 4000n, listeners: [listener(ALPHA, "l1", 7001, WEB)], producers: [], says: "TCP listening sockets" });
      if (url.pathname === "/v1/metrics/overview" && project(url.searchParams) === "orchard") return two(url, overview(url));
      return undefined;
    });
    await serve(context, api);
    await open(page, `?view=hosts&project=orchard&pv=1&${HELD}`);
    const words = "This answer is of version 2, not the 1 shown: reading it again";
    await expect(page.locator(".hosts-view .strip")).toContainText(words);
    await expect(tile(page, "busy")).toHaveCount(0);
    await expect(page.getByTestId("band-busy")).toContainText(words);
    await expect(page.getByTestId("band-busy")).not.toContainText("cores busy");
    await expect(page.locator("figure.chart")).toHaveCount(0);
    await expect(page.getByRole("region", { name: "By namespace" })).toContainText(words);
    await expect(page.locator("table.leaders-now")).toHaveCount(0);
    await open(page, `?view=ports&project=orchard&pv=1&${HELD}`);
    await expect(view(page)).toContainText(words);
    await expect(page.locator('tr[data-port="7001"]')).toHaveCount(0);
  });
});

/** The view body's content box: its width less its padding. */
async function contentBox(page: Page, selector: string) {
  return page.locator(selector).evaluate((el) => {
    const r = el.getBoundingClientRect();
    const c = getComputedStyle(el);
    return { left: r.left + Number.parseFloat(c.paddingLeft), right: r.right - Number.parseFloat(c.paddingRight) };
  });
}

async function spans(page: Page, within: string, selectors: string[]) {
  const box = await contentBox(page, within);
  for (const s of selectors) {
    const all = await page.locator(s).all();
    expect(all.length, s).toBeGreaterThan(0);
    for (const el of all) {
      const b = (await el.boundingBox())!;
      expect(Math.abs(b.x - box.left), `${s} starts at the view's edge`).toBeLessThanOrEqual(4);
      expect(Math.abs(b.x + b.width - box.right), `${s} reaches the view's other edge`).toBeLessThanOrEqual(4);
    }
  }
}

for (const [width, height] of [[1280, 800], [390, 844]] as const) {
  test(`Hosts and Ports of orchard fill their box at ${width}×${height}`, async ({ page, context }) => {
    const { api } = threeHosts();
    await serve(context, api);
    await page.setViewportSize({ width, height });
    await open(page, `?view=hosts&project=orchard&${HELD}`);
    await expect(page.locator("figure.chart").first()).toBeVisible();
    await expect(page.locator("table.leaders-now tbody tr").first()).toBeVisible();
    // The view takes the main box, and what it shows spans the view.
    const main = (await view(page).boundingBox())!;
    const hosts = (await page.locator(".hosts-view").boundingBox())!;
    expect(Math.abs(hosts.width - main.width)).toBeLessThanOrEqual(4 + 16);
    await spans(page, ".hosts-view", [".hosts-view .strip", ".hosts-view .glance-wrap", ".hosts-view section.host", "table.by-namespace", ".hosts-view .leaders"]);
    // The four host charts share the host's width, none left over.
    const charts = await page.getByRole("region", { name: "Host alpha" }).locator(".host-charts").evaluate((el) => {
      const r = el.getBoundingClientRect();
      const kids = [...el.children].map((c) => c.getBoundingClientRect());
      return { right: r.right, far: Math.max(...kids.map((k) => k.right)) };
    });
    expect(Math.abs(charts.right - charts.far)).toBeLessThanOrEqual(4);
    await page.screenshot({ path: test.info().outputPath(`hosts-orchard-${width}.png`), fullPage: false });
    await open(page, `?view=ports&project=orchard&${HELD}`);
    await expect(page.locator('tr[data-port="7001"]')).toBeVisible();
    await spans(page, ".ports", [".ports .coverage-line"]);
    await page.screenshot({ path: test.info().outputPath(`ports-orchard-${width}.png`) });
  });
}

test("axe finds nothing serious on Hosts and Ports of orchard, nor on standin's Hosts", async ({ page, context }) => {
  const { api } = threeHosts();
  await serve(context, api);
  for (const address of [`?view=hosts&project=orchard&${HELD}`, `?view=ports&project=orchard&${HELD}`, `?view=hosts&project=standin&${HELD}`]) {
    await open(page, address);
    await expect(page.getByTestId("scope-words")).toBeVisible();
    await page.waitForTimeout(300);
    const found = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa"]).analyze();
    expect(found.violations.filter((v) => v.impact === "serious" || v.impact === "critical").map((v) => `${address}: ${v.id}: ${v.nodes.map((n) => n.target).join(" ")}`)).toEqual([]);
  }
});

test.describe("pictures", () => {
  test.skip(!process.env.SHOTS, "pictures are taken with SHOTS=1");
  for (const [width, height] of [[1280, 800], [390, 844]] as const) {
    test(`Hosts and Ports for orchard, standin and Everything else at ${width}×${height}`, async ({ page, context }) => {
      const { api } = threeHosts((url) => (url.pathname === "/v1/metrics/host" && !(project(url.searchParams) === "orchard" && url.searchParams.get("producers") === GAMMA) && project(url.searchParams) !== "standin" ? hostFigures(url, () => false, true) : undefined));
      await serve(context, api);
      await page.setViewportSize({ width, height });
      for (const [name, address] of [
        ["hosts-orchard", `?view=hosts&project=orchard&${HELD}`],
        ["ports-orchard", `?view=ports&project=orchard&${HELD}`],
        ["hosts-standin", `?view=hosts&project=standin&${HELD}`],
        ["ports-standin", `?view=ports&project=standin&${HELD}`],
        ["hosts-else", `?view=hosts&unclaimed=yes&${HELD}`],
        ["ports-else", `?view=ports&unclaimed=yes&${HELD}`],
      ]) {
        await open(page, address);
        await expect(page.getByTestId("scope-words")).toBeVisible();
        await page.waitForTimeout(900);
        await page.screenshot({ path: test.info().outputPath(`${name}-${width}.png`) });
        // The view scrolls inside the page: each further screen of it.
        for (let n = 2; n <= 6; n++) {
          const moved = await page.locator("main.view").evaluate((main) => {
            for (const el of [main, document.scrollingElement!]) {
              const before = el.scrollTop;
              el.scrollTop += Math.min(el.clientHeight, window.innerHeight) - 60;
              if (el.scrollTop !== before) return true;
            }
            return false;
          });
          if (!moved) break;
          await page.waitForTimeout(300);
          await page.screenshot({ path: test.info().outputPath(`${name}-${width}-${n}.png`) });
        }
      }
    });
  }
});
