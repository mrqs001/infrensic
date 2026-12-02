#!/usr/bin/env bash
# What the agent costs: memory and CPU when idle and under load, and what it does to the workload.
# usage: footprint.sh      Environment: INFR_FOOTPRINT_RATE (5000), _LOAD_S (300), _IDLE_S (600), _ROUNDS (3)
set -euo pipefail
. "$(dirname "$0")/lib.sh"
vm=bench
rate="${INFR_FOOTPRINT_RATE:-5000}"; load_s="${INFR_FOOTPRINT_LOAD_S:-300}"; idle_s="${INFR_FOOTPRINT_IDLE_S:-600}"; rounds="${INFR_FOOTPRINT_ROUNDS:-3}"
ensure_vm "$vm"; push_build "$vm"
ip="$(lab_ip "$vm")"; lab=/usr/local/bin/infr-lab
out="$ROOT/lab/runs/footprint"; rm -rf "$out"; mkdir -p "$out"
start_chain "$vm"

# Idle: services up, no driver.
agent_start "$vm" --l7
sleep "$idle_s"
agent_stop "$vm"
fetch_stats "$vm" "$out/idle.jsonl"
agent_summary "$out/idle.jsonl" > "$out/idle.json"

# Load: the same traffic with the agent off and on, alternating, so drift affects both alike.
load() {  # label
  read -r b1 t1 <<<"$(guest_cpu "$vm")"
  # A fresh file per round, and a driver that failed stops the test: the summary must never be of an earlier round.
  vm_ssh "$vm" "rm -f /root/drive-$1.jsonl; systemctl reset-failed driver 2>/dev/null
    systemd-run -q --wait --unit=driver $lab traffic drive --name driver --instance driver-1 --target http://$ip:7001 --rate $rate --duration $load_s --conns 32 --out /root/drive-$1.jsonl >/dev/null \
      && $lab traffic summarize /root/drive-$1.jsonl && rm -f /root/drive-$1.jsonl" > "$out/$1.drive.json" || fail "footprint: the driver failed in round $1"
  jq -e --argjson n "$((rate * load_s))" '.sent >= 0.99 * $n' "$out/$1.drive.json" >/dev/null || fail "footprint: round $1 sent $(jq .sent "$out/$1.drive.json") of $((rate * load_s)) requests"
  read -r b2 t2 <<<"$(guest_cpu "$vm")"
  jq --argjson cpu "$(cpu_pct "$b1" "$t1" "$b2" "$t2")" '. + {guest_cpu_pct: $cpu}' "$out/$1.drive.json" > "$out/$1.json"
}
for i in $(seq "$rounds"); do
  load "off-$i"
  agent_start "$vm" --l7
  load "on-$i"
  agent_stop "$vm"
  fetch_stats "$vm" "$out/on-$i.records.jsonl"
  agent_summary "$out/on-$i.records.jsonl" > "$out/on-$i.agent.json"
  echo "round $i: off $(jq -c '{achieved_rps, p50_ms, p99_ms, guest_cpu_pct, failed}' "$out/off-$i.json")"
  echo "round $i: on  $(jq -c '{achieved_rps, p50_ms, p99_ms, guest_cpu_pct, failed}' "$out/on-$i.json") agent $(jq -c '{rss_kb, cpu_pct, kernel_dropped}' "$out/on-$i.agent.json")"
done
stop_chain "$vm"

median='def median: sort | .[(length - 1) / 2 | floor];'
jq -n "$median"' 
  [inputs] as $all
  | ($all | map(select(.label | startswith("off")))) as $off | ($all | map(select(.label | startswith("on")))) as $on
  | {achieved_rps_off: ($off | map(.achieved_rps) | median), achieved_rps_on: ($on | map(.achieved_rps) | median),
     guest_cpu_pct_off: ($off | map(.guest_cpu_pct) | median), guest_cpu_pct_on: ($on | map(.guest_cpu_pct) | median),
     p50_ms_off: ($off | map(.p50_ms) | median), p50_ms_on: ($on | map(.p50_ms) | median),
     p99_ms_off: ($off | map(.p99_ms) | median), p99_ms_on: ($on | map(.p99_ms) | median),
     failed_off: ($off | map(.failed) | add), failed_on: ($on | map(.failed) | add)}' \
  <(for f in $(for i in $(seq "$rounds"); do echo "$out/off-$i.json" "$out/on-$i.json"; done); do jq --arg l "$(basename "$f" .json)" '. + {label: $l}' "$f"; done) > "$out/load.json"
jq -n "$median"' [inputs] | {load_rss_kb: (map(.rss_kb) | max), load_cpu_pct: (map(.cpu_pct) | median),
     load_kernel_dropped: (map(.kernel_dropped) | max), load_queue_dropped: (map(.queue_dropped) | max), load_output_dropped: (map(.output_dropped) | max)}' "$out"/on-*.agent.json > "$out/load-agent.json"
jq -n --slurpfile idle "$out/idle.json" --slurpfile load "$out/load.json" --slurpfile agent "$out/load-agent.json" \
  --arg kernel "$(cat "$STATE/vms/$vm/uname")" --argjson rate "$rate" --argjson load_s "$load_s" --argjson idle_s "$idle_s" --argjson rounds "$rounds" \
  '{guest: {kernel: $kernel, cpus: 4, mem_mb: 4096}, offered_rps: $rate, load_seconds: $load_s, idle_seconds: $idle_s, rounds: $rounds, l7: true,
    idle_rss_kb: $idle[0].rss_kb, idle_cpu_pct: $idle[0].cpu_pct, bpf_map_bytes: $idle[0].bpf_map_bytes} + $agent[0] + $load[0]' > "$out/footprint.json"
"$ROOT/lab/lib/manifest.sh" "$out" true
jq -c . "$out/footprint.json"
# jq sorts null below every number, so each value is checked for presence before it is compared.
jq -e '([.idle_rss_kb, .idle_cpu_pct, .load_rss_kb, .load_cpu_pct, .load_kernel_dropped, .bpf_map_bytes] | all(. != null))
       and .idle_rss_kb < 102400 and .idle_cpu_pct < 1.0 and .load_rss_kb < 102400' "$out/footprint.json" >/dev/null || fail "footprint: memory or idle CPU target missed, or a measurement is missing"
for f in "$out/idle.json" "$out"/on-*.agent.json; do
  jq -e '.degraded != null and (.degraded | map(select(startswith("l7:") and (contains("could not be decoded") | not) or startswith("edges:"))) | length == 0)' "$f" >/dev/null \
    || fail "footprint: the agent ran degraded in $(basename "$f"), so this is not the footprint of the full agent: $(jq -c .degraded "$f")"
done
jq -e --argjson r "$rate" '.achieved_rps_off >= 0.95 * $r' "$out/footprint.json" >/dev/null \
  || fail "footprint: the driver reached only $(jq .achieved_rps_off "$out/footprint.json") of $rate requests per second without the agent, so the load numbers are invalid. Lower INFR_FOOTPRINT_RATE."
# At a rate the guest carries with room to spare, the agent must keep up: nothing may be dropped.
jq -e '.load_kernel_dropped != null and (.load_kernel_dropped + .load_queue_dropped + .load_output_dropped) == 0' "$out/footprint.json" >/dev/null \
  || fail "footprint: the agent dropped events at a sustainable rate: $(jq -c '{load_kernel_dropped, load_queue_dropped, load_output_dropped}' "$out/footprint.json")"
echo "PASS footprint"
