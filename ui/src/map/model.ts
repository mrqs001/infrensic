// The map's model: what is drawn, in which group, and what a fold makes of it. Pure: no React,
// no DOM, so that a test reads it in Node.
//
// Grouping: each workload is drawn in its host's or cluster's group, and in it by Kubernetes
// namespace, systemd units, containers or processes. Every workload of the answer is drawn, the
// ones with no connection in the lookback too: they are what makes a group idle.
//
// Folding the outside: outside addresses are folded into one node per host or cluster where the
// edge's other end says where it is, and processes nobody could name into one per host that saw
// them, as the edge says; either goes into "unassigned" where nothing says. An unnamed process is
// never put where the other end is: that is another host as often as not. A fold never merges
// edges that differ in what is known of them: possible connections, an unknown direction and the
// node agent's own edges stay apart. Sockets held together and candidates are their own nodes,
// never folded into another.
//
// Folding a group: a group folded is drawn as one node, and every edge with an end inside it is
// drawn to that node, added together by kind: by class, by whether its direction is known, by
// whether it is only possibly open, and never with an edge of a shared socket's or a candidates'
// node, which keeps its own. An edge between two ends inside one folded group is not drawn; the
// folded node counts it. An idle group is a leaf group none of whose workloads has an edge in the
// lookback, hidden or not; it starts folded (`foldedOf`).
//
// Under a project the answer holds the project's parts and the edges with an end among them, and
// the workloads at the other ends are listed as `outside` (GraphAnswer.outside): those are drawn
// as outside the project. An edge with no end among the parts is not drawn.

import type { Covered, Edge, Graph, Party, ProducerFacts, WorkloadKey } from "../types";
import { keyId, kindLabel, named, partyNode } from "../parties";

export const UNASSIGNED = "unassigned";

export interface Box {
  id: string;
  label: string;
  detail: string;
  key?: WorkloadKey;
  kind: "workload" | "party" | "fold";
  /** For a fold of the outside: what it holds. */
  fold?: "outside" | "unnamed";
  holds: string[];
  /** The group it is drawn in. */
  group: string;
  unsurveyed: boolean;
  /** Under a project: a workload at an edge's other end, outside the project. */
  outside: boolean;
  /** No edge of the answer names it, hidden or drawn. */
  idle: boolean;
}

export interface Group {
  id: string;
  title: string;
  parent: string | null;
  unsurveyed: boolean;
  leaf: boolean;
}

export interface Drawn {
  id: string;
  from: string;
  to: string;
  connections: number;
  possible: number;
  agent: boolean;
  directionKnown: boolean;
  /** The graph's edges it stands for. */
  edges: Edge[];
}

export interface Host {
  authority: string;
  title: string;
  /** Why it was not watched at V, or null when it was. */
  missing: string | null;
}

export interface Model {
  groups: Map<string, Group>;
  boxes: Map<string, Box>;
  drawn: Drawn[];
  hosts: Host[];
  /** Workloads whose connections are all the node agents' own, hidden by the switch. */
  hiddenOnly: number;
  /** Under a project: its parts drawn, and the workloads outside it they connect to. */
  parts: number;
  outside: number;
}

export function hostTitle(authority: string, producers: ProducerFacts[]): string {
  if (authority.startsWith("host:")) {
    const id = authority.slice(5);
    return producers.find((p) => p.producer === id)?.hostname ?? `host ${id.slice(-8)}`;
  }
  if (authority.startsWith("cluster:")) return `cluster ${authority.slice(8)}`;
  return authority;
}

function missingText(c: Covered): string | null {
  if (c === "Yes") return null;
  return "No" in c ? c.No : c.Uncertain;
}

/** The group a workload is drawn in, inside its host's or cluster's. */
export function leafOf(k: WorkloadKey): { id: string; title: string } {
  switch (k.kind) {
    case "K8s":
      return { id: `${k.authority}|ns:${k.namespace}`, title: `namespace ${k.namespace}` };
    case "Unit":
      return { id: `${k.authority}|systemd`, title: "systemd units" };
    case "Container":
    case "Compose":
      return { id: `${k.authority}|containers`, title: "containers" };
    case "Process":
      return { id: `${k.authority}|processes`, title: "processes" };
    default:
      return { id: `${k.authority}|other`, title: "not identified" };
  }
}

/** The one host or cluster a party is on, when it says. */
function placeOf(p: Party): string | null {
  if (typeof p === "string") return null;
  if ("ManagerSocket" in p) return p.ManagerSocket.authority;
  const all = [...new Set(named(p).map((k) => k.authority))];
  return all.length === 1 ? all[0] : null;
}

const address = (p: Party) => (typeof p !== "string" && "Address" in p ? `${p.Address.ip.includes(":") ? `[${p.Address.ip}]` : p.Address.ip}${p.Address.port ? `:${p.Address.port}` : ""}` : "");

/** The node id of a workload. */
export const workloadId = (k: WorkloadKey) => partyNode({ Workload: k }).id;

export interface BuildInput {
  graph: Graph;
  producers: ProducerFacts[];
  showNodeAgent: boolean;
  /**
   * Whether the answer is cut to some workloads, a project's parts or what no project claims: then
   * an edge is drawn only with an end among them, and its other end is drawn as outside.
   */
  cut: boolean;
}

export function build({ graph, producers, showNodeAgent, cut }: BuildInput): Model {
  // Every agent the server knows. One enrolled that has sent nothing is drawn as unseen ground too.
  const seen: Host[] = graph.producers.map((p) => ({ authority: `host:${p.producer}`, title: hostTitle(`host:${p.producer}`, producers), missing: missingText(p.coverage) }));
  const silent: Host[] = producers.filter((p) => !p.records).map((p) => ({ authority: `host:${p.producer}`, title: hostTitle(`host:${p.producer}`, producers), missing: "it has sent nothing yet" }));
  const hosts = [...seen, ...silent.filter((s) => !seen.some((h) => h.authority === s.authority))];
  const unsurveyed = new Set(hosts.filter((h) => h.missing).map((h) => h.authority));

  const parts = new Set(graph.workloads.map((w) => keyId(w.key)));
  // Under a cut, only what touches its workloads: an answer that holds more is not drawn beyond them.
  const ofParts = (e: Edge) => !cut || [...named(e.client), ...named(e.server)].some((k) => parts.has(keyId(k)));
  const all = graph.edges.filter(ofParts);
  const shown = all.filter((e) => showNodeAgent || e.class !== "NodeAgent");

  const groups = new Map<string, Group>();
  const boxes = new Map<string, Box>();
  const top = (authority: string | null) => {
    const id = authority ?? UNASSIGNED;
    if (!groups.has(id)) groups.set(id, { id, title: authority ? hostTitle(authority, producers) : "unassigned: no host known", parent: null, unsurveyed: authority !== null && unsurveyed.has(authority), leaf: false });
    return id;
  };
  const workload = (k: WorkloadKey): string => {
    const node = partyNode({ Workload: k });
    top(k.authority);
    const leaf = leafOf(k);
    if (!groups.has(leaf.id)) groups.set(leaf.id, { id: leaf.id, title: leaf.title, parent: k.authority, unsurveyed: unsurveyed.has(k.authority), leaf: true });
    if (!boxes.has(node.id)) boxes.set(node.id, { id: node.id, label: node.label, detail: kindLabel(k.kind), key: k, kind: "workload", holds: [], group: leaf.id, unsurveyed: unsurveyed.has(k.authority), outside: cut && !parts.has(keyId(k)), idle: false });
    return node.id;
  };
  /** `seenOn`: the host whose records saw this end, which the edge gives for a process nobody could name. */
  const place = (party: Party, other: Party, seenOn: string | null | undefined): string => {
    if (typeof party !== "string" && "Workload" in party) return workload(party.Workload);
    const outside = typeof party !== "string" && "Address" in party;
    if (outside || party === "UnknownProcess") {
      // An address is folded where the other end says it is; an unnamed process on the host that
      // saw it. Unassigned where nothing says.
      const where = top(outside ? placeOf(other) : seenOn ? `host:${seenOn}` : null);
      const fold = outside ? "outside" : "unnamed";
      const id = `fold:${where}:${fold}`;
      if (!boxes.has(id)) boxes.set(id, { id, label: "", detail: "", kind: "fold", fold, holds: [], group: where, unsurveyed: false, outside: false, idle: false });
      const box = boxes.get(id)!;
      const what = outside ? address(party) : "a process nobody could name";
      if (outside && !box.holds.includes(what)) box.holds.push(what);
      if (!outside && box.holds.length === 0) box.holds.push(what);
      return id;
    }
    // Sockets held together, candidates, a service manager's socket: each its own node.
    const node = partyNode(party);
    const where = top(placeOf(party));
    if (!boxes.has(node.id)) boxes.set(node.id, { id: node.id, label: node.label, detail: node.detail, kind: "party", holds: [], group: where, unsurveyed: false, outside: false, idle: false });
    return node.id;
  };

  const drawn = new Map<string, Drawn>();
  for (const e of shown) {
    const from = place(e.client, e.server, e.client_producer);
    const to = place(e.server, e.client, e.server_producer);
    const folded = from.startsWith("fold:") || to.startsWith("fold:");
    // Only a fold merges edges, and never edges that differ in what is known of them.
    const id = folded ? `${from}>${to}|${e.class}|${e.direction_known}|${e.possible > 0 && e.connections === 0}` : `${from}>${to}|${drawn.size}`;
    const d = drawn.get(id);
    if (d) {
      d.connections += e.connections;
      d.possible += e.possible;
      d.edges.push(e);
    } else drawn.set(id, { id, from, to, connections: e.connections, possible: e.possible, agent: e.class === "NodeAgent", directionKnown: e.direction_known, edges: [e] });
  }
  for (const b of boxes.values()) {
    if (b.kind !== "fold") continue;
    b.label = b.fold === "outside" ? `${b.holds.length} outside ${b.holds.length === 1 ? "address" : "addresses"}` : "processes nobody could name";
    b.detail = b.group === UNASSIGNED ? "folded; no host known" : "folded";
  }

  // Every workload of the answer is drawn. One no edge names is idle; one whose edges are all
  // hidden is counted, and drawn without them.
  const namedBy = (list: Edge[]) => new Set(list.flatMap((e) => [...named(e.client), ...named(e.server)]).map(keyId));
  const inAny = namedBy(all);
  const inShown = namedBy(shown);
  let hiddenOnly = 0;
  for (const w of graph.workloads) {
    const id = keyId(w.key);
    if (inAny.has(id) && !inShown.has(id)) hiddenOnly += 1;
    const box = boxes.get(workload(w.key))!;
    if (!inAny.has(id)) box.idle = true;
  }
  const drawnParts = [...boxes.values()].filter((b) => b.kind === "workload" && b.key && parts.has(keyId(b.key))).length;
  const drawnOutside = [...boxes.values()].filter((b) => b.outside).length;
  return { groups, boxes, drawn: [...drawn.values()], hosts, hiddenOnly, parts: drawnParts, outside: drawnOutside };
}

// ---- Folding groups. ----

/** The group a node or group is in, or null at the top. */
export function parentOf(model: Pick<Model, "groups" | "boxes">, id: string): string | null {
  return model.boxes.get(id)?.group ?? model.groups.get(id)?.parent ?? null;
}

/** The groups a node or group is in, the nearest first. */
export function ancestors(model: Pick<Model, "groups" | "boxes">, id: string): string[] {
  const out: string[] = [];
  for (let p = parentOf(model, id); p !== null; p = parentOf(model, p)) out.push(p);
  return out;
}

/** Leaf groups none of whose workloads has an edge in the lookback: they start folded. */
export function idleGroups(model: Model): Set<string> {
  const busy = new Set<string>();
  const all = new Set<string>();
  for (const b of model.boxes.values()) {
    if (!model.groups.get(b.group)?.leaf) continue;
    all.add(b.group);
    if (!b.idle) busy.add(b.group);
  }
  return new Set([...all].filter((g) => !busy.has(g)));
}

/**
 * Which groups are folded: those the kept places fold, and an idle group the kept places do not
 * place, since a group placed was seen by whoever placed it and is folded only when they folded
 * it. Search unfolds the groups that hold a match, for as long as it is searched.
 */
export function foldedOf(model: Model, kept: { places: ReadonlySet<string>; folded: ReadonlySet<string> }, matches: ReadonlySet<string> = new Set()): Set<string> {
  const idle = idleGroups(model);
  const hasAppGroups = [...model.groups.values()].some((g) => g.leaf && !g.id.endsWith("|systemd"));
  const systemdCount = new Map<string, number>();
  for (const b of model.boxes.values()) {
    if (b.group.endsWith("|systemd")) systemdCount.set(b.group, (systemdCount.get(b.group) ?? 0) + 1);
  }
  const out = new Set<string>();
  for (const g of model.groups.keys()) {
    const noisySystemd = hasAppGroups && g.endsWith("|systemd") && (systemdCount.get(g) ?? 0) > 10;
    if (kept.folded.has(g) || (!kept.places.has(g) && (idle.has(g) || noisySystemd))) out.add(g);
  }
  for (const m of matches) for (const a of ancestors(model, m)) out.delete(a);
  return out;
}

/** A folded group, drawn as one node. */
export interface FoldedGroup {
  id: string;
  title: string;
  /** Its host's or cluster's title, for a leaf group. */
  within: string | null;
  workloads: number;
  others: number;
  idle: boolean;
  /** Edges with both ends inside it: not drawn. */
  inner: number;
  unsurveyed: boolean;
}

export interface Visible {
  /** Groups drawn as frames, parents before their children. */
  groups: Group[];
  boxes: Box[];
  folded: FoldedGroup[];
  edges: Drawn[];
  /** Each drawn node's group, or null at the top: a node is a box or a folded group. */
  parent: Map<string, string | null>;
  /** Each drawn node's neighbours, by label then id: the keyboard's walk. */
  neighbours: Map<string, string[]>;
  labels: Map<string, string>;
}

/** What is drawn with these groups folded: a group inside a folded one is folded with it. */
export function visible(model: Model, folded: ReadonlySet<string>): Visible {
  /** The outermost folded group a node or group is in, or itself when it is one, or null. */
  const foldOf = (id: string): string | null => {
    let found: string | null = folded.has(id) && model.groups.has(id) ? id : null;
    for (const a of ancestors(model, id)) if (folded.has(a)) found = a;
    return found;
  };
  const groups: Group[] = [];
  const foldedGroups: FoldedGroup[] = [];
  const parent = new Map<string, string | null>();
  const labels = new Map<string, string>();
  const order = (p: string | null) => [...model.groups.values()].filter((g) => g.parent === p).sort((a, b) => a.id.localeCompare(b.id));
  const walk = (p: string | null) => {
    for (const g of order(p)) {
      const f = foldOf(g.id);
      if (f !== null && f !== g.id) continue;
      labels.set(g.id, g.parent === null ? g.title : `${g.title} of ${model.groups.get(g.parent)?.title ?? g.parent}`);
      if (f === g.id) {
        const inside = [...model.boxes.values()].filter((b) => b.group === g.id || ancestors(model, b.id).includes(g.id));
        const work = inside.filter((b) => b.kind === "workload");
        foldedGroups.push({ id: g.id, title: g.title, within: g.parent === null ? null : (model.groups.get(g.parent)?.title ?? null), workloads: work.length, others: inside.length - work.length, idle: work.length > 0 && work.every((b) => b.idle) && inside.every((b) => b.kind === "workload"), inner: 0, unsurveyed: g.unsurveyed });
        parent.set(g.id, g.parent);
      } else {
        groups.push(g);
        walk(g.id);
      }
    }
  };
  walk(null);
  const boxes = [...model.boxes.values()].filter((b) => foldOf(b.id) === null);
  for (const b of boxes) {
    parent.set(b.id, b.group);
    labels.set(b.id, b.label);
  }
  const shared = (id: string) => model.boxes.get(id)?.kind === "party";
  const edges = new Map<string, Drawn>();
  const inner = new Map<string, number>();
  for (const d of model.drawn) {
    const from = foldOf(d.from) ?? d.from;
    const to = foldOf(d.to) ?? d.to;
    if (from === to && from !== d.from) {
      inner.set(from, (inner.get(from) ?? 0) + d.edges.length);
      continue;
    }
    if (from === d.from && to === d.to) {
      edges.set(d.id, d);
      continue;
    }
    // Added by kind; a shared socket's or a candidates' edge keeps its own.
    const own = [d.from, d.to].filter(shared).join(",");
    const id = `${from}>${to}|${d.edges[0].class}|${d.directionKnown}|${d.possible > 0 && d.connections === 0}|${own}`;
    const was = edges.get(id);
    if (was) edges.set(id, { ...was, connections: was.connections + d.connections, possible: was.possible + d.possible, edges: [...was.edges, ...d.edges] });
    else edges.set(id, { ...d, id, from, to });
  }
  for (const f of foldedGroups) f.inner = inner.get(f.id) ?? 0;
  const list = [...edges.values()];
  const neighbours = new Map<string, string[]>();
  const add = (a: string, b: string) => {
    if (a === b) return;
    const l = neighbours.get(a) ?? [];
    if (!l.includes(b)) l.push(b);
    neighbours.set(a, l);
  };
  for (const d of list) {
    add(d.from, d.to);
    add(d.to, d.from);
  }
  for (const [k, l] of neighbours) neighbours.set(k, l.sort((x, y) => (labels.get(x) ?? x).localeCompare(labels.get(y) ?? y) || x.localeCompare(y)));
  return { groups, boxes, folded: foldedGroups, edges: list, parent, neighbours, labels };
}

/**
 * The nodes whose label holds the text searched, in any group, folded or not; and a group whose
 * title holds it while nothing inside it does, so that a folded group is found as itself.
 */
export function matchesOf(model: Model, text: string): Set<string> {
  const q = text.trim().toLowerCase();
  if (q === "") return new Set();
  const boxes = [...model.boxes.values()].filter((b) => b.label.toLowerCase().includes(q) || b.holds.some((h) => h.toLowerCase().includes(q))).map((b) => b.id);
  const holding = new Set(boxes.flatMap((id) => ancestors(model, id)));
  const groups = [...model.groups.values()].filter((g) => g.title.toLowerCase().includes(q) && !holding.has(g.id)).map((g) => g.id);
  return new Set([...boxes, ...groups]);
}

/** An edge in words, for its title. */
export function edgeWords(d: Drawn, labels: ReadonlyMap<string, string>): string {
  const from = labels.get(d.from) ?? d.from;
  const to = labels.get(d.to) ?? d.to;
  return `${from} to ${to}: ${d.connections} connections known open, ${d.possible} possibly open.${d.edges.length > 1 ? ` ${d.edges.length} edges added together.` : ` Server decided by: ${d.edges[0].basis}.`}${d.directionKnown ? "" : " Which way it went is not known."}${d.agent ? " The client is the host's own node agent." : ""}`;
}

/** An edge's width: as its connections, from 1 to 4.5 px. */
export const widthOf = (d: Pick<Drawn, "connections">) => Math.min(4.5, 1 + 0.7 * Math.log2(1 + d.connections));
