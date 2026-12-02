#!/usr/bin/env bash
# Runs infr-server on this machine against the databases lab/server/up.sh started.
# Agents in the lab's guests reach it at https://10.0.2.2:7443, which QEMU's user network
# takes to this machine's loopback. Nothing listens on any other address. The API is on
# http://127.0.0.1:7480. Applications' OTLP is taken on https://127.0.0.1:4318, which guests
# reach at https://10.0.2.2:4318; a sender needs a token from `serve.sh ingest-token`.
# The API answers only with the token in lab/runs/server/data/api-token, the owner's, or with a
# named token `serve.sh api-token NAME SCOPE FILE` makes: its secret goes to FILE, never the screen.
# `start --geo-db PATH` gives the geo enricher a city database: lab/server/geo-db.sh fetches one.
# usage: serve.sh start [infr-server serve options]|stop|restart|kill|token|ingest-token NAME SCOPE|collector-token NAME SCOPE|project-token PROJECT NAME [SCOPE]|wipe|status|api-token [NAME SCOPE FILE | --revoke NAME]|ui-link|load [infr-server load options]
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
state="$root/lab/runs/server"
pidfile="$state/infr-server.pid"; log="$state/infr-server.log"
bin="$root/target/host/release/infr-server"
API=http://127.0.0.1:7480
[ -f "$state/env" ] || "$root/lab/server/up.sh" >/dev/null
. "$state/env"
export INFR_CLICKHOUSE_URL INFR_CLICKHOUSE_PASSWORD INFR_POSTGRES_URL

build() {
  CARGO_HOME="$root/target/cargo-home" CARGO_TARGET_DIR="$root/target/host" cargo build -q --release -p infr-server
}
running() { [ -f "$pidfile" ] && kill -0 "$(cat "$pidfile")" 2>/dev/null; }
start() {
  if running; then
    local saved=0
    [ ! -f "$state/infr-server.log-offset" ] || read -r saved < "$state/infr-server.log-offset"
    "$root/lab/server/wait-ready.sh" "$(cat "$pidfile")" "$log" "$saved" "$API" "$state/data/api-token"
    return
  fi
  build
  "$root/lab/server/up.sh" >/dev/null
  local page=()
  [ -f "$root/ui/dist/index.html" ] && page=(--ui "$root/ui/dist")
  local offset=0
  [ ! -f "$log" ] || offset=$(wc -c < "$log")
  echo "$offset" > "$state/infr-server.log-offset"
  nohup "$bin" serve --listen 127.0.0.1:7443 --name 10.0.2.2 --name 127.0.0.1 --data "$state/data" --api 127.0.0.1:7480 --otlp-listen 127.0.0.1:4318 "${page[@]}" "$@" >> "$log" 2>&1 &
  echo $! > "$pidfile"
  "$root/lab/server/wait-ready.sh" "$!" "$log" "$offset" "$API" "$state/data/api-token"
}
stop() { if running; then kill "$(cat "$pidfile")"; for _ in $(seq 50); do running || break; sleep 0.1; done; fi; rm -f "$pidfile"; }

case "${1:-}" in
  start) shift; start "$@" ;;
  stop) stop ;;
  restart) stop; start ;;
  # As a crash would: no time to finish anything.
  kill) running && kill -9 "$(cat "$pidfile")"; rm -f "$pidfile" ;;
  token) build; "$bin" token --data "$state/data" --minutes 10 ;;
  # A token for a sender of OTLP, such as a collector: NAME and SCOPE (cluster:NAME or host:ID).
  ingest-token) build; "$bin" ingest-token --name "${2:?a sender name}" --scope "${3:?a scope, cluster:NAME or host:ID}" ;;
  # The same for a collector a gate runs again: the name's live token, if there is one, is
  # revoked first, as one live token to a name is kept. A collector still sending with it stops.
  collector-token)
    build
    name="${2:?a sender name}"; scope="${3:?a scope, cluster:NAME or host:ID}"
    if ! said="$("$bin" ingest-token --revoke --name "$name" 2>&1)"; then
      case "$said" in *"no live token named $name") ;; *) echo "$said" >&2; exit 1 ;; esac
    fi
    "$bin" ingest-token --name "$name" --scope "$scope" ;;
  # A token for a project's sender: PROJECT, NAME, and a SCOPE when its telemetry is tied to workloads.
  project-token) build; "$bin" ingest-token --project "${2:?a project}" --name "${3:?a sender name}" ${4:+--scope "$4"} ;;
  # Every record, position and acknowledgement goes, and every kept project and dashboard. Enrolments stay, unless --all. For a gate's next case.
  wipe)
    if [ "${2:-}" = --all ]; then
      docker exec infr-server-postgres psql -q -U postgres -d infrensic -c "DO \$\$ BEGIN IF to_regclass('producer') IS NOT NULL THEN TRUNCATE producer, join_token; END IF; END \$\$"
    fi
    docker exec infr-server-clickhouse clickhouse-client --password "$INFR_CLICKHOUSE_PASSWORD" -q "TRUNCATE TABLE IF EXISTS infrensic_records"
    docker exec infr-server-clickhouse clickhouse-client --password "$INFR_CLICKHOUSE_PASSWORD" -q "TRUNCATE TABLE IF EXISTS metric_samples"
    for t in app_points app_logs app_spans; do docker exec infr-server-clickhouse clickhouse-client --password "$INFR_CLICKHOUSE_PASSWORD" -q "TRUNCATE TABLE IF EXISTS $t"; done
    docker exec infr-server-postgres psql -q -U postgres -d infrensic -c "DO \$\$ BEGIN IF to_regclass('app_receipt') IS NOT NULL THEN TRUNCATE app_receipt, app_seq; END IF; END \$\$"
    # What the enrichers came to, counted and pending.
    docker exec infr-server-postgres psql -q -U postgres -d infrensic -c "DO \$\$ BEGIN IF to_regclass('enrich_count') IS NOT NULL THEN TRUNCATE enrich_count, enrich_pending; END IF; END \$\$"
    # Projects and dashboards, every version of them, and the projects' tokens.
    docker exec infr-server-postgres psql -q -U postgres -d infrensic -c "DO \$\$ BEGIN IF to_regclass('kept_doc') IS NOT NULL THEN TRUNCATE kept_doc, kept_version; END IF; IF to_regclass('ingest_token') IS NOT NULL AND EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema = current_schema() AND table_name = 'ingest_token' AND column_name = 'project') THEN DELETE FROM ingest_token WHERE project <> ''; END IF; END \$\$"
    docker exec infr-server-postgres psql -q -U postgres -d infrensic -c "DO \$\$ BEGIN IF to_regclass('log_position') IS NOT NULL THEN TRUNCATE log_position, run_roster; END IF; IF to_regclass('stored_range') IS NOT NULL THEN TRUNCATE stored_range, insert_journal, void_range; END IF; IF to_regclass('epoch_run') IS NOT NULL THEN TRUNCATE epoch_run; END IF; END \$\$" ;;
  # The owner's token; or a named one, NAME of SCOPE (read, dashboards or admin), its secret
  # written to FILE, made new with mode 600; or --revoke NAME. The server takes either from its
  # next request.
  api-token)
    if [ $# -eq 1 ]; then cat "$state/data/api-token"
    elif [ "$2" = --revoke ]; then build; "$bin" api-token --data "$state/data" --revoke "${3:?the name of a token}"
    else build; "$bin" api-token --data "$state/data" --name "$2" --scope "${3:?a scope: read, dashboards or admin}" --to "${4:?a new file for its secret}"
    fi ;;
  # Records stored straight into the databases: the server is stopped first, as only one writer may be.
  load) shift; build; stop; "$bin" load "$@" ;;
  # The address that opens the page, with the token in it.
  ui-link) build; "$bin" ui-link --data "$state/data" ;;
  status) running && echo "running, pid $(cat "$pidfile")" || echo "not running" ;;
  *) echo "usage: serve.sh start|stop|restart|kill|token|ingest-token|collector-token|project-token|wipe|status" >&2; exit 2 ;;
esac
