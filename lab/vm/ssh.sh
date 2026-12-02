#!/usr/bin/env bash
# usage: ssh.sh <name> <command...>   Runs a command as root on a lab VM.
set -euo pipefail
. "$(dirname "$0")/lib.sh"
[ $# -ge 2 ] || die "usage: ssh.sh <name> <command...>"
vm_ssh "$@"
