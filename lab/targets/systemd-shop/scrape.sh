#!/bin/sh
# Host metrics in Prometheus text format, one file per scrape, named by the scrape time in
# nanoseconds. It reads /proc and df, so it needs no package on any distribution.
dir=/var/lib/infr-lab/metrics
mkdir -p "$dir"
while :; do
  ts="$(date +%s%N)"
  {
    echo "# TYPE node_load1 gauge"
    echo "node_load1 $(cut -d' ' -f1 /proc/loadavg)"
    awk '/^MemAvailable:/ { print "# TYPE node_memory_available_bytes gauge"; print "node_memory_available_bytes " $2 * 1024 }
         /^MemTotal:/     { print "# TYPE node_memory_total_bytes gauge";     print "node_memory_total_bytes " $2 * 1024 }' /proc/meminfo
    awk '/^cpu /  { print "# TYPE node_cpu_busy_ticks_total counter";   print "node_cpu_busy_ticks_total " $2 + $3 + $4 + $7 + $8
                    print "# TYPE node_cpu_iowait_ticks_total counter"; print "node_cpu_iowait_ticks_total " $6 }
         /^ctxt / { print "# TYPE node_context_switches_total counter"; print "node_context_switches_total " $2 }
         /^procs_running / { print "# TYPE node_procs_running gauge";   print "node_procs_running " $2 }
         /^procs_blocked / { print "# TYPE node_procs_blocked gauge";   print "node_procs_blocked " $2 }' /proc/stat
    echo "# TYPE node_filesystem_avail_bytes gauge"
    df -P -B1 / /srv/back 2>/dev/null | awk 'NR > 1 { print "node_filesystem_avail_bytes{mountpoint=\"" $6 "\"} " $4 }'
    # Line 2 of the Tcp block holds the values, in the order of line 1.
    awk '/^Tcp: / { n++; if (n == 1) { for (i = 2; i <= NF; i++) name[i] = $i } else { for (i = 2; i <= NF; i++) v[name[i]] = $i } }
         END { print "# TYPE node_tcp_retrans_segs_total counter";  print "node_tcp_retrans_segs_total " v["RetransSegs"]
               print "# TYPE node_tcp_attempt_fails_total counter"; print "node_tcp_attempt_fails_total " v["AttemptFails"]
               print "# TYPE node_tcp_active_opens_total counter";  print "node_tcp_active_opens_total " v["ActiveOpens"]
               print "# TYPE node_tcp_curr_estab gauge";            print "node_tcp_curr_estab " v["CurrEstab"] }' /proc/net/snmp
  } > "$dir/$ts.prom.tmp" && mv "$dir/$ts.prom.tmp" "$dir/$ts.prom"
  # Keep two hours.
  ls "$dir" | grep '\.prom$' | head -n -1440 | while read -r old; do rm -f "$dir/$old"; done
  sleep 5
done
