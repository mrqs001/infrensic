#!/usr/bin/env bash
# Agents send to infr-server on this machine, and the lab's gates are
# checked against what the server stored and what its API answers.
#   1. The mixed-host gate, through the server.
#   2. An answer by K is the same after more records have arrived.
#   3. The server dies between storing a batch and acknowledging it and is started again, and
#      ClickHouse is stopped and started, while an agent sends. Every record the agent wrote
#      arrives once, in order, with no gap, and each outage was felt.
#   4. The two-node Kubernetes connection gate, through the server.
# usage: v2_server.sh [vm]     The guest defaults to `noble`. Skip the Kubernetes part with NO_K8S=1.
set -euo pipefail
. "$(dirname "$0")/lib.sh"
vm="${1:-noble}"
export INFR_SERVER=1
out="$ROOT/lab/runs/server/gate"; rm -rf "$out"; mkdir -p "$out"
serve="$ROOT/lab/server/serve.sh"
state=/var/lib/infr-observe
"$ROOT/lab/server/up.sh" >/dev/null
"$serve" start

"$ROOT/lab/tests/mixed_host.sh" "$vm" | tail -1

# 2. The answer the mixed gate got, asked again by its K, after the same agent has sent more.
first="$(api /v1/graph)"
k="$(jq .k <<<"$first")"; at="$(jq .at <<<"$first")"
jq -S .graph <<<"$first" > "$out/by-k-first.json"
vm_ssh "$vm" "/usr/local/bin/infr-agent observe --out $state --scan-interval-s 2 --exit-after-s 6 $(agent_server_args) 2>/dev/null"
fetch_records "$vm" "$state" "$out/after.jsonl"
now="$(api /v1/graph)"
[ "$(jq .k <<<"$now")" -gt "$k" ] || fail "server: no more records arrived, so the answer by K was not tested"
api "/v1/graph?at=$at&k=$k" | jq -S .graph > "$out/by-k-again.json"
cmp -s "$out/by-k-first.json" "$out/by-k-again.json" || fail "server: the answer by K $k changed after more records arrived"
echo "PASS by K: the answer at K $k is the same with the log at K $(jq .k <<<"$now")"

# 3. Faults while an agent sends. The server is told to die after storing its third batch and
# before acknowledging it, about 6 s in, and is started again at 12 s. At 20 s ClickHouse
# stops, and starts again at 28 s. The agent stops at 36 s.
server_case; server_enrol "$vm"
"$serve" stop; "$serve" start --crash-after-inserts 3
vm_ssh "$vm" "systemctl stop infr-observe 2>/dev/null; systemctl reset-failed infr-observe 2>/dev/null; rm -rf $state
  systemd-run -q --unit=infr-observe /usr/local/bin/infr-agent observe --out $state --scan-interval-s 1 --checkpoint-interval-s 10 $(agent_server_args)"
began="$(date +%s)"
at_s() { local wait=$(( $1 - ($(date +%s) - began) )); [ "$wait" -le 0 ] || sleep "$wait"; }
at_s 12
"$serve" status | grep -q 'not running' || fail "server: the server did not die where it was told to"
grep -q 'dying between storing a batch and acknowledging it' "$ROOT/lab/runs/server/infr-server.log" || fail "server: the server died, and not between storing and acknowledging"
"$serve" start
at_s 20; docker stop -t 0 infr-server-clickhouse >/dev/null
at_s 28; docker start infr-server-clickhouse >/dev/null
at_s 36; vm_ssh "$vm" 'systemctl stop infr-observe'
fetch_records "$vm" "$state" "$out/faults.jsonl"
vm_fetch "$vm" "$state/stats-v2.jsonl" "$out/faults-stats.jsonl"
failures="$(jq -s '.[-1].send_failures' "$out/faults-stats.jsonl")"
# Stats lines come every 10 s of the agent's run: by the first, the dead server was felt; after the second, the stopped ClickHouse.
[ "$(jq -s '.[0].send_failures' "$out/faults-stats.jsonl")" -gt 0 ] || fail "server: the agent did not feel the dead server"
[ "$failures" -gt "$(jq -s '.[1].send_failures' "$out/faults-stats.jsonl")" ] || fail "server: the agent did not feel the stopped ClickHouse"
# Every record the agent says it wrote is stored: its own count, not the server's.
[ "$(jq -s '.[-1].records' "$out/faults-stats.jsonl")" = "$(wc -l < "$out/faults.jsonl")" ] || fail "server: the agent wrote $(jq -s '.[-1].records' "$out/faults-stats.jsonl") records and the server holds $(wc -l < "$out/faults.jsonl")"
[ "$(jq -s '[.[].seq] == [range(0; length)]' "$out/faults.jsonl")" = true ] || fail "server: after the faults the stored sequence numbers have a hole or a repeat"
[ "$(jq -s '[.[] | select(.kind == "gap")] | length' "$out/faults.jsonl")" = 0 ] || fail "server: the agent dropped records during the faults"
[ "$(jq -s -r '.[-1].kind' "$out/faults.jsonl")" = stopped ] || fail "server: the last stored record is not the agent's stop"
[ "$(jq -s '[.[].epoch] | unique | length' "$out/faults.jsonl")" = 1 ] || fail "server: the run's records are under more than one epoch"
"$ROOT/dist/infr-graph" show "$SERVER_API" > "$out/faults-graph.json"
[ "$(jq -r '.producers[0].coverage' "$out/faults-graph.json")" = Yes ] || fail "server: coverage after the faults is $(jq -c '.producers[0].coverage' "$out/faults-graph.json")"
records="$(wc -l < "$out/faults.jsonl")"
echo "PASS faults: $records records, all the agent wrote, each stored once and in order, through a server that died between storing and acknowledging and a stopped ClickHouse ($failures failed sendings)"

if [ "${NO_K8S:-0}" != 1 ]; then
  "$ROOT/lab/tests/v2_k8s_edges.sh" | grep -E '^(PASS|FAIL)'
fi
echo "PASS v2_server $vm"
