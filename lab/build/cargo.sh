#!/usr/bin/env bash
# Run cargo inside the builder container. Everything cargo writes stays under target/.
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
image=infr-build
if ! docker image inspect "$image" >/dev/null 2>&1 || [ "${INFR_REBUILD_IMAGE:-0}" = 1 ]; then
  docker build -q -t "$image" "$root/lab/build" >/dev/null
fi
mkdir -p "$root/target/cargo-home"
exec docker run --rm --user "$(id -u):$(id -g)" \
  -v "$root":/work -w /work \
  -e CARGO_HOME=/work/target/cargo-home -e HOME=/tmp \
  -e CARGO_TERM_COLOR=never \
  ${INFR_DOCKER_ARGS:-} "$image" cargo "$@"
