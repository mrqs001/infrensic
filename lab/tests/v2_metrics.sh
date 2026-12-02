#!/usr/bin/env bash
# Resource counters through the server, against known loads and the guest's own readings of the
# same kernel counters. On each guest:
#   - a unit kept half busy;
#   - a unit limited to 20% of a CPU that tries to use all of it;
#   - a container that keeps 200 MiB resident under a 256 MiB limit;
#   - a container whose child is killed for going over 128 MiB while it lives on;
#   - 100 MiB written to disk with fsync;
#   - 50 MiB sent over the loopback interface.
# The agent reads metrics every 5 s instead of 15, so the steady stretch of 90 s holds enough
# readings. With the agent's own cost measured for 30 s with metrics and 30 s without, a guest
# takes about four minutes.
# And on a k3s node, a pod of two containers: one kept at 0.3 of a CPU, one holding 100 MiB.
# usage: v2_metrics.sh [vm|k3s...]     Defaults to noble (cgroup v2, Docker and Podman), alma8
# (cgroup v1, Podman) and k3s (the two-node lab cluster, the pod on k3s-1).
set -euo pipefail
. "$(dirname "$0")/lib.sh"
export INFR_SERVER=1
state=/var/lib/infr-observe
MIB=1048576

# check NAME VALUE LOW HIGH: VALUE within [LOW, HIGH].
check() { awk -v v="$2" -v lo="$3" -v hi="$4" 'BEGIN { exit !(v >= lo && v <= hi) }' || fail "$vm: $1 is $2, not between $3 and $4"; echo "  $1 $2 (between $3 and $4)"; }
# agree NAME API GUEST: the API's value within 3% of the guest's own.
agree() { awk -v a="$2" -v g="$3" 'BEGIN { d = a - g; if (d < 0) d = -d; exit !(g != 0 ? d <= 0.03 * (g < 0 ? -g : g) : d < 1e-9) }' || fail "$vm: $1 from the API is $2, the guest read $3"; echo "  $1 $2 (the guest read $3)"; }
truth() { grep "^$1 " "$out/$2" | cut -d' ' -f2; }

run_guest() {
  vm="$1"; out="$ROOT/lab/runs/server/metrics/$vm"; rm -rf "$out"; mkdir -p "$out"
  ensure_vm "$vm"; push_build "$vm"
  "$ROOT/lab/server/up.sh" >/dev/null
  vm_ssh "$vm" "systemctl stop infr-observe 2>/dev/null; systemctl reset-failed infr-observe 2>/dev/null; true"
  server_case; server_enrol "$vm"
  local producer; producer="$(vm_ssh "$vm" "cat $IDENTITY/producer-id" | tr -d '[:space:]')"
  vm_ssh "$vm" 'cat > /root/m-truth.sh && chmod +x /root/m-truth.sh' < "$ROOT/lab/targets/metrics/truth.sh"
  # The controllers this guest has, as the agent will find them.
  local layout; layout="$(vm_ssh "$vm" 'stat -fc %T /sys/fs/cgroup')"
  echo "$vm: /sys/fs/cgroup is $layout"
  # The container runtimes, installed on a fresh guest: Docker and Podman where the system
  # packages both (Ubuntu), Podman alone where it packages that (AlmaLinux).
  vm_ssh "$vm" '
    export DEBIAN_FRONTEND=noninteractive
    if command -v apt-get >/dev/null; then
      { command -v docker >/dev/null && command -v podman >/dev/null; } || { apt-get update -qq >/dev/null; apt-get install -y -qq docker.io podman >/dev/null 2>&1; }
      systemctl is-active -q docker || systemctl start docker
    else
      command -v podman >/dev/null || dnf install -y -q podman >/dev/null 2>&1
    fi
    command -v podman >/dev/null' || fail "$vm: no container runtime could be installed"
  # The memory container in Docker where there is Docker, the one that is killed in Podman.
  local rt rt_hold; rt=podman; rt_hold="$(vm_ssh "$vm" 'command -v docker >/dev/null && echo docker || echo podman')"
  vm_ssh "$vm" "
    for u in infr-observe m-half m-quota m-sink; do systemctl stop \$u 2>/dev/null; systemctl reset-failed \$u 2>/dev/null; done
    $rt_hold rm -f m-hold >/dev/null 2>&1; $rt rm -f m-oom >/dev/null 2>&1
    for r in $rt_hold $rt; do \$r image inspect infr-lab:local >/dev/null 2>&1 || tar -C /usr/local/bin -c infr-lab | \$r import - infr-lab:local >/dev/null; done
    rm -rf $state /var/tmp/m-disk
    systemd-run -q --unit=infr-observe /usr/local/bin/infr-agent observe --out $state --scan-interval-s 2 --metrics-interval-s 5 $(agent_server_args)
    systemd-run -q --unit=m-half /usr/local/bin/infr-lab load burn --share 0.5
    systemd-run -q --unit=m-quota -p CPUQuota=20% /usr/local/bin/infr-lab load burn --share 1
    systemd-run -q --unit=m-sink /usr/local/bin/infr-lab load sink --listen 127.0.0.1:7999
    $rt_hold run -d --name m-hold --memory 256m --memory-swap 256m infr-lab:local /infr-lab load hold --mib 200 >/dev/null
    $rt run -d --name m-oom --memory 128m --memory-swap 128m infr-lab:local /infr-lab load oom --mib 300 --after-s 50 >/dev/null
    sleep 1; systemctl is-active -q infr-observe m-half m-quota m-sink" || fail "$vm: the loads did not start"
  # Twenty seconds to settle, then the steady stretch, with the guest's reading at each end.
  sleep 20
  vm_ssh "$vm" "/root/m-truth.sh $rt_hold $rt" > "$out/t1"
  sleep 20
  vm_ssh "$vm" "dd if=/dev/zero of=/var/tmp/m-disk bs=1M count=100 oflag=direct conv=fsync 2>/dev/null; /usr/local/bin/infr-lab load blast --to 127.0.0.1:7999 --mib 50"
  sleep 70
  vm_ssh "$vm" "/root/m-truth.sh $rt_hold $rt" > "$out/t2"
  vm_ssh "$vm" "dmesg | grep 'oom-kill:' | tail -1; $rt logs m-oom; echo running \$($rt inspect -f '{{.State.Running}}' m-oom)" > "$out/oom.txt" 2>&1 || true
  # Everything read so far is sent before the API is asked.
  sleep 8
  for _ in $(seq 60); do [ "$(vm_ssh "$vm" "ls $state/spool $state/spool-samples 2>/dev/null | grep -cE '\\.seg\$' || true")" -eq 0 ] && break; sleep 1; done
  local t1 t2; t1="$(truth at_ns t1)"; t2="$(truth at_ns t2)"
  local span; span="$(awk -v a="$t1" -v b="$t2" 'BEGIN { printf "%.3f", (b - a) / 1e9 }')"
  echo "$vm: steady stretch of $span s"
  api "/v1/graph?at=$t2" > "$out/graph.json"
  key_of() { jq -c --arg n "$1" '[.graph.workloads[] | select(.key.name == $n) | .key][0] // empty' "$out/graph.json"; }
  metrics() { local key; key="$(key_of "$1")"; [ -n "$key" ] || fail "$vm: $1 is not on the map at the end of the stretch"; api "/v1/metrics?$(jq -r '"authority=\(.authority)&kind=\(.kind)&namespace=\(.namespace)&name=\(.name)"' <<<"$key")&from=$t1&to=$t2" > "$out/$1.json"; }
  # The chart of the workload's own cgroup: a unit's, or a container's, not Podman's monitor beside it.
  own='(.charts | map(select(.kind != "process")) | .[0] // .[0])'
  # The average of a series over the stretch, each bucket weighted by how much of it is covered.
  avg() { jq "[$own.incarnations[0].series[\"$2\"][] | select(.value != null)] | (map(.value * .covered) | add) / (map(.covered) | add)" "$out/$1.json"; }
  # A counter's total over the stretch, from its rate.
  total() { jq --argjson w "$3" "[$2[] | select(.value != null) | .value * .covered * \$w] | add // 0" "$out/$1.json"; }
  for w in m-half.service m-quota.service m-hold m-oom; do metrics "$w"; done
  local width; width="$(jq '((.to - .from) / ([.charts[0].incarnations[0].series.cpu_cores | length, 1] | max)) / 1e9' "$out/m-half.service.json")"

  echo "$vm: a unit kept half busy"
  local guest; guest="$(awk -v a="$(truth half_cpu_ns t1)" -v b="$(truth half_cpu_ns t2)" -v s="$span" 'BEGIN { printf "%.4f", (b - a) / 1e9 / s }')"
  local half; half="$(avg m-half.service cpu_cores)"
  check "cores" "$half" 0.45 0.55; agree "cores" "$half" "$guest"
  # From its processes exactly when no controller keeps the unit's CPU apart, as the guest found.
  local expected=false; [ "$(truth half_cpu_from t2)" = process ] && expected=true
  [ "$(jq "$own.incarnations[0].cpu_from_processes" "$out/m-half.service.json")" = "$expected" ] || fail "$vm: the unit's CPU is read from its $(truth half_cpu_from t2) on the guest, and its chart says otherwise"
  echo "  its CPU from its $(truth half_cpu_from t2), as the chart says"

  echo "$vm: a unit limited to 20% of a CPU"
  guest="$(awk -v a="$(truth quota_cpu_ns t1)" -v b="$(truth quota_cpu_ns t2)" -v s="$span" 'BEGIN { printf "%.4f", (b - a) / 1e9 / s }')"
  local quota; quota="$(avg m-quota.service cpu_cores)"
  check "cores" "$quota" 0.15 0.21; agree "cores" "$quota" "$guest"
  local throttled; throttled="$(avg m-quota.service cpu_throttled_cores)"
  check "throttled cores" "$throttled" 0.5 1.0
  [ "$(truth quota_throttled_ns t2)" -gt "$(truth quota_throttled_ns t1)" ] || fail "$vm: the guest saw no throttling"

  echo "$vm: a container keeping 200 MiB under a 256 MiB limit"
  local ws; ws="$(jq "[$own.incarnations[0].series.memory_working_set_bytes[] | select(.value != null) | .value] | last" "$out/m-hold.json")"
  check "working set MiB" "$(awk -v v="$ws" -v m=$MIB 'BEGIN { printf "%.1f", v / m }')" 200 232; agree "working set" "$ws" "$(truth hold_working_set t2)"
  local limit; limit="$(jq "[$own.incarnations[0].series.memory_limit_bytes[] | select(.value != null) | .value] | last" "$out/m-hold.json")"
  check "limit MiB" "$(awk -v v="$limit" -v m=$MIB 'BEGIN { printf "%.1f", v / m }')" 256 256

  echo "$vm: a container whose child was killed for memory"
  local kills; kills="$(jq "[$own.incarnations[].series.oom_kills[]? | select(.value != null) | .value] | add // 0" "$out/m-oom.json")"
  [ "$(awk -v k="$kills" 'BEGIN { print (k == 1) }')" = 1 ] || fail "$vm: the API counts $kills kills, not 1"
  [ $(( $(truth oom_kills t2) - $(truth oom_kills t1) )) -eq 1 ] || fail "$vm: the guest counted $(( $(truth oom_kills t2) - $(truth oom_kills t1) )) kills"
  # The kernel's own line names the memory cgroup it killed in; the supervisor saw its child end so, and lives on.
  local cid; cid="$(jq -r "$own.path" "$out/m-oom.json" | grep -o '[0-9a-f]\{64\}' || true)"
  grep -q "oom-kill:.*${cid:-none}" "$out/oom.txt" || fail "$vm: the kernel's kill was not in the container's cgroup: $(tr '\n' ' ' < "$out/oom.txt")"
  grep -q "ended: signal: 9" "$out/oom.txt" || fail "$vm: the supervisor did not see its child killed: $(tr '\n' ' ' < "$out/oom.txt")"
  grep -q "^running true" "$out/oom.txt" || fail "$vm: the supervisor did not live on"
  echo "  1 kill, in the container's cgroup, of the supervisor's child; the supervisor lived on"

  echo "$vm: 100 MiB written to disk and 50 MiB through the loopback interface"
  local disk; disk="$(truth disk t2)"
  local written; written="$(total m-half.service "[.hosts[0].devices[] | select(.subject | contains(\"\\\"$disk\\\"\")) | .series.write_bytes[]]" "$width")"
  check "MiB written" "$(awk -v v="$written" -v m=$MIB 'BEGIN { printf "%.1f", v / m }')" 100 110; agree "bytes written" "$written" "$(( $(truth disk_written t2) - $(truth disk_written t1) ))"
  local sent; sent="$(total m-half.service '[.hosts[0].devices[] | select(.subject | contains("\"lo\"")) | .series.tx_bytes[]]' "$width")"
  check "MiB sent over lo" "$(awk -v v="$sent" -v m=$MIB 'BEGIN { printf "%.1f", v / m }')" 50 52; agree "bytes sent over lo" "$sent" "$(( $(truth lo_sent t2) - $(truth lo_sent t1) ))"

  # What reading metrics costs the agent: 30 s with them, then 30 s without.
  agent_cpu() { vm_ssh "$vm" "awk -v hz=\$(getconf CLK_TCK) '{print (\$14 + \$15) / hz}' /proc/\$(systemctl show -p MainPID --value infr-observe)/stat"; }
  local a1 a2 b1 b2
  a1="$(agent_cpu)"; sleep 30; a2="$(agent_cpu)"
  vm_ssh "$vm" "systemctl stop infr-observe; systemctl reset-failed infr-observe 2>/dev/null; systemd-run -q --unit=infr-observe /usr/local/bin/infr-agent observe --out $state --scan-interval-s 2 --metrics-interval-s 0 $(agent_server_args)"
  sleep 5; b1="$(agent_cpu)"; sleep 30; b2="$(agent_cpu)"
  local with without; with="$(awk -v a="$a1" -v b="$a2" 'BEGIN { printf "%.2f", (b - a) / 30 * 100 }')"; without="$(awk -v a="$b1" -v b="$b2" 'BEGIN { printf "%.2f", (b - a) / 30 * 100 }')"
  echo "$vm: the agent used $with% of a CPU reading metrics every 5 s and scanning every 2 s, $without% scanning alone" | tee "$out/agent-cost"
  vm_ssh "$vm" "systemctl stop infr-observe m-half m-quota m-sink 2>/dev/null; $rt_hold rm -f m-hold >/dev/null 2>&1; $rt rm -f m-oom >/dev/null 2>&1; rm -f /var/tmp/m-disk; true"
  echo "PASS v2_metrics $vm ($layout, m-hold in $rt_hold, m-oom in $rt)"
}

# A two-container pod on a k3s node: its own cgroup is the pod's chart, read by the node itself.
run_k3s() {
  vm=k3s-1; out="$ROOT/lab/runs/server/metrics/k3s"; rm -rf "$out"; mkdir -p "$out"
  "$ROOT/lab/k8s/setup.sh" iptables | tail -1
  local image; image="infr-lab-agent:$(sha256sum "$ROOT/dist/SHA256SUMS" | cut -c1-12)"
  docker build -q -t "$image" -f "$ROOT/lab/k8s/Dockerfile" "$ROOT/dist" >/dev/null
  docker save "$image" -o "$STATE/infr-lab-agent.tar"
  "$VM_DIR/push.sh" k3s-1 "$STATE/infr-lab-agent.tar" /root/infr-lab-agent.tar >/dev/null
  vm_ssh k3s-1 'k3s ctr images import /root/infr-lab-agent.tar >/dev/null'
  push_build k3s-1
  "$ROOT/lab/server/up.sh" >/dev/null
  vm_ssh k3s-1 "systemctl stop infr-observe 2>/dev/null; systemctl reset-failed infr-observe 2>/dev/null; k3s kubectl delete pod m-pod --now --ignore-not-found >/dev/null 2>&1; rm -rf $state; true"
  server_case; server_enrol k3s-1
  vm_ssh k3s-1 "systemd-run -q --unit=infr-observe /usr/local/bin/infr-agent observe --out $state --scan-interval-s 2 --metrics-interval-s 5 $(agent_server_args)"
  vm_ssh k3s-1 "k3s kubectl apply -f - >/dev/null" <<YAML
apiVersion: v1
kind: Pod
metadata:
  name: m-pod
spec:
  nodeName: k3s-1
  containers:
    - name: burn
      image: $image
      command: ["/infr-lab", "load", "burn", "--share", "0.3"]
    - name: hold
      image: $image
      command: ["/infr-lab", "load", "hold", "--mib", "100"]
YAML
  vm_ssh k3s-1 "k3s kubectl wait --for=condition=Ready pod/m-pod --timeout=60s >/dev/null" || fail "k3s: the pod did not start"
  # The pod's cgroup: the parent of a container's own.
  local reading='pid=$(pgrep -f "infr-lab load hold" | head -1); c=$(sed -n "s|^0::||p" /proc/$pid/cgroup); d=/sys/fs/cgroup$(dirname "$c"); echo "at_ns $(date +%s%N)"; echo "pod_cgroup $(dirname "$c")"; echo "pod_cpu_ns $(awk "/^usage_usec/ {print \$2 * 1000}" $d/cpu.stat)"; echo "pod_working_set $(( $(cat $d/memory.current) - $(awk "/^inactive_file / {print \$2}" $d/memory.stat) ))"'
  sleep 20
  vm_ssh k3s-1 "$reading" > "$out/t1"
  sleep 90
  vm_ssh k3s-1 "$reading" > "$out/t2"
  sleep 8
  for _ in $(seq 60); do [ "$(vm_ssh k3s-1 "ls $state/spool $state/spool-samples 2>/dev/null | grep -cE '\\.seg\$' || true")" -eq 0 ] && break; sleep 1; done
  local t1 t2 span; t1="$(truth at_ns t1)"; t2="$(truth at_ns t2)"; span="$(awk -v a="$t1" -v b="$t2" 'BEGIN { printf "%.3f", (b - a) / 1e9 }')"
  api "/v1/graph?at=$t2" > "$out/graph.json"
  local key; key="$(jq -c '[.graph.workloads[] | select(.key.kind == "K8s" and (.key.name | startswith("m-pod"))) | .key][0] // empty' "$out/graph.json")"
  [ -n "$key" ] || fail "k3s: the pod's workload is not on the map"
  api "/v1/metrics?$(jq -r '"authority=\(.authority)&kind=\(.kind)&namespace=\(.namespace)&name=\(.name)"' <<<"$key")&from=$t1&to=$t2" > "$out/m-pod.json"
  echo "k3s: a two-container pod, one container at 0.3 of a CPU and one holding 100 MiB"
  [ "$(jq -r '.charts | length' "$out/m-pod.json")" = 1 ] || fail "k3s: the pod is $(jq -r '.charts | length' "$out/m-pod.json") charts, not one: $(jq -c '[.charts[] | {kind, label}]' "$out/m-pod.json")"
  [ "$(jq -r '.charts[0].path' "$out/m-pod.json")" = "$(truth pod_cgroup t2)" ] || fail "k3s: the pod is charted by $(jq -r '.charts[0].path' "$out/m-pod.json"), not its own cgroup $(truth pod_cgroup t2)"
  local cpu guest; cpu="$(jq '[.charts[0].incarnations[0].series.cpu_cores[] | select(.value != null)] | (map(.value * .covered) | add) / (map(.covered) | add)' "$out/m-pod.json")"
  guest="$(awk -v a="$(truth pod_cpu_ns t1)" -v b="$(truth pod_cpu_ns t2)" -v s="$span" 'BEGIN { printf "%.4f", (b - a) / 1e9 / s }')"
  check "pod cores" "$cpu" 0.27 0.36; agree "pod cores" "$cpu" "$guest"
  local ws; ws="$(jq '[.charts[0].incarnations[0].series.memory_working_set_bytes[] | select(.value != null) | .value] | last' "$out/m-pod.json")"
  check "pod working set MiB" "$(awk -v v="$ws" -v m=$MIB 'BEGIN { printf "%.1f", v / m }')" 100 140; agree "pod working set" "$ws" "$(truth pod_working_set t2)"
  vm_ssh k3s-1 "systemctl stop infr-observe; k3s kubectl delete pod m-pod --now >/dev/null 2>&1; true"
  echo "PASS v2_metrics k3s-1 (a two-container pod, charted by its own cgroup $(truth pod_cgroup t2))"
}

for vm in "${@:-noble alma8 k3s}"; do
  # shellcheck disable=SC2086
  for one in $vm; do if [ "$one" = k3s ]; then run_k3s; else run_guest "$one"; fi; done
done
