#!/usr/bin/env bash
# Score both predictors against the catalogue and print their result tables.
# usage: scores.sh      Run manifest.sh first: it picks the cases.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
. "$here/../../tests/lib.sh"
lab="$ROOT/dist/infr-lab"
out="$ROOT/lab/runs/catalogue"
[ -d "$out/cases" ] || fail "no cases under $out. Run manifest.sh first"

"$lab" floor frequency --runs "$out/cases" --out "$out/floor-frequency.jsonl" >/dev/null
"$lab" floor alert-count --runs "$out/cases" --out "$out/floor-alert-count.jsonl" --alerts-out "$out/floor-alert-count.alerts.jsonl" >/dev/null
for floor in frequency alert-count; do
  "$lab" score --runs "$out/cases" --predictions "$out/floor-$floor.jsonl" --out "$out/score-$floor.json" >/dev/null
done

rate='def rate: "\(.num) of \(.den) (\(.lo * 100 | round) to \(.hi * 100 | round)%)";'
for split in dev sealed; do
  echo "### The $split split"
  echo
  echo "| Floor | Complete | Top-1 | Top-3 | Exact set | Top-1 of those diagnosable at the decision time | False cause on controls | Abstained on the unobserved case |"
  echo "|---|---|---|---|---|---|---|---|"
  for floor in frequency alert-count; do
    jq -r --arg split "$split" --arg floor "$floor" "$rate"'
      .[] | select(.split == $split) |
      "| \($floor) | \(if .complete then "yes" else "no" end) | \(.top1 | rate) | \(.top3 | rate) | \(.exact_set | rate) | \(.top1_at_decision | rate) | \(.false_cause | rate) | \(.unobserved_abstain | rate) |"' "$out/score-$floor.json"
  done
  echo
  jq -r --arg split "$split" '.[] | select(.split == $split) |
    "Runs: \(.faults_valid) valid faults, \(.controls_valid) valid controls, \(.unobserved) unobserved, \(.silent) silent, \(.injection_failed) with a failed injection, \(.harness_failed) with a harness failure, \(.controls_symptomatic) symptomatic controls."' "$out/score-frequency.json"
  echo
done
