#!/usr/bin/env bash
# The lab server, wiped, holding the two hosts of the page's fixture, records and samples, and one
# collector's telemetry. Writes the page's link, the K at which alpha's records alone had arrived
# (k-records), the K at which alpha's records and samples had and beta's had not (k-alpha), and
# the time and K of everything (latest) to OUT_DIR. OUT_DIR/telemetry.json holds the expected
# answers to Orchard's telemetry queries.
# usage: serve-fixture.sh OUT_DIR
set -euo pipefail
# The link and the token in OUT_DIR open the lab server: readable by this user only. teardown.ts removes them.
umask 077
root="$(cd "$(dirname "$0")/../.." && pwd)"
out="$1"; rm -rf "$out"; mkdir -p "$out"
# The page served is built from the sources under test, not whatever bundle was left.
(cd "$root/ui" && npm_config_cache="$root/target/npm-cache" XDG_CACHE_HOME="$root/target/xdg-cache" pnpm run -s build >/dev/null)
serve="$root/lab/server/serve.sh"
export CARGO_HOME="$root/target/cargo-home" CARGO_TARGET_DIR="$root/target/host"
cargo run -q -p infr-resolve --example ui_fixture -- "$out" >/dev/null
# The server is started once, for its token and its tables, then stopped: recorded files go in
# with `infr-server load --as-recorded`, which stores them through the gateway's own storing.
"$serve" restart >/dev/null
token="$("$serve" api-token)"
"$serve" stop >/dev/null
"$serve" wipe --all >/dev/null
: > "$out/empty.jsonl"
# load RECORDS [SAMPLES]: one step of the fixture, then the server up to be asked.
load() {
  "$serve" stop >/dev/null
  "$serve" load --records "$1" --as-recorded ${2:+--samples "$2"} > /dev/null
  "$serve" start >/dev/null
}
k_now() { curl -sf -H "Authorization: Bearer $token" "http://127.0.0.1:7480/v1/graph" | jq "$1"; }
load "$out/alpha.jsonl"
k_now '.k' > "$out/k-records"
load "$out/empty.jsonl" "$out/alpha-samples.jsonl"
k_now '.k' > "$out/k-alpha"
load "$out/beta.jsonl" "$out/beta-samples.jsonl"
# The telemetry, last: a capture of one collector's requests, kept with the scope its truth names
# (alpha's host), stored as they would have been when they came. Every request must be stored whole.
"$serve" stop >/dev/null
"$serve" load --otlp "$out/otlp" --scope "$(jq -r .sender.scope "$out/telemetry.json")" > "$out/otlp-loaded.json"
jq -e '.torn_segments == 0 and .loaded.requests == 3 and .loaded.refused == 0 and .loaded.rejected_points == 0' "$out/otlp-loaded.json" >/dev/null \
  || { echo "the fixture's telemetry did not load whole: $(cat "$out/otlp-loaded.json")" >&2; exit 1; }
"$serve" start >/dev/null
k_now '{at, k}' > "$out/latest"
"$serve" ui-link > "$out/link"
echo "$token" > "$out/api-token"
