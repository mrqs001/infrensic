// What Explore shows: one project, everything, or everything no project claims.
//
// The scope is read from the place (state.ts): `project=P` is P, `unclaimed=yes` is Everything
// else, and an address with neither is Everything. A held page names P's version too (`pv`).
//
// Every question of Explore is asked with `scopeParams`, and an answer is drawn only while it is
// of the frame's scope and project version (`answeredFor`): a figure or a list is shown only for
// the scope, V, K and project version it answers. A scope changed is a question changed: what was
// answered for one project is never drawn under another's name while the new answers are read.
//
// Scope types and query parameters:
// - `Scope`: `{ project, version }` (version: the held `pv`, or null while following and where a
//   held link names none), `"everything"` or `"unclaimed"`.
// - `ExploreFrame` (state.ts's Frame, with `scope` and `projectVersion`): what App gives every
//   view. `projectVersion` is the version the clock (`/v1/now?project=P`) answered, or the held
//   `pv`; null under Everything and Everything else.
// - `scopeParams(scope, frame)`: `{ project, project_version }` under a project, `{ unclaimed:
//   "yes" }` under Everything else, `{}` under Everything. `hostParams` is the same but gives `{}`
//   under Everything else: hosts are claimed by no project, so Hosts, Ports, Platform and the
//   band's hosts show everything there.
// - `answeredFor(answer, frame)`, and `notAnswered(answer, frame)` for the words a view says in
//   place of an answer that is not its frame's. Under Everything else the frame App gives the
//   views carries `projects`, each version the scope line says: an answer made at others is not its.

import { createContext } from "react";
import type { Query } from "./api";
import { useAnswer, type Asked } from "./ask";
import type { Frame, Place } from "./state";

export type Scope = { project: string; version: bigint | null } | "everything" | "unclaimed";

/** A frame of Explore: the page's range, V and K, of one scope, at the project version its clock answered. */
export interface ExploreFrame extends Frame {
  scope: Scope;
  /** The project's version every question of the frame is asked at: null under Everything and Everything else. */
  projectVersion: bigint | null;
  /** Under Everything else, each project's version the scope line says (the map's answer), null while it is not read: an answer of other versions is another moment's. */
  projects?: Said["projects"];
  moment?: string;
}

/** What an answer says of the scope it was answered for: the project and its version, or, under Everything else, every project's version it was answered at. */
export interface Said {
  moment?: string;
  project?: { name: string; version: number | bigint; part?: string } | null;
  projects?: readonly { name: string; version: number | bigint }[] | null;
}

/** The scope a place names. A project's version is the held `pv`, or null. */
export function scopeOf(place: Pick<Place, "project" | "projectVersion" | "unclaimed">): Scope {
  if (place.project !== null) return { project: place.project, version: place.projectVersion };
  return place.unclaimed ? "unclaimed" : "everything";
}

/** The scope as words for a key: two scopes with one key are one question. A project's version is the frame's, not here. */
export function scopeKey(scope: Scope): string {
  return typeof scope === "string" ? scope : `project ${scope.project}`;
}

/** The project a scope is of, or null. */
export function projectOf(scope: Scope): string | null {
  return typeof scope === "string" ? null : scope.project;
}

/**
 * What every question of Explore is asked with: a project and the frame's version of it, or
 * `unclaimed=yes`, or nothing. Without a frame, or a frame that has not resolved the version
 * yet, a project's held version (`pv`) when it names one.
 */
export function scopeParams(scope: Scope, frame: Pick<ExploreFrame, "projectVersion"> | null): Query {
  if (scope === "everything") return {};
  if (scope === "unclaimed") return { unclaimed: "yes" };
  const version = frame?.projectVersion ?? scope.version;
  return version === null ? { project: scope.project } : { project: scope.project, project_version: version };
}

/** The questions of hosts (producers, a host's charts): as `scopeParams`, but of everything under Everything else, since no project claims a host. */
export function hostParams(scope: Scope, frame: Pick<ExploreFrame, "projectVersion"> | null): Query {
  return scope === "unclaimed" ? {} : scopeParams(scope, frame);
}

/** Names joined as words: "a", "a and b", "a, b and c". */
function joined(words: string[]): string {
  return words.length <= 1 ? (words[0] ?? "") : `${words.slice(0, -1).join(", ")} and ${words[words.length - 1]}`;
}

/** Each project's version, in name order, as one key: two lists of the same versions are one, in any order. */
export function versionsKey(projects: NonNullable<Said["projects"]>): string {
  return projects.map((p) => `${p.name}@${String(p.version)}`).sort().join(" ");
}

/** A view asks about the registry that produced the graph, even when a token alone changed. */
export function registryKey(said: Said): string {
  return `${said.projects ? versionsKey(said.projects) : "-"}:${said.moment ?? "-"}`;
}

export function onMap(frame: ExploreFrame, graph: Said): ExploreFrame {
  return frame.scope === "unclaimed"
    ? { ...frame, projects: graph.projects, moment: graph.moment, what: `${frame.what} ${registryKey(graph)}` }
    : frame;
}

/** "version 4 of orchard and version 2 of lab-stack"; "no project" for none. */
function versionsWords(projects: NonNullable<Said["projects"]>): string {
  return projects.length === 0 ? "no project" : joined(projects.map((p) => `version ${String(p.version)} of ${p.name}`));
}

/**
 * The line under the scope menu: "orchard, version 4", "Everything", or "Everything else: no
 * project claims these, at version 4 of orchard and version 2 of lab-stack". `said` is what the
 * frame and its answers say: the project's version, and, under Everything else, each project's
 * version the answer was made at (null while not read).
 */
export function scopeWords(scope: Scope, said: { version: bigint | null; projects: readonly { name: string; version: number | bigint }[] | null }): string {
  if (scope === "everything") return "Everything";
  if (scope === "unclaimed") {
    if (said.projects === null) return "Everything else: no project claims these";
    if (said.projects.length === 0) return "Everything else: no project is kept, so nothing is claimed";
    return `Everything else: no project claims these, at ${versionsWords(said.projects)}`;
  }
  const version = said.version ?? scope.version;
  return version === null ? scope.project : `${scope.project}, version ${version}`;
}

/** Whether an answer is of the frame's scope and project version: one that names another project, or another version, is not. */
export function answeredFor(answer: Said | null | undefined, frame: Pick<ExploreFrame, "scope" | "projectVersion" | "projects" | "moment">): boolean {
  return notAnswered(answer, frame) === null;
}

/**
 * Why an answer is not drawn on a frame, in words, or null when it is the frame's. A view says
 * these words in place of the answer, and draws nothing of it.
 */
export function notAnswered(answer: Said | null | undefined, frame: Pick<ExploreFrame, "scope" | "projectVersion" | "projects" | "moment">): string | null {
  const said = answer?.project ?? null;
  const project = projectOf(frame.scope);
  if (project === null && said) return `This answer is of ${said.name}, not of ${frame.scope === "unclaimed" ? "what no project claims" : "everything"}: reading it again`;
  // Under Everything else, an answer made at other projects' versions than the scope line says is another moment's.
  if (frame.scope === "unclaimed" && frame.projects && answer?.projects && versionsKey(answer.projects) !== versionsKey(frame.projects)) return `This answer is of ${versionsWords(answer.projects)}, not of ${versionsWords(frame.projects)} shown: reading it again`;
  if (frame.scope === "unclaimed" && frame.moment && answer?.moment && answer.moment !== frame.moment) return "This answer is of another registry moment than the map shown: reading it again";
  if (project === null) return null;
  if (!said) return `This answer names no project, and ${project} is shown: reading it again`;
  if (said.name !== project) return `This answer is of ${said.name}, not of ${project}: reading it again`;
  if (frame.projectVersion !== null && BigInt(said.version) !== frame.projectVersion) return `This answer is of version ${String(said.version)}, not the ${frame.projectVersion} shown: reading it again`;
  return null;
}

/** A refused cursor means the map supplying the scope line may need to be read again, even at a held K. */
export const RereadRegistry = createContext<(() => void) | null>(null);

/** A project or sender change invalidates every earlier page of this unclaimed list. */
export function changedSinceFirst(status: number | null, problem: string | null): string | null {
  if (status !== 400 || !problem) return null;
  const changed = /^(a project|a token) changed since the first page(?=:|$)/.exec(problem);
  return changed ? `A${changed[0].slice(1)}` : null;
}

/**
 * Draw only the answer to this question and refresh. A view that keeps evidence must identify
 * the subject it can keep and draw it on its recorded frame. Refusals belong to their question too.
 */
export function useQuestion<T, F = ExploreFrame>(read: ((signal: AbortSignal) => Promise<T>) | null, what: string, refresh = "", of?: F, keep?: (of: F) => boolean): Asked<T, F> {
  const asked = useAnswer(read, what, refresh, of);
  if (read && (asked.current || (asked.answer !== null && asked.of !== null && keep?.(asked.of)))) return asked;
  return { ...asked, answer: null, problem: null, status: null, of: null };
}
