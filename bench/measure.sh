#!/usr/bin/env bash
# The measured runs of the storage benchmark, at the sizes the platform is built for.
#
# Each configuration starts from an empty engine: load its history, let it settle, then run
# short levels of investigation bursts, back to back, while live data keeps arriving. The whole
# set takes about twenty minutes, half of it loading. The engine is held to the
# CPUs and memory of a small shared server. The driver runs on CPUs the engine never gets.
#
# usage: bench/measure.sh [config name ...]     With no name, every configuration runs, in order.
# Set INFR_BENCH_DRIVER_CPUS, INFR_BENCH_SMALL_ENGINE_CPUS and INFR_BENCH_ENGINE_CPUS
# to CPU lists for the driver, small-server configurations and headroom configuration.
# Results land in bench/results/. The log names the result directory of every step.
set -uo pipefail
cd "$(dirname "$0")/.."
B=target/host/release/infr-bench
[ -x "$B" ] || { echo "build first: cargo build --release -p infr-bench" >&2; exit 1; }
driver=(taskset -c "${INFR_BENCH_DRIVER_CPUS:-6,7,14,15}")
small_cpus=${INFR_BENCH_SMALL_ENGINE_CPUS:-0-1}
headroom_cpus=${INFR_BENCH_ENGINE_CPUS:-0-5,8-13}
log="bench/results/measure-$(date +%Y%m%d-%H%M%S).log"
mkdir -p bench/results
say() { echo "$*" | tee -a "$log"; }

# name profile engine-cpus engine-memory text-index history-seconds "levels"
# A level is <investigations>:<rounds>. In a round every investigation runs one burst of 60
# queries, and the next round starts when all have finished. Thirty rounds at one investigation
# give every query class the 50 samples a percentile needs. History is 6 hours for the larger
# fleets: disk use per day is four times what is measured, and loading is most of the time this
# script takes.
configs=(
  "solo-1g      solo  $small_cpus 1g  no  -     1:30 4:10"
  "solo-2g      solo  $small_cpus 2g  no  -     1:30 4:10"
  "team-2g      team  $small_cpus 2g  no  21600 1:30 4:10"
  "team-4g      team  $small_cpus 4g  no  21600 1:30 4:10"
  "team-4g-text team  $small_cpus 4g  yes 21600 1:30 4:10"
  "headroom     small $headroom_cpus 12g no  3600  4:10 16:5"
)

memory_now() { docker stats --no-stream --format '{{.MemUsage}}' infr-bench-clickhouse 2>/dev/null | cut -d/ -f1 | tr -d ' '; }

for config in "${configs[@]}"; do
  read -r name profile cpus memory text history levels <<<"$config"
  if [ $# -gt 0 ] && [[ ! " $* " == *" $name "* ]]; then continue; fi
  say "=== $name: profile $profile, engine CPUs $cpus, memory $memory, text index $text, $(date +%T)"
  "$B" down clickhouse --wipe >>"$log" 2>&1
  args=(--engine clickhouse --profile "$profile" --engine-cpus "$cpus" --engine-memory "$memory" --projected-gib 30)
  [ "$text" = yes ] && args+=(--text-index)
  [ "$history" != - ] && args+=(--history-s "$history")
  if ! "${driver[@]}" "$B" load "${args[@]}" >>"$log" 2>&1; then
    say "$name: LOAD FAILED: $(tail -1 "$log")"
    say "$name: container state: $(docker inspect --format '{{.State.Status}} oom={{.State.OOMKilled}}' infr-bench-clickhouse 2>&1)"
    continue
  fi
  say "$name: $(grep '^load-clickhouse' "$log" | tail -1)"
  sleep 15
  say "$name: memory 15 seconds after the load: $(memory_now)"
  for level in $levels; do
    IFS=: read -r concurrency rounds <<<"$level"
    run_args=(--engine clickhouse --concurrency "$concurrency" --rounds "$rounds")
    step="$(mktemp)"
    "${driver[@]}" "$B" run "${run_args[@]}" >"$step" 2>&1 || say "$name: the level at concurrency $concurrency is not valid, or the run failed"
    cat "$step" >>"$log"
    grep -E '^level-' "$step" | while read -r line; do say "$name: $line"; done
    rm -f "$step"
    say "$name: container state: $(docker inspect --format '{{.State.Status}} oom={{.State.OOMKilled}}' infr-bench-clickhouse 2>&1), memory $(memory_now)"
  done
done
"$B" down clickhouse --wipe >>"$log" 2>&1
say "=== done $(date +%T)"
