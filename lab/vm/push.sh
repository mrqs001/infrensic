#!/usr/bin/env bash
# usage: push.sh <name> <local> <remote>   Copies a file and verifies its SHA-256 on the guest.
set -euo pipefail
. "$(dirname "$0")/lib.sh"
[ $# -eq 3 ] || die "usage: push.sh <name> <local> <remote>"
name="$1"; local_file="$2"; remote="$3"
# shellcheck disable=SC2046
# Copy beside the target and rename, so a binary that is running can be replaced.
scp $(ssh_opts) -q -P "$(vm_port "$name")" "$local_file" "root@127.0.0.1:$remote.new"
vm_ssh "$name" mv -f "$remote.new" "$remote"
want="$(sha256sum "$local_file" | cut -d' ' -f1)"
got="$(vm_ssh "$name" sha256sum "$remote" | cut -d' ' -f1)"
[ "$want" = "$got" ] || die "checksum mismatch after copying $local_file to $name:$remote"
echo "$name:$remote $got"
