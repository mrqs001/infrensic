// Panel types, as the board knows them: each is a module listed in ui/src/paneltypes/index.ts,
// for a schema version. The board knows no type by name. A type is given one snapshot of what
// its panel asked and nothing else: not the board's current document, project or map.

import type { ComponentType } from "react";
import { TYPES } from "../paneltypes";
import type { Project } from "../types";
import { DASHBOARD_1, type Panel, type Problem, type Query, type Variable } from "./document";
import type { Answer } from "./figures";

/** What a request of a snapshot came to: its answer, verified; a refusal; or no question, stopped by the check or waiting for a variable. */
export type Answered = { answer: Answer } | { refused: string; status: number | null } | { stopped: string } | { waiting: string };

/**
 * One request of a snapshot: a query's URL, or no URL and why. `held` says which kind of why: a
 * query stopped (by the check, its type, or its own values) or one waiting for a variable's value.
 */
export interface Request {
  query: string;
  url: string | null;
  why: string | null;
  held?: "stopped" | "waiting";
  /** The kind of a request that is not one of the panel's queries: the map's, for a type that needs the parts. */
  kind?: string;
  /** The query as it was sent, its variables put in: what its answer is read by, for its labels, its aggregate and its ranking. */
  effective?: Query;
}

/** A panel's wanted snapshot. Its identity, `id`, is a digest of all of it: change any of it and it is another snapshot. */
export interface Wanted {
  id: string;
  slug: string;
  /** "v5" for a stored version, "v5+3@12" for the third revision of the draft 12 made from it (draft.ts's revisionOf): no two drafts name a revision alike. */
  revision: string;
  projectVersion: bigint;
  values: Readonly<Record<string, string>>;
  /** The panel as that revision has it. */
  panel: Panel;
  /** The check's problems under that panel, as that revision was checked: absolute pointers, `/panels/i/...`. */
  problems: readonly Problem[];
  requests: readonly Request[];
  from: bigint;
  to: bigint;
  v: bigint;
  k: bigint;
  step: bigint;
}

/** A complete snapshot: every request of the wanted one with what it came to. */
export interface Snapshot extends Wanted {
  answers: Readonly<Record<string, Answered>>;
  project: Project;
}

/** What a type drew: how many values, and what it said instead of or beside them. */
export interface Drew {
  values: number;
  said: string[];
}

export interface RenderProps {
  snapshot: Snapshot;
  /** The snapshot's panel's options, as the type's guard gave them. */
  options: unknown;
  /** The check's problems under this panel's options. */
  problems: Problem[];
  editing: boolean;
  /** Puts a value in the draft at a pointer under the panel's options ("/parts/2/x"), in edit mode. */
  onOptions(pointer: string, value: unknown): void;
  /**
   * Opens panels beside the board, focus to return to `from`. `row`, when given, is what was
   * clicked, by its fields' names: a table's row, a logs panel's line (its `trace_id`, its
   * `span_id` and its attributes). The board sets from it each variable that an opened panel's
   * query uses as a whole parameter (`trace_id: "$trace"`), to the row's field of that
   * parameter's name, before it opens them.
   */
  open(panels: string[], from: Element, row?: Record<string, string>): void;
  drew(d: Drew): void;
}

export interface OptionsProps {
  panel: Panel;
  project: Project;
  problems: Problem[];
  onPanel(pointer: string, value: unknown): void;
}

export interface PanelType {
  name: string;
  /** The type's options schema's title and description. */
  schema: { title: string; description: string };
  /** The query kinds it draws. A query of another kind is not asked. */
  reads: readonly string[];
  /** Its typed options, or why they cannot be drawn. */
  options(raw: unknown): { options: unknown } | { why: string };
  /** Whether it draws over time: its queries that step over time then ask at V's step. */
  overTime(options: unknown): boolean;
  /** Whether it needs the parts on the map, among its snapshot's requests. */
  needsParts: boolean;
  /**
   * What "+ Panel" adds, for the project the board is of. `variables` are those its queries use:
   * each one the draft does not declare yet, by its name, is added to the document's variables
   * with the panel, in the same revision; one it declares already is left as it is.
   */
  starter(project: Project): { options?: unknown; queries?: Query[]; variables?: Variable[]; w: number; h: number };
  Render: ComponentType<RenderProps>;
  Options: ComponentType<OptionsProps>;
}

let built: ReadonlyMap<string, PanelType> | null = null;

/** The types of a schema version, in the order they are listed; null for a version this page has no registry for. */
export function registry(version: string): ReadonlyMap<string, PanelType> | null {
  if (version !== DASHBOARD_1) return null;
  built ??= new Map(TYPES.map((t) => [t.name, t]));
  return built;
}
