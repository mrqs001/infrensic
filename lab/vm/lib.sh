# Shared helpers for the VM scripts. Source this file, do not run it.
VM_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$VM_DIR/../.." && pwd)"
STATE="$VM_DIR/state"
KEY="$STATE/id_ed25519"
LAB_NET_GROUP="230.0.0.77"
LAB_NET_PORT="${INFR_LAB_NET_PORT:-17777}"

die() { echo "error: $*" >&2; exit 1; }

# Value of <field> in section [<key>] of images.toml.
image_field() {
  awk -v key="[$1]" -v field="$2" '
    $0 == key { on = 1; next }
    /^\[/ { on = 0 }
    on && $1 == field { sub(/^[^=]*= *"/, ""); sub(/"$/, ""); print; exit }
  ' "$VM_DIR/images.toml"
}

# A VM name becomes a directory under the state directory that the scripts create and delete,
# so it must be one plain path component.
valid_vm_name() { [[ "$1" =~ ^[a-z0-9][a-z0-9-]{0,30}$ ]]; }

# Runs the calling script again under a lock, so two scripts never create or delete the same VM
# at once. usage: lifecycle_lock <lock name> "$0" <the script's original arguments>
# The lock belongs to the flock process and not to the script, because a file descriptor held by
# the script would be inherited by the QEMU it starts, and the lock would then last as long as the VM.
lifecycle_lock() {
  local name="$1"; shift
  [ "${INFR_LIFECYCLE_LOCK:-}" = "$name" ] && return 0
  mkdir -p "$STATE/locks"
  INFR_LIFECYCLE_LOCK="$name" exec flock -o "$STATE/locks/$name.lock" "$@"
}

vm_running() {
  local pidfile="$STATE/vms/$1/pid"
  [ -r "$pidfile" ] && kill -0 "$(cat "$pidfile")" 2>/dev/null
}

ssh_opts() {
  echo -F /dev/null -i "$KEY" -o IdentitiesOnly=yes -o StrictHostKeyChecking=no \
    -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR -o ConnectTimeout=5 -o BatchMode=yes
}

vm_port() {
  local f="$STATE/vms/$1/ssh_port"
  [ -r "$f" ] || die "no VM named $1"
  cat "$f"
}

vm_ssh() {
  local name="$1"; shift
  # shellcheck disable=SC2046
  ssh $(ssh_opts) -p "$(vm_port "$name")" root@127.0.0.1 "$@"
}
