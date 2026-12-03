#!/usr/bin/env bash
# Build the Noble x86-64 release from this checkout and the repository's two image locks.
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
export CARGO_HOME="${CARGO_HOME:-$root/target/cargo-home}"
target_parent=${CARGO_TARGET_DIR:-$root/target/host}
test "$(uname -sm)" = "Linux x86_64" || { echo "Build this release on x86-64 Linux." >&2; exit 1; }
pin=$(awk '$1 == "obi" {print $3}' third_party/PINS)
if [ "$(git -C third_party/obi rev-parse HEAD 2>/dev/null || true)" != "$pin" ]; then
  echo 'Fetch the pinned BPF sources with third_party/fetch.sh before building.' >&2; exit 1
fi
commit=$(git rev-parse HEAD)
for repo in . third_party/obi; do
  changes=$(git -C "$repo" status --porcelain --untracked-files=all)
  if [ -n "$changes" ]; then
    case $repo in .) name="release checkout" ;; *) name="BPF checkout" ;; esac
    echo "The $name has uncommitted changes. Commit or remove them before building." >&2; exit 1
  fi
done
mkdir -p "$target_parent" "$root/dist"
stage=$(mktemp -d "$root/dist/.release.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
private_target=$(mktemp -d "$target_parent/infrensic-release.XXXXXXXX")
trap 'rm -rf "$stage" "$private_target"' EXIT
export CARGO_TARGET_DIR=$private_target
# Check out objects by ID. Even ignored local headers cannot become compiler inputs.
git clone -q --no-checkout --shared "$root" "$stage/source"
git -C "$stage/source" checkout -q --detach "$commit"
git clone -q --no-checkout --shared "$root/third_party/obi" "$stage/source/third_party/obi"
git -C "$stage/source/third_party/obi" checkout -q --detach "$pin"
cd "$stage/source"
built=$stage/cargo.json
export RUSTFLAGS="-C link-arg=-Wl,--build-id=0x$commit"
unset CARGO_ENCODED_RUSTFLAGS INFR_OBI_NO_SHIM
cargo build --locked --release --bin infr-server --bin infr-agent --bin infr --message-format=json-render-diagnostics >"$built"
exe_of() { jq -r --arg n "$1" 'select(.reason == "compiler-artifact" and .target.name == $n and .executable != null) | .executable' "$built" | tail -1; }
(
  cd ui
  # pnpm ends with status 1 when it has installed everything and only declined a build script
  # (esbuild's): the install is whole when its lock file is the repository's.
  cmp -s pnpm-lock.yaml node_modules/.pnpm/lock.yaml || pnpm install --frozen-lockfile || cmp -s pnpm-lock.yaml node_modules/.pnpm/lock.yaml
  pnpm --config.verify-deps-before-run=false run build
)
bundle=$stage/infrensic
mkdir -p "$bundle"/{bin,ui}
for bin in infr-server infr-agent infr; do
  src=$(exe_of "$bin")
  [ -x "$src" ] || { echo "cargo did not name the $bin it built." >&2; exit 1; }
  if [[ $src != "$private_target/"* ]] || ! readelf -n "$src" | grep -Fx "    Build ID: $commit" >/dev/null; then
    echo "$bin does not carry release commit $commit from its private build." >&2; exit 1
  fi
  needed=$(readelf --version-info "$src" | sed -nE 's/.*Name: GLIBC_([0-9.]+) .*/\1/p' | sort -V | tail -1)
  if [ "$(printf '%s\n' "$needed" 2.39 | sort -V | tail -1)" != 2.39 ]; then
    echo "$bin requires glibc $needed. Build on Ubuntu 24.04 or a compatible build host." >&2; exit 1
  fi
  install -m 755 "$src" "$bundle/bin/"
done
cp -R ui/dist "$bundle/ui/"
printf '%s\n' "$commit" > "$bundle/BUILD"
grep -Fq "data-build=\"$(cat "$bundle/BUILD")\"" "$bundle/ui/dist/index.html"
cp -R packaging/{units,collector,install,runtime.py,server.py,owner.py,ready.py,agent.py,doctor.py,snapshot.py,inventory.py,lifecycle.py} "$bundle/"
cp docs/install.md lab/server/clickhouse-lab.xml "$bundle/"
install -m 0644 LICENSE docs/credits.md "$bundle/"
git rev-list HEAD > "$bundle/ancestors"
cat bench/engine/images.lock lab/server/images.lock > "$bundle/images.lock"
(
  cd "$bundle"
  find . -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum > "$stage/manifest"
  mv "$stage/manifest" SHA256SUMS
  ./install verify
  cat SHA256SUMS
)
archive=infrensic-linux-x86_64.tar.gz
tar -C "$stage" -czf "$stage/$archive" infrensic
(cd "$stage" && sha256sum "$archive" > "$archive.sha256")
mv "$stage/$archive" "$stage/$archive.sha256" "$root/dist/"
cat "$root/dist/$archive.sha256"
