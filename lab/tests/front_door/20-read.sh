#!/usr/bin/env bash
# Reading on the kept hour: discover, schema, dashboard get and history, generate --dry.
set -uo pipefail
. "$FD_ROOT/lab/tests/front_door/lib.sh"

# discover: one call says each part, what it sends, the dashboards and the generator.
fd_run discover 0 infr discover orchard --at "$FD_AT"
fd_has discover out '^orchard  Orchard  project version [0-9]+, K [0-9]+, from ' "the project, its version, K and window first"
fd_lacks discover out '^NOT WHOLE' "the reading is whole"
fd_has discover out '^backend  a workload: ' "backend is a workload"
fd_has discover out '^  counter +orchard_http_server_requests_total: [0-9]+ requests; route route: .*; status status_code: [0-9 ]+$' "backend's request counter, its route and status labels and their values"
fd_has discover out '^  histogram +orchard_http_server_request_duration_seconds in s: [0-9]+ observations, p95 ' "backend's duration histogram, in seconds"
fd_has discover out 'attr\.duration_ms [0-9]+% number' "lines with attr.duration_ms, a number"
fd_has discover out '^  traces +(at least )?[0-9]+(, the most asked)?, 1 span each;.* roots ' "traces of one span each"
fd_has discover out 'attr\.request_time [0-9]+% number' "frontend's lines with attr.request_time"
fd_has discover out '^people  .*: sends nothing in this window$' "people sends nothing"
fd_has discover out '^dashboards +overview \(landing, [0-9]+ panels\) +version [0-9]+ by ' "the dashboards line, the landing first named"
fd_has discover out '^generator +would write "' "what the generator would write"
fd_has discover out "^  +app-series name=orchard_http_server_requests_total fn=rate part=backend 'where=label\.route!~" "a fit, as infr ask takes it"

fd_run discover-json 0 infr discover orchard --at "$FD_AT" --json
fd_json discover-json '.complete == true and .said == []' "complete, with nothing said against it"
fd_json discover-json '[.parts[].id] | sort == ["backend", "frontend", "importer", "people"]' "orchard's four parts"
fd_json discover-json '.parts[] | select(.id == "backend") | .metrics.names[] | select(.name == "orchard_http_server_requests_total") | .http | .route_key == "route" and .status_key == "status_code" and (.routes | length) > 0 and (.statuses | length) > 0' "backend's counter in the JSON"
fd_json discover-json '.parts[] | select(.id == "backend") | .logs.fields[] | select(.field == "attr.duration_ms") | .numeric >= 0.9' "attr.duration_ms reads as a number"
fd_json discover-json '.parts[] | select(.id == "frontend") | .logs.duration_field.field == "attr.request_time"' "frontend's duration field"
fd_json discover-json '.parts[] | select(.id == "people") | .sends_nothing and .idle and .fits == []' "people: nothing, idle, no fit"
fd_json discover-json '.dashboards[] | select(.slug == "overview") | .landing and .author != null and .version > 0' "the landing, with its version and author"
fd_json discover-json '.generator.present and .generator.would_write.panels > 0' "the generator is there"
fd_json discover-json '[.parts[].fits[]] | length > 0 and all(.query.kind != null)' "fits, each with its query"

# schema: the documents accepted by the API, whole or by name.
fd_run schema 0 infr schema --json
fd_json schema '(.panels | length) == 12 and .dashboard["x-version"] == "infrensic.dashboard/1" and (.example.panels | length) == 12' "the twelve types, the dashboard's schema and the example"
fd_json schema '.queries["app-series"]["x-binding"].route == "/v1/app/series"' "each query kind with its route"
fd_run schema-text 0 infr schema
fd_has schema-text out '^12 panel types:$' "the types, counted"
fd_has schema-text out '^  app-series +GET /v1/app/series  ' "a query kind's line"
fd_run schema-one 0 infr schema log-stats
fd_has schema-one out '"route": "/v1/app/logs/stats"' "one kind's schema whole"
fd_run schema-none 2 infr schema pie
fd_has schema-none err '^infr: no panel type or query kind is named pie: the panel types are ' "an unknown name, said with the names there are"

# dashboard get: the text byte for byte, its version said; -o writes the same bytes.
fd_run get 0 infr dashboard get orchard overview
fd_has get err '^version [0-9]+ of overview in orchard$' "the version, on standard error"
fd_run get-file 0 infr dashboard get orchard overview -o "$FD_OUT/overview.json"
fd_has get-file out "^version [0-9]+ of overview in orchard, [0-9]+ bytes, written to $FD_OUT/overview.json\$" "where it went"
if cmp -s "$FD_OUT/get.out" "$FD_OUT/overview.json"; then fd_ok "get-file: the file holds the text printed, byte for byte"; else fd_fail "get-file: the file and the text printed differ"; fi
fd_run get-json 0 infr dashboard get orchard overview --json
if jq -j .text "$FD_OUT/get-json.out" | cmp -s - "$FD_OUT/get.out"; then fd_ok "get-json: its text is the text printed"; else fd_fail "get-json: its text differs from the text printed"; fi
fd_run get-none 4 infr dashboard get orchard no-such-dashboard
fd_has get-none err '^infr: refused \(404\): no dashboard no-such-dashboard in the project orchard$' "the server's words"

# dashboard history: newest first, each version with its author and time.
fd_run history 0 infr dashboard history orchard overview --json
fd_json history '[.versions[].version] as $v | ($v | length) > 0 and $v == ($v | sort | reverse) and all(.versions[]; .author != null and .at_ns > 0)' "newest first, each with its author and time"
current="$(jq -r .version "$FD_OUT/get-json.out")"
fd_json history ".versions[0].version == $current" "the newest is the version get read"
fd_run history-text 0 infr dashboard history orchard overview --limit 1
fd_has history-text out "^$current  20[0-9-]+ [0-9:]+ UTC  " "one line a version"

# generate --dry: what the generator would write at the hour, and nothing written.
fd_run dry 0 infr generate orchard --dry --at "$FD_AT"
fd_has dry out '^orchard at project version [0-9]+, K [0-9]+, from .*: complete$' "the evidence, whole"
fd_has dry out '^backend \(workload, running\) +counter +orchard_http_server_requests_total ' "the evidence as a table"
fd_has dry out '^the generator would write "' "what it would write"
fd_run dry-json 0 infr generate orchard --dry --at "$FD_AT" --json
fd_json dry-json '.evidence.complete and .document.schema == "infrensic.dashboard/1" and .why_not == null' "its evidence and document"
fd_run history-after 0 infr dashboard history orchard overview --json
fd_json history-after ".versions[0].version == $current" "nothing was written"
fd_end
