#!/bin/sh
# Every 10 seconds, one JSON line per watched thing with a SHA-256 of its content: each
# service's unit file and drop-in directory, the service binaries, and the package list.
# A reader compares each line with the one before it. This script decides nothing.
out=/var/lib/infr-lab/host-watch.jsonl
mkdir -p "$(dirname "$out")"
sum() { sha256sum | cut -d' ' -f1; }
line() {  # kind name sha [entity]
  if [ -n "${4:-}" ]; then
    printf '{"ts_ns":%s,"kind":"%s","name":"%s","sha256":"%s","entity":"%s"}\n' "$ts" "$1" "$2" "$3" "$4"
  else
    printf '{"ts_ns":%s,"kind":"%s","name":"%s","sha256":"%s"}\n' "$ts" "$1" "$2" "$3"
  fi
}
while :; do
  ts="$(date +%s%N)"
  {
    for service in front mid back; do
      unit="/etc/systemd/system/$service.service"
      [ -f "$unit" ] || continue
      line unit "$service.service" "$(sum < "$unit")" "$service"
      # A drop-in changes how the unit runs without touching the unit file.
      line unit "$service.service.d" "$( { ls "$unit.d" 2>/dev/null; cat "$unit.d"/* 2>/dev/null; } | sum)" "$service"
    done
    for binary in /usr/local/bin/infr-lab /usr/local/bin/infr-agent; do
      [ -f "$binary" ] && line binary "$binary" "$(sum < "$binary")"
    done
    if command -v rpm >/dev/null 2>&1; then
      line packages rpm "$(rpm -qa | sort | sum)"
    else
      line packages dpkg "$(dpkg-query -W 2>/dev/null | sum)"
    fi
  } >> "$out"
  sleep 10
done
