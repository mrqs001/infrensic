#!/usr/bin/env bash
# Connection edges on a plain host: seven cases against ground truth.
# usage: edges.sh <vm>
set -euo pipefail
. "$(dirname "$0")/lib.sh"
vm="${1:?usage: edges.sh <vm>}"
ensure_vm "$vm"; push_build "$vm"
ip="$(lab_ip "$vm")"
out="$ROOT/lab/runs/edges/$vm"
rm -rf "$out"; mkdir -p "$out"
lab="/usr/local/bin/infr-lab"
score() { "$ROOT/dist/infr-lab" score-edges --truth "$1/truth.json" --scope "$1/scope.json" --agent "$1/records.jsonl" --out "$1/score.json" >/dev/null; }
check() { jq -e "$2" "$1" >/dev/null || { echo "  $(jq -c . "$1" | cut -c1-600)"; fail "$3"; }; }

scope_json() {  # extra instances as JSON objects
  jq -n --arg ip "$ip" --argjson extra "${1:-[]}" '{
    instances: ([
      {service: "driver", instance: "driver-1", ip: $ip, port: null},
      {service: "front", instance: "front-1", ip: $ip, port: 7001},
      {service: "mid", instance: "mid-1", ip: $ip, port: 7002},
      {service: "back", instance: "back-1", ip: $ip, port: 7003}] + $extra),
    service_addrs: []}'
}
collect() {  # $1 case dir, $2 driver name
  vm_ssh "$vm" "$lab traffic collect --service http://$ip:7001 --service http://$ip:7002 --service http://$ip:7003 --driver /root/drive.jsonl --driver-name $2 --out /root/truth.json >/dev/null"
  vm_fetch "$vm" /root/truth.json "$1/truth.json"
  vm_fetch "$vm" "$AGENT_STATE/records.jsonl" "$1/records.jsonl"
}

# 1. Chain: driver -> front -> mid -> back, all started after the agent.
c="$out/chain"; mkdir -p "$c"; scope_json > "$c/scope.json"
start_chain "$vm"; agent_start "$vm"
vm_ssh "$vm" "systemd-run -q --wait --unit=driver $lab traffic drive --name driver --instance driver-1 --target http://$ip:7001 --rate 50 --duration 10 --out /root/drive.jsonl"
agent_stop "$vm"; collect "$c" driver; score "$c"
check "$c/score.json" '.service_precision == 1 and .service_recall == 1 and .pair_precision == 1 and .pair_recall == 1' "chain: edges do not match truth"
check "$c/score.json" '.unresolved_server_share == 0 and .unresolved_client_share == 0 and .conn_wrong_backend == 0 and .conn_matched > 0' "chain: unresolved or misattributed connections"
check "$c/score.json" '.conn_recall != null and .conn_recall >= 0.99' "chain: the agent did not report every connection the servers saw"
check "$c/score.json" '.conn_precision != null and .conn_precision >= 0.99' "chain: the agent reported connections the servers never saw, or reported one twice"
[ "$(jq -c 'select(.kind == "conn" and .event == "failed")' "$c/records.jsonl" | wc -l)" -eq 0 ] || fail "chain: a successful non-blocking connect was reported as failed"
# A plain host does no NAT, so the conntrack entries in `degraded` are expected. An `edges:` entry is not.
[ "$(jq -c 'select(.kind == "stats")' "$c/records.jsonl" | tail -1 | jq '[.degraded[] | select(startswith("edges:"))] | length')" -eq 0 ] || fail "chain: the edge programs did not load"
echo "PASS chain"

# 2. Pre-existing: every connection is open before the agent starts and stays open.
c="$out/existing"; mkdir -p "$c"; scope_json > "$c/scope.json"
start_chain "$vm"
vm_ssh "$vm" "systemd-run -q --unit=driver $lab traffic drive --name driver --instance driver-1 --target http://$ip:7001 --rate 20 --duration 12 --out /root/drive.jsonl; sleep 3"
agent_start "$vm"
vm_ssh "$vm" 'while systemctl is-active -q driver; do sleep 0.5; done'
agent_stop "$vm"; collect "$c" driver
# Keep only what the agent learned from connections that were already there.
jq -c 'select(.kind != "conn" or .event == "existing")' "$c/records.jsonl" > "$c/records.existing.jsonl"
"$ROOT/dist/infr-lab" score-edges --truth "$c/truth.json" --scope "$c/scope.json" --agent "$c/records.existing.jsonl" --out "$c/score.json" >/dev/null
check "$c/score.json" '.service_recall == 1 and .service_precision == 1' "existing: edges that predate the agent are missing"
check "$c/score.json" '.conn_matched > 0 and .conn_wrong_backend == 0' "existing: a connection that predates the agent is attributed to the wrong instance"
check "$c/score.json" '.conn_recall != null and .conn_recall >= 0.99' "existing: connections that predate the agent are missing"
check "$c/score.json" '.conn_precision != null and .conn_precision >= 0.99' "existing: a connection that predates the agent is reported twice, or was never made"
echo "PASS existing"

# 3. Short-lived: 200 one-shot clients, each gone within milliseconds.
c="$out/short-lived"; mkdir -p "$c"
start_chain "$vm"; agent_start "$vm"
vm_ssh "$vm" "for i in \$(seq 200); do curl -s -o /dev/null http://$ip:7001/truth; done"
agent_stop "$vm"; vm_fetch "$vm" "$AGENT_STATE/records.jsonl" "$c/records.jsonl"
opens="$(jq -c 'select(.kind == "conn" and .role == "client" and .event == "open" and .comm == "curl" and .remote.port == 7001)' "$c/records.jsonl" | wc -l)"
[ "$opens" -eq 200 ] || fail "short-lived: $opens client opens from curl, expected 200"
named="$(jq -s '([.[] | select(.kind == "service" and .name == "curl") | .instance] | unique) as $known
  | [.[] | select(.kind == "conn" and .role == "client" and .event == "open" and .comm == "curl") | .instance] | unique | map(select(. as $i | $known | index($i))) | length' "$c/records.jsonl")"
[ "$named" -eq 200 ] || fail "short-lived: only $named of 200 curl processes have a service record"
# Every one of those connections has closed by now. A close names the same two endpoints as its open.
# Opens and closes are compared as two lists, so a close reported twice cannot stand in for one that is missing.
unpaired="$(jq -s 'def ends(e): [.[] | select(.kind == "conn" and .role == "client" and .event == e and .comm == "curl") | [.sock_id, .local, .remote]] | sort;
  (ends("open")) as $opens | (ends("close")) as $closes | if $opens == $closes then 0 else ([$opens - $closes, $closes - $opens] | map(length) | add) + (($opens | length) - ($closes | length) | fabs) end' "$c/records.jsonl")"
[ "$unpaired" = 0 ] || fail "short-lived: opens and closes do not pair up: $unpaired differ"
echo "PASS short-lived"

# 4. Failed connect: one non-blocking and one blocking attempt to a closed port.
c="$out/failed-connect"; mkdir -p "$c"
agent_start "$vm"
vm_ssh "$vm" "curl -s --max-time 2 -o /dev/null http://$ip:7099/ ; timeout 2 bash -c 'exec 3<>/dev/tcp/$ip/7099' 2>/dev/null; true"
agent_stop "$vm"; vm_fetch "$vm" "$AGENT_STATE/records.jsonl" "$c/records.jsonl"
failed="$(jq -c 'select(.kind == "conn" and .event == "failed" and .remote.port == 7099)' "$c/records.jsonl" | wc -l)"
opened="$(jq -c 'select(.kind == "conn" and .event == "open" and .remote.port == 7099)' "$c/records.jsonl" | wc -l)"
[ "$failed" -eq 2 ] && [ "$opened" -eq 0 ] || fail "failed-connect: $failed failed and $opened open records for the closed port, expected 2 and 0"
echo "PASS failed-connect"

# 5. Client only: a process that listens on nothing still gets an identity and an edge.
c="$out/client-only"; mkdir -p "$c"
scope_json "[{\"service\": \"worker\", \"instance\": \"worker-1\", \"ip\": \"$ip\", \"port\": null}]" > "$c/scope.json"
start_chain "$vm"; agent_start "$vm"
vm_ssh "$vm" "systemd-run -q --wait --unit=worker $lab traffic drive --name worker --instance worker-1 --target http://$ip:7003 --rate 20 --duration 2 --out /root/drive.jsonl"
agent_stop "$vm"; collect "$c" worker; score "$c"
[ "$(jq -c 'select(.kind == "service" and .name == "worker" and (.listen | length) == 0)' "$c/records.jsonl" | wc -l)" -ge 1 ] || fail "client-only: no service record for the worker"
check "$c/score.json" '.service_precision == 1 and .service_recall == 1 and .unresolved_client_share == 0' "client-only: the worker -> back edge is missing"
echo "PASS client-only"

# 6. Denied: without privileges the agent says so and keeps running.
c="$out/denied"; mkdir -p "$c"
vm_ssh "$vm" 'rm -rf /tmp/infr-denied; install -d -o nobody /tmp/infr-denied; runuser -u nobody -- /usr/local/bin/infr-agent run --out /tmp/infr-denied --exit-after-s 4' || fail "denied: the agent exited non-zero without privileges"
vm_fetch "$vm" /tmp/infr-denied/records.jsonl "$c/records.jsonl"
jq -c 'select(.kind == "stats")' "$c/records.jsonl" | tail -1 | jq -e '.degraded | map(startswith("edges:")) | any' >/dev/null || fail "denied: no edges entry in degraded"
echo "PASS denied"

# 7. Repeated polling: with eBPF off, an idle connection is reported once however often /proc is read.
c="$out/polling"; mkdir -p "$c"
start_chain "$vm"
vm_ssh "$vm" "systemd-run -q --unit=holder bash -c 'exec 3<>/dev/tcp/$ip/7003; sleep 14'; sleep 1;
  rm -rf $AGENT_STATE; INFR_NO_BPF=1 /usr/local/bin/infr-agent run --out $AGENT_STATE --scan-interval-s 2 --exit-after-s 9; systemctl stop holder 2>/dev/null; true"
vm_fetch "$vm" "$AGENT_STATE/records.jsonl" "$c/records.jsonl"
held="$(jq -c 'select(.kind == "conn" and .event == "existing" and .role == "client" and .remote.port == 7003)' "$c/records.jsonl" | wc -l)"
scans="$(jq -c 'select(.kind == "service" and .name == "back")' "$c/records.jsonl" | wc -l)"
[ "$held" -eq 1 ] || fail "polling: the idle connection was reported $held times, expected once"
[ "$scans" -ge 3 ] || fail "polling: only $scans scans happened"
echo "PASS polling"

stop_chain "$vm"
"$ROOT/lab/lib/manifest.sh" "$out" true
echo "PASS edges $vm ($(cat "$STATE/vms/$vm/uname"))"
