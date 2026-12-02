#!/usr/bin/env bash
# Boots the three lab kernels and proves each can run the agent's embedded eBPF probe.
# Leaves the VMs running for later tests.
set -euo pipefail
. "$(dirname "$0")/lib.sh"
fail() { echo "FAIL $*"; exit 1; }

"$VM_DIR/up.sh" alma8 alma8 11
"$VM_DIR/up.sh" jammy jammy 12
"$VM_DIR/up.sh" trixie trixie 13

for name in alma8 jammy trixie; do
  prefix="$(image_field "$name" kernel_prefix)"
  kernel="$(vm_ssh "$name" uname -r)"
  [[ "$kernel" == "$prefix"* ]] || fail "$name kernel $kernel does not start with $prefix"
  vm_ssh "$name" test -r /sys/kernel/btf/vmlinux || fail "$name has no BTF"
  [ "$(vm_ssh "$name" systemd-detect-virt)" = kvm ] || fail "$name is not KVM-accelerated"
  vm_ssh "$name" 'test -d /sys/kernel/tracing/events/sock/inet_sock_set_state || test -d /sys/kernel/debug/tracing/events/sock/inet_sock_set_state' \
    || fail "$name lacks the inet_sock_set_state tracepoint"
  for sym in tcp_connect inet_csk_accept; do
    vm_ssh "$name" "grep -qw $sym /proc/kallsyms" || fail "$name lacks kernel symbol $sym"
  done
  "$VM_DIR/push.sh" "$name" "$ROOT/dist/infr-agent" /root/infr-agent >/dev/null
  vm_ssh "$name" chmod +x /root/infr-agent
  probe="$(vm_ssh "$name" /root/infr-agent probe-load 2>&1)" || fail "$name probe-load: $probe"
  [[ "$probe" =~ ^probe-load\ ok\ events=[1-9] ]] || fail "$name probe-load printed: $probe"
  guest_s="$(vm_ssh "$name" date +%s)"; host_s="$(date +%s)"
  skew=$((guest_s - host_s)); [ "${skew#-}" -le 1 ] || fail "$name clock is $skew s from the workstation"
  awk -v k="$name" -v u="$kernel" '$1 == k && NF == 5 { print $0, u; next } { print }' "$VM_DIR/images.lock" > "$VM_DIR/images.lock.tmp" && mv "$VM_DIR/images.lock.tmp" "$VM_DIR/images.lock"
  echo "PASS $name ($kernel, $probe)"
done

ids="$(for n in alma8 jammy trixie; do vm_ssh "$n" cat /etc/machine-id; done | sort -u | wc -l)"
[ "$ids" -eq 3 ] || fail "machine-ids are not distinct"

vm_ssh jammy 'timeout 5 bash -c "exec 3<>/dev/tcp/10.77.0.13/22"' || fail "no TCP from jammy to trixie over the lab NIC"
vm_ssh trixie 'timeout 5 bash -c "exec 3<>/dev/tcp/10.77.0.12/22"' || fail "no TCP from trixie to jammy over the lab NIC"
vm_ssh alma8 'timeout 5 bash -c "exec 3<>/dev/tcp/10.77.0.13/22"' || fail "no TCP from alma8 to trixie over the lab NIC"
echo "PASS lab-network"

before="$(pgrep -fc 'qemu-system-x86_64.*-name infr-' || true)"
"$VM_DIR/up.sh" trixie trixie 13 >/dev/null
after="$(pgrep -fc 'qemu-system-x86_64.*-name infr-' || true)"
[ "$before" = "$after" ] || fail "second up.sh started another QEMU ($before -> $after)"
echo "PASS idempotent"
