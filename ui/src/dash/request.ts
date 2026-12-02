// A query as the request its route is asked: crates/infr-server/src/schema.rs's `request_of`,
// built by the query kind's binding (`x-binding` in its schema file, here from schemas.gen.ts).
// The page and the server build a request alike, and both pass schema/examples/requests.cases.json.
// A panel's queries, a variable's and the map's are all built here, by the same code.
//
// Each kind sends only what its binding names: host metrics carry no project, a trace carries
// no range, the map carries V as `at`, and workload metrics carry it as `members_at`.

import type { Query } from "./document";
import { SCHEMAS } from "./schemas.gen";

/** How a query kind is asked of its route. */
export interface Binding {
  route: string;
  fields: { from: string; to: string; how: "once" | "repeated" | "path" | "workload-joined" | "workload-split"; type: string }[];
  /** The page's parameters the route takes, in order. */
  page: string[];
  step: "required" | "over-time" | "none";
  /** The parameter that takes V, if any. */
  v: string | null;
}

/** What the page gives every question. */
export interface Asking {
  from: bigint;
  to: bigint;
  v: bigint;
  k: bigint;
  stepS: number | null;
  /** Whether the panel draws over time. */
  overTime: boolean;
  project: string | null;
  projectVersion: bigint | null;
  /** Of what no project claims (a service page under Everything else): a route that takes a project's scope is asked with `unclaimed=yes` instead, but a trace by its ID, which the server refuses it on. */
  unclaimed?: boolean;
}

/** Each string of a query once its variables are put in, and the whole query: the server's bounds, in UTF-8 bytes. */
const MAX_STRING = 4 * 1024;
const MAX_QUERY = 16 * 1024;
const LONG_STRING = "with its variables put in, this is longer than 4 KiB";
const LONG_QUERY = "with its variables put in, the query is longer than 16 KiB";
const WORKLOAD = ["authority", "kind", "namespace", "name"] as const;

const utf8 = new TextEncoder();
const bytes = (s: string) => utf8.encode(s).length;

export function bindingOf(version: string, kind: string): Binding | null {
  const queries = Object.prototype.hasOwnProperty.call(SCHEMAS, version) ? SCHEMAS[version].queries : null;
  return queries && Object.prototype.hasOwnProperty.call(queries, kind) ? queries[kind].binding : null;
}

class Refused extends Error {}

/**
 * A string of a query with each `$name` given to `put`, and `$$` to `dollar`. A name is a
 * lowercase letter or an underscore, then lowercase letters, digits and underscores, read
 * whole: `$route2` is one name. A `$` before anything else is itself.
 */
function substituted(text: string, put: (name: string) => string, dollar: string): string {
  let out = "";
  let i = 0;
  while (i < text.length) {
    const at = text.indexOf("$", i);
    if (at < 0) break;
    out += text.slice(i, at);
    if (text[at + 1] === "$") {
      out += dollar;
      i = at + 2;
      continue;
    }
    const name = /^[a-z_][a-z0-9_]*/.exec(text.slice(at + 1))?.[0];
    if (name === undefined) {
      out += "$";
      i = at + 1;
      continue;
    }
    out += put(name);
    i = at + 1 + name.length;
  }
  return out + text.slice(i);
}

/** The variables a string names, each `$name` read as the request builder reads it: `$$` is a dollar, not a name. */
export function variablesIn(text: string): string[] {
  return names(text);
}

/** The variables a string names. */
function names(text: string): string[] {
  const found: string[] = [];
  substituted(text, (name) => (found.push(name), ""), "");
  return found;
}

/** A number or a flag as a route takes it. */
function scalar(value: unknown): string | null {
  if (typeof value === "number" || typeof value === "bigint") return String(value);
  if (typeof value === "boolean") return value ? "yes" : "no";
  return null;
}

/** The items of a field sent once for each: a list, or one value alone. */
const items = (value: unknown): unknown[] => (Array.isArray(value) ? value : [value]);

/**
 * A query with its variables' values put in, before a request is built from it.
 * - Each `$name` in a field its binding names is replaced by its value. The result is still a
 *   query: a dollar of a value is written `$$`, as `$$` stays, so that `requestOf` reads each as
 *   one dollar and never as a variable.
 * - A variable in `anys` removes each item of a repeated condition field that names it. Anywhere
 *   else it is refused: "route is any, and this needs one value".
 * - A name with no value is refused: "$name is not given a value".
 * - A string over 4 KiB of UTF-8, or a query over 16 KiB, is refused in the server's words.
 * What the binding does not name, such as the query's id, is left as it is.
 */
export function filled(query: Query, binding: Binding, values: Readonly<Record<string, string>>, anys: ReadonlySet<string>): { query: Query } | { why: string } {
  let total = 0;
  const of = (name: string): string => {
    if (anys.has(name)) throw new Refused(`${name} is any, and this needs one value`);
    if (!Object.prototype.hasOwnProperty.call(values, name)) throw new Refused(`$${name} is not given a value`);
    return values[name];
  };
  const put = (value: unknown): unknown => {
    if (typeof value !== "string") {
      total += bytes(scalar(value) ?? "");
      return value;
    }
    // The length the server counts is of the string as it is sent, each `$$` one dollar.
    const sent = bytes(substituted(value, of, "$"));
    if (sent > MAX_STRING) throw new Refused(LONG_STRING);
    total += sent;
    // In a replacement, `$$` writes one dollar: each dollar of a value is written twice.
    return substituted(value, (name) => of(name).replaceAll("$", "$$$$"), "$$");
  };
  const out: Query = { ...query };
  try {
    for (const f of binding.fields) {
      if (!Object.prototype.hasOwnProperty.call(query, f.from)) continue;
      const value = query[f.from];
      if (f.how === "repeated") {
        // A condition that names a variable set to any is left out of the question.
        const kept = items(value).filter((item) => !(f.type === "condition" && typeof item === "string" && names(item).some((n) => anys.has(n))));
        if (kept.length === 0 && items(value).length > 0) delete out[f.from];
        else out[f.from] = Array.isArray(value) ? kept.map(put) : put(value);
      } else if (f.how === "workload-joined" || f.how === "workload-split") {
        const workload = typeof value === "object" && value !== null ? (value as Record<string, unknown>) : {};
        out[f.from] = { ...workload, ...Object.fromEntries(WORKLOAD.filter((key) => key in workload).map((key) => [key, put(workload[key])])) };
      } else {
        out[f.from] = put(value);
      }
    }
  } catch (e) {
    if (e instanceof Refused) return { why: e.message };
    throw e;
  }
  return total > MAX_QUERY ? { why: LONG_QUERY } : { query: out };
}

/** A value as `application/x-www-form-urlencoded` writes it, which is how the server writes a path's value too. */
const formEncoded = (value: string) => new URLSearchParams({ "": value }).toString().slice(1);

/**
 * The request a query is asked as: the route's path, then the fields in the binding's order,
 * then the page's parameters the binding names, the step and V. A `$name` left in the query is
 * refused: `filled` puts every variable's value in first.
 */
export function requestOf(binding: Binding, query: Query, asking: Asking): { url: string } | { why: string } {
  const pairs = new URLSearchParams();
  const path = new Map<string, string>();
  let total = 0;
  const text = (value: unknown): string => {
    let out: string;
    if (typeof value === "string") {
      out = substituted(
        value,
        (name) => {
          throw new Refused(`$${name} is not given a value`);
        },
        "$",
      );
    } else {
      const written = scalar(value);
      if (written === null) throw new Refused("this is a value the route cannot take");
      out = written;
    }
    const length = bytes(out);
    if (length > MAX_STRING) throw new Refused(LONG_STRING);
    total += length;
    return out;
  };
  try {
    for (const f of binding.fields) {
      if (!Object.prototype.hasOwnProperty.call(query, f.from)) continue;
      const value = query[f.from];
      if (f.how === "once") {
        pairs.append(f.to, text(value));
      } else if (f.how === "path") {
        path.set(f.to, text(value));
      } else if (f.how === "repeated") {
        for (const item of items(value)) pairs.append(f.to, text(item));
      } else {
        const workload = typeof value === "object" && value !== null ? (value as Record<string, unknown>) : {};
        const parts = WORKLOAD.map((key) => [key, text(workload[key])] as const);
        if (f.how === "workload-joined") pairs.append(f.to, parts.map(([, part]) => part).join(","));
        else for (const [key, part] of parts) pairs.append(key, part);
      }
    }
  } catch (e) {
    if (e instanceof Refused) return { why: e.message };
    throw e;
  }
  if (total > MAX_QUERY) return { why: LONG_QUERY };
  for (const p of binding.page) {
    if (p === "from") pairs.append(p, String(asking.from));
    else if (p === "to") pairs.append(p, String(asking.to));
    else if (p === "k") pairs.append(p, String(asking.k));
    else if (p === "project" && asking.project !== null) pairs.append(p, asking.project);
    else if (p === "project_version" && asking.project !== null && asking.projectVersion !== null) pairs.append(p, String(asking.projectVersion));
  }
  if (asking.unclaimed === true && asking.project === null && binding.page.includes("project") && !binding.route.includes("{trace_id}")) pairs.append("unclaimed", "yes");
  const step = binding.step === "required" || (binding.step === "over-time" && asking.overTime) ? asking.stepS : null;
  if (step !== null) pairs.append("step_s", String(step));
  if (binding.v !== null) pairs.append(binding.v, String(asking.v));
  let route = binding.route;
  for (const [key, value] of path) route = route.replaceAll(`{${key}}`, formEncoded(value));
  const search = pairs.toString();
  return { url: search === "" ? route : `${route}?${search}` };
}
