#!/usr/bin/env bash
# Orchard's dashboard shows an hour of traffic from the rehearsal stack.
# Agents observe both k3s nodes and the collector sends with an orchard token.
#   1. the page is built (`pnpm build` in ui/) before the server starts, and its build's name,
#      `ui/scripts/build-name.mjs`, is what the served page must say;
#   2. once the agents enrol: the orchard project (lab/targets/app/orchard.project.json, with the
#      two nodes' producers), its collector's token, and its landing put over the starter;
#   3. after an hour of the known application's traffic, in real time, on the hour held with V a
#      minute before its end: the want (lab/tests/board_expect.mjs, from the truth), the board's
#      check (ui/scripts/board-check.mjs), and screenshots of the board and Explore views;
#   4. a following board, pictured after two refreshes, then the speeds (ui/scripts/timing.mjs);
#   5. the checks: every line of the board's check ok, the drawing within 1 s and twelve panels
#      within 3 s cold and warm, the traffic still running through all of it, and the files that
#      hold tokens readable only by the current user.
# The traffic does not stop at the hour: the application is given the hour and 20 minutes more
# (@DURATION@), so the page is pictured and timed while requests, logs and spans still arrive.
# About 75 minutes. The stack is left running, so the page can be read on it afterwards.
#
# The collector's token is the project's, scoped to k3s-1's host, not to the cluster: the page
# asks without a cluster, so its map's workloads are named by host, and ties are made in the
# sender's scope.
# --short gives 15 minutes of traffic, for fixing; only a full hour's run is recorded.
# PAGE_REAL_EDITING=1 includes board-edit, board-json and board-history screenshots.
# usage: page_real.sh [--short]
set -euo pipefail
export LC_ALL=C
# The link and collector configuration contain tokens.
umask 077
. "$(dirname "$0")/lib.sh"
export INFR_SERVER=1
kc() { "$ROOT/lab/k8s/kc.sh" "$@"; }
node() { vm_ssh k3s-1 "$@"; }
short=0
case "${1:-}" in --short) short=1 ;; "") ;; *) die "usage: page_real.sh [--short]" ;; esac
editing="${PAGE_REAL_EDITING:-0}"
out="$ROOT/lab/runs/page"; rm -rf "$out"; mkdir -p "$out"
traffic_s=3600
[ "$short" = 1 ] && traffic_s=900
# The traffic's time past the hour, for the pictures and the timing to be taken in it.
after_s=1200
serve="$ROOT/lab/server/serve.sh"
API=http://127.0.0.1:7480
state=/var/lib/infr-observe
status=0
check() { if eval "$2"; then echo "  ok   $1"; else echo "  FAIL $1"; status=1; fi; }
# `command node`: node() above runs on k3s-1.
js() { command node "$@"; }

# ---- 1. The page's build, before the server starts. ----
# The served page must identify the build checked here.
built="$(js "$ROOT/ui/scripts/build-name.mjs")"
(cd "$ROOT/ui" && pnpm build > "$out/build.log" 2>&1) || die "pnpm build failed: $(tail -5 "$out/build.log")"
[ "$(js "$ROOT/ui/scripts/build-name.mjs")" = "$built" ] || die "the tree changed while the page was built: run the gate again"
grep -q "data-build=\"$built\"" "$ROOT/ui/dist/index.html" || die "ui/dist/index.html does not say data-build=\"$built\""
echo "the page is built as $built"

# ---- Images, as the rehearsal loads them. ----
(cd "$ROOT/dist" && sha256sum -c --quiet SHA256SUMS) || die "dist/ does not match dist/SHA256SUMS; run lab/build/build.sh"
app_image="infr-lab-app:$(sha256sum "$ROOT/dist/infr-lab" | cut -c1-12)"
docker build -q -t "$app_image" -f "$ROOT/lab/targets/app/Dockerfile" "$ROOT/dist" >/dev/null
images=(otel/opentelemetry-collector-contrib:0.165.0 victoriametrics/victoria-metrics:v1.155.0 victoriametrics/victoria-logs:v1.53.0 victoriametrics/victoria-traces:v0.12.1)
docker save "${images[@]}" "$app_image" -o "$STATE/app-images.tar"
"$VM_DIR/push.sh" k3s-1 "$STATE/app-images.tar" /root/app-images.tar >/dev/null
node 'k3s ctr images import /root/app-images.tar >/dev/null'
# The pinned test database, refused when it is not the pinned one.
geoip="$("$ROOT/lab/server/geo-db.sh" test)"
"$VM_DIR/push.sh" k3s-1 "$geoip" /root/geoip-test.mmdb >/dev/null

# ---- The server, empty, and agents on both nodes. ----
# The last run's stack goes first: its collector would otherwise keep sending into the wiped server.
kc delete ns orchard --ignore-not-found --wait=true >/dev/null 2>&1 || true
server_case
# Enrolments too: the agents enrol again below, and the page's fixture leaves two hosts behind.
"$serve" wipe --all
# Started again, so that it serves the page just built.
"$serve" stop; "$serve" start
for n in k3s-1 k3s-2; do
  push_build "$n"
  vm_ssh "$n" "systemctl stop infr-observe 2>/dev/null; systemctl reset-failed infr-observe 2>/dev/null; rm -rf $state"
  server_enrol "$n"
  vm_ssh "$n" "systemd-run -q --unit=infr-observe /usr/local/bin/infr-agent observe --connections --out $state --scan-interval-s 5 $(agent_server_args) && sleep 3 && systemctl is-active -q infr-observe" || fail "$n: the agent did not start"
done
k3s1="$(vm_ssh k3s-1 cat $IDENTITY/producer-id)"
k3s2="$(vm_ssh k3s-2 cat $IDENTITY/producer-id)"

# ---- 2. The orchard project, its collector's token, and its landing. ----
auth="Authorization: Bearer $(api_token)"
# Prints the answer's status; its body is in $out/answer.
call() { curl -s -o "$out/answer" -w '%{http_code}' -H "$auth" "$@"; }
# Wiping observations preserves tokens. Revoke any existing collector token before enrolment.
(
  . "$ROOT/lab/runs/server/env"
  export INFR_CLICKHOUSE_URL INFR_CLICKHOUSE_PASSWORD INFR_POSTGRES_URL
  if ! said="$("$ROOT/target/host/release/infr-server" ingest-token --revoke --name lab-collector 2>&1)"; then
    case "$said" in *"no live token named lab-collector") ;; *) die "revoking lab-collector: $said" ;; esac
  fi
)
jq --arg k1 "$k3s1" --arg k2 "$k3s2" 'walk(if . == "@K3S1@" then $k1 elif . == "@K3S2@" then $k2 else . end)' "$ROOT/lab/targets/app/orchard.project.json" > "$out/orchard.project.json"
code=$(call -X PUT -H 'If-None-Match: *' --data-binary @"$out/orchard.project.json" "$API/v1/projects/orchard")
[ "$code" = 201 ] || die "the orchard project was not made: $code $(cat "$out/answer")"
code=$(call "$API/v1/projects/orchard/state")
[ "$code" = 200 ] && [ "$(jq -r '.starter.slug + " " + (.starter.version | tostring)' "$out/answer")" = "overview 1" ] || die "orchard's state gives no starter at overview, version 1: $code $(cat "$out/answer")"
token="$("$serve" project-token orchard lab-collector "host:$k3s1")"
code=$(call -X PUT -H 'If-Match: "1"' --data-binary @"$ROOT/schema/examples/orchard.dashboard.json" "$API/v1/projects/orchard/dashboards/overview")
[ "$code" = 200 ] && [ "$(jq -r .version "$out/answer")" = 2 ] || die "orchard's landing was not put over its starter: $code $(cat "$out/answer")"
code=$(call "$API/v1/projects/orchard/state")
[ "$code" = 200 ] && jq -e '.starter == null and .ready' "$out/answer" >/dev/null || die "orchard's state after its landing: $code $(cat "$out/answer")"

# ---- The orchard collector, sending to the server over TLS. ----
python3 "$ROOT/lab/targets/app/collector.py" "$ROOT/lab/fixtures/app/collector.yaml" "$out/collector.yaml" --mirror https://10.0.2.2:4318 --token "$token" --ca /infrensic/ca.pem --queue 2000 --retry-s 600
node 'rm -rf /var/lib/infr-lab-truth /var/lib/infr-lab-copy; mkdir -p /var/lib/infr-lab-truth /var/lib/infr-lab-copy; chmod 1777 /var/lib/infr-lab-copy'
kc create ns orchard >/dev/null
node 'k3s kubectl -n orchard create configmap geoip-test --from-file=GeoLite2-City.mmdb=/root/geoip-test.mmdb >/dev/null'
"$VM_DIR/push.sh" k3s-1 "$ROOT/lab/runs/server/data/ca.pem" /root/infrensic-ca.pem >/dev/null
node 'k3s kubectl -n orchard create configmap infrensic-ca --from-file=ca.pem=/root/infrensic-ca.pem >/dev/null'
"$VM_DIR/push.sh" k3s-1 "$out/collector.yaml" /root/collector.yaml >/dev/null
node 'k3s kubectl -n orchard create configmap otel-collector-config --from-file=collector.yaml=/root/collector.yaml >/dev/null'
sed -e "s|@APP_IMAGE@|docker.io/library/$app_image|g" -e "s|@DURATION@|$((traffic_s + after_s))|g" -e "s|@CONFIG_SHA@|gate|g" "$ROOT/lab/targets/app/manifests.yaml" > "$out/manifests.yaml"
"$VM_DIR/push.sh" k3s-1 "$out/manifests.yaml" /root/app-manifests.yaml >/dev/null
node 'k3s kubectl apply -f /root/app-manifests.yaml >/dev/null 2>&1'
for d in victoria-metrics victoria-logs victoria-traces otel-collector backend frontend-vite importer; do kc -n orchard rollout status "deploy/$d" --timeout=240s >/dev/null || fail "$d did not start"; done
t0=$(date +%s)
echo "stack up at $(date +%T); $((traffic_s / 60)) minutes of traffic, which the known application makes in real time, and $((after_s / 60)) minutes more"
sleep "$traffic_s"
# The hour's last lines and scrapes are sent within seconds: they are in before K is read.
sleep 30

# ---- 3. The board on the hour, held with V a minute before its end, and the pictures. ----
"$serve" ui-link > "$out/link"
from=$((t0 * 1000000000)); to=$((from + traffic_s * 1000000000)); v=$((to - 60000000000))
k="$(curl -sf -H "$auth" "$API/v1/now?project=orchard" | jq -r .k)"
held="from=$from&to=$to&v=$v&k=$k"
board="?view=board&project=orchard&dash=overview&dv=2&pv=1&$held"
# The truth, a file a pod, as each pod writes it.
mkdir -p "$out/truth"
for pod in $(node 'ls /var/lib/infr-lab-truth'); do node "cat /var/lib/infr-lab-truth/$pod/*.jsonl" > "$out/truth/$pod.jsonl"; done
if js "$ROOT/lab/tests/board_expect.mjs" "$out/truth" "$from" "$to" "$v" > "$out/truth.json" 2> "$out/truth.err"; then
  jq --arg address "$board" --arg build "$built" '. + {address: $address, build: $build}' "$out/truth.json" > "$out/want.json"
else
  # board-check.mjs then fails on the want, and the pictures are still taken.
  echo "  FAIL the want could not be made from the truth: $(tail -1 "$out/truth.err")"; status=1
  echo '{}' > "$out/want.json"
fi
export PLAYWRIGHT_BROWSERS_PATH="$ROOT/target/ms-playwright"
echo "== the board's check, against the truth"
(cd "$ROOT/ui" && js scripts/board-check.mjs "$out/link" "$board" "$out/want.json" "$out/readout.json") > "$out/board-check.txt" 2>&1 && checked=0 || checked=$?
sed 's/^/  /' "$out/board-check.txt"
backend="$(jq -rn --arg s "host:$k3s1,K8s,orchard,backend" '$s|@uri')"
shots=(
  "board::$board::settled"
  "board-narrow::$board::settled::390x844"
  "board-drawer::$board::settled::::[data-id=backend] button"
)
if [ "$editing" = 1 ]; then
  shots+=(
    "board-edit::$board::settled::::role=button[name=\"Edit\"s]&&[data-panel=failed] .panel-grip"
    "board-json::$board::settled::::role=button[name=\"{ } JSON\"s]"
    "board-history::$board::settled::::role=button[name=\"History\"s]"
  )
fi
shots+=(
  "overview-link::?view=overview&project=orchard&$held::settled::::::::?view=board&project=orchard&$held"
  "hosts-narrow::?view=hosts&$held::settled::390x844"
  "backend::?view=services&$held&sel=$backend::settled"
  "services::?view=services&$held::settled"
  "map::?view=map&$held::settled"
  "map-backend::?view=map&$held&sel=$backend::settled"
  "logs::?view=logs&$held::settled"
  "traces::?view=traces&$held::settled"
  "platform::?view=platform&$held::settled"
  "hosts::?view=hosts&$held::settled"
  "ports::?view=ports&$held::settled"
)
(cd "$ROOT/ui" && js scripts/views.mjs "$out/link" "$out/shots" "${shots[@]}") && pictured=0 || pictured=$?

# ---- 4. A following board after two refreshes, then the speeds. ----
(cd "$ROOT/ui" && js scripts/views.mjs "$out/link" "$out/shots" "board-following::?view=board&project=orchard::65s+settled") && followed=0 || followed=$?
(cd "$ROOT/ui" && js scripts/timing.mjs "$out/link" "$out/timing.json" "host:$k3s1,K8s,orchard,backend" --project orchard --want "$out/want.json" > "$out/timing.out" 2> "$out/timing.err") && timed=0 || timed=$?
[ "$timed" = 0 ] && jq -c '{"board cold": (.["board cold"] | del(.requests)), "board warm": (.["board warm"] | del(.requests))}' "$out/timing.json" || tail -3 "$out/timing.err"

# ---- 5. The checks. ----
# A generator writes "done" to its truth when its traffic stops. None had: the board, the pictures
# and the speeds were taken under the traffic.
if node 'ls /var/lib/infr-lab-truth/*/*.jsonl >/dev/null && ! grep -q "\"kind\":\"done\"" /var/lib/infr-lab-truth/*/*.jsonl'; then running=yes; else running=no; fi
echo "== checks"
check "the page served is the build made, $built, and every line of the board's check is ok" '[ "$checked" = 0 ] && ! grep -qv "^ok " "$out/board-check.txt"'
check "every shot is pictured" '[ "$pictured" = 0 ] && [ "$followed" = 0 ]'
mark() { jq -r --arg p "$1" --arg m "$2" '.[$p][$m] // "none"' "$out/timing.json" 2>/dev/null || echo none; }
for pass in cold warm; do
  check "board $pass: the drawing's figures within 1 s ($(mark "board $pass" "first figures") ms)" '[ "$timed" = 0 ] && [ "$(mark "board $pass" "first figures")" -le 1000 ]'
  check "board $pass: twelve panels within 3 s ($(mark "board $pass" "every panel") ms)" '[ "$timed" = 0 ] && [ "$(mark "board $pass" "every panel")" -le 3000 ]'
done
check "the application's traffic ran on through the board, the pictures and the timing" '[ "$running" = yes ]'
check "the link and the collector's configuration, which hold tokens, are private to the current user" '[ "$(stat -c "%a %U" "$out/link" "$out/collector.yaml" | sort -u)" = "600 $(id -un)" ]'
if [ "$status" = 0 ]; then echo "PASS page_real.sh$([ "$short" = 1 ] && echo " --short")"; else echo "FAIL page_real.sh"; fi
exit "$status"
