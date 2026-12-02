#!/usr/bin/env bash
# The systemd shop end to end: a fault run, the same fault with one host's observers down, a
# control, then both floors and the scorer over the three cases.
#
# Phases are 30 s of baseline, 45 s of fault and 20 s of recovery, so the three runs take about
# five minutes. Bringing the three VMs up the first time takes a few minutes more.
# usage: systemd_shop_smoke.sh
set -euo pipefail
. "$(dirname "$0")/lib.sh"
cd "$ROOT"
lab="$ROOT/dist/infr-lab"
scenarios="$ROOT/lab/scenarios/systemd-shop-smoke"
runs="$ROOT/lab/runs"
out="$runs/systemd-shop-smoke"
export INFR_LAB_BASELINE_S=30 INFR_LAB_FAULT_S=45 INFR_LAB_RECOVERY_S=20
check() { jq -e "$2" "$1" >/dev/null || { echo "  $(jq -c . "$1" | cut -c1-900)"; fail "$3"; }; }
telemetry() { zstdcat "$1/case/telemetry/$2.jsonl.zst"; }

"$ROOT/lab/targets/systemd-shop/up.sh" >/dev/null
"$lab" scenarios check --dir "$scenarios" --entities "$ROOT/lab/targets/systemd-shop/entities.txt" >/dev/null || fail "the shop's scenarios do not load"
"$lab" reconcile --runs-dir "$runs" >/dev/null || fail "an earlier run left the shop dirty. Rebuild it with lab/targets/systemd-shop/up.sh --recreate"
rm -rf "$out"; mkdir -p "$out/cases"

run_one() {  # scenario id; prints the run directory
  local line
  line="$("$lab" run --scenario "$scenarios/$1.toml" --runs-dir "$runs" 2>"$out/$1.err" | tail -1)"
  echo "$line" > "$out/$1.line"
  local case_id="${line##* case }"
  [ -n "$case_id" ] && [ -d "$runs/systemd-shop/$case_id" ] || { cat "$out/$1.err" >&2; fail "$1 did not produce a run: $line"; }
  ln -s "$runs/systemd-shop/$case_id" "$out/cases/$case_id"
  echo "$runs/systemd-shop/$case_id"
}

# 1. The middle service is killed, with every observer up.
run="$(run_one smoke-kill-mid)"
check "$run/key/label.json" '.status == "valid" and (.causes | length) == 1 and .causes[0].entity == "mid"' "the fault run is not valid with mid as its one cause"
check "$run/key/label.json" '.faults[0].verified_effect and .faults[0].verified_revert' "the fault's effect or its reversal was not verified"
check "$run/key/label.json" '.symptom.fault.failed > 0 and .symptom.onset_ns != null' "the driver saw no failure in the fault window"
[ "$(telemetry "$run" spans | wc -l)" -gt 500 ] || fail "the case has $(telemetry "$run" spans | wc -l) spans"
# About 13 rows per host per scrape, and a scrape every 5 seconds.
[ "$(telemetry "$run" metrics | wc -l)" -gt 300 ] || fail "the case has $(telemetry "$run" metrics | wc -l) metric rows"
jq -e 'select(.kind == "unit" and .entity == "mid")' "$run/case/telemetry/changes.jsonl" >/dev/null || fail "the watcher did not report the drop-in on mid"
jq -e 'select(.client == "front" and .server == "mid")' "$run/case/telemetry/edges.jsonl" >/dev/null || fail "the case has no edge from front to mid, named across hosts"
# The lab's own logins happen where and when the fault is injected. None may show.
# Counted, not tested with `grep -q`: a match that ends the pipe early would look like no match.
tells="$(telemetry "$run" logs | grep -c -e publickey -e pam_unix -e 'New session' -e 'sh -c' -e 'on client request' || true)"
[ "$tells" = 0 ] || fail "the case's logs show the lab's own hand in $tells lines"
# Nothing in the case may name the lab or the scenario.
named="$({ zstdcat "$run"/case/telemetry/*.zst; cat "$run"/case/telemetry/*.jsonl "$run/case/case.json"; } | grep -c -e infr-lab-expire -e smoke-kill -e INFR_LAB_INJECT || true)"
[ "$named" = 0 ] || fail "the case names the lab's own tooling in $named lines"
vm_ssh shop-mid systemctl is-active -q mid || fail "mid is not running after the run"
[ "$(vm_ssh shop-mid 'systemctl list-timers --all | grep -c infr-lab-expire; true')" = 0 ] || fail "an expiry timer is left on shop-mid"
echo "PASS systemd-shop smoke"

# 2. The same fault while nothing on mid's host reports. The runner takes the observers down.
run="$(run_one smoke-kill-mid-unobserved)"
check "$run/key/label.json" '.status == "valid" and .observed == false' "the degraded-observer run is not a valid unobserved case"
check "$run/key/label.json" '[.coverage | to_entries[] | select(.key | startswith("shop-mid:")) | .value] | length >= 5 and all(. == false)' "coverage for shop-mid is not all false"
check "$run/key/label.json" '[.coverage | to_entries[] | select(.key | startswith("shop-back:")) | .value] | all' "coverage for shop-back is not all true"
jq -e 'select(.entity == "node/shop-mid")' "$run/case/telemetry/gaps.jsonl" >/dev/null || fail "the case has no gap for node/shop-mid"
vm_ssh shop-mid systemctl is-active -q infr-agent infr-scrape infr-watch || fail "the observers on shop-mid were not started again"
echo "PASS systemd-shop degraded observer"

# 3. A control: nothing is injected and the shop stays well.
run="$(run_one smoke-control)"
check "$run/key/label.json" '.status == "valid" and .is_control and .symptom.fault.failed == 0' "the control is not a quiet, valid run"
echo "PASS systemd-shop control"

# 4. Floors and scorer over the three cases.
"$lab" floor frequency --runs "$out/cases" --out "$out/frequency.jsonl" >/dev/null
"$lab" floor alert-count --runs "$out/cases" --out "$out/alert-count.jsonl" --alerts-out "$out/alerts.jsonl" >/dev/null
for floor in frequency alert-count; do
  [ "$(wc -l < "$out/$floor.jsonl")" = 3 ] || fail "the $floor floor answered $(wc -l < "$out/$floor.jsonl") of 3 cases"
  "$lab" score --runs "$out/cases" --predictions "$out/$floor.jsonl" --out "$out/$floor.score.json" >/dev/null || fail "the scorer refused the $floor floor"
  echo "  $floor: $(jq -c . "$out/$floor.score.json" | cut -c1-400)"
done
echo "PASS systemd-shop floors and scorer"
