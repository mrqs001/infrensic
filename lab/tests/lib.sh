# Shared helpers for lab tests. Source this file.
TESTS_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
. "$TESTS_DIR/../vm/lib.sh"

fail() { echo "FAIL $*"; exit 1; }

# Idempotent: boots the named standard guest if it is not running.
ensure_vm() {
  case "$1" in
    alma8) "$VM_DIR/up.sh" alma8 alma8 11 >/dev/null ;;
    jammy) "$VM_DIR/up.sh" jammy jammy 12 >/dev/null ;;
    trixie) "$VM_DIR/up.sh" trixie trixie 13 >/dev/null ;;
    noble) "$VM_DIR/up.sh" noble noble 15 >/dev/null ;;
    # A larger Debian guest for footprint and overload measurements.
    bench) "$VM_DIR/up.sh" bench trixie 14 --cpus 4 --mem-mb 4096 >/dev/null ;;
    *) die "unknown standard guest $1" ;;
  esac
}

# Copies the current build to the guest and checks it arrived intact.
push_build() {
  local vm="$1"
  (cd "$ROOT/dist" && sha256sum -c --quiet SHA256SUMS) || die "dist/ does not match dist/SHA256SUMS; run lab/build/build.sh"
  "$VM_DIR/push.sh" "$vm" "$ROOT/dist/infr-agent" /usr/local/bin/infr-agent >/dev/null
  "$VM_DIR/push.sh" "$vm" "$ROOT/dist/infr-lab" /usr/local/bin/infr-lab >/dev/null
  vm_ssh "$vm" chmod +x /usr/local/bin/infr-agent /usr/local/bin/infr-lab
}

lab_ip() { echo "10.77.0.$(cat "$STATE/vms/$1/octet")"; }

# Starts back, mid and front as transient systemd units, so discovery names them by unit.
start_chain() {
  local vm="$1" ip; ip="$(lab_ip "$vm")"
  stop_chain "$vm"
  vm_ssh "$vm" "
    systemd-run -q --unit=back  /usr/local/bin/infr-lab traffic serve --name back  --instance back-1  --listen $ip:7003 &&
    systemd-run -q --unit=mid   /usr/local/bin/infr-lab traffic serve --name mid   --instance mid-1   --listen $ip:7002 --upstream http://$ip:7003 &&
    systemd-run -q --unit=front /usr/local/bin/infr-lab traffic serve --name front --instance front-1 --listen $ip:7001 --upstream http://$ip:7002 &&
    sleep 1 && systemctl is-active -q back mid front" || fail "$vm: the traffic chain did not start"
}

stop_chain() {
  vm_ssh "$1" 'for u in driver front mid back worker; do systemctl stop $u 2>/dev/null; systemctl reset-failed $u 2>/dev/null; done; true'
}

AGENT_STATE=/var/lib/infr-agent-lab

# Starts the agent as a unit with a clean state directory. Extra arguments go to `infr-agent run`.
agent_start() {
  local vm="$1"; shift
  vm_ssh "$vm" "systemctl stop infr-agent 2>/dev/null; systemctl reset-failed infr-agent 2>/dev/null; rm -rf $AGENT_STATE; mkdir -p $AGENT_STATE;
    systemd-run -q --unit=infr-agent ${AGENT_PROPS:-} /usr/local/bin/infr-agent run --out ${AGENT_OUT:-$AGENT_STATE} --scan-interval-s 2 $* && sleep 2 && systemctl is-active -q infr-agent" \
    || fail "$vm: the agent did not start"
}

# Stops the agent and waits for its final stats record.
agent_stop() {
  vm_ssh "$1" 'systemctl stop infr-agent; sleep 0.5; true'
}

# Copies a file from the guest.
vm_fetch() {
  local vm="$1" remote="$2" local_file="$3"
  mkdir -p "$(dirname "$local_file")"
  vm_ssh "$vm" cat "$remote" > "$local_file"
}

# Copies the agent's records from its spool on the guest into one file, in the order written.
# fetch_records <vm> <state dir> <local file>
# With the server, once the agent has sent everything, from the server, as it stored them.
fetch_records() {
  local vm="$1" state="$2" local_file="$3"
  mkdir -p "$(dirname "$local_file")"
  if server_mode; then
    local left
    for _ in $(seq 60); do
      left="$(vm_ssh "$vm" "ls $state/spool 2>/dev/null | grep -cE '\\.(seg|open)\$' || true")"
      [ "$left" = 0 ] && break
      sleep 0.5
    done
    [ "$left" = 0 ] || fail "$vm: $left segments are still in the spool thirty seconds after the agent stopped"
    api "/v1/records?producer=$(vm_ssh "$vm" cat $IDENTITY/producer-id)" > "$local_file" || fail "$vm: the server did not give its records"
    return 0
  fi
  vm_ssh "$vm" "cd $state/spool && cat \$(ls | grep -E '\\.(seg|open)\$' | sort)" > "$local_file"
}

# jq over the agent's records on the host.
records() { jq -c "$1" "$2"; }

# PostgreSQL on the guest, listening on the lab address without TLS, with table t(id, v) holding one row.
# Returns 1 on a guest without apt, where the PostgreSQL part of a test is skipped and reported.
# On a guest with apt, any failure to install, start or prepare PostgreSQL ends the test.
ensure_postgres() {
  # Exit code 77 from the guest means "no apt here". Anything else that is not success, a
  # dropped SSH connection included, is a failure and not a guest to skip.
  local rc=0
  vm_ssh "$1" 'command -v apt-get >/dev/null || exit 77' || rc=$?
  [ "$rc" -eq 77 ] && return 1
  [ "$rc" -eq 0 ] || fail "could not find out whether $1 has apt (exit $rc)"
  postgres_setup "$1" || fail "PostgreSQL could not be set up on $1"
  vm_ssh "$1" "su postgres -c \"psql -Atqc 'SELECT count(*) FROM t'\"" | grep -qx 1 || fail "the PostgreSQL fixture table is not in place on $1"
}
postgres_setup() {
  vm_ssh "$1" "
    set -e
    if ! command -v psql >/dev/null; then
      export DEBIAN_FRONTEND=noninteractive
      apt-get update -qq >/dev/null && apt-get install -y -qq postgresql >/dev/null 2>&1
    fi
    conf=\$(ls -d /etc/postgresql/*/main | head -1)
    grep -q \"^listen_addresses = '\\*'\" \$conf/postgresql.conf || echo \"listen_addresses = '*'\" >> \$conf/postgresql.conf
    grep -q '10.77.0.0/24' \$conf/pg_hba.conf || echo 'host all all 10.77.0.0/24 trust' >> \$conf/pg_hba.conf
    sed -i 's/^#\\?ssl = .*/ssl = off/' \$conf/postgresql.conf
    systemctl restart postgresql
    sleep 2
    su postgres -c \"psql -qc 'DROP TABLE IF EXISTS t' -c 'CREATE TABLE t (id int, v text)' -c \\\"INSERT INTO t VALUES (1, 'one')\\\"\" >/dev/null 2>&1"
}

# 50 statements over TCP without TLS: 20 SELECT, 20 INSERT, and 10 SELECT that fail.
psql_workload() {
  local vm="$1" ip; ip="$(lab_ip "$vm")"
  local p="psql -q 'host=$ip user=postgres dbname=postgres sslmode=disable'"
  vm_ssh "$vm" "
    for i in \$(seq 20); do $p -c 'SELECT v FROM t WHERE id = 1' >/dev/null; done
    for i in \$(seq 20); do $p -c \"INSERT INTO t VALUES (2, 'two')\" >/dev/null; done
    for i in \$(seq 10); do $p -c 'SELECT v FROM no_such_table' >/dev/null 2>&1 || true; done"
}

# Busy and total CPU time of the whole guest, in clock ticks, from the first line of /proc/stat.
guest_cpu() { vm_ssh "$1" "awk '/^cpu / {busy = \$2 + \$3 + \$4 + \$7 + \$8 + \$9; print busy, busy + \$5 + \$6}' /proc/stat"; }

# Percent of all cores that were busy between two guest_cpu readings.
cpu_pct() { awk -v b1="$1" -v t1="$2" -v b2="$3" -v t2="$4" 'BEGIN { printf "%.2f", (t2 > t1) ? 100 * (b2 - b1) / (t2 - t1) : 0 }'; }

# From an agent record file: peak RSS, mean CPU as a percent of one core, and the last drop counters.
agent_summary() {
  jq -s '[.[] | select(.kind == "stats")] | if length < 2 then {error: "fewer than two stats records"} else
    {rss_kb: (map(.rss_kb) | max), bpf_map_bytes: .[-1].bpf_map_bytes,
     cpu_pct: ((.[-1].cpu_ms_total - .[0].cpu_ms_total) / ((.[-1].ts_ns - .[0].ts_ns) / 1e6) * 100),
     kernel_dropped: .[-1].kernel_dropped, queue_dropped: .[-1].queue_dropped, output_dropped: .[-1].output_dropped,
     l7_raw_events: .[-1].l7_raw_events, events_seen: .[-1].events_seen, degraded: .[-1].degraded} end' "$1"
}

# Copies the agent's stats records from the guest, oldest first. The agent keeps them in a file of
# their own, because under load the record file turns over within seconds.
fetch_stats() {
  local vm="$1" local_file="$2" dir="${3:-$AGENT_STATE}"
  mkdir -p "$(dirname "$local_file")"
  # The rotated file exists only after days of running, and cat's complaint about it is not a failure.
  vm_ssh "$vm" "cat $dir/stats.jsonl.1 $dir/stats.jsonl 2>/dev/null; true" > "$local_file"
  [ -s "$local_file" ] || fail "$vm: the agent left no stats in $dir"
}

# A gate run with INFR_SERVER=1 has its agents send to infr-server on this machine, takes the
# records back from the server's API, and puts its graph questions to the server. Every check
# then holds of what the server stored and answered, not of the agent's own files.
SERVER_FOR_GUESTS=https://10.0.2.2:7443
SERVER_API=http://127.0.0.1:7480
IDENTITY=/var/lib/infr-identity
server_mode() { [ "${INFR_SERVER:-0}" = 1 ]; }
# The API's token, for curl and for infr-graph, which reads it from INFR_API_TOKEN.
api_token() { cat "$ROOT/lab/runs/server/data/api-token"; }
api() { curl -sf -H "Authorization: Bearer $(api_token)" "$SERVER_API$1"; }
if server_mode && [ -f "$ROOT/lab/runs/server/data/api-token" ]; then export INFR_API_TOKEN="$(api_token)"; fi
# Options for `infr-agent observe`: empty without the server.
agent_server_args() { if server_mode; then echo "--server $SERVER_FOR_GUESTS --identity $IDENTITY"; fi; }
# A gate's case starts with nothing stored, as it starts with an empty spool.
server_case() { server_mode || return 0; "$ROOT/lab/server/serve.sh" start; "$ROOT/lab/server/serve.sh" wipe; export INFR_API_TOKEN="$(api_token)"; }
# Enrols the guest's agent. It keeps its key across runs, and so its producer.
server_enrol() {
  server_mode || return 0
  local token; token="$("$ROOT/lab/server/serve.sh" token)"
  vm_ssh "$1" "/usr/local/bin/infr-agent enrol --server $SERVER_FOR_GUESTS --token $token --identity $IDENTITY" >/dev/null || fail "$1: the agent did not enrol"
}
# What infr-graph is to read: the files, or the server.
graph_input() { if server_mode; then echo "$SERVER_API"; else echo "$1"; fi; }
# The options that make the named guests one cluster. The server is told which producers they are.
cluster_args() {
  local name="$1"; shift
  if server_mode; then
    local ids=() vm
    for vm in "$@"; do ids+=("$(vm_ssh "$vm" cat $IDENTITY/producer-id)"); done
    echo "--cluster $name --producers $(IFS=,; echo "${ids[*]}")"
  else
    echo "--cluster $name"
  fi
}
