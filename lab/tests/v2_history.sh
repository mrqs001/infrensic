#!/usr/bin/env bash
# The map of an earlier time, through the server, after a unit is renamed, a service is
# restarted, a port changes hands, and the agent's link to the server is cut for three
# checkpoint intervals. The agent checkpoints every 30 s, so the gate takes about four minutes.
# Truth is taken on the guest with its own tools at stable moments between the changes.
# usage: v2_history.sh [vm]     The guest defaults to `noble`.
set -euo pipefail
. "$(dirname "$0")/lib.sh"
vm="${1:-noble}"
export INFR_SERVER=1
out="$ROOT/lab/runs/server/history"; rm -rf "$out"; mkdir -p "$out"
state=/var/lib/infr-observe
graph="$ROOT/dist/infr-graph"
ensure_vm "$vm"; push_build "$vm"
"$ROOT/lab/server/up.sh" >/dev/null
# An agent a failed run left behind would send into this run's store.
vm_ssh "$vm" "systemctl stop infr-observe 2>/dev/null; systemctl reset-failed infr-observe 2>/dev/null; true"
server_case; server_enrol "$vm"
# The guest's producer: the answers are read for it by its ID, not by their order.
producer="$(vm_ssh "$vm" "cat $IDENTITY/producer-id" | tr -d '[:space:]')"
[ -n "$producer" ] || fail "history: the guest's agent has no producer ID"

serve_unit() { echo "systemd-run -q --unit=$1 /usr/local/bin/infr-lab traffic serve --name $1 --instance $1-1 --listen 127.0.0.1:${2:-7101}"; }
stop_unit() { echo "systemctl stop $1 2>/dev/null; systemctl reset-failed $1 2>/dev/null; true"; }
vm_ssh "$vm" "
  $(for u in infr-observe hist-a hist-renamed hist-b hist-c hist-client; do stop_unit $u; done)
  iptables -D OUTPUT -p tcp -d 10.0.2.2 --dport 7443 -j REJECT 2>/dev/null || true
  rm -rf $state
  $(serve_unit hist-a)
  sleep 1
  systemd-run -q --unit=hist-client /usr/local/bin/infr-lab traffic drive --name client --instance client-1 --target http://127.0.0.1:7101/ --rate 2 --duration 900 --out /root/hist-client.jsonl
  systemd-run -q --unit=infr-observe /usr/local/bin/infr-agent observe --out $state --scan-interval-s 2 --checkpoint-interval-s 30 $(agent_server_args)
  sleep 2; systemctl is-active -q infr-observe hist-a hist-client" || fail "history: the guest did not come up"

# mark NAME UNIT...: the time on the guest, each unit's main PID then, as a truth sheet, and the
# unit of the process that holds the client's port 7101, from the kernel's socket table.
mark() {
  local name="$1"; shift
  vm_ssh "$vm" "date +%s%N; for u in $*; do echo \"\$(systemctl show -p MainPID --value \$u)	unit	-	\$u.service\"; done" > "$out/$name.raw"
  head -1 "$out/$name.raw" > "$out/$name.at"; tail -n +2 "$out/$name.raw" > "$out/$name.tsv"
  ! grep -q '^0	' "$out/$name.tsv" || fail "history: a unit is not running at $name: $(cat "$out/$name.tsv")"
  vm_ssh "$vm" "pid=\$(ss -Hltnp 'sport = :7101' | grep -o 'pid=[0-9]*' | head -1 | cut -d= -f2); sed -n 's|^0::.*/||p' /proc/\$pid/cgroup" > "$out/$name.owner"
}
k_now() { api "/v1/graph?at=newest" | jq '.k'; }
spool_left() { vm_ssh "$vm" "ls $state/spool 2>/dev/null | grep -cE '\\.(seg|open)\$' || true"; }
drain() { for _ in $(seq 120); do [ "$(spool_left)" -le 1 ] && return 0; sleep 1; done; fail "history: the spool did not drain"; }

# Each mark is taken in the middle of a quiet stretch: ten seconds after one change and ten
# before the next, so the scans on both sides of it agree on what was there.
sleep 15; mark t1 hist-a hist-client; sleep 10
vm_ssh "$vm" "$(stop_unit hist-a); $(serve_unit hist-renamed)"
sleep 10; mark t2 hist-renamed hist-client; sleep 10
vm_ssh "$vm" "systemctl restart hist-renamed 2>/dev/null || { $(stop_unit hist-renamed); $(serve_unit hist-renamed); }"
sleep 10; mark t3 hist-renamed hist-client; sleep 10
[ "$(cut -f1 "$out/t2.tsv" | head -1)" != "$(cut -f1 "$out/t3.tsv" | head -1)" ] || fail "history: the restart kept its PID, so it tested nothing"
vm_ssh "$vm" "$(stop_unit hist-renamed); $(serve_unit hist-b)"
sleep 10; mark t4 hist-b hist-client; sleep 10

# The link is cut for three checkpoint intervals. hist-c starts while it is.
drain; k_before="$(k_now)"
vm_ssh "$vm" "iptables -I OUTPUT -p tcp -d 10.0.2.2 --dport 7443 -j REJECT"
sleep 15; vm_ssh "$vm" "$(serve_unit hist-c 7102)"
sleep 15; mark t5 hist-b hist-c hist-client
sleep 60
k_during="$(k_now)"
[ "$k_during" = "$k_before" ] || fail "history: records reached the server through the cut ($k_before, then $k_during)"
[ "$(spool_left)" -ge 3 ] || fail "history: the agent did not go on writing during the cut"
# The answer at the moment of the cut, as known then: asked again after the drain, it must be the same.
t5="$(cat "$out/t5.at")"
by_k() { api "/v1/graph?at=$t5&k=$1" | jq -S 'del(.read_ms, .took_ms)'; }
by_k "$k_during" > "$out/t5.during.json"
vm_ssh "$vm" "iptables -D OUTPUT -p tcp -d 10.0.2.2 --dport 7443 -j REJECT"
drain; sleep 3; k_after="$(k_now)"
[ "$k_after" -gt "$k_during" ] || fail "history: nothing arrived after the link came back"
vm_ssh "$vm" "systemctl stop infr-observe"; drain
echo "k_before=$k_before k_during=$k_during k_after=$k_after" > "$out/k"

# At each stable moment: every unit at its PID, and the client's servers, all of them, are the one
# the guest's socket table names as the port's owner then.
check_at() {
  local name="$1" owner="$2" former="${3:-}" at; at="$(cat "$out/$name.at")"
  [ "$(cat "$out/$name.owner")" = "$owner.service" ] || fail "history: at $name the guest says $(cat "$out/$name.owner") holds port 7101, not $owner"
  "$graph" check "$SERVER_API" --at "$at" --truth "$out/$name.tsv" > "$out/$name.check" || { cat "$out/$name.check"; fail "history: at $name the workloads are not the truth"; }
  "$graph" show "$SERVER_API" --at "$at" --lookback-s 5 > "$out/$name.json"
  local servers='[.edges[] | select(.client | type == "object" and .Workload.name? == "hist-client.service") | .server] | unique'
  jq -e --arg n "$owner.service" --arg a "host:$producer" "$servers"' == [{Workload: {authority: $a, kind: "Unit", namespace: "-", name: $n}}]' "$out/$name.json" >/dev/null || fail "history: at $name the client's servers are $(jq -c "$servers" "$out/$name.json"), not $owner alone"
  if [ -n "$former" ]; then
    jq -e --arg n "$former.service" '[.workloads[] | select(.key.name == $n)] | length == 0' "$out/$name.json" >/dev/null || fail "history: at $name $former is still there"
  fi
}
check_at t1 hist-a
check_at t2 hist-renamed hist-a
check_at t3 hist-renamed
check_at t4 hist-b hist-renamed

# During the cut: missing by the K of the cut, there by the K after it, and the answer by the K
# of the cut, asked after the drain, the one it was during the cut.
covered() { jq -c --arg p "$producer" '[.graph.producers[] | select(.producer == $p) | .coverage]' "$1"; }
by_k "$k_after" > "$out/t5.after.json"
jq -e --arg p "$producer" '[.graph.producers[] | select(.producer == $p) | .coverage | objects | select(has("No") or has("Uncertain"))] | length == 1' "$out/t5.during.json" >/dev/null || fail "history: by the K of the cut, the guest's coverage at the cut is $(covered "$out/t5.during.json"), not missing"
[ "$(covered "$out/t5.after.json")" = '["Yes"]' ] || fail "history: by the K after the cut, the guest's coverage at the cut is $(covered "$out/t5.after.json")"
"$graph" check "$SERVER_API" --at "$t5" --k "$k_after" --truth "$out/t5.tsv" > "$out/t5.check" || { cat "$out/t5.check"; fail "history: what started during the cut is not there after it"; }
by_k "$k_during" > "$out/t5.during-again.json"
cmp -s "$out/t5.during.json" "$out/t5.during-again.json" || { diff "$out/t5.during.json" "$out/t5.during-again.json" | head -20; fail "history: the K of the cut gave another answer after the drain"; }
echo "PASS history $vm: rename, restart, port handed on, and a cut of 90 s (K $k_before, $k_during, $k_after), each answered as the guest recorded it"
