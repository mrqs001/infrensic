#!/usr/bin/env bash
# Exercise the launcher's deadline without waiting for the wall clock.
set -eu
check=$(cd "$(dirname "$0")/.." && pwd)/wait-ready.sh
temp=$(mktemp -d)
trap 'rm -rf "$temp"' EXIT
export log="$temp/log"
touch "$temp/token"
# These functions run inside the Bash probe. Only the successful API read signals readiness.
sleep() {
  SECONDS=$((SECONDS+1))
  case "$trial:$SECONDS" in
    converted:1|converting:23) echo 'infr-server: agents on 127.0.0.1:7443 as localhost, the API on http://localhost' >> "$log" ;;
    converting:4|unready:4) echo 'infr-server: storage upgrade: building app_points.sources_h on its existing parts' >> "$log" ;;
    converting:21|unready:21) echo 'infr-server: storage upgrade complete: tables prepared' >> "$log" ;;
  esac
}
curl() { [[ "$trial" = other || "$trial" = converted || ( "$trial" = converting && $SECONDS -ge 23 ) ]]; }
export -f sleep curl
for trial in converted converting unready stale other; do
  export trial
  echo 'infr-server: storage upgrade: from a previous process' > "$log"
  echo 'infr-server: agents on 127.0.0.1:7443 as localhost, the API on http://localhost' >> "$log"
  if bash "$check" "$$" "$log" "$(wc -c < "$log")" http://localhost "$temp/token" 2>"$temp/said"; then code=0; else code=$?; fi
  case "$trial" in
    converted) [[ $code = 0 && ! -s "$temp/said" ]] ;;
    converting) [[ $code = 0 ]]; grep -q 'building app_points.sources_h' "$temp/said"; grep -q 'waiting for the next storage upgrade update' "$temp/said" ;;
    unready|stale|other) [[ $code = 1 ]]; grep -q 'did not answer' "$temp/said" ;;
  esac
  echo "ok $trial"
done
