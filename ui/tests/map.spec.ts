import AxeBuilder from "@axe-core/playwright";
import { expect, test, type BrowserContext, type Page } from "@playwright/test";
import { resolve } from "node:path";
import { ALPHA, BETA, END, HOUR, MINUTE, POLICY, Reply, Status, json, open, scoped, serve, world, type Answerer } from "./mock";

// The fluid map, on React Flow's DOM: grouped by host or cluster, then Kubernetes
// namespace, systemd and containers; outside addresses and unnamed processes folded per host
// where the host is known and into "unassigned" where not; read by keyboard, never drawn with a
// label under 12 px. A workload or a group is dragged, a group folds, and each is written as one
// move to the kept places, and is
// drawn there after a reload; a 412 is put on the head once, and said the second time; a late
// answer never undoes a later move, and a refresh never drops a drag.

type Key = { authority: string; kind: string; namespace: string; name: string };
const CLUSTER = "cluster:lab";
const NAMESPACES = ["shop", "search", "auth", "billing", "media", "ops"];
const F = END - HOUR;
const V = END - MINUTE;
const HELD = `from=${F}&to=${END}&v=${V}&k=4000`;

const member = (producer: string, pid: number, pod: string | null = null) => ({ producer, process: { boot_id: "b", pid, start_ticks: 1 }, presence: "Present", container: null, pod, certainty: "Exact", basis: "test" });
const edge = (client: unknown, server: unknown, connections = 1, extra: Record<string, unknown> = {}) => ({ client, client_container: null, server, server_container: null, connections, possible: 0, class: "Ordinary", basis: "Accepted", direction_known: true, ...extra });
const views = [ALPHA, BETA].map((producer) => ({ producer, coverage: "Yes", capabilities: [], pending: 0, lost: 0 }));
const workloadsOf = (keys: Key[]) => keys.map((s, i) => ({ key: s, certainty: "Exact", basis: "test", members: [member(s.authority === `host:${BETA}` ? BETA : ALPHA, 100 + i, s.kind === "K8s" ? `${s.name}-pod` : null)] }));
const nodeId = (k: Key) => `w:${k.authority}|${k.kind}|${k.namespace}|${k.name}`;

/** 60 services and 300 edges: 48 Kubernetes workloads in six namespaces of one cluster, 8 systemd units on alpha, 4 containers on beta. */
function big(at: bigint, k: bigint) {
  const services: Key[] = [];
  for (const ns of NAMESPACES) for (let i = 0; i < 8; i++) services.push({ authority: CLUSTER, kind: "K8s", namespace: ns, name: `${ns}-${i}` });
  for (let i = 0; i < 8; i++) services.push({ authority: `host:${ALPHA}`, kind: "Unit", namespace: "-", name: `unit-${i}.service` });
  for (let i = 0; i < 4; i++) services.push({ authority: `host:${BETA}`, kind: "Container", namespace: "-", name: `box-${i}` });
  const edges: unknown[] = [];
  let seed = 11;
  const rnd = () => (seed = (seed * 48271) % 2147483647) / 2147483647;
  const seen = new Set<string>();
  // 276 edges between services: mostly within a namespace, some across.
  while (edges.length < 276) {
    const a = Math.floor(rnd() * 60);
    const near = rnd() < 0.7 && a < 48 ? Math.floor(a / 8) * 8 + Math.floor(rnd() * 8) : Math.floor(rnd() * 60);
    if (a === near || seen.has(`${a}>${near}`)) continue;
    seen.add(`${a}>${near}`);
    edges.push(edge({ Workload: services[a] }, { Workload: services[near] }, 1 + Math.floor(rnd() * 40)));
  }
  // unit-0.service on alpha talks to ten outside addresses: one fold on alpha. One of them may
  // only possibly be open, and one is the node agent's own: each kept apart.
  for (let i = 0; i < 10; i++) edges.push(edge({ Workload: services[48] }, { Address: { ip: `203.0.113.${i}`, port: 443 } }, 2));
  edges.push(edge({ Workload: services[48] }, { Address: { ip: "203.0.113.200", port: 443 } }, 0, { possible: 3 }));
  edges.push(edge({ Workload: services[49] }, { Address: { ip: "203.0.113.201", port: 443 } }, 1, { class: "NodeAgent" }));
  // A process nobody could name connecting to an outside address: no host is known, so "unassigned".
  edges.push(edge("UnknownProcess", { Address: { ip: "198.51.100.9", port: 80 } }, 4, { direction_known: false }));
  // Two units hold one socket together: the holders are one node, never folded.
  edges.push(edge({ Workload: services[50] }, { Holders: [services[51], services[52]] }, 5));
  while (edges.length < 300) edges.push(edge({ Workload: services[53 + (edges.length % 3)] }, { Workload: services[edges.length % 48] }, 1));
  return { at, k, records: 1000, took_ms: 1, graph: { workloads: workloadsOf(services), edges, producers: views } };
}

/**
 * A map of `n` workloads and `e` edges, in namespaces of ten in two clusters, a tenth of them
 * systemd units on alpha, and an idle namespace and idle containers on beta that no edge names.
 */
function sized(n: number, e: number, at: bigint, k: bigint, extra: Key[] = []) {
  const keys: Key[] = [];
  const units = Math.max(2, Math.round(n / 10));
  const k8s = n - units;
  for (let i = 0; i < k8s; i++) {
    const ns = Math.floor(i / 10);
    keys.push({ authority: ns % 3 === 2 ? "cluster:edge" : CLUSTER, kind: "K8s", namespace: `team-${String(ns).padStart(2, "0")}`, name: `svc-${String(ns).padStart(2, "0")}-${i % 10}` });
  }
  for (let i = 0; i < units; i++) keys.push({ authority: `host:${ALPHA}`, kind: "Unit", namespace: "-", name: `agent-${i}.service` });
  const busy = keys.length;
  for (let i = 0; i < Math.max(3, Math.round(n / 20)); i++) keys.push({ authority: CLUSTER, kind: "K8s", namespace: "quiet", name: `quiet-${i}` });
  for (let i = 0; i < 3; i++) keys.push({ authority: `host:${BETA}`, kind: "Container", namespace: "-", name: `batch-${i}` });
  keys.push(...extra);
  const edges: unknown[] = [];
  let seed = 7;
  const rnd = () => (seed = (seed * 48271) % 2147483647) / 2147483647;
  const seen = new Set<string>();
  while (edges.length < e) {
    const a = Math.floor(rnd() * busy);
    const b = rnd() < 0.75 ? Math.min(busy - 1, Math.floor(a / 10) * 10 + Math.floor(rnd() * 10)) : Math.floor(rnd() * busy);
    if (a === b || seen.has(`${a}>${b}`)) continue;
    seen.add(`${a}>${b}`);
    edges.push(edge({ Workload: keys[a] }, { Workload: keys[b] }, 1 + Math.floor(rnd() * 30)));
  }
  return { at, k, records: 1000, took_ms: 1, graph: { workloads: workloadsOf(keys), edges, producers: views } };
}

const atOf = (url: URL) => (url.searchParams.get("at") === "newest" ? END : BigInt(url.searchParams.get("at")!));
const kOf = (url: URL) => BigInt(url.searchParams.get("k") ?? "4242");

// ---- The map-places API fixture. ----

interface Asked {
  method: string;
  path: string;
  ifMatch: string | undefined;
  ifNoneMatch: string | undefined;
  body: string | null;
}

function fillPlaces(places: Record<string, { x: number; y: number }>, count = 2000) {
  for (let i = Object.keys(places).length; i < count; i++) places[`saved-${i}`] = { x: 0, y: 0 };
}

/** GET and PUT of /v1/map-places and /v1/projects/NAME/map-places. */
function placesStore(opts: { unbuilt?: boolean; forbid?: boolean } = {}) {
  const docs = new Map<string, { text: string; version: number }>();
  const asked: Asked[] = [];
  const gates = new Map<string, Promise<void>>();
  const of = (path: string) => (path === "/v1/map-places" ? "Everything" : `the project ${decodeURIComponent(path.split("/")[3])}`);
  const none = (path: string) => (path === "/v1/map-places" ? "Everything's map has no kept places yet: make them with PUT and If-None-Match: *" : `the map of ${of(path)} has no kept places yet: make them with PUT and If-None-Match: *`);
  const answer: Answerer = async (url, request) => {
    if (!url.pathname.endsWith("/map-places")) return undefined;
    const h = request.headers();
    const a: Asked = { method: request.method(), path: url.pathname, ifMatch: h["if-match"], ifNoneMatch: h["if-none-match"], body: request.postData() };
    asked.push(a);
    if (opts.unbuilt) return new Status(404, "not built yet: map places are unavailable");
    await gates.get(a.method);
    const doc = docs.get(a.path);
    if (a.method === "GET") return doc ? new Reply(200, { ETag: `"${doc.version}"` }, doc.text) : new Status(404, none(a.path));
    if (opts.forbid) return new Status(403, "this token, reader, may read; writing the map's places needs the scope dashboards", { scope: "read", needs: "dashboards" });
    const body = a.body ?? "";
    // The server's rules: whole numbers written with no decimal point, each id at most 300 bytes.
    if (new TextEncoder().encode(body).length > 256 * 1024) return new Status(422, "the map-places document is not taken: 1 problem, each said at its JSON pointer", { problems: [{ at: "/", why: "the document is larger than 256 KiB" }] });
    const parsed = JSON.parse(body) as { schema: string; places: Record<string, { x: number; y: number }>; folded: string[] };
    const wrong = parsed.schema !== "infrensic.map-places/1" || /\d\.\d|e[+-]?\d/i.test(JSON.stringify(Object.values(parsed.places))) || Object.values(parsed.places).some((p) => !Number.isInteger(p.x) || !Number.isInteger(p.y)) || new Set(parsed.folded).size !== parsed.folded.length;
    if (wrong) return new Status(422, "the map-places document is not taken: 1 problem, each said at its JSON pointer", { problems: [{ at: "/places", why: "x is a whole number" }] });
    if (a.ifNoneMatch === "*") {
      if (doc) return new Status(412, `the map-places document of ${of(a.path)} is there already, at version ${doc.version}: change it with If-Match: "${doc.version}"`, { current: doc.version });
      docs.set(a.path, { text: body, version: 1 });
      return new Reply(201, { ETag: '"1"' }, json({ version: 1 }));
    }
    const m = /^"(\d+)"$/.exec(a.ifMatch ?? "");
    if (!m) return new Status(428, 'a change names the version it was made from: send If-Match: "N", N the version it was read at (its ETag), or If-None-Match: * to make it');
    if (!doc) return new Status(404, none(a.path));
    if (Number(m[1]) !== doc.version) return new Status(412, `the map-places document of ${of(a.path)} is at version ${doc.version}, not ${m[1]}: read it again, and make the change on version ${doc.version}`, { current: doc.version });
    if (body === doc.text) return new Reply(200, { ETag: `"${doc.version}"` }, json({ version: doc.version, unchanged: true }));
    docs.set(a.path, { text: body, version: doc.version + 1 });
    return new Reply(200, { ETag: `"${doc.version + 1}"` }, json({ version: doc.version + 1 }));
  };
  return {
    answer,
    asked,
    docs,
    puts: () => asked.filter((x) => x.method === "PUT"),
    doc: (path = "/v1/map-places") => (docs.has(path) ? (JSON.parse(docs.get(path)!.text) as { places: Record<string, { x: number; y: number }>; folded: string[] }) : null),
    /** Another's change, kept between the page's reads. */
    change(path: string, f: (d: { schema: string; places: Record<string, { x: number; y: number }>; folded: string[] }) => void) {
      const d = docs.get(path);
      const parsed = d ? JSON.parse(d.text) : { schema: "infrensic.map-places/1", places: {}, folded: [] };
      f(parsed);
      docs.set(path, { text: `${JSON.stringify(parsed)}\n`, version: (d?.version ?? 0) + 1 });
    },
    /** Holds requests of this method until released. */
    hold(method = "PUT"): () => void {
      let release = () => {};
      gates.set(method, new Promise<void>((r) => (release = r)));
      return () => {
        gates.delete(method);
        release();
      };
    },
  };
}

type Graphs = (url: URL) => unknown;

/** The newest K moves on at each of the page's refreshes, so that each asks the map again. */
function moving() {
  let k = 4242n;
  return () => ({ at: END, k: (k += 1n) });
}

async function mapOf(page: Page, context: BrowserContext, graphs: Graphs, opts: { search?: string; store?: ReturnType<typeof placesStore>; newest?: () => { at: bigint; k: bigint } } = {}) {
  const store = opts.store ?? placesStore();
  const { world: w, api } = world(opts.newest, async (url, request) => {
    const kept = await store.answer(url, request);
    if (kept !== undefined) return kept;
    if (url.pathname === "/v1/graph") return scoped(url, graphs(url));
    return undefined;
  });
  await serve(context, api);
  await open(page, opts.search ?? "?view=map");
  await drawn(page);
  return { store, world: w };
}

const stage = (page: Page) => page.locator(".map-stage");
/** The page read again at its address: its token is in its memory alone, so it is opened again with its link. */
async function reload(page: Page) {
  await open(page, new URL(page.url()).search);
  await drawn(page);
}
/** Drawn: laid out, not busy, and its nodes measured, so that the edges are drawn too. */
async function drawn(page: Page) {
  await expect(page.locator(".map-stage[data-laid-ms]")).toBeVisible({ timeout: 10_000 });
  await expect(page.locator(".map-stage")).not.toHaveAttribute("aria-busy", "true");
  await expect(page.locator(".map-box").first()).toBeVisible();
}
const box = (page: Page, id: string) => page.locator(`[data-node="${id}"]`);
const zoomOf = async (page: Page) => Number(await stage(page).getAttribute("data-zoom"));

/** Drags an element by its middle, in ten steps. */
async function drag(page: Page, selector: string, dx: number, dy: number, between?: () => Promise<void>) {
  const b = (await page.locator(selector).boundingBox())!;
  const from = { x: b.x + b.width / 2, y: b.y + Math.min(b.height / 2, 14) };
  await page.mouse.move(from.x, from.y);
  await page.mouse.down();
  for (let i = 1; i <= 5; i++) await page.mouse.move(from.x + (dx * i) / 10, from.y + (dy * i) / 10);
  if (between) await between();
  for (let i = 6; i <= 10; i++) await page.mouse.move(from.x + (dx * i) / 10, from.y + (dy * i) / 10);
  await page.mouse.up();
}

/** A node's place on the screen. */
const where = async (page: Page, id: string) => (await box(page, id).boundingBox())!;

/** Every label drawn, at the view's zoom: its font size times the zoom, in px. */
async function labelSizes(page: Page): Promise<number[]> {
  const zoom = await zoomOf(page);
  const sizes = await page.locator(".map-box-name, .map-box-kind, .map-box-holds span, .map-group-title, .map-group-count").evaluateAll((els) => els.filter((e) => e.textContent!.trim() !== "").map((e) => Number.parseFloat(getComputedStyle(e).fontSize)));
  return sizes.map((s) => s * zoom);
}

test.describe("at 60 services and 300 edges", () => {
  // A stage large enough to draw them all, so that each is in the DOM.
  test.use({ viewport: { width: 2400, height: 1500 } });
  const bigMap = (page: Page, context: BrowserContext) => mapOf(page, context, (url) => big(atOf(url), kOf(url)));

  test("they are laid out within a second, grouped by namespace, systemd and containers, every label at 12 px or more", async ({ page, context }) => {
    await bigMap(page, context);
    expect(Number(await stage(page).getAttribute("data-laid-ms"))).toBeLessThan(1000);
    // Every service with a connection is drawn once, inside its group.
    await expect(page.locator(".map-box.workload")).toHaveCount(60);
    for (const ns of NAMESPACES) await expect(page.locator(`.map-box.workload[data-in="${CLUSTER}|ns:${ns}"]`)).toHaveCount(8);
    await expect(page.locator(`.map-box.workload[data-in="host:${ALPHA}|systemd"]`)).toHaveCount(8);
    await expect(page.locator(`.map-box.workload[data-in="host:${BETA}|containers"]`)).toHaveCount(4);
    await expect(page.locator(`.map-group[data-group="${CLUSTER}|ns:shop"] .map-group-title`)).toHaveText("namespace shop");
    await expect(page.locator(`.map-group[data-group="${CLUSTER}"] .map-group-title`)).toHaveText("cluster lab");
    // Each group's frame holds its workloads.
    const frame = (await page.locator(`.map-group[data-group="${CLUSTER}|ns:shop"]`).boundingBox())!;
    for (const b of await page.locator(`.map-box.workload[data-in="${CLUSTER}|ns:shop"]`).all()) {
      const r = (await b.boundingBox())!;
      expect(r.x).toBeGreaterThanOrEqual(frame.x);
      expect(r.y).toBeGreaterThanOrEqual(frame.y);
      expect(r.x + r.width).toBeLessThanOrEqual(frame.x + frame.width + 1);
      expect(r.y + r.height).toBeLessThanOrEqual(frame.y + frame.height + 1);
    }
    expect(Math.min(...(await labelSizes(page)))).toBeGreaterThanOrEqual(12);
  });

  test("outside addresses fold per host where the host is known, into unassigned where not, keeping possible counts, node agents and shared holders apart", async ({ page, context }) => {
    await bigMap(page, context);
    const fold = page.locator(`.map-box.fold[data-fold="outside"][data-in="host:${ALPHA}"]`);
    await expect(fold).toHaveCount(1);
    await expect(fold.locator(".map-box-name")).toHaveText("12 outside addresses");
    // What a fold holds is said on it, two shown and the rest counted, and all in its name.
    await expect(fold.locator(".map-box-holds")).toContainText("and 10 more");
    await expect(fold).toHaveAttribute("aria-label", /203\.0\.113\.200:443/);
    // To the fold: the certain connections as one edge, the possible one and the node agent's apart.
    const into = page.locator(`.map-edge[data-to="${await fold.getAttribute("data-node")}"]`);
    await expect(into).toHaveCount(3);
    await expect(into.and(page.locator(".map-edge.possible"))).toHaveCount(1);
    await expect(into.and(page.locator(".map-edge.agent"))).toHaveCount(1);
    await expect(into.and(page.locator(".map-edge:not(.possible):not(.agent)"))).toHaveAttribute("data-connections", "20");
    await expect(into.and(page.locator(".map-edge.possible"))).toHaveAttribute("data-possible", "3");
    // No host is known for a process nobody named that talked to an outside address.
    await expect(page.locator('.map-group[data-group="unassigned"] .map-group-title')).toHaveText("unassigned: no host known");
    await expect(page.locator('.map-box.fold[data-in="unassigned"]')).toHaveCount(2);
    await expect(page.locator(".map-edge.unknown-direction")).toHaveCount(1);
    // The two units that hold one socket together are one node of their own.
    await expect(page.locator(".map-box.party", { hasText: "unit-3.service, unit-4.service" })).toHaveCount(1);
  });

  test("search highlights what matches, and a selection dims all but its neighbourhood", async ({ page, context }) => {
    await bigMap(page, context);
    await page.getByLabel("Find on the map").fill("billing");
    await expect(page.locator(".map-box.match")).toHaveCount(8);
    await expect(page.getByTestId("map-found")).toHaveText("8 matches");
    await page.getByLabel("Find on the map").fill("");
    await expect(page.locator(".map-box.match")).toHaveCount(0);
    const unit = page.getByRole("button", { name: /^unit-2\.service systemd unit/ });
    await unit.click();
    await expect(page.getByRole("complementary", { name: "unit-2.service" })).toBeVisible();
    const near = new Set([...(await unit.getAttribute("data-neighbours"))!.split("\n"), "unit-2.service"]);
    // The panel narrows the stage, and only what is in view is drawn: of what is drawn, its
    // neighbourhood alone is not dimmed, and everything else is.
    await expect(page.locator(".map-box.dim").first()).toBeAttached();
    const lit = await page.locator(".map-box:not(.dim)").evaluateAll((els) => els.map((e) => e.getAttribute("data-label")!));
    const dim = await page.locator(".map-box.dim").evaluateAll((els) => els.map((e) => e.getAttribute("data-label")!));
    expect(lit.length).toBeGreaterThan(1);
    expect(lit.filter((l) => !near.has(l))).toEqual([]);
    expect(dim.filter((l) => near.has(l))).toEqual([]);
    const id = nodeId({ authority: `host:${ALPHA}`, kind: "Unit", namespace: "-", name: "unit-2.service" });
    const touching = await page.locator(".map-edge:not(.dim)").evaluateAll((els, id) => els.every((e) => e.getAttribute("data-from") === id || e.getAttribute("data-to") === id), id);
    expect(touching).toBe(true);
  });

  test("edges are as wide as their connections, and the map pans and zooms by mouse, wheel and keyboard", async ({ page, context }) => {
    await bigMap(page, context);
    const widths = await page.locator(".map-edge .map-edge-line").evaluateAll((els) => els.map((e) => ({ w: Number(getComputedStyle(e).strokeWidth.replace("px", "")), n: Number(e.parentElement!.getAttribute("data-connections")) })));
    const thin = widths.filter((x) => x.n === 1).map((x) => x.w);
    const thick = widths.filter((x) => x.n >= 30).map((x) => x.w);
    expect(Math.min(...thick)).toBeGreaterThan(Math.max(...thin));
    const before = await zoomOf(page);
    const viewport = () => page.locator(".react-flow__viewport").evaluate((e) => getComputedStyle(e).transform);
    // Keyboard: + zooms in, an arrow pans, 0 is the actual size.
    await stage(page).focus();
    await page.keyboard.press("+");
    await expect.poll(() => zoomOf(page)).toBeGreaterThan(before);
    const t0 = await viewport();
    await page.keyboard.press("ArrowRight");
    await expect.poll(viewport).not.toBe(t0);
    await page.keyboard.press("0");
    await expect.poll(() => zoomOf(page)).toBe(1);
    // Mouse: a drag on the ground pans; the wheel pans; Ctrl and the wheel zoom.
    const s = (await stage(page).boundingBox())!;
    const t1 = await viewport();
    await page.mouse.move(s.x + s.width - 12, s.y + s.height - 60);
    await page.mouse.down();
    await page.mouse.move(s.x + s.width - 212, s.y + s.height - 100, { steps: 5 });
    await page.mouse.up();
    await expect.poll(viewport).not.toBe(t1);
    const t2 = await viewport();
    await page.mouse.wheel(0, 200);
    await expect.poll(viewport).not.toBe(t2);
    const z = await zoomOf(page);
    await page.keyboard.down("Control");
    await page.mouse.wheel(0, -300);
    await page.keyboard.up("Control");
    await expect.poll(() => zoomOf(page)).toBeGreaterThan(z);
  });

  test("axe finds nothing serious on the big map", async ({ page, context }) => {
    await bigMap(page, context);
    const found = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa"]).analyze();
    expect(found.violations.filter((v) => v.impact === "serious" || v.impact === "critical").map((v) => `${v.id}: ${v.nodes.slice(0, 3).map((n) => n.target).join(" ")}`)).toEqual([]);
  });
});

test("a keyboard user walks from a service to each neighbour, each brought into view and read at 12 px or more", async ({ page, context }) => {
  await mapOf(page, context, (url) => big(atOf(url), kOf(url)));
  const start = page.getByRole("button", { name: /^unit-2\.service systemd unit/ });
  // Found by search: Enter brings the first match into view and gives it focus.
  await page.getByLabel("Find on the map").fill("unit-2.service");
  await page.getByLabel("Find on the map").press("Enter");
  await expect(start).toBeFocused();
  const neighbours = (await start.getAttribute("data-neighbours"))!.split("\n");
  expect(neighbours.length).toBeGreaterThan(1);
  for (let i = 0; i < neighbours.length; i++) {
    await page.keyboard.press("ArrowRight");
    const focused = page.locator(".map-stage :focus");
    await expect(focused).toHaveAttribute("data-label", neighbours[i]);
    await expect(page.getByTestId("map-said")).toContainText(`${neighbours[i]}, neighbour ${i + 1} of ${neighbours.length} of unit-2.service`);
    // Brought into view, and readable there.
    const r = (await focused.boundingBox())!;
    const s = (await stage(page).boundingBox())!;
    expect(r.y).toBeGreaterThanOrEqual(s.y - 1);
    expect(r.y + r.height).toBeLessThanOrEqual(s.y + s.height + 1);
    expect(r.x).toBeGreaterThanOrEqual(s.x - 1);
    expect(r.x + r.width).toBeLessThanOrEqual(s.x + s.width + 1);
    const size = await focused.locator(".map-box-kind").evaluate((e) => Number.parseFloat(getComputedStyle(e).fontSize));
    expect(size * (await zoomOf(page))).toBeGreaterThanOrEqual(12);
  }
  // Home goes back to where the walk began, and Enter opens it.
  await page.keyboard.press("Home");
  await expect(start).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(page.getByRole("complementary", { name: "unit-2.service" })).toBeVisible();
});

test("past 80 edges, an edge at rest is a faint thread with no arrowhead; a workload hovered or focused draws its own bright, at full width, its other ends lit", async ({ page, context }) => {
  await mapOf(page, context, (url) => big(atOf(url), kOf(url)));
  const unit = page.getByRole("button", { name: /^unit-2\.service systemd unit/ });
  await page.getByLabel("Find on the map").fill("unit-2.service");
  await page.getByLabel("Find on the map").press("Enter");
  await expect(unit).toBeFocused();
  // Focus is one of the three: blur it, and every edge is at rest.
  await page.getByLabel("Find on the map").focus();
  await page.getByLabel("Find on the map").fill("");
  await expect(page.locator(".map-edge.hot")).toHaveCount(0);
  const rest = await page.locator(".map-edge.faint .map-edge-line").evaluateAll((els) => els.map((e) => ({ w: Number.parseFloat(getComputedStyle(e).strokeWidth), o: Number.parseFloat(getComputedStyle(e).strokeOpacity), arrow: e.getAttribute("marker-end") })));
  expect(rest.length).toBeGreaterThan(80);
  expect(Math.max(...rest.map((r) => r.w))).toBeLessThanOrEqual(2);
  expect(Math.min(...rest.map((r) => r.w))).toBeGreaterThanOrEqual(1);
  expect(Math.max(...rest.map((r) => r.o))).toBeLessThanOrEqual(0.25);
  expect(rest.filter((r) => r.arrow !== null)).toEqual([]);
  // Hovered: its edges bright, at their full width, with arrowheads; its neighbours lit; nothing dimmed.
  await unit.hover();
  const id = nodeId({ authority: `host:${ALPHA}`, kind: "Unit", namespace: "-", name: "unit-2.service" });
  const hot = page.locator(".map-edge.hot");
  await expect(hot.first()).toBeAttached();
  const bright = await hot.evaluateAll((els, id) => els.map((e) => ({ mine: e.getAttribute("data-from") === id || e.getAttribute("data-to") === id, o: Number.parseFloat(getComputedStyle(e.querySelector("path")!).strokeOpacity), arrow: e.querySelector("path")!.getAttribute("marker-end"), known: !e.classList.contains("unknown-direction") })), id);
  expect(bright.every((b) => b.mine && b.o === 1)).toBe(true);
  expect(bright.filter((b) => b.known && b.arrow === null)).toEqual([]);
  const near = (await unit.getAttribute("data-neighbours"))!.split("\n");
  const lit = await page.locator(".map-box.end").evaluateAll((els) => els.map((e) => e.getAttribute("data-label")));
  expect(lit.length).toBeGreaterThan(0);
  expect(lit.every((l) => near.includes(l!))).toBe(true);
  await expect(page.locator(".map-box.dim")).toHaveCount(0);
  await page.screenshot({ path: test.info().outputPath(`map-60-hover.png`) });
  // Keyboard focus does the same.
  await page.mouse.move(5, 5);
  await expect(page.locator(".map-edge.hot")).toHaveCount(0);
  await unit.focus();
  await expect(page.locator(".map-edge.hot").first()).toBeAttached();
});

test("a process nobody could name is folded on the host that saw it, into unassigned where none did, never under the other end's host", async ({ page, context }) => {
  const unit = (producer: string, name: string) => ({ authority: `host:${producer}`, kind: "Unit", namespace: "-", name });
  const web = unit(ALPHA, "web.service");
  const db = unit(BETA, "db.service");
  const edges = [
    // An unnamed client on alpha calls db.service on beta.
    edge("UnknownProcess", { Workload: db }, 1, { client_producer: ALPHA }),
    // An answer that does not say which host saw its unnamed client.
    edge("UnknownProcess", { Workload: db }, 2),
    // web.service on alpha is served by an unnamed process on beta.
    edge({ Workload: web }, "UnknownProcess", 3, { server_producer: BETA }),
  ];
  await mapOf(page, context, (url) => ({ at: atOf(url), k: 4242n, records: 10, took_ms: 1, graph: { workloads: workloadsOf([web, db]), edges, producers: views } }));
  const one = async (selector: string) => {
    const found = page.locator(selector);
    await expect(found).toHaveCount(1);
    return (await found.getAttribute("data-node"))!;
  };
  const dbNode = await one('.map-box.workload[data-label="db.service"]');
  const webNode = await one('.map-box.workload[data-label="web.service"]');
  const between = (from: string, to: string) => page.locator(`.map-edge[data-from="${from}"][data-to="${to}"]`);
  const onAlpha = await one(`.map-box.fold[data-fold="unnamed"][data-in="host:${ALPHA}"]`);
  await expect(between(onAlpha, dbNode)).toHaveAttribute("data-connections", "1");
  const unassigned = await one('.map-box.fold[data-fold="unnamed"][data-in="unassigned"]');
  await expect(between(unassigned, dbNode)).toHaveAttribute("data-connections", "2");
  const onBeta = await one(`.map-box.fold[data-fold="unnamed"][data-in="host:${BETA}"]`);
  await expect(between(webNode, onBeta)).toHaveAttribute("data-connections", "3");
});

test.describe("at 200 workloads and 400 edges", () => {
  test("they are drawn within a second of the answer, every label at 12 px or more, only what is in view in the DOM, and the minimap gives the whole", async ({ page, context }) => {
    // When the graph's answer has come, by the page's own clock, and when the first edge is drawn.
    await context.addInitScript(() => {
      const w = window as unknown as { __drawnAt?: number };
      new MutationObserver(() => {
        if (w.__drawnAt === undefined && document.querySelector(".map-edge")) w.__drawnAt = performance.now();
      }).observe(document, { subtree: true, childList: true });
    });
    await mapOf(page, context, (url) => sized(200, 400, atOf(url), kOf(url)));
    await expect(page.locator(".map-edge").first()).toBeAttached();
    const took = await page.evaluate(() => {
      const answered = performance.getEntriesByType("resource").filter((r) => r.name.includes("/v1/graph")).map((r) => (r as PerformanceResourceTiming).responseEnd);
      return (window as unknown as { __drawnAt: number }).__drawnAt - Math.max(...answered);
    });
    expect(took).toBeLessThan(1000);
    expect(Math.min(...(await labelSizes(page)))).toBeGreaterThanOrEqual(12);
    expect(await zoomOf(page)).toBeGreaterThanOrEqual(12 / 13 - 0.001);
    // Only what is in view is in the DOM, and the minimap shows where the view is.
    const inDom = await page.locator(".map-box").count();
    expect(inDom).toBeGreaterThan(10);
    expect(inDom).toBeLessThan(200);
    await expect(page.locator(".react-flow__minimap")).toBeVisible();
    // The idle namespace and the idle containers start folded.
    await expect(stage(page)).toHaveAttribute("data-folded", new RegExp(`(^|\\n)${CLUSTER}\\|ns:quiet(\\n|$)`));
    await page.screenshot({ path: test.info().outputPath(`map-200.png`) });
    // One workload's connections followed by hovering it.
    await page.locator(".map-box.workload").nth(4).hover();
    await expect(page.locator(".map-edge.hot").first()).toBeAttached();
    await page.screenshot({ path: test.info().outputPath(`map-200-hover.png`) });
  });
});

// ---- Kept places. ----

const orchard = (at: bigint, k: bigint) => sized(12, 16, at, k);
/** The first workload of the 12: svc-00-0, in team-00 of the cluster. */
const FIRST = nodeId({ authority: CLUSTER, kind: "K8s", namespace: "team-00", name: "svc-00-0" });
const SECOND_NODE = nodeId({ authority: CLUSTER, kind: "K8s", namespace: "team-00", name: "svc-00-1" });
/** A node no test here moves: alpha's first unit. */
const REF = nodeId({ authority: `host:${ALPHA}`, kind: "Unit", namespace: "-", name: "agent-0.service" });
/** Every two cards drawn (workloads, folds, shared sockets, folded groups) whose boxes overlap, by label. */
async function overlapping(page: Page): Promise<string[]> {
  const cards = await page.locator(".map-box").evaluateAll((els) => els.map((e) => ({ label: e.getAttribute("data-label") ?? e.getAttribute("data-node")!, r: e.getBoundingClientRect() })));
  const out: string[] = [];
  for (let i = 0; i < cards.length; i++)
    for (let j = i + 1; j < cards.length; j++) {
      const [a, b] = [cards[i].r, cards[j].r];
      if (Math.min(a.right, b.right) - Math.max(a.left, b.left) > 0.5 && Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) > 0.5) out.push(`${cards[i].label} on ${cards[j].label}`);
    }
  return out;
}
/** How far one node is from another on the map, in the map's own pixels: the same at any zoom and pan. */
async function apart(page: Page, a: string, b: string) {
  const [ra, rb, zoom] = [await where(page, a), await where(page, b), await zoomOf(page)];
  return { x: (ra.x - rb.x) / zoom, y: (ra.y - rb.y) / zoom };
}

test.describe("kept places", () => {
  test("the development entry point draws the kept map after Strict Mode replays its effects", async ({ page, context }, testInfo) => {
    // The normal mock page uses production React. Build the same index.html and main.tsx with
    // development React so its StrictMode actually disconnects and reconnects the map's effects.
    const { build } = await import("vite");
    const out = testInfo.outputPath("development");
    await build({
      root: resolve(import.meta.dirname, ".."),
      define: { "process.env.NODE_ENV": '"development"' },
      logLevel: "error",
      build: { outDir: out, assetsDir: "development-assets", copyPublicDir: false },
    });
    await page.route((url) => url.pathname === "/" || url.pathname.startsWith("/development-assets/"), (route) => {
      const path = new URL(route.request().url()).pathname.slice(1);
      return route.fulfill({ path: resolve(out, path || "index.html"), headers: { "Content-Security-Policy": POLICY } });
    });
    const store = placesStore();
    const group = `${CLUSTER}|ns:team-00`;
    store.change("/v1/map-places", (d) => d.folded.push(group));
    const { api } = world(undefined, (url, request) => url.pathname === "/v1/graph" ? scoped(url, orchard(atOf(url), kOf(url))) : store.answer(url, request));
    await serve(context, api);
    const read = page.waitForResponse((r) => r.url().endsWith("/map-places") && r.status() === 200);
    await open(page, `?view=map&${HELD}`);
    await read;
    const folded = page.locator(`[data-folded-group="${group}"]`);
    await expect(stage(page)).toHaveAttribute("aria-busy", "false");
    await expect(folded).toBeVisible();
    await folded.click();
    await expect.poll(() => store.doc()?.folded).not.toContain(group);
    expect(store.puts().map((p) => p.ifMatch)).toEqual(['"1"']);
  });

  test("a drag is made with If-None-Match: *, then changed with If-Match, and drawn there after a reload without ELK", async ({ page, context }) => {
    const { store } = await mapOf(page, context, (url) => orchard(atOf(url), kOf(url)));
    expect(await stage(page).getAttribute("data-ran")).toBe("true");
    const before = await where(page, FIRST);
    await drag(page, `[data-node="${FIRST}"]`, 160, 90);
    await expect.poll(() => store.puts().length).toBe(1);
    expect(store.puts()[0]).toMatchObject({ path: "/v1/map-places", ifNoneMatch: "*", ifMatch: undefined });
    expect((await where(page, FIRST)).x - before.x).toBeGreaterThan(100);
    // Every node drawn is placed in that one write, so that a reload finds it all where it was.
    const kept = store.doc()!;
    expect(kept.places[FIRST]).toBeDefined();
    expect(Object.keys(kept.places).length).toBeGreaterThan(12);
    // A second drag changes it, from the version the first made.
    await drag(page, `[data-node="${SECOND_NODE}"]`, 0, 80);
    await expect.poll(() => store.puts().length).toBe(2);
    expect(store.puts()[1]).toMatchObject({ ifMatch: '"1"', ifNoneMatch: undefined });
    const left = { first: await apart(page, FIRST, REF), second: await apart(page, SECOND_NODE, REF) };
    // After a reload: drawn where it was left, and ELK is not run.
    await reload(page);
    expect(await stage(page).getAttribute("data-ran")).toBe("false");
    const found = { first: await apart(page, FIRST, REF), second: await apart(page, SECOND_NODE, REF) };
    for (const k of ["first", "second"] as const) {
      expect(Math.abs(found[k].x - left[k].x), k).toBeLessThan(2);
      expect(Math.abs(found[k].y - left[k].y), k).toBeLessThan(2);
    }
    expect(store.puts()).toHaveLength(2);
  });

  test("after a drag, a workload that arrives in that group, a new namespace and a new host are laid out around the kept cards, none on another", async ({ page, context }) => {
    let extra: Key[] = [];
    // Each that arrives talks to the first workload, so that it is drawn as a card, not in an idle fold.
    const graphs = (url: URL) => {
      const g = sized(12, 16, atOf(url), kOf(url), extra);
      for (const k of extra) g.graph.edges.push(edge({ Workload: k }, { Workload: g.graph.workloads[0].key }, 2));
      return g;
    };
    const { store } = await mapOf(page, context, graphs, { search: `?view=map&${HELD}` });
    // The page read again at a later K: the browser keeps an answer it was given for one address.
    const later = async (k: number) => {
      await open(page, `?view=map&from=${F}&to=${END}&v=${V}&k=${k}`);
      await drawn(page);
    };
    // A short drag, within the card's gaps: the reader puts no card on another.
    await drag(page, `[data-node="${FIRST}"]`, 7, 5);
    await expect.poll(() => store.puts().length).toBe(1);
    const left = await apart(page, FIRST, REF);
    expect(await overlapping(page)).toEqual([]);
    // One more workload in team-00, named to sort first: the packing alone puts it in a kept card's slot.
    extra = [{ authority: CLUSTER, kind: "K8s", namespace: "team-00", name: "aaa-new" }];
    await later(4001);
    await expect(page.locator('.map-box[data-label="team-00/aaa-new"]')).toBeVisible();
    expect(await overlapping(page)).toEqual([]);
    const now = await apart(page, FIRST, REF);
    expect(Math.abs(now.x - left.x)).toBeLessThan(2);
    expect(Math.abs(now.y - left.y)).toBeLessThan(2);
    // And beside it: a namespace and a host not seen before.
    extra = [...extra, { authority: CLUSTER, kind: "K8s", namespace: "aaa-ns", name: "fresh" }, { authority: "host:" + "c".repeat(32), kind: "Unit", namespace: "-", name: "far.service" }];
    await later(4002);
    await expect(page.locator('.map-box[data-label="aaa-ns/fresh"]')).toBeVisible();
    expect(await overlapping(page)).toEqual([]);
    const groups = await page.locator(".map-group.top").evaluateAll((els) => els.map((e) => e.getBoundingClientRect()));
    for (let i = 0; i < groups.length; i++) for (let j = i + 1; j < groups.length; j++) {
      const [a, b] = [groups[i], groups[j]];
      expect(Math.min(a.right, b.right) - Math.max(a.left, b.left) <= 0.5 || Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) <= 0.5, "two top groups overlap").toBe(true);
    }
  });

  test("a drop is never put back by a layout made before it, not for a frame", async ({ page, context }) => {
    await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
    const { world: w } = await mapOf(page, context, (url) => orchard(atOf(url), kOf(url)), { search: "?view=map&range=1h", newest: moving() });
    const graphs = () => w.asked.filter((u) => u.pathname === "/v1/graph").length;
    const asked = graphs();
    const start = await page.locator(`.react-flow__node[data-id="${FIRST}"]`).evaluate((e) => (e as HTMLElement).style.transform);
    await drag(page, `[data-node="${FIRST}"]`, 200, 100, async () => {
      await page.clock.fastForward(30_000);
      await expect.poll(graphs).toBeGreaterThan(asked);
      await page.clock.runFor(300);
      // Every place the node is drawn at from now on.
      await page.locator(`.react-flow__node[data-id="${FIRST}"]`).evaluate((e) => {
        const w = window as unknown as { __at: string[] };
        w.__at = [];
        new MutationObserver(() => w.__at.push((e as HTMLElement).style.transform)).observe(e, { attributes: true, attributeFilter: ["style"] });
      });
    });
    await page.clock.runFor(500);
    const seen = await page.evaluate(() => (window as unknown as { __at: string[] }).__at);
    expect(seen.filter((t) => t === start)).toEqual([]);
  });

  for (const another of [false, true]) {
    test(`the next drag keeps grown groups apart ${another ? "when another writer moves the displaced group" : "after the new child gets a place"}`, async ({ page, context }) => {
      const a = { authority: CLUSTER, kind: "K8s", namespace: "a", name: "a1" };
      const b = { ...a, namespace: "b", name: "b1" };
      const arrived = { ...a, name: "a2" };
      const c = { ...a, authority: "cluster:side", namespace: "c", name: "c1" };
      const ga = `${CLUSTER}|ns:a`;
      const gb = `${CLUSTER}|ns:b`;
      const store = placesStore();
      store.change("/v1/map-places", (d) => {
        d.places = {
          [CLUSTER]: { x: 0, y: 0 }, [ga]: { x: 14, y: 36 }, [gb]: { x: 14, y: 152 },
          [c.authority]: { x: 0, y: 292 }, [`${c.authority}|ns:c`]: { x: 14, y: 36 },
          [nodeId(a)]: { x: 12, y: 34 }, [nodeId(b)]: { x: 12, y: 34 }, [nodeId(c)]: { x: 12, y: 34 },
        };
      });
      await mapOf(page, context, (url) => ({
        at: atOf(url), k: kOf(url), records: 3, took_ms: 1,
        graph: { workloads: workloadsOf([a, b, c, arrived]), edges: [edge({ Workload: a }, { Workload: b }), edge({ Workload: arrived }, { Workload: c })], producers: views },
      }), { store });
      const gap = (a: string, b: string) => page.locator(`.map-group[data-group="${a}"], .map-group[data-group="${b}"]`).evaluateAll(([a, b]) => b.getBoundingClientRect().top - a.getBoundingClientRect().bottom);
      expect(await gap(ga, gb)).toBeGreaterThan(0);
      expect(await gap(CLUSTER, c.authority)).toBeGreaterThan(0);
      expect(store.puts()).toHaveLength(0);
      const theirs = { x: 50, y: 210 };
      if (another) store.change("/v1/map-places", (d) => { d.places[gb] = theirs; });
      await drag(page, `[data-node="${nodeId(b)}"]`, 20, 0);
      await expect.poll(() => store.doc()!.places[nodeId(arrived)]).toBeDefined();
      await expect(stage(page)).toHaveAttribute("data-ran", "false");
      expect(await gap(ga, gb)).toBeGreaterThan(0);
      if (another) expect(store.doc()!.places[gb]).toEqual(theirs);
      await reload(page);
      expect(await gap(ga, gb)).toBeGreaterThan(0);
      expect(await gap(CLUSTER, c.authority)).toBeGreaterThan(0);
      expect(store.puts()).toHaveLength(another ? 2 : 1);
    });
  }

  test("a drag while Find has unfolded an idle group leaves it folded once Find is cleared, and after a reload", async ({ page, context }) => {
    const { store } = await mapOf(page, context, (url) => orchard(atOf(url), kOf(url)));
    const quiet = `${CLUSTER}|ns:quiet`;
    await page.getByLabel("Find on the map").fill("quiet-1");
    await expect(page.locator(`.map-box.workload.match[data-in="${quiet}"]`)).toHaveCount(1);
    await drag(page, `[data-node="${FIRST}"]`, 60, 40);
    await expect.poll(() => store.puts().length).toBe(1);
    expect(store.doc()!.folded).toContain(quiet);
    await page.getByLabel("Find on the map").fill("");
    await expect(page.locator(`[data-folded-group="${quiet}"]`)).toBeVisible();
    await reload(page);
    await expect(page.locator(`[data-folded-group="${quiet}"]`)).toBeVisible();
  });

  test("the places written stay within 2,000 places and 256 KiB, and a move that cannot be kept says so in one line", async ({ page, context }) => {
    const store = placesStore();
    const BOUND = 256 * 1024;
    // Each document contains only off-screen places, so a drag needs room for a new ID.
    const fillTo = (room: number) =>
      store.change("/v1/map-places", (d) => {
        d.places = {};
        d.folded = [];
        const bytesLeft = () => BOUND - Buffer.byteLength(`${JSON.stringify(d)}\n`);
        const point = { x: 0, y: 7 };
        for (let i = 0; bytesLeft() - room > 256; i++) {
          d.places[`gone:${i}`.padEnd(200, "x")] = point;
        }
        // Size the final ASCII ID to leave exactly the requested number of bytes.
        d.places.tail = point;
        const id = "tail" + "x".repeat(bytesLeft() - room);
        delete d.places.tail;
        d.places[id] = point;
        expect(bytesLeft()).toBe(room);
      });
    // Room for the moved node, not for every node drawn.
    fillTo(400);
    await mapOf(page, context, (url) => orchard(atOf(url), kOf(url)), { store });
    await drag(page, `[data-node="${FIRST}"]`, 60, 40);
    await expect.poll(() => store.puts().length).toBe(1);
    expect(new TextEncoder().encode(store.puts()[0].body!).length).toBeLessThanOrEqual(BOUND);
    await expect.poll(() => store.docs.get("/v1/map-places")!.version).toBe(2);
    expect(store.doc()!.places[FIRST]).toBeDefined();
    await expect(page.getByTestId("map-kept")).toContainText("256 KiB");
    // No room even for the move: it is drawn, not kept, and the line says why.
    fillTo(20);
    await reload(page);
    await drag(page, `[data-node="${SECOND_NODE}"]`, 0, 60);
    await expect(page.getByTestId("map-kept")).toContainText("This move is drawn and not kept");
    await expect(page.getByTestId("map-kept")).toContainText("256 KiB");
    for (const p of store.puts()) expect(new TextEncoder().encode(p.body!).length).toBeLessThanOrEqual(BOUND);
  });

  test("a group is dragged by its title bar, its workloads with it", async ({ page, context }) => {
    const { store } = await mapOf(page, context, (url) => orchard(atOf(url), kOf(url)));
    const group = `${CLUSTER}|ns:team-00`;
    const before = await where(page, FIRST);
    await drag(page, `.map-group[data-group="${group}"] .map-group-title`, 120, 60);
    await expect.poll(() => store.puts().length).toBe(1);
    const after = await where(page, FIRST);
    expect(after.x - before.x).toBeGreaterThan(80);
    expect(store.doc()!.places[group]).toBeDefined();
  });

  for (const room of [0, 1]) {
    test(`the retry head has room for ${room} more places after another writer fills it`, async ({ page, context }) => {
      const store = placesStore();
      const path = "/v1/map-places";
      store.change(path, (d) => { d.places.theirs = { x: 4, y: 5 }; });
      await mapOf(page, context, (url) => orchard(atOf(url), kOf(url)), { store });
      const before = await apart(page, FIRST, SECOND_NODE);
      store.change(path, (d) => fillPlaces(d.places, 2000 - room));
      await drag(page, `[data-node="${FIRST}"]`, 60, 0);
      await expect.poll(() => store.asked.filter((a) => a.method === "GET").length).toBe(2);
      await expect(page.getByTestId("map-kept")).toContainText(room ? "what was not moved is not all kept" : "This move is drawn and not kept");
      expect((await apart(page, FIRST, SECOND_NODE)).x).toBeGreaterThan(before.x + 20);
      expect(store.doc()!.places.theirs).toEqual({ x: 4, y: 5 });
      if (room) {
        await expect.poll(() => store.doc()!.places[FIRST]).toEqual(JSON.parse(store.puts()[0].body!).places[FIRST]);
        expect(Object.keys(store.doc()!.places)).toHaveLength(2000);
      } else {
        expect(store.puts()).toHaveLength(1);
        expect(store.doc()!.places[FIRST]).toBeUndefined();
      }
    });
  }

  test("Arrange clears a drag that could only be drawn locally on a full map", async ({ page, context }) => {
    const store = placesStore();
    store.change("/v1/map-places", (d) => fillPlaces(d.places));
    await mapOf(page, context, (url) => orchard(atOf(url), kOf(url)), { store });
    const before = await apart(page, FIRST, SECOND_NODE);
    await drag(page, `[data-node="${FIRST}"]`, 70, 0);
    await expect(page.getByTestId("map-kept")).toContainText("This move is drawn and not kept");
    expect((await apart(page, FIRST, SECOND_NODE)).x).toBeGreaterThan(before.x + 20);
    await page.getByRole("button", { name: "Arrange" }).click();
    await expect.poll(() => store.doc()!.places).toEqual({});
    await expect.poll(async () => Math.abs((await apart(page, FIRST, SECOND_NODE)).x - before.x)).toBeLessThan(1);
    await expect(page.getByTestId("map-kept")).toBeEmpty();
    expect(store.puts()).toHaveLength(1);
  });

  test("an idle group unfolded on a full map stays open locally and says its move was not kept", async ({ page, context }) => {
    const store = placesStore();
    store.change("/v1/map-places", (d) => fillPlaces(d.places));
    await mapOf(page, context, (url) => orchard(atOf(url), kOf(url)), { store });
    const quiet = `${CLUSTER}|ns:quiet`;
    await page.locator(`[data-folded-group="${quiet}"]`).click();
    await expect(page.getByTestId("map-kept")).toContainText("This move is drawn and not kept");
    await expect(page.locator(`.map-box.workload[data-in="${quiet}"]`)).toHaveCount(3);
    expect(store.puts()).toHaveLength(0);
  });

  test("a 412 reads the head and puts the one move on it; a second says so in words", async ({ page, context }) => {
    const store = placesStore();
    await mapOf(page, context, (url) => orchard(atOf(url), kOf(url)), { store });
    await drag(page, `[data-node="${FIRST}"]`, 120, 0);
    await expect.poll(() => store.puts().length).toBe(1);
    // Another's change comes first: a place of their own, kept through the page's write.
    store.change("/v1/map-places", (d) => (d.places["their-node"] = { x: 5, y: 6 }));
    await drag(page, `[data-node="${SECOND_NODE}"]`, 0, 70);
    await expect.poll(() => store.puts().length).toBe(3);
    const [, stale, again] = store.puts();
    expect(stale.ifMatch).toBe('"1"');
    expect(again.ifMatch).toBe('"2"');
    expect(store.asked.filter((a) => a.method === "GET")).toHaveLength(2);
    const kept = store.doc()!;
    expect(kept.places["their-node"]).toEqual({ x: 5, y: 6 });
    expect(kept.places[SECOND_NODE]).toBeDefined();
    await expect(page.getByTestId("map-kept")).not.toContainText("came first");

    // Twice: another change comes just before each of the page's writes.
    let left = 2;
    await page.route("**/v1/map-places", async (route) => {
      if (route.request().method() === "PUT" && left-- > 0) store.change("/v1/map-places", (d) => (d.places["their-node"] = { x: left, y: left }));
      await route.fallback();
    });
    await drag(page, `[data-node="${FIRST}"]`, 0, 60);
    await expect(page.getByTestId("map-kept")).toHaveText("Another change to the map's places came first: move it again.");
    expect(store.puts().slice(3).map((p) => p.ifMatch)).toEqual(['"3"', '"4"']);
  });

  test("an answer that comes after a second drag does not undo it, and the second is written on the first's version", async ({ page, context }) => {
    const { store } = await mapOf(page, context, (url) => orchard(atOf(url), kOf(url)));
    const release = store.hold();
    await drag(page, `[data-node="${FIRST}"]`, 120, 0);
    await expect.poll(() => store.puts().length).toBe(1);
    await drag(page, `[data-node="${SECOND_NODE}"]`, 0, 90);
    const second = await where(page, SECOND_NODE);
    const first = await where(page, FIRST);
    release();
    await expect.poll(() => store.puts().length).toBe(2);
    expect(store.puts()[1].ifMatch).toBe('"1"');
    await expect.poll(() => store.docs.get("/v1/map-places")?.version).toBe(2);
    const second2 = await where(page, SECOND_NODE);
    const first2 = await where(page, FIRST);
    expect(Math.abs(second2.y - second.y)).toBeLessThan(2);
    expect(Math.abs(first2.x - first.x)).toBeLessThan(2);
    expect(store.doc()!.places[FIRST]).toBeDefined();
    expect(store.doc()!.places[SECOND_NODE]).toBeDefined();
  });

  test("a second drag during the 412 reread waits for the first drag's retry", async ({ page, context }) => {
    const { store } = await mapOf(page, context, (url) => orchard(atOf(url), kOf(url)));
    await drag(page, `[data-node="${FIRST}"]`, 7, 5);
    await expect.poll(() => store.docs.get("/v1/map-places")?.version).toBe(1);
    const before = store.doc()!.places;
    store.change("/v1/map-places", (d) => { d.places.theirs = { x: 8, y: 9 }; });
    const release = store.hold("GET");
    await drag(page, `[data-node="${FIRST}"]`, 70, 0);
    await expect.poll(() => store.asked.at(-1)?.method).toBe("GET");
    const first = JSON.parse(store.puts()[1].body!).places[FIRST];
    expect(first.x).toBeGreaterThan(before[FIRST].x);
    await drag(page, `[data-node="${SECOND_NODE}"]`, 0, 70);
    release();
    await expect.poll(() => store.doc()?.places[SECOND_NODE].y).toBeGreaterThan(before[SECOND_NODE].y);
    expect(store.doc()!.places).toMatchObject({ [FIRST]: first, theirs: { x: 8, y: 9 } });
    expect(store.asked.map((a) => a.ifMatch ?? a.method)).toEqual(["GET", "PUT", '"1"', "GET", '"2"', '"3"']);
  });

  test("leaving the map drains the drag and the last key move before the returning map reads", async ({ page, context }) => {
    await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
    const { store } = await mapOf(page, context, (url) => orchard(atOf(url), kOf(url)), { search: `?view=map&${HELD}` });
    const release = store.hold();
    await drag(page, `[data-node="${FIRST}"]`, 60, 0);
    await expect.poll(() => store.puts().length).toBe(1);
    const firstBody = JSON.parse(store.puts()[0].body!).places;
    await box(page, SECOND_NODE).focus();
    await page.keyboard.press("Shift+ArrowDown");
    await page.getByRole("link", { name: "Services", exact: true }).click();
    await expect(stage(page)).toHaveCount(0);
    await page.getByRole("link", { name: "Map", exact: true }).click();
    await expect(stage(page)).toBeAttached();
    release();
    await drawn(page);
    await expect.poll(() => store.doc()?.places[SECOND_NODE]).toEqual({ x: firstBody[SECOND_NODE].x, y: firstBody[SECOND_NODE].y + 16 });
    expect(store.doc()!.places[FIRST]).toEqual(firstBody[FIRST]);
    expect(store.asked.map((a) => a.ifMatch ?? a.method)).toEqual(["GET", "PUT", '"1"', "GET"]);
  });

  test("a drag following a key move lands after it even within the key's saving delay", async ({ page, context }) => {
    await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
    const { store } = await mapOf(page, context, (url) => orchard(atOf(url), kOf(url)), { search: `?view=map&${HELD}` });
    await box(page, FIRST).focus();
    await page.keyboard.press("Shift+ArrowDown");
    await drag(page, `[data-node="${FIRST}"]`, 60, 0);
    await page.clock.runFor(1100);
    await expect.poll(() => store.puts().length).toBe(2);
    const [key, drop] = store.puts().map((p) => JSON.parse(p.body!).places[FIRST]);
    expect(drop.x).toBeGreaterThan(key.x);
    expect(drop.y).toBe(key.y);
    expect(store.doc()!.places[FIRST]).toEqual(drop);
  });

  test("a retry refused while the map is closed is reported when the reader comes back", async ({ page, context }) => {
    const { store } = await mapOf(page, context, (url) => orchard(atOf(url), kOf(url)));
    const release = store.hold("GET");
    await page.route("**/v1/map-places", async (route) => {
      if (route.request().method() === "PUT") store.change("/v1/map-places", (d) => { d.places.theirs = { x: 8, y: 9 }; });
      await route.fallback();
    });
    await drag(page, `[data-node="${FIRST}"]`, 70, 0);
    await expect.poll(() => store.asked.map((a) => a.method)).toEqual(["GET", "PUT", "GET"]);
    await page.getByRole("link", { name: "Services", exact: true }).click();
    await expect(stage(page)).toHaveCount(0);
    release();
    await expect.poll(() => store.puts().length).toBe(2);
    await page.getByRole("link", { name: "Map", exact: true }).click();
    await drawn(page);
    await expect(page.getByTestId("map-kept")).toHaveText("Another change to the map's places came first: move it again.");
    expect(store.doc()!.places).toEqual({ theirs: { x: 8, y: 9 } });
  });

  test("a refresh that comes while a node is dragged neither moves it back nor drops the drag", async ({ page, context }) => {
    await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
    const { store, world: w } = await mapOf(page, context, (url) => orchard(atOf(url), kOf(url)), { search: "?view=map&range=1h", newest: moving() });
    const graphs = () => w.asked.filter((u) => u.pathname === "/v1/graph").length;
    const asked = graphs();
    const before = await where(page, FIRST);
    let mid = before;
    await drag(page, `[data-node="${FIRST}"]`, 200, 100, async () => {
      // Mid-drag: the page refreshes, and its new answer is laid out.
      await page.clock.fastForward(30_000);
      await expect.poll(graphs).toBeGreaterThan(asked);
      await page.clock.runFor(300);
      // Still under the pointer, halfway: not moved back.
      mid = await where(page, FIRST);
      expect(mid.x - before.x).toBeGreaterThan(70);
    });
    await expect.poll(() => store.puts().length).toBe(1);
    // The drag went on from there: the rest of the pointer's way, 100 px across and 50 down, and kept.
    const after = await where(page, FIRST);
    expect(Math.abs(after.x - mid.x - 100)).toBeLessThan(3);
    expect(Math.abs(after.y - mid.y - 50)).toBeLessThan(3);
    expect(store.doc()!.places[FIRST]).toBeDefined();
  });

  test("Shift and an arrow move a node 16 px, written once no key is pressed for a second", async ({ page, context }) => {
    await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
    const { store } = await mapOf(page, context, (url) => orchard(atOf(url), kOf(url)), { search: `?view=map&${HELD}` });
    const before = await where(page, FIRST);
    await box(page, FIRST).focus();
    await page.keyboard.press("Shift+ArrowRight");
    await page.keyboard.press("Shift+ArrowRight");
    await page.keyboard.press("Shift+ArrowDown");
    const zoom = await zoomOf(page);
    const now = await where(page, FIRST);
    expect(Math.round((now.x - before.x) / zoom)).toBe(32);
    expect(Math.round((now.y - before.y) / zoom)).toBe(16);
    await page.clock.runFor(900);
    expect(store.puts()).toHaveLength(0);
    await page.clock.runFor(200);
    await expect.poll(() => store.puts().length).toBe(1);
    await page.clock.runFor(3000);
    expect(store.puts()).toHaveLength(1);
    await expect(box(page, FIRST)).toBeFocused();
  });

  test("an idle group starts folded, search unfolds it, f folds and unfolds, and its fold is kept", async ({ page, context }) => {
    const { store } = await mapOf(page, context, (url) => orchard(atOf(url), kOf(url)));
    const quiet = `${CLUSTER}|ns:quiet`;
    const folded = page.locator(`[data-folded-group="${quiet}"]`);
    await expect(folded).toBeVisible();
    await expect(folded).toHaveAttribute("aria-label", /^namespace quiet 3 workloads, idle: folded, in cluster lab, none with a connection in the last 5 minutes/);
    await expect(page.locator(`.map-box.workload[data-in="${quiet}"]`)).toHaveCount(0);
    // A busy group is not folded.
    await expect(page.locator(`.map-box.workload[data-in="${CLUSTER}|ns:team-00"]`)).toHaveCount(10);
    // Search unfolds the group holding its match, for as long as it is searched.
    await page.getByLabel("Find on the map").fill("quiet-1");
    await expect(page.locator(`.map-box.workload.match[data-in="${quiet}"]`)).toHaveCount(1);
    await page.getByLabel("Find on the map").fill("");
    await expect(folded).toBeVisible();
    expect(store.puts()).toHaveLength(0);
    // Enter unfolds it, and that is written.
    await folded.focus();
    await page.keyboard.press("Enter");
    await expect(page.locator(`.map-box.workload[data-in="${quiet}"]`)).toHaveCount(3);
    await expect.poll(() => store.puts().length).toBe(1);
    expect(store.doc()!.folded).not.toContain(quiet);
    // The busy namespace folds by f on one of its workloads, its edges drawn to the folded node.
    await box(page, FIRST).focus();
    await page.keyboard.press("f");
    const team = page.locator(`[data-folded-group="${CLUSTER}|ns:team-00"]`);
    await expect(team).toBeVisible();
    await expect(team).toBeFocused();
    await expect(page.locator(`.map-edge[data-to="${CLUSTER}|ns:team-00"], .map-edge[data-from="${CLUSTER}|ns:team-00"]`).first()).toBeAttached();
    await expect.poll(() => store.puts().length).toBe(2);
    expect(store.doc()!.folded).toContain(`${CLUSTER}|ns:team-00`);
    // After a reload: as left.
    await reload(page);
    await expect(team).toBeVisible();
    await expect(page.locator(`.map-box.workload[data-in="${quiet}"]`)).toHaveCount(3);
  });

  test("Arrange lays the map out again and clears the kept places, as one write", async ({ page, context }) => {
    await page.clock.install();
    const { store } = await mapOf(page, context, (url) => orchard(atOf(url), kOf(url)));
    await drag(page, `[data-node="${FIRST}"]`, 200, 0);
    await expect.poll(() => store.puts().length).toBe(1);
    await page.getByRole("button", { name: "Arrange" }).click();
    await expect.poll(() => store.puts().length).toBe(2);
    expect(JSON.parse(store.puts()[1].body!)).toEqual({ schema: "infrensic.map-places/1", places: {}, folded: [] });
    await expect(stage(page)).toHaveAttribute("data-ran", "true");
    await page.clock.runFor(500);
    expect(store.puts()).toHaveLength(2);
    // Idle groups fold again, as at first.
    await expect(page.locator(`[data-folded-group="${CLUSTER}|ns:quiet"]`)).toBeVisible();
  });

  test("a server without the routes: the map works with nothing kept, writes nothing, and says so in one line", async ({ page, context }) => {
    await page.clock.install();
    const store = placesStore({ unbuilt: true });
    await mapOf(page, context, (url) => orchard(atOf(url), kOf(url)), { store });
    await expect(page.getByTestId("map-kept")).toHaveText("Places are not kept yet: this server does not keep the map's places, so a move lasts until the page is left.");
    const before = await where(page, FIRST);
    await drag(page, `[data-node="${FIRST}"]`, 150, 0);
    const after = await where(page, FIRST);
    expect(after.x - before.x).toBeGreaterThan(100);
    await page.clock.runFor(300);
    expect(store.puts()).toHaveLength(0);
  });

  test("a read token's write is refused in its words, and the map goes on with the move drawn", async ({ page, context }) => {
    await page.clock.install();
    const store = placesStore({ forbid: true });
    await mapOf(page, context, (url) => orchard(atOf(url), kOf(url)), { store });
    const before = await where(page, FIRST);
    await drag(page, `[data-node="${FIRST}"]`, 150, 0);
    await expect(page.getByTestId("map-kept")).toHaveText("The map's places are not kept: this token, reader, may read; writing the map's places needs the scope dashboards");
    expect((await where(page, FIRST)).x - before.x).toBeGreaterThan(100);
    await drag(page, `[data-node="${SECOND_NODE}"]`, 0, 60);
    await page.clock.runFor(300);
    expect(store.puts()).toHaveLength(1);
  });
});

test("with reduced motion, folding and arriving jump; without it, a new workload fades in", async ({ page, context }) => {
  await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
  let newcomer: Key | null = null;
  const graphs = (url: URL) => {
    const g = orchard(atOf(url), kOf(url));
    if (newcomer) {
      g.graph.workloads.push(...workloadsOf([newcomer]));
      g.graph.edges.push(edge({ Workload: newcomer }, { Workload: g.graph.workloads[0].key }, 4));
    }
    return g;
  };
  await mapOf(page, context, graphs, { search: "?view=map&range=1h", newest: moving() });
  newcomer = { authority: CLUSTER, kind: "K8s", namespace: "team-01", name: "newcomer" };
  await page.clock.fastForward(30_000);
  await expect(box(page, nodeId(newcomer))).toHaveClass(/arriving/);
  // Reduced motion, asked while the page is open.
  await page.emulateMedia({ reducedMotion: "reduce" });
  const flow = page.locator(".map-flow");
  await box(page, FIRST).focus();
  await page.keyboard.press("f");
  await expect(page.locator(`[data-folded-group="${CLUSTER}|ns:team-00"]`)).toBeVisible();
  await expect(flow).not.toHaveClass(/settling/);
  newcomer = { authority: CLUSTER, kind: "K8s", namespace: "team-01", name: "late-one" };
  await page.clock.fastForward(30_000);
  await expect(box(page, nodeId(newcomer))).toBeAttached();
  await expect(box(page, nodeId(newcomer))).not.toHaveClass(/arriving/);
});

// ---- A small map, held, whose V moves. ----

test.describe("a small map held at a V that moves", () => {
  // Alpha's units, one of them idle; beta, a host whose only group is idle, so it starts folded.
  // From V2 on, alpha has six units more, so that the same page is laid out larger.
  const unit = (producer: string, name: string): Key => ({ authority: `host:${producer}`, kind: "Unit", namespace: "-", name });
  const V1 = END - 30n * MINUTE;
  const V2 = END - 2n * MINUTE;
  const shaped = (url: URL) => {
    const at = atOf(url);
    const alpha = ["web.service", "front.service", "cache.service", ...(at >= V2 - 10n * MINUTE ? ["one.service", "two.service", "three.service", "four.service", "five.service", "six.service"] : [])].map((n) => unit(ALPHA, n));
    const edges = [edge({ Workload: alpha[1] }, { Workload: alpha[0] }, 3), ...alpha.slice(3).map((k) => edge({ Workload: k }, { Workload: alpha[0] }, 2))];
    return { at, k: kOf(url), records: 10, took_ms: 1, graph: { workloads: workloadsOf([...alpha, unit(BETA, "db.service")]), edges, producers: views } };
  };
  test.use({ timezoneId: "UTC" });
  const isoOf = (ns: bigint) => new Date(Number(ns / 1_000_000n)).toISOString().slice(0, 19);
  /** Every node drawn lies inside the stage, and the minimap is not needed. */
  async function allInView(page: Page) {
    await expect(page.locator(".react-flow__minimap")).toHaveCount(0);
    const s = (await stage(page).boundingBox())!;
    for (const b of await page.locator(".map-box").all()) {
      const r = (await b.boundingBox())!;
      expect(r.x, await b.getAttribute("data-label") ?? "").toBeGreaterThanOrEqual(s.x - 1);
      expect(r.y).toBeGreaterThanOrEqual(s.y - 1);
      expect(r.x + r.width).toBeLessThanOrEqual(s.x + s.width + 1);
      expect(r.y + r.height).toBeLessThanOrEqual(s.y + s.height + 1);
    }
  }

  test("a map that fits its stage is fitted again when another V lays it out larger: it never needs the minimap", async ({ page, context }) => {
    await mapOf(page, context, shaped, { search: `?view=map&from=${END - HOUR}&to=${END}&v=${V1}&k=4000` });
    await allInView(page);
    await page.getByLabel("Exact time").first().fill(isoOf(V2));
    await expect(page.locator('.map-box[data-label="six.service"]')).toBeVisible();
    await expect(stage(page)).not.toHaveAttribute("aria-busy", "true");
    await expect(page.locator(".map-box.workload")).toHaveCount(9);
    await allInView(page);
  });

  test("a match of Find is drawn in view without another key, its folded group unfolded, and Enter goes to it at once", async ({ page, context }) => {
    await mapOf(page, context, shaped, { search: `?view=map&from=${END - HOUR}&to=${END}&v=${V2}&k=4000` });
    await expect(page.locator(`[data-folded-group="host:${BETA}|systemd"]`)).toBeVisible();
    // Typed and Enter at once, before the unfolded group is laid out.
    await page.getByLabel("Find on the map").fill("db.service");
    await page.getByLabel("Find on the map").press("Enter");
    const db = page.locator('.map-box[data-label="db.service"]');
    await expect(db).toBeVisible();
    await expect(db).toBeFocused();
    await allInView(page);
    // And it can be clicked: it stays where it is.
    await db.click();
    await expect(page.getByRole("complementary", { name: "db.service" })).toBeVisible();
  });

  test("once settled, nothing is drawn again while nothing changes, and arriving ends", async ({ page, context }) => {
    await page.clock.install({ time: new Date("2027-01-15T09:00:00Z") });
    await mapOf(page, context, shaped, { search: `?view=map&from=${END - HOUR}&to=${END}&v=${V1}&k=4000` });
    await page.getByLabel("Exact time").first().fill(isoOf(V2));
    await expect(page.locator('.map-box[data-label="six.service"]')).toBeVisible();
    await page.clock.runFor(2000);
    await expect(page.locator(".map-box.arriving")).toHaveCount(0);
    await page.evaluate(() => {
      const w = window as unknown as { __changes: number };
      w.__changes = 0;
      new MutationObserver((ms) => (w.__changes += ms.filter((m) => m.type === "childList").length)).observe(document.querySelector(".map-stage")!, { subtree: true, childList: true });
    });
    await page.clock.runFor(1000);
    expect(await page.evaluate(() => (window as unknown as { __changes: number }).__changes)).toBe(0);
  });
});

// ---- Scopes. ----

test.describe("under a project", () => {
  const PARTS: Key[] = [
    { authority: CLUSTER, kind: "K8s", namespace: "orchard", name: "frontend" },
    { authority: CLUSTER, kind: "K8s", namespace: "orchard", name: "backend" },
    { authority: CLUSTER, kind: "K8s", namespace: "orchard", name: "worker" },
  ];
  const OUT: Key[] = [
    { authority: CLUSTER, kind: "K8s", namespace: "data", name: "postgres" },
    { authority: `host:${ALPHA}`, kind: "Unit", namespace: "-", name: "redis.service" },
  ];
  const STRAY: Key = { authority: CLUSTER, kind: "K8s", namespace: "data", name: "pgbouncer" };
  const destination = { ...OUT[0], authority: `host:${ALPHA}` };
  const ofOrchard = (url: URL) => ({
    at: atOf(url),
    k: kOf(url),
    records: 10,
    took_ms: 1,
    graph: {
      workloads: workloadsOf(PARTS),
      edges: [edge({ Workload: PARTS[0] }, { Workload: PARTS[1] }, 12), edge({ Workload: PARTS[1] }, { Workload: OUT[0] }, 8), edge({ Workload: PARTS[2] }, { Workload: OUT[1] }, 3), edge({ Workload: STRAY }, { Workload: OUT[0] }, 5)],
      producers: views,
    },
    outside: OUT.map((workload) => ({ workload, present: workload.name !== "redis.service", in_everything: [workload.kind === "K8s" ? destination : workload] })),
  });

  test("P's map holds P's parts and their outside ends only, its places are P's, and a part's panel is asked with P", async ({ page, context }) => {
    const { store, world: w } = await mapOf(page, context, ofOrchard, { search: `?view=map&project=orchard&pv=1&${HELD}` });
    await expect(page.locator(".map-box.workload:not(.outside)")).toHaveCount(3);
    await expect(page.locator(".map-box.workload.outside")).toHaveCount(2);
    await expect(page.locator(".map-box.workload.outside").first()).toHaveAttribute("aria-label", /outside the workloads shown/);
    // An edge with no end among the parts is not drawn, nor its end.
    await expect(page.locator(`[data-node="${nodeId(STRAY)}"]`)).toHaveCount(0);
    await expect(page.locator(".map-edge")).toHaveCount(3);
    await expect(page.locator(".map-scope")).toHaveText("orchard: 3 parts drawn, with 2 workloads outside orchard they connect to; 1 of them has no member at V");
    // Its places are the project's.
    await drag(page, `[data-node="${nodeId(PARTS[1])}"]`, 100, 40);
    await expect.poll(() => store.puts().length).toBe(1);
    expect(store.puts()[0].path).toBe("/v1/projects/orchard/map-places");
    expect(store.asked[0]).toMatchObject({ method: "GET", path: "/v1/projects/orchard/map-places" });
    // A part's panel asks /v1/workload with the project and its version.
    await box(page, nodeId(PARTS[0])).click();
    await expect(page.getByRole("complementary", { name: "orchard/frontend" })).toBeVisible();
    await expect.poll(() => w.asked.filter((u) => u.pathname === "/v1/workload").length).toBeGreaterThan(0);
    const asked = w.asked.filter((u) => u.pathname === "/v1/workload").at(-1)!;
    expect(asked.searchParams.get("project")).toBe("orchard");
    expect(asked.searchParams.get("project_version")).toBe("1");
  });

  test("a workload the server refuses under P is said in its words, with a way to Everything", async ({ page, context }) => {
    const store = placesStore();
    const { world: w, api } = world(undefined, async (url, request) => {
      const kept = await store.answer(url, request);
      if (kept !== undefined) return kept;
      if (url.pathname === "/v1/graph") {
        const map = ofOrchard(url);
        if (!url.searchParams.has("project")) return { ...map, graph: { workloads: workloadsOf([destination]), edges: [], producers: views }, outside: [] };
        return scoped(url, map);
      }
      if (url.pathname === "/v1/workload" && url.searchParams.get("project")) return new Status(404, `data/postgres is not a part of project orchard at version 1: open it in Everything`);
      if (url.pathname === "/v1/workload" && url.searchParams.get("authority") === destination.authority) return { at: atOf(url), k: kOf(url), workload: workloadsOf([destination])[0], edges: [], coverage: views };
      return undefined;
    });
    await serve(context, api);
    await open(page, `?view=map&project=orchard&pv=1&${HELD}`);
    await drawn(page);
    await box(page, nodeId(OUT[0])).click();
    const panel = page.getByRole("complementary", { name: "data/postgres" });
    await expect(panel.locator(".problem")).toHaveText("data/postgres is not a part of project orchard at version 1: open it in Everything");
    await panel.getByRole("link", { name: "Open data/postgres in Everything" }).click();
    await expect.poll(() => new URL(page.url()).searchParams.get("project")).toBeNull();
    await expect(page.getByRole("complementary", { name: "data/postgres" })).toBeVisible();
    await expect.poll(() => w.asked.filter((u) => u.pathname === "/v1/workload" && !u.searchParams.get("project")).length).toBeGreaterThan(0);
    await expect(panel.getByRole("heading", { name: "Runs as" })).toBeVisible();
    const lookup = w.asked.find((u) => u.pathname === "/v1/workload" && !u.searchParams.has("project"))!;
    expect(lookup.searchParams.get("authority")).toBe(destination.authority);
  });

  test("under Everything else the places written are Everything's, and the workload asked again as the list keyed it, with unclaimed=yes", async ({ page, context }) => {
    const { store, world: w } = await mapOf(page, context, ofOrchard, { search: `?view=map&unclaimed=yes&${HELD}` });
    await drag(page, `[data-node="${nodeId(PARTS[1])}"]`, 100, 40);
    await expect.poll(() => store.puts().length).toBe(1);
    expect(store.puts()[0].path).toBe("/v1/map-places");
    await box(page, nodeId(PARTS[0])).click();
    await expect.poll(() => w.asked.filter((u) => u.pathname === "/v1/workload").length).toBeGreaterThan(0);
    const asked = w.asked.filter((u) => u.pathname === "/v1/workload").at(-1)!;
    expect(asked.searchParams.get("unclaimed")).toBe("yes");
    expect(asked.searchParams.has("project")).toBe(false);
  });
});

test("a drag under Everything else is kept for Everything else alone: Everything is drawn as before, none on another, and Everything else as left", async ({ page, context }) => {
  // One namespace of eight: four workloads a project claims, four no project does; each talks to alpha's unit.
  const shop = Array.from({ length: 8 }, (_, i): Key => ({ authority: CLUSTER, kind: "K8s", namespace: "shop", name: `${i < 4 ? "claimed" : "loose"}-${i}` }));
  const unit: Key = { authority: `host:${ALPHA}`, kind: "Unit", namespace: "-", name: "agent-0.service" };
  const graphs = (url: URL) => {
    const ours = url.searchParams.get("unclaimed") === "yes" ? shop.slice(4) : shop;
    return { at: atOf(url), k: kOf(url), records: 10, took_ms: 1, graph: { workloads: workloadsOf([...ours, unit]), edges: ours.map((k, i) => edge({ Workload: k }, { Workload: unit }, 1 + i)), producers: views } };
  };
  const ref = nodeId(unit);
  const { store } = await mapOf(page, context, graphs, { search: `?view=map&${HELD}` });
  const before = new Map<string, { x: number; y: number }>();
  for (const k of shop) before.set(nodeId(k), await apart(page, nodeId(k), ref));
  // Under Everything else: a drag.
  await open(page, `?view=map&unclaimed=yes&${HELD}`);
  await drawn(page);
  const moved = nodeId(shop[5]);
  await drag(page, `[data-node="${moved}"]`, 50, 70);
  await expect.poll(() => store.puts().length).toBe(1);
  const left = await apart(page, moved, ref);
  // Everything: every card where it was, and none on another.
  await open(page, `?view=map&${HELD}`);
  await drawn(page);
  expect(await overlapping(page)).toEqual([]);
  for (const k of shop) {
    const now = await apart(page, nodeId(k), ref);
    expect(Math.abs(now.x - before.get(nodeId(k))!.x), k.name).toBeLessThan(2);
    expect(Math.abs(now.y - before.get(nodeId(k))!.y), k.name).toBeLessThan(2);
  }
  // Everything else: as left.
  await open(page, `?view=map&unclaimed=yes&${HELD}`);
  await drawn(page);
  expect(await stage(page).getAttribute("data-ran")).toBe("false");
  const again = await apart(page, moved, ref);
  expect(Math.abs(again.x - left.x)).toBeLessThan(2);
  expect(Math.abs(again.y - left.y)).toBeLessThan(2);
  // Arrange under Everything else clears its places alone.
  await page.getByRole("button", { name: "Arrange" }).click();
  await expect.poll(() => store.puts().length).toBe(2);
  await open(page, `?view=map&${HELD}`);
  await drawn(page);
  for (const k of shop) {
    const now = await apart(page, nodeId(k), ref);
    expect(Math.abs(now.x - before.get(nodeId(k))!.x), k.name).toBeLessThan(2);
  }
});

test.describe("Find on a map wider than the stage", () => {
  test.beforeEach(async ({ page, context }) => {
    const store = placesStore();
    store.change("/v1/map-places", (d) => {
      d.places[`host:${ALPHA}`] = { x: 0, y: 0 };
      d.places[CLUSTER] = { x: 4000, y: 0 };
      d.places["cluster:edge"] = { x: 8000, y: 0 };
    });
    await mapOf(page, context, (url) => sized(32, 40, atOf(url), kOf(url)), { store });
  });

  test("Find pans to an offscreen expanded group by title and Enter focuses its fold button", async ({ page }) => {
    const find = page.getByLabel("Find on the map");
    for (const [title, id] of [["namespace team-02", "cluster:edge|ns:team-02"], ["cluster lab", CLUSTER]]) {
      const button = box(page, id);
      await expect(button).not.toBeInViewport();
      await find.fill(title);
      await expect(page.getByTestId("map-found")).toHaveText("1 match");
      await expect(button).toBeInViewport();
      await find.press("Enter");
      await expect(button).toBeFocused();
      await expect(button).toHaveAttribute("aria-expanded", "true");
    }
  });

  test("Find steps through matches in both directions and wraps, including across expanded groups", async ({ page }) => {
    const find = page.getByLabel("Find on the map");
    await find.fill("namespace team-");
    const next = page.getByRole("button", { name: "Next match" });
    const previous = page.getByRole("button", { name: "Previous match" });
    await expect(next).toBeVisible();
    await find.press("Enter");
    await expect(box(page, `${CLUSTER}|ns:team-00`)).toBeFocused();
    await next.click();
    await expect(box(page, `${CLUSTER}|ns:team-01`)).toBeFocused();
    await next.click();
    await expect(box(page, "cluster:edge|ns:team-02")).toBeFocused();
    await next.click();
    await expect(box(page, `${CLUSTER}|ns:team-00`)).toBeFocused();
    await previous.click();
    await expect(box(page, "cluster:edge|ns:team-02")).toBeFocused();
    await find.press("Shift+Enter");
    await expect(box(page, `${CLUSTER}|ns:team-01`)).toBeFocused();
    await find.fill("svc-00-1");
    await find.press("Enter");
    await expect(box(page, SECOND_NODE)).toBeFocused();
  });
});

test("at 200 workloads every node is reached from the keyboard: Tab what is in view, the walk and Find the rest, shared sockets, folds and folded groups too, and the map's label says how", async ({ page, context }) => {
  const units = [0, 1, 2].map((i): Key => ({ authority: `host:${ALPHA}`, kind: "Unit", namespace: "-", name: `agent-${i}.service` }));
  await mapOf(page, context, (url) => {
    const g = sized(200, 400, atOf(url), kOf(url));
    g.graph.edges.push(edge({ Workload: units[0] }, { Holders: [units[1], units[2]] }, 5), edge({ Workload: units[0] }, { Address: { ip: "203.0.113.7", port: 443 } }, 2));
    return g;
  });
  await expect(stage(page)).toHaveAttribute("aria-label", /the search above the map reaches any node by its name, address or group/);
  const find = page.getByLabel("Find on the map");
  const reach = async (text: string, selector: string) => {
    await find.fill(text);
    await find.press("Enter");
    await expect(page.locator(selector)).toBeFocused();
  };
  // A shared socket, an outside fold, a folded group by its title, and a workload far off the stage.
  await reach("agent-1.service, agent-2.service", ".map-box.party");
  await reach("203.0.113.7", '.map-box.fold[data-fold="outside"]');
  await reach("namespace quiet", `[data-folded-group="${CLUSTER}|ns:quiet"]`);
  await reach("svc-17-9", '.map-box[data-label="team-17/svc-17-9"]');
  // The walk reaches the shared socket from a neighbour.
  await find.fill("");
  await reach("agent-0.service", '.map-box[data-label="agent-0.service"]');
  const near = (await page.locator('.map-box[data-label="agent-0.service"]').getAttribute("data-neighbours"))!.split("\n");
  const i = near.indexOf("agent-1.service, agent-2.service");
  expect(i).toBeGreaterThanOrEqual(0);
  for (let n = 0; n <= i; n++) await page.keyboard.press("ArrowRight");
  await expect(page.locator(".map-box.party")).toBeFocused();
});

// ---- The box. ----

for (const [width, height] of [
  [1440, 900],
  [390, 844],
] as const) {
  test(`a small map at ${width}×${height}: the cards of a group are one width, in aligned rows, a long name cut and whole in its title, the whole centred`, async ({ page, context }) => {
    await page.setViewportSize({ width, height });
    // The recorded hour's orchard: four workloads of one namespace, one pair connected.
    const lab = "cluster:lab";
    const names = ["importer", "frontend-vite", "otel-collector", "backend", "a-workload-whose-name-is-far-longer-than-any-card-is-wide"];
    for (const count of [4, 5]) {
      const keys = names.slice(0, count).map((name): Key => ({ authority: lab, kind: "K8s", namespace: "orchard", name }));
      await mapOf(page, context, (url) => ({ at: atOf(url), k: kOf(url), records: 10, took_ms: 1, graph: { workloads: workloadsOf(keys), edges: [edge({ Workload: keys[2] }, { Workload: keys[3] }, 6), edge({ Workload: keys[3] }, { Workload: keys[2] }, 2)], producers: views } }));
      const cards = await page.locator(".map-box.workload").evaluateAll((els) => els.map((e) => ({ r: e.getBoundingClientRect(), title: e.getAttribute("title")!, cut: e.querySelector(".map-box-name")!.scrollWidth > e.querySelector(".map-box-name")!.clientWidth })));
      expect(cards).toHaveLength(count);
      expect(new Set(cards.map((c) => Math.round(c.r.width))).size, "one width").toBe(1);
      // Rows: each card's top is a row's, each left a column's.
      const rows = new Set(cards.map((c) => Math.round(c.r.top)));
      const columns = new Set(cards.map((c) => Math.round(c.r.left)));
      expect(rows.size, "rows of a grid").toBe(Math.ceil(count / columns.size));
      if (count === 5) {
        const long = cards.find((c) => c.title.startsWith("orchard/a-workload"))!;
        expect(long.cut).toBe(true);
        expect(long.title).toBe(`orchard/${names[4]}, Kubernetes workload`);
      }
      // Whole and centred on the stage while it fits there at the smallest zoom; else from its top left, and it pans.
      const s = (await stage(page).boundingBox())!;
      const top = (await page.locator(".map-group.top").boundingBox())!;
      const centred = Math.abs(top.x + top.width / 2 - (s.x + s.width / 2)) <= 4 && Math.abs(top.y + top.height / 2 - (s.y + s.height / 2)) <= 4;
      const topLeft = Math.abs(top.x - (s.x + 24)) <= 4 && Math.abs(top.y - (s.y + 24)) <= 4;
      expect(centred || topLeft, "centred, or from the top left").toBe(true);
      // Four cards fit at every size; five with a long name are wider than a phone's stage at 12 px.
      if (count === 4) expect(centred, "four cards centred").toBe(true);
      await page.screenshot({ path: test.info().outputPath(`map-small-${count}-${width}.png`), fullPage: width < 760 });
    }
  });
}

for (const [width, height] of [
  [1280, 800],
  [390, 844],
] as const) {
  test(`the map fills its box at ${width}×${height}, and what it draws fills the stage`, async ({ page, context }) => {
    await page.setViewportSize({ width, height });
    for (const [name, n, e] of [
      ["4", 4, 4],
      ["12", 12, 16],
      ["60", 60, 200],
      ["200", 200, 400],
    ] as const) {
      await mapOf(page, context, (url) => sized(n, e, atOf(url), kOf(url)));
      const body = (await page.locator(".map-body").boundingBox())!;
      const s = (await stage(page).boundingBox())!;
      const margin = await stage(page).evaluate((el) => {
        const c = getComputedStyle(el);
        return { left: Number.parseFloat(c.marginLeft), right: Number.parseFloat(c.marginRight), bottom: Number.parseFloat(c.marginBottom) };
      });
      // The stage takes the map's box, less its margins, to the box's foot.
      expect(Math.abs(s.x - (body.x + margin.left))).toBeLessThanOrEqual(4);
      expect(Math.abs(s.x + s.width - (body.x + body.width - margin.right))).toBeLessThanOrEqual(4);
      expect(Math.abs(s.y + s.height - (body.y + body.height - margin.bottom))).toBeLessThanOrEqual(4);
      if (width > 760) {
        const main = (await page.locator("main.view").boundingBox())!;
        expect(Math.abs(body.y + body.height - (main.y + main.height))).toBeLessThanOrEqual(4);
      }
      // What is drawn spans the stage, less the fit's 24 px, across or down: or is larger and pans.
      const drawnBox = await page.locator(".react-flow__node").evaluateAll((els) => {
        const r = els.map((e) => e.getBoundingClientRect());
        return { x0: Math.min(...r.map((b) => b.left)), y0: Math.min(...r.map((b) => b.top)), x1: Math.max(...r.map((b) => b.right)), y1: Math.max(...r.map((b) => b.bottom)) };
      });
      const across = drawnBox.x1 - drawnBox.x0 >= s.width - 48 - 4;
      const down = drawnBox.y1 - drawnBox.y0 >= s.height - 48 - 4;
      expect(across || down, `the ${name}-workload map spans the stage`).toBe(true);
      // Whole and centred when it fits; else from its top left, nothing empty above or left of it.
      const fits = drawnBox.x0 >= s.x + 20 && drawnBox.x1 <= s.x + s.width - 20 && drawnBox.y0 >= s.y + 20 && drawnBox.y1 <= s.y + s.height - 20;
      if (fits) {
        expect(Math.abs((drawnBox.x0 + drawnBox.x1) / 2 - (s.x + s.width / 2)), `the ${name}-workload map is centred across`).toBeLessThanOrEqual(4);
        expect(Math.abs((drawnBox.y0 + drawnBox.y1) / 2 - (s.y + s.height / 2)), `the ${name}-workload map is centred down`).toBeLessThanOrEqual(4);
      } else {
        expect(Math.abs(drawnBox.x0 - (s.x + 24)), `the ${name}-workload map starts at the stage's left`).toBeLessThanOrEqual(4);
        expect(Math.abs(drawnBox.y0 - (s.y + 24)), `the ${name}-workload map starts at the stage's top`).toBeLessThanOrEqual(4);
      }
      await page.screenshot({ path: test.info().outputPath(`map-${name}-${width}.png`), fullPage: width < 760 });
    }
  });
}
