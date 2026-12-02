#!/usr/bin/env bash
# What happens when the agent cannot keep up: it must drop and count, stay small, and not hurt the workload.
# usage: overload.sh      Environment: INFR_OVERLOAD_RATE (20000), INFR_OVERLOAD_S (120)
set -euo pipefail
. "$(dirname "$0")/lib.sh"
vm=bench
rate="${INFR_OVERLOAD_RATE:-20000}"; secs="${INFR_OVERLOAD_S:-120}"
ensure_vm "$vm"; push_build "$vm"
ip="$(lab_ip "$vm")"; lab=/usr/local/bin/infr-lab
out="$ROOT/lab/runs/overload"; rm -rf "$out"; mkdir -p "$out"
# Whatever an earlier, interrupted run left behind is stopped first, and whatever this run starts is
# stopped when it ends, however it ends. A baseline measured beside a forgotten agent is no baseline.
quiet() { vm_ssh "$vm" 'systemctl stop infr-agent obi-native driver 2>/dev/null; systemctl reset-failed infr-agent obi-native driver 2>/dev/null; true'; }
quiet; trap quiet EXIT
vm_ssh "$vm" '! systemctl is-active -q infr-agent && ! systemctl is-active -q obi-native' || fail "overload: an agent is still running before the baseline"
start_chain "$vm"
# A fresh file per run, and a driver that failed stops the test: the summary must never be of an earlier run.
drive() {  # label
  vm_ssh "$vm" "rm -f /root/drive-$1.jsonl; systemctl reset-failed driver 2>/dev/null
    systemd-run -q --wait --unit=driver $lab traffic drive --name driver --instance driver-1 --target http://$ip:7001 --rate $rate --duration $secs --conns 64 --out /root/drive-$1.jsonl >/dev/null \
      && $lab traffic summarize /root/drive-$1.jsonl && rm -f /root/drive-$1.jsonl" > "$out/$1.json" || fail "overload: the driver failed in run $1"
  jq -e --argjson n "$((rate * secs))" '.sent >= 0.99 * $n' "$out/$1.json" >/dev/null || fail "overload: run $1 sent $(jq .sent "$out/$1.json") of $((rate * secs)) requests"
}

drive without-agent
# The quota throttles the agent's own user space. Probe work runs in the workload's context and is not bounded by it.
# Memory: eBPF map memory is charged to the agent's cgroup. With request capture on, OBI's maps
# alone hold about 204 MB, so a 150 MB limit makes the kernel refuse to create them. 400 MB lets
# the programs load, and the test then checks the agent's own memory stays small.
AGENT_PROPS="-p CPUQuota=5% -p MemoryMax=400M" agent_start "$vm" --l7
load_from="$(vm_ssh "$vm" 'date +%s%N')"
drive with-agent
load_to="$(vm_ssh "$vm" 'date +%s%N')"
state="$(vm_ssh "$vm" 'systemctl is-active infr-agent; systemctl show infr-agent -p Result --value; systemctl show infr-agent -p MemoryPeak --value 2>/dev/null' | tr '\n' ' ')"
agent_stop "$vm"
fetch_stats "$vm" "$out/records.jsonl"
agent_summary "$out/records.jsonl" > "$out/agent.json"
echo "without agent: $(jq -c '{sent, failed, achieved_rps, p99_ms}' "$out/without-agent.json")"
echo "with agent:    $(jq -c '{sent, failed, achieved_rps, p99_ms}' "$out/with-agent.json")"
echo "agent: $state $(jq -c . "$out/agent.json")"
[[ "$state" == "active success "* ]] || fail "overload: the agent did not survive: $state"
jq -e '.degraded | map(select(startswith("l7:") and (contains("could not be decoded") | not))) | length == 0' "$out/agent.json" >/dev/null \
  || fail "overload: request capture did not load, so the agent was not under the intended load: $(jq -c .degraded "$out/agent.json")"
jq -e '.rss_kb != null and .rss_kb < 102400' "$out/agent.json" >/dev/null || fail "overload: agent memory grew past 100 MB, or was not measured"
# Under a flood the agent still has to return to its own loop: stats are due every 10 seconds.
# The gaps are measured over the load itself, its start and end included, so a stall at either
# end counts and a file that lost its early records to rotation cannot hide one.
gap="$(jq -s --argjson from "$load_from" --argjson to "$load_to" '[$from] + [.[] | select(.kind == "stats") | .ts_ns | select(. > $from and . < $to)] + [$to]
  | [range(1; length) as $i | (.[$i] - .[$i - 1]) / 1e9] | max // 0' "$out/records.jsonl")"
echo "longest gap between stats records: ${gap}s"
awk -v g="$gap" 'BEGIN { exit !(g > 0 && g <= 30) }' || fail "overload: the agent went ${gap}s without writing stats, so event handling starved its own loop"
jq -e '.kernel_dropped != null and (.kernel_dropped + .queue_dropped + .output_dropped) > 0' "$out/agent.json" >/dev/null || fail "overload: nothing was dropped, so the agent was not overloaded. Raise INFR_OVERLOAD_RATE."
ok() { jq '(.sent - .failed) / (.sent | if . == 0 then 1 else . end)' "$1"; }
unharmed=true
awk -v a="$(ok "$out/with-agent.json")" -v b="$(ok "$out/without-agent.json")" 'BEGIN { exit !(a >= b - 0.01) }' || unharmed=false

# The same load with the released OBI binary under the same limits. Its probes are the same kernel
# programs, so this shows how much of any harm comes from the probes and not from our user space.
vm_ssh "$vm" 'test -x /opt/obi/obi' || "$TESTS_DIR/obi_native.sh" "$vm" 20 20 >/dev/null
start_chain "$vm"
vm_ssh "$vm" "systemctl stop obi-native 2>/dev/null; systemctl reset-failed obi-native 2>/dev/null
  systemd-run -q --unit=obi-native -p CPUQuota=5% -p MemoryMax=400M -E OTEL_EBPF_OPEN_PORT=7001-7003 -E OTEL_EBPF_TRACE_PRINTER=counter -E OTEL_EBPF_BPF_CONTEXT_PROPAGATION=disabled /opt/obi/obi; sleep 15"
drive with-native-obi
native_state="$(vm_ssh "$vm" 'systemctl is-active obi-native; systemctl show obi-native -p Result --value' | tr '\n' ' ')"
vm_ssh "$vm" 'systemctl stop obi-native; true'
echo "with native OBI: $(jq -c '{sent, failed, achieved_rps, p99_ms}' "$out/with-native-obi.json") ($native_state)"

# A state directory with no room: the agent keeps running and says how much it could not write.
vm_ssh "$vm" 'umount /var/lib/infr-small 2>/dev/null; mkdir -p /var/lib/infr-small && mount -t tmpfs -o size=8m tmpfs /var/lib/infr-small'
AGENT_OUT=/var/lib/infr-small agent_start "$vm" --l7
vm_ssh "$vm" "systemd-run -q --wait --unit=driver $lab traffic drive --name driver --instance driver-1 --target http://$ip:7001 --rate 2000 --duration 40 --conns 16 --out /root/drive.jsonl >/dev/null"
alive="$(vm_ssh "$vm" 'systemctl is-active infr-agent || true')"
agent_stop "$vm"
exit_line="$(vm_ssh "$vm" 'journalctl -u infr-agent --no-pager -o cat | grep "infr-agent exit:" | tail -1')"
vm_ssh "$vm" 'umount /var/lib/infr-small'
echo "full state directory: agent $alive, $exit_line"
[ "$alive" = active ] || fail "overload: the agent stopped when its state directory filled"
dropped="$(sed -n 's/.*output_dropped=\([0-9]*\).*/\1/p' <<<"$exit_line")"
[ "${dropped:-0}" -gt 0 ] || fail "overload: a full state directory produced no output_dropped count"
stop_chain "$vm"

jq -n --slurpfile a "$out/agent.json" --slurpfile w "$out/with-agent.json" --slurpfile wo "$out/without-agent.json" --slurpfile n "$out/with-native-obi.json" \
  --argjson rate "$rate" --argjson secs "$secs" --argjson full "$dropped" --argjson unharmed "$unharmed" --arg native_state "$native_state" \
  '{offered_rps: $rate, seconds: $secs, agent_limits: "CPUQuota=5% MemoryMax=400M", bpf_map_bytes: $a[0].bpf_map_bytes, overload_rss_kb: $a[0].rss_kb, overload_kernel_dropped: $a[0].kernel_dropped,
    overload_queue_dropped: $a[0].queue_dropped, overload_output_dropped: $a[0].output_dropped, overload_p99_ms: $w[0].p99_ms, p99_ms_without_agent: $wo[0].p99_ms,
    achieved_rps_with_agent: $w[0].achieved_rps, achieved_rps_without_agent: $wo[0].achieved_rps, failed_with_agent: $w[0].failed, failed_without_agent: $wo[0].failed,
    full_state_dir_output_dropped: $full, workload_unharmed: $unharmed,
    native_obi_same_limits: {failed: $n[0].failed, achieved_rps: $n[0].achieved_rps, p99_ms: $n[0].p99_ms, state: $native_state}}' > "$out/overload.json"
"$ROOT/lab/lib/manifest.sh" "$out" true
[ "$unharmed" = true ] || fail "overload: the workload's success share fell from $(ok "$out/without-agent.json") to $(ok "$out/with-agent.json") with the agent (native OBI under the same limits: $(ok "$out/with-native-obi.json"))"
echo "PASS overload"
