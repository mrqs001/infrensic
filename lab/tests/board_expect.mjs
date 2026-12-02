#!/usr/bin/env node
// Bounds for the board's figures and edges, computed from orchard's independent request log.
// usage: node lab/tests/board_expect.mjs TRUTH_DIR FROM TO V
// TRUTH_DIR holds each pod's truth file by its own name (backend-…jsonl, frontend-vite-…jsonl,
// importer-…jsonl), as the known application wrote it (crates/infr-lab/src/app.rs). FROM, TO
// and V are the held page's, in nanoseconds since 1970. Prints the want: the landing's panel
// ids, read from schema/examples/orchard.dashboard.json, its figures and edges, and `truth`, what
// each bound was worked out from. The gate adds the address and the build.
import { readFileSync, readdirSync } from "node:fs";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const [dir, fromArg, toArg, vArg] = process.argv.slice(2);
if (!dir || !fromArg || !toArg || !vArg) {
  console.error("usage: board_expect.mjs TRUTH_DIR FROM TO V");
  process.exit(1);
}
const [from, to, v] = [fromArg, toArg, vArg].map((a) => BigInt(a));
if (!(from < to && from <= v && v <= to)) {
  console.error("board_expect.mjs: FROM, V and TO must be in that order, FROM before TO");
  process.exit(1);
}
const SECOND = 1_000_000_000n;
const rangeS = Number(to - from) / 1e9;

// The page's step for a range, as ui/src/time.ts's stepOf gives it: the first clean length of
// which 240 cover the range, else whole seconds. An app series is read at V's step: the latest
// step, from FROM, at or before V.
const NICE_S = [1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600, 7200, 10800, 21600, 43200];
function stepOf(length) {
  const clean = NICE_S.find((s) => 240n * BigInt(s) * SECOND >= length);
  if (clean !== undefined) return BigInt(clean) * SECOND;
  const most = 240n * SECOND;
  return ((length + most - 1n) / most) * SECOND;
}
const step = stepOf(to - from);
const atStep = from + ((v - from) / step) * step;
// The backend's series are asked with window_s 60: the minute up to V's step.
const windowFrom = atStep - 60n * SECOND;

// ---- The truth, a file a pod. ----
const files = readdirSync(dir).filter((f) => f.endsWith(".jsonl")).sort();
if (files.length === 0) {
  console.error(`board_expect.mjs: no truth file (*.jsonl) in ${dir}`);
  process.exit(1);
}
/** Each pod's requests and error lines, with its service: the `service` its requests carry. */
const pods = files.map((file) => {
  const requests = [];
  const errors = [];
  // The truth is copied while the app still writes it: only lines ended by a newline are whole.
  const lines = readFileSync(join(dir, file), "utf8").split("\n").slice(0, -1);
  for (const line of lines) {
    if (line.trim() === "") continue;
    const r = JSON.parse(line);
    if (r.kind !== "request" && r.kind !== "error_line") continue;
    // A time to the nanosecond is past what a double holds: it is read from the text.
    const t = /"t_ns":(\d+)/.exec(line);
    if (!t) throw new Error(`${file}: a ${r.kind} with no t_ns`);
    if (r.kind === "request") requests.push({ ...r.request, t: BigInt(t[1]) });
    else errors.push({ t: BigInt(t[1]) });
  }
  const services = [...new Set(requests.map((q) => q.service))];
  if (services.length !== 1) throw new Error(`${file}: its requests are of ${services.length} services, not one`);
  return { file, service: services[0], requests, errors };
});
const of = (service) => pods.filter((p) => p.service === service);
for (const service of ["orchard-api", "orchard-frontend", "orchard-importer"]) {
  if (of(service).length === 0) throw new Error(`no truth file in ${dir} is of ${service}`);
}

// A log line's time is its timestamp, written to the microsecond: the range holds it when that
// time is within FROM and TO, both ends held, as the server reads its rows.
const lineTime = (t) => (t / 1000n) * 1000n;
const inRange = (t) => lineTime(t) >= from && lineTime(t) <= to;
// A counter scraped at a step holds the requests made up to it: the minute is (step - 60 s, step].
const inMinute = (t) => t > windowFrom && t <= atStep;
const HEALTH = new Set(["/healthz", "/readyz"]);

/** The value at floor(q × n) of the values sorted, as the server's quantile takes it. */
function quantile(values, q) {
  if (values.length === 0) throw new Error("a quantile of no values");
  const sorted = [...values].sort((a, b) => a - b);
  return sorted[Math.min(sorted.length - 1, Math.floor(q * sorted.length))];
}

// ---- People: the distinct client addresses of every line the app wrote in the range. ----
// The frontend writes every other health check's line (app.rs: `route != "/healthz" || n % 2 == 0`),
// so a request of it with no line has no address the server can count.
const written = (p, q) => p.service !== "orchard-frontend" || q.route !== "/healthz" || BigInt(q.request_id.split("-").pop()) % 2n === 0n;
const clients = new Set(pods.flatMap((p) => p.requests.filter((q) => inRange(q.t) && written(p, q)).map((q) => q.client_ip)));

// ---- The frontend: its requests of the range, less /healthz, over the range's seconds. ----
const front = of("orchard-frontend").flatMap((p) => p.requests).filter((q) => inRange(q.t) && q.route !== "/healthz");
// nginx writes request_time with three decimals, and that is what the server reads.
const frontRate = front.length / rangeS;
const frontP95 = front.length > 0 ? quantile(front.map((q) => Number(q.duration_s.toFixed(3))), 0.95) : null;

// ---- The backend: its pods' requests in the minute up to V's step, less the health routes. ----
const minute = of("orchard-api").flatMap((p) => p.requests).filter((q) => inMinute(q.t) && !HEALTH.has(q.route));
const failed = minute.filter((q) => q.status >= 500).length;
const share = minute.length > 0 ? failed / minute.length : null;
const durations = minute.map((q) => q.duration_s);
const p90 = durations.length > 0 ? quantile(durations, 0.9) : null;
const p99 = durations.length > 0 ? quantile(durations, 0.99) : null;
const backendRate = minute.length / 60;

// ---- The importer: its requests and its error lines of the range, over the range's seconds. ----
const importer = of("orchard-importer");
const importLines = importer.reduce((n, p) => n + p.requests.filter((q) => inRange(q.t)).length + p.errors.filter((e) => inRange(e.t)).length, 0);
const importRate = importLines / rangeS;

for (const [what, n] of [["frontend requests in the range", front.length], ["backend requests in the minute up to V's step", minute.length], ["importer lines in the range", importLines], ["client addresses", clients.size]]) {
  if (n === 0) throw new Error(`the truth has no ${what}: nothing to hold the board to`);
}

const exactly = (near) => ({ near, within: 0 });
const ratio = (near, r) => ({ near, ratio: r });
const here = dirname(fileURLToPath(import.meta.url));
const landing = JSON.parse(readFileSync(join(here, "../../schema/examples/orchard.dashboard.json"), "utf8"));

const want = {
  panels: landing.panels.map((p) => p.id),
  figures: {
    "flow/people/0": exactly(clients.size),
    "people/figure": exactly(clients.size),
    "flow/frontend/0": ratio(frontRate, 0.02),
    "flow/frontend/1": ratio(frontP95, 0.05),
    "flow/backend/0": { near: share, within: 0.03 },
    "failed/figure": { near: share, within: 0.03 },
    "flow/backend/1": { between: [p90, p99] },
    "flow/importer/0": ratio(importRate, 0.02),
  },
  edges: {
    "flow/people>frontend": { value: ratio(frontRate, 0.02), dots: "dotsOf" },
    "flow/people>backend": { value: ratio(backendRate, 0.2), dots: "dotsOf" },
  },
  truth: {
    files,
    range_s: rangeS,
    step_s: Number(step) / 1e9,
    v_step: atStep.toString(),
    clients: [...clients].sort(),
    frontend: { requests: front.length, per_second: frontRate, p95_s: frontP95 },
    backend: { requests: minute.length, failed, share, per_second: backendRate, p90_s: p90, p99_s: p99 },
    importer: { lines: importLines, per_second: importRate },
  },
};
console.log(JSON.stringify(want, null, 2));
