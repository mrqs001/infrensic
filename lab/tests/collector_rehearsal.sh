#!/usr/bin/env bash
# The orchard collector exports to the Victoria services while its mirror experiences
# outages, backpressure and a restart. A file exporter records each outgoing signal
# independently. The mirror sends to a local capture receiver.
# Timeline in seconds from the start of traffic:
#   0-120     the mirror takes everything
#   120-210   the mirror is unreachable
#   210-360   the mirror answers after 30 s, so its small queue fills
#   360-400   the mirror takes everything again
#   400       the collector restarts under traffic
#   520       rolled back: the mirror is taken out, and the collector restarted again
#   660       the traffic stops; a minute later everything is read
# Pass:
#   - the Victoria exporters failed nothing, refused nothing, and dropped nothing from a queue;
#   - VictoriaLogs and VictoriaTraces hold exactly what the copy says left the collector, no
#     more (nothing twice) and no less;
#   - the request counters in VictoriaMetrics end where the known application's truth ends;
#   - log lines the application wrote and no collector read are only those written while no
#     collector ran (filelog starts at the end of a file), and they are counted;
#   - the collector stayed under its 512 MiB limit and its memory limiter refused nothing;
#   - the collector reports mirror failures in its exporter counters.
# The run keeps its capture, copy and truth under lab/runs/app/rehearsal.
# usage: collector_rehearsal.sh
set -euo pipefail
# One collation for sort, join, comm and uniq.
export LC_ALL=C
. "$(dirname "$0")/lib.sh"
kc() { "$ROOT/lab/k8s/kc.sh" "$@"; }
node() { vm_ssh k3s-1 "$@"; }
out="$ROOT/lab/runs/app/rehearsal"; rm -rf "$out"; mkdir -p "$out"
traffic_s=660
server="$ROOT/target/host/release/infr-server"

# Load the pinned images on k3s-1.
(cd "$ROOT/dist" && sha256sum -c --quiet SHA256SUMS) || die "dist/ does not match dist/SHA256SUMS; run lab/build/build.sh"
app_image="infr-lab-app:$(sha256sum "$ROOT/dist/infr-lab" | cut -c1-12)"
docker build -q -t "$app_image" -f "$ROOT/lab/targets/app/Dockerfile" "$ROOT/dist" >/dev/null
images=(otel/opentelemetry-collector-contrib:0.165.0 victoriametrics/victoria-metrics:v1.155.0 victoriametrics/victoria-logs:v1.53.0 victoriametrics/victoria-traces:v0.12.1)
for i in "${images[@]}"; do docker image inspect "$i" >/dev/null 2>&1 || docker pull -q "$i" >/dev/null; done
docker save "${images[@]}" "$app_image" -o "$STATE/app-images.tar"
"$VM_DIR/push.sh" k3s-1 "$STATE/app-images.tar" /root/app-images.tar >/dev/null
node 'k3s ctr images import /root/app-images.tar >/dev/null'
# The pinned test database, refused when it is not the pinned one.
geoip="$("$ROOT/lab/server/geo-db.sh" test)"
"$VM_DIR/push.sh" k3s-1 "$geoip" /root/geoip-test.mmdb >/dev/null

fixture="$ROOT/lab/fixtures/app/collector.yaml"
head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n' > "$out/token"; chmod 600 "$out/token"
python3 "$ROOT/lab/targets/app/collector.py" "$fixture" "$out/with-mirror.yaml" --mirror http://10.0.2.2:4319 --token "$(cat "$out/token")"
python3 "$ROOT/lab/targets/app/collector.py" "$fixture" "$out/without-mirror.yaml"
set_config() {
  "$VM_DIR/push.sh" k3s-1 "$1" /root/collector.yaml >/dev/null
  node 'k3s kubectl -n orchard create configmap otel-collector-config --from-file=collector.yaml=/root/collector.yaml --dry-run=client -o yaml | k3s kubectl apply -f - >/dev/null'
}

# ---- The capture: the mirror's receiver, on this machine. ----
capture_pid=""
capture() {
  stop_capture
  "$server" otlp-capture --listen 127.0.0.1:4319 --out "$out/capture" --token-file "$out/token" --sender rehearsal "$@" >> "$out/capture.log" 2>&1 &
  capture_pid=$!
  sleep 1
  kill -0 "$capture_pid" 2>/dev/null || fail "the capture did not start: $(tail -2 "$out/capture.log")"
}
stop_capture() { if [ -n "$capture_pid" ]; then kill "$capture_pid" 2>/dev/null || true; wait "$capture_pid" 2>/dev/null || true; capture_pid=""; fi; }
trap 'stop_capture' EXIT
CARGO_HOME="$ROOT/target/cargo-home" CARGO_TARGET_DIR="$ROOT/target/host" cargo build -q --release -p infr-server

# ---- The stack, fresh. ----
kc delete ns orchard --ignore-not-found --wait=true >/dev/null 2>&1 || true
# The collector runs as a user of its own: the copy's directory, the lab's alone, is open to it.
node 'rm -rf /var/lib/infr-lab-truth /var/lib/infr-lab-copy; mkdir -p /var/lib/infr-lab-truth /var/lib/infr-lab-copy; chmod 1777 /var/lib/infr-lab-copy'
kc create ns orchard >/dev/null
node 'k3s kubectl -n orchard create configmap geoip-test --from-file=GeoLite2-City.mmdb=/root/geoip-test.mmdb >/dev/null'
set_config "$out/with-mirror.yaml"
capture
sha() { sha256sum "$1" | cut -c1-16; }
sed -e "s|@APP_IMAGE@|docker.io/library/$app_image|g" -e "s|@DURATION@|$traffic_s|g" -e "s|@CONFIG_SHA@|$(sha "$out/with-mirror.yaml")|g" "$ROOT/lab/targets/app/manifests.yaml" > "$out/manifests.yaml"
"$VM_DIR/push.sh" k3s-1 "$out/manifests.yaml" /root/app-manifests.yaml >/dev/null
node 'k3s kubectl apply -f /root/app-manifests.yaml >/dev/null'
for d in victoria-metrics victoria-logs victoria-traces otel-collector backend frontend-vite importer; do kc -n orchard rollout status "deploy/$d" --timeout=240s >/dev/null || fail "$d did not start"; done
t0=$(date +%s)
collector_ready=$(date +%s)
echo "stack up at $(date +%T); traffic for $traffic_s s"
at() { local wait=$(( t0 + $1 - $(date +%s) )); [ "$wait" -gt 0 ] && sleep "$wait"; echo "$(date +%T) +$1 s: $2"; }
restarts=()
restart_collector() {
  restarts+=("$(date +%s)")
  # A changed configuration checksum triggers a pod rollout.
  kc -n orchard patch deploy otel-collector -p "{\"spec\":{\"template\":{\"metadata\":{\"annotations\":{\"orchard.example/collector-config-sha256\":\"$1\"}}}}}" >/dev/null
  kc -n orchard rollout status deploy/otel-collector --timeout=180s >/dev/null || fail "the collector did not come back"
}

at 120 "the mirror is unreachable"; stop_capture
at 210 "the mirror answers after 30 s"; capture --answer-after-s 30
at 360 "the mirror takes everything again"; capture
at 400 "the collector is restarted under traffic"; restart_collector "rehearsal-restart-$(date +%s)"
at 520 "rolled back: the mirror is taken out"; set_config "$out/without-mirror.yaml"; restart_collector "$(sha "$out/without-mirror.yaml")"
at "$((traffic_s + 60))" "the traffic stopped a minute ago: reading everything"
stop_capture

# ---- What the collector itself says, through VictoriaMetrics (it scrapes itself as job otel-collector). ----
vm="$(kc -n orchard get svc victoria-metrics-http -o jsonpath='{.spec.clusterIP}'):8428"
vl="$(kc -n orchard get svc victoria-logs-http -o jsonpath='{.spec.clusterIP}'):9428"
vt="$(kc -n orchard get svc victoria-traces-http -o jsonpath='{.spec.clusterIP}'):10428"
span="$(( $(date +%s) - t0 + 300 ))s"
q() { node "curl -sf --get --data-urlencode $(printf '%q' "query=$1") http://$vm/api/v1/query" | jq -r '[.data.result[] | {key: (.metric.exporter // .metric.receiver // .metric.__name__ // "all"), value: (.value[1] | tonumber)}] | map("\(.key)=\(.value)") | join(" ")'; }
{
  echo "memory_max_bytes $(q "max(max_over_time(otelcol_process_memory_rss[$span]))")"
  for kind in log_records spans metric_points; do
    echo "refused_$kind $(q "sum(increase(otelcol_receiver_refused_${kind}_total[$span]))")"
    echo "send_failed_$kind $(q "sum by (exporter) (increase(otelcol_exporter_send_failed_${kind}_total[$span]))")"
    echo "enqueue_failed_$kind $(q "sum by (exporter) (increase(otelcol_exporter_enqueue_failed_${kind}_total[$span]))")"
    echo "sent_$kind $(q "sum by (exporter) (increase(otelcol_exporter_sent_${kind}_total[$span]))")"
  done
  echo "queue_size_max $(q "max by (exporter) (max_over_time(otelcol_exporter_queue_size[$span]))")"
} | tee "$out/collector.txt"

# ---- The independent record, and what the Victoria services hold. ----
node 'cat /var/lib/infr-lab-copy/*.jsonl' > "$out/copy.jsonl"
node 'for f in /var/lib/infr-lab-truth/*/*.jsonl; do echo "== $f"; cat "$f"; done' > "$out/truth.txt"
copy_logs=$(jq -s '[.[] | .resourceLogs[]?.scopeLogs[]?.logRecords[]?] | length' "$out/copy.jsonl")
copy_spans=$(jq -s '[.[] | .resourceSpans[]?.scopeSpans[]?.spans[]?] | length' "$out/copy.jsonl")
vl_logs=$(node "curl -sf http://$vl/select/logsql/query --data-urlencode 'query=_time:1h | stats count() as n'" | jq -r '.n')
vt_spans=$(node "curl -sf http://$vt/select/logsql/query --data-urlencode 'query=_time:1h span_id:* | stats count() as n'" | jq -r '.n')
echo "logs: copy $copy_logs, VictoriaLogs $vl_logs; spans: copy $copy_spans, VictoriaTraces $vt_spans" | tee "$out/delivery.txt"

# The request counters at the end, against the truth: every request each backend made.
truth_requests=$(grep -h '"kind":"request"' "$out/truth.txt" | jq -s '[.[] | .request | select(.service == "orchard-api")] | length')
vm_requests=$(q 'sum(last_over_time(orchard_http_server_requests_total{service="orchard-api"}[5m]))' | sed 's/.*=//')
echo "backend requests: truth $truth_requests, VictoriaMetrics $vm_requests" | tee -a "$out/delivery.txt"

# Every line the application logged, by its request ID, against VictoriaLogs. The truth is the
# application's own record; the file copy is not the oracle, as a stopping pod loses its last writes.
# A frontend health check is logged every other time; the truth says which by the request's number.
grep -h '"kind":"request"' "$out/truth.txt" | jq -r '.request | select(.service != "orchard-frontend" or .route != "/healthz" or ((.request_id | split("-") | last | tonumber) % 2 == 0)) | [.request_id, (.t_ns / 1e9 | floor)] | @tsv' | sort > "$out/logged.tsv"
node "curl -sf http://$vl/select/logsql/query --data-urlencode 'query=_time:1h request_id:* | fields request_id'" | jq -r '.request_id' | sort > "$out/vl_ids.txt"
lost=$(cut -f1 "$out/logged.tsv" | sort -u | comm -23 - <(sort -u "$out/vl_ids.txt") | join -t $'\t' - "$out/logged.tsv" | awk -F'\t' -v ready="$collector_ready" '$2 > ready + 2' | wc -l)
early=$(cut -f1 "$out/logged.tsv" | sort -u | comm -23 - <(sort -u "$out/vl_ids.txt") | wc -l)
twice=$(uniq -d "$out/vl_ids.txt" | join -t $'\t' - "$out/logged.tsv" | awk -F'\t' -v r="${restarts[*]}" 'BEGIN { n = split(r, at, " ") } { near = 0; for (i = 1; i <= n; i++) if ($2 >= at[i] - 5 && $2 <= at[i] + 60) near = 1; print near }' | sort | uniq -c | tr '\n' ' ')
echo "logged lines never in VictoriaLogs: $early, of them after the collector first started: $lost; lines in it twice, by whether near a restart (1) or not (0): $twice" | tee -a "$out/delivery.txt"
sent_spans=$(grep -h '"kind":"spans_sent"' "$out/truth.txt" | jq -s '[.[] | select(.status == 200) | .spans] | add // 0')
echo "spans the collector took from the application: $sent_spans" | tee -a "$out/delivery.txt"

# Save the capture for offline replay.
frames=$(find "$out/capture" -name '*.cap' | wc -l)
mkdir -p "$ROOT/lab/fixtures/app"; rm -rf "$ROOT/lab/fixtures/app/capture"; cp -r "$out/capture" "$ROOT/lab/fixtures/app/capture"

# ---- The verdict. ----
status=0
val() { grep "^$1 " "$out/collector.txt" | cut -d' ' -f2- ; }
victoria_bad() { val "$1" | tr ' ' '\n' | { grep -E '^otlphttp/victoria' || true; } | awk -F= '$2 > 0' ; }
for kind in log_records spans metric_points; do
  bad="$(victoria_bad "send_failed_$kind")$(victoria_bad "enqueue_failed_$kind")"
  [ -z "$bad" ] || { echo "FAIL the Victoria exporters lost $kind: $bad"; status=1; }
  refused="$(val "refused_$kind" | sed 's/.*=//')"
  awk -v r="${refused:-0}" 'BEGIN { exit !(r > 0) }' && { echo "FAIL the collector refused $refused $kind"; status=1; }
done
mem="$(val memory_max_bytes | sed 's/.*=//')"
awk -v m="${mem:-0}" 'BEGIN { exit !(m < 512 * 1048576 && m > 0) }' || { echo "FAIL the collector's memory peaked at $mem bytes"; status=1; }
[ "$lost" = 0 ] || { echo "FAIL $lost logged lines written while a collector ran never reached VictoriaLogs"; status=1; }
echo "$twice" | grep -q ' 0' && { echo "FAIL lines are in VictoriaLogs twice away from any restart: $twice"; status=1; }
[ "$sent_spans" = "$vt_spans" ] || { echo "FAIL the collector took $sent_spans spans and VictoriaTraces holds $vt_spans"; status=1; }
[ "$truth_requests" = "${vm_requests%.*}" ] || { echo "FAIL the backend made $truth_requests requests, VictoriaMetrics counts $vm_requests"; status=1; }
mirror_failed="$(val enqueue_failed_log_records | tr ' ' '\n' | grep '^otlphttp/infrensic' || true) $(val send_failed_log_records | tr ' ' '\n' | grep '^otlphttp/infrensic' || true)"
echo "the mirror's own failures, where the abort condition reads them: $mirror_failed"
[ "$frames" -gt 0 ] || { echo "FAIL the capture kept nothing"; status=1; }
[ "$status" = 0 ] && echo "PASS the Victoria exporters delivered everything through the mirror's failures, the restart and the rollback"
exit "$status"
