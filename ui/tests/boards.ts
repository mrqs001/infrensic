// A world of projects and dashboards for the board's tests, whose writes change it. Every route
// of /v1/projects answers as crates/infr-server/src/api_projects.rs does: the same statuses, the
// same bodies and the same words. `also` answers first, when it returns something: a test gives
// its panels' answers there. What neither answers is the Explore fixture (mock.ts), so Explore's
// views open beside a board.
//
// The world holds:
// - the project `orchard`, at version 1, with its landing `overview`;
// - the project `standin`: version 1 with the landing `first`, version 2 as
//   schema/examples/standin.project.json, with the landing `overview`;
// - standin's dashboards `overview` (at version 5, the last schema/examples/standin.dashboard.json),
//   `first` and `flow-check`.
// Each version is kept with its author, its note and its time.

import type { Request } from "@playwright/test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { END, MINUTE, Reply, SECOND, Status, appSeries, json, world, type Answerer } from "./mock";

const EXAMPLES = resolve(import.meta.dirname, "../../schema/examples");
export const example = (name: string): string => readFileSync(resolve(EXAMPLES, name), "utf8");

export interface Problem {
  at: string;
  why: string;
}

/** One version of a document: its text as it was sent, or a removal, which has none. */
export interface Kept {
  version: bigint;
  text: string;
  author: string;
  note: string;
  at_ns: bigint;
  removed: boolean;
}

export interface Asked {
  method: string;
  url: URL;
  headers: Record<string, string>;
  body: string | null;
}

export interface BoardWorld {
  /** Each project's versions, the first at index 0. */
  projects: Map<string, Kept[]>;
  /** Each project's dashboards by slug, each with its versions. */
  dashboards: Map<string, Map<string, Kept[]>>;
  /** The end of the server's log: `/v1/now`'s K. A test can move it. */
  end: bigint;
  /** What `/v1/now` says beside K: V, its basis, and when the project's hosts last scanned. A test can replace it. */
  clock: () => { v: bigint; basis: "hosts" | "telemetry"; hosts_last_scan_ns: bigint | null };
  /** What the check says of a text: its problems, none when it is taken. A test can replace it, and answer a refusal. */
  check: (text: string, project: string | null, version: bigint | null) => Problem[] | Status;
  /** When true, a write is refused as busy. */
  busy: boolean;
  /** Every question asked, in order, with its method, headers and body. */
  asked: Asked[];
  /** A second writer: a new version of a dashboard, made or changed, whatever version it was. Returns the version. */
  write(project: string, slug: string, text: string, author: string, note?: string): bigint;
  /** A second writer removes a dashboard. Returns the removal's version. */
  remove(project: string, slug: string, author: string): bigint;
  /** A new version of a project's document. Returns the version. */
  change(project: string, text: string, author: string): bigint;
  /** The newest version of a dashboard. */
  head(project: string, slug: string): Kept;
  /** The requests of a path, or of one that matches. */
  of(path: string | RegExp): Asked[];
}

export interface Given {
  /** Projects to keep, in place of orchard and standin: each name with its documents' texts, version 1 first. */
  projects?: Record<string, string[]>;
  /** Dashboards to keep beside or in place of the world's own: by project, by slug, each version's text, version 1 first. */
  dashboards?: Record<string, Record<string, string[]>>;
}

/** A dashboard document of one title, with the panels given. */
export function dashboard(project: string, title: string, panels: unknown[] = [], more: Record<string, unknown> = {}): string {
  return `${JSON.stringify({ schema: "infrensic.dashboard/1", title, project, time: { default: "1h" }, ...more, panels }, null, 2)}\n`;
}

/** A project document. */
export function project(name: string, title: string, landing: string, parts: unknown[] = []): string {
  return `${JSON.stringify({ schema: "infrensic.project/1", name, title, parts, landing }, null, 2)}\n`;
}

/** A stat panel of one app series, as most tests draw. */
export function stat(id: string, grid: { x: number; y: number; w: number; h: number }, more: { options?: Record<string, unknown>; queries?: unknown[]; title?: string } = {}): unknown {
  return {
    id,
    type: "stat",
    title: more.title ?? id,
    grid,
    options: more.options ?? { figure: { value: { query: "rate" }, unit: "req/s" } },
    queries: more.queries ?? [{ id: "rate", kind: "app-series", name: "requests_total", fn: "rate" }],
  };
}

/** The time a version was kept: a minute apart, the first an hour before the newest scan. */
const keptAt = (n: number) => END - 60n * MINUTE + BigInt(n) * MINUTE;

function versions(texts: string[], authors: string[] = []): Kept[] {
  return texts.map((text, i) => ({ version: BigInt(i + 1), text, author: authors[i] ?? "editor-a", note: i === 0 ? "" : `change ${i + 1}`, at_ns: keptAt(i), removed: false }));
}

const STANDIN_1 = (() => {
  const doc = JSON.parse(example("standin.project.json")) as { landing: string; parts: { id: string }[] };
  // Version 1: the landing was `first`, and the part now called web was called front.
  return `${JSON.stringify({ ...doc, landing: "first" }, null, 2)}\n`;
})();

const quoted = (version: bigint) => `"${version}"`;
const meta = (k: Kept) => ({ version: k.version, author: k.author, note: k.note, at_ns: k.at_ns, bytes: Buffer.byteLength(k.text), removed: k.removed });
const titleOf = (text: string): string => {
  try {
    return String((JSON.parse(text) as { title?: unknown }).title ?? "");
  } catch {
    return "";
  }
};
const member = <T,>(text: string, key: string): T | undefined => {
  try {
    return (JSON.parse(text) as Record<string, T>)[key];
  } catch {
    return undefined;
  }
};

/** A whole number of a query: null when it is not given, a refusal when it is no number. */
function numberOf(url: URL, key: string): bigint | null | Status {
  const text = url.searchParams.get(key);
  if (text === null) return null;
  return /^\d{1,20}$/.test(text) ? BigInt(text) : new Status(400, `${key} takes a whole number, not "${text}"`);
}

/** The version a change names, as the server reads `If-Match` and `If-None-Match`. */
function baseOf(headers: Record<string, string>): { at: bigint } | "new" | Status {
  const [match, none] = [headers["if-match"], headers["if-none-match"]];
  if (match !== undefined && none !== undefined) return new Status(400, "give If-Match or If-None-Match, not both");
  if (none !== undefined) return none.trim() === "*" ? "new" : new Status(400, `If-None-Match takes *, to make a document that is not there, not "${none}"`);
  if (match !== undefined) {
    const found = /^"(\d+)"$/.exec(match.trim());
    return found ? { at: BigInt(found[1]) } : new Status(400, `If-Match takes the version a change was made from, in quotes, such as "3", not "${match}"`);
  }
  return new Status(428, 'a change names the version it was made from: send If-Match: "N", N the version it was read at (its ETag), or If-None-Match: * to make it');
}

/**
 * The world, and what answers its questions. `also` answers first, when it returns something.
 */
export function boards(given: Given = {}, also?: Answerer): { world: BoardWorld; api: Answerer } {
  const projects = new Map<string, Kept[]>();
  const dashboards = new Map<string, Map<string, Kept[]>>();
  if (given.projects) {
    for (const [name, texts] of Object.entries(given.projects)) projects.set(name, versions(texts));
  } else {
    projects.set("orchard", versions([project("orchard", "Orchard", "overview", [{ id: "backend" }, { id: "frontend" }])]));
    projects.set("standin", versions([STANDIN_1, example("standin.project.json")]));
    const landing = example("standin.dashboard.json");
    // Five versions of the landing: the first four each a title of their own, the fifth the example.
    const earlier = [1, 2, 3, 4].map((n) => dashboard("standin", `The stand-in, draft ${n}`));
    dashboards.set("orchard", new Map([["overview", versions([dashboard("orchard", "How users feel it")])]]));
    dashboards.set(
      "standin",
      new Map([
        ["overview", versions([...earlier, landing], ["editor-a", "editor-a", "editor-b", "editor-a", "editor-a"])],
        ["first", versions([dashboard("standin", "The first landing")])],
        ["flow-check", versions([dashboard("standin", "Flow check")])],
      ]),
    );
  }
  for (const [name, bySlug] of Object.entries(given.dashboards ?? {})) {
    const kept = dashboards.get(name) ?? new Map<string, Kept[]>();
    for (const [slug, texts] of Object.entries(bySlug)) kept.set(slug, versions(texts));
    dashboards.set(name, kept);
  }
  for (const name of projects.keys()) if (!dashboards.has(name)) dashboards.set(name, new Map());

  const small = world(() => ({ at: END, k: w.end })).api;
  const head = (kept: Kept[]) => kept[kept.length - 1];
  const landingOf = (name: string, version?: bigint): string | undefined => {
    const kept = projects.get(name);
    const at = kept && (version === undefined ? head(kept) : kept[Number(version) - 1]);
    return at && member<string>(at.text, "landing");
  };
  const add = (kept: Kept[], text: string, author: string, note: string, removed = false): Kept => {
    const made: Kept = { version: BigInt(kept.length + 1), text, author, note, at_ns: keptAt(kept.length + 10), removed };
    kept.push(made);
    return made;
  };

  const w: BoardWorld = {
    projects,
    dashboards,
    end: 4242n,
    clock: () => ({ v: END, basis: "hosts", hosts_last_scan_ns: END }),
    check: () => [],
    busy: false,
    asked: [],
    write(name, slug, text, author, note = "") {
      const bySlug = dashboards.get(name)!;
      const kept = bySlug.get(slug) ?? [];
      bySlug.set(slug, kept);
      return add(kept, text, author, note).version;
    },
    remove(name, slug, author) {
      return add(dashboards.get(name)!.get(slug)!, "", author, "", true).version;
    },
    change(name, text, author) {
      const kept = projects.get(name) ?? [];
      projects.set(name, kept);
      if (!dashboards.has(name)) dashboards.set(name, new Map());
      return add(kept, text, author, "").version;
    },
    head: (name, slug) => head(dashboards.get(name)!.get(slug)!),
    of: (path) => w.asked.filter((a) => (typeof path === "string" ? a.url.pathname === path : path.test(a.url.pathname + a.url.search))),
  };

  const noProject = (name: string) => new Status(404, `no project named ${name}`);
  const noDashboard = (name: string, slug: string) => (projects.has(name) ? new Status(404, `no dashboard ${slug} in the project ${name}`) : noProject(name));

  /** A page of a list: `limit` of the names after `after`, and the name the next page begins after. */
  function paged<T>(url: URL, all: [string, T][], most: [number, number]): { page: [string, T][]; next: string | null } | Status {
    const limit = url.searchParams.get("limit") === null ? most[0] : Number(url.searchParams.get("limit"));
    if (!Number.isInteger(limit) || limit < 1 || limit > most[1]) return new Status(400, `limit takes a whole number from 1 to ${most[1]}, not "${url.searchParams.get("limit")}"`);
    const after = url.searchParams.get("after");
    const sorted = all.filter(([name]) => after === null || name > after).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
    const page = sorted.slice(0, limit);
    return { page, next: sorted.length > limit ? page[page.length - 1][0] : null };
  }

  /** A dashboard's text checked and kept, as a `PUT` and a restore keep it. */
  function save(name: string, slug: string, base: { at: bigint } | "new", text: string, author: string, note: string): unknown {
    if (!projects.has(name)) return noProject(name);
    const checked = w.check(text, name, head(projects.get(name)!).version);
    if (checked instanceof Status) return checked;
    if (checked.length > 0) return new Status(422, `the dashboard is not taken: ${checked.length} problem${checked.length === 1 ? "" : "s"}, each said at its JSON pointer`, { problems: checked });
    if (w.busy) return new Reply(503, { "Retry-After": "5" }, json({ error: "too many changes at once: send it again" }));
    const bySlug = dashboards.get(name)!;
    const kept = bySlug.get(slug);
    if (base === "new") {
      if (kept && !head(kept).removed) return new Status(412, `the dashboard ${slug} is there already, at version ${head(kept).version}: change it with If-Match: "${head(kept).version}"`, { current: head(kept).version });
      if (kept) return new Status(412, `the dashboard ${slug} is at version ${head(kept).version}, not 0: read it again, and make the change on version ${head(kept).version}`, { current: head(kept).version });
      const made = add(bySlug.set(slug, []).get(slug)!, text, author, note);
      return new Reply(201, { ETag: quoted(made.version) }, json({ version: made.version }));
    }
    if (!kept) return noDashboard(name, slug);
    const current = head(kept);
    if (current.version !== base.at) return new Status(412, `the dashboard ${slug} is at version ${current.version}, not ${base.at}: read it again, and make the change on version ${current.version}`, { current: current.version });
    if (!current.removed && current.text === text) return new Reply(200, { ETag: quoted(current.version) }, json({ version: current.version, unchanged: true }));
    const made = add(kept, text, author, note);
    return new Reply(200, { ETag: quoted(made.version) }, json({ version: made.version }));
  }

  function documents(url: URL, request: Request, body: string | null): unknown {
    const parts = url.pathname.split("/").slice(3).map(decodeURIComponent);
    const headers = request.headers();
    const method = request.method();
    // /v1/projects
    if (parts.length === 0) {
      const page = paged(url, [...projects.entries()], [100, 500]);
      if (page instanceof Status) return page;
      return { projects: page.page.map(([name, kept]) => ({ name, title: titleOf(head(kept).text), version: head(kept).version, author: head(kept).author, note: head(kept).note, at_ns: head(kept).at_ns, parts: (member<unknown[]>(head(kept).text, "parts") ?? []).length, landing: landingOf(name) })), next: page.next };
    }
    const name = parts[0];
    const kept = projects.get(name);
    // /v1/projects/P
    if (parts.length === 1) {
      if (method !== "GET") return new Status(405, "this world changes no project through the API: use world.change");
      const version = numberOf(url, "version");
      if (version instanceof Status) return version;
      if (!kept) return noProject(name);
      const at = version === null ? head(kept) : kept[Number(version) - 1];
      return at ? new Reply(200, { ETag: quoted(at.version) }, at.text) : new Status(404, `the project ${name} has no version ${version}`);
    }
    if (parts[1] !== "dashboards") return new Status(404, `no such question: ${url.pathname}`);
    const bySlug = dashboards.get(name);
    // /v1/projects/P/dashboards
    if (parts.length === 2) {
      if (!kept || !bySlug) return noProject(name);
      const live = [...bySlug.entries()].filter(([, k]) => !head(k).removed);
      const page = paged(url, live, [100, 500]);
      if (page instanceof Status) return page;
      return { project: name, landing: landingOf(name), dashboards: page.page.map(([slug, k]) => ({ slug, title: titleOf(head(k).text), version: head(k).version, author: head(k).author, note: head(k).note, at_ns: head(k).at_ns, panels: (member<unknown[]>(head(k).text, "panels") ?? []).length })), next: page.next };
    }
    const slug = parts[2];
    const versionsOf = bySlug?.get(slug);
    // /v1/projects/P/dashboards/S
    if (parts.length === 3) {
      if (method === "GET") {
        const version = numberOf(url, "version");
        if (version instanceof Status) return version;
        if (!versionsOf) return noDashboard(name, slug);
        const at = version === null ? head(versionsOf) : versionsOf[Number(version) - 1];
        if (!at) return new Status(404, `the dashboard ${slug} has no version ${version}`);
        return at.removed ? new Status(404, `the dashboard ${slug} was removed at version ${at.version}`) : new Reply(200, { ETag: quoted(at.version) }, at.text);
      }
      const base = baseOf(headers);
      if (base instanceof Status) return base;
      if (method === "PUT") return save(name, slug, base, body ?? "", "editor-a", url.searchParams.get("note") ?? "");
      if (method === "DELETE") {
        if (base === "new") return new Status(400, 'a removal names the version it was made from, with If-Match: "N"');
        if (!versionsOf) return noDashboard(name, slug);
        const current = head(versionsOf);
        if (current.removed) return new Status(404, `the dashboard ${slug} was removed at version ${current.version}`);
        if (current.version !== base.at) return new Status(412, `the dashboard ${slug} is at version ${current.version}, not ${base.at}: read it again, and make the change on version ${current.version}`, { current: current.version });
        if (landingOf(name) === slug) return new Status(409, `the dashboard ${slug} is the project's landing, which is never removed: name another landing first`);
        const made = add(versionsOf, "", "editor-a", url.searchParams.get("note") ?? "", true);
        return new Reply(200, { ETag: quoted(made.version) }, json({ version: made.version, removed: true }));
      }
      return new Status(405, "no such method");
    }
    if (parts[3] !== "versions") return new Status(404, `no such question: ${url.pathname}`);
    // /v1/projects/P/dashboards/S/versions
    if (parts.length === 4) {
      if (!versionsOf) return noDashboard(name, slug);
      const before = numberOf(url, "before");
      if (before instanceof Status) return before;
      const limit = url.searchParams.get("limit") === null ? 50 : Number(url.searchParams.get("limit"));
      if (!Number.isInteger(limit) || limit < 1 || limit > 200) return new Status(400, `limit takes a whole number from 1 to 200, not "${url.searchParams.get("limit")}"`);
      const older = versionsOf.filter((k) => before === null || k.version < before).reverse();
      const page = older.slice(0, limit);
      return { project: name, dashboard: slug, versions: page.map(meta), next: older.length > limit ? page[page.length - 1].version : null };
    }
    // /v1/projects/P/dashboards/S/versions/N/restore
    if (parts.length === 6 && parts[5] === "restore" && method === "POST") {
      if (!/^\d+$/.test(parts[4])) return new Status(400, `a version is a whole number, not "${parts[4]}"`);
      if (!versionsOf) return noDashboard(name, slug);
      const given = headers["if-match"] === undefined && headers["if-none-match"] === undefined ? { at: head(versionsOf).version } : baseOf(headers);
      if (given instanceof Status) return given;
      if (given === "new") return new Status(400, 'a restore makes a new version of a document that is there: send If-Match: "N", N the version it was read at, or no precondition');
      const at = versionsOf[Number(parts[4]) - 1];
      if (!at) return new Status(404, `the dashboard ${slug} has no version ${parts[4]}`);
      if (at.removed) return new Status(409, `version ${at.version} of the dashboard ${slug} is its removal, which has no text: restore a version before it`);
      return save(name, slug, given, at.text, "editor-a", `restored from version ${at.version}`);
    }
    return new Status(404, `no such question: ${url.pathname}`);
  }

  /** What an answer says of the project it used, when its question named one. */
  const said = (url: URL): { project?: { name: string; version: bigint } } | Status => {
    const name = url.searchParams.get("project");
    if (name === null) return {};
    const kept = projects.get(name);
    if (!kept) return noProject(name);
    const version = numberOf(url, "project_version");
    if (version instanceof Status) return version;
    if (version !== null && !kept[Number(version) - 1]) return new Status(404, `the project ${name} has no version ${version}`);
    return { project: { name, version: version ?? head(kept).version } };
  };

  const api: Answerer = async (url, request) => {
    const body = request.postData();
    w.asked.push({ method: request.method(), url, headers: request.headers(), body });
    const given = also ? await also(url, request) : undefined;
    if (given !== undefined) return given;
    if (url.pathname === "/v1/projects" || url.pathname.startsWith("/v1/projects/")) return documents(url, request, body);
    const q = url.searchParams;
    const k = q.get("k") === null ? w.end : BigInt(q.get("k")!);
    const project = said(url);
    if (project instanceof Status) return project;
    switch (url.pathname) {
      case "/v1/now":
        return { k: w.end, ...w.clock(), settle_ns: 10n * SECOND, ...project };
      case "/v1/check/dashboard": {
        if (q.get("project") === null && q.get("project_version") !== null) return new Status(400, "project_version is of a project: give project too");
        const checked = w.check(body ?? "", q.get("project"), project.project?.version ?? null);
        if (checked instanceof Status) return checked;
        if (checked.length > 0) return new Status(422, `the dashboard is not taken: ${checked.length} problem${checked.length === 1 ? "" : "s"}, each said at its JSON pointer`, { problems: checked });
        return { ok: true, schema: "infrensic.dashboard/1", ...(project.project ? { project_version: project.project.version } : {}) };
      }
      case "/v1/app/series":
        return { ...appSeries(url), ...project };
      case "/v1/app/logs/stats": {
        const [from, to] = [BigInt(q.get("from")!), BigInt(q.get("to")!)];
        const aggs = q.getAll("agg");
        const values = Object.fromEntries(aggs.map((a) => [a, 120]));
        const stepS = q.get("step_s") === null ? null : Number(q.get("step_s"));
        const steps: bigint[] = [];
        if (stepS === null) steps.push(from);
        else for (let t = from; t <= to; t += BigInt(Math.round(stepS * 1e9))) steps.push(t);
        return { k, from, to, step_s: stepS, available_from: 0, steps, aggs, groups: [{ by: {}, values, ...(stepS === null ? {} : { buckets: steps.map(() => ({ values })) }) }], truncated: false, ties: [], ...project };
      }
      case "/v1/app/metrics/values":
        return { k, from: BigInt(q.get("from")!), to: BigInt(q.get("to")!), metric: q.get("metric"), label: q.get("label"), values: [], truncated: false, ...project };
      case "/v1/graph": {
        if (q.get("at") === "newest") break;
        const graph = (await small(url, request)) as Record<string, unknown>;
        return { ...graph, ...project, ...(project.project ? { parts: [] } : {}) };
      }
      default:
        break;
    }
    // The small world logs what it is asked too: only this world's log is the test's. What a
    // route says of the project it was asked of, and a workload's V, are said here, as the server says them.
    const answer = await small(url, request);
    if (typeof answer !== "object" || answer === null || answer instanceof Status) return answer;
    if (url.pathname === "/v1/metrics") {
      const at = q.get("members_at") === null ? BigInt(q.get("to")!) : BigInt(q.get("members_at")!);
      return { ...answer, at, members_at: at, ...project };
    }
    // Explore's questions of a project name it too, at its version.
    return { ...answer, ...project };
  };
  return { world: w, api };
}

/** An answer held back until the test lets it go. */
export function held<T = void>(): { until: Promise<T>; letGo: (value: T) => void } {
  let letGo!: (value: T) => void;
  const until = new Promise<T>((r) => (letGo = r));
  return { until, letGo };
}

// ---- Answers a board's tests give, each for the URL it answers, so that its K, range, V and
// project's version are those asked. ----

/** One line of an app series: its labels, and its value at each step, `value(i, t)`. */
export interface Drawn {
  labels?: Record<string, string>;
  value: (i: number, t: bigint) => number | null;
}

/** An app series answered for its URL: each line by its labels, steps every `everyS` seconds (the asked step by default). */
export function seriesAnswer(url: URL, lines: Drawn[], more: { everyS?: number; steps?: bigint[]; k?: bigint; version?: bigint; availableFrom?: bigint; refused?: { why: string }[] } = {}) {
  const q = url.searchParams;
  const [from, to] = [BigInt(q.get("from")!), BigInt(q.get("to")!)];
  const stepS = more.everyS ?? Number(q.get("step_s"));
  const steps = more.steps ?? [];
  if (!more.steps) for (let t = from; t <= to; t += BigInt(Math.round(stepS * 1e9))) steps.push(t);
  return {
    k: more.k ?? BigInt(q.get("k")!),
    from,
    to,
    step_s: stepS,
    available_from: more.availableFrom ?? 0,
    steps,
    series: lines.map((l) => ({ labels: l.labels ?? {}, values: steps.map((t, i) => l.value(i, t)) })),
    refused: more.refused ?? [],
    ties: [],
    ...(q.get("project") ? { project: { name: q.get("project"), version: more.version ?? BigInt(q.get("project_version")!) } } : {}),
  };
}

/** A part's state on the map at V, as `/v1/graph?project=` gives it beside the graph. */
export function partState(id: string, is: "workload" | "source" | "none", state: string | null = null, why: string | null = null, edges: "not seen" | "partly seen" | null = null) {
  return { id, is, state, why, edges };
}

/** The map at the V its URL asks, with the parts' states and the edges given, as `/v1/graph?project=` answers. */
export function mapAnswer(url: URL, parts: unknown[], edges: unknown[] = [], workloads: unknown[] = []) {
  const q = url.searchParams;
  return {
    at: BigInt(q.get("at")!),
    k: BigInt(q.get("k")!),
    records: 12,
    took_ms: 1,
    graph: { workloads, edges, producers: [] },
    parts,
    ...(q.get("project") ? { project: { name: q.get("project"), version: BigInt(q.get("project_version")!) } } : {}),
  };
}

/**
 * A workload's charts answered for its URL: a contributor a producer given, its series by field,
 * bucket i of contributor c `value(i, c)`. Read every `intervalNs`, 1 s unless given, on the
 * server's grid: buckets of that interval or wider, at most 360 of them. Its members are chosen
 * at `members_at`, as asked, or at `more.membersAt`; the server says that time as both `at` and
 * `members_at`. `more` given as a number alone is the interval.
 */
export function workloadAnswer(url: URL, fields: Record<string, (i: number, c: number) => number | null>, contributors: string[] = ["0000000000000000000000000000a1fa"], more: { membersAt?: bigint; intervalNs?: bigint } | bigint = {}) {
  const q = url.searchParams;
  const [from, to] = [BigInt(q.get("from")!), BigInt(q.get("to")!)];
  const given = typeof more === "bigint" ? { intervalNs: more } : more;
  const intervalNs = given.intervalNs ?? 1_000_000_000n;
  const membersAt = (typeof more === "bigint" ? undefined : more.membersAt) ?? (q.get("members_at") === null ? to : BigInt(q.get("members_at")!));
  const width = gridWidth(from, to, intervalNs);
  const series = (c: number) => Object.fromEntries(Object.entries(fields).map(([field, value]) => [field, bucketsOf(from, to, width, (i) => value(i, c))]));
  return {
    at: membersAt,
    members_at: membersAt,
    k: BigInt(q.get("k")!),
    from,
    to,
    interval_ns: intervalNs,
    workload: { authority: q.get("authority"), kind: q.get("kind"), namespace: q.get("namespace"), name: q.get("name") },
    charts: contributors.map((producer, c) => ({ producer, kind: "pod", label: `${q.get("name")}-${c}`, path: `/pods/${c}`, made_again: 0, incarnations: [{ subject: `s${c}`, first: from, series: series(c), cpu_from_processes: false }], state: "ok" })),
    hosts: [],
    ...(q.get("project") ? { project: { name: q.get("project"), version: BigInt(q.get("project_version")!) } } : {}),
  };
}

/** A host's series answered for its URL, each bucket's value `value(i)`, by field, read every `intervalNs` on the server's grid. */
export function hostAnswer(url: URL, fields: Record<string, (i: number) => number | null>, intervalNs = 1_000_000_000n) {
  const q = url.searchParams;
  const [from, to] = [BigInt(q.get("from")!), BigInt(q.get("to")!)];
  const width = gridWidth(from, to, intervalNs);
  return { k: BigInt(q.get("k")!), from, to, interval_ns: intervalNs, producer: q.get("producers"), series: Object.fromEntries(Object.entries(fields).map(([field, value]) => [field, bucketsOf(from, to, width, value)])), state: "ok", could_not_read: null };
}

/** The width of the server's buckets over [from, to] read every `interval` (rates.rs's `buckets`): at most 360, each at least one interval. */
function gridWidth(from: bigint, to: bigint, interval: bigint): bigint {
  const span = to > from ? to - from : 1n;
  const n = (span + interval - 1n) / interval;
  const count = n < 1n ? 1n : n > 360n ? 360n : n;
  return (span + count - 1n) / count;
}

/** Buckets of `width` over [from, to), each with value(i). */
function bucketsOf(from: bigint, to: bigint, width: bigint, value: (i: number) => number | null) {
  const out = [];
  for (let t = from, i = 0; t < to; t += width, i++) out.push({ t, value: value(i), covered: 1, changed: false });
  return out;
}

/** One group of a log-stats answer: its labels by field, its values over the range, and, stepped, each bucket's values (null: no line there). */
export interface Group {
  by?: Record<string, string>;
  values: Record<string, number | null>;
  buckets?: (Record<string, number | null> | null)[];
  left_out?: Record<string, number>;
}

/** Log stats answered for its URL, stepped when it asks a step: the groups given, in the order given, as the server ranked them. */
export function statsAnswer(url: URL, groups: Group[], more: { truncated?: boolean; availableFrom?: bigint } = {}) {
  const q = url.searchParams;
  const [from, to] = [BigInt(q.get("from")!), BigInt(q.get("to")!)];
  const stepS = q.get("step_s") === null ? null : Number(q.get("step_s"));
  const steps: bigint[] = [];
  if (stepS === null) steps.push(from);
  else for (let t = from; t <= to; t += BigInt(Math.round(stepS * 1e9))) steps.push(t);
  return {
    k: BigInt(q.get("k")!),
    from,
    to,
    step_s: stepS,
    available_from: more.availableFrom ?? 0,
    steps,
    aggs: q.getAll("agg"),
    groups: groups.map((g) => ({ by: g.by ?? {}, values: g.values, ...(g.left_out ? { left_out: g.left_out } : {}), ...(stepS === null ? {} : { buckets: steps.map((_, i) => (g.buckets ? g.buckets[i] && { values: g.buckets[i] } : { values: g.values })) }) })),
    truncated: more.truncated ?? false,
    ties: [],
    ...(q.get("project") ? { project: { name: q.get("project"), version: BigInt(q.get("project_version")!) } } : {}),
  };
}
