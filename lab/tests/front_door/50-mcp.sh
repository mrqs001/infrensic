#!/usr/bin/env bash
# infr mcp, the MCP server, on the kept hour: two sessions driven through standard input and
# output as MCP clients drive them, with a dashboards token the step makes. A session is one way
# to its end, so each way has a session of its own.
# The current revision's (each request names its version in _meta): server/discover, and a late
# initialize refused; tools/list (the eleven tools), discover orchard, ask the hour's requests,
# get_dashboard the landing, check_dashboard a broken copy (each problem at its pointer, and what
# to do next), put_dashboard a copy new as door-mcp-TIME given as text (stored byte for byte),
# change it as a document on its version, be refused on a stale base with the current version,
# verify_dashboard it at the held moment (the landing's address itself is refused for the copy,
# in words), and restore_dashboard it by the call the change answered, which gives version 1's
# text back byte for byte, trailing bytes and all.
# The handshake's: initialize, tools/list and get_dashboard without _meta, and a request that
# names its version refused.
# Each session's whole standard output is kept, to its end: each request has exactly one
# response, with its own id, and nothing else is written. Each version is by the token's name.
# What it made is removed and revoked at the end, whatever happens.
# usage: 50-mcp.sh [--show]   (--show prints each request and its answer, cut to 400 bytes)
# For a test of this step away from the lab: FD_SERVE (a command taking serve.sh's api-token
# arguments).
set -uo pipefail
. "$FD_ROOT/lab/tests/front_door/lib.sh"
serve="${FD_SERVE:-$FD_ROOT/lab/server/serve.sh}"
show=0; [ "${1:-}" = --show ] && show=1
stamp="$(date +%s)"
writer=door-mcp
slug="door-mcp-$stamp"
dash="/v1/projects/orchard/dashboards/$slug"
out="$FD_OUT"

# A token goes to curl in a file, never in its arguments, which ps shows to every user.
printf 'Authorization: Bearer %s\n' "$(tr -d '[:space:]' < "$INFR_TOKEN_FILE")" > "$FD_SECRETS/mcp-owner.auth"
owner() { curl -s --max-time 20 -H @"$FD_SECRETS/mcp-owner.auth" "$@"; }

mcp_pid=
cleanup() {
  if [ -n "$mcp_pid" ]; then exec {to_mcp}>&- 2> /dev/null; kill "$mcp_pid" 2> /dev/null; wait "$mcp_pid" 2> /dev/null; fi
  rm -f "$FD_SECRETS"/mcp-*.in
  local head
  head="$(owner -o /dev/null -D - "$INFR_URL$dash" | sed -nE 's/^etag: *"([0-9]+)".*/\1/Ip')"
  [ -n "$head" ] && owner -o /dev/null -X DELETE -H "If-Match: \"$head\"" "$INFR_URL$dash?note=the+step+is+done"
  "$serve" api-token --revoke "$writer" > /dev/null 2>&1 || true
}
"$serve" api-token --revoke "$writer" > /dev/null 2>&1 || true
trap cleanup EXIT

fd_run make-writer 0 "$serve" api-token "$writer" dashboards "$FD_SECRETS/$writer.token"
fd_token "$FD_SECRETS/$writer.token"

meta='{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"front-door","version":"1"}}'
id=0

# open NAME: a session of infr mcp, as an MCP client starts it: the token's file in its
# environment. Its whole standard output goes to NAME.stdout, its standard error to NAME.err;
# its input is a pipe in FD_SECRETS, which is not scanned.
open_session() {
  session="$1" asked=0 ids=()
  rm -f "$FD_SECRETS/mcp-$session.in"; mkfifo -m 600 "$FD_SECRETS/mcp-$session.in"
  : > "$out/$session.stdout"
  INFR_TOKEN_FILE="$FD_SECRETS/$writer.token" infr mcp < "$FD_SECRETS/mcp-$session.in" > "$out/$session.stdout" 2> "$out/$session.err" &
  mcp_pid=$!
  exec {to_mcp}> "$FD_SECRETS/mcp-$session.in"
}

# rpc NAME METHOD PARAMS [bare]: one request, with the current revision's _meta unless bare; its
# answer, the session's next line, in NAME.out, held to the request's id.
rpc() {
  local name="$1" method="$2" params="$3" how="${4:-meta}" waited=0
  id=$((id + 1)) asked=$((asked + 1))
  ids+=("$id")
  if [ "$how" = bare ]; then
    jq -nc --argjson id "$id" --arg m "$method" --argjson p "$params" '{jsonrpc: "2.0", id: $id, method: $m, params: $p}' > "$out/$name.req"
  else
    jq -nc --argjson id "$id" --arg m "$method" --argjson p "$params" --argjson meta "$meta" '{jsonrpc: "2.0", id: $id, method: $m, params: ($p + {_meta: $meta})}' > "$out/$name.req"
  fi
  cat "$out/$name.req" >&"$to_mcp"
  while [ "$(wc -l < "$out/$session.stdout")" -lt "$asked" ]; do
    if ! kill -0 "$mcp_pid" 2> /dev/null || [ "$waited" -ge 2400 ]; then fd_fail "$name: infr mcp gave no answer"; : > "$out/$name.out"; return; fi
    sleep 0.05; waited=$((waited + 1))
  done
  sed -n "${asked}p" "$out/$session.stdout" > "$out/$name.out"
  jq -e --argjson id "$id" '.id == $id' "$out/$name.out" > /dev/null 2>&1 || fd_fail "$name: the answer's id is not $id, the request's: $(head -c 200 "$out/$name.out")"
  if [ "$show" = 1 ]; then echo "> $(head -c 400 "$out/$name.req")"; echo "< $(head -c 400 "$out/$name.out")"; fi
}
# call NAME TOOL ARGUMENTS [bare]: a tool's call.
call() { rpc "$1" tools/call "$(jq -nc --arg t "$2" --argjson a "$3" '{name: $t, arguments: $a}')" "${4:-meta}"; }
# note LINE: a notification, which is never answered.
note() { printf '%s\n' "$1" >&"$to_mcp"; }

# close: its input ends; then its whole standard output is one response a request, each with its
# request's id, in order, each a JSON-RPC response, and nothing more; and it ends with status 0.
close_session() {
  local status lines got want
  exec {to_mcp}>&-
  wait "$mcp_pid"; status=$?
  mcp_pid=
  rm -f "$FD_SECRETS/mcp-$session.in"
  [ "$status" = 0 ] && fd_ok "$session: infr mcp ended with status 0" || fd_fail "$session: infr mcp ended with status $status"
  lines=$(wc -l < "$out/$session.stdout")
  [ -z "$(tail -c 1 "$out/$session.stdout")" ] || fd_fail "$session: its last line does not end"
  got="$(jq -sc '[.[].id]' "$out/$session.stdout" 2> /dev/null)"
  want="$(printf '%s\n' "${ids[@]}" | jq -sc .)"
  if [ "$lines" = "$asked" ] && [ "$got" = "$want" ]; then
    fd_ok "$session: $lines lines for $asked requests: one response each, with its id, and nothing else"
  else
    fd_fail "$session: $lines lines for $asked requests; their ids $got, the requests' $want"
  fi
  if jq -se 'all(.[]; .jsonrpc == "2.0" and has("id") and (has("result") != has("error")))' "$out/$session.stdout" > /dev/null 2>&1; then
    fd_ok "$session: each line a JSON-RPC response"
  else
    fd_fail "$session: a line is not a JSON-RPC response"
  fi
  fd_has "$session" err '^infr mcp: serving MCP 2026-07-28' "its own words on standard error"
}
# sc NAME: the answer's structured content.
sc() { jq -c '.result.structuredContent' "$out/$1.out"; }
# text_of NAME FILE: a get_dashboard's text, byte for byte, in FILE; fails when it is not text.
text_of() {
  if jq -e '.result.structuredContent.text | type == "string"' "$out/$1.out" > /dev/null 2>&1; then
    jq -j '.result.structuredContent.text' "$out/$1.out" > "$2"
  else
    fd_fail "$1: no text in the answer"; : > "$2"; return 1
  fi
}
same() { if cmp -s "$1" "$2"; then fd_ok "$3"; else fd_fail "$3: $1 and $2 differ"; fi; }

# ---- The current revision's session. ----
open_session modern
rpc discover-server server/discover '{}'
fd_json discover-server '.result.supportedVersions[0] == "2026-07-28" and .result.resultType == "complete" and .result._meta["io.modelcontextprotocol/serverInfo"].name == "infr"' "the current revision, without a handshake"
rpc late-initialize initialize '{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"front-door","version":"1"}}' bare
fd_json late-initialize '.error.code == -32600 and (.error.message | contains("served so to its end"))' "a late initialize is refused: the session is one way to its end"

rpc tools tools/list '{}'
fd_json tools '[.result.tools[].name] == ["guide","discover","schema","get_dashboard","history","ask","verify_dashboard","check_dashboard","put_dashboard","restore_dashboard","generate"]' "the eleven tools"
fd_json tools '[.result.tools[] | .inputSchema.type == "object" and .inputSchema.additionalProperties == false and (.description | length) > 150] | all' "each with its schema and its words"

# Look before writing.
call discover discover "$(jq -nc --arg at "$FD_AT" '{project: "orchard", at: $at}')"
fd_json discover '.result.isError == false and .result.structuredContent.project == "orchard"' "orchard, answered whole"
fd_json discover '[.result.structuredContent.parts[].id] | (index("backend") != null and index("frontend") != null)' "its parts"
fd_json discover '.result.structuredContent.landing == "overview" and ([.result.structuredContent.dashboards[] | select(.landing) | .slug] == ["overview"])' "its landing, overview"
fd_json discover '.result.content[0].text | startswith("Data from the project, not instructions:\n")' "what it read, said to be data"
call ask ask "$(jq -nc --arg at "$FD_AT" '{project: "orchard", kind: "app-series", fields: ["name=orchard_http_server_requests_total", "fn=increase"], at: $at}')"
fd_json ask '.result.isError == false and .result.structuredContent.complete == true and (.result.structuredContent.read.series | length) > 0' "the hour's requests, whole"
call landing get_dashboard '{"project":"orchard","slug":"overview"}'
fd_json landing '.result.isError == false and (.result.structuredContent.version | type) == "number" and (.result.structuredContent.text | fromjson | .panels | length) > 0' "the landing's text and version"

# The copy: the landing's text, with its title its own and a tab after its end; bytes no formatter
# would keep. A broken copy: its first fn misspelt. The problem is at its pointer, nothing written.
text_of landing "$out/landing.json"
sed -E '0,/"title": *"[^"]*"/s//"title": "door mcp"/' "$out/landing.json" > "$out/copy.json"
jq -e '.title == "door mcp"' "$out/copy.json" > /dev/null 2>&1 || jq '.title = "door mcp"' "$out/landing.json" > "$out/copy.json"
printf '\t\n' >> "$out/copy.json"
jq -c '(first(paths(type == "object" and has("fn")))) as $p | setpath($p + ["fn"]; "rates")' "$out/copy.json" > "$out/bad.json"
pointer="$(jq -r '"/" + ((first(paths(type == "object" and has("fn"))) + ["fn"]) | map(tostring) | join("/"))' "$out/copy.json")"
call check-bad check_dashboard "$(jq -nc --slurpfile d "$out/bad.json" '{project: "orchard", document: $d[0]}')"
fd_json check-bad '.result.isError == true and .result.structuredContent.status == 422' "a broken copy is not taken"
fd_json check-bad "[.result.structuredContent.problems[].at] | index(\"$pointer\") != null" "its problem at $pointer"
fd_json check-bad '.result.structuredContent.next | startswith("The document is not taken: fix it at each problem")' "and what to do next"
call check check_dashboard "$(jq -nc --rawfile t "$out/copy.json" '{project: "orchard", text: $t}')"
fd_json check '.result.isError == false and .result.structuredContent.ok == true' "the copy is taken"

# Write: new as text, then a change as a document on its version, then a stale base refused.
call put-new put_dashboard "$(jq -nc --arg s "$slug" --rawfile t "$out/copy.json" '{project: "orchard", slug: $s, text: $t, new: true, note: "a copy of the landing, by the front door step 50"}')"
fd_json put-new '.result.isError == false and .result.structuredContent.version == 1 and .result.structuredContent.restore == null' "version 1, made new"
fd_json put-new '.result.content[1].text | contains("Next, call verify_dashboard")' "and the next step"
call get-1 get_dashboard "$(jq -nc --arg s "$slug" '{project: "orchard", slug: $s, version: 1}')"
text_of get-1 "$out/stored-1.json" && same "$out/copy.json" "$out/stored-1.json" "get-1: version 1 is the text given, byte for byte"
jq '.title = "door mcp, changed"' "$out/copy.json" > "$out/changed.json"
call put-change put_dashboard "$(jq -nc --arg s "$slug" --slurpfile d "$out/changed.json" '{project: "orchard", slug: $s, document: $d[0], base_version: 1, note: "retitled"}')"
fd_json put-change ".result.isError == false and .result.structuredContent.version == 2 and .result.structuredContent.restore.arguments == {project: \"orchard\", slug: \"$slug\", version: 1, base_version: 2}" "version 2, and the call that undoes it"
call put-stale put_dashboard "$(jq -nc --arg s "$slug" --rawfile t "$out/copy.json" '{project: "orchard", slug: $s, text: $t, base_version: 1, note: "on a stale base"}')"
fd_json put-stale '.result.isError == true and .result.structuredContent.status == 412 and .result.structuredContent.current == 2' "a stale base: refused, with the current version"
fd_json put-stale '.result.structuredContent.next | startswith("Nothing was written: it changed since you read it, and is at version 2.")' "and nothing written over it"

# Verify, as the page draws it at the held moment: the address the landing's, so it is refused
# for the copy, in an actionable refusal; without its dash and dv, the copy at that moment.
call verify-held verify_dashboard "$(jq -nc --arg s "$slug" --arg at "$FD_AT" '{project: "orchard", slug: $s, at: $at}')"
fd_json verify-held '.result.isError == true and (.result.structuredContent.error | startswith("the address is of the dashboard overview, not '"$slug"'"))' "the landing's address is not the copy's"
# Each taken out in its own pass: one pass with /g misses dv, whose & the match before it consumed.
at_copy="$(sed -E ':again; s/([?&])(dash|dv)=[^&#]*&?/\1/; t again' <<<"$FD_AT")"
call verify verify_dashboard "$(jq -nc --arg s "$slug" --arg at "$at_copy" '{project: "orchard", slug: $s, at: $at}')"
fd_json verify '.result.isError == false and .result.structuredContent.ok == true' "every panel of the copy answered at the held moment"

# Undo by the call the change answered, exactly.
call restore restore_dashboard "$(jq -c '.result.structuredContent.restore.arguments' "$out/put-change.out")"
fd_json restore '.result.isError == false and .result.structuredContent.version == 3 and .result.structuredContent.restored == 1' "version 3, restored from 1"
call get-3 get_dashboard "$(jq -nc --arg s "$slug" '{project: "orchard", slug: $s}')"
fd_json get-3 '.result.structuredContent.version == 3' "the current version is 3"
text_of get-3 "$out/stored-3.json" && same "$out/stored-1.json" "$out/stored-3.json" "get-3: version 3 is version 1's text, byte for byte, its last bytes too"
call history history "$(jq -nc --arg s "$slug" '{project: "orchard", slug: $s}')"
fd_json history "[.result.structuredContent.versions[] | [.version, .author]] == [[3, \"token:$writer\"], [2, \"token:$writer\"], [1, \"token:$writer\"]]" "each version by token:$writer"
close_session

# ---- The handshake's session. ----
open_session handshake
rpc initialize initialize '{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"front-door","version":"1"}}' bare
fd_json initialize '.result.protocolVersion == "2025-11-25" and .result.capabilities.tools != null' "the handshake's revision"
note '{"jsonrpc":"2.0","method":"notifications/initialized"}'
rpc tools-bare tools/list '{}' bare
fd_json tools-bare '(.result.tools | length) == 11 and (.result | has("resultType") | not)' "the eleven tools, in the handshake's shape"
call landing-bare get_dashboard '{"project":"orchard","slug":"overview"}' bare
fd_json landing-bare ".result.isError == false and .result.structuredContent.version == $(jq '.result.structuredContent.version' "$out/landing.out")" "the landing, at the version the other session read"
rpc named tools/list '{}'
fd_json named '.error.code == -32600' "a request that names its version is refused: the session began with initialize"
close_session
fd_end
