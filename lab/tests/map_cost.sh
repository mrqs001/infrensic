#!/usr/bin/env bash
# Compare answer cost as history grows. The input is a fifteen-minute recording.
# Play it once, twice and four times into empty stores for 15, 30 and 60 minutes
# of continuous history. The bulk loader batches each host's records through
# the gateway (BATCH_S=300 seconds by default). LOAD=replay uses the agent's
# sender instead, at SPEED times their pace (20 by default): about six minutes a case.
# With ingest stopped, each store is asked at its newest scan and at a fixed time fifteen
# minutes in, three times each, and the middle answer kept. Every answer asked is also made
# from every record and compared.
#   one        1 host.
#   thirty     30 hosts. Compared with every record at fifteen minutes only: an hour is 4 M records.
#   restarts   1 host whose agent restarts at each playing, every fifteen minutes.
#   truncated  1 host whose checkpoints are all cut short, so none proves anything gone.
# Pass, for each case: the newest answer with an hour of history takes no more than one and a half
# times the one with fifteen minutes. The answer fifteen minutes in is compared between thirty
# minutes and an hour of history, by the same bound: with fifteen, that moment is the end of the
# history and nothing after it is there to read. The script exits non-zero on any FAIL.
# usage: INFR_LAB_RECORDS=/path/to/records-v2.jsonl map_cost.sh [case...]     Defaults to all four.
set -euo pipefail
. "$(dirname "$0")/lib.sh"
export INFR_SERVER=1
records="${INFR_LAB_RECORDS:?set INFR_LAB_RECORDS to a 15-minute records-v2.jsonl recording}"
[ -f "$records" ] && [ -r "$records" ] || fail "cannot read the recording at $records"
speed="${SPEED:-20}" how="${LOAD:-bulk}" batch_s="${BATCH_S:-300}"
out="$ROOT/lab/runs/server/map-cost"; mkdir -p "$out"
serve="$ROOT/lab/server/serve.sh"
export CARGO_HOME="$ROOT/target/cargo-home" CARGO_TARGET_DIR="$ROOT/target/host"
cargo build -q --release -p infr-agent --bin infr-replay
cargo build -q --release -p infr-resolve --bin infr-graph
replay="$ROOT/target/host/release/infr-replay"; graph="$ROOT/target/host/release/infr-graph"
ch() { . "$ROOT/lab/runs/server/env"; docker exec infr-server-clickhouse clickhouse-client --password "$INFR_CLICKHOUSE_PASSWORD" -q "$1"; }
server_pid() { cat "$ROOT/lab/runs/server/infr-server.pid"; }
rss_kb() { awk '/^VmRSS/ {print $2}' "/proc/$(server_pid)/status"; }

# measure DIR LABEL AT K: one answer, and what it cost.
measure() {
  local dir="$1" label="$2" at="$3" k="$4" since base peak answer
  ch "SYSTEM FLUSH LOGS" >/dev/null
  since="$(ch "SELECT now64(6)")"
  base="$(rss_kb)"
  ( while true; do rss_kb; sleep 0.02; done ) > "$dir/rss.tmp" 2>/dev/null &
  local sampler=$!
  answer="$(api "/v1/graph?at=$at&k=$k")" || fail "no answer at $at by K $k"
  kill "$sampler" 2>/dev/null; wait "$sampler" 2>/dev/null || true
  peak="$(sort -n "$dir/rss.tmp" | tail -1)"; peak="${peak:-$base}"
  ch "SYSTEM FLUSH LOGS" >/dev/null
  local parts; parts="$(ch "SELECT count() FROM system.parts WHERE table = 'infrensic_records' AND active")"
  read -r rows bytes queries < <(ch "SELECT sum(read_rows), sum(read_bytes), count() FROM system.query_log WHERE type = 'QueryFinish' AND event_time_microseconds >= '$since' AND query NOT LIKE '%query_log%' AND query NOT LIKE 'SYSTEM%'" | tr '\t' ' ')
  jq -c --arg label "$label" --argjson rss_base "$base" --argjson rss_peak "$peak" --argjson rows "$rows" --argjson bytes "$bytes" --argjson queries "$queries" --argjson parts "$parts" \
    '{label: $label, k: .k, at: .at, records: .records, workloads: (.graph.workloads | length), edges: (.graph.edges | length), read_ms: .read_ms, took_ms: .took_ms, clickhouse_rows: $rows, clickhouse_bytes: $bytes, clickhouse_queries: $queries, table_parts: $parts, server_mb_extra: (($rss_peak - $rss_base) / 1024 | floor)}' <<<"$answer"
}

# The middle of three answers, by time taken.
middle() { for _ in 1 2 3; do measure "$@"; done | jq -s -c 'sort_by(.took_ms) | .[1]'; }

# same DIR NAME AT K: the answer from what was fetched is the answer from every record.
same() {
  local dir="$1" name="$2" at="$3" k="$4"
  [ -f "$dir/all.jsonl" ] || api "/v1/records?k=$k" > "$dir/all.jsonl"
  "$graph" show "$dir/all.jsonl" --at "$at" | jq -S . > "$dir/$name.full.json"
  api "/v1/graph?at=$at&k=$k" | jq -S .graph > "$dir/$name.fetched.json"
  cmp -s "$dir/$name.full.json" "$dir/$name.fetched.json" || { diff "$dir/$name.full.json" "$dir/$name.fetched.json" | head -20; echo "FAIL $name: the answer from what was fetched is not the answer from every record"; return 1; }
  rm -f "$dir/$name.full.json" "$dir/$name.fetched.json"
}

# load DIR HOSTS PLAYS OPTIONS...: an empty store, filled by the replay, with nothing more being sent.
load() {
  local dir="$1" hosts="$2" plays="$3"; shift 3
  rm -rf "$dir"; mkdir -p "$dir"
  "$serve" stop >/dev/null; "$ROOT/lab/server/up.sh" --wipe >/dev/null
  if [ "$how" = bulk ]; then
    "$serve" load --records "$records" --hosts "$hosts" --plays "$plays" --batch-s "$batch_s" "$@" > "$dir/load.json" || fail "the load into $dir failed"
    "$serve" start >/dev/null
    export INFR_API_TOKEN="$(api_token)"
  else
    "$serve" start >/dev/null
    export INFR_API_TOKEN="$(api_token)"
    ( umask 077; for _ in $(seq "$hosts"); do "$serve" token; done > "$dir/tokens" )
    "$replay" --records "$records" --hosts "$hosts" --server https://127.0.0.1:7443 --tokens "$dir/tokens" --work "$dir/work" --speed "$speed" --repeat "$plays" "$@" | tail -1 > "$dir/load.json" || fail "the replay into $dir failed"
    rm -rf "$dir/work"
  fi
}

# run_case CASE HOSTS OPTIONS...: prints one line per answer and returns non-zero on a FAIL.
run_case() {
  local case="$1" hosts="$2"; shift 2
  local failed=0 fixed=""
  rm -rf "${out:?}/$case"; mkdir -p "$out/$case"
  for plays in 1 2 4; do
    local dir="$out/$case/$((plays * 15))min"
    load "$dir" "$hosts" "$plays" "$@"
    local end newest; end="$(api "/v1/graph?at=newest" | jq '.k')"; newest="$(api "/v1/graph?at=newest&k=$end" | jq '.at')"
    # Fifteen minutes in: the newest scan of the fifteen-minute store, the same moment in both.
    [ -n "$fixed" ] || fixed="$newest"
    middle "$dir" "newest, $((plays * 15)) min of history" newest "$end" | jq -c --arg case "$case" --argjson plays "$plays" '{case: $case, plays: $plays, asked: "newest"} + .'
    middle "$dir" "15 min in, $((plays * 15)) min of history" "$fixed" "$end" | jq -c --arg case "$case" --argjson plays "$plays" '{case: $case, plays: $plays, asked: "15 min in"} + .'
    if [ "$hosts" = 1 ] || [ "$plays" = 1 ]; then
      same "$dir" newest "$newest" "$end" >&2 || failed=1
      same "$dir" fixed "$fixed" "$end" >&2 || failed=1
      echo "{\"case\":\"$case\",\"plays\":$plays,\"same_as_every_record\":$([ "$failed" = 0 ] && echo true || echo false)}"
    fi
    rm -f "$dir/all.jsonl" "$dir/rss.tmp"
  done
  return "$failed"
}

[ $# -gt 0 ] || set -- one thirty restarts truncated
status=0
for case in "$@"; do
  case "$case" in
    one) run_case one 1 ;;
    thirty) run_case thirty 30 ;;
    restarts) run_case restarts 1 --restart ;;
    truncated) run_case truncated 1 --truncated-checkpoints ;;
    *) fail "no case $case" ;;
  esac > "$out/$case.jsonl" || status=1
  cat "$out/$case.jsonl"
  # Both times asked: the hour's answer against the quarter hour's.
  jq -s -r --arg c "$case" '
    [.[] | select(.asked)] | group_by(.asked)[] |
    (if .[0].asked == "newest" then 1 else 2 end) as $from |
    (map(select(.plays == $from))[0].took_ms) as $a | (map(select(.plays == 4))[0].took_ms) as $b |
    "\(if ($a | type) == "number" and ($b | type) == "number" and $b <= ([$a, 1] | max) * 1.5 then "PASS" else "FAIL" end) \($c), \(.[0].asked): \($a) ms with \($from * 15) min of history, \($b) ms with 60 min"' "$out/$case.jsonl" | tee "$out/$case.verdict"
  ! grep -q '^FAIL' "$out/$case.verdict" || status=1
done
"$serve" stop >/dev/null
exit "$status"
