#!/usr/bin/env bash
# The full gate measures the 1x and 3x reference loads. The reduced run keeps
# the 24-hour frame and whole requests at one eighth of the reference rates.
# VOLUME_MAIN points to the checkout serving the kept hour, UI and shared builds.
set -euo pipefail
export LC_ALL=C PYTHONDONTWRITEBYTECODE=1
source_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
vol="$source_root/lab/tests/volume"
main="${VOLUME_MAIN:-$source_root}"
[[ $# -le 1 ]] || { echo "usage: volume.sh [reduced|full]"; exit 2; }
profile="${1:-${VOLUME_PROFILE:-reduced}}"
case "$profile" in
  full) rates=(1 3); divisor=1 ;;
  reduced) rates=(1); divisor=8 ;;
  *) echo "usage: volume.sh [reduced|full]"; exit 2 ;;
esac
export VOLUME_PROFILE="$profile"
if [[ -v VOLUME_HOURS || -v VOLUME_SENDERS || -v VOLUME_TIMES ]]; then
  echo "Choose VOLUME_PROFILE=full or reduced. Both measure 24 hours and offer 2600 rows/s."
  exit 2
fi
PAGE_REPLAY_HOOKS=1 . "$main/lab/tests/page_replay.sh"
cd "$main"
export CARGO_HOME="$main/target/cargo-home" CARGO_TARGET_DIR="$main/target/host"
export PLAYWRIGHT_BROWSERS_PATH="$main/target/ms-playwright"
export VOLUME_UI="$main/ui"
export INFR_URL=http://127.0.0.1:7490 INFR_TOKEN_FILE="$state/data/api-token"
export VOLUME_OUT
out_root="$main/lab/runs/volume"
mkdir -p "$out_root"
work="$(mktemp -d)"
export VOLUME_WORK="$work"
export VOLUME_SERVER="$work/infr-server"
base_ch=infr-server-clickhouse
restoring=0
sampler=""
fixture_pid=""
fault_pid=""
stop_fixture() {
  if [[ -n "$fixture_pid" ]]; then kill "$fixture_pid" 2>/dev/null || true; wait "$fixture_pid" 2>/dev/null || true; fixture_pid=""; fi
}
restore() {
  stop_fixture
  if [[ -n "$fault_pid" ]]; then kill "$fault_pid" 2>/dev/null || true; wait "$fault_pid" 2>/dev/null || true; fault_pid=""; fi
  [[ -z "$sampler" ]] || { kill "$sampler" 2>/dev/null || true; wait "$sampler" 2>/dev/null || true; sampler=""; }
  if [[ "$restoring" = 1 ]]; then put_back; restoring=0; fi
}
finish() { restore; rm -rf "$work"; }
trap finish EXIT
trap 'exit 130' INT TERM
[[ -s "$kit/databases.tar" ]] || die "page_replay.sh keep must first keep an hour"
. "$state/env"
ch() {
  curl -fsS -H @"$work/ch.headers" --data-binary "$1" "$INFR_CLICKHOUSE_URL/"
}
pg() { docker exec -i infr-server-postgres psql -qXAt -v ON_ERROR_STOP=1 -U postgres -d infrensic -c "$1"; }
printf 'X-ClickHouse-User: default\nX-ClickHouse-Key: %s\n' "$INFR_CLICKHOUSE_PASSWORD" > "$work/ch.headers"
address="$(jq -r .address "$kit/want.json")"
param() { sed -nE "s/.*[?&]$1=([0-9]+).*/\1/p" <<<"$address"; }
F=$(param from); T=$(param to); held=$(param k)
H=3600000000000
[[ $((T-F)) = "$H" ]] || die "the kept address must cover one hour"
clock_serve() {
  stop_fixture
  # Own the measured process and its listener. An already running gateway on the
  # replay port cannot supply a fast response while this process is restarting.
  local fixed="$clock_s"
  [[ "${1:-}" != live ]] || fixed=0
  local offset=0
  [[ ! -f "$VOLUME_OUT/server.log" ]] || offset=$(wc -c < "$VOLUME_OUT/server.log")
  VOLUME_CLOCK_FIXED="$fixed" VOLUME_CLOCK_OFFSET=$((clock_s-$(date +%s))) LD_PRELOAD="$work/fixture-clock.so" \
    "$VOLUME_SERVER" serve --listen 127.0.0.1:7444 --api 127.0.0.1:7490 --otlp-listen 127.0.0.1:4319 \
    --name 127.0.0.1 --data "$work/data" --ui "$page" >> "$VOLUME_OUT/server.log" 2>&1 &
  fixture_pid=$!
  echo "$fixture_pid" > "$work/server.pid"
  "$source_root/lab/server/wait-ready.sh" "$fixture_pid" "$VOLUME_OUT/server.log" "$offset" "$INFR_URL" "$INFR_TOKEN_FILE"
}
put_fixture_back() {
  restore
  "$serve" stop
  docker stop "$base_ch" infr-server-postgres >/dev/null
  restoring=1
  # A permanently detached Atomic table is skipped at startup. Strip TTL only
  # from the offline input's metadata, so the first read of even a years-old
  # backup sees its complete parts. The rebased tables get the production TTL.
  as_root 'set -eu
    rm -rf /s/clickhouse /s/postgres
    tar -C /s -xpf /k/databases.tar
    for signal in points logs spans; do
      meta=/s/clickhouse/metadata/default/app_$signal.sql
      sed -i "/^TTL /d" "$meta"
      touch "$meta.detached"
    done'
  rm -rf "$state/data"; cp -a "$kit/server/data" "$kit/server/password" "$state/"
  docker start "$base_ch" infr-server-postgres >/dev/null
  "$root/lab/server/up.sh" >/dev/null
  docker exec infr-server-postgres createdb -U postgres volume_gate
  docker exec infr-server-postgres pg_dump -U postgres infrensic | docker exec -i infr-server-postgres psql -Xq -v ON_ERROR_STOP=1 -U postgres -d volume_gate >/dev/null
  export INFR_POSTGRES_URL="${INFR_POSTGRES_URL%/*}/volume_gate" VOLUME_PG_DATABASE=volume_gate
  rm -rf "$work/data"; cp -a "$state/data" "$work/data"
  # Renew the private copy's certificate on fixture time. The archived CA
  # otherwise gives the listener trial the recording's ten-year expiry date.
  rm -f "$work/data/ca.pem"
  printf 'Authorization: Bearer %s\n' "$(cat "$INFR_TOKEN_FILE")" > "$work/auth"
  python3 "$vol/rebase.py" "$shift"
  clock_serve start
  printf 'Authorization: Bearer %s\n' "$(cat "$INFR_TOKEN_FILE")" > "$work/auth"
  echo "ClickHouse memory limit $(docker inspect -f '{{.HostConfig.Memory}}' "$base_ch") bytes. Restored clock offset $shift ns."
}
# The client checks the listener's certificate on the same wall clock that
# issued it. Monotonic clocks used for deadlines and rate measurement stay real.
fixture_client() {
  VOLUME_CLOCK_OFFSET=$((clock_s-$(date +%s))) VOLUME_CLOCK_FIXED=0 LD_PRELOAD="$work/fixture-clock.so" "$@"
}
record_memory() {
  local group pid rss disk pg_disk
  group="/sys/fs/cgroup/system.slice/docker-$(docker inspect -f '{{.Id}}' "$base_ch").scope"
  while :; do
    pid=$(cat "$work/server.pid" 2>/dev/null || echo 0)
    rss=$(awk '/^VmRSS:/{print $2}' "/proc/$pid/status" 2>/dev/null) || rss=0
    disk=$(du -sB1 "$state/clickhouse" 2>/dev/null | cut -f1) || true
    pg_disk=$(pg "SELECT pg_database_size('$VOLUME_PG_DATABASE')" 2>/dev/null) || pg_disk=0
    echo "$(cat "$work/phase") ${rss:-0} $(cat "$group/memory.current") $(awk '$1=="anon"{print $2}' "$group/memory.stat") $(ch "SELECT value FROM system.metrics WHERE metric='MemoryTracking'" 2>/dev/null || echo 0) $(ch "SELECT sum(bytes_on_disk) FROM system.parts WHERE database NOT IN ('system','volume','volume_origin','information_schema','INFORMATION_SCHEMA')" 2>/dev/null || echo 0) ${disk:-0} ${pg_disk:-0}"
    sleep 1
  done
}
phase() { echo "$1" > "$work/phase"; echo "== $1 ($((SECONDS-began)) s elapsed)"; }
bad() { echo "FAIL $*"; status=1; }
held_board() {
  local trial="$1" output="$VOLUME_OUT/board-$1.txt"
  (cd "$VOLUME_UI" && node scripts/board-check.mjs "$work/link" "$address" "$work/want.json") > "$output" 2>&1 || bad "kept board $trial"
  diff -u <(jq -r '.panels[]' "$kit/want.json" | sort) <(awk '$1=="ok"{print $2}' "$output" | sort) || bad "kept board IDs $trial"
  cat "$output"
}
measure() {
  local rate="$1" began=$SECONDS status=0
  local shift=$(( ($(date +%s) - T/1000000000 - 26*3600) * 1000000000 ))
  local F=$((F+shift)) T=$((T+shift)) clock_s=$(((T+shift)/1000000000+15))
  local address
  address=$(jq -r .address "$kit/want.json" | python3 -c 'import re,sys; print(re.sub(r"([?&](?:from|to|v)=)([0-9]+)",lambda m:m[1]+str(int(m[2])+int(sys.argv[1])),sys.stdin.read().strip()))' "$shift")
  local api="$INFR_URL" lab="$CARGO_TARGET_DIR/release/infr-lab" infr="$CARGO_TARGET_DIR/debug/infr"
  VOLUME_OUT="$out_root/$profile-${rate}x"
  rm -rf "$VOLUME_OUT"
  mkdir -p "$VOLUME_OUT"
  phase restore
  put_fixture_back
  record_memory > "$VOLUME_OUT/memory.tsv" 2>/dev/null & sampler=$!
  "$VOLUME_SERVER" ui-link --data "$work/data" --api 127.0.0.1:7490 > "$work/link"
  curl -fsS -H @"$work/auth" "$api/v1/projects/orchard?version=1" > "$work/project.json"
  VOLUME_HOSTS=$(jq -ce '[.clusters[].producers[]]|unique' "$work/project.json")
  export VOLUME_HOSTS
  phase kept-hour
  jq --arg build "$page_build" --arg address "$address" '.build=$build|.address=$address' "$kit/want.json" > "$work/want.json"
  held_board before
  "$infr" dashboard verify orchard overview --from "$F" --to "$T" --k "$held" --json > "$work/verify-held.json"
  python3 "$vol/check.py" held before
  # Install the repository's dashboard on the disposable registry, like page replay.
  curl -fsS -H @"$work/auth" -H "If-Match: \"$(param dv)\"" -H 'Content-Type: application/json' \
    -X PUT --data-binary @"$source_root/schema/examples/orchard.dashboard.json" "$api/v1/projects/orchard/dashboards/overview" > "$work/dashboard.json"
  phase construction
  stop_fixture
  python3 "$vol/disk.py" before
  python3 "$vol/make.py" "$F" "$T" "$held" 24 "$rate" "$divisor"
  phase wire
  python3 "$vol/wire.py" "$profile"
  phase map
  python3 "$vol/map.py"
  local day_from day_to k
  read -r day_from day_to k < <(python3 -c 'import json,sys; a=json.load(open(sys.argv[1])); print(a["start"],a["end"],a["k"])' "$VOLUME_OUT/frame.json")
  clock_s=$((day_to/1000000000+20))
  clock_serve start
  phase integrity
  python3 "$vol/check.py" recovery
  held_board after
  python3 "$vol/check.py" held after || bad "held API answers changed"
  python3 "$vol/check.py" sources || bad "source manifest"
  phase disk
  python3 "$vol/disk.py" made || bad "disk measure"
  phase landing
  clock_serve restart
  VOLUME_TLS_CLOCK="$clock_s" node "$vol/browser.mjs" "$work/link" "$VOLUME_OUT" "$day_from" "$day_to" "$k" "$(jq .version "$work/dashboard.json")" || bad "browser landing"
  local vr=0
  timeout 120 "$infr" dashboard verify orchard overview --from "$day_from" --to "$day_to" --k "$k" --json > "$VOLUME_OUT/verify.json" 2>"$work/verify.err" || vr=$?
  python3 "$vol/check.py" verify "$vr" || bad "dashboard verify"
  phase six-hours
  python3 "$vol/check.py" questions
  for scope in scoped control; do
    # Each percentile starts its own server. The OS and database caches stay warm.
    local pieces=() warm=()
    for selection in other p50 p95 reference-p50 reference-p95; do
      clock_serve restart
      pieces+=("$work/$scope-$selection.json")
      warm+=("$work/$scope-$selection-warm.json")
      node "$vol/ask.mjs" "$api" "$INFR_TOKEN_FILE" "$VOLUME_OUT/questions-$scope.json" "$work/$scope-$selection.json" 1 "$selection"
      node "$vol/ask.mjs" "$api" "$INFR_TOKEN_FILE" "$VOLUME_OUT/questions-$scope.json" "$work/$scope-$selection-warm.json" 1 "$selection"
    done
    jq -s '{asked:[.[].asked[]]}' "${pieces[@]}" > "$VOLUME_OUT/six-$scope-cold.json"
    python3 "$vol/check.py" six "$scope" cold || bad "six hours $scope cold"
    jq -s '{asked:[.[].asked[]]}' "${warm[@]}" > "$VOLUME_OUT/six-$scope-warm.json"
    python3 "$vol/check.py" six "$scope" warm || bad "six hours $scope warm"
  done
  phase listener
  clock_s=$((clock_s+7200))
  clock_serve live
  fixture_client python3 "$vol/listener.py" "$lab" "$state" "$clock_s" || bad "listener target"
  phase recovery-cuts
  stop_fixture
  python3 "$vol/probes.py" prepare
  clock_serve start
  python3 "$vol/probes.py" read || bad "duplicate, void or late K cut"
  phase faults
  rm -f "$work/proxy.ready"
  : > "$work/fault"
  python3 "$vol/faults.py" proxy > "$work/fault.log" 2>&1 & fault_pid=$!
  for _ in $(seq 50); do [[ ! -e "$work/proxy.ready" ]] || break; sleep .1; done
  [[ -e "$work/proxy.ready" ]] || die "fault proxy did not start"
  INFR_CLICKHOUSE_URL=http://127.0.0.1:19125 clock_serve start
  fixture_client python3 "$vol/faults.py" ask || bad "public database refusals"
  phase restore
  restore
  echo "Phase peaks: server RSS MiB, ClickHouse charged/anonymous/tracked MiB, serving active+inactive part bytes, entire ClickHouse data directory allocated bytes (including temporary files), PostgreSQL database bytes"
  awk 'NF==8{p=$1; phases[p]=1; for(i=2;i<=8;i++)if($i>m[p,i])m[p,i]=$i} END{for(p in phases)printf "%s %.1f %.1f %.1f %.1f %.0f %.0f %.0f\n",p,m[p,2]/1024,m[p,3]/1048576,m[p,4]/1048576,m[p,5]/1048576,m[p,6],m[p,7],m[p,8]}' "$VOLUME_OUT/memory.tsv" | sort
  awk 'NF==8 && $3>0 && $4>0 && $5>0 && $6>0 && $7>0 && $8>0 {db[$1]=1; if($2>0)server[$1]=1}
    END{exit !(db["construction"] && db["wire"] && db["disk"] && server["landing"] && server["six-hours"] && server["listener"])}' \
    "$VOLUME_OUT/memory.tsv" || bad "missing required memory or disk samples"
  echo "Elapsed including restoration $((SECONDS-began)) s"
  if [[ "$profile" = full ]] && ! jq -e '.owner_bytes <= 400000000 and .paired and .actual_bytes <= .victoria_bytes' "$VOLUME_OUT/disk.json" >/dev/null; then bad "disk parity unproved"; fi
  [[ "$status" = 0 ]]
}

began=$SECONDS
gcc -Wall -Werror -shared -fPIC -O2 "$vol/clock.c" -o "$work/fixture-clock.so"
cargo build -q --manifest-path "$source_root/Cargo.toml" --release -p infr-lab -p infr-server
cargo build -q --manifest-path "$source_root/Cargo.toml" -p infr-cli
# Restoring MAIN can rebuild its server into the shared target between rates.
cp --reflink=auto "$CARGO_TARGET_DIR/release/infr-server" "$VOLUME_SERVER"
page="$main/ui/dist"
if [[ -d "$source_root/ui/node_modules" ]]; then
  VOLUME_UI="$source_root/ui"
  (cd "$VOLUME_UI" && pnpm build > "$work/ui-build.log" 2>&1) || { tail -5 "$work/ui-build.log"; die "building the measured page"; }
  page="$VOLUME_UI/dist"
fi
page_build=$(sed -nE 's/.*data-build="([^"]+)".*/\1/p' "$page/index.html" | head -1)
if [[ "$VOLUME_UI" != "$source_root/ui" ]]; then
  [[ "$page_build" =~ ^[[:xdigit:]]{40}$ ]] && git -C "$source_root" diff --quiet "$page_build" -- ui ||
    die "the shared UI build differs from this checkout; install its ui dependencies to build it here"
fi
status=0
for rate in "${rates[@]}"; do
  label="FULL ${rate}x reference"
  [[ "$profile" = full ]] || label="REDUCED 1/8 reference, no acceptance score"
  export VOLUME_LABEL="$label"
  # A separate shell with errexit active: an incomplete phase always fails.
  set +e
  (set -e; trap restore EXIT; measure "$rate") 2>&1 | sed -u "s/^/[$(sed 's/[&/]/\\&/g' <<<"$label")] /" | tee "$out_root/$profile-${rate}x.log"
  codes=("${PIPESTATUS[@]}")
  set -e
  restore
  [[ "${codes[*]}" = "0 0 0" ]] || status=1
done
if [[ "$profile" = reduced ]] && (( SECONDS-began > 600 )); then
  echo "REDUCED profile exceeded 600 seconds including builds and restoration"; status=1
fi
echo "$profile profile, $((SECONDS-began)) s through restoration, exit $status"
exit "$status"
