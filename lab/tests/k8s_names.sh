#!/usr/bin/env bash
# What runs in a Kubernetes cluster, as the resolver names it from the agent's version 2
# records, against a truth sheet taken from kubectl and the container runtime on each node.
# The agent runs on each node as a program on the host, not as a pod.
# usage: k8s_names.sh
set -euo pipefail
. "$(dirname "$0")/lib.sh"
kc() { "$ROOT/lab/k8s/kc.sh" "$@"; }
out="$ROOT/lab/runs/discovery/k8s"; rm -rf "$out"; mkdir -p "$out"
state=/var/lib/infr-observe

"$ROOT/lab/k8s/setup.sh" iptables | tail -1
(cd "$ROOT/dist" && sha256sum -c --quiet SHA256SUMS) || die "dist/ does not match dist/SHA256SUMS"
image="infr-lab-agent:$(sha256sum "$ROOT/dist/SHA256SUMS" | cut -c1-12)"
docker build -q -t "$image" -f "$ROOT/lab/k8s/Dockerfile" "$ROOT/dist" >/dev/null
docker save "$image" -o "$STATE/infr-lab-agent.tar"
for node in k3s-1 k3s-2; do
  "$VM_DIR/push.sh" "$node" "$STATE/infr-lab-agent.tar" /root/infr-lab-agent.tar >/dev/null
  vm_ssh "$node" 'k3s ctr images import /root/infr-lab-agent.tar >/dev/null'
  push_build "$node"
done

# Deployments, a StatefulSet, a DaemonSet, a pod with no owner and two containers.
kc delete ns shop names infr --ignore-not-found --wait=true >/dev/null 2>&1 || true
vm_ssh k3s-1 'k3s kubectl create ns shop >/dev/null'
apply() { sed -e "s|@IMAGE@|$image|g" -e 's|@EXTRA_ARGS@||g' "$ROOT/lab/k8s/$1" | vm_ssh k3s-1 k3s kubectl apply -f - >/dev/null; }
apply traffic.yaml; apply names.yaml
for d in front mid back; do kc -n shop rollout status deploy/$d --timeout=180s >/dev/null; done
kc -n names rollout status statefulset/store --timeout=180s >/dev/null
kc -n names rollout status daemonset/probe --timeout=180s >/dev/null
kc -n names wait --for=condition=Ready pod/oneoff --timeout=180s >/dev/null

# The agent on both nodes at once, for 16 seconds.
for node in k3s-1 k3s-2; do
  vm_ssh "$node" "rm -rf $state; /usr/local/bin/infr-agent observe --out $state --scan-interval-s 2 --exit-after-s 16 2> /root/observe.err; echo \$? > /root/observe.rc" &
done
sleep 8
# The truth, while the agents scan. Which pod owns each container's first process is the
# runtime's knowledge. Who owns each pod is the API server's.
kc get pods -A -o json > "$out/pods.json"
kc get rs -A -o json > "$out/rs.json"
for node in k3s-1 k3s-2; do
  # The nodes have no jq. Each container's description comes back whole and is read here.
  vm_ssh "$node" 'for c in $(k3s crictl ps -q); do k3s crictl inspect "$c" | tr -d "\n"; echo; done' \
    | jq -c '{pid: .info.pid, pod: .status.labels["io.kubernetes.pod.name"], namespace: .status.labels["io.kubernetes.pod.namespace"], container: .status.metadata.name}' > "$out/containers-$node.jsonl"
  # Each pod's sandbox process, which is in none of the pod's containers. The runtime knows it.
  vm_ssh "$node" 'for p in $(k3s crictl pods -q --state ready); do k3s crictl inspectp "$p" | tr -d "\n"; echo; done' \
    | jq -c '{pid: .info.pid, pod: .status.metadata.name, namespace: .status.metadata.namespace, container: null}' > "$out/sandboxes-$node.jsonl"
done
wait

total=0
for node in k3s-1 k3s-2; do
  [ "$(vm_ssh "$node" cat /root/observe.rc)" = 0 ] || fail "k8s_names: the agent on $node exited non-zero: $(vm_ssh "$node" tail -2 /root/observe.err)"
  fetch_records "$node" "$state" "$out/records-$node.jsonl"
  vm_fetch "$node" "$state/stats-v2.jsonl" "$out/stats-$node.jsonl"
  # A pod's owner: the Deployment behind its ReplicaSet, or its StatefulSet, DaemonSet or Job, or the pod itself.
  jq -r --slurpfile pods "$out/pods.json" --slurpfile rs "$out/rs.json" '
    . as $c
    | ($pods[0].items[] | select(.metadata.name == $c.pod and .metadata.namespace == $c.namespace)) as $p
    | ($p.metadata.ownerReferences[0] // null) as $o
    | (if $o == null then $p.metadata.name
       elif $o.kind == "ReplicaSet" then (($rs[0].items[] | select(.metadata.name == $o.name and .metadata.namespace == $c.namespace) | .metadata.ownerReferences[0].name) // $o.name)
       else $o.name end) as $owner
    | [$c.pid, "k8s", $c.namespace, $owner] | @tsv' "$out/containers-$node.jsonl" "$out/sandboxes-$node.jsonl" > "$out/truth-$node.tsv"
  rows="$(wc -l < "$out/truth-$node.tsv")"
  sandboxes="$(wc -l < "$out/sandboxes-$node.jsonl")"
  [ "$rows" -ge 10 ] && [ "$sandboxes" -ge 5 ] || fail "k8s_names: the truth sheet for $node has $rows rows, $sandboxes of them sandboxes"
  # A host-network pod's sandbox would be PID 0 here. There is none in this cluster, and a row like that would be a mistake.
  ! grep -q '^0	' "$out/truth-$node.tsv" || fail "k8s_names: a truth row on $node has no PID"
  total=$((total + rows))
  "$ROOT/dist/infr-graph" check "$out/records-$node.jsonl" --truth "$out/truth-$node.tsv" > "$out/check-$node.txt" || { cat "$out/check-$node.txt"; fail "k8s_names: on $node the resolver's workloads do not match the truth sheet"; }
  "$ROOT/dist/infr-graph" show "$out/records-$node.jsonl" > "$out/graph-$node.json"
  g() { jq -r "$1" "$out/graph-$node.json"; }
  # Every process in a container is in a pod's workload: the sandbox process of each pod too.
  [ "$(g '[.workloads[] | select(.key.kind == "Unidentified")] | length')" = 0 ] || fail "k8s_names: on $node, containers nothing describes: $(g '[.workloads[] | select(.key.kind == "Unidentified") | .key.name[0:22]] | join(" ")')"
  [ "$(g '[.workloads[] | select(.key.kind == "K8s") | select(.key.namespace == "" or .key.namespace == "-")] | length')" = 0 ] || fail "k8s_names: on $node a pod's workload has no namespace"
  [ "$(g '.producers[0].coverage')" = "Yes" ] || fail "k8s_names: coverage on $node is $(g '.producers[0].coverage | tostring')"
  caps="$(g '[.producers[0].capabilities[] | "\(.name)=\(.state)"] | join(" ")')"
  grep -qw 'containers:kubelet=ok' <<<"$caps" || fail "k8s_names: on $node the kubelet's store is not reported: $caps"
  ! grep -q 'expected_missing' <<<"$caps" || fail "k8s_names: on $node the agent reports containers it could not describe: $caps"
  echo "$node: $(tail -1 "$out/check-$node.txt"); k8s workloads: $(g '[.workloads[] | select(.key.kind == "K8s") | "\(.key.namespace)/\(.key.name)(\(.members | length))"] | join(" ")')"
done
# Every kind of owner was exercised, and the two-container pod is one workload with both containers told apart.
for want in shop/front shop/mid shop/back names/store names/probe names/oneoff kube-system/coredns; do
  ns="${want%/*}"; name="${want#*/}"
  grep -hq "	k8s	$ns	$name\$" "$out"/truth-*.tsv || fail "k8s_names: no truth row for $want"
done
# The pod with two containers: the runtime's PID for each container and for the sandbox, against
# the answer's member in that container and its member in none.
for want in app sidecar; do
  pid="$(jq -r --arg c "$want" 'select(.pod == "oneoff" and .container == $c) | .pid' "$out/containers-k3s-1.jsonl")"
  [ "$(jq -r --argjson pid "$pid" '[.workloads[] | select(.key.name == "oneoff") | .members[] | select(.process.pid == $pid) | .container] | join(",")' "$out/graph-k3s-1.json")" = "$want" ] || fail "k8s_names: the process of container $want is not placed in it"
done
pid="$(jq -r 'select(.pod == "oneoff") | .pid' "$out/sandboxes-k3s-1.jsonl")"
[ "$(jq -r --argjson pid "$pid" '[.workloads[] | select(.key.name == "oneoff") | .members[] | select(.process.pid == $pid) | (.container // "none") + ":" + .basis] | join(",")' "$out/graph-k3s-1.json")" = "none:pod-uid" ] || fail "k8s_names: the sandbox of the two-container pod is not placed in the pod and in no container"
kernel="$(vm_ssh k3s-1 uname -r)"
for node in k3s-1 k3s-2; do
  echo "$node rss_kb=$(jq -s '[.[].rss_kb] | max' "$out/stats-$node.jsonl") cpu_ms=$(jq -s '.[-1].cpu_ms_total' "$out/stats-$node.jsonl") objects=$(jq -s '.[-1].objects' "$out/stats-$node.jsonl") max_scan_ms=$(jq -s '.[-1].max_scan_ms' "$out/stats-$node.jsonl") bytes=$(wc -c < "$out/records-$node.jsonl")"
done | tee "$out/summary.txt"
echo "PASS k8s_names k3s-1 k3s-2 ($kernel): $total truth rows on two nodes, none wrong"
