#!/usr/bin/env bash
# What connects to what on one host, as the resolver draws it from the agent's version 2
# records, against how the lab wired the services and what each server counted itself.
# Cases: a chain under load, a connection open before the agent, an agent restart with a
# connection held across it, and a socket the service manager accepts on.
# usage: v2_edges.sh [vm]     The guest defaults to `noble`.
set -euo pipefail
. "$(dirname "$0")/lib.sh"
vm="${1:-noble}"
ensure_vm "$vm"; push_build "$vm"
ip="$(lab_ip "$vm")"; lab=/usr/local/bin/infr-lab
out="$ROOT/lab/runs/connections/$vm"; rm -rf "$out"; mkdir -p "$out"
kernel="$(vm_ssh "$vm" uname -r)"
state=/var/lib/infr-observe
graph="$ROOT/dist/infr-graph"

observe_start() {  # keep|fresh
  vm_ssh "$vm" "systemctl stop infr-observe 2>/dev/null; systemctl reset-failed infr-observe 2>/dev/null; [ $1 = keep ] || rm -rf $state
    systemd-run -q --unit=infr-observe /usr/local/bin/infr-agent observe --connections --out $state --scan-interval-s 2 --checkpoint-interval-s 6 && sleep 3 && systemctl is-active -q infr-observe" \
    || fail "$vm: the agent did not start: $(vm_ssh "$vm" 'journalctl -u infr-observe -n 3 --no-pager -o cat' | tr '\n' ' ')"
}
observe_stop() { vm_ssh "$vm" 'systemctl stop infr-observe; sleep 0.5; true'; }
cleanup() { vm_ssh "$vm" 'for u in holder prober echo.socket; do systemctl stop $u 2>/dev/null; systemctl reset-failed $u 2>/dev/null; done; true'; }
# fetch <case>: the records, and the agent's last word on what it could see.
fetch() {
  mkdir -p "$out/$1"
  fetch_records "$vm" "$state" "$out/$1/records.jsonl"
  vm_fetch "$vm" "$state/stats-v2.jsonl" "$out/$1/stats.jsonl"
  "$graph" show "$out/$1/records.jsonl" > "$out/$1/graph.json"
  local caps; caps="$(jq -r '[.producers[0].capabilities[] | "\(.name)=\(.state)"] | join(" ")' "$out/$1/graph.json")"
  grep -qw 'connections=ok' <<<"$caps" || fail "$1: the agent did not have its connection programs: $caps"
  [ "$(jq -s '.[-1].kernel_dropped + .[-1].output_dropped + .[-1].forgotten_connections' "$out/$1/stats.jsonl")" = 0 ] || fail "$1: the agent lost events, so the case proves nothing"
}
# expect <case> <truth rows...>: every row is one edge, and nothing else joins the parties named.
expect() {
  local c="$1"; shift
  printf '%s\n' "$@" > "$out/$c/edges.tsv"
  "$graph" edges "$out/$c/records.jsonl" --truth "$out/$c/edges.tsv" > "$out/$c/edges.txt" || { cat "$out/$c/edges.txt"; fail "$c: the map does not match how the lab wired it"; }
}
count() { awk -F'\t' -v c="$2" -v s="$3" '$1 == c && $2 == s {print $3 + 0}' "$out/$1/edges.txt"; }
u() { echo "unit:-:$1.service"; }

# The mixed-host gate leaves a unit on the chain's first port. This gate needs the port.
vm_ssh "$vm" 'for u in web cache db@7021 db@7022; do systemctl stop $u 2>/dev/null; systemctl reset-failed $u 2>/dev/null; done; true'

# 1. A chain under load. Each connection is seen at both ends, and each server counted its own.
cleanup; start_chain "$vm"; observe_start fresh
vm_ssh "$vm" "systemd-run -q --wait --unit=driver $lab traffic drive --name driver --instance driver-1 --target http://$ip:7001 --rate 40 --duration 6 --out /root/drive.jsonl; sleep 3"
observe_stop; fetch chain
expect chain "$(u driver)	$(u front)	Accepted" "$(u front)	$(u mid)	Accepted" "$(u mid)	$(u back)	Accepted"
for pair in driver:front:7001 front:mid:7002 mid:back:7003; do
  IFS=: read -r client server port <<<"$pair"
  counted="$(vm_ssh "$vm" "$lab traffic get http://$ip:$port/truth" | jq '.conns | length')"
  [ "$counted" -ge 1 ] || fail "chain: $server counted no inbound connection, so there is nothing to compare"
  drawn="$(count chain "$(u "$client")" "$(u "$server")")"
  [ "$drawn" = "$counted" ] || fail "chain: $server counted $counted connections from $client and the map has $drawn"
done
echo "PASS chain: $(tail -1 "$out/chain/edges.txt")"

# 2. Open before the agent started. Both ends are found by its first scan, and nobody saw the accept.
cleanup; start_chain "$vm"
vm_ssh "$vm" "systemd-run -q --unit=holder bash -c 'exec 3<>/dev/tcp/$ip/7003; sleep 60'; sleep 1; systemctl is-active -q holder" || fail "open-before: the holder did not start"
observe_start fresh; vm_ssh "$vm" 'sleep 4'; observe_stop; fetch open-before
# Found by the first scan, at both ends: it was open when the agent started, and the agent's first look had it.
[ "$(jq -c 'select(.kind == "seen" and .scan == 1 and .object.type == "conn" and .object.key.first_scan == 1 and (.object.key.local.port == 7003 or .object.key.remote.port == 7003))' "$out/open-before/records.jsonl" | wc -l)" = 2 ] \
  || fail "open-before: the first scan did not find both ends of the held connection"
expect open-before "$(u holder)	$(u back)	HeldAtDiscovery"
[ "$(count open-before "$(u holder)" "$(u back)")" = 1 ] || fail "open-before: one connection was held open, and the map has $(count open-before "$(u holder)" "$(u back)")"
[ "$(awk -F'\t' -v c="$(u holder)" '$1 == c {print $7}' "$out/open-before/edges.txt")" = known ] || fail "open-before: the direction of the held connection is not known"
echo "PASS open-before: $(tail -1 "$out/open-before/edges.txt")"

# 3. The agent restarts while a connection it saw open is still held. It is one connection, not one per run.
cleanup; start_chain "$vm"; observe_start fresh
vm_ssh "$vm" "systemd-run -q --unit=holder bash -c 'exec 3<>/dev/tcp/$ip/7003; sleep 60'; sleep 3"
observe_stop; observe_start keep; vm_ssh "$vm" 'sleep 4'; observe_stop; fetch restart
[ "$(jq -c 'select(.kind == "producer")' "$out/restart/records.jsonl" | wc -l)" = 2 ] || fail "restart: the record file does not hold two runs"
expect restart "$(u holder)	$(u back)	Accepted"
[ "$(count restart "$(u holder)" "$(u back)")" = 1 ] || fail "restart: one connection was held across the restart, and the map has $(count restart "$(u holder)" "$(u back)")"
# And it is there for the second run alone: asked over the last two seconds, all inside it.
"$graph" edges "$out/restart/records.jsonl" --lookback-s 2 > "$out/restart/edges-late.txt"
[ "$(awk -F'\t' -v c="$(u holder)" -v s="$(u back)" '$1 == c && $2 == s {print $3 + 0}' "$out/restart/edges-late.txt")" = 1 ] || fail "restart: the second run does not have the held connection: $(tr '\n' ';' < "$out/restart/edges-late.txt")"
echo "PASS restart: $(tail -1 "$out/restart/edges.txt")"

# 4. A socket the service manager accepts on, handing each connection to an instance.
cleanup; start_chain "$vm"
vm_ssh "$vm" "
  printf '[Socket]\nListenStream=7030\nAccept=yes\n' > /etc/systemd/system/echo.socket
  printf '[Service]\nExecStart=-/bin/cat\nStandardInput=socket\n' > /etc/systemd/system/echo@.service
  systemctl daemon-reload; systemctl restart echo.socket"
[ "$(vm_ssh "$vm" "ss -Hltnp 'sport = :7030'" | grep -o 'pid=[0-9]*' | sort -u)" = "pid=1" ] || fail "socket-unit: port 7030 is not held by PID 1 alone"
observe_start fresh
vm_ssh "$vm" "(sleep 1; systemctl list-units 'echo@*' --no-legend --plain > /root/echo-instances.txt) & systemd-run -q --wait --unit=prober bash -c 'exec 3<>/dev/tcp/$ip/7030; sleep 2'; wait; sleep 3"
observe_stop; fetch socket-unit
# systemd started an instance of the template for the connection. That it did is systemd's own word.
vm_ssh "$vm" 'cat /root/echo-instances.txt' | grep -q 'echo@.*7030' || fail "socket-unit: systemd started no instance of echo@ for the connection"
# The accept is made by the service manager, which serves nothing. The map shows the socket
# as the manager's, with what the unit file says it is for.
# The accept was reported: without it the map could say the same from the listening socket alone.
[ "$(jq -c 'select(.kind == "conn" and .event == "accepted" and .local.port == 7030)' "$out/socket-unit/records.jsonl" | wc -l)" = 1 ] || fail "socket-unit: no accept on port 7030 is in the records"
expect socket-unit "$(u prober)	manager:[::]:7030:echo@	Listener"
! grep -q "	unit:-:init.scope	" "$out/socket-unit/edges.txt" || fail "socket-unit: a connection is drawn to the service manager as if it served it"
echo "PASS socket-unit: $(tail -1 "$out/socket-unit/edges.txt")"

# 5. What the agent did to get this. Two more chain runs.
# Untraced: the set of loaded kernel modules is the same before and after. The tracer is kept
# out of this one because it loads a module of its own, netlink_diag, to decode what it prints.
cleanup; start_chain "$vm"
vm_ssh "$vm" 'command -v strace >/dev/null || { export DEBIAN_FRONTEND=noninteractive; apt-get update -qq >/dev/null 2>&1; apt-get install -y -qq strace >/dev/null 2>&1; }' || fail "traced: strace could not be installed on $vm"
vm_ssh "$vm" "
  rmmod netlink_diag 2>/dev/null; rm -rf $state; lsmod | awk '{print \$1}' | sort > /root/lsmod.before
  (sleep 3; $lab traffic drive --name driver --instance driver-1 --target http://$ip:7001 --rate 20 --duration 3 --out /root/drive.jsonl) &
  /usr/local/bin/infr-agent observe --connections --out $state --scan-interval-s 2 --exit-after-s 10 2> /root/conn.err; echo \$? > /root/conn.rc
  wait; lsmod | awk '{print \$1}' | sort > /root/lsmod.after"
mkdir -p "$out/traced"; vm_fetch "$vm" /root/conn.err "$out/traced/agent.err"
[ "$(vm_ssh "$vm" cat /root/conn.rc)" = 0 ] || fail "modules: the agent exited non-zero: $(tail -2 "$out/traced/agent.err")"
grep -q 'events=[1-9]' "$out/traced/agent.err" || fail "modules: the agent saw no connection event, so the run is of nothing"
vm_ssh "$vm" 'diff /root/lsmod.before /root/lsmod.after' > "$out/traced/lsmod.diff" || fail "modules: the set of kernel modules changed: $(tr '\n' ' ' < "$out/traced/lsmod.diff")"
had_tracker="$(vm_ssh "$vm" 'test -d /sys/module/nf_conntrack_netlink && echo yes || echo no')"
# Traced: no namespace entered, no module call, and no netlink socket but the one to the
# connection tracker, which is opened only when its module was already there.
vm_ssh "$vm" "
  rm -rf $state
  (sleep 3; $lab traffic drive --name driver --instance driver-1 --target http://$ip:7001 --rate 20 --duration 3 --out /root/drive.jsonl) &
  strace -f -e trace=setns,unshare,init_module,finit_module,socket -o /root/conn.trace /usr/local/bin/infr-agent observe --connections --out $state --scan-interval-s 2 --exit-after-s 10 2> /root/conn.err; echo \$? > /root/conn.rc
  wait"
vm_fetch "$vm" /root/conn.trace "$out/traced/trace.log"
[ "$(vm_ssh "$vm" cat /root/conn.rc)" = 0 ] || fail "traced: the agent exited non-zero under the tracer"
bad="$(grep -E '^[0-9]+ +(setns|unshare|init_module|finit_module)\(' "$out/traced/trace.log" | head -2 || true)"
[ -z "$bad" ] || fail "traced: the agent entered a namespace or loaded a module: $bad"
netlink="$(grep -E 'socket\(AF_NETLINK' "$out/traced/trace.log" | grep -v ' = -1 ' | grep -oE 'NETLINK_[A-Z_]+' | sort | uniq -c | tr -s ' ' | tr '\n' ';' || true)"
if [ "$had_tracker" = yes ]; then
  [ "$netlink" = " 1 NETLINK_NETFILTER;" ] || fail "traced: expected one netfilter netlink socket and nothing else, got:$netlink"
else
  [ -z "$netlink" ] || fail "traced: the tracker's module is not loaded and the agent opened a netlink socket:$netlink"
fi
echo "PASS traced: netlink sockets:${netlink:- none}; modules unchanged in an untraced run; no namespace entered"

cleanup; stop_chain "$vm"
echo "PASS v2_edges $vm ($kernel)"
