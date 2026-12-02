#!/usr/bin/env bash
# Edge accuracy on a two-node cluster under one network setup.
# usage: k8s_edges.sh <iptables|cilium|istio> [--l7]
# Cases: main run, connections that predate the agent, a burst of short-lived connections,
# and a replica replaced mid-run. Under istio only the main run is done, and it is reported, not gated.
set -euo pipefail
. "$(dirname "$0")/lib.sh"
flavor="${1:?usage: k8s_edges.sh <iptables|cilium|istio> [--l7]}"
case "$flavor" in iptables|cilium|istio) ;; *) echo "unknown flavor '$flavor'" >&2; exit 2 ;; esac
extra_args=""; [ "${2:-}" = "--l7" ] && extra_args=', "--l7"'
invalid() { echo "INVALID $flavor: $*"; exit 2; }
kc() { "$ROOT/lab/k8s/kc.sh" "$@"; }
# apply <manifest> [duration] [job name] [rate] [conns]
apply() {
  sed -e "s|@IMAGE@|$image|g" -e "s|@EXTRA_ARGS@|$extra_args|g" -e "s|@DURATION@|${2:-60}|g" -e "s|@JOB@|${3:-driver}|g" \
      -e "s|@RATE@|${4:-50}|g" -e "s|@CONNS@|${5:-16}|g" "$ROOT/lab/k8s/$1" | vm_ssh k3s-1 k3s kubectl apply -f - >/dev/null
}
base="$ROOT/lab/runs/k8s/$flavor"; rm -rf "$base"; mkdir -p "$base"

"$ROOT/lab/k8s/setup.sh" "$flavor" | tail -1
cp "$STATE/k8s-versions" "$base/versions"

# The setup has to be what the flavor claims, or the run measures nothing.
case "$flavor" in
  iptables|istio)
    vm_ssh k3s-1 'iptables-save 2>/dev/null | grep -q KUBE-SVC' || invalid "no kube-proxy iptables rules on the node" ;;
  cilium)
    status="$(vm_ssh k3s-1 'k3s kubectl -n kube-system exec ds/cilium -c cilium-agent -- cilium-dbg status --verbose 2>/dev/null')"
    grep -q 'KubeProxyReplacement:.*True' <<<"$status" || invalid "Cilium kube-proxy replacement is not on"
    grep -Eq 'Socket LB:.*Enabled' <<<"$status" || invalid "Cilium socket load balancing is not on"
    echo "$status" | grep -E 'KubeProxyReplacement:|Socket LB' > "$base/cilium-mode"
    [ "$(vm_ssh k3s-1 'iptables-save 2>/dev/null | grep -c KUBE-SVC || true')" = 0 ] || invalid "kube-proxy rules exist beside Cilium" ;;
esac

# Image with the current build, imported on both nodes.
(cd "$ROOT/dist" && sha256sum -c --quiet SHA256SUMS) || die "dist/ does not match dist/SHA256SUMS"
image="infr-lab-agent:$(sha256sum "$ROOT/dist/SHA256SUMS" | cut -c1-12)"
docker build -q -t "$image" -f "$ROOT/lab/k8s/Dockerfile" "$ROOT/dist" >/dev/null
docker save "$image" -o "$STATE/infr-lab-agent.tar"
for node in k3s-1 k3s-2; do
  "$VM_DIR/push.sh" "$node" "$STATE/infr-lab-agent.tar" /root/infr-lab-agent.tar >/dev/null
  vm_ssh "$node" 'k3s ctr images import /root/infr-lab-agent.tar >/dev/null'
done

# Fresh workloads with zeroed counters, and no agent.
fresh_workloads() {
  kc delete ns shop infr --ignore-not-found --wait=true >/dev/null 2>&1 || true
  for node in k3s-1 k3s-2; do vm_ssh "$node" 'rm -rf /var/lib/infr-lab-agent'; done
  vm_ssh k3s-1 'k3s kubectl create ns shop >/dev/null'
  [ "$flavor" = istio ] && kc label ns shop istio-injection=enabled --overwrite >/dev/null
  apply traffic.yaml
  for d in front mid back; do kc -n shop rollout status deploy/$d --timeout=180s >/dev/null; done
}
start_agents() { apply agent-ds.yaml; kc -n infr rollout status ds/infr-agent --timeout=120s >/dev/null; sleep 4; }
run_job() {  # name duration rate conns
  apply driver.yaml "$2" "$1" "$3" "$4"
}
wait_job() {
  kc -n shop wait --for=condition=complete "job/$1" --timeout=300s >/dev/null || { kc -n shop logs "job/$1" --tail=5; fail "$flavor: job $1 did not complete"; }
}
save_truth() {  # dir pod...   Each pod's own counters.
  local dir="$1"; shift
  for pod in "$@"; do
    port="$(kc -n shop get pod "$pod" -o jsonpath='{.spec.containers[?(@.name=="app")].ports[0].containerPort}')"
    kc -n shop exec "$pod" -c app -- /infr-lab traffic get "http://127.0.0.1:$port/truth" > "$dir/truth-$pod.json"
  done
}
server_pods() { kc -n shop get pods -l 'app in (front,mid,back)' --field-selector=status.phase=Running -o jsonpath='{.items[*].metadata.name}'; }
# collect <dir> <driver job>...   Truth from live pods (plus any truth already saved), scope, records.
collect() {
  local dir="$1"; shift
  : > "$dir/drive.jsonl"
  for job in "$@"; do kc -n shop logs "job/$job" -c app | grep '^{' >> "$dir/drive.jsonl"; done
  sleep 3
  # shellcheck disable=SC2046
  save_truth "$dir" $(server_pods)
  truth_args=(); for f in "$dir"/truth-*.json; do truth_args+=(--truth-file "$f"); done
  "$ROOT/dist/infr-lab" traffic collect "${truth_args[@]}" --driver "$dir/drive.jsonl" --out "$dir/truth.json" >/dev/null
  kc -n shop get pods -o json > "$dir/pods-after.json"
  kc -n shop get svc -o json > "$dir/svc.json"
  # Pods seen at any point in the run, so a replaced replica keeps its identity.
  jq -n --slurpfile s "$dir/svc.json" '{
    instances: ([inputs.items[] | select(.status.podIP != null) | {service: .metadata.labels.app, instance: .metadata.name, ip: .status.podIP,
                 port: (.spec.containers | map(select(.name == "app"))[0].ports[0].containerPort // null), node: .spec.nodeName, uid: .metadata.uid}] | unique_by(.uid)),
    service_addrs: [$s[0].items[] | {service: .metadata.name, addr: {ip: .spec.clusterIP, port: .spec.ports[0].port}}]}' "$dir"/pods-*.json > "$dir/scope.json"
  kc -n infr delete ds infr-agent --wait=true >/dev/null
  for node in k3s-1 k3s-2; do vm_fetch "$node" /var/lib/infr-lab-agent/records.jsonl "$dir/records-$node.jsonl"; done
  jq -s '[.[] | select(.kind == "conn" and .role == "client" and (.event == "open" or .event == "existing"))]
    | {by_source: (group_by(.resolved_by) | map({(.[0].resolved_by // "none"): length}) | add)}' "$dir"/records-k3s-*.jsonl > "$dir/resolution.json"
  # The last stats record of each node, one entry per node.
  for node in k3s-1 k3s-2; do
    jq -s --arg node "$node" '[.[] | select(.kind == "stats")] | .[-1] | {node: $node, degraded, resolve_conflicts, kernel_dropped, output_dropped, probe_missed, probe_missed_by, rss_kb, bpf_map_bytes, l7_raw_events}' "$dir/records-$node.jsonl"
  done | jq -s . > "$dir/agent-stats.json"
  jq -e 'length == 2 and all(.[]; .kernel_dropped == 0 and .output_dropped == 0)' "$dir/agent-stats.json" >/dev/null \
    || fail "$flavor: an agent dropped events or wrote no stats: $(jq -c 'map({node, kernel_dropped, output_dropped})' "$dir/agent-stats.json")"
}
score() { "$ROOT/dist/infr-lab" score-edges --truth "$1/truth.json" --scope "$1/scope.json" --agent "$1/${2:-records}-k3s-1.jsonl" "$1/${2:-records}-k3s-2.jsonl" --out "$1/${3:-score}.json" >/dev/null; }
gate() {  # dir label
  jq -e '.service_precision >= 0.99 and .service_recall >= 0.99 and .pair_precision >= 0.99 and .pair_recall >= 0.99
         and .unresolved_server_share <= 0.01 and .unresolved_client_share <= 0.01 and .conn_wrong_backend == 0 and .conn_matched > 0
         and .conn_recall != null and .conn_recall >= 0.99
         and .conn_precision != null and .conn_precision >= 0.99' "$1/score.json" >/dev/null \
    || { jq -c . "$1/score.json" | cut -c1-900; fail "$flavor $2: edges do not meet the thresholds"; }
}

# 1. Main run.
out="$base/main"; mkdir -p "$out"
fresh_workloads
if [ "$flavor" = istio ]; then
  [ "$(kc -n shop get pods -o json | jq '[.items[] | select(([.spec.containers[].name] + [.spec.initContainers[]?.name]) | index("istio-proxy") | not)] | length')" -eq 0 ] \
    || invalid "a pod in shop has no istio-proxy sidecar"
fi
start_agents
run_job driver 60 50 16; wait_job driver
collect "$out" driver

# The truth has to show what the test is meant to exercise.
served() { jq --arg s "$1" '[.pairs[] | select(.server_instance | startswith($s + "-")) | .server_instance] | unique | length' "$out/truth.json"; }
[ "$(served mid)" -eq 2 ] && [ "$(served back)" -eq 2 ] || invalid "not every replica of mid and back served requests"
cross="$(jq -n --slurpfile t "$out/truth.json" --slurpfile sc "$out/scope.json" '
  ($sc[0].instances | map({(.instance): .node}) | add) as $node
  | [$t[0].pairs[] | select($node[.client_instance] != null and $node[.server_instance] != null and $node[.client_instance] != $node[.server_instance])] | length')"
[ "$cross" -ge 1 ] || invalid "no request crossed nodes"
score "$out"
echo "main: resolution $(jq -c .by_source "$out/resolution.json"), cross-node pairs $cross"

if [ "$flavor" = istio ]; then
  # Sidecars add hops. Report three things apart: every edge the agent saw, the edges left
  # after dropping hops that end on a loopback address, and what stayed unresolved. Nothing is gated.
  for node in k3s-1 k3s-2; do
    jq -c 'select(.kind != "conn" or ((.resolved // .remote).ip | startswith("127.") | not))' "$out/records-$node.jsonl" > "$out/records-nolocal-$node.jsonl"
  done
  score "$out" records-nolocal score-nolocal
  pick='{service_precision, service_recall, pair_precision, pair_recall, conn_matched, conn_wrong_backend, in_scope_conns, unresolved_server_share, unresolved_client_share, extra_service_edges, missing_service_edges}'
  by_comm="$(jq -s '[.[] | select(.kind == "conn" and .role == "client" and .event == "open")]
    | group_by(.comm) | map({(.[0].comm): {connections: length, to_loopback: (map(select((.resolved // .remote).ip | startswith("127."))) | length)}}) | add' "$out"/records-k3s-*.jsonl)"
  jq -n --slurpfile all "$out/score.json" --slurpfile nolocal "$out/score-nolocal.json" --slurpfile res "$out/resolution.json" \
    --arg versions "$(tr '\n' ' ' < "$base/versions")" --argjson by_comm "$by_comm" \
    "{versions: \$versions, all_edges: (\$all[0] | $pick), without_hops_to_loopback: (\$nolocal[0] | $pick),
      client_connections_by_process: \$by_comm, resolution: \$res[0].by_source}" > "$base/istio-edges.json"
  echo "REPORTED istio, all edges: $(jq -c '.all_edges | {service_precision, service_recall, extra_service_edges}' "$base/istio-edges.json")"
  echo "REPORTED istio, without hops to loopback: $(jq -c '.without_hops_to_loopback | {service_precision, service_recall, pair_precision, pair_recall, conn_wrong_backend, extra_service_edges, missing_service_edges}' "$base/istio-edges.json")"
  "$ROOT/lab/lib/manifest.sh" "$base" true
  exit 0
fi
gate "$out" main
want="conntrack"; [ "$flavor" = cilium ] && want="connect_arg"
jq -e --arg w "$want" '.by_source[$w] // 0 | . > 0' "$out/resolution.json" >/dev/null || fail "$flavor: no connection was resolved by $want"
if [ -n "$extra_args" ]; then
  # With request capture on, every service's request count must be within 2 percent of the truth.
  jq -e '.request_count_error_max != null and .request_count_error_max <= 0.02' "$out/score.json" >/dev/null \
    || { jq -c '.request_counts' "$out/score.json" | cut -c1-700; fail "$flavor main: request counts are off by more than 2 percent"; }
  echo "main: request counts $(jq -c '[.request_counts[] | "\(.service)/\(.role) \(.agent)/\(.truth)"]' "$out/score.json")"
fi
echo "PASS $flavor main"

# 2. Pre-existing: the driver and every kept-alive connection start before the agent.
out="$base/existing"; mkdir -p "$out"
fresh_workloads
run_job driver 40 50 16
sleep 12
start_agents
wait_job driver
collect "$out" driver
for node in k3s-1 k3s-2; do
  jq -c 'select(.kind != "conn" or .event == "existing")' "$out/records-$node.jsonl" > "$out/records-existing-$node.jsonl"
done
score "$out" records-existing
seed="$(vm_ssh k3s-1 'test -r /proc/net/nf_conntrack && echo yes || echo no')"
if [ "$flavor" = cilium ] || [ "$seed" = yes ]; then
  # Every connection in this run predates the agent, so recall is over that whole cohort.
  jq -e '.service_recall >= 0.99 and .service_precision >= 0.99 and .unresolved_server_share <= 0.01 and .conn_matched > 0 and .conn_wrong_backend == 0
         and .conn_recall != null and .conn_recall >= 0.99
         and .conn_precision != null and .conn_precision >= 0.99' "$out/score.json" >/dev/null \
    || { jq -c . "$out/score.json" | cut -c1-900; fail "$flavor existing: connections that predate the agent are not resolved"; }
  echo "PASS $flavor existing: resolution $(jq -c .by_source "$out/resolution.json")"
else
  echo "REPORTED $flavor existing: no conntrack seed on this kernel, unresolved share $(jq .unresolved_server_share "$out/score.json")"
fi

# 3 and 4. A burst of short-lived connections, and a replica replaced mid-run.
out="$base/churn"; mkdir -p "$out"
fresh_workloads
start_agents
run_job driver 50 50 16
sleep 10
victim="$(kc -n shop get pods -l app=back -o jsonpath='{.items[0].metadata.name}')"
kc -n shop get pods -o json > "$out/pods-before.json"
# Take the victim's own counters while it can still answer.
save_truth "$out" "$victim"
kc -n shop delete pod "$victim" --wait=true >/dev/null
kc -n shop rollout status deploy/back --timeout=120s >/dev/null
# 200 connections from one short-lived client, all opened within two seconds and closed when it exits.
run_job burst 2 100 200; wait_job burst
wait_job driver
collect "$out" driver burst
[ "$(jq '[.instances[] | select(.service == "back")] | length' "$out/scope.json")" -eq 3 ] || invalid "the replaced replica is not in scope"
score "$out"
jq -e '.service_precision >= 0.99 and .service_recall >= 0.99 and .unresolved_server_share <= 0.01 and .unresolved_client_share <= 0.01 and .conn_wrong_backend == 0 and .conn_matched >= 200
       and .conn_recall != null and .conn_recall >= 0.99
       and .conn_precision != null and .conn_precision >= 0.99' "$out/score.json" >/dev/null \
  || { jq -c . "$out/score.json" | cut -c1-900; fail "$flavor churn: edges do not meet the thresholds"; }
echo "PASS $flavor churn: $(jq -c '{conn_matched, conn_wrong_backend, conn_recall, in_scope_conns, pair_precision, pair_recall}' "$out/score.json")"

"$ROOT/lab/lib/manifest.sh" "$base" true
echo "PASS $flavor"
