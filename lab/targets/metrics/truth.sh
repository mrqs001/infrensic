#!/usr/bin/env bash
# The guest's own reading of what the metrics gate loads, one `name value` a line, read from
# the same kernel counters the agent reads but by this script alone.
# usage: truth.sh HOLD_RUNTIME OOM_RUNTIME     docker or podman: what ran m-hold, and m-oom.
set -u
rt_hold="$1" rt_oom="$2"
echo "at_ns $(date +%s%N)"
v2=no; [ "$(stat -fc %T /sys/fs/cgroup)" = cgroup2fs ] && v2=yes
echo "cgroup_v2 $v2"
# A unit's CPU, in nanoseconds: its own cgroup's where a controller keeps it, else its process's.
unit_cpu() {
  local unit="$1" pid cg
  pid=$(systemctl show -p MainPID --value "$unit")
  if [ "$v2" = yes ]; then
    cg=/sys/fs/cgroup/system.slice/$unit
    echo "$(awk '/^usage_usec/ {print $2 * 1000}' $cg/cpu.stat) $(awk '/^throttled_usec/ {print $2 * 1000}' $cg/cpu.stat) cgroup"
  elif [ -f "/sys/fs/cgroup/cpu,cpuacct/system.slice/$unit/cpuacct.usage" ]; then
    cg=/sys/fs/cgroup/cpu,cpuacct/system.slice/$unit
    echo "$(cat $cg/cpuacct.usage) $(awk '/^throttled_time/ {print $2}' $cg/cpu.stat) cgroup"
  else
    # No CPU accounting for this unit: its one process's.
    echo "$(awk -v hz="$(getconf CLK_TCK)" '{print ($14 + $15) * 1000000000 / hz}' /proc/$pid/stat) 0 process"
  fi
}
read -r cpu thr src < <(unit_cpu m-half.service); echo "half_cpu_ns $cpu"; echo "half_cpu_from $src"
read -r cpu thr src < <(unit_cpu m-quota.service); echo "quota_cpu_ns $cpu"; echo "quota_throttled_ns $thr"
# A container's own cgroup, from its process.
container_dir() {
  local pid; pid=$($2 inspect -f '{{.State.Pid}}' "$1")
  if [ "$v2" = yes ]; then echo "/sys/fs/cgroup$(sed -n 's|^0::||p' /proc/$pid/cgroup)"; else echo "/sys/fs/cgroup/memory$(sed -n 's|^[0-9]*:memory:||p' /proc/$pid/cgroup)"; fi
}
d=$(container_dir m-hold "$rt_hold")
if [ "$v2" = yes ]; then
  echo "hold_working_set $(( $(cat $d/memory.current) - $(awk '/^inactive_file / {print $2}' $d/memory.stat) ))"
  echo "hold_limit $(cat $d/memory.max)"
else
  echo "hold_working_set $(( $(cat $d/memory.usage_in_bytes) - $(awk '/^total_inactive_file / {print $2}' $d/memory.stat) ))"
  echo "hold_limit $(cat $d/memory.limit_in_bytes)"
fi
d=$(container_dir m-oom "$rt_oom")
if [ "$v2" = yes ]; then echo "oom_kills $(awk '/^oom_kill / {print $2}' $d/memory.events)"; else echo "oom_kills $(awk '/^oom_kill / {print $2}' $d/memory.oom_control)"; fi
disk=$(lsblk -no pkname "$(findmnt -no SOURCE --target /var/tmp)" | head -1)
echo "disk $disk"
echo "disk_written $(awk -v d="$disk" '$3 == d {print $10 * 512}' /proc/diskstats)"
echo "lo_sent $(awk -F'[: ]+' '$2 == "lo" {print $11}' /proc/net/dev)"
