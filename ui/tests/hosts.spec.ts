import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Locator } from "@playwright/test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { ALPHA, BETA, END, open, overview, serve, world } from "./mock";

// The Services list, the Hosts view with each host's charts, devices and the namespace preset,
// and the Ports view's holders and coverage. On the fixture server, against telemetry.json.

const FIXTURE = resolve(import.meta.dirname, "../../target/ui-fixture");
const read = (name: string) => readFileSync(resolve(FIXTURE, name), "utf8").trim();
const at = (search: string) => read("link").replace("/#", `/${search}#`);
const KIB = 1024;
const MIB = 1024 * KIB;
const GIB = 1024 * MIB;

/** Bytes as the page writes them: the largest unit with a whole number in front. */
function bytes(v: number): string {
  if (v >= GIB) return `${(v / GIB).toFixed(1)} GiB`;
  if (v >= MIB) return `${(v / MIB).toFixed(v >= 100 * MIB ? 0 : 1)} MiB`;
  if (v >= KIB) return `${(v / KIB).toFixed(v >= 100 * KIB ? 0 : 1)} KiB`;
  return `${v} B`;
}

async function rows(table: Locator): Promise<string[][]> {
  await expect(table.locator("tbody tr").first()).toBeVisible();
  // Not an earlier question's rows, kept on screen while a newer one is answered.
  await expect(table).not.toHaveClass(/waiting/);
  return table.locator("tbody tr").evaluateAll((trs) => trs.map((tr) => [...tr.querySelectorAll("td, th")].map((c) => (c.textContent ?? "").trim())));
}

test.describe("on the fixture server", () => {
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  let truth: any;
  test.beforeAll(() => {
    truth = JSON.parse(read("telemetry.json"));
  });

  test("the Services view lists every service at V, with its tied telemetry, and opens one", async ({ page }) => {
    await page.goto(at("?view=services"));
    const list = page.getByRole("region", { name: "Services at V" });
    const names = await rows(list.locator("table"));
    expect(names.map((r) => r[0])).toEqual([...truth.map.workloads_at_end].sort());
    const row = (name: string) => list.locator("tbody tr", { hasText: name });
    await expect(row("web.service").locator("td.telemetry")).toHaveText([...truth.sources[0].signals].sort().join(", "));
    await expect(row("front.service").locator("td.telemetry")).toHaveText(truth.frontend.source.signals.join(", "));
    await expect(row("batch.service").locator("td.telemetry")).toHaveText("none tied");
    await row("web.service").getByRole("button", { name: "web.service" }).click();
    await expect(page.getByRole("article", { name: "web.service" })).toBeVisible();
  });

  test("the Hosts view shows alpha's charts, its disk, interface and mount, and beta as not reporting", async ({ page }) => {
    await page.goto(at("?view=hosts"));
    const h = truth.samples.host;
    const alpha = page.getByRole("region", { name: `Host ${h.hostname}` });
    const latest = (id: string) => alpha.getByTestId(`${h.producer.slice(-8)}-${id}-latest`);
    await expect(latest("busy")).toHaveText(`${h.cpu_busy_cores.toFixed(2)} cores at V`);
    await expect(alpha.locator(`[data-chart="${h.producer.slice(-8)}-busy"]`)).toContainText(`all ${h.cpus.toFixed(2)} cores`);
    await expect(latest("memory")).toHaveText(`${bytes(h.memory_used_bytes)} at V`);
    await expect(latest("load")).toHaveText(`${h.load1.toFixed(2)} at V`);
    await expect(latest("pressure")).toHaveText(`${(h.pressure_cpu_some * 100).toFixed(1)}% at V`);
    // The disk, the interface and the mount, each named.
    const disk = alpha.getByRole("region", { name: `Disk ${h.disk.device}` });
    await expect(disk.getByTestId(`${h.producer.slice(-8)}-disk-${h.disk.device}-latest`)).toHaveText(`read ${bytes(h.disk.read_bytes_per_s)}/s at V; written ${bytes(h.disk.write_bytes_per_s)}/s at V`);
    await expect(disk.getByTestId(`${h.producer.slice(-8)}-disk-${h.disk.device}-busy-latest`)).toHaveText(`${(h.disk.busy * 100).toFixed(1)}% at V`);
    const nic = alpha.getByRole("region", { name: `Interface ${h.interface.name}` });
    await expect(nic.getByTestId(`${h.producer.slice(-8)}-if-${h.interface.name}-latest`)).toHaveText(`received ${bytes(h.interface.rx_bytes_per_s)}/s at V; sent ${bytes(h.interface.tx_bytes_per_s)}/s at V`);
    await expect(nic.getByTestId(`${h.producer.slice(-8)}-if-${h.interface.name}-errors-latest`)).toContainText(`errors received ${h.interface.errors.toFixed(2)}/s at V`);
    const mounts = await rows(alpha.locator("table.mounts"));
    expect(mounts).toEqual([[h.mount.path, h.mount.device, `${bytes(h.mount.size_bytes - h.mount.available_bytes)} of ${bytes(h.mount.size_bytes)}`, bytes(h.mount.available_bytes), h.mount.inodes_free.toLocaleString("en-US")]]);
    // beta reads no metrics, and was not watched at V: said, nothing drawn.
    const beta = page.getByRole("region", { name: `Host ${truth.samples.silent_host.hostname}` });
    await expect(beta).toContainText("not watched at V");
    await expect(beta).toContainText("no readings in this range");
    await expect(beta.locator("figure.chart")).toHaveCount(0);
  });

  test("the namespace preset adds up CPU and working set by group, names the leaders, and counts the pods monitored", async ({ page }) => {
    await page.goto(at("?view=hosts"));
    const w = truth.samples.workloads;
    const preset = page.getByRole("region", { name: "By namespace" });
    // The fixture's services are systemd units: one group, its sums those of the services with a reading.
    expect(await rows(preset.locator("table.by-namespace"))).toEqual([["systemd units", String(truth.map.workloads_at_end.length), `${w["web.service"].cpu_cores.toFixed(2)} cores`, bytes(w["web.service"].memory_working_set_bytes + w["front.service"].memory_working_set_bytes)]]);
    expect((await rows(preset.locator("table.leaders-now"))).map((r) => r[0])).toEqual(["web.service"]);
    await expect(preset.getByTestId("pods")).toHaveText("No Kubernetes pod was monitored at V.");
  });

  test("the Ports view shows each socket's holders, and each host's coverage at V", async ({ page }) => {
    await page.goto(at("?view=ports"));
    const alpha = page.getByRole("region", { name: "Ports of alpha" });
    await expect(alpha.locator('tr[data-port="7003"]')).toContainText("front.service");
    await expect(alpha.locator('tr[data-port="7002"]')).toContainText("web.service, worker.service");
    const coverage = page.getByRole("list", { name: "Each host at V" });
    await expect(coverage.locator("li", { hasText: "alpha" })).toContainText("watched");
    await expect(coverage.locator("li", { hasText: "beta" })).toContainText("not watched: no agent run covers this time");
  });
});

test.describe("with answers given by the test", () => {
  test("the namespace preset by Kubernetes namespace: sums by namespace, the leading pods by CPU and by working set at V and over the range, and the pods", async ({ page, context }) => {
    const ns = (namespace: string, name: string, pods: string[]) => ({
      key: { authority: "cluster:lab", kind: "K8s", namespace, name },
      certainty: "Exact",
      basis: "test",
      members: pods.map((pod, i) => ({ producer: ALPHA, process: { boot_id: "b", pid: 10 + i, start_ticks: 1 }, presence: "Present", container: "c", pod, certainty: "Exact", basis: "test" })),
    });
    // Two replicas of 0.6 cores; one pod of 1 core; one that falls from 2 cores to 0.1 halfway;
    // and one with little CPU and the most memory.
    const workloads = [ns("shop", "cart", ["cart-1", "cart-2"]), ns("shop", "batch", ["batch-1"]), ns("shop", "web", ["web-1"]), ns("auth", "cache", ["cache-1"])];
    const cpu: Record<string, (i: number) => number | null> = { cart: () => 0.6, batch: () => 1, web: (i) => (i < 120 ? 2 : 0.1), cache: () => 0.05 };
    const memory: Record<string, number> = { cart: 100 * MIB, batch: 100 * MIB, web: 100 * MIB, cache: 2 * GIB };
    const { api } = world(undefined, (url) => {
      if (url.pathname === "/v1/graph") {
        const g = { at: url.searchParams.get("at") === "newest" ? END : BigInt(url.searchParams.get("at")!), k: 4242n, records: 1, took_ms: 1, graph: { workloads, edges: [], producers: [ALPHA, BETA].map((producer) => ({ producer, coverage: "Yes", capabilities: [], pending: 0, lost: 0 })) } };
        return g;
      }
      if (url.pathname === "/v1/metrics/overview") {
        const o = overview(url);
        const steps = o.steps.length;
        o.workloads = workloads.map((w) => {
          const name = w.key.name;
          const each = Array.from({ length: steps }, (_, i) => cpu[name](i));
          const held = each.map(() => memory[name]);
          const n = w.members.length;
          const total = (v: (number | null)[]) => ({ values: v.map((x) => (x === null ? null : x * n)), covered: v.map(() => 1), reporting: v.map(() => n) });
          // Each pod, with its own values: the server's contributors.
          const contributors = w.members.map((m) => ({ producer: ALPHA, kind: "pod", label: `kubepods-pod${m.pod}.slice`, path: `/kubepods.slice/kubepods-pod${m.pod}.slice`, memory: "working_set", cpu_from_processes: false, made_again: 0, state: "ok", pod: m.pod, cpu_cores: each, memory_bytes: held }));
          return { workload: w.key, of: n, contributors, cpu_cores: total(each), cpu_limit_cores: total(each.map(() => null)), memory_bytes: total(held) };
        }) as typeof o.workloads;
        return o;
      }
      return undefined;
    });
    await serve(context, api);
    await open(page, "?view=hosts");
    const preset = page.getByRole("region", { name: "By namespace" });
    expect(await rows(preset.locator("table.by-namespace"))).toEqual([
      ["namespace shop", "3", "2.30 cores", "400 MiB"],
      ["namespace auth", "1", "0.05 cores", "2.0 GiB"],
    ]);
    // A leader is a pod: the 1-core pod leads at V, before two replicas of 0.6 added together would.
    expect(await rows(preset.locator("table.leaders-now"))).toEqual([
      ["shop/batch-1", "1.00 cores", "100 MiB"],
      ["shop/cart-1", "0.60 cores", "100 MiB"],
      ["shop/cart-2", "0.60 cores", "100 MiB"],
      ["shop/web-1", "0.10 cores", "100 MiB"],
      ["auth/cache-1", "0.05 cores", "2.0 GiB"],
    ]);
    // Over the range, web-1's 2 cores in the first half lead.
    expect((await rows(preset.locator("table.leaders-range"))).map((r) => r[0])).toEqual(["shop/web-1", "shop/batch-1", "shop/cart-1", "shop/cart-2", "auth/cache-1"]);
    // By working set apart: the pod with the most memory leads, whatever its CPU.
    expect((await rows(preset.locator("table.leaders-memory-now"))).map((r) => r.slice(0, 2))).toEqual([
      ["auth/cache-1", "2.0 GiB"],
      ["shop/batch-1", "100 MiB"],
      ["shop/cart-1", "100 MiB"],
      ["shop/cart-2", "100 MiB"],
      ["shop/web-1", "100 MiB"],
    ]);
    expect((await rows(preset.locator("table.leaders-memory-range"))).map((r) => r[0])[0]).toBe("auth/cache-1");
    await expect(preset.getByTestId("pods")).toHaveText("5 pods monitored at V, in 2 namespaces.");
  });

  test("axe finds nothing serious on the Hosts and Ports views", async ({ page, context }) => {
    await serve(context, world().api);
    for (const view of ["hosts", "ports", "services"]) {
      await open(page, `?view=${view}`);
      await expect(page.locator("main")).not.toBeEmpty();
      await page.waitForTimeout(300);
      const found = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa"]).analyze();
      expect(found.violations.filter((v) => v.impact === "serious" || v.impact === "critical").map((v) => `${view}: ${v.id}: ${v.nodes.map((n) => n.target).join(" ")}`)).toEqual([]);
    }
  });
});
