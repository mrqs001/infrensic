// What Logs, Traces and Platform share when scoped: how a question is asked of it, when
// an answer is drawn, the part menu, and the line each view says of its scope.
//
// A question is asked by an `Asking`: the page's frame and the part chosen. Every question of the
// three views is asked with `signalParams` (scopeParams, and `part` under a project), and given
// its Asking as `of`. An answer is drawn only by `shownFor`, the one rule every path goes through:
// - an answer asked by another scope, project version or part is not drawn at all while the new
//   question is read: lines of orchard are never kept on screen under lab-stack's name, nor
//   backend's under frontend's, nor version 3's under version 4's;
// - an answer that says another project, version or part than it was asked for is not drawn
//   either, and its words say so (`notAnswered`, and the part here);
// - a refusal (a part not in the project at that version, a placement cut by its bounds) is said
//   in its words in place of the answer, never as an empty list.

import { createContext, useContext, useLayoutEffect } from "react";
import { get, type Query } from "../api";
import type { Asked } from "../ask";
import { heldOf } from "../ask";
import { useQuestion, hostParams, notAnswered, projectOf, registryKey, scopeKey, scopeParams, type ExploreFrame, type Said, type Scope } from "../scope";
import { exploreAddress, linkTime, openExplore, setPart } from "../state";
import { keyId } from "../parties";
import type { GraphAnswer, Part, Project, WorkloadKey } from "../types";
import "./signals.css";

/** A membership carries the key of its named part. An outside end can split across Everything's hosts. */
export type Membership = { name: string; version: number | bigint; part: string; workload: WorkloadKey };
export type OutsideEnd = NonNullable<GraphAnswer["outside"]>[number];

export function WorkloadLinks({ workload, destination, frame, label, view = "services", className, where }: {
  workload: WorkloadKey;
  destination?: Membership | OutsideEnd;
  frame: ExploreFrame;
  label: string;
  view?: "services" | "map";
  className?: string;
  where?: (authority: string) => string;
}) {
  let project: string | null = null;
  let version: bigint | null = null;
  let keys: WorkloadKey[] | undefined;
  if (destination && "part" in destination) {
    project = destination.name;
    version = BigInt(destination.version);
    if (destination.workload) keys = [destination.workload];
  } else {
    keys = destination?.in_everything;
  }
  // Older answers can still name a non-pod: only Kubernetes keys change authority between maps.
  const targets = keys ?? (workload.kind === "K8s" ? [] : [workload]);
  const name = project ?? "Everything";
  return (targets.length ? targets : [null]).map((sel, i) => {
    const link = { project, projectVersion: version, sel, time: linkTime(frame) };
    const words = !sel ? `Open ${name}` : targets.length > 1 ? `${label} on ${where?.(sel.authority) ?? sel.authority}` : label;
    return <span key={sel ? keyId(sel) : name}>
      {i > 0 && ", "}
      {!sel && !project && view === "services" && `${label} · `}
      <a className={className} href={exploreAddress(view, link)} onClick={(e) => {
        if (e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
        e.preventDefault();
        openExplore(view, link);
      }}>{words}</a>
      {!sel && " (destination workload key unavailable)"}
    </span>;
  });
}

/** A question of Logs, Traces or Platform: the page's frame, and the part read alone (only under a project). */
export interface Asking extends ExploreFrame {
  part: string | null;
}

/** The Asking of a frame and the place's part. A part is a project's: under Everything and Everything else there is none. */
export function askingOf(frame: ExploreFrame, part: string | null): Asking {
  return { ...frame, part: projectOf(frame.scope) === null ? null : part };
}

/** What every question of Logs and Traces is asked with: the scope's parameters, and the part. */
export function signalParams(a: Asking): Query {
  return a.part === null ? scopeParams(a.scope, a) : { ...scopeParams(a.scope, a), part: a.part };
}

/** Platform's questions: of the project under a project, of everything elsewhere, since no project claims a collector's figures. */
export function platformParams(a: Asking): Query {
  return hostParams(a.scope, a);
}

/**
 * What a question of one workload (`/v1/workload`, `/v1/service`, `/v1/metrics`) is asked with:
 * the workload is asked again as the list that named it keyed it. Under a project, the project at
 * the frame's version, whose clusters key its parts. Under Everything else, `unclaimed=yes`: the
 * server keys it on the map of what no project claims, with every project's clusters, and refuses
 * in words a workload a project claims. Under Everything, nothing: its map is made with no cluster.
 * Keeping the list's scope here preserves cluster-keyed workloads when reading their details.
 */
export function workloadParams(scope: Scope, frame: Pick<ExploreFrame, "projectVersion"> | null): Query {
  return scopeParams(scope, frame);
}

/**
 * What a trace asked by its ID is asked by: the whole request, so the project at its version with
 * no part (a waterfall cut to one part hides where the time went; the list of traces keeps the
 * part). Its answer is drawn by `shownFor` for that scope and version.
 */
export function traceAsking(a: Asking): Asking {
  return { ...a, part: null };
}

/** A trace asked by its ID: of the project under a project; of everything under Everything else, where the server takes no scope for one trace. */
export function traceParams(a: Asking): Query {
  return a.scope === "unclaimed" ? {} : signalParams(traceAsking(a));
}

/** The one line a trace asked by its ID says of what it holds: everything's spans under Everything else; the whole request in the project when a part is chosen. Null otherwise. */
export function traceWords(a: Pick<Asking, "scope" | "part">): string | null {
  if (a.scope === "unclaimed") return "A trace by its ID is asked of everything: the server takes no scope for one trace, so it holds the spans a project's sources sent too.";
  const project = projectOf(a.scope);
  if (project !== null && a.part !== null) return `The whole request in ${project}, every part it touched, not ${a.part}'s spans alone: each span names its service.`;
  return null;
}

/** The scope, project version and part a question is of, as words for its key: another is another question. */
export function askingKey(a: Pick<Asking, "scope" | "projectVersion" | "part" | "projects" | "moment">): string {
  return `${scopeKey(a.scope)} ${a.projectVersion ?? "-"} ${a.part ?? "-"} ${registryKey(a)}`;
}

/** Why an answer is not drawn for this Asking, in words, or null when it is its own: another project, version or part. */
export function notFor(answer: Said | null | undefined, now: Asking): string | null {
  const other = notAnswered(answer, now);
  if (other !== null) return other;
  const project = projectOf(now.scope);
  const said = answer?.project;
  if (project === null || !said) return null;
  const part = said.part ?? null;
  if (part === now.part) return null;
  return `This answer is of ${part === null ? `the whole of ${project}` : `the part ${part}`}, not of ${now.part === null ? `the whole of ${project}` : `the part ${now.part}`}: reading it again`;
}

/** What a view draws of an answer: the answer when it is this Asking's, its refusal, or the words why it is not drawn. Nothing while another scope's is all there is. */
export interface Shown<T> {
  answer: T | null;
  problem: string | null;
  words: string | null;
}

/** The one rule: an answer is drawn only for the scope, project version and part it was asked by, and says. */
export function shownFor<T>(asked: Pick<Asked<T, Asking>, "answer" | "problem" | "of">, now: Asking, said: (answer: T) => unknown[] = (a) => [a]): Shown<T> {
  const of = asked.of;
  if (of === null || askingKey(of) !== askingKey(now)) return { answer: null, problem: null, words: null };
  if (asked.problem !== null) return { answer: null, problem: asked.problem, words: null };
  if (asked.answer === null) return { answer: null, problem: null, words: null };
  // Each answer the question is made of says its project: every one of them must be this Asking's.
  const words = said(asked.answer).map((s) => notFor(s as Said, now)).find((w) => w !== null) ?? null;
  return words === null ? { answer: asked.answer, problem: null, words: null } : { answer: null, problem: null, words };
}

/** A part that reads rows by itself: a workload or a source. A part of neither (a pipeline's stage) is asked through its project's conditions. */
function readsRows(p: Part): boolean {
  return p.workload !== undefined || p.source !== undefined;
}

/**
 * What a kept answer is drawn on: the frame it was asked by, and `heldOf`'s words while that is
 * not the page's frame. App gives every view the map's snapshot so (its `at` labels "at V"), and
 * the service page its board so: what is drawn says the frame it is of.
 */
export interface Kept {
  at: ExploreFrame;
  held: string | null;
}

/** The Kept of an answer asked by `of`, drawn on the page's `frame`. */
export function keptOf(of: ExploreFrame, frame: ExploreFrame): Kept {
  const { held } = heldOf({ of }, frame);
  return { at: held === null ? frame : of, held };
}

/** The open view shares its held document or source list with the page's held line. */
export const ViewHeld = createContext<((words: string | null) => void) | null>(null);

export function useViewHeld(words: string | null) {
  const show = useContext(ViewHeld);
  useLayoutEffect(() => {
    show?.(words);
    return () => show?.(null);
  }, [show, words]);
}

/**
 * The part menu: under a project, its parts that read rows at the frame's version, and the whole
 * project. The part an address names is chosen in it, and stays listed when the project at that
 * version has no such part: the server's refusal then says why, in place of the lines.
 */
export function PartMenu({ frame, part }: { frame: ExploreFrame; part: string | null }) {
  const project = projectOf(frame.scope);
  const version = frame.projectVersion;
  const doc = useQuestion<Project>(project !== null ? (signal) => get<Project>(`/v1/projects/${encodeURIComponent(project)}`, version === null ? {} : { version }, signal) : null, `parts ${project} ${version}`);
  if (project === null) return null;
  const parts = doc.answer && doc.answer.name === project ? (doc.answer.parts ?? []).filter(readsRows) : [];
  const listed = part !== null && !parts.some((p) => p.id === part) ? [...parts, { id: part } as Part] : parts;
  return (
    <span className="choice part-menu">
      <label htmlFor="choose-part">Part</label>
      <select id="choose-part" data-testid="part" value={part ?? ""} onChange={(e) => setPart(e.target.value || null)}>
        <option value="">all of {project}</option>
        {listed.map((p) => (
          <option key={p.id} value={p.id}>
            {p.title && p.title !== p.id ? `${p.id}: ${p.title}` : p.id}
          </option>
        ))}
      </select>
    </span>
  );
}

/** The line a view says of its scope, in its bar: what it reads under a part or Everything else. Null under Everything and a whole project, which the scope's own line says. */
export function scopeNote(a: Asking, what: string): string | null {
  const project = projectOf(a.scope);
  if (a.scope === "unclaimed") return `${what} of the sources no project claims`;
  if (project !== null && a.part !== null) return `${what} of ${project}'s part ${a.part} alone`;
  return null;
}
