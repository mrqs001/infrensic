#!/usr/bin/env bash
# Native control: the released OBI binary on the same guest and traffic the Rust agent gets.
# usage: obi_native.sh <vm> [requests] [rate]
# Writes lab/runs/native/<vm>/spans.jsonl and prints span counts by service and kind.
set -euo pipefail
. "$(dirname "$0")/lib.sh"
vm="${1:?usage: obi_native.sh <vm> [requests] [rate]}"
requests="${2:-200}"; rate="${3:-50}"
OBI_VERSION=v1.0.0
OBI_SHA256=962a7f05245ccfec0c1c54c4d3671fa22cd497d807e78fc23eddffbe5593a10f
ensure_vm "$vm"; push_build "$vm"
ip="$(lab_ip "$vm")"
duration="$(awk -v n="$requests" -v r="$rate" 'BEGIN { printf "%.3f", n / r }')"

vm_ssh "$vm" "
  set -e
  mkdir -p /opt/obi && cd /opt/obi
  if [ ! -x /opt/obi/obi ]; then
    curl -fsSL -o obi.tar.gz https://github.com/open-telemetry/opentelemetry-ebpf-instrumentation/releases/download/$OBI_VERSION/obi-$OBI_VERSION-linux-amd64.tar.gz
    echo '$OBI_SHA256  obi.tar.gz' | sha256sum -c --quiet
    tar -xzf obi.tar.gz
    bin=\$(find . -type f -name obi -perm -u+x | head -1); [ -n \"\$bin\" ] && [ \"\$bin\" != ./obi ] && cp \"\$bin\" ./obi
  fi
  ./obi --version 2>/dev/null | head -1 || true"

start_chain "$vm"
vm_ssh "$vm" "
  pkill -x obi 2>/dev/null; sleep 0.5
  (OTEL_EBPF_OPEN_PORT=7001-7003 OTEL_EBPF_TRACE_PRINTER=json OTEL_EBPF_BPF_CONTEXT_PROPAGATION=disabled /opt/obi/obi > /root/obi-native.jsonl 2> /root/obi-native.err &)
  sleep 8
  /usr/local/bin/infr-lab traffic drive --name driver --instance driver-1 --target http://$ip:7001 --rate $rate --duration $duration --out /root/drive.jsonl
  sleep 6
  pkill -x obi; sleep 1; true"
out="$ROOT/lab/runs/native/$vm"; mkdir -p "$out"
vm_ssh "$vm" cat /root/obi-native.jsonl > "$out/spans.jsonl"
vm_ssh "$vm" 'tail -5 /root/obi-native.err' > "$out/stderr.tail" || true
stop_chain "$vm"
# OBI prints one JSON array of spans per batch, between its log lines.
grep '^\[' "$out/spans.jsonl" | jq -c '.[]' > "$out/spans.flat.jsonl" || true
jq -s --arg vm "$vm" --arg kernel "$(cat "$STATE/vms/$vm/uname")" --arg version "$OBI_VERSION" --arg sha "$OBI_SHA256" \
  --argjson requests "$requests" --argjson rate "$rate" \
  '{vm: $vm, kernel: $kernel, obi_version: $version, obi_tarball_sha256: $sha, requests: $requests, rate: $rate,
    selection: "OTEL_EBPF_OPEN_PORT=7001-7003, context propagation disabled",
    spans: (map(select(.type != "ProcessAlive")) | group_by([.type, .kind, .hostPort])
            | map({type: .[0].type, kind: .[0].kind, server_port: .[0].hostPort, count: length}))}' \
  "$out/spans.flat.jsonl" > "$out/summary.json"
control="$ROOT/lab/runs/native/obi-native-control.json"
[ -f "$control" ] || echo '{}' > "$control"
jq --arg vm "$vm" --slurpfile s "$out/summary.json" '.[$vm] = $s[0]' "$control" > "$control.tmp" && mv "$control.tmp" "$control"
echo "native OBI on $vm ($(cat "$STATE/vms/$vm/uname")), $requests requests at $rate/s:"
jq -r '.spans[] | "  \(.kind) port \(.server_port): \(.count)"' "$out/summary.json"
total="$(jq '[.spans[].count] | add // 0' "$out/summary.json")"
[ "$total" -gt 0 ] || fail "$vm: native OBI reported no spans. This is a shared prerequisite failure, not a result about Rust."
echo "PASS native-control $vm: $total spans"
