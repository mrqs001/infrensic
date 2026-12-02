import type { Party, WorkloadKey } from "./types";

export function keyId(k: WorkloadKey): string {
  return `${k.authority}|${k.kind}|${k.namespace}|${k.name}`;
}

export function sameKey(a: WorkloadKey, b: WorkloadKey): boolean {
  return keyId(a) === keyId(b);
}

/** A workload's name as an operator knows it: with its namespace when it has one. */
export function workloadLabel(k: WorkloadKey): string {
  return k.namespace && k.namespace !== "-" ? `${k.namespace}/${k.name}` : k.name;
}

export function kindLabel(k: WorkloadKey["kind"]): string {
  switch (k) {
    case "K8s":
      return "Kubernetes workload";
    case "Compose":
      return "Compose service";
    case "Container":
      return "container";
    case "Unit":
      return "systemd unit";
    case "Process":
      return "process";
    default:
      return "not identified";
  }
}

/** The workloads a party is, or may be. None when it is nobody that could be identified. */
export function named(p: Party): WorkloadKey[] {
  if (typeof p === "string") return [];
  if ("Workload" in p) return [p.Workload];
  if ("Candidates" in p) return p.Candidates;
  if ("Holders" in p) return p.Holders;
  return [];
}

/** The node a party is drawn as, and its label. Parties that are not one workload are drawn outside every host. */
export function partyNode(p: Party): { id: string; label: string; detail: string; key?: WorkloadKey } {
  if (p === "UnknownProcess") return { id: "x:unknown", label: "A process nobody could identify", detail: "on a watched host" };
  if ("Workload" in p) return { id: `w:${keyId(p.Workload)}`, label: workloadLabel(p.Workload), detail: kindLabel(p.Workload.kind), key: p.Workload };
  if ("Address" in p) {
    const a = p.Address;
    return { id: `x:${a.ip}:${a.port}`, label: a.port === 0 ? a.ip : `${a.ip}:${a.port}`, detail: "nothing known but the address" };
  }
  if ("ManagerSocket" in p) {
    const m = p.ManagerSocket;
    return { id: `x:m:${m.authority}:${m.addr.ip}:${m.addr.port}`, label: `${m.addr.ip}:${m.addr.port}`, detail: m.unit_hint ? `service manager's socket, unit file names ${m.unit_hint}` : "service manager's socket" };
  }
  if ("Candidates" in p) return { id: `x:c:${p.Candidates.map(keyId).join(",")}`, label: p.Candidates.map(workloadLabel).join(" or "), detail: "one of these, nothing decides which" };
  return { id: `x:h:${p.Holders.map(keyId).join(",")}`, label: p.Holders.map(workloadLabel).join(", "), detail: "held by these together" };
}
