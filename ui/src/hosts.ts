// The hosts' own figures, combined across hosts as Hosts' strip shows them: busy cores and
// memory add up over the hosts that reported in a bucket; load and pressure are the highest
// host's. Every bucket keeps how many hosts reported in it, so a total from fewer says so.
//
// Of a scope: under a project the hosts are its hosts (its clusters' rosters and the
// hosts its host parts name), and every host and socket question is asked of it. No project
// claims a host or a socket, so under Everything else they are asked of everything (`hostParams`),
// and an answer is judged as everything's (`hostScope`).

import { big } from "./api";
import { pointAt, type Point, type Series } from "./Chart";
import { notAnswered, projectOf, type ExploreFrame, type Said, type Scope } from "./scope";

/** What a host's answer is judged by: the frame's scope and project version. */
type Scoped = { scope: Scope; projectVersion: ExploreFrame["projectVersion"] };
import { clock, span } from "./time";
import type { HostMetricsAnswer, MetricPoint } from "./types";

/** The scope a host's or a socket's answer is of: everything's under Everything else, which no project claims a host of. */
export function hostScope(frame: Scoped): Scoped {
  return { scope: frame.scope === "unclaimed" ? "everything" : frame.scope, projectVersion: frame.projectVersion };
}

/** Why answers of hosts or sockets are not drawn on the frame, in words, or null when each is the frame's. */
export function notOurs(answers: readonly object[] | object | null | undefined, frame: Scoped): string | null {
  if (!answers) return null;
  const list = Array.isArray(answers) ? answers : [answers];
  for (const a of list) {
    const why = notAnswered(a as Said, hostScope(frame));
    if (why) return why;
  }
  return null;
}

/** "2 of orchard's 3 hosts", "2 of 3 hosts": how many of the scope's hosts. */
export function ofHosts(scope: Scope | undefined, n: number, all: number): string {
  const project = scope ? projectOf(scope) : null;
  return `${n} of ${project ? `${project}'s ` : ""}${all} ${all === 1 ? "host" : "hosts"}`;
}

/** The line at the top of Hosts: whose hosts these are, and what their figures are of. */
export function hostsLine(scope: Scope, count: number): string {
  const project = projectOf(scope);
  if (scope === "unclaimed") return "No project claims a host, so Everything else shows every host, as Everything does.";
  if (project === null) return `Every host known at V: ${count} ${count === 1 ? "host" : "hosts"}.`;
  return `${project}'s ${count === 1 ? "host" : `${count} hosts`}: its clusters' nodes and the hosts its parts name. A host's figures are the whole host's, with what else runs on it.`;
}

/** The line at the top of Ports: whose sockets these are. */
export function portsLine(scope: Scope): string {
  const project = projectOf(scope);
  if (scope === "unclaimed") return "No project claims a socket, so Everything else shows every socket, as Everything does.";
  if (project === null) return "Every socket listening at V, on every host.";
  return `The sockets ${project}'s workloads hold, on its hosts. A socket whose holders are not known is left out.`;
}

export type Pick = (series: Record<string, MetricPoint[]>) => Series | null;

/**
 * The width of an answer's buckets, as the server cut them: every series of the answer, its
 * devices' too, is on one grid, so two buckets of any are a width apart; a grid of one bucket is
 * the whole range. Never `interval_ns`, which is how often samples were read: over a long range
 * the server's buckets hold many samples each.
 */
export function gridWidth(answer: HostMetricsAnswer): bigint {
  const all: MetricPoint[][] = [...Object.values(answer.series), ...(answer.devices ?? []).flatMap((d) => Object.values(d.series))];
  const two = all.find((points) => points.length > 1);
  return two ? big(two[1].t) - big(two[0].t) : big(answer.to) - big(answer.from);
}

/** One of a host's series, as a chart's buckets. */
export function one(answer: HostMetricsAnswer, metric: string, label = metric): Series | null {
  const points = answer.series[metric];
  if (!points || points.length === 0) return null;
  return { key: `${answer.producer}:${metric}`, label, grid: "bucket", width: gridWidth(answer), points: points.map((p) => ({ t: big(p.t), value: p.value })) };
}

/** Memory in use: all of it less what is available, bucket by bucket, where both were read. */
export function memoryUsed(answer: HostMetricsAnswer): Series | null {
  const total = one(answer, "memory_total_bytes");
  const free = one(answer, "memory_available_bytes");
  if (!total || !free) return null;
  return { ...total, key: `${answer.producer}:memory_used`, points: total.points.map((p) => ({ t: p.t, value: p.value === null ? null : ((v) => (v === null ? null : p.value! - v))(pointAt(free, p.t)?.value ?? null) })) };
}

export interface Across {
  /** The combined value in each bucket of the grid; null where no host reported. */
  series: Series;
  /** How many hosts reported in each bucket. */
  reporting: number[];
  /** For the highest: which host it was, in each bucket. */
  leader: (string | null)[];
  /** Hosts asked. */
  hosts: number;
  /** Each host's own series, or null where it has none. */
  each: { producer: string; s: Series | null }[];
}

/** Each host's series, combined bucket by bucket on the finest grid among them. */
export function across(answers: HostMetricsAnswer[], pick: (a: HostMetricsAnswer) => Series | null, how: "sum" | "max", label: string): Across | null {
  const all = answers.map((a) => ({ producer: a.producer, s: pick(a) }));
  const each = all.filter((x): x is { producer: string; s: Series } => x.s !== null && x.s.points.some((p) => p.value !== null));
  if (each.length === 0) return null;
  const base = each.reduce((a, b) => (b.s.points.length > a.s.points.length ? b : a)).s;
  const reporting: number[] = [];
  const leader: (string | null)[] = [];
  const points: Point[] = base.points.map((p) => {
    const here = each.map((x) => ({ producer: x.producer, v: pointAt(x.s, p.t)?.value ?? null })).filter((x): x is { producer: string; v: number } => x.v !== null);
    reporting.push(here.length);
    if (here.length === 0) {
      leader.push(null);
      return { t: p.t, value: null };
    }
    if (how === "sum") {
      leader.push(null);
      return { t: p.t, value: here.reduce((a, b) => a + b.v, 0) };
    }
    const top = here.reduce((a, b) => (b.v > a.v ? b : a));
    leader.push(top.producer);
    return { t: p.t, value: top.v };
  });
  return { series: { key: label, label, grid: "bucket", width: base.width, points }, reporting, leader, hosts: answers.length, each: all };
}

/**
 * The whole a sum is a part of, at the bucket beginning at `t`: `whole` added over the hosts that
 * gave `part` there, in that bucket. Null when one of them has no `whole` there: a sum of all
 * cores, or of all memory, from other hosts or another time would not be the whole of this part.
 */
export function sameHosts(part: Across, whole: Across | null, t: bigint): number | null {
  if (!whole) return null;
  let sum = 0;
  let any = false;
  for (const x of part.each) {
    if (!x.s || (pointAt(x.s, t)?.value ?? null) === null) continue;
    const own = whole.each.find((y) => y.producer === x.producer)?.s ?? null;
    const w = own ? pointAt(own, t)?.value ?? null : null;
    if (w === null) return null;
    sum += w;
    any = true;
  }
  return any ? sum : null;
}

export interface Reading {
  value: number;
  /** Where the value is not of V's own bucket: when it was, in words. */
  stale: string | null;
  /** The bucket it is of, in the grid of `across`. */
  index: number;
}

/** The value at V: V's own bucket, else the last before it, with its own time. Null when none is known. */
export function readAt(s: Series, v: bigint): Reading | null {
  const here = pointAt(s, v);
  if (here && here.value !== null) return { value: here.value, stale: null, index: s.points.indexOf(here) };
  for (let i = s.points.length - 1; i >= 0; i--) {
    const p = s.points[i];
    if (p.value !== null && p.t <= v) {
      const end = s.grid === "bucket" ? p.t + s.width : p.t;
      return { value: p.value, stale: `from ${clock(p.t)} to ${clock(end)}, ${span(v - end)} before V`, index: i };
    }
  }
  return null;
}
