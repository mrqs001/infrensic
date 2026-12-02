#!/usr/bin/env bash
# Gate G1: OBI's vendored kernel programs load, attach and deliver events from the Rust agent,
# with no edit to any vendored file.
# usage: obi_gate.sh <vm>
set -euo pipefail
. "$(dirname "$0")/lib.sh"
vm="${1:?usage: obi_gate.sh <vm>}"
ensure_vm "$vm"; push_build "$vm"

[ -z "$(git -C "$ROOT/third_party/obi" status --porcelain)" ] || fail "third_party/obi has local changes"

ip="$(lab_ip "$vm")"
start_chain "$vm"
requests=200

# The agent must leave nothing behind on the BPF filesystem. Start from a known state.
vm_ssh "$vm" 'rm -f /sys/fs/bpf/traces_ctx_v1; find /sys/fs/bpf -mindepth 1 | sort > /root/bpffs.before'

# Run 1: HTTP traffic through three hops while the loader counts raw events.
vm_ssh "$vm" "(/usr/local/bin/infr-agent obi-load --secs 9 > /root/obi-traffic.out 2>&1 &); sleep 2;
  /usr/local/bin/infr-lab traffic drive --name driver --instance driver-1 --target http://$ip:7001 --rate 50 --duration 4 --out /root/drive.jsonl >/dev/null; sleep 8"
out="$(vm_ssh "$vm" cat /root/obi-traffic.out)"
grep -q '^obi-load ok' <<<"$out" || { echo "$out" | grep -E '^libbpf: (prog|map|failed)|invalid|obi-load' | tail -8; fail "$vm: OBI programs did not load"; }
attached="$(sed -n 's/.* attached=\([0-9]*\).*/\1/p' <<<"$out")"
http="$(awk '/^event type=6 /{sub("count=","",$4); n+=$4} END{print n+0}' <<<"$out")"
# Each request is seen as a server event and a client event on each of three hops.
want=$((requests * 6))
[ "$http" -gt 0 ] || fail "$vm: no HTTP events arrived"
# Native OBI misses about one request per new connection on this traffic. 95 percent leaves room for that and no more.
[ "$((http * 100))" -ge "$((want * 95))" ] || fail "$vm: only $http of $want HTTP events arrived"

# Run 2: no HTTP traffic. There must be no HTTP event.
stop_chain "$vm"
idle="$(vm_ssh "$vm" '/usr/local/bin/infr-agent obi-load --secs 4 2>&1' | awk '/^event type=6 /{sub("count=","",$4); n+=$4} END{print n+0}')"
[ "$idle" -eq 0 ] || fail "$vm: $idle HTTP events with no HTTP traffic"

pinned="$(vm_ssh "$vm" 'find /sys/fs/bpf -mindepth 1 | sort | comm -13 /root/bpffs.before -')"
[ -z "$pinned" ] || fail "$vm: loading OBI left pinned objects behind: $pinned"

echo "PASS G1 $vm ($(cat "$STATE/vms/$vm/uname")): attached=$attached http_events=$http of $want expected, idle=$idle"
