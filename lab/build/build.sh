#!/usr/bin/env bash
# Build the static binaries into dist/ and write dist/SHA256SUMS.
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
target=x86_64-unknown-linux-musl
"$root/lab/build/cargo.sh" build --release --locked --target "$target"
mkdir -p "$root/dist"
for bin in infr-agent infr-lab infr-graph; do
  cp "$root/target/$target/release/$bin" "$root/dist/$bin"
done
(cd "$root/dist" && sha256sum infr-agent infr-lab infr-graph > SHA256SUMS)
docker image inspect infr-build --format '{{.Id}}' > "$root/dist/BUILDER_IMAGE"
