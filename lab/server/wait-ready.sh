#!/usr/bin/env bash
# Wait for a successful authenticated API read. An installer can use the same
# probe: give it the process, its log, the byte offset before launch, API and token file.
set -eu
export LC_ALL=C
pid=$1 log=$2 offset=$3 api=$4 token=$5
upgrading=no
listening=no
idle_until=$((SECONDS+10))
next_update=$idle_until
while kill -0 "$pid" 2>/dev/null; do
  if [ -f "$log" ]; then
    # Use a fixed end so a line appended during the read is picked up next time.
    end=$(wc -c < "$log")
    if ((end>offset)); then
      while IFS= read -r line; do
        offset=$((offset+${#line}+1))
        case "$line" in
          'infr-server: storage upgrade: '*) echo "$line" >&2; upgrading=yes; next_update=$((SECONDS+10)) ;;
          'infr-server: storage upgrade complete: '*) echo "$line" >&2; upgrading=no; idle_until=$((SECONDS+10)) ;;
          'infr-server: agents on '*) listening=yes ;;
        esac
      done < <(tail -c "+$((offset+1))" "$log" | head -c "$((end-offset))")
    fi
  fi
  # Another gateway on this port can answer even while our process is still upgrading storage.
  if [[ "$listening" = yes && -f "$token" ]] && curl -sf --connect-timeout 1 --max-time 10 -o /dev/null -H "Authorization: Bearer $(cat "$token")" "$api/v1/records?k=0"; then exit 0; fi
  if [[ "$upgrading" = yes && $SECONDS -ge $next_update ]]; then
    echo "infr-server is running, waiting for the next storage upgrade update" >&2
    next_update=$((SECONDS+10))
  fi
  if [[ "$upgrading" = no && $SECONDS -ge $idle_until ]]; then
    echo "infr-server did not answer in ten seconds" >&2
    exit 1
  fi
  sleep .1
done
echo "infr-server exited during startup; see $log" >&2
exit 1
