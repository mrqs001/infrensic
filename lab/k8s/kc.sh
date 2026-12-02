#!/usr/bin/env bash
# kubectl against the lab cluster, run inside its server node. It cannot reach any other cluster.
set -euo pipefail
. "$(dirname "$0")/../vm/lib.sh"
# Quote each argument once more, because the remote shell parses the command line again.
vm_ssh k3s-1 "k3s kubectl $(printf '%q ' "$@")"
