#!/usr/bin/env bash
# usage: down.sh <name>|--all   Stops and deletes VMs that live under this project's state directory.
set -euo pipefail
. "$(dirname "$0")/lib.sh"
[ $# -eq 1 ] || die "usage: down.sh <name>|--all"
stop_one() {
  local vm="$STATE/vms/$1"
  [ -d "$vm" ] || return 0
  if vm_running "$1"; then
    local pid; pid="$(cat "$vm/pid")"
    # Only ever signal a QEMU process that this harness started.
    # The name has to be a whole argument, so "web" never matches the process of "web2".
    if tr '\0' '\n' < "/proc/$pid/cmdline" 2>/dev/null | grep -qx "infr-$1"; then
      kill "$pid"
      for _ in $(seq 50); do kill -0 "$pid" 2>/dev/null || break; sleep 0.1; done
      kill -9 "$pid" 2>/dev/null || true
    fi
  fi
  rm -rf "$vm"
  echo "$1 down"
}
if [ "$1" = "--all" ]; then
  # One run of this script per VM, each under that VM's own lock.
  for d in "$STATE"/vms/*/; do [ -d "$d" ] && "$0" "$(basename "$d")"; done
else
  valid_vm_name "$1" || die "not a VM name: '$1'"
  lifecycle_lock "vm-$1" "$0" "$1"
  stop_one "$1"
fi
