#!/usr/bin/env bash
# Runs on the guest. Prints the truth sheet: pid, kind, namespace, name, and the process's
# start time in clock ticks, separated by tabs.
# From systemd, Docker, Podman and the kernel's own account of each process. Nothing here
# reads what the agent wrote.
# usage: truth.sh <unit>...
set -euo pipefail
# The start time is the 22nd field of stat, counted after the command name, which may hold spaces.
row() { printf '%s\t%s\t%s\t%s\t%s\n' "$1" "$2" "$3" "$4" "$(sed 's/.*) //' "/proc/$1/stat" | awk '{print $20}')"; }
for unit in "$@"; do
  pid="$(systemctl show -p MainPID --value "$unit")"
  if [ "${pid:-0}" -gt 0 ]; then row "$pid" unit - "$unit"; fi
done
for c in $(docker ps -q); do
  docker inspect -f '{{.State.Pid}}|{{.Name}}|{{index .Config.Labels "com.docker.compose.project"}}|{{index .Config.Labels "com.docker.compose.service"}}' "$c"
done | while IFS='|' read -r pid name project service; do
  if [ -n "$project" ] && [ -n "$service" ]; then row "$pid" compose "$project" "$service"; else row "$pid" container - "${name#/}"; fi
done
for c in $(podman ps -q); do
  # The container's own process, and Podman's monitor process beside it.
  podman inspect -f '{{.State.Pid}}|{{.State.ConmonPid}}|{{.Name}}' "$c"
done | while IFS='|' read -r pid monitor name; do
  row "$pid" container - "$name"
  row "$monitor" container - "$name"
done
