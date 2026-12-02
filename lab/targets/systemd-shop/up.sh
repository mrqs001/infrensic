#!/usr/bin/env bash
# The systemd shop: three small VMs on three kernels, each with one service, the agent, a
# metrics scraper and a change watcher.
#
#   shop-front  AlmaLinux 8, kernel 4.18   front on 7001, reached from the workstation at 127.0.0.1:17081
#   shop-mid    Ubuntu 22.04, kernel 5.15  mid on 7002
#   shop-back   Debian 13, kernel 6.12     back on 7003, with its access log on a 64 MB disk of its own
#
# usage: up.sh [--recreate]     --recreate deletes the three VMs first and clears the DIRTY marker.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
. "$here/../../tests/lib.sh"
runs="$ROOT/lab/runs/systemd-shop"

if [ "${1:-}" = "--recreate" ]; then
  for vm in shop-front shop-mid shop-back; do "$VM_DIR/down.sh" "$vm" >/dev/null; done
  rm -f "$runs/DIRTY"
fi

"$VM_DIR/up.sh" shop-front alma8 31 --fwd 17081:7001 >/dev/null
"$VM_DIR/up.sh" shop-mid jammy 32 >/dev/null
"$VM_DIR/up.sh" shop-back trixie 33 >/dev/null

install_host() {  # vm service
  local vm="$1" service="$2"
  push_build "$vm"
  "$VM_DIR/push.sh" "$vm" "$here/scrape.sh" /usr/local/bin/infr-scrape.sh >/dev/null
  "$VM_DIR/push.sh" "$vm" "$here/watch-changes.sh" /usr/local/bin/infr-watch-changes.sh >/dev/null
  for unit in "$service" infr-agent infr-scrape infr-watch; do
    "$VM_DIR/push.sh" "$vm" "$here/units/$unit.service" "/etc/systemd/system/$unit.service" >/dev/null
  done
  vm_ssh "$vm" "
    set -e
    chmod +x /usr/local/bin/infr-scrape.sh /usr/local/bin/infr-watch-changes.sh
    mkdir -p /var/log/shop /var/lib/infr-lab /var/lib/infr-agent-lab
    # On AlmaLinux, files copied in keep a label systemd may not execute.
    command -v restorecon >/dev/null 2>&1 && restorecon -R /usr/local/bin /etc/systemd/system >/dev/null 2>&1 || true
    if [ '$service' = back ] && ! mountpoint -q /srv/back; then
      mkdir -p /srv/back
      [ -f /var/lib/infr-lab/back.img ] || { truncate -s 64M /var/lib/infr-lab/back.img && mkfs.ext4 -q /var/lib/infr-lab/back.img; }
      mount -o loop /var/lib/infr-lab/back.img /srv/back
    fi
    # The network faults run on mid's and back's hosts. They need tc and the netem scheduler,
    # which cloud kernels ship in a separate package.
    if [ '$service' != front ] && ! modprobe sch_netem 2>/dev/null; then
      DEBIAN_FRONTEND=noninteractive apt-get install -y -q linux-modules-extra-\$(uname -r) >/dev/null 2>&1 || true
      modprobe sch_netem
    fi
    [ '$service' = front ] || command -v tc >/dev/null
    systemctl daemon-reload
    systemctl enable -q --now $service infr-agent infr-scrape infr-watch
    # A script that changed since the last run only takes effect after a restart.
    systemctl restart infr-scrape infr-watch
    systemctl is-active -q $service infr-agent infr-scrape infr-watch"
}
install_host shop-back back
install_host shop-mid mid
install_host shop-front front

# What proves, later, that these are still the same three guests.
for vm in shop-front shop-mid shop-back; do echo "$vm $(vm_ssh "$vm" cat /etc/machine-id)"; done > "$STATE/systemd-shop.ids"

for _ in $(seq 30); do
  curl -fsS -o /dev/null --max-time 2 http://127.0.0.1:17081/call && { echo "systemd-shop up: $(tr '\n' ' ' < "$STATE/systemd-shop.ids")"; exit 0; }
  sleep 1
done
fail "the shop does not answer on 127.0.0.1:17081"
