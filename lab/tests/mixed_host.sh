#!/usr/bin/env bash
# What runs on a mixed host, as the resolver names it from the agent's version 2 records,
# against a truth sheet taken from systemd, Docker and Podman on the guest.
# Also: the agent writes only in its own directory and loads nothing into the kernel.
# usage: mixed_host.sh [vm]     The guest defaults to `noble`.
# With INFR_SERVER=1 the agent sends to the server and every check is of what it stored and answered.
set -euo pipefail
. "$(dirname "$0")/lib.sh"
vm="${1:-noble}"
ensure_vm "$vm"; push_build "$vm"
out="$ROOT/lab/runs/discovery/mixed/$vm"; rm -rf "$out"; mkdir -p "$out"
kernel="$(vm_ssh "$vm" uname -r)"
state=/var/lib/infr-observe
units="web.service cache.service db@7021.service db@7022.service docker.service containerd.service ssh.service cron.service systemd-journald.service"

"$ROOT/lab/targets/mixed/up.sh" "$vm" >/dev/null
"$VM_DIR/push.sh" "$vm" "$ROOT/lab/targets/mixed/truth.sh" /root/truth.sh >/dev/null
server_case; server_enrol "$vm"
vm_ssh "$vm" 'chmod +x /root/truth.sh; command -v strace >/dev/null || { export DEBIAN_FRONTEND=noninteractive; apt-get install -y -qq strace >/dev/null 2>&1; }'

# One run of 24 seconds under a trace. Three seconds in, the unit that is about to be stopped
# is written down, with the time. Six seconds in, it is stopped. Fourteen seconds in, the truth
# sheet and the listening sockets are taken, while the agent is still scanning.
# The modules compared are the agent's doing. The gate's own ss loads inet_diag and tcp_diag on a
# guest that has not used them since boot, so it runs once before the first list is taken. The
# agent opens no socket-diagnostics socket: v2_edges.sh traces that it opens one netlink socket,
# to the connection tracker.
vm_ssh "$vm" "
  ss -Hltn >/dev/null
  rm -rf $state; lsmod | awk '{print \$1}' | sort > /root/lsmod.before
  (sleep 3; /root/truth.sh db@7022.service | grep 'db@7022' > /root/truth-early.tsv; date +%s%N > /root/truth-early.at) &
  (sleep 14; ss -Hltnp > /root/listening.txt) &
  (sleep 6; systemctl stop db@7022) &
  (sleep 14; /root/truth.sh $units > /root/truth.tsv 2> /root/truth.err) &
  rm -f /root/observe.trace /root/observe.trace.*
  strace -ff -y -e trace=%file,write,bind,listen,bpf,ptrace,process_vm_writev,init_module,finit_module -o /root/observe.trace \
    /usr/local/bin/infr-agent observe --out $state --scan-interval-s 2 --checkpoint-interval-s 8 --exit-after-s 24 $(agent_server_args) 2> /root/observe.err; echo \$? > /root/observe.rc
  wait
  # One file per thread, so that no call is split by another thread's. Joined, each line led by its thread.
  for f in /root/observe.trace.*; do sed \"s/^/\${f##*.} /\" \"\$f\"; done > /root/observe.trace
  lsmod | awk '{print \$1}' | sort > /root/lsmod.after"
for f in truth.tsv truth.err truth-early.tsv truth-early.at listening.txt observe.trace observe.err; do vm_fetch "$vm" "/root/$f" "$out/$f"; done
fetch_records "$vm" "$state" "$out/records-v2.jsonl"
vm_fetch "$vm" "$state/stats-v2.jsonl" "$out/stats-v2.jsonl"

# The run and the truth sheet have to be real, or everything below passes on nothing.
[ "$(vm_ssh "$vm" cat /root/observe.rc)" = 0 ] || fail "mixed: the agent exited non-zero: $(tail -2 "$out/observe.err")"
grep -q 'infr-agent observe exit:' "$out/observe.err" || fail "mixed: the agent did not finish its run"
[ ! -s "$out/truth.err" ] || fail "mixed: the truth sheet had errors: $(head -2 "$out/truth.err")"
rows="$(wc -l < "$out/truth.tsv")"
[ "$rows" -ge 13 ] || fail "mixed: the truth sheet has $rows rows, and 8 units, 3 Docker containers, 1 Podman container and its monitor were expected"
for kind in compose container unit; do grep -q "	$kind	" "$out/truth.tsv" || fail "mixed: the truth sheet has no $kind row"; done
! grep -q 'db@7022' "$out/truth.tsv" || fail "mixed: db@7022 was stopped and is still in the truth sheet"

# Every row's process is in the workload the host's own tools name.
src="$(graph_input "$out/records-v2.jsonl")"
"$ROOT/dist/infr-graph" check "$src" --truth "$out/truth.tsv" > "$out/check.txt" || { cat "$out/check.txt"; fail "mixed: the resolver's workloads do not match the truth sheet"; }
"$ROOT/dist/infr-graph" show "$src" > "$out/graph.json"
if server_mode; then
  # The server's answer is the resolver's over the records it gives back, which are the agent's.
  "$ROOT/dist/infr-graph" show "$out/records-v2.jsonl" > "$out/graph-local.json"
  cmp -s "$out/graph.json" "$out/graph-local.json" || fail "mixed: the server's answer is not the resolver's over the records it stored"
fi
# The unit that was stopped at six seconds was there, as that process, at three.
[ "$(wc -l < "$out/truth-early.tsv")" = 1 ] || fail "mixed: db@7022 was not running three seconds in, so its stop tests nothing"
"$ROOT/dist/infr-graph" check "$src" --truth "$out/truth-early.tsv" --at "$(cat "$out/truth-early.at")" > "$out/check-early.txt" || { cat "$out/check-early.txt"; fail "mixed: db@7022 is not in the answer for the time before it was stopped"; }

# Listening sockets, against the kernel's own list as ss prints it. For each port: the
# processes ss names are the holders in the agent's records, no more and no fewer.
host_netns="$(jq -r 'select(.kind == "seen" and .object.type == "process" and .object.key.pid == 1) | .object.netns' "$out/records-v2.jsonl" | head -1)"
for port in 7001 7011 7021 7030 22; do
  want="$(grep -E "[:.*]$port +" "$out/listening.txt" | grep -o 'pid=[0-9]*' | cut -d= -f2 | sort -un | paste -sd,)"
  [ -n "$want" ] || fail "mixed: ss shows nothing listening on port $port, so the check has nothing to compare"
  got="$(jq -s -r --argjson port "$port" --argjson netns "$host_netns" '[.[] | select(.kind == "seen" and .object.type == "listener" and .object.bind.port == $port and .object.key.netns == $netns)] | [.[].object.holders[].pid] | unique | map(tostring) | join(",")' "$out/records-v2.jsonl")"
  [ "$got" = "$want" ] || fail "mixed: port $port is held by [$want] according to ss and by [$got] in the records"
done
# The socket unit's port is held by the service manager alone, and its unit file is in the records.
[ "$(grep -E '[:.*]7030 +' "$out/listening.txt" | grep -o 'pid=[0-9]*' | sort -u)" = "pid=1" ] || fail "mixed: port 7030 is not held by PID 1 alone, so the socket unit case was not set up"
jq -e -s '[.[] | select(.kind == "seen" and .object.type == "socket_unit" and (.object.key.path | endswith("/echo.socket")) and (.object.listen | map(.port) | index(7030) != null))] | length >= 1' "$out/records-v2.jsonl" >/dev/null || fail "mixed: echo.socket and its port are not in the records"
g() { jq -r "$1" "$out/graph.json"; }

# Nothing in a container is left without a name, and nothing is named after the one program everything runs.
[ "$(g '[.workloads[] | select(.key.kind == "Unidentified")] | length')" = 0 ] || fail "mixed: undescribed containers: $(g '[.workloads[] | select(.key.kind == "Unidentified") | .key.name] | join(" ")')"
[ "$(g '[.workloads[] | select(.key.name == "infr-lab")] | length')" = 0 ] || fail "mixed: a workload is named after its program"
# Podman's monitor process is with its container, not a workload of its own.
[ "$(g '[.workloads[] | select(.key.name | startswith("libpod-conmon-"))] | length')" = 0 ] || fail "mixed: Podman's monitor is a workload of its own"
# Which two processes those are is in the truth sheet: Podman names both.
# The unit called cache and the container called cache are two things.
[ "$(g '[.workloads[] | select(.key.name == "cache" or .key.name == "cache.service") | .key.kind] | sort | join(",")')" = "Container,Unit" ] || fail "mixed: the unit cache and the container cache are not two workloads"
# Two Compose replicas are one workload with two members.
[ "$(g '[.workloads[] | select(.key.kind == "Compose" and .key.name == "web") | .members | length] | join(",")')" = 2 ] || fail "mixed: the two Compose replicas are not one workload of two"
# The unit that was stopped at six seconds is gone, and its sibling is not.
[ "$(g '[.workloads[] | select(.key.name | startswith("db@")) | .key.name] | join(",")')" = "db@7021.service" ] || fail "mixed: after db@7022 stopped, the db units are: $(g '[.workloads[] | select(.key.name | startswith("db@")) | .key.name] | join(",")')"
# The agent was watching, and says which sources this host has.
[ "$(g '.producers[0].coverage')" = "Yes" ] || fail "mixed: coverage is $(g '.producers[0].coverage | tostring')"
caps="$(g '[.producers[0].capabilities[] | "\(.name)=\(.state)"] | join(" ")')"
for want in containers:docker=ok containers:podman=ok containers:kubelet=absent connections=absent; do
  grep -qw -- "$want" <<<"$caps" || fail "mixed: capability $want is missing from: $caps"
done
! grep -q 'expected_missing' <<<"$caps" || fail "mixed: the agent reports containers it could not describe: $caps"

# A process that does not change is stated once, however many scans see it.
web_pid="$(awk -F'\t' '$4 == "web.service" {print $1}' "$out/truth.tsv")"
scans="$(jq -c 'select(.kind == "scan")' "$out/records-v2.jsonl" | wc -l)"
stated="$(jq -c --argjson pid "$web_pid" 'select(.kind == "seen" and .restated == false and .object.type == "process" and .object.key.pid == $pid)' "$out/records-v2.jsonl" | wc -l)"
[ "$scans" -ge 8 ] || fail "mixed: only $scans scans in 24 seconds"
[ "$stated" = 1 ] || fail "mixed: web.service's process was stated $stated times in $scans scans"
checkpoints="$(jq -c 'select(.kind == "checkpoint_end" and .truncated == false)' "$out/records-v2.jsonl" | wc -l)"
[ "$checkpoints" -ge 2 ] || fail "mixed: $checkpoints checkpoints in 24 seconds at one every 8"
# Each checkpoint holds as many rows as it says, every row restated, none for a scan after its own.
jq -s -e '
  . as $all
  | [range(0; length) | select($all[.].kind == "checkpoint_begin")] as $begins
  | [$begins[] as $b
     | ($all[$b:] | map(.kind) | index("checkpoint_end")) as $n
     | $all[$b + 1:$b + $n] as $rows
     | (($rows | length) == ([$all[$b + $n].counts[]] | add // 0))
       and ($rows | all(.kind == "seen" and .restated == true and .scan <= $all[$b].scan))]
  | length >= 2 and all' "$out/records-v2.jsonl" >/dev/null || fail "mixed: a checkpoint does not hold what its counts say"
[ "$(jq -s '[.[].seq] == [range(0; length)]' "$out/records-v2.jsonl")" = true ] || fail "mixed: the sequence numbers have a hole or a repeat"

# Read-only. Every file opened for writing, created, removed or renamed is in the state directory.
grep -E '^[0-9]+ +(open|openat|openat2|creat)\(' "$out/observe.trace" | grep -E 'O_(WRONLY|RDWR|CREAT|TRUNC|APPEND)|creat\(' | grep -v ' = -1 ' \
  | sed -n 's/.* = [0-9][0-9]*<\(.*\)>$/\1/p' | sed 's/ (deleted)$//' | sort -u > "$out/written-paths" || true
[ -s "$out/written-paths" ] || fail "mixed: no write-mode open was found in the trace, so the check saw nothing"
! grep -Eq '(open|openat|openat2|creat)\(.*<unfinished' "$out/observe.trace" || fail "mixed: the trace holds an open split over two lines, which this check cannot judge"
bad="$(grep -Ev "^$state(/|\$)" "$out/written-paths" || true)"
[ -z "$bad" ] || fail "mixed: opened for writing outside the state directory: $(tr '\n' ' ' <<<"$bad")"
grep -E '^[0-9]+ +(mkdir|mkdirat|rmdir|rename|renameat|renameat2|unlink|unlinkat|symlink|symlinkat|link|linkat|truncate|mknod|mknodat|chmod|fchmodat|chown|fchownat|lchown)\(' "$out/observe.trace" \
  | grep -v ' = -1 ' | grep -oE '"[^"]+"' | tr -d '"' | sort -u > "$out/changed-paths" || true
bad="$(grep -Ev "^$state(/|\$)" "$out/changed-paths" || true)"
[ -z "$bad" ] || fail "mixed: created, removed or changed a path outside the state directory: $(tr '\n' ' ' <<<"$bad")"
# Nothing inside a container is opened: no path through a process's root or working directory.
bad="$(grep -E '"/proc/[0-9]+/(root|cwd)(/|")' "$out/observe.trace" | head -2 || true)"
[ -z "$bad" ] || fail "mixed: the agent reached into a process's own files: $bad"
# No kernel program, no socket that listens, no tracing, no module.
bad="$(grep -E '^[0-9]+ +(bpf|bind|listen|ptrace|process_vm_writev|init_module|finit_module)\(' "$out/observe.trace" | head -2 || true)"
[ -z "$bad" ] || fail "mixed: forbidden system call: $bad"
vm_ssh "$vm" 'diff /root/lsmod.before /root/lsmod.after' > "$out/lsmod.diff" || fail "mixed: the set of kernel modules changed: $(tr '\n' ' ' < "$out/lsmod.diff")"
# No value from a container's environment is in anything the agent wrote or said. The lab's containers carry a marker for this.
! grep -q 'hunter2' "$out/records-v2.jsonl" "$out/stats-v2.jsonl" "$out/observe.err" || fail "mixed: a container's secret is in the agent's output"

rss="$(jq -s '[.[].rss_kb] | max' "$out/stats-v2.jsonl")"; cpu="$(jq -s '.[-1].cpu_ms_total' "$out/stats-v2.jsonl")"
objects="$(jq -s '.[-1].objects' "$out/stats-v2.jsonl")"; scan_ms="$(jq -s '.[-1].max_scan_ms' "$out/stats-v2.jsonl")"
bytes="$(wc -c < "$out/records-v2.jsonl")"; records="$(wc -l < "$out/records-v2.jsonl")"
{
  echo "guest=$vm kernel=$kernel"
  echo "truth_rows=$rows workloads=$(g '.workloads | length') scans=$scans checkpoints=$checkpoints"
  echo "objects=$objects records=$records bytes=$bytes rss_kb=$rss cpu_ms=$cpu max_scan_ms=$scan_ms"
} > "$out/summary.txt"
cat "$out/summary.txt"
echo "PASS mixed_host $vm ($kernel)$(server_mode && echo ' through the server'): $(tail -1 "$out/check.txt")"
