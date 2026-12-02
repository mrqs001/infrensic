#!/usr/bin/env bash
# Repeat the page_real.sh checks against a stored orchard hour.
# The replay needs no guest traffic or wait for the observation window.
#
# `page_replay.sh keep`, once, straight after a full page_real.sh run: stops the lab server and
# its databases, and keeps the following files under the private lab/runs/page-hour/ directory:
#   - databases.tar: ClickHouse's and PostgreSQL's data directories, as they were at the run's end;
#   - server/: the server's own data directory (its keys and API token) and the databases' password;
#   - the run's want.json (the hour's address, its truth's bounds), its truth files, readout.json,
#     board-check.txt and timing.json, for comparison.
# Then the databases and the server start again on the kept data.
#
# `page_replay.sh`: builds the page as it is now, puts the kept databases and server data back,
# starts the server on the page just built, and on the hour's held address runs the same checks as
# page_real.sh: board-check.mjs against the kept want (its build the one just made), the timings
# (timing.mjs --held, on the hour), and the shots, editing shots included. The following shot is
# left out: a following page shows the last hour of now, which holds nothing. About 5 minutes.
# Every record written since `keep` is lost: the lab server holds the kept hour afterwards.
#
# The dashboard replay includes the following steps.
#   - each lab/tests/replay/NAME.dashboard.json is put as orchard's dashboard NAME, with
#     If-None-Match: *, and pictured as board-NAME on the held address at the version made. Its
#     clicks come from NAME.clicks when that file exists: one selector a line, clicked in order,
#     and a line `opens SELECTOR` for what the last click opens (views.mjs's OPENS); blank lines
#     and lines beginning with # are left out;
#   - the generator: GET /v1/projects/orchard/generated on the held hour is saved as
#     generated.json, its evidence written as a table to generated.txt, and its document, when
#     there is one, put as orchard's dashboard `generated` and pictured as board-generated. Then
#     orchard-made, orchard's project document under that name, is made, POST
#     /v1/projects/orchard-made/generate is run on the held hour, and its landing is pictured as
#     board-orchard-made.
# An unavailable API route is recorded in the output. Other unexpected responses
# and missing screenshots fail the replay.
#
#   - each lab/tests/replay/NAME.view file describes a screenshot with
#     lines `address ADDRESS` (with $held, $address, $backend, $k3s1, $from, $to, $v
#     and $k put in), `settle WAIT_FOR` (`settled` when not given), `size WIDTHxHEIGHT`, and its
#     clicks as `click SELECTOR` lines in order and an `opens SELECTOR` line (NAME.clicks is a
#     dashboard's, above: logs.clicks is the logs board's), and `lands ADDRESS`, what an old address
#     must be rewritten to (overview-link.view). They are pictured together, as
#     views.mjs's shots;
#   - a second project, lab-stack, is put from lab/tests/replay/lab-stack.project.json with
#     If-None-Match: *, before the shots: the lab's own monitoring, workloads of the held map
#     outside orchard's parts, its cluster's producers orchard's;
#   - each lab/tests/replay/NAME.ask is a list of API questions, one a line, with the same names
#     put in, asked after the generator; each answer is written to NAME.txt as one line of counts
#     (each list in it, by its path, and its length), or its refusal's words, or "route unavailable".
# usage: page_replay.sh [keep]
set -euo pipefail
export LC_ALL=C
umask 077
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
state="$root/lab/runs/server"
kit="$root/lab/runs/page-hour"
run="$root/lab/runs/page"
serve="$root/lab/server/serve.sh"
die() { echo "FAIL $*"; exit 1; }
# A throwaway container reads and writes the data directories: PostgreSQL's belongs to its own user.
pg_image="postgres@$(awk '$1 == "postgres:17.9-alpine" {print $2}' "$root/lab/server/images.lock")"
as_root() { docker run --rm -v "$state:/s" -v "$kit:/k" "$pg_image" sh -c "$1"; }

api_base="http://127.0.0.1:7480"
status=0
# One question of the API: "STATUS CONTENT-TYPE" on stdout ("000 none" when nothing answered), its body in $3.
ask() {
  local method="$1" path="$2" body="$3"; shift 3
  local said
  said="$(curl -s -o "$body" -w '%{http_code} %{content_type}' -X "$method" -H "Authorization: Bearer $(cat "$state/data/api-token")" "$@" "$api_base$path")" || true
  if [ -n "${said%% *}" ] && [ "${said%% *}" != 000 ]; then echo "$said"; else echo "000 none"; fi
}
# A 404, a 405 or an HTML fallback indicates an unavailable API route.
unavailable() {
  case "$1" in
    404 | 405) return 0 ;;
    2??) [[ "${2:-}" != application/json* ]] ;;
    *) return 1 ;;
  esac
}
# Report the HTTP status or the page fallback.
route_status() { case "$1" in 2??) echo "the page answered it, not the API" ;; *) echo "$1" ;; esac; }
# What an answer's body says: its `error`, when it is JSON with one.
words() { jq -r '.error // empty' "$1" 2>/dev/null | head -c 300 || true; }
# A shot of its own, so that one not pictured stops no other: NAME, ADDRESS, then CLICKS and OPENS as views.mjs takes them.
shoot() {
  local spec="$1::$2::2s+settled"   # a hook's address names no versions: the board writes them in, then reads again
  if [ -n "${3:-}" ]; then spec+="::::$3"; [ -z "${4:-}" ] || spec+="::$4"; fi
  if (cd "$root/ui" && node scripts/views.mjs "$out/link" "$out/shots" "$spec") > "$out/shot-$1.txt" 2>&1; then
    echo "  $1: pictured"
  else
    echo "  FAIL $1: not pictured: $(tail -1 "$out/shot-$1.txt")"; status=1
  fi
}
# A NAME.clicks file's clicks, joined by "&&", and its OPENS.
clicks_of() { awk '!/^[[:space:]]*(#|$)/ && !/^opens / { printf "%s%s", sep, $0; sep = "&&" }' "$1"; }
opens_of() { sed -n 's/^opens //p' "$1" | tail -1; }
# The held address on another of orchard's dashboards, at a version.
board_at() { sed -E "s/([?&]dash=)[^&]+/\\1$1/; s/([?&]dv=)[0-9]+/\\1$2/" <<<"$address"; }

# Each lab/tests/replay/NAME.dashboard.json, put as orchard's dashboard NAME and pictured as board-NAME.
replay_dashboards() {
  local replay="$root/lab/tests/replay" doc name said dv clicks opens
  local docs=("$replay"/*.dashboard.json)
  [ -e "${docs[0]}" ] || { echo "  no dashboard in lab/tests/replay"; return 0; }
  for doc in "${docs[@]}"; do
    name="$(basename "$doc" .dashboard.json)"
    said="$(ask PUT "/v1/projects/orchard/dashboards/$name" "$out/replay-$name.json" -H 'If-None-Match: *' -H 'Content-Type: application/json' --data-binary @"$doc")"
    # shellcheck disable=SC2086
    if unavailable $said; then echo "  $name: route unavailable ($(route_status "${said%% *}"))"; continue; fi
    if [ "${said%% *}" != 201 ]; then echo "  FAIL $name: not put: ${said%% *} $(words "$out/replay-$name.json")"; status=1; continue; fi
    dv="$(jq -r .version "$out/replay-$name.json")"
    clicks=""; opens=""
    if [ -f "$replay/$name.clicks" ]; then clicks="$(clicks_of "$replay/$name.clicks")"; opens="$(opens_of "$replay/$name.clicks")"; fi
    echo "  $name: put as version $dv"
    shoot "board-$name" "$(board_at "$name" "$dv")" "$clicks" "$opens"
  done
}

# Evidence, as GET …/generated answers it, as a table: each part, each thing it sends, and what is
# idle (fewer than 10, or a GPU at 0, as evidence.rs's idle() says).
evidence_table() {
  jq -r '.evidence as $e
    | "\($e.project) at project version \($e.project_version), K \($e.k), from \($e.from_ns) to \($e.to_ns): \(if $e.complete then "complete" else "incomplete" end)",
      ($e.said[] | "said: \(.)"),
      ""' "$1" || return 1
  jq -r '
    def idle(n): if n < 10 then "idle" else "" end;
    .evidence as $e
    | (["PART", "WHAT", "NAME", "SEEN", "IDLE"] | @tsv),
      ($e.parts[] | . as $p | "\($p.id) (\($p.is)\(if $p.state then ", " + $p.state else "" end))" as $part
        | ([$p.counters[] | [$part, "counter", .name, "\(.increase) requests; route \(.route_key), \(.routes | length) routes, health \(.health_routes | join(" ") | if . == "" then "none" else . end); status \(.status_key)", idle(.increase)]]
          + [$p.histograms[] | [$part, "histogram", .name, "\(.count) observations in \(.unit); p95 \(.p95 // "not known"); route \(.route_key // "none"); status \(.status_key // "none")", idle(.count)]]
          + [$p.logs // empty | [$part, "lines", "-", "\(.lines); route \(.route_field // "none"); duration \(if .duration_field then "\(.duration_field.field) in \(.duration_field.unit)" else "none" end); event \(.event_name // "none")", idle(.lines)]]
          + [$p.spans // empty | [$part, "traces", "-", "\(.traces)", idle(.traces)]]
          + [$p.clients // empty | [$part, "clients", .field, "\(.distinct) distinct; places \(.geo_field // "none")", (if .distinct == 0 then "idle" else "" end)]]
          + [$p.gpu[] | [$part, "gpu", .name, "max \(.max); device \(.device_key // "none")", (if .max <= 0 then "idle" else "" end)]]
          | if length == 0 then [[$part, "nothing", "-", "-", "idle"]] else . end)[]
        | @tsv)
  ' "$1" | column -t -s $'\t' || return 1
  jq -r '"", (.evidence.edges[] | "edge \(.from_part) to \(.to_part): \(.connections) connections")' "$1"
}

# The generator on the held hour: orchard's evidence and its document, then orchard-made's landing.
generator() {
  local window said dv landing
  window="$(sed -E 's/&v=[0-9]+//' <<<"$held")"
  said="$(ask GET "/v1/projects/orchard/generated?$window" "$out/generated.json")"
  # shellcheck disable=SC2086
  if unavailable $said; then
    echo "  GET /v1/projects/orchard/generated: route unavailable ($(route_status "${said%% *}"))"
  elif [ "${said%% *}" != 200 ]; then
    echo "  FAIL GET /v1/projects/orchard/generated: ${said%% *} $(words "$out/generated.json")"; status=1
  elif ! evidence_table "$out/generated.json" > "$out/generated.txt"; then
    echo "  FAIL its evidence is not in the shape generate/evidence.rs gives"; status=1
  else
    sed 's/^/  /' "$out/generated.txt"
    if jq -e '.document != null' "$out/generated.json" >/dev/null; then
      jq '.document' "$out/generated.json" > "$out/generated.dashboard.json"
      said="$(ask PUT /v1/projects/orchard/dashboards/generated "$out/generated-put.json" -H 'If-None-Match: *' -H 'Content-Type: application/json' --data-binary @"$out/generated.dashboard.json")"
      if [ "${said%% *}" = 201 ]; then
        dv="$(jq -r .version "$out/generated-put.json")"
        echo "  its document is put as generated, version $dv"
        shoot board-generated "$(board_at generated "$dv")"
      else
        echo "  FAIL its document is not put: ${said%% *} $(words "$out/generated-put.json")"; status=1
      fi
    else
      echo "  it makes no document"
    fi
  fi

  said="$(ask GET /v1/projects/orchard "$out/orchard.project.json")"
  if [ "${said%% *}" != 200 ]; then echo "  FAIL orchard's project is not read: ${said%% *} $(words "$out/orchard.project.json")"; status=1; return 0; fi
  jq '.name = "orchard-made"' "$out/orchard.project.json" > "$out/orchard-made.project.json"
  landing="$(jq -r .landing "$out/orchard-made.project.json")"
  said="$(ask PUT /v1/projects/orchard-made "$out/orchard-made.json" -H 'If-None-Match: *' -H 'Content-Type: application/json' --data-binary @"$out/orchard-made.project.json")"
  case "${said%% *}" in
    201) echo "  orchard-made is made" ;;
    412) echo "  orchard-made was there already" ;;
    *) echo "  FAIL orchard-made is not made: ${said%% *} $(words "$out/orchard-made.json")"; status=1; return 0 ;;
  esac
  said="$(ask POST "/v1/projects/orchard-made/generate?$window" "$out/orchard-made-generate.json")"
  # shellcheck disable=SC2086
  if unavailable $said; then echo "  POST /v1/projects/orchard-made/generate: route unavailable ($(route_status "${said%% *}"))"; return 0; fi
  if [[ "${said%% *}" != 2?? ]]; then echo "  FAIL POST /v1/projects/orchard-made/generate: ${said%% *} $(words "$out/orchard-made-generate.json")"; status=1; return 0; fi
  echo "  POST /v1/projects/orchard-made/generate: $(jq -c . "$out/orchard-made-generate.json" | head -c 300)"
  dv="$(jq -r '.version // empty' "$out/orchard-made-generate.json")"
  shoot board-orchard-made "?view=board&project=orchard-made&dash=$landing${dv:+&dv=$dv}&pv=1&$held"
}

replay="$root/lab/tests/replay"
# An address or a question with the replay's names put in: $held, $address, $backend, $k3s1, and
# the held $from, $to, $v and $k. Nothing else of it is read by the shell.
filled() {
  local text="$1" part
  text="${text//\$held/"$held"}"; text="${text//\$address/"$address"}"
  text="${text//\$backend/"${backend:-}"}"; text="${text//\$k3s1/"${k3s1:-}"}"
  for part in from to v k; do text="${text//\$$part/"$(sed -E "s/^(.*&)?$part=([0-9]+).*/\\2/" <<<"$held")"}"; done
  echo "$text"
}
# A NAME.view file's line of a key (`address`, `settle`, `size`): its last, without the key.
view_line() { sed -n "s/^$2 //p" "$1" | tail -1; }
# Each lab/tests/replay/NAME.view, a shot for views.mjs in the array `shots`: its `address` (with
# the names `filled` puts in), its `settle` (views.mjs's WAIT_FOR, `settled` when not given), its
# `size` (WIDTHxHEIGHT, 1440x900 when not given), its `click` lines, clicked in order, and its
# `opens` (views.mjs's CLICKS and OPENS), and its `lands`, the address an old one must land on (views.mjs's
# LANDS, with the same names put in). Other lines are left out. A file with no address is a FAIL.
view_shots() {
  local file name where settle size clicks opens lands spec
  shots=()
  for file in "$replay"/*.view; do
    [ -e "$file" ] || continue
    name="$(basename "$file" .view)"
    where="$(view_line "$file" address)"
    if [ -z "$where" ]; then echo "  FAIL $name.view names no address"; status=1; continue; fi
    settle="$(view_line "$file" settle)"; size="$(view_line "$file" size)"
    clicks="$(awk '/^click / { printf "%s%s", sep, substr($0, 7); sep = "&&" }' "$file")"; opens="$(view_line "$file" opens)"; lands="$(view_line "$file" lands)"
    spec="$name::$(filled "$where")::${settle:-settled}"
    if [ -n "$lands" ]; then spec+="::$size::$clicks::$opens::$(filled "$lands")"
    else
      if [ -n "$size$clicks" ]; then spec+="::$size"; fi
      if [ -n "$clicks" ]; then spec+="::$clicks"; [ -z "$opens" ] || spec+="::$opens"; fi
    fi
    shots+=("$spec")
  done
}
# What an answer holds, as one line: each list among its fields and theirs, by its path, and how
# many it holds ("graph.workloads=40 graph.edges=52 outside=3").
counts_of() { jq -r '[paths(type == "array") as $p | select(($p | length) <= 2 and all($p[]; type == "string")) | "\($p | join("."))=\(getpath($p) | length)"] | if length == 0 then "no lists" else join(" ") end' "$1"; }
# Each lab/tests/replay/NAME.ask: one API question a line (a path and its query, with the names
# `filled` puts in), each asked with GET and written to NAME.txt as one line: the question as the
# file has it, the status, and its counts, its refusal's words, or "route unavailable". A question
# nothing answered is a FAIL; a refusal is an answer, and is written, not failed.
replay_asks() {
  local file name line said code why
  local asks=("$replay"/*.ask)
  [ -e "${asks[0]}" ] || { echo "  no questions in lab/tests/replay"; return 0; }
  for file in "${asks[@]}"; do
    name="$(basename "$file" .ask)"
    : > "$out/$name.txt"
    while IFS= read -r line || [ -n "$line" ]; do
      [[ "$line" =~ ^[[:space:]]*(#|$) ]] && continue
      said="$(ask GET "$(filled "$line")" "$out/ask-answer.json")"; code="${said%% *}"; why="$(words "$out/ask-answer.json")"
      # Preserve explicit API refusals when a missing route and a missing resource share a status.
      # shellcheck disable=SC2086
      if [ "$code" = 000 ]; then echo "$line  FAIL nothing answered" >> "$out/$name.txt"; status=1
      elif unavailable $said && [[ "$code" == 2?? || -z "$why" || "$why" == "not built yet"* ]]; then echo "$line  $code  route unavailable ($(route_status "$code"))" >> "$out/$name.txt"
      elif [[ "$code" == 2?? ]]; then echo "$line  $code  $(counts_of "$out/ask-answer.json" 2>/dev/null || echo "FAIL not JSON")" >> "$out/$name.txt"
      else echo "$line  $code  refused: $why" >> "$out/$name.txt"; fi
    done < "$file"
    echo "  $name.txt:"; sed 's/^/    /' "$out/$name.txt"
    if grep -q "FAIL" "$out/$name.txt"; then status=1; fi
  done
}
# The second project, lab-stack (lab/tests/replay/lab-stack.project.json), put with If-None-Match: *.
# Its parts are workloads of the held map outside orchard's parts: the lab's own monitoring. Its
# cluster's producers (@K3S1@, @K3S2@) are orchard's, as the kept hour has them.
second_project() {
  local said hosts
  said="$(ask GET "/v1/projects/orchard?version=1" "$out/orchard-1.project.json")"
  if [ "${said%% *}" != 200 ]; then echo "  FAIL orchard's first version is not read: ${said%% *} $(words "$out/orchard-1.project.json")"; status=1; return 0; fi
  hosts="$(jq -c '[.clusters[] | select(.name == "lab") | .producers[]]' "$out/orchard-1.project.json")"
  jq --argjson h "$hosts" 'walk(if . == "@K3S1@" then $h[0] elif . == "@K3S2@" then $h[1] else . end)' "$replay/lab-stack.project.json" > "$out/lab-stack.project.json"
  said="$(ask PUT /v1/projects/lab-stack "$out/lab-stack.json" -H 'If-None-Match: *' -H 'Content-Type: application/json' --data-binary @"$out/lab-stack.project.json")"
  case "${said%% *}" in
    201) echo "  lab-stack is made, at version $(jq -r .version "$out/lab-stack.json"), its parts $(jq -r '[.parts[].workload.name] | join(", ")' "$out/lab-stack.project.json")" ;;
    412) echo "  lab-stack was there already" ;;
    *) echo "  FAIL lab-stack is not made: ${said%% *} $(words "$out/lab-stack.json")"; status=1 ;;
  esac
}

# The kept hour put back: the databases' data directories and the server's data as kept, then
# the databases and the server started on them. Every record written since is lost.
# lab/tests/volume.sh puts the hour back with it, sourcing this file with PAGE_REPLAY_HOOKS=1.
put_back() {
  "$serve" stop
  docker stop -t 60 infr-server-clickhouse infr-server-postgres >/dev/null 2>&1 || true
  as_root 'rm -rf /s/clickhouse /s/postgres && tar -C /s -xpf /k/databases.tar'
  rm -rf "$state/data"; cp -a "$kit/server/data" "$kit/server/password" "$state/"
  docker start infr-server-clickhouse infr-server-postgres >/dev/null
  "$root/lab/server/up.sh" >/dev/null
  "$serve" start
}

# Sourced with PAGE_REPLAY_HOOKS=1, to try the hooks alone: nothing below is run.
if [ "${PAGE_REPLAY_HOOKS:-}" = 1 ]; then return 0 2>/dev/null || exit 0; fi

if [ "${1:-}" = keep ]; then
  [ -s "$run/want.json" ] && [ -d "$run/truth" ] || die "no page_real.sh run to keep in $run"
  rm -rf "$kit"; mkdir -p "$kit/server"
  "$serve" stop
  # Stopped, not killed: each database writes everything down before it stops.
  docker stop -t 60 infr-server-clickhouse infr-server-postgres >/dev/null
  as_root "tar -C /s -cpf /k/databases.tar clickhouse postgres && chown $(id -u):$(id -g) /k/databases.tar && chmod 600 /k/databases.tar"
  cp -a "$state/data" "$state/password" "$kit/server/"
  cp -a "$run/want.json" "$run/truth" "$run/readout.json" "$run/board-check.txt" "$run/timing.json" "$kit/"
  docker start infr-server-clickhouse infr-server-postgres >/dev/null
  "$root/lab/server/up.sh" >/dev/null
  "$serve" start
  echo "kept in $kit: $(du -sh "$kit" | cut -f1), the hour $(jq -r .address "$kit/want.json")"
  exit 0
fi
[ -z "${1:-}" ] || die "usage: page_replay.sh [keep]"
[ -s "$kit/databases.tar" ] || die "no kept hour in $kit: run page_replay.sh keep after a full page_real.sh"
began=$(date +%s)
out="$root/lab/runs/page-replay"; rm -rf "$out"; mkdir -p "$out"
check() { if eval "$2"; then echo "  ok   $1"; else echo "  FAIL $1"; status=1; fi; }

echo "== the page's build"
built="$(node "$root/ui/scripts/build-name.mjs")"
(cd "$root/ui" && pnpm build > "$out/build.log" 2>&1) || die "pnpm build failed: $(tail -5 "$out/build.log")"
[ "$(node "$root/ui/scripts/build-name.mjs")" = "$built" ] || die "the tree changed while the page was built: run it again"
grep -q "data-build=\"$built\"" "$root/ui/dist/index.html" || die "ui/dist/index.html does not say data-build=\"$built\""
echo "  the page is built as $built"

echo "== the kept hour, put back"
put_back
put_back=$(date +%s)
echo "  put back and serving in $((put_back - began)) s, with the build"

address="$(jq -r .address "$kit/want.json")"
held="$(sed -E 's/.*[?&](from=[0-9]+&to=[0-9]+&v=[0-9]+&k=[0-9]+).*/\1/' <<<"$address")"
jq --arg build "$built" '.build = $build' "$kit/want.json" > "$out/want.json"
"$serve" ui-link > "$out/link"
export PLAYWRIGHT_BROWSERS_PATH="$root/target/ms-playwright"
k3s1="$(jq -r '.clusters[0].producers[0]' <(curl -sf -H "Authorization: Bearer $(cat "$state/data/api-token")" "http://127.0.0.1:7480/v1/projects/orchard?version=1"))"

# The speeds first: the server keeps a project's placement at a K and window, and the board's
# check, asked first, would leave the cold board nothing to wait for.
echo "== the speeds, on the hour"
(cd "$root/ui" && node scripts/timing.mjs "$out/link" "$out/timing.json" "host:$k3s1,K8s,orchard,backend" --project orchard --want "$out/want.json" --held "$held" > "$out/timing.out" 2> "$out/timing.err") && timed=0 || timed=$?
[ "$timed" = 0 ] && jq -c '{"board cold": (.["board cold"] | del(.requests)), "board warm": (.["board warm"] | del(.requests))}' "$out/timing.json" || tail -3 "$out/timing.err"

echo "== the board's check, against the kept truth"
(cd "$root/ui" && node scripts/board-check.mjs "$out/link" "$address" "$out/want.json" "$out/readout.json") > "$out/board-check.txt" 2>&1 && checked=0 || checked=$?
sed 's/^/  /' "$out/board-check.txt"

# The landing as the repository has it now, when it differs from the one the hour was recorded
# with: put as the next version over the kept one, held to the same truth, and pictured.
echo "== the landing as the repository has it now"
api="http://127.0.0.1:7480/v1/projects/orchard/dashboards/overview"
kept_dv="$(sed -E 's/.*[?&]dv=([0-9]+).*/\1/' <<<"$address")"
now_dv="$(curl -sf -X PUT -H "Authorization: Bearer $(cat "$state/data/api-token")" -H "If-Match: \"$kept_dv\"" -H 'Content-Type: application/json' --data-binary @"$root/schema/examples/orchard.dashboard.json" "$api" | jq -r .version)" || now_dv=""
rechecked=0
if [ -z "$now_dv" ]; then
  echo "  the server did not take it"; rechecked=1
elif [ "$now_dv" = "$kept_dv" ]; then
  echo "  it is the landing the hour was recorded with, version $kept_dv"
else
  address="$(sed -E "s/([?&]dv=)[0-9]+/\\1$now_dv/" <<<"$address")"
  jq --arg address "$address" '.address = $address' "$out/want.json" > "$out/want-now.json"
  echo "  put as version $now_dv"
  (cd "$root/ui" && node scripts/board-check.mjs "$out/link" "$address" "$out/want-now.json" "$out/readout-now.json") > "$out/board-check-now.txt" 2>&1 || rechecked=$?
  sed 's/^/  /' "$out/board-check-now.txt"
fi

echo "== the lab-stack project"
second_project

echo "== the shots, on the hour, one for each lab/tests/replay/NAME.view"
backend="$(jq -rn --arg s "host:$k3s1,K8s,orchard,backend" '$s|@uri')"
view_shots
echo "  ${#shots[@]} shots: $(printf '%s\n' "${shots[@]}" | sed 's/::.*//' | paste -sd ' ')"
if [ "${#shots[@]}" = 0 ]; then
  echo "  FAIL no shot in lab/tests/replay"; pictured=1
else
  (cd "$root/ui" && node scripts/views.mjs "$out/link" "$out/shots" "${shots[@]}") > "$out/shots.txt" 2>&1 && pictured=0 || pictured=$?
fi
tail -1 "$out/shots.txt" 2>/dev/null | sed 's/^/  /'

echo "== orchard dashboards, on the hour"
replay_dashboards
echo "== the generator, on the hour"
generator
echo "== scoped API questions, on the hour"
replay_asks

echo "== checks"
mark() { jq -r --arg p "$1" --arg m "$2" '.[$p][$m] // "none"' "$out/timing.json" 2>/dev/null || echo none; }
check "the page served is the build made, $built, and every line of the board's check is ok" '[ "$checked" = 0 ] && ! grep -qv "^ok " "$out/board-check.txt"'
check "the landing as the repository has it now holds to the same truth" '[ "$rechecked" = 0 ] && { [ ! -f "$out/board-check-now.txt" ] || ! grep -qv "^ok " "$out/board-check-now.txt"; }'
check "every shot is pictured" '[ "$pictured" = 0 ]'
for pass in cold warm; do
  check "board $pass: the drawing's figures within 1 s ($(mark "board $pass" "first figures") ms)" '[ "$timed" = 0 ] && [ "$(mark "board $pass" "first figures")" -le 1000 ]'
  check "board $pass: twelve panels within 3 s ($(mark "board $pass" "every panel") ms)" '[ "$timed" = 0 ] && [ "$(mark "board $pass" "every panel")" -le 3000 ]'
done
echo "  the whole replay took $(( $(date +%s) - began )) s"
if [ "$status" = 0 ]; then echo "PASS page_replay.sh"; else echo "FAIL page_replay.sh"; fi
exit "$status"
