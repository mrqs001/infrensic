// The map at V: what connected to what in the lookback before it, of the scope shown. A thin
// wrapper: the model is map/model.ts's (grouping and folding), the places map/layout.ts's and
// map/places.ts's, and the drawing map/MapFlow.tsx's, on React Flow.
//
// Under a project the answer holds the project's parts and the edges with an end among them, and
// the map draws those and their outside ends; under Everything else, what no project claims and
// the ends it connects to. The places written under a project are the project's; under Everything,
// Everything's; under Everything else, its own, kept apart in Everything's document. What is drawn is the answer App gives, which it shows only
// for the V, K, scope and project version it answers; the places are configuration, and a held
// page draws the current ones.

import { ReactFlowProvider } from "@xyflow/react";
import { useMemo } from "react";
import type { Edge, Graph, GraphAnswer, ProducerFacts, WorkloadKey } from "./types";
import { keyId, named } from "./parties";
import { projectOf, type Scope } from "./scope";
import { build } from "./map/model";
import { MapFlow } from "./map/MapFlow";
import { placesOwner, placesSpace } from "./map/places";

interface Props {
  scope: Scope;
  mapAnswer: GraphAnswer;
  graph: Graph;
  lookbackS: number;
  producers: ProducerFacts[];
  showNodeAgent: boolean;
  appOnly?: boolean;
  selected: WorkloadKey | null;
  onSelect: (key: WorkloadKey) => void;
}

const plural = (n: number, one: string, many = `${one}s`) => `${n.toLocaleString("en-US")} ${n === 1 ? one : many}`;

function isAppWorkload(k: WorkloadKey): boolean {
  if (k.kind === "Unit" || k.kind === "Unidentified") return false;
  if (k.kind === "K8s" && (k.namespace === "kube-system" || k.namespace === "kube-public")) return false;
  return true;
}

function filterAppGraph(graph: Graph): Graph {
  const kept = graph.workloads.filter((w) => isAppWorkload(w.key));
  if (kept.length === 0) return graph;
  const keptIds = new Set(kept.map((w) => keyId(w.key)));
  const edgeKept = (e: Edge) => {
    const clients = named(e.client);
    const servers = named(e.server);
    return clients.length > 0 && servers.length > 0 && clients.every((k) => keptIds.has(keyId(k))) && servers.every((k) => keptIds.has(keyId(k)));
  };
  return { ...graph, workloads: kept, edges: graph.edges.filter(edgeKept) };
}

export function MapView({ scope, mapAnswer, graph, lookbackS, producers, showNodeAgent, appOnly = false, selected, onSelect }: Props) {
  const project = projectOf(scope);
  const cut = scope !== "everything";
  const effectiveGraph = useMemo(() => (appOnly && scope === "everything" ? filterAppGraph(graph) : graph), [appOnly, scope, graph]);
  const model = useMemo(() => build({ graph: effectiveGraph, producers, showNodeAgent, cut }), [effectiveGraph, producers, showNodeAgent, cut]);
  const owner = placesOwner(scope);
  const space = placesSpace(scope);
  const minutes = Math.round(lookbackS / 60);

  // The outside ends the answer says have no member at V.
  const gone = (mapAnswer.outside ?? []).filter((o) => !o.present).length;
  const goneWords = gone > 0 ? `; ${plural(gone, "of them has", "of them have")} no member at V` : "";
  const scopeLine = project !== null ? `${project}: ${plural(model.parts, "part")} drawn, with ${plural(model.outside, "workload")} outside ${project} they connect to${goneWords}` : scope === "unclaimed" ? `What no project claims: ${plural(model.parts, "workload")}, with ${plural(model.outside, "workload")} of projects they connect to${goneWords}` : null;

  let empty: string | null = null;
  if (model.drawn.length === 0) {
    const unseen = model.hosts.filter((h) => h.missing).length;
    empty = unseen > 0 ? `No connections were seen in the last ${minutes} minutes before this time, and ${unseen} ${unseen === 1 ? "host was" : "hosts were"} not watched then.` : `No connections were open in the last ${minutes} minutes before this time.`;
  }

  return (
    <ReactFlowProvider key={`${owner ?? "-"}|${space}`}>
      <MapFlow model={model} owner={owner} space={space} scopeLine={scopeLine} lookbackS={lookbackS} selected={selected} onSelect={onSelect} empty={empty} />
    </ReactFlowProvider>
  );
}
