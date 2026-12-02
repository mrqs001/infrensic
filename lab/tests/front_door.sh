#!/usr/bin/env bash
# Exercise infr against the lab server serving the orchard hour from page_replay.sh.
# The numbered steps cover the CLI, API, MCP and dashboard skill.
#
# Run lab/tests/page_replay.sh first (or only its put-back step): it leaves the server serving the
# kept hour. Then front_door.sh:
#   - refuses to run unless the server holds the kept hour: orchard's project, and a K at or past
#     the K of the hour's held address (the address in lab/runs/page-hour/want.json);
#   - builds infr (target/host/debug/infr) and puts it first on PATH;
#   - runs the selected steps in numerical order and requires every selected step to pass;
#   - after each step, and before its words are printed, greps its output for each token used so
#     far (the API's, and each one a step made); at the end, every output again, and the server's
#     log from when it began. A token file that is gone or empty, a server's log that cannot be
#     read, and a scan that fails (grep's status 2) each fail the run: only a scan that ran and
#     found nothing is clean;
#   - ends `PASS front_door.sh in N s`, or FAIL.
# Each step's output is kept in lab/runs/front-door/NN-name/, its words in step.log.
#
# A step is run as `bash STEP` from the repository's root, with:
#   FD_ROOT      the repository;
#   FD_AT        the kept hour's held page address (?view=board&project=orchard&…&k=…);
#   FD_OUT       its own directory, kept and grepped for tokens: what it runs prints there;
#   FD_SECRETS   a directory readable by this user alone, not grepped, and removed at the end: a
#                token file a step makes goes there, and stays until the end;
#   FD_TOKENS    a file: a step that makes a token appends its file's path, one a line;
#   INFR_URL and INFR_TOKEN_FILE (absolute), the server and the owner's token, and PATH with
#   infr first. INFR_TOKEN is unset.
# A step succeeds with status 0. It may source
# lab/tests/front_door/lib.sh for fd_run, fd_has, fd_json and the rest.
#
# For a test of this script away from the lab: FD_KIT (the kept hour's directory), FD_SERVER_LOG,
# FD_RUNS (where the outputs are kept), and INFR_URL and INFR_TOKEN_FILE.
# usage: front_door.sh [NN…]   (only the steps of those numbers, each one of the steps)
set -euo pipefail
export LC_ALL=C
umask 077
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
here="$root/lab/tests"
state="$root/lab/runs/server"
kit="${FD_KIT:-$root/lab/runs/page-hour}"
runs="${FD_RUNS:-$root/lab/runs/front-door}"
server_log="${FD_SERVER_LOG:-$state/infr-server.log}"
target="${CARGO_TARGET_DIR:-$root/target/host}"
export INFR_URL="${INFR_URL:-http://127.0.0.1:7480}"
INFR_TOKEN_FILE="${INFR_TOKEN_FILE:-$state/data/api-token}"
unset INFR_TOKEN
began=$(date +%s)
die() { echo "FAIL front_door.sh: $*"; exit 1; }
work="$(mktemp -d)"; trap 'rm -rf "$work"' EXIT
mkdir -p "$work/secrets"

[ -r "$INFR_TOKEN_FILE" ] && [ -s "$INFR_TOKEN_FILE" ] || die "no token in $INFR_TOKEN_FILE: run lab/tests/page_replay.sh first"
INFR_TOKEN_FILE="$(realpath "$INFR_TOKEN_FILE")"; export INFR_TOKEN_FILE
[ -s "$kit/want.json" ] || die "no kept hour in $kit: run lab/tests/page_replay.sh keep after a page_real.sh run"
at="$(jq -r .address "$kit/want.json")"
want_k="$(sed -nE 's/.*[?&]k=([0-9]+).*/\1/p' <<<"$at")"
[ -n "$want_k" ] || die "the kept hour's address holds no k: $at"

# The token goes to curl in a file, never in its arguments, which ps shows to every user.
printf 'Authorization: Bearer %s\n' "$(tr -d '[:space:]' < "$INFR_TOKEN_FILE")" > "$work/auth"
api() { curl -sf --max-time 10 -H @"$work/auth" "$INFR_URL$1"; }
api /v1/projects/orchard > /dev/null || die "the server at $INFR_URL holds no project orchard: run lab/tests/page_replay.sh first, which leaves it serving the kept hour"
now_k="$(api "/v1/now?project=orchard" | jq -r .k)" || die "the server at $INFR_URL did not say its K"
[[ "$now_k" =~ ^[0-9]+$ ]] && [ "$now_k" -ge "$want_k" ] || die "the server's K is $now_k, before the kept hour's $want_k: it does not hold the kept hour. Run lab/tests/page_replay.sh first"
echo "the server holds the kept hour: orchard, K $now_k (the hour's $want_k)"

echo "building infr"
# The target directory is shared with other checkouts of this repository, and the last of them to
# build leaves its own infr at this path: taken away, cargo puts this checkout's back.
rm -f "$target/debug/infr"
CARGO_HOME="$root/target/cargo-home" CARGO_TARGET_DIR="$target" cargo build -q -p infr-cli || die "infr did not build"
export PATH="$target/debug:$PATH"

# The server's log, read from here on: it must be there, and readable, or the leak scan is blind.
[ -f "$server_log" ] && [ -r "$server_log" ] || die "the server's log $server_log is not there, or cannot be read: the leak scan needs it"
log_from=$(stat -c %s "$server_log") || die "the server's log $server_log cannot be read"
rm -rf "$runs"; mkdir -p "$runs"
tokens="$work/tokens"
echo "$INFR_TOKEN_FILE" > "$tokens"

want_steps=(00-projects 10-api 20-read 30-ask 40-write 50-mcp 60-tokens 70-skill)
for asked in "$@"; do
  printf '%s\n' "${want_steps[@]%%-*}" | grep -qx -- "$asked" || die "there is no step $asked: the steps are ${want_steps[*]}"
done
selected=()
for name in "${want_steps[@]}"; do
  if [ $# -gt 0 ] && ! printf '%s\n' "$@" | grep -qx -- "${name%%-*}"; then continue; fi
  selected+=("$name")
done
[ "${#selected[@]}" -gt 0 ] || die "no step is selected"
for step in "$here"/front_door/[0-9][0-9]-*.sh; do
  [ -e "$step" ] || continue
  printf '%s\n' "${want_steps[@]}" | grep -qx -- "$(basename "$step" .sh)" || die "$(basename "$step") is a step front_door.sh does not know: name it in want_steps"
done

# scan DIR: each token used so far, looked for in DIR. Says each one found, by its file's name and
# never its text. Status 0 when every scan ran and found nothing; 1 on a token found, or a token
# file gone or empty; 2 on a scan that failed.
scan() {
  local dir="$1" bad=0 file found got
  while IFS= read -r file; do
    if [ ! -f "$file" ]; then echo "FAIL the token file $file was gone before it could be looked for"; bad=1; continue; fi
    tr -d '[:space:]' < "$file" > "$work/pattern" || { echo "FAIL the token file $file cannot be read"; bad=1; continue; }
    if [ ! -s "$work/pattern" ]; then echo "FAIL the token file $file is empty: there is nothing to look for"; bad=1; continue; fi
    got=0; found="$(grep -rlF -f "$work/pattern" "$dir")" || got=$?
    case $got in
      0) echo "FAIL the token of $file is in: $(tr '\n' ' ' <<<"$found")"; bad=1 ;;
      1) ;;
      *) echo "FAIL the scan of $dir for the token of $file failed (grep's status $got)"; return 2 ;;
    esac
  done < <(sort -u "$tokens")
  return "$bad"
}

passed=0 failed=0 leaks=0
for name in "${selected[@]}"; do
  step="$here/front_door/$name.sh"
  mkdir -p "$runs/$name"
  if [ ! -f "$step" ]; then echo "FAIL $name: the step is missing"; failed=$((failed + 1)); continue; fi
  got=0
  (cd "$root" && FD_ROOT="$root" FD_AT="$at" FD_OUT="$runs/$name" FD_SECRETS="$work/secrets" FD_TOKENS="$tokens" bash "$step") > "$runs/$name/step.log" 2>&1 < /dev/null || got=$?
  case $got in
    0) echo "ok $name"; passed=$((passed + 1)) ;;
    77) echo "FAIL $name: required step skipped"; failed=$((failed + 1)) ;;
    *) echo "FAIL $name (status $got)"; failed=$((failed + 1)) ;;
  esac
  # Its words are printed only once no token is found in what it wrote.
  sgot=0; scan "$runs/$name" || sgot=$?
  if [ "$sgot" = 0 ]; then
    sed 's/^/  /' "$runs/$name/step.log"
  else
    leaks=1
    echo "  its words are not printed: the scan of its output did not come back clean"
  fi
done

# At the end: every output again, with every token the steps made, and the server's log.
sgot=0; scan "$runs" || sgot=$?
[ "$sgot" = 0 ] || leaks=1
tail -c "+$((log_from + 1))" "$server_log" > "$work/server.log" || { echo "FAIL the server's log $server_log cannot be read"; leaks=1; }
while IFS= read -r file; do
  { tr -d '[:space:]' < "$file" > "$work/pattern"; } 2> /dev/null && [ -s "$work/pattern" ] || continue
  got=0; grep -qF -f "$work/pattern" "$work/server.log" || got=$?
  case $got in
    0) echo "FAIL the server's log holds the token of $file"; leaks=1 ;;
    1) ;;
    *) echo "FAIL the scan of the server's log failed (grep's status $got)"; leaks=1 ;;
  esac
done < <(sort -u "$tokens")
[ "$leaks" = 0 ] && echo "ok no output and not the server's log holds a token ($(sort -u "$tokens" | wc -l) looked for, in $(wc -c < "$work/server.log") bytes of the log)"

echo "$passed passed, $failed failed, of ${#selected[@]} selected; the outputs are in $runs"
if [ "$failed" = 0 ] && [ "$leaks" = 0 ] && [ "$passed" = "${#selected[@]}" ]; then
  echo "PASS front_door.sh in $(( $(date +%s) - began )) s"
else
  echo "FAIL front_door.sh"; exit 1
fi
