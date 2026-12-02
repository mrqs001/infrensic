#!/usr/bin/env bash
# Captures raw OBI ring-buffer events for known traffic, as fixtures for the Rust decoders.
# Each traffic class is captured in its own agent run, so the expected result of every event
# in a class is known from what was sent, not from decoding it.
# usage: l7_fixtures.sh [vm]      Writes crates/infr-agent/tests/fixtures/l7/<class>/NNN.bin
set -euo pipefail
. "$(dirname "$0")/lib.sh"
vm="${1:-trixie}"
ensure_vm "$vm"; push_build "$vm"
ip="$(lab_ip "$vm")"
lab=/usr/local/bin/infr-lab
dest="$ROOT/crates/infr-agent/tests/fixtures/l7"
rm -rf "$dest"; mkdir -p "$dest"

vm_ssh "$vm" "
  set -e
  if ! command -v psql >/dev/null; then
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -qq >/dev/null && apt-get install -y -qq postgresql >/dev/null
  fi
  conf=\$(ls -d /etc/postgresql/*/main | head -1)
  grep -q \"^listen_addresses = '\\*'\" \$conf/postgresql.conf || echo \"listen_addresses = '*'\" >> \$conf/postgresql.conf
  grep -q '10.77.0.0/24' \$conf/pg_hba.conf || echo 'host all all 10.77.0.0/24 trust' >> \$conf/pg_hba.conf
  sed -i 's/^#\\?ssl = .*/ssl = off/' \$conf/postgresql.conf
  systemctl restart postgresql
  sleep 2
  su postgres -c \"psql -qc 'DROP TABLE IF EXISTS t' -c 'CREATE TABLE t (id int, v text)' -c \\\"INSERT INTO t VALUES (1, 'one')\\\"\" >/dev/null
  psql --version"

start_chain "$vm"
vm_ssh "$vm" "systemctl stop failing 2>/dev/null; systemctl reset-failed failing 2>/dev/null;
  systemd-run -q --unit=failing $lab traffic serve --name failing --instance failing-1 --listen $ip:7004 --fail-rate 1.0"

# capture <class> <command that makes the traffic>
capture() {
  local class="$1" cmd="$2"
  agent_start "$vm" --l7 --dump-raw-events "$AGENT_STATE/raw"
  sleep 2
  vm_ssh "$vm" "$cmd"
  sleep 3
  agent_stop "$vm"
  mkdir -p "$dest/.raw/$class"
  vm_ssh "$vm" "tar -C $AGENT_STATE/raw -cf - ." | tar -C "$dest/.raw/$class" -xf -
  echo "$class: $(ls "$dest/.raw/$class" | wc -l) raw events"
}

psql_cmd="psql -q 'host=$ip user=postgres dbname=postgres sslmode=disable'"
capture http-200 "$lab traffic drive --name driver --instance driver-1 --target http://$ip:7001 --rate 20 --duration 2 --out /root/drive.jsonl >/dev/null"
capture http-500 "$lab traffic drive --name driver --instance driver-1 --target http://$ip:7004 --rate 20 --duration 1 --out /root/drive.jsonl >/dev/null"
capture pg-select "for i in \$(seq 20); do $psql_cmd -c 'SELECT v FROM t WHERE id = 1' >/dev/null; done"
capture pg-insert "for i in \$(seq 20); do $psql_cmd -c \"INSERT INTO t VALUES (2, 'two')\" >/dev/null; done"
capture pg-error "for i in \$(seq 10); do $psql_cmd -c 'SELECT v FROM no_such_table' >/dev/null 2>&1 || true; done"

# Keep the events that carry the class's own request text, at most 12 per class and per event type.
keep() {  # class type-number needle
  local class="$1" kind="$2" needle="$3" n=0
  mkdir -p "$dest/$class"
  for f in "$dest/.raw/$class"/*-type"$kind".bin; do
    [ -f "$f" ] || continue
    grep -qa -- "$needle" "$f" || continue
    n=$((n + 1)); [ "$n" -le 12 ] || break
    cp "$f" "$dest/$class/$(printf '%03d' "$n").bin"
  done
  echo "$class: kept $n"
}
keep http-200 6 'GET /call HTTP/1.1'
keep http-500 6 'GET /call HTTP/1.1'
keep pg-select 8 'SELECT v FROM t WHERE id = 1'
keep pg-insert 8 'INSERT INTO t VALUES'
keep pg-error 8 'SELECT v FROM no_such_table'
rm -rf "$dest/.raw"
vm_ssh "$vm" 'systemctl stop failing 2>/dev/null; true'; stop_chain "$vm"
cat > "$dest/README.md" <<DOC
# Raw OBI events for the decoder tests

Captured by \`lab/tests/l7_fixtures.sh\` on $(cat "$STATE/vms/$vm/uname") with OBI $(awk '$1 == "obi" {print $3, $4}' "$ROOT/third_party/PINS").
Each directory is one traffic class, captured in its own agent run. What every event in a class
must decode to is known from the traffic that was sent:

| Directory | Traffic | Expected |
|---|---|---|
| \`http-200\` | \`GET /call\` through front, mid and back | method GET, target /call, status 200 |
| \`http-500\` | \`GET /call\` to a server that always fails | method GET, target /call, status 500 |
| \`pg-select\` | \`SELECT v FROM t WHERE id = 1\` over TCP, no TLS | method SELECT, status 0 |
| \`pg-insert\` | \`INSERT INTO t VALUES (2, 'two')\` | method INSERT, status 0 |
| \`pg-error\` | \`SELECT v FROM no_such_table\` | method SELECT, status 1 |

Both ends of every connection were on the capturing host, so each class holds client and server events.
DOC
