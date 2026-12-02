#!/usr/bin/env bash
# Picks the catalogue's cases out of lab/runs/systemd-shop and writes what they are.
#
# For every scenario of the catalogue it takes the newest run of the scenario's current version,
# links it under lab/runs/catalogue/cases/, and lists it in lab/runs/manifest.json with the hash
# of its raw inputs so scoring runs can identify the exact cases.
# usage: manifest.sh
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
. "$here/../../tests/lib.sh"
runs="$ROOT/lab/runs/systemd-shop"
out="$ROOT/lab/runs/catalogue"
rm -rf "$out"; mkdir -p "$out/cases"

entries="$(mktemp)"
missing=0
for file in "$ROOT"/lab/scenarios/systemd-shop/*.toml; do
  id="$(sed -n 's/^id = "\(.*\)"/\1/p' "$file")"
  version="$(sed -n 's/^version = \(.*\)/\1/p' "$file")"
  # Case IDs are random, so the newest run is the one whose baseline started last.
  newest=""; newest_ns=0; attempts=0
  for label in "$runs"/*/key/label.json; do
    [ -f "$label" ] || continue
    started="$(jq -r --arg id "$id" --argjson v "$version" 'select(.scenario_id == $id and .scenario_version == $v) | .baseline_start_ns' "$label")"
    [ -n "$started" ] || continue
    attempts=$((attempts + 1))
    if [ "$started" -gt "$newest_ns" ]; then newest_ns="$started"; newest="$(dirname "$(dirname "$label")")"; fi
  done
  if [ -z "$newest" ]; then echo "no run of $id version $version" >&2; missing=$((missing + 1)); continue; fi
  ln -s "$newest" "$out/cases/$(basename "$newest")"
  jq -c --arg raw "$(sha256sum "$newest/raw/manifest.json" | cut -d' ' -f1)" --argjson attempts "$attempts" \
    '{case_id, scenario_id, scenario_version, split, status, is_control, observed, attempts: $attempts, raw_manifest_sha256: $raw}' "$newest/key/label.json" >> "$entries"
done

jq -s --arg git "$(git -C "$ROOT" rev-parse HEAD)" \
  --arg binaries "$(sha256sum "$ROOT/dist/SHA256SUMS" | cut -d' ' -f1)" \
  --arg images "$(sha256sum "$ROOT/lab/vm/images.lock" | cut -d' ' -f1)" \
  --arg phases "$(jq -r '"\((.slot_ns - .baseline_start_ns) / 1e9 | round)/\((.removed_at_ns - .slot_ns) / 1e9 | round)/\((.end_ns - .removed_at_ns) / 1e9 | round)"' "$(ls "$out"/cases/*/key/label.json | head -1)")" \
  '{target: "systemd-shop", git_revision: $git, binaries_sha256: $binaries, images_lock_sha256: $images, phases_s: $phases, phases_note: "baseline/fault/recovery in seconds, as the first case ran them",
    command: "infr-lab run-suite --dir lab/scenarios/systemd-shop --split dev --seed 1, then --split sealed with no seed", cases: .}' "$entries" > "$ROOT/lab/runs/manifest.json"
rm -f "$entries"
echo "$(jq '.cases | length' "$ROOT/lab/runs/manifest.json") cases in lab/runs/manifest.json"
# A catalogue with a scenario missing is not the catalogue.
[ "$missing" = 0 ] || fail "$missing scenarios have no run"
