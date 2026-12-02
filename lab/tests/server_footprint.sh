#!/usr/bin/env bash
# Measure server resource use with a fifteen-minute recording replayed as
# 1, 2 and 30 hosts through the agent's own spool and sender into infr-server, ClickHouse and
# PostgreSQL on this machine. ClickHouse has 2 GB and PostgreSQL 512 MB, each with 2 CPUs.
# The replay runs at SPEED times the records' own pace (10 by default: 90 s a case), so that
# the measurement takes minutes. CPU is reported per second of the records' own time, which
# does not depend on the speed. Memory and request rates are those of the faster pace.
# usage: INFR_LAB_RECORDS=/path/to/records-v2.jsonl server_footprint.sh [hosts...]     Defaults to 1 2 30.
set -euo pipefail
. "$(dirname "$0")/lib.sh"
records="${INFR_LAB_RECORDS:?set INFR_LAB_RECORDS to a 15-minute records-v2.jsonl recording}"
[ -f "$records" ] && [ -r "$records" ] || fail "cannot read the recording at $records"
speed="${SPEED:-10}"
out="$ROOT/lab/runs/server/footprint"; mkdir -p "$out"
serve="$ROOT/lab/server/serve.sh"
CARGO_HOME="$ROOT/target/cargo-home" CARGO_TARGET_DIR="$ROOT/target/host" cargo build -q --release -p infr-agent --bin infr-replay
replay="$ROOT/target/host/release/infr-replay"
span_s="$(jq -s '(.[-1].wall_ns - .[0].wall_ns) / 1e9 | floor' "$records")"
[ -f "$ROOT/lab/runs/server/env" ] || "$ROOT/lab/server/up.sh" >/dev/null
. "$ROOT/lab/runs/server/env"
ch() { docker exec infr-server-clickhouse clickhouse-client --password "$INFR_CLICKHOUSE_PASSWORD" -q "$1"; }
pg() { docker exec infr-server-postgres psql -qtA -U postgres -d infrensic -c "$1"; }
# CPU microseconds and peak memory bytes of a container, from its own cgroup.
cg() { local id; id="$(docker inspect -f '{{.Id}}' "$1")"; local d="/sys/fs/cgroup/system.slice/docker-$id.scope"; echo "$(awk '$1 == "usage_usec" {print $2}' "$d/cpu.stat") $(cat "$d/memory.peak")"; }
# CPU ticks and peak resident kilobytes of the server process.
proc() { local pid; pid="$(cat "$ROOT/lab/runs/server/infr-server.pid")"; echo "$(awk '{print $14 + $15}' "/proc/$pid/stat") $(awk '/^VmHWM/ {print $2}' "/proc/$pid/status")"; }
ticks="$(getconf CLK_TCK)"

[ $# -gt 0 ] || set -- 1 2 30
for hosts in "$@"; do
  case="$out/hosts-$hosts"; rm -rf "$case"; mkdir -p "$case"
  # Each case starts from nothing: no records, fresh processes, so peaks are this case's.
  "$serve" stop
  "$ROOT/lab/server/up.sh" --wipe >/dev/null
  . "$ROOT/lab/runs/server/env"
  "$serve" start
  ( umask 077; for _ in $(seq "$hosts"); do "$serve" token; done > "$case/tokens" )
  read -r ch_cpu0 _ < <(cg infr-server-clickhouse); read -r pg_cpu0 _ < <(cg infr-server-postgres); read -r sv_cpu0 _ < <(proc)

  # The graph, asked every ten seconds while records arrive: how long one answer takes as the log grows.
  export INFR_SERVER=1
  ( while sleep 10; do api /v1/graph | jq -c '{records, read_ms, took_ms}' || true; done ) > "$case/graph-times.jsonl" &
  poller=$!
  "$replay" --records "$records" --hosts "$hosts" --server https://127.0.0.1:7443 --tokens "$case/tokens" --work "$case/work" --speed "$speed" > "$case/replay.jsonl"
  kill "$poller" 2>/dev/null || true
  api /v1/graph | jq -c '{records, read_ms, took_ms}' >> "$case/graph-times.jsonl"

  read -r ch_cpu1 ch_peak < <(cg infr-server-clickhouse); read -r pg_cpu1 pg_peak < <(cg infr-server-postgres); read -r sv_cpu1 sv_peak_kb < <(proc)
  parts="$(ch "SELECT count() FROM system.parts WHERE table = 'infrensic_records' AND active")"
  ch "OPTIMIZE TABLE infrensic_records FINAL"
  read -r rows disk raw < <(ch "SELECT sum(rows), sum(bytes_on_disk), sum(data_uncompressed_bytes) FROM system.parts WHERE table = 'infrensic_records' AND active" | tr '\t' ' ')
  pg_bytes="$(pg "SELECT pg_database_size('infrensic')")"
  jq -n --argjson hosts "$hosts" --argjson speed "$speed" --argjson span "$span_s" \
    --argjson ch_cpu "$(( ch_cpu1 - ch_cpu0 ))" --argjson pg_cpu "$(( pg_cpu1 - pg_cpu0 ))" --argjson sv_ticks "$(( sv_cpu1 - sv_cpu0 ))" --argjson ticks "$ticks" \
    --argjson ch_peak "$ch_peak" --argjson pg_peak "$pg_peak" --argjson sv_peak_kb "$sv_peak_kb" \
    --argjson parts "$parts" --argjson rows "$rows" --argjson disk "$disk" --argjson raw "$raw" --argjson pg_bytes "$pg_bytes" \
    --slurpfile replay "$case/replay.jsonl" --slurpfile graph "$case/graph-times.jsonl" '
    ($replay[-1]) as $r | ($span * $hosts) as $host_s
    | { hosts: $hosts, speed: $speed, replay_s: $r.elapsed_s, records_sent: $r.sent, send_failures: $r.failures, dropped: $r.dropped,
        rows: $rows, parts_before_merge: $parts,
        cpu_ms_per_host_second: { server: ($sv_ticks * 1000 / $ticks / $host_s), clickhouse: ($ch_cpu / 1000 / $host_s), postgres: ($pg_cpu / 1000 / $host_s) },
        peak_mb: { server: ($sv_peak_kb / 1024), clickhouse: ($ch_peak / 1048576), postgres: ($pg_peak / 1048576) },
        disk: { clickhouse_bytes: $disk, uncompressed_bytes: $raw, postgres_bytes: $pg_bytes, per_host_per_day_mb: ($disk / $hosts * 86400 / $span / 1048576) },
        graph: { first: $graph[0], last: $graph[-1], slowest_ms: ([$graph[].took_ms] | max) } }' > "$case/summary.json"
  jq -c . "$case/summary.json"
done
"$serve" stop
