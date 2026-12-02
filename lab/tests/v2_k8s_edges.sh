#!/usr/bin/env bash
# What connects to what across two Kubernetes nodes, as the resolver draws it from each
# node's version 2 records, against how the lab wired the pods and what each pod counted.
# Pods reach each other through service addresses, which kube-proxy rewrites. Two cases:
# connections opened while the agents watched, and connections already open when they started.
# usage: v2_k8s_edges.sh
# With INFR_SERVER=1 the agents send to the server and every check is of what it stored and answered.
set -euo pipefail
. "$(dirname "$0")/lib.sh"
kc() { "$ROOT/lab/k8s/kc.sh" "$@"; }
out="$ROOT/lab/runs/connections/k8s"; rm -rf "$out"; mkdir -p "$out"
state=/var/lib/infr-observe
graph="$ROOT/dist/infr-graph"

"$ROOT/lab/k8s/setup.sh" iptables | tail -1
vm_ssh k3s-1 'iptables-save 2>/dev/null | grep -q KUBE-SVC' || fail "no kube-proxy rules on the node, so no service address is rewritten"
(cd "$ROOT/dist" && sha256sum -c --quiet SHA256SUMS) || die "dist/ does not match dist/SHA256SUMS"
image="infr-lab-agent:$(sha256sum "$ROOT/dist/SHA256SUMS" | cut -c1-12)"
docker build -q -t "$image" -f "$ROOT/lab/k8s/Dockerfile" "$ROOT/dist" >/dev/null
docker save "$image" -o "$STATE/infr-lab-agent.tar"
for node in k3s-1 k3s-2; do
  "$VM_DIR/push.sh" "$node" "$STATE/infr-lab-agent.tar" /root/infr-lab-agent.tar >/dev/null
  vm_ssh "$node" 'k3s ctr images import /root/infr-lab-agent.tar >/dev/null'
  push_build "$node"
done
apply() { sed -e "s|@IMAGE@|$image|g" -e 's|@EXTRA_ARGS@||g' -e "s|@DURATION@|${2:-8}|g" -e "s|@JOB@|${3:-driver}|g" -e "s|@RATE@|${4:-40}|g" -e "s|@CONNS@|${5:-8}|g" "$ROOT/lab/k8s/$1" | vm_ssh k3s-1 k3s kubectl apply -f - >/dev/null; }
agents_start() {
  server_case
  for node in k3s-1 k3s-2; do
    vm_ssh "$node" "systemctl stop infr-observe 2>/dev/null; systemctl reset-failed infr-observe 2>/dev/null; rm -rf $state"
    server_enrol "$node"
    vm_ssh "$node" "systemd-run -q --unit=infr-observe /usr/local/bin/infr-agent observe --connections --out $state --scan-interval-s 2 $(agent_server_args) && sleep 3 && systemctl is-active -q infr-observe" || fail "$node: the agent did not start"
  done
}
# agents_stop <case>: stops both, fetches both, and draws one map of the two nodes as one cluster.
agents_stop() {
  mkdir -p "$out/$1"
  for node in k3s-1 k3s-2; do
    vm_ssh "$node" 'systemctl stop infr-observe; sleep 0.5; true'
    fetch_records "$node" "$state" "$out/$1/records-$node.jsonl"
    vm_fetch "$node" "$state/stats-v2.jsonl" "$out/$1/stats-$node.jsonl"
    [ "$(jq -s '.[-1].kernel_dropped + .[-1].output_dropped + .[-1].forgotten_connections' "$out/$1/stats-$node.jsonl")" = 0 ] || fail "$1: the agent on $node lost events"
  done
  files="$out/$1/records-k3s-1.jsonl,$out/$1/records-k3s-2.jsonl"
  "$graph" show "$(graph_input "$files")" $(cluster_args lab k3s-1 k3s-2) > "$out/$1/graph.json"
  if server_mode; then
    "$graph" show "$files" --cluster lab > "$out/$1/graph-local.json"
    cmp -s "$out/$1/graph.json" "$out/$1/graph-local.json" || fail "$1: the server's answer is not the resolver's over the records it stored"
  fi
  for n in 0 1; do
    caps="$(jq -r --argjson n "$n" '[.producers[$n].capabilities[] | "\(.name)=\(.state)"] | join(" ")' "$out/$1/graph.json")"
    for want in connections=ok translations:live=ok translations:at-start=ok; do grep -qw -- "$want" <<<"$caps" || fail "$1: a node's agent lacks $want: $caps"; done
  done
}
expect() {
  local c="$1"; shift
  printf '%s\n' "$@" > "$out/$c/edges.tsv"
  "$graph" edges "$(graph_input "$out/$c/records-k3s-1.jsonl,$out/$c/records-k3s-2.jsonl")" $(cluster_args lab k3s-1 k3s-2) --truth "$out/$c/edges.tsv" > "$out/$c/edges.txt" || { cat "$out/$c/edges.txt"; fail "$c: the map does not match how the lab wired it"; }
}
count() { awk -F'\t' -v c="k8s:shop:$2" -v s="k8s:shop:$3" -v b="$4" '$1 == c && $2 == s && $5 == b {n += $3} END {print n + 0}' "$out/$1/edges.txt"; }
# counted <app> <port>: inbound connections that carried a call, as the app's pods counted them.
counted() {
  local total=0 pod n
  for pod in $(kc -n shop get pods -l "app=$1" --field-selector=status.phase=Running -o jsonpath='{.items[*].metadata.name}'); do
    n="$(kc -n shop exec "$pod" -c app -- /infr-lab traffic get "http://127.0.0.1:$2/truth" | jq '.conns | length')"
    total=$((total + n))
  done
  echo "$total"
}
k() { echo "k8s:shop:$1"; }

# Fresh pods with zeroed counters.
kc delete ns shop --ignore-not-found --wait=true >/dev/null 2>&1 || true
vm_ssh k3s-1 'k3s kubectl create ns shop >/dev/null'
apply traffic.yaml
for d in front mid back; do kc -n shop rollout status deploy/$d --timeout=180s >/dev/null; done

# 1. Opened while the agents watched. Every connection goes to a service address and is
# answered by a pod on either node. Each end is seen by the agent of its own node.
agents_start
apply driver.yaml 8 driver 40 8
kc -n shop wait --for=condition=complete job/driver --timeout=120s >/dev/null || fail "live: the driver did not finish"
sleep 3
agents_stop live
expect live "$(k driver)	$(k front)	Accepted" "$(k front)	$(k mid)	Accepted" "$(k mid)	$(k back)	Accepted"
for pair in driver:front:7001 front:mid:7002 mid:back:7003; do
  IFS=: read -r client server port <<<"$pair"
  want="$(counted "$server" "$port")"; got="$(count live "$client" "$server" Accepted)"
  [ "$want" -ge 2 ] || fail "live: the $server pods counted $want connections, too few to say anything"
  [ "$got" = "$want" ] || fail "live: the $server pods counted $want connections from $client and the map has $got"
done
! grep -E "^k8s:shop:(driver|front|mid)	addr:10\.43\." "$out/live/edges.txt" || fail "live: a connection is drawn to a service address and not to the pod that answered"
echo "PASS live: $(tail -1 "$out/live/edges.txt"); driver->front $(count live driver front Accepted), front->mid $(count live front mid Accepted), mid->back $(count live mid back Accepted)"

# 2. Already open when the agents start. A slow driver keeps the pods' connections in use, the
# agents start fresh, and the only word on where each connection really goes is the tracker's table.
apply driver.yaml 40 keeper 5 4
sleep 6
agents_start; sleep 4; agents_stop open-before
expect open-before "$(k keeper)	$(k front)	HeldAtDiscovery" "$(k front)	$(k mid)	HeldAtDiscovery" "$(k mid)	$(k back)	HeldAtDiscovery"
! grep -E "^k8s:shop:(keeper|front|mid)	addr:10\.43\." "$out/open-before/edges.txt" || fail "open-before: a connection that was open at start is drawn to a service address"
# The keeper holds the connections the lab told it to. The pools behind it have no count of their own to check against.
[ "$(count open-before keeper front HeldAtDiscovery)" = 4 ] || fail "open-before: the keeper holds 4 connections to front and the map has $(count open-before keeper front HeldAtDiscovery)"
for pair in front:mid mid:back; do
  IFS=: read -r client server <<<"$pair"
  [ "$(count open-before "$client" "$server" HeldAtDiscovery)" -ge 2 ] || fail "open-before: $client to $server has fewer than 2 connections held"
done
echo "PASS open-before: $(tail -1 "$out/open-before/edges.txt"); keeper->front $(count open-before keeper front HeldAtDiscovery), front->mid $(count open-before front mid HeldAtDiscovery), mid->back $(count open-before mid back HeldAtDiscovery)"
kc -n shop delete job keeper --ignore-not-found >/dev/null 2>&1 || true
echo "PASS v2_k8s_edges k3s-1 k3s-2 ($(vm_ssh k3s-1 uname -r))$(server_mode && echo ' through the server')"
