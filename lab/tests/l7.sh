#!/usr/bin/env bash
# Gate G2: the Rust agent counts HTTP and PostgreSQL requests correctly, on the same scored
# workload that the released OBI binary is given on the same guest.
# usage: l7.sh <vm> [requests] [rate]
set -euo pipefail
. "$(dirname "$0")/lib.sh"
vm="${1:?usage: l7.sh <vm> [requests] [rate]}"
requests="${2:-60000}"; rate="${3:-1000}"
ensure_vm "$vm"; push_build "$vm"
pg=yes; ensure_postgres "$vm" || pg=no
ip="$(lab_ip "$vm")"
lab=/usr/local/bin/infr-lab
duration="$(awk -v n="$requests" -v r="$rate" 'BEGIN { printf "%.3f", n / r }')"
out="$ROOT/lab/runs/l7/$vm"; rm -rf "$out"; mkdir -p "$out/rust" "$out/native"

# The scored workload, identical for both implementations.
workload() {
  vm_ssh "$vm" "systemd-run -q --wait --unit=driver $lab traffic drive --name driver --instance driver-1 --target http://$ip:7001 --rate $rate --duration $duration --conns 8 --out /root/drive.jsonl"
  [ "$pg" = yes ] && psql_workload "$vm"
  sleep 3
}
collect_truth() {
  vm_ssh "$vm" "$lab traffic collect --service http://$ip:7001 --service http://$ip:7002 --service http://$ip:7003 --driver /root/drive.jsonl --out /root/truth.json >/dev/null"
  vm_fetch "$vm" /root/truth.json "$1/truth.json"
  vm_fetch "$vm" /root/drive.jsonl "$1/drive.jsonl"
}

# --- The Rust agent.
start_chain "$vm"; agent_start "$vm" --l7
workload
agent_stop "$vm"; collect_truth "$out/rust"
vm_fetch "$vm" "$AGENT_STATE/records.jsonl" "$out/rust/records.jsonl"
jq -n --arg ip "$ip" '{instances: [
    {service: "driver", instance: "driver-1", ip: $ip, port: null}, {service: "front", instance: "front-1", ip: $ip, port: 7001},
    {service: "mid", instance: "mid-1", ip: $ip, port: 7002}, {service: "back", instance: "back-1", ip: $ip, port: 7003}], service_addrs: []}' > "$out/rust/scope.json"
"$ROOT/dist/infr-lab" score-edges --truth "$out/rust/truth.json" --scope "$out/rust/scope.json" --agent "$out/rust/records.jsonl" --out "$out/rust/score.json" >/dev/null
jq -s '[.[] | select(.kind == "request" and .proto == "http1")] | group_by([.local.port, .remote.port, .role, .status])
  | map({role: .[0].role, server_port: (if .[0].role == "server" then .[0].local.port else .[0].remote.port end), status: .[0].status, count: length})
  | group_by([.role, .server_port, .status]) | map({role: .[0].role, server_port: .[0].server_port, status: .[0].status, count: (map(.count) | add)})' "$out/rust/records.jsonl" > "$out/rust/http.json"
jq -s '[.[] | select(.kind == "request" and .proto == "postgres")] | group_by([.role, .status]) | map({role: .[0].role, status: .[0].status, count: length})' "$out/rust/records.jsonl" > "$out/rust/postgres.json"
jq -s '[.[] | select(.kind == "stats")] | .[-1] | {l7_raw_events, kernel_dropped, output_dropped, degraded, rss_kb, cpu_ms_total}' "$out/rust/records.jsonl" > "$out/rust/stats.json"

# --- The released OBI binary, same guest, same traffic.
vm_ssh "$vm" 'test -x /opt/obi/obi' || "$TESTS_DIR/obi_native.sh" "$vm" 20 20 >/dev/null
start_chain "$vm"
vm_ssh "$vm" "pkill -x obi 2>/dev/null; sleep 0.5
  (OTEL_EBPF_OPEN_PORT=7001-7003,5432 OTEL_EBPF_TRACE_PRINTER=json OTEL_EBPF_BPF_CONTEXT_PROPAGATION=disabled /opt/obi/obi > /root/obi-native.jsonl 2> /root/obi-native.err &)
  sleep 10"
workload
sleep 5
vm_ssh "$vm" 'pkill -x obi; sleep 1; true'
collect_truth "$out/native"
vm_ssh "$vm" "grep '^\\[' /root/obi-native.jsonl | gzip -c" | gunzip -c | jq -c '.[] | select(.type != "ProcessAlive") | {type, kind, hostPort, status: (.attributes["http.response.status_code"] // .status // null), err: (.attributes["error.type"] // null)}' > "$out/native/spans.jsonl"
jq -s 'group_by([.type, .kind, .hostPort]) | map({type: .[0].type, kind: .[0].kind, server_port: .[0].hostPort, count: length})' "$out/native/spans.jsonl" > "$out/native/spans-summary.json"
stop_chain "$vm"

# --- Side by side, and the gate on the Rust numbers.
truth_requests="$(jq '[.edges[] | select(.server == "front")][0].requests' "$out/rust/truth.json")"
jq -n --slurpfile score "$out/rust/score.json" --slurpfile http "$out/rust/http.json" --slurpfile pg "$out/rust/postgres.json" \
  --slurpfile stats "$out/rust/stats.json" --slurpfile native "$out/native/spans-summary.json" \
  --arg vm "$vm" --arg kernel "$(cat "$STATE/vms/$vm/uname")" --argjson requests "$requests" --argjson rate "$rate" \
  --argjson driven "$(wc -l < "$out/rust/drive.jsonl")" --argjson failed "$(jq -s '[.[] | select(.timed_out or .status < 200 or .status >= 400)] | length' "$out/rust/drive.jsonl")" \
  '{vm: $vm, kernel: $kernel, requests: $requests, rate: $rate, driver: {sent: $driven, failed: $failed},
    rust: {http_by_service_and_role: $score[0].request_counts, http_error_max: $score[0].request_count_error_max, http: $http[0], postgres: $pg[0], agent: $stats[0]},
    native_obi: {spans: $native[0]}}' > "$out/comparison.json"

echo "driver: sent $(jq .driver.sent "$out/comparison.json"), failed $(jq .driver.failed "$out/comparison.json") (truth: front served $truth_requests)"
echo "rust http:    $(jq -c '[.rust.http_by_service_and_role[] | "\(.service)/\(.role) \(.agent)/\(.truth)"]' "$out/comparison.json")"
echo "native spans: $(jq -c '[.native_obi.spans[] | "\(.type)/\(.kind | sub("SPAN_KIND_"; "")):\(.server_port) \(.count)"]' "$out/comparison.json")"
echo "rust pg:      $(jq -c .rust.postgres "$out/comparison.json")"
jq -e '.rust.agent.degraded | map(select(startswith("edges:") or startswith("l7: loading") or startswith("l7: opening") or startswith("l7: attaching"))) | length == 0' "$out/comparison.json" >/dev/null \
  || fail "$vm: the agent ran degraded: $(jq -c .rust.agent.degraded "$out/comparison.json")"
# Events the decoders rejected are counted and kept, and must stay under one in a thousand. Runs so far
# gave 9 to 44 in 360,000, all with an event type of zero. That is far below the 2 percent count gate.
undecoded="$(jq -r '.rust.agent.degraded[] | select(startswith("l7:")) | capture("l7: (?<n>[0-9]+) events").n' "$out/comparison.json" | head -1)"; undecoded="${undecoded:-0}"
vm_ssh "$vm" "tar -C $AGENT_STATE -cf - undecoded 2>/dev/null || true" | tar -C "$out/rust" -xf - 2>/dev/null || true
echo "undecoded events: $undecoded of $(jq .rust.agent.l7_raw_events "$out/comparison.json")"
[ "$((undecoded * 1000))" -le "$(jq .rust.agent.l7_raw_events "$out/comparison.json")" ] || fail "$vm: $undecoded events could not be decoded"
[ "$(jq '.native_obi.spans | length' "$out/comparison.json")" -gt 0 ] || fail "$vm: the native OBI control produced no spans, so there is nothing to compare with"
jq -e '.rust.http_error_max != null and .rust.http_error_max <= 0.02' "$out/comparison.json" >/dev/null || fail "$vm: HTTP request counts are off by more than 2 percent"
# Every request in this workload was answered 200. Status 0 means the request was seen and its
# response was not, which is an observation gap. It is reported, and gated with the same 2 percent.
other="$(jq '[.rust.http[] | select(.status != 200) | .count] | add // 0' "$out/comparison.json")"
total="$(jq '[.rust.http[].count] | add // 0' "$out/comparison.json")"
[ "$total" -gt 0 ] || fail "$vm: the agent produced no HTTP request records at all"
echo "http status: $other of $total records are not 200: $(jq -c '[.rust.http[] | select(.status != 200) | "\(.role):\(.server_port) status \(.status) x\(.count)"]' "$out/comparison.json")"
[ "$((other * 50))" -le "$total" ] || fail "$vm: HTTP status split is off by more than 2 percent"
if [ "$pg" = no ]; then
  echo "postgres: not tested on $vm, which has no apt for the lab's PostgreSQL setup"
  "$ROOT/lab/lib/manifest.sh" "$out" true
  echo "PASS G2 http-only $vm ($(cat "$STATE/vms/$vm/uname"))"
  exit 0
fi
jq -e '(.rust.postgres | map(select(.role == "server" and .status == 0)) | map(.count) | add) == 40
   and (.rust.postgres | map(select(.role == "server" and .status == 1)) | map(.count) | add) == 10
   and (.rust.postgres | map(select(.role == "client" and .status == 0)) | map(.count) | add) == 40
   and (.rust.postgres | map(select(.role == "client" and .status == 1)) | map(.count) | add) == 10' "$out/comparison.json" >/dev/null \
  || fail "$vm: PostgreSQL counts are not 40 ok and 10 errors on each side"
"$ROOT/lab/lib/manifest.sh" "$out" true
echo "PASS G2 $vm ($(cat "$STATE/vms/$vm/uname"))"
