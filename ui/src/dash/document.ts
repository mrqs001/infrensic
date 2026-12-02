// A dashboard document, as far as the page stands on it. A text is read by its `schema` before
// any other field: a document of a version this page has no registry for is named, and nothing
// else of it is read. For version 1, only the shapes a renderer stands on are checked here; the
// server's check is the judge of everything else, and each panel type guards its own options.

export interface Grid {
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface Query {
  id: string;
  kind: string;
  [field: string]: unknown;
}

export interface Figure {
  value: { query: string; reduce?: "sum" | "one"; field?: string } | { ratio: [string, string] };
  unit?: string;
  slow_above?: number;
  failing_above?: number;
  label?: string;
  tone?: "traffic";
  per_second?: boolean;
}

export interface Panel {
  id: string;
  type: string;
  title?: string;
  grid: Grid;
  options?: unknown;
  queries?: Query[];
}

export interface Variable {
  name: string;
  title?: string;
  query: Omit<Query, "id">;
  default?: string;
  any?: boolean;
}

export interface Dashboard {
  schema: "infrensic.dashboard/1";
  title: string;
  project: string;
  description?: string;
  time?: { default?: string };
  variables?: Variable[];
  panels: Panel[];
}

/** What the server's check says of a document: where, as a JSON pointer, and why. */
export interface Problem {
  at: string;
  why: string;
}

export const DASHBOARD_1 = "infrensic.dashboard/1";

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
const whole = (v: unknown): v is number => typeof v === "number" && Number.isInteger(v);

/**
 * The dashboard a parsed text is (lossless.ts's viewOf):
 * - `v1`: a version 1 document a board can be drawn from;
 * - `other`: a document of another schema, of which only its name was read;
 * - `none`: not a dashboard document, or one whose panels cannot be placed, with why.
 */
export function boardOf(view: unknown): { is: "v1"; doc: Dashboard } | { is: "other"; schema: string } | { is: "none"; why: string } {
  if (!isObject(view)) return { is: "none", why: "This is not a dashboard document." };
  const schema = view.schema;
  if (typeof schema !== "string") return { is: "none", why: "This is not a dashboard document." };
  if (schema !== DASHBOARD_1) return { is: "other", schema };
  const panels = view.panels;
  if (!Array.isArray(panels)) return { is: "none", why: "This dashboard's panels are not a list." };
  for (const [i, panel] of panels.entries()) {
    if (!isObject(panel) || typeof panel.id !== "string") return { is: "none", why: `Panel ${i + 1} of this dashboard has no id.` };
    if (typeof panel.type !== "string") return { is: "none", why: `Panel ${panel.id} has no type.` };
    const grid = panel.grid;
    if (!isObject(grid) || !whole(grid.x) || !whole(grid.y) || !whole(grid.w) || !whole(grid.h)) return { is: "none", why: `Panel ${panel.id} has no grid of four whole numbers: x, y, w and h.` };
  }
  return { is: "v1", doc: view as unknown as Dashboard };
}

/** The problems at a pointer or under it: a panel's own are those under `/panels/3`. The root, `/`, holds them all. */
export function problemsUnder(problems: Problem[], at: string): Problem[] {
  if (at === "/" || at === "") return problems;
  return problems.filter((p) => p.at === at || p.at.startsWith(`${at}/`));
}
