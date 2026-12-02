#!/usr/bin/env bash
# The orchard collector sends the application's telemetry to the lab
# server, through an outage of the server and one of ClickHouse, and Infrensic's answers are
# checked against the application's truth and against the lab's own VictoriaMetrics and
# VictoriaLogs, which the same collector feeds. About 12 minutes: 8 minutes of traffic, because
# the two outages need two minutes each to start, end and drain, then two minutes to read.
#
# The stack is the rehearsal's (lab/targets/app), with agents on both k3s nodes sending to the
# lab server so the map holds the workloads telemetry is tied to. The collector's sender is
# configured to survive both outages with a queue of 2,000 and ten minutes of retries.
# Pass:
#   - each source identifies its matching workload or explains why it is untied;
#   - every request's count, by route and status, equals the truth, in Infrensic and in VictoriaMetrics;
#   - every log line written while the collector ran is held once, and spans the collector took are all
#     held once, counted as rows so that a span delivered twice shows;
#   - the App Overview's rates, quantiles and top routes, and the Logs dashboard's counts by
#     route and country, are the same in Infrensic as in Victoria at every step: the same series
#     at the same steps on both sides, and none of them empty.
# usage: app_telemetry.sh
set -euo pipefail
export LC_ALL=C
. "$(dirname "$0")/lib.sh"
export INFR_SERVER=1
kc() { "$ROOT/lab/k8s/kc.sh" "$@"; }
node() { vm_ssh k3s-1 "$@"; }
out="$ROOT/lab/runs/app/gate"; rm -rf "$out"; mkdir -p "$out"
traffic_s=480
serve="$ROOT/lab/server/serve.sh"
state=/var/lib/infr-observe
status=0
check() { if eval "$2"; then echo "  ok   $1"; else echo "  FAIL $1"; status=1; fi; }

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

# ---- The server, empty, with a token for the collector, and agents on both nodes. ----
# The last run's stack goes first: its collector would otherwise keep sending into the wiped server.
kc delete ns orchard --ignore-not-found --wait=true >/dev/null 2>&1 || true
server_case
"$serve" stop; "$serve" start
token="$("$serve" collector-token lab-collector cluster:lab)"
for n in k3s-1 k3s-2; do
  push_build "$n"
  vm_ssh "$n" "systemctl stop infr-observe 2>/dev/null; systemctl reset-failed infr-observe 2>/dev/null; rm -rf $state"
  server_enrol "$n"
  vm_ssh "$n" "systemd-run -q --unit=infr-observe /usr/local/bin/infr-agent observe --connections --out $state --scan-interval-s 5 $(agent_server_args) && sleep 3 && systemctl is-active -q infr-observe" || fail "$n: the agent did not start"
done
read -r -a cluster <<<"$(cluster_args lab k3s-1 k3s-2)"
producers="${cluster[3]}"

# ---- The orchard collector, sending to the server over TLS. ----
python3 "$ROOT/lab/targets/app/collector.py" "$ROOT/lab/fixtures/app/collector.yaml" "$out/collector.yaml" --mirror https://10.0.2.2:4318 --token "$token" --ca /infrensic/ca.pem --queue 2000 --retry-s 600
kc delete ns orchard --ignore-not-found --wait=true >/dev/null 2>&1 || true
node 'rm -rf /var/lib/infr-lab-truth /var/lib/infr-lab-copy; mkdir -p /var/lib/infr-lab-truth /var/lib/infr-lab-copy; chmod 1777 /var/lib/infr-lab-copy'
kc create ns orchard >/dev/null
node 'k3s kubectl -n orchard create configmap geoip-test --from-file=GeoLite2-City.mmdb=/root/geoip-test.mmdb >/dev/null'
"$VM_DIR/push.sh" k3s-1 "$ROOT/lab/runs/server/data/ca.pem" /root/infrensic-ca.pem >/dev/null
node 'k3s kubectl -n orchard create configmap infrensic-ca --from-file=ca.pem=/root/infrensic-ca.pem >/dev/null'
"$VM_DIR/push.sh" k3s-1 "$out/collector.yaml" /root/collector.yaml >/dev/null
node 'k3s kubectl -n orchard create configmap otel-collector-config --from-file=collector.yaml=/root/collector.yaml >/dev/null'
sed -e "s|@APP_IMAGE@|docker.io/library/$app_image|g" -e "s|@DURATION@|$traffic_s|g" -e "s|@CONFIG_SHA@|gate|g" "$ROOT/lab/targets/app/manifests.yaml" > "$out/manifests.yaml"
"$VM_DIR/push.sh" k3s-1 "$out/manifests.yaml" /root/app-manifests.yaml >/dev/null
node 'k3s kubectl apply -f /root/app-manifests.yaml >/dev/null 2>&1'
for d in victoria-metrics victoria-logs victoria-traces otel-collector backend frontend-vite importer; do kc -n orchard rollout status "deploy/$d" --timeout=240s >/dev/null || fail "$d did not start"; done
t0=$(date +%s); ready=$t0
echo "stack up at $(date +%T); traffic for $traffic_s s"
at() { local wait=$(( t0 + $1 - $(date +%s) )); [ "$wait" -gt 0 ] && sleep "$wait"; echo "$(date +%T) +$1 s: $2"; }
at 120 "the server stops for 60 s"; "$serve" stop
at 180 "the server starts again"; "$serve" start
at 240 "ClickHouse stops for 30 s"; docker stop -t 5 infr-server-clickhouse >/dev/null
at 270 "ClickHouse starts again"; docker start infr-server-clickhouse >/dev/null
at "$((traffic_s + 90))" "the traffic stopped 90 s ago: reading everything"
for n in k3s-1 k3s-2; do vm_ssh "$n" 'systemctl stop infr-observe; true'; done
node 'for f in /var/lib/infr-lab-truth/*/*.jsonl; do cat "$f"; done' > "$out/truth.jsonl"

# The window everything is asked over: whole minutes, inside the traffic.
from=$(( (t0 / 60 + 1) * 60 )); to=$(( (t0 + traffic_s) / 60 * 60 ))
from_ns="${from}000000000"; to_ns="${to}000000000"
API="http://127.0.0.1:7480"; auth="Authorization: Bearer $(cat "$ROOT/lab/runs/server/data/api-token")"
ask() { curl -sf -H "$auth" --get "$API$1" "${@:2}"; }
k=$(ask "/v1/graph?at=newest" | jq '.k')
vm="$(kc -n orchard get svc victoria-metrics-http -o jsonpath='{.spec.clusterIP}'):8428"
vl="$(kc -n orchard get svc victoria-logs-http -o jsonpath='{.spec.clusterIP}'):9428"
promql() { node "curl -sf --get --data-urlencode $(printf '%q' "query=$1") --data-urlencode start=$from --data-urlencode end=$to --data-urlencode step=60 http://$vm/api/v1/query_range"; }
logsql() { node "curl -sf http://$vl/select/logsql/query --data-urlencode $(printf '%q' "query=$1")"; }

echo "== ties"
ask "/v1/app/sources" --data-urlencode "from=$from_ns" --data-urlencode "to=$to_ns" --data-urlencode cluster=lab --data-urlencode "producers=$producers" > "$out/sources.json"
tie_of() { jq -r --arg f "$1" '[.sources[] | select(.source | '"$1"') | (.tie.Tied | if . then "\(.workload.name) by \(.rule)" else empty end) // "untied: \(.tie.Untied.why)"] | unique | join("; ")' "$out/sources.json"; }
check "the backend's scrape ties to backend by its address" '[ "$(tie_of '\''.resource["service.name"] == "backend"'\'')" = "backend by scrape-address" ]'
check "the backend's log lines tie to backend by pod UID" '[ "$(tie_of '\''.service == "orchard-api" and .log_path != null'\'')" = "backend by pod-uid" ]'
check "the frontend's lines tie to frontend-vite by pod UID" '[ "$(tie_of '\''.service == "orchard-frontend"'\'')" = "frontend-vite by pod-uid" ]'
check "the importer's lines tie to importer by pod UID" '[ "$(tie_of '\''.service == "orchard-importer"'\'')" = "importer by pod-uid" ]'
check "the backend's spans tie to backend by pod name" '[ "$(tie_of '\''.service == "orchard-api" and .log_path == null and (.signals | index("traces"))'\'')" = "backend by pod-name" ]'
# The collector labels its own metrics with its own resource (otelcol-contrib and a UUID): nothing in it names a pod.
check "the collector's own metrics are untied" 'tie_of '\''.resource["service.name"] == "otelcol-contrib"'\'' | grep -q "name no container"'
check "Victoria's scrapes are untied, addressed by a Service name" 'tie_of '\''.resource["service.name"] == "victoria-metrics"'\'' | grep -q "Service name"'

echo "== counts against the truth"
jq -r 'select(.kind == "request") | .request | select(.service == "orchard-api") | "\(.route)\t\(.status)"' "$out/truth.jsonl" | sort | uniq -c | awk '{print $2"\t"$3"\t"$1}' | sort > "$out/truth-requests.tsv"
# Read once the traffic has ended: the truth counts every request to its end.
end=$(( t0 + traffic_s + 60 ))
ask "/v1/app/series" --data-urlencode name=orchard_http_server_requests_total --data-urlencode fn=last --data-urlencode "from=${end}000000000" --data-urlencode "to=${end}000000000" --data-urlencode step_s=60 --data-urlencode by=label.route --data-urlencode by=label.status_code --data-urlencode where=label.service=orchard-api --data-urlencode "k=$k" > "$out/requests.json"
jq -r '.series[] | "\(.labels["label.route"])\t\(.labels["label.status_code"])\t\(.values[0] | floor)"' "$out/requests.json" | sort > "$out/infrensic-requests.tsv"
check "requests by route and status equal the truth in Infrensic" '[ -s "$out/truth-requests.tsv" ] && diff -q "$out/truth-requests.tsv" "$out/infrensic-requests.tsv" >/dev/null'
node "curl -sf --get --data-urlencode 'query=sum by (route, status_code) (last_over_time(orchard_http_server_requests_total{service=\"orchard-api\"}[5m]))' --data-urlencode time=$end http://$vm/api/v1/query" | jq -r '.data.result[] | "\(.metric.route)\t\(.metric.status_code)\t\(.value[1] | tonumber | floor)"' | sort > "$out/vm-requests.tsv"
check "requests by route and status equal the truth in VictoriaMetrics" '[ -s "$out/truth-requests.tsv" ] && diff -q "$out/truth-requests.tsv" "$out/vm-requests.tsv" >/dev/null'

jq -r 'select(.kind == "request") | .request | select(.service != "orchard-frontend" or .route != "/healthz" or ((.request_id | split("-") | last | tonumber) % 2 == 0)) | select(.t_ns / 1e9 > '"$ready"' + 2) | .service' "$out/truth.jsonl" | sort | uniq -c | awk '{print $2"\t"$1}' > "$out/truth-lines.tsv"
ask "/v1/app/logs/stats" --data-urlencode "from=$(( ready + 2 ))000000000" --data-urlencode "to=$(( t0 + traffic_s + 60 ))000000000" --data-urlencode by=service --data-urlencode agg=count --data-urlencode "or=attr.event_name=http_request_completed" --data-urlencode "or=attr.event_name=frontend_access" --data-urlencode "k=$k" > "$out/lines.json"
jq -r '.groups[] | "\(.by.service)\t\(.values.count)"' "$out/lines.json" | sort > "$out/infrensic-lines.tsv"
check "request lines by service equal the truth" '[ -s "$out/truth-lines.tsv" ] && diff -q "$out/truth-lines.tsv" "$out/infrensic-lines.tsv" >/dev/null'
sent=$(jq -s '[.[] | select(.kind == "spans_sent" and .status == 200) | .spans] | add // 0' "$out/truth.jsonl")
. "$ROOT/lab/runs/server/env"
# Rows held, not distinct IDs: each stored request's rows once, as reads take them, so a span
# delivered twice is counted twice and fails the check.
held=$(docker exec infr-server-clickhouse clickhouse-client --password "$INFR_CLICKHOUSE_PASSWORD" -q "SELECT count() FROM (SELECT 1 FROM app_spans WHERE tenant = 'default' LIMIT 1 BY producer, epoch, seq, ordinal)")
check "spans the collector took ($sent) are all held once ($held)" '[ "$sent" -gt 0 ] && [ "$sent" = "$held" ]'

echo "== orchard queries, both ways, every minute from $(date -d @$from +%T) to $(date -d @$to +%T)"
same() {  # LABEL PROMQL INFRENSIC-QUERY-ARGS... : values at each step, by each result's labels
  local label="$1" q="$2"; shift 2
  promql "$q" | jq -r '.data.result[] | (.metric | to_entries | map(.value) | join(",")) as $l | .values[] | "\($l)\t\(.[0])\t\(.[1] | tonumber)"' | sort > "$out/vm-$label.tsv"
  ask "/v1/app/series" --data-urlencode "from=$from_ns" --data-urlencode "to=$to_ns" --data-urlencode step_s=60 --data-urlencode "k=$k" "$@" |
    jq -r '.steps as $t | .series[] | (.labels | to_entries | map(.value) | join(",")) as $l | .values | to_entries[] | select(.value != null) | "\($l)\t\($t[.key] / 1e9 | floor)\t\(.value)"' | sort > "$out/inf-$label.tsv"
  # Both sides must hold the same series at the same steps: another topk winner, a series one side
  # lacks, or two empty answers fail, as a join of what both hold would not show.
  cut -f1,2 "$out/vm-$label.tsv" > "$out/vm-$label.keys"; cut -f1,2 "$out/inf-$label.tsv" > "$out/inf-$label.keys"
  join -t $'\t' -j1 <(awk -F'\t' '{print $1"|"$2"\t"$3}' "$out/vm-$label.tsv" | sort) <(awk -F'\t' '{print $1"|"$2"\t"$3}' "$out/inf-$label.tsv" | sort) |
    awk -F'\t' -v tol="${TOL:-0.000001}" '{ d = $2 - $3; if (d < 0) d = -d; m = ($2 < 0 ? -$2 : $2); if (d > tol * (m > 1 ? m : 1)) bad++; n++ } END { printf "%d steps compared, %d differ\n", n, bad; exit (n == 0 || bad > 0) }' > "$out/same-$label.txt" || true
  local vm_n inf_n; vm_n=$(wc -l < "$out/vm-$label.tsv"); inf_n=$(wc -l < "$out/inf-$label.tsv")
  check "$label: $(cat "$out/same-$label.txt"); Victoria $vm_n values, Infrensic $inf_n" '[ -s "$out/vm-$label.tsv" ] && [ -s "$out/inf-$label.tsv" ] && diff -q "$out/vm-$label.keys" "$out/inf-$label.keys" >/dev/null && grep -q " 0 differ" "$out/same-$label.txt"'
}
api_filter=(--data-urlencode where=label.service=orchard-api --data-urlencode 'where=label.route!~/healthz|/readyz')
same "request rate" 'sum(rate(orchard_http_server_requests_total{service="orchard-api",route!~"/healthz|/readyz"}[75s]))' --data-urlencode name=orchard_http_server_requests_total --data-urlencode fn=rate --data-urlencode window_s=75 "${api_filter[@]}"
same "rate by status" 'sum by (status_code) (rate(orchard_http_server_requests_total{service="orchard-api",route!~"/healthz|/readyz"}[75s]))' --data-urlencode name=orchard_http_server_requests_total --data-urlencode fn=rate --data-urlencode window_s=75 --data-urlencode by=label.status_code "${api_filter[@]}"
same "requests in the last hour" 'sum(increase(orchard_http_server_requests_total{service="orchard-api",route!~"/healthz|/readyz"}[1h]))' --data-urlencode name=orchard_http_server_requests_total --data-urlencode fn=increase --data-urlencode window_s=3600 "${api_filter[@]}"
TOL=0.01 same "p95" 'histogram_quantile(0.95, sum by (le) (rate(orchard_http_server_request_duration_seconds_bucket{service="orchard-api",route!~"/healthz|/readyz"}[75s])))' --data-urlencode name=orchard_http_server_request_duration_seconds_bucket --data-urlencode fn=quantile --data-urlencode q=0.95 --data-urlencode window_s=75 "${api_filter[@]}"
same "readiness" 'max(orchard_active_snapshot_ready{service="orchard-api"})' --data-urlencode name=orchard_active_snapshot_ready --data-urlencode fn=last --data-urlencode agg=max --data-urlencode where=label.service=orchard-api
same "top routes" 'topk(3, sum by (route) (rate(orchard_http_server_requests_total{service="orchard-api",route!~"/healthz|/readyz"}[75s])))' --data-urlencode name=orchard_http_server_requests_total --data-urlencode fn=rate --data-urlencode window_s=75 --data-urlencode by=label.route --data-urlencode topk=3 "${api_filter[@]}"

logs_same() {  # LABEL LOGSQL INFRENSIC-ARGS... : counts by one field over the window
  local label="$1" q="$2"; shift 2
  logsql "_time:[$(date -u -d @$from +%FT%TZ), $(date -u -d @$to +%FT%TZ)) $q" | jq -r '[.[]] | "\(.[0])\t\(.[1])"' | sort > "$out/vl-$label.tsv"
  ask "/v1/app/logs/stats" --data-urlencode "from=$from_ns" --data-urlencode "to=$(( to * 1000000000 - 1 ))" --data-urlencode "k=$k" "$@" | jq -r '.groups[] | [(.by | to_entries | map(.value) | join(",")), .values.count] | @tsv' | sort > "$out/inf-$label.tsv"
  check "$label: $(wc -l < "$out/vl-$label.tsv") groups in VictoriaLogs, the same in Infrensic" '[ -s "$out/vl-$label.tsv" ] && [ -s "$out/inf-$label.tsv" ] && diff -q "$out/vl-$label.tsv" "$out/inf-$label.tsv" >/dev/null'
}
logs_same "lines by route" 'service.name:="orchard-api" event_name:="http_request_completed" | stats by (route) count() n' --data-urlencode where=service=orchard-api --data-urlencode where=attr.event_name=http_request_completed --data-urlencode by=attr.route --data-urlencode agg=count
logs_same "lines by country" 'service.name:="orchard-frontend" geo.country.iso_code:* | stats by (geo.country.iso_code) count() n' --data-urlencode where=service=orchard-frontend --data-urlencode 'where=attr.geo.country.iso_code?' --data-urlencode by=attr.geo.country.iso_code --data-urlencode agg=count

[ "$status" = 0 ] && echo "PASS orchard telemetry, through two outages, is held and answered as the truth and Victoria have it" || echo "FAIL see above"
exit "$status"
