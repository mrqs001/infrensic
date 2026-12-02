#!/usr/bin/env bash
# Boot a lab VM, or do nothing if it is already running with the same settings.
# usage: up.sh <name> <image> <octet> [--cpus N] [--mem-mb M] [--disk-gb G] [--fwd <host-port>:<guest-port>]...
set -euo pipefail
. "$(dirname "$0")/lib.sh"

[ $# -ge 3 ] || die "usage: up.sh <name> <image> <octet> [--cpus N] [--mem-mb M] [--disk-gb G] [--fwd H:G]..."
original_args=("$@")
name="$1"; image="$2"; octet="$3"; shift 3
cpus=2; mem=2048; disk=20; fwds=()
while [ $# -gt 0 ]; do
  case "$1" in
    --cpus) cpus="$2"; shift 2 ;;
    --mem-mb) mem="$2"; shift 2 ;;
    --disk-gb) disk="$2"; shift 2 ;;
    --fwd) fwds+=("$2"); shift 2 ;;
    *) die "unknown option $1" ;;
  esac
done
valid_vm_name "$name" || die "not a VM name: '$name'"
valid_vm_name "$image" || die "not an image name: '$image'"
[[ "$octet" =~ ^[0-9]+$ ]] && [ "$octet" -ge 2 ] && [ "$octet" -le 254 ] || die "octet must be 2..254"
for f in "${fwds[@]:-}"; do
  [ -z "$f" ] && continue
  hp="${f%%:*}"
  [ "$hp" -ge 8000 ] && [ "$hp" -le 8999 ] && die "host port $hp is in 8000-8999, which the lab reserves on the host"
done

lifecycle_lock "vm-$name" "$0" "${original_args[@]}"
vm="$STATE/vms/$name"
config="image=$image octet=$octet cpus=$cpus mem=$mem disk=$disk fwd=${fwds[*]:-}"
if vm_running "$name"; then
  [ "$(cat "$vm/config")" = "$config" ] || die "$name is running with different settings; run down.sh $name first"
  echo "$name already running"
  exit 0
fi

# No KVM, no VM. An unaccelerated guest would give meaningless timings.
[ -r /dev/kvm ] && [ -w /dev/kvm ] || die "/dev/kvm is not usable by $(id -un)"

url="$(image_field "$image" url)"
[ -n "$url" ] || die "unknown image $image"
mkdir -p "$STATE/images" "$STATE/vms"
[ -f "$KEY" ] || ssh-keygen -q -t ed25519 -N '' -C infr-lab -f "$KEY"

# Download once, then pin by checksum. A changed upstream file never slips in silently.
# Two VMs of one image may be starting at once. The lock is dropped and its descriptor closed
# before QEMU starts.
exec {image_fd}>"$STATE/images/$image.lock"; flock "$image_fd"
img="$STATE/images/$image.qcow2"
lock="$VM_DIR/images.lock"
touch "$lock"
if [ ! -f "$img" ]; then
  echo "downloading $image"
  curl -fsSL -o "$img.part" "$url"
  mv "$img.part" "$img"
fi
sum="$(sha256sum "$img" | cut -d' ' -f1)"
locked="$(awk -v k="$image" '$1 == k { print $2 }' "$lock")"
if [ -z "$locked" ]; then
  modified="$(curl -fsSI -L "$url" | awk 'tolower($1) == "last-modified:" { sub(/^[^:]*: */, ""); gsub(/\r/, ""); gsub(/ /, "_"); print }' | tail -1)"
  echo "$image $sum $(stat -c %s "$img") ${modified:-unknown} $url" >> "$lock"
elif [ "$locked" != "$sum" ]; then
  die "$img does not match images.lock ($locked). Refresh the lock on purpose or delete the file."
fi

flock -u "$image_fd"; exec {image_fd}>&-
rm -rf "$vm"
mkdir -p "$vm/ci"
qemu-img create -q -f qcow2 -F qcow2 -b "$img" "$vm/disk.qcow2" "${disk}G"

hex="$(printf '%02x' "$octet")"
mac_up="52:54:00:76:00:$hex"
mac_lab="52:54:00:77:00:$hex"
sed -e "s|@NAME@|$name|g" -e "s|@PUBKEY@|$(cat "$KEY.pub")|g" "$VM_DIR/cloud-init/user-data.tmpl" > "$vm/ci/user-data"
printf 'instance-id: infr-%s-%s\nlocal-hostname: %s\n' "$name" "$(date +%s)" "$name" > "$vm/ci/meta-data"
cat > "$vm/ci/network-config" <<NET
version: 2
ethernets:
  uplink:
    match: {macaddress: "$mac_up"}
    dhcp4: true
  lab:
    match: {macaddress: "$mac_lab"}
    addresses: [10.77.0.$octet/24]
NET
xorriso -as mkisofs -quiet -o "$vm/seed.iso" -V cidata -J -r "$vm/ci/user-data" "$vm/ci/meta-data" "$vm/ci/network-config" 2>/dev/null

port=$((2200 + octet))
hostfwd="hostfwd=tcp:127.0.0.1:$port-:22"
for f in "${fwds[@]:-}"; do
  [ -z "$f" ] && continue
  hostfwd+=",hostfwd=tcp:127.0.0.1:${f%%:*}-:${f##*:}"
done

# NIC 1: user-mode network for internet and forwards. NIC 2: the lab segment, a
# multicast socket bound to loopback so lab frames never reach the LAN.
qemu-system-x86_64 \
  -name "infr-$name" -machine q35,accel=kvm -cpu host -smp "$cpus" -m "$mem" \
  -drive "file=$vm/disk.qcow2,if=virtio,format=qcow2" \
  -drive "file=$vm/seed.iso,if=virtio,format=raw,readonly=on" \
  -netdev "user,id=n0,$hostfwd" -device "virtio-net-pci,netdev=n0,mac=$mac_up" \
  -netdev "socket,id=n1,mcast=$LAB_NET_GROUP:$LAB_NET_PORT,localaddr=127.0.0.1" -device "virtio-net-pci,netdev=n1,mac=$mac_lab" \
  -device virtio-rng-pci -rtc base=utc -display none \
  -serial "file:$vm/console.log" -daemonize -pidfile "$vm/pid"

echo "$config" > "$vm/config"
echo "$port" > "$vm/ssh_port"
echo "$octet" > "$vm/octet"

deadline=$((SECONDS + 300))
until vm_ssh "$name" true 2>/dev/null; do
  [ $SECONDS -lt $deadline ] || die "$name did not accept SSH within 300 s; see $vm/console.log"
  vm_running "$name" || die "$name exited during boot; see $vm/console.log"
  sleep 2
done
vm_ssh "$name" 'cloud-init status --wait >/dev/null 2>&1 || true'
vm_ssh "$name" cat /etc/machine-id > "$vm/machine-id"
vm_ssh "$name" uname -r > "$vm/uname"
echo "$name up: $(cat "$vm/uname"), 10.77.0.$octet, ssh port $port"
