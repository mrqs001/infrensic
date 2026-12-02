#!/usr/bin/env bash
# Asking and verifying on the kept hour: ask, in the dashboard's own words, and dashboard
# verify, at exactly the held address's frame, with every figure and edge of the kept hour's want
# named alike and held to its bound: one missing, or out of its bound, fails the step.
set -uo pipefail
. "$FD_ROOT/lab/tests/front_door/lib.sh"
kit="${FD_KIT:-$FD_ROOT/lab/runs/page-hour}"
kinds='app-series|log-stats|app-logs|traces|trace|label-values|log-values|sources|map|workload-metrics|host-metrics'
# The held address's frame, which every answer at it is asked at.
at_from="$(sed -nE 's/.*[?&]from=([0-9]+).*/\1/p' <<<"$FD_AT")"
at_to="$(sed -nE 's/.*[?&]to=([0-9]+).*/\1/p' <<<"$FD_AT")"
at_k="$(sed -nE 's/.*[?&]k=([0-9]+).*/\1/p' <<<"$FD_AT")"
frame=".window.from == $at_from and .window.to == $at_to and .window.k == $at_k"

# ask: the hour's requests, as a panel asks them, at the held address.
fd_run requests 0 infr ask app-series name=orchard_http_server_requests_total fn=increase --project orchard --at "$FD_AT"
fd_has requests out '^app-series name=orchard_http_server_requests_total fn=increase of orchard at version [0-9]+: from .* UTC, V .* UTC, K [0-9]+, a step of 15 s$' "the question first, at the address's frame"
fd_has requests out '^1 series, each at V, and its least and greatest over the range, and what its steps add to:$' "one series, and what its steps add to"
fd_has requests out '^  \(one series\)  at V ([0-9.]+|no value: .*)  least [0-9.]+  greatest [0-9.]+  in all [0-9.]+ over [0-9]+ steps$' "its value at V, and the hour's requests in all"
fd_lacks requests out '^NOT WHOLE' "the answer is whole"
fd_run requests-json 0 infr ask app-series name=orchard_http_server_requests_total fn=increase --project orchard --at "$FD_AT" --json
fd_json requests-json '.complete and (.request | startswith("/v1/app/series?name=orchard_http_server_requests_total&fn=increase&from=")) and (.answer.series | length) == 1' "the request sent, and the server's answer whole"
fd_json requests-json '.read.series[0].in_all > 0 and (.read.series[0].at_v.value != null or (.read.series[0].at_v.why | type) == "string")' "the hour's requests, and at V a value or why it has none"
fd_json requests-json "$frame" "asked at the address's from, to and K exactly"
fd_run requests-v 0 infr ask app-series name=orchard_http_server_requests_total fn=increase --project orchard --at "$FD_AT" -v
fd_has requests-v err '^GET /v1/app/series\?name=orchard_http_server_requests_total&fn=increase&' "-v: the request on standard error"
fd_lacks requests-v err '[Aa]uthorization|Bearer' "-v: no header"

# Every fit discover prints runs as written.
fd_run discover 0 infr discover orchard --at "$FD_AT"
# A fit is a kind and then its fields, NAME=VALUE: a dashboard named as a kind is (trace, logs), listed
# lower down as "trace (1 panel) …", is not one.
grep -E "^ {4,}($kinds) [a-z_]+=" "$FD_OUT/discover.out" | sed 's/^ *//' > "$FD_OUT/fits.txt"
fits=$(wc -l < "$FD_OUT/fits.txt")
n=0 bad=0
while IFS= read -r line; do
  n=$((n + 1))
  # discover quotes each word for a shell: split as a shell splits words, and run nothing of it
  # (the line holds what the app sent: label values, routes).
  mapfile -d '' -t words < <(python3 -c 'import shlex, sys; sys.stdout.write("".join(w + "\0" for w in shlex.split(sys.argv[1])))' "$line") || words=()
  if [ "${#words[@]}" = 0 ]; then bad=$((bad + 1)); fd_fail "fit $n, $line: not words a shell would read"; continue; fi
  set -- "${words[@]}"
  got=0
  infr ask "$@" --project orchard --at "$FD_AT" > "$FD_OUT/fit-$n.out" 2> "$FD_OUT/fit-$n.err" < /dev/null || got=$?
  # A list cut at its own limit, or lines past the page read, is said and is not the whole answer
  # (status 1): it is what a panel of the fit draws, so that alone is taken here.
  if [ "$got" = 1 ] && head -1 "$FD_OUT/fit-$n.out" | grep -q '^NOT WHOLE' && ! sed -n '2,/^$/p' "$FD_OUT/fit-$n.out" | grep -v '^$' | grep -vqE "(at the query's limit: more were found, and are not in this answer|: the next page is not read)$"; then got=0; fi
  if [ "$got" != 0 ]; then
    bad=$((bad + 1))
    fd_fail "fit $n, $line: status $got: $(head -c 300 "$FD_OUT/fit-$n.err")$(grep -A3 '^NOT WHOLE' "$FD_OUT/fit-$n.out" | head -c 300)"
  fi
done < "$FD_OUT/fits.txt"
if [ "$fits" -ge 8 ] && [ "$bad" = 0 ]; then fd_ok "every fit discover prints runs as written: $fits of them, each whole or cut only at its own limit"; else fd_fail "fits: $bad of $fits did not run, or fewer than 8 were printed"; fi

# A panel's query, as its queries entry holds it, from a file: the landing's people.
infr dashboard get orchard overview -o "$FD_OUT/overview.json" > /dev/null 2>&1
jq '.panels[] | select(.id == "people") | .queries[0]' "$FD_OUT/overview.json" > "$FD_OUT/people.query.json"
people="$(jq -r '.figures["people/figure"].near' "$kit/want.json")"
fd_run query-file 0 infr ask --query "$FD_OUT/people.query.json" --project orchard --at "$FD_AT"
fd_has query-file out '^1 group over the range:$' "one group, over the range"
fd_has query-file out "^  \\(all lines\\) +$people\$" "the hour's $people clients, as the want counts them"

# Refusals, each in words with its status.
fd_run ask-fn 1 infr ask app-series name=orchard_http_server_requests_total fn=rates --project orchard --at "$FD_AT"
fd_has ask-fn err '^infr: not taken \(422\): the query is not one a dashboard can hold: ' "a query a dashboard cannot hold"
fd_has ask-fn err '^  /fn  ' "said at its pointer in the query"
fd_run ask-part 1 infr ask app-series name=orchard_http_server_requests_total part=nowhere --project orchard --at "$FD_AT"
fd_has ask-part err '^  /part  no part nowhere in project orchard: its parts are ' "a part the project lacks"
fd_run ask-kind 2 infr ask pie --project orchard
fd_has ask-kind err '^infr: no query kind is named pie: the kinds are app-logs, app-series, ' "a kind that is not one"
fd_run ask-field 2 infr ask traces speed=fast --project orchard
fd_has ask-field err '^infr: traces has no field speed: its fields are ' "a field the kind lacks"

# dashboard verify: the landing, asked as the page asks it at the held address.
fd_run verify 0 infr dashboard verify orchard overview --at "$FD_AT"
fd_has verify out '^overview of orchard, version [0-9]+, at project version [0-9]+: from .* UTC, V .* UTC, K [0-9]+$' "the frame first"
fd_has verify out '^variable route is any: ' "route is any, as the landing's address leaves it"
for id in $(jq -r '.panels[]' "$kit/want.json"); do
  fd_has verify out "^$id +[a-z-]+ +answered  " "$id answered"
done
panels=$(grep -cE '^[a-z0-9-]+ +(living-drawing|stat|ring|health|timeseries|bars|geo|table|logs|trace|heatmap|html) +[a-z]+  ' "$FD_OUT/verify.out")
if [ "$panels" = 12 ]; then fd_ok "verify: twelve lines, one a panel"; else fd_fail "verify: $panels panel lines, not 12"; fi
fd_has verify out '^12 panels: 12 answered$' "the count"

fd_run verify-json 0 infr dashboard verify orchard overview --at "$FD_AT" --json
fd_json verify-json '.ok and ([.panels[].state] | all(. == "answered")) and .problems == []' "every panel answered, and nothing the check found"
want_ids="$(jq -c '.panels' "$kit/want.json")"
fd_json verify-json "[.panels[].id] == $want_ids" "the landing's panels, in the want's order"
fd_json verify-json "$frame" "verified at the address's from, to and K exactly"

# Held to the kept hour's want: each figure and edge it names that verify names alike.
jq -r --slurpfile want "$kit/want.json" '
  def abs: if . < 0 then -. else . end;
  ([.panels[].figures] | add) as $got
  | ($want[0].figures + ($want[0].edges | with_entries({ key: (.key + "/rate"), value: .value.value }))) | to_entries[]
  | .key as $name | .value as $b
  | if ($got | has($name) | not) then "not named \($name)"
    elif $got[$name].value == null then "FAIL \($name): no value: \($got[$name].why)"
    else $got[$name].value as $g
      | (1e-9 * ([($g | abs), (($b.near // 0) | abs), 1] | max)) as $slack
      | (if $b.between then ($g >= $b.between[0] - $slack and $g <= $b.between[1] + $slack)
         elif $b.ratio then (($g - $b.near) | abs) <= $b.ratio * ($b.near | abs) + $slack
         elif $b.within then (($g - $b.near) | abs) <= $b.within + $slack
         elif $b.above then $g > $b.above
         else false end) as $ok
      | "\(if $ok then "ok" else "FAIL" end) \($name): \($g), held to \($b | tojson)"
    end' "$FD_OUT/verify-json.out" > "$FD_OUT/compared.txt" 2> "$FD_OUT/compared.err"
sed 's/^/  /' "$FD_OUT/compared.txt"
# Every one the want names is held: none missing, none out of its bound, and the count whole.
expected="$(jq '(.figures | length) + (.edges | length)' "$kit/want.json")"
compared=$(grep -c '^ok ' "$FD_OUT/compared.txt")
failed=$(grep -c '^FAIL ' "$FD_OUT/compared.txt")
unnamed="$(grep '^not named ' "$FD_OUT/compared.txt" | sed 's/^not named //' | tr '\n' ' ')"
if [ -s "$FD_OUT/compared.err" ] || ! [ "$expected" -gt 0 ] 2> /dev/null || [ "$compared" != "$expected" ] || [ "$failed" != 0 ] || [ -n "$unnamed" ]; then
  fd_fail "verify against the kept hour's want: $compared of ${expected:-?} held, $failed out of their bounds${unnamed:+, not named alike: $unnamed}$( [ -s "$FD_OUT/compared.err" ] && echo ": $(head -c 300 "$FD_OUT/compared.err")")"
else
  fd_ok "verify against the kept hour's want: each of its $expected figures and edges named alike and held to its bound"
fi

# A variable given, and one the landing lacks.
# One route alone may leave a panel with nothing at V (no 5xx of it): 0 or 1, and said either way.
got=0
infr dashboard verify orchard overview --at "$FD_AT" --var route=/api/orders > "$FD_OUT/verify-var.out" 2> "$FD_OUT/verify-var.err" < /dev/null || got=$?
case $got in 0 | 1) fd_ok "verify-var: status $got" ;; *) fd_fail "verify-var: status $got: $(head -c 300 "$FD_OUT/verify-var.err")" ;; esac
fd_has verify-var out '^variable route is /api/orders: as --var gives it$' "a variable given"
fd_has verify-var out '^12 panels: ' "every panel said"
fd_run verify-novar 2 infr dashboard verify orchard overview --at "$FD_AT" --var zone=a
fd_has verify-novar err '^infr: the dashboard overview has no variable zone: its variables are route$' "a variable the dashboard lacks"
# The held address names the landing: asked of another dashboard with it, infr refuses before it asks.
fd_run verify-other 2 infr dashboard verify orchard no-such-dashboard --at "$FD_AT"
fd_has verify-other err '^infr: the address is of the dashboard overview, not no-such-dashboard' "an address of another dashboard, refused in words"
# With the hour's own times and no address, the server says the dashboard is not there.
fd_times="$(sed -E 's/.*[?&]from=([0-9]+)&to=([0-9]+).*/--from \1 --to \2/' <<<"$FD_AT")"
fd_run verify-none 4 infr dashboard verify orchard no-such-dashboard $fd_times
fd_has verify-none err '^infr: refused \(404\): ' "a dashboard not there, in the server's words"
fd_end
