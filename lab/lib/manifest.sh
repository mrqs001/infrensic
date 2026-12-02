#!/usr/bin/env bash
# usage: manifest.sh <out-dir> <command...>
# Runs the command and writes <out-dir>/manifest.json describing exactly what ran.
set -uo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
out="$1"; shift
mkdir -p "$out"
started="$(date -u +%FT%TZ)"
"$@"
rc=$?
ended="$(date -u +%FT%TZ)"
sha() { [ -f "$1" ] && sha256sum "$1" | cut -d' ' -f1 || echo missing; }
guests='{}'
for d in "$root"/lab/vm/state/vms/*/; do
  [ -r "$d/uname" ] || continue
  guests="$(jq -c --arg n "$(basename "$d")" --arg u "$(cat "$d/uname")" --arg m "$(cat "$d/machine-id" 2>/dev/null)" '. + {($n): {uname: $u, machine_id: $m}}' <<<"$guests")"
done
jq -n \
  --arg git_rev "$(git -C "$root" rev-parse HEAD 2>/dev/null)" \
  --argjson git_dirty "$([ -n "$(git -C "$root" status --porcelain 2>/dev/null)" ] && echo true || echo false)" \
  --arg cargo_lock "$(sha "$root/Cargo.lock")" \
  --arg agent "$(sha "$root/dist/infr-agent")" --arg lab "$(sha "$root/dist/infr-lab")" \
  --arg builder "$(cat "$root/dist/BUILDER_IMAGE" 2>/dev/null)" \
  --arg images_lock "$(sha "$root/lab/vm/images.lock")" \
  --arg pins "$(sha "$root/third_party/PINS")" \
  --argjson guests "$guests" --arg command "$*" \
  --arg started "$started" --arg ended "$ended" --argjson exit_code "$rc" \
  '{git_rev: $git_rev, git_dirty: $git_dirty, cargo_lock_sha256: $cargo_lock,
    binaries_sha256: {"infr-agent": $agent, "infr-lab": $lab}, builder_image: $builder,
    images_lock_sha256: $images_lock, third_party_pins_sha256: $pins, guests: $guests,
    command: $command, started: $started, ended: $ended, exit_code: $exit_code}' > "$out/manifest.json"
exit $rc
