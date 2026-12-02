#!/usr/bin/env bash
# Fetch each pinned third-party tree at exactly the commit in PINS.
# The trees are git-ignored and never edited.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
grep -v '^#' "$here/PINS" | while read -r name url sha _note; do
  [ -n "$name" ] || continue
  dir="$here/$name"
  if [ "$(git -C "$dir" rev-parse HEAD 2>/dev/null || true)" = "$sha" ]; then
    echo "$name already at $sha"
    continue
  fi
  rm -rf "$dir"
  git init -q "$dir"
  git -C "$dir" remote add origin "$url"
  git -C "$dir" fetch -q --depth 1 origin "$sha"
  git -C "$dir" -c advice.detachedHead=false checkout -q FETCH_HEAD
  test "$(git -C "$dir" rev-parse HEAD)" = "$sha"
  echo "$name fetched at $sha"
done
