#!/usr/bin/env bash
# The agent only observes. Checked statically on its embedded programs, and dynamically on a running agent,
# with request capture on and off.
# usage: readonly.sh [vm]      The guest defaults to `bench`. Results go to a directory per guest.
set -euo pipefail
. "$(dirname "$0")/lib.sh"
vm="${1:-bench}"
ensure_vm "$vm"; push_build "$vm"
ip="$(lab_ip "$vm")"; lab=/usr/local/bin/infr-lab; agent=/usr/local/bin/infr-agent
out="$ROOT/lab/runs/readonly/$vm"; rm -rf "$out"; mkdir -p "$out"
vm_ssh "$vm" 'command -v strace >/dev/null && command -v bpftool >/dev/null || { export DEBIAN_FRONTEND=noninteractive; apt-get update -qq >/dev/null; apt-get install -y -qq strace bpftool >/dev/null 2>&1; }'

# Static: no embedded program that reaches the kernel is of a changing type or calls a changing helper.
vm_ssh "$vm" "$agent audit-bpf" > "$out/audit.json" 2> "$out/audit.err" || { cat "$out/audit.err"; jq -c '.[].violations[]' "$out/audit.json"; fail "readonly: static audit found violations"; }
echo "static audit: $(cat "$out/audit.err")"

ignore='^(fs\.dentry-state|fs\.inode-nr|fs\.inode-state|fs\.file-nr|kernel\.random\.|kernel\.ns_last_pid|net\.netfilter\.nf_conntrack_count|fs\.quota\.|kernel\.pty\.nr|vm\.stat_|net\.ipv4\.tcp_mem|kernel\.threads-max)'
for mode in off on; do
  flag=""; [ "$mode" = on ] && flag="--l7"
  d="$out/$mode"; mkdir -p "$d"
  start_chain "$vm"
  vm_ssh "$vm" "
    sysctl -a 2>/dev/null | grep -Ev '$ignore' | sort > /root/sysctl.before
    lsmod | awk '{print \$1}' | sort > /root/lsmod.before
    bpftool prog show -j > /root/bpf.before.json
    (sleep 25; bpftool prog show -j > /root/bpf.during.json) &
    touch /root/marker; sleep 1
    systemd-run -q --unit=driver $lab traffic drive --name driver --instance driver-1 --target http://$ip:7001 --rate 50 --duration 55 --out /root/drive.jsonl
    rm -rf $AGENT_STATE
    strace -f -y -e trace=%file,write,bind,listen,ptrace,process_vm_writev,init_module,finit_module -o /root/trace.log $agent run --out $AGENT_STATE --exit-after-s 60 $flag 2>/root/agent.err; echo \$? > /root/agent.rc
    sysctl -a 2>/dev/null | grep -Ev '$ignore' | sort > /root/sysctl.after
    lsmod | awk '{print \$1}' | sort > /root/lsmod.after
    sleep 1; bpftool prog show -j > /root/bpf.after.json"
  for when in before during after; do vm_fetch "$vm" /root/bpf.$when.json "$d/bpf.$when.json"; done
  vm_fetch "$vm" /root/trace.log "$d/trace.log"
  vm_fetch "$vm" "$AGENT_STATE/records.jsonl" "$d/records.jsonl"
  vm_fetch "$vm" /root/agent.err "$d/agent.err"

  # The run has to have been a real one, or every check below passes on nothing.
  [ "$(vm_ssh "$vm" cat /root/agent.rc)" = 0 ] || fail "readonly ($mode): the traced agent exited non-zero: $(tail -2 "$d/agent.err")"
  grep -q 'infr-agent exit:' "$d/agent.err" || fail "readonly ($mode): the traced agent did not finish its run"
  attached="$(jq -s -c '[.[] | select(.kind == "stats")] | .[-1].probes_attached' "$d/records.jsonl")"
  jq -e 'index("raw_tp/inet_sock_set_state") != null' <<<"$attached" >/dev/null || fail "readonly ($mode): the edge programs were not attached, so nothing was audited"
  if [ "$mode" = on ]; then
    jq -e 'map(select(startswith("obi:"))) | length >= 20' <<<"$attached" >/dev/null || fail "readonly (on): request capture was not attached, so it was not audited"
  else
    jq -e 'map(select(startswith("obi:"))) | length == 0' <<<"$attached" >/dev/null || fail "readonly (off): request capture was attached"
  fi

  # Every file opened for writing or creation is in the state directory.
  # The path that counts is the one the descriptor ended up on, which strace -y prints after the
  # result. The path as written in the call says nothing if a symlink sits in it.
  grep -E '^[0-9]+ +(open|openat|openat2|creat)\(' "$d/trace.log" | grep -E 'O_(WRONLY|RDWR|CREAT|TRUNC|APPEND)|creat\(' | grep -v ' = -1 ' \
    | sed -n 's/.* = [0-9][0-9]*<\(.*\)>$/\1/p' | sed 's/ (deleted)$//' | sort -u > "$d/written-paths" || true
  [ -s "$d/written-paths" ] || fail "readonly ($mode): no write-mode open was found in the trace, so the check saw nothing"
  # The agent is one thread, so every call is on one line. A call split over two lines would slip past the check above.
  ! grep -Eq '(open|openat|openat2|creat)\(.*<unfinished' "$d/trace.log" || fail "readonly ($mode): the trace holds an open split over two lines, which this check cannot judge"
  bad="$(grep -Ev "^$AGENT_STATE(/|\$)|^/dev/null\$" "$d/written-paths" || true)"
  [ -z "$bad" ] || fail "readonly ($mode): opened for writing outside the state directory: $(tr '\n' ' ' <<<"$bad")"
  # Nothing is created, removed, renamed or re-moded outside it either.
  grep -E '^[0-9]+ +(mkdir|mkdirat|rmdir|rename|renameat|renameat2|unlink|unlinkat|symlink|symlinkat|link|linkat|creat|truncate|mknod|mknodat|chmod|fchmodat|chown|fchownat|lchown)\(' "$d/trace.log" \
    | grep -v ' = -1 ' | grep -oE '"[^"]+"' | tr -d '"' | sort -u > "$d/changed-paths" || true
  bad="$(grep -Ev "^$AGENT_STATE(/|\$)" "$d/changed-paths" || true)"
  [ -z "$bad" ] || fail "readonly ($mode): created, removed or changed a path outside the state directory: $(tr '\n' ' ' <<<"$bad")"
  # No write lands under /proc/sys or /sys.
  bad="$(grep -E '^[0-9]+ +write\([0-9]+<(/proc/sys|/sys)' "$d/trace.log" | head -3 || true)"
  [ -z "$bad" ] || fail "readonly ($mode): wrote under /proc/sys or /sys: $bad"
  # No listening or bound internet socket, no tracing of another process, no module load.
  bad="$(grep -E '(bind|listen)\(.*(AF_INET|sin_port|sin6_port)|^[0-9]+ +listen\(|ptrace\(|process_vm_writev\(|init_module\(' "$d/trace.log" | head -3 || true)"
  [ -z "$bad" ] || fail "readonly ($mode): forbidden system call: $bad"
  vm_ssh "$vm" 'diff /root/sysctl.before /root/sysctl.after' > "$d/sysctl.diff" || fail "readonly ($mode): a sysctl changed: $(head -4 "$d/sysctl.diff" | tr '\n' ' ')"
  vm_ssh "$vm" 'diff /root/lsmod.before /root/lsmod.after' > "$d/lsmod.diff" || fail "readonly ($mode): the set of kernel modules changed: $(tr '\n' ' ' < "$d/lsmod.diff")"
  pinned="$(vm_ssh "$vm" 'find /sys/fs/bpf -mindepth 1 -newer /root/marker')"
  [ -z "$pinned" ] || fail "readonly ($mode): left objects on the BPF filesystem: $pinned"
  # Programs that were not loaded before the agent started. systemd loads its own, named sd_*,
  # for the units this test starts, and on newer systems that changes the total. So the check is
  # on the programs themselves, not on how many there are.
  new_progs() { jq -r --slurpfile before "$d/bpf.before.json" '($before[0] | map(.id)) as $old | .[] | select(.id as $i | $old | index($i) | not) | select((.name // "") | startswith("sd_") | not) | "\(.id):\(.type):\(.name // "-")"' "$1"; }
  [ -n "$(new_progs "$d/bpf.during.json")" ] || fail "readonly ($mode): no program of the agent was seen while it ran, so the check after its exit proves nothing"
  left="$(new_progs "$d/bpf.after.json" | tr '\n' ' ')"
  [ -z "$left" ] || fail "readonly ($mode): eBPF programs remain loaded after the agent exited: $left"
  # No application request was altered: none carries a trace header it was not sent with.
  for port in 7001 7002 7003; do
    n="$(vm_ssh "$vm" "$lab traffic get http://$ip:$port/truth" | jq .traceparent_requests)"
    [ "$n" = 0 ] || fail "readonly ($mode): $n requests on port $port carried a traceparent header"
  done
  probes="$(jq -s '[.[] | select(.kind == "stats")] | .[-1].probes_attached | length' "$d/records.jsonl")"
  echo "PASS readonly $mode: $(wc -l < "$d/written-paths") paths written, all under $AGENT_STATE; $probes probes attached and gone after exit"
  stop_chain "$vm"
done

# Raw dumps may only go inside the state directory.
vm_ssh "$vm" 'rm -rf /tmp/outside'
if vm_ssh "$vm" "$agent run --out $AGENT_STATE --l7 --dump-raw-events /tmp/outside/raw --exit-after-s 1" 2> "$out/refusal.err"; then
  fail "readonly: the agent accepted a raw dump directory outside its state directory"
fi
vm_ssh "$vm" 'test ! -e /tmp/outside' || fail "readonly: the refused dump directory was created anyway"
echo "PASS readonly dump-refusal: $(tail -1 "$out/refusal.err")"
"$ROOT/lab/lib/manifest.sh" "$out" true
echo "PASS readonly $vm ($(vm_ssh "$vm" uname -r))"
