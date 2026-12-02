// The page with answers the test gives: the built page and the test harnesses are served to an
// address that is no server, http://infrensic.test, and every /v1 question is answered here.
// Nothing listens on a port, and the lab server is never asked.
//
// Every file is served with the server's own content security policy, read from page.rs, and a
// listener set before any of the page's scripts records each violation: violations(page).

import type { BrowserContext, Page, Request, Route } from "@playwright/test";
import { copyFileSync, existsSync, mkdirSync, readFileSync } from "node:fs";
import { extname, resolve } from "node:path";

export const ORIGIN = "http://infrensic.test";
const UI = resolve(import.meta.dirname, "..");
const OUT = resolve(UI, "../target/ui-test");

/** A `const NAME: &str = "...";` of crates/infr-server/src/page.rs, read from that file. */
function pageConst(name: string): string {
  const source = readFileSync(resolve(UI, "../crates/infr-server/src/page.rs"), "utf8");
  const found = new RegExp(`^const ${name}: &str = "([^"\\\\]+)";$`, "m").exec(source);
  if (!found) throw new Error(`crates/infr-server/src/page.rs has no \`const ${name}: &str = "...";\` line this reader knows`);
  return found[1];
}

/** The policy infr-server sends with the page: `const POLICY` of crates/infr-server/src/page.rs, read from that file. */
export const POLICY: string = pageConst("POLICY");

/** The policy infr-server sends with the html panel's shell, and with nothing else: `const FRAME_POLICY` of page.rs. */
export const FRAME_POLICY: string = pageConst("FRAME_POLICY");

/** The html panel's shell, served at /frame/html as infr-server serves it: crates/infr-server/src/frame.html, byte for byte. */
export const SHELL_PATH = "/frame/html";
const SHELL = readFileSync(resolve(UI, "../crates/infr-server/src/frame.html"));
/** The headers infr-server keeps on the shell, as on every answer of its page. */
const KEPT = { "Referrer-Policy": "no-referrer", "X-Content-Type-Options": "nosniff", "Cache-Control": "no-store" };

/** The harness pages, by the address each is served at. */
const HARNESS: Record<string, string> = {
  "/harness": "tests/harness/index.html",
  "/harness/libraries": "tests/harness/libraries.html",
  "/harness/policy-control": "tests/harness/policy-control.html",
  "/harness/look": "tests/harness/look.html",
  "/harness/board": "tests/harness/board.html",
};

let built: Promise<void> | null = null;

/** The page and the harness, built once a run from the sources under test. */
export function buildOnce(): Promise<void> {
  built ??= (async () => {
    const { build } = await import("vite");
    const react = (await import("@vitejs/plugin-react")).default;
    const { buildNamePlugin } = await import("../scripts/build-name.mjs");
    mkdirSync(resolve(UI, "public"), { recursive: true });
    copyFileSync(resolve(UI, "node_modules/elkjs/lib/elk-worker.min.js"), resolve(UI, "public/elk-worker.min.js"));
    await build({
      configFile: false,
      root: UI,
      logLevel: "warn",
      plugins: [react(), buildNamePlugin()],
      build: { outDir: OUT, emptyOutDir: true, assetsInlineLimit: 0, rollupOptions: { input: { page: resolve(UI, "index.html"), ...Object.fromEntries(Object.entries(HARNESS).map(([at, file]) => [at.slice(1).replaceAll("/", "-"), resolve(UI, file)])) } } },
    });
  })();
  return built;
}

const TYPES: Record<string, string> = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".woff2": "font/woff2", ".woff": "font/woff", ".svg": "image/svg+xml", ".json": "application/json" };

/** JSON with whole numbers past 2^53 written exactly: BigInt values become bare digits. */
export function json(value: unknown): string {
  return JSON.stringify(value, (_, v) => (typeof v === "bigint" ? `__big__${v}` : v)).replace(/"__big__(-?\d+)"/g, "$1");
}

export type Answerer = (url: URL, request: Request) => unknown | Promise<unknown>;

/** Serves the built files to ORIGIN under the server's policy, and /v1 questions from `api`. A test's own page.route still comes first. */
export async function serve(context: BrowserContext, api: Answerer) {
  await buildOnce();
  // Before any script of the page: every violation of the policy, as its directive and what was blocked.
  await context.addInitScript(() => {
    const heard: string[] = [];
    (window as unknown as { __violations: string[] }).__violations = heard;
    document.addEventListener("securitypolicyviolation", (e) => heard.push(`${e.effectiveDirective} ${e.blockedURI}`));
  });
  await context.route(`${ORIGIN}/**`, async (route: Route) => {
    const url = new URL(route.request().url());
    if (url.pathname.startsWith("/v1/")) {
      // The API's answers carry the page's policy, as infr-server's do: its frame-ancestors 'none' keeps each out of any frame.
      const policy = { "Content-Security-Policy": POLICY };
      let body: unknown;
      try {
        body = await api(url, route.request());
      } catch (e) {
        await route.fulfill({ status: 500, contentType: "application/json", headers: policy, body: json({ error: String(e) }) }).catch(() => {});
        return;
      }
      if (body instanceof Reply) await route.fulfill({ status: body.status, contentType: "application/json", headers: { ...body.headers, ...policy }, body: body.text }).catch(() => {});
      else if (body instanceof Gone) await route.abort("connectionfailed").catch(() => {});
      else if (body instanceof Status) await route.fulfill({ status: body.status, contentType: "application/json", headers: policy, body: json({ error: body.error, ...body.more }) }).catch(() => {});
      else await route.fulfill({ status: 200, contentType: "application/json", headers: policy, body: json(body) }).catch(() => {});
      return;
    }
    // The shell, on its exact path alone, under the frame's policy and none of the page's (page.rs).
    if (url.pathname === SHELL_PATH) return route.fulfill({ status: 200, headers: { "Content-Security-Policy": FRAME_POLICY, ...KEPT }, contentType: "text/html; charset=utf-8", body: SHELL });
    const file = url.pathname === "/" ? "index.html" : (HARNESS[url.pathname] ?? url.pathname.slice(1));
    const path = resolve(OUT, file);
    const headers = { "Content-Security-Policy": POLICY };
    if (!path.startsWith(OUT) || !existsSync(path)) return route.fulfill({ status: 404, headers, body: "not here" });
    await route.fulfill({ status: 200, headers, contentType: TYPES[extname(path)] ?? "application/octet-stream", body: readFileSync(path) });
  });
}

/** Every violation of the policy the page has made so far, each as its directive and what was blocked: "style-src-elem inline". */
export async function violations(page: Page): Promise<string[]> {
  return page.evaluate(() => {
    const heard = (window as unknown as { __violations?: string[] }).__violations;
    if (!heard) throw new Error("this page has no recorder: it was not served by mock.ts's serve()");
    return [...heard];
  });
}

/** An answer that is a refusal: its status, its `error`, and what else its body holds, such as `current` or `problems`. */
export class Status {
  constructor(public status: number, public error: string, public more: Record<string, unknown> = {}) {}
}

/** An answer of any status, with its headers and its text as it is sent, byte for byte: a document with its ETag. */
export class Reply {
  constructor(public status: number, public headers: Record<string, string>, public text: string) {}
}

/** No answer at all: the connection fails, as when the server cannot be reached. */
export class Gone {}

// ---- A small world: two hosts, three services, one connection. ----

export const SECOND = 1_000_000_000n;
export const MINUTE = 60n * SECOND;
export const HOUR = 60n * MINUTE;
/** The newest scan: past 2^53, with a fraction a JavaScript number would round. */
export const END = 1_800_003_600_123_456_789n;
export const ALPHA = "0000000000000000000000000000a1fa";
export const BETA = "0000000000000000000000000000be7a";
export const WEB = { authority: `host:${ALPHA}`, kind: "Unit", namespace: "-", name: "web.service" };
export const FRONT = { authority: `host:${ALPHA}`, kind: "Unit", namespace: "-", name: "front.service" };
export const DB = { authority: `host:${BETA}`, kind: "Unit", namespace: "-", name: "db.service" };
export const selection = (w: typeof WEB) => `${w.authority},${w.kind},${w.namespace},${w.name}`;

const member = (producer: string, pid: number) => ({ producer, process: { boot_id: "b", pid, start_ticks: 1 }, presence: "Present", container: null, pod: null, certainty: "Exact", basis: "test" });
const workloads = [
  { key: WEB, certainty: "Exact", basis: "test", members: [member(ALPHA, 10)] },
  { key: FRONT, certainty: "Exact", basis: "test", members: [member(ALPHA, 11)] },
  { key: DB, certainty: "Exact", basis: "test", members: [member(BETA, 20)] },
];
const edges = [{ client: { Workload: FRONT }, client_container: null, server: { Workload: WEB }, server_container: null, connections: 3, possible: 0, class: "Ordinary", basis: "Accepted", direction_known: true }];
const views = [ALPHA, BETA].map((producer) => ({ producer, coverage: "Yes", capabilities: [], pending: 0, lost: 0 }));

export function graph(at: bigint, k: bigint) {
  return { at, k, records: 12, took_ms: 1, graph: { workloads, edges, producers: views } };
}

export function producers(at: bigint, k: bigint) {
  return {
    at,
    k,
    producers: [ALPHA, BETA].map((producer) => ({ producer, hostname: producer === ALPHA ? "alpha" : "beta", agent_version: "1", coverage: "Yes", capabilities: [], pending: 0, lost: 0, last_scan: at, last_heartbeat: at, records: true, enrolled: true })),
  };
}

/** Buckets of `width` over [from, to), each with value(i). */
export function buckets(from: bigint, to: bigint, width: bigint, value: (i: number) => number | null) {
  const out = [];
  for (let t = from, i = 0; t < to; t += width, i++) out.push({ t, value: value(i), covered: 1, changed: false });
  return out;
}

export function hostMetrics(url: URL) {
  const from = BigInt(url.searchParams.get("from")!);
  const to = BigInt(url.searchParams.get("to")!);
  const producer = url.searchParams.get("producers")!;
  const width = (to - from) / 240n;
  return { k: BigInt(url.searchParams.get("k") ?? "0"), from, to, producer, series: { cpu_busy_cores: buckets(from, to, width, (i) => 0.5 + (i % 10) / 20), cpus: buckets(from, to, width, () => 4) }, state: "ok", could_not_read: null };
}

export function metrics(url: URL) {
  const from = BigInt(url.searchParams.get("from")!);
  const to = BigInt(url.searchParams.get("to")!);
  const width = (to - from) / 240n;
  const series = { cpu_cores: buckets(from, to, width, () => 0.5), memory_working_set_bytes: buckets(from, to, width, () => 200 * 1024 * 1024), memory_limit_bytes: buckets(from, to, width, () => 256 * 1024 * 1024) };
  return {
    at: to,
    k: BigInt(url.searchParams.get("k") ?? "0"),
    from,
    to,
    interval_ns: width,
    charts: [{ producer: ALPHA, kind: "unit", label: url.searchParams.get("name"), made_again: 0, incarnations: [{ subject: "s", first: from, series, cpu_from_processes: false }], state: "ok" }],
    hosts: [{ producer: ALPHA, series: { cpu_busy_cores: buckets(from, to, width, () => 0.8), cpus: buckets(from, to, width, () => 4) }, devices: [], state: "ok", could_not_read: null }],
  };
}

export function workload(url: URL) {
  const key = workloads.find((w) => w.key.name === url.searchParams.get("name"))!;
  return { at: BigInt(url.searchParams.get("at")!), k: BigInt(url.searchParams.get("k") ?? "0"), workload: key, edges: edges.filter((e) => e.client.Workload.name === key.key.name || e.server.Workload.name === key.key.name), coverage: views };
}

export function listeners(url: URL) {
  return {
    at: BigInt(url.searchParams.get("at")!),
    k: BigInt(url.searchParams.get("k") ?? "0"),
    listeners: [{ producer: ALPHA, id: "l1", netns: 1, bind: { ip: "0.0.0.0", port: 7001 }, presence: "Present", holders: [{ process: { pid: 10 }, workload: WEB }], holders_complete: true, socket_unit: null }],
    producers: [],
    says: "TCP listening sockets",
  };
}

export function logs(url: URL) {
  const from = BigInt(url.searchParams.get("from")!);
  return { k: BigInt(url.searchParams.get("k") ?? "0"), from, to: BigInt(url.searchParams.get("to")!), available_from: 0, lines: [], cursor: null, ties: [] };
}

/** Every workload's CPU and memory at once, as /v1/metrics/overview gives them: a step of the range. */
export function overview(url: URL, cpu: (name: string, i: number) => number | null = (name) => (name === "web.service" ? 0.5 : name === "front.service" ? 0.2 : null)) {
  const from = BigInt(url.searchParams.get("from")!);
  const to = BigInt(url.searchParams.get("to")!);
  const step = BigInt(Math.round(Number(url.searchParams.get("step_s")) * 1e9));
  const n = Number((to - from + step - 1n) / step);
  const steps = Array.from({ length: n }, (_, i) => from + BigInt(i) * step);
  const total = (f: (i: number) => number | null) => {
    const values = steps.map((_, i) => f(i));
    return { values, covered: values.map((v) => (v === null ? 0 : 1)), reporting: values.map((v) => (v === null ? 0 : 1)) };
  };
  return {
    at: to,
    members_at: BigInt(url.searchParams.get("members_at") ?? String(to)),
    k: BigInt(url.searchParams.get("k") ?? "0"),
    from,
    to,
    step_ns: step,
    steps,
    samples_read: 10,
    says: "test",
    workloads: workloads.map((w) => ({
      workload: w.key,
      of: 1,
      contributors: [{ producer: w.members[0].producer, kind: "unit", label: w.key.name, path: `/system.slice/${w.key.name}`, memory: "working_set", cpu_from_processes: false, made_again: 0, state: cpu(w.key.name, 0) === null ? "none" : "ok" }],
      cpu_cores: total((i) => cpu(w.key.name, i)),
      cpu_limit_cores: total(() => (w.key.name === "web.service" ? 2 : null)),
      memory_bytes: total((i) => (cpu(w.key.name, i) === null ? null : 100 * 1024 * 1024)),
    })),
  };
}

/** The sources: one tied to web.service, with metrics, logs and traces. */
export function sources(url: URL) {
  const source = (service: string, id: string) => ({ source_id: id, service, sender: "test", sender_id: "s1", resource: { "service.name": service }, log_path: null, signals: ["metrics", "logs", "traces"], first_ns: BigInt(url.searchParams.get("from")!), last_ns: BigInt(url.searchParams.get("to")!), rows: 10 });
  return {
    k: BigInt(url.searchParams.get("k") ?? "0"),
    from: BigInt(url.searchParams.get("from")!),
    to: BigInt(url.searchParams.get("to")!),
    tied_at_window_ends: false,
    sources: [
      { source: source("web-api", "1"), tie: { Tied: { workload: WEB, rule: "scrape-address" } } },
      { source: source("collector", "2"), tie: { Untied: { why: "the attributes name no container, pod or address" } } },
    ],
  };
}

export function metricNames(url: URL) {
  const names = [
    { name: "web_http_server_requests_total", kind: "sum", unit: "", label_keys: ["route", "status_code"], streams: 2 },
    { name: "web_http_server_request_duration_seconds", kind: "histogram", unit: "s", label_keys: ["route"], streams: 1 },
  ];
  return { k: BigInt(url.searchParams.get("k") ?? "0"), from: 0, to: 0, metrics: url.searchParams.get("workload")?.endsWith("web.service") ? names : [], truncated: false, ties: [] };
}

/** An app series: every step the value `value(url)` gives, one series. */
export function appSeries(url: URL, value: (url: URL) => number | null = (u) => (u.searchParams.get("fn") === "quantile" ? 0.25 : u.searchParams.getAll("where").some((w) => w.includes("=~5")) ? 0.1 : 2)) {
  const from = BigInt(url.searchParams.get("from")!);
  const to = BigInt(url.searchParams.get("to")!);
  const step = BigInt(Math.round(Number(url.searchParams.get("step_s")) * 1e9));
  const steps: bigint[] = [];
  for (let t = from; t <= to; t += step) steps.push(t);
  const v = value(url);
  return { k: BigInt(url.searchParams.get("k") ?? "0"), from, to, step_s: Number(url.searchParams.get("step_s")), available_from: 0, steps, series: v === null ? [] : [{ labels: {}, values: steps.map(() => v) }], refused: [], ties: [] };
}

export interface World {
  /** The newest scan and the end of the log, asked at each refresh. */
  newest: () => { at: bigint; k: bigint };
  /** Every question asked, in order. */
  asked: URL[];
}

/**
 * What a scoped answer says of its project: asked with `project=P`, the project and the
 * version asked, 1 when none is. Nothing for an answer that names one already, or a refusal.
 */
export function scoped(url: URL, answer: unknown): unknown {
  const name = url.searchParams.get("project");
  if (name === null || typeof answer !== "object" || answer === null || answer instanceof Status || answer instanceof Reply || answer instanceof Gone || "project" in answer) return answer;
  return { ...answer, project: { name, version: BigInt(url.searchParams.get("project_version") ?? "1") } };
}

/** Answers every question of the small world. `also` answers first, when it returns something. */
export function world(newest: World["newest"] = () => ({ at: END, k: 4242n }), also?: Answerer): { world: World; api: Answerer } {
  const w: World = { newest, asked: [] };
  const api: Answerer = async (url, request) => {
    w.asked.push(url);
    const given = also ? await also(url, request) : undefined;
    if (given !== undefined) return given;
    return scoped(url, small(url));
  };
  const small = (url: URL): unknown => {
    const q = url.searchParams;
    const k = q.get("k") === null ? w.newest().k : BigInt(q.get("k")!);
    switch (url.pathname) {
      case "/v1/now": {
        // Explore's clock and a board's: the newest scan, and the end of the log.
        const n = w.newest();
        return { k: n.k, v: n.at, basis: "hosts", settle_ns: 10n * SECOND, hosts_last_scan_ns: n.at };
      }
      case "/v1/graph": {
        if (q.get("at") === "newest") {
          const n = w.newest();
          return graph(n.at, n.k);
        }
        return graph(BigInt(q.get("at")!), k);
      }
      case "/v1/producers":
        return producers(BigInt(q.get("at")!), k);
      case "/v1/metrics/host":
        return hostMetrics(url);
      case "/v1/metrics":
        return metrics(url);
      case "/v1/workload":
        return workload(url);
      case "/v1/listeners":
        return listeners(url);
      case "/v1/listeners/diff":
        return { hosts: [] };
      case "/v1/app/logs":
        return logs(url);
      case "/v1/app/logs/values":
        return { k, from: BigInt(q.get("from")!), to: BigInt(q.get("to")!), available_from: 0, field: q.get("field"), values: [], truncated: false, ties: [] };
      case "/v1/app/traces":
        return { k, from: BigInt(q.get("from")!), to: BigInt(q.get("to")!), available_from: 0, order: q.get("order"), traces: [], truncated: false, ties: [], note: "test" };
      case "/v1/app/logs/stats":
        return { k, from: BigInt(q.get("from")!), to: BigInt(q.get("to")!), step_s: null, available_from: 0, steps: [BigInt(q.get("from")!)], aggs: q.getAll("agg"), groups: [], truncated: false, ties: [] };
      case "/v1/metrics/overview":
        return overview(url);
      case "/v1/app/sources":
        return sources(url);
      case "/v1/app/metrics":
        return metricNames(url);
      case "/v1/app/series":
        return appSeries(url);
      case "/v1/enrichers":
        // As a server with no place database says it, the lab's default.
        return { geo: null, user_agent: { parser: "woothee", version: "0.13.0", rows: 0 } };
      case "/v1/diff/at":
        return { from: BigInt(q.get("from")!), to: BigInt(q.get("to")!), k, lookback_s: 300, no_data: false, hosts: [], workloads: { from: 3, to: 3, appeared: [], gone: [], unknown: [] }, sockets: { opened: [], closed: [], changed_hands: [], unknown: [] }, peers: [], says: [] };
      default:
        return new Status(404, `no such question: ${url.pathname}`);
    }
  };
  return { world: w, api };
}

/** Opens the page at an address, with its token in the fragment, as ui-link gives it. */
export async function open(page: Page, search = "", token = "test-token") {
  await page.goto(`${ORIGIN}/${search}#token=${token}`);
}
