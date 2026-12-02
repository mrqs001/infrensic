#!/usr/bin/env bash
# Starts the two databases the server stores in, as containers on this machine, and writes how
# to reach them to lab/runs/server/env. Idempotent. Ports are outside 8000 to 8999.
# usage: up.sh [--wipe] [--clickhouse-memory 2g] [--postgres-memory 512m] [--cpus 2]
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
state="$root/lab/runs/server"; mkdir -p "$state"
state="$(cd "$state" && pwd -P)"
wipe=no; ch_mem=2g; pg_mem=512m; cpus=2
while [ $# -gt 0 ]; do
  case "$1" in
    --wipe) wipe=yes; shift ;;
    --clickhouse-memory) ch_mem="$2"; shift 2 ;;
    --postgres-memory) pg_mem="$2"; shift 2 ;;
    --cpus) cpus="$2"; shift 2 ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
done
CH=infr-server-clickhouse; PG=infr-server-postgres
CH_PORT=19124; PG_PORT=15432
# The ClickHouse image the storage benchmark measured, by digest. PostgreSQL by tag, pinned on first pull.
ch_image="clickhouse/clickhouse-server@$(awk '$1 ~ /^clickhouse/ {print $2}' "$root/bench/engine/images.lock")"
pg_tag="postgres:17.9-alpine"
lock="$root/lab/server/images.lock"
if ! grep -q "^$pg_tag " "$lock" 2>/dev/null; then
  docker pull -q "$pg_tag" >/dev/null
  echo "$pg_tag $(docker image inspect --format '{{index .RepoDigests 0}}' "$pg_tag" | cut -d@ -f2)" >> "$lock"
fi
pg_image="postgres@$(awk -v t="$pg_tag" '$1 == t {print $2}' "$lock")"

if [ "$wipe" = yes ]; then
  docker rm -f "$CH" "$PG" >/dev/null 2>&1 || true
  # The containers write their data as their own users. A throwaway container removes it.
  docker run --rm -v "$state:/s" "$pg_image" sh -c 'rm -rf /s/clickhouse /s/postgres' >/dev/null 2>&1 || true
  rm -f "$state/env"
fi
[ -f "$state/password" ] || (umask 077; head -c 24 /dev/urandom | base64 | tr -dc 'A-Za-z0-9' > "$state/password")
password="$(cat "$state/password")"
mkdir -p "$state/clickhouse" "$state/postgres"

running() { [ "$(docker inspect --format '{{.State.Running}}' "$1" 2>/dev/null)" = true ]; }
if ! running "$CH"; then
  docker rm -f "$CH" >/dev/null 2>&1 || true
  # Keep both bind mounts with the databases when they are launched from a worktree.
  install -m 644 "$root/lab/server/clickhouse-lab.xml" "$state/clickhouse-lab.xml"
  CLICKHOUSE_PASSWORD="$password" docker run -d --name "$CH" --user "$(id -u):$(id -g)" --cpus "$cpus" --memory "$ch_mem" --memory-swap "$ch_mem" \
    -p "127.0.0.1:$CH_PORT:8123" -v "$state/clickhouse:/var/lib/clickhouse" -v "$state/clickhouse-lab.xml:/etc/clickhouse-server/config.d/lab.xml:ro" --ulimit nofile=262144:262144 -e CLICKHOUSE_PASSWORD "$ch_image" >/dev/null
fi
if ! running "$PG"; then
  docker rm -f "$PG" >/dev/null 2>&1 || true
  POSTGRES_PASSWORD="$password" docker run -d --name "$PG" --cpus 1 --memory "$pg_mem" --memory-swap "$pg_mem" \
    -p "127.0.0.1:$PG_PORT:5432" -v "$state/postgres:/var/lib/postgresql/data" -e POSTGRES_PASSWORD -e POSTGRES_DB=infrensic "$pg_image" >/dev/null
fi
for _ in $(seq 60); do
  if curl -fsS "http://127.0.0.1:$CH_PORT/ping" >/dev/null 2>&1 && docker exec "$PG" pg_isready -q -h 127.0.0.1 -U postgres 2>/dev/null; then ready=yes; break; fi
  sleep 1
done
[ "${ready:-no}" = yes ] || { echo "the databases did not come up: $(docker logs --tail 3 "$CH" 2>&1 | tr '\n' ' ') $(docker logs --tail 3 "$PG" 2>&1 | tr '\n' ' ')" >&2; exit 1; }
# A running container can still have the previous startup configuration mounted.
cap=$(docker inspect -f '{{.HostConfig.Memory}}' "$CH")
# The password by a header read from standard input, never in the command's arguments.
budget=$(printf 'header = "X-ClickHouse-User: default"\nheader = "X-ClickHouse-Key: %s"\n' "$password" | curl -fsS -K - --data-binary "
  SELECT toUInt64(anyIf(value, name='max_server_memory_usage')) AS hard,
         toFloat64(anyIf(value, name='max_server_memory_usage_to_ram_ratio')) AS ratio
  FROM system.server_settings
  HAVING ratio > 0 AND ratio < 1 AND hard = toUInt64($cap * ratio)
     AND anyIf(value, name='memory_worker_dynamic_hard_limit') = '0'
     AND anyIf(value, name='memory_worker_use_cgroup') = '1'
     AND anyIf(value, name='memory_worker_correct_memory_tracker') = '1'
  FORMAT TSV" "http://127.0.0.1:$CH_PORT/")
[ -n "$budget" ] || { echo "ClickHouse needs its fixed container memory budget: stop the gateway and $CH, then run up.sh again with the existing resource options" >&2; exit 1; }
(umask 077; cat > "$state/env" <<ENV
export INFR_CLICKHOUSE_URL=http://127.0.0.1:$CH_PORT
export INFR_CLICKHOUSE_PASSWORD=$password
export INFR_POSTGRES_URL=postgres://postgres:$password@127.0.0.1:$PG_PORT/infrensic
ENV
)
echo "databases up: ClickHouse on 127.0.0.1:$CH_PORT ($ch_mem), PostgreSQL on 127.0.0.1:$PG_PORT ($pg_mem). source $state/env"
