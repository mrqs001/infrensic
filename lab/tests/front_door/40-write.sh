#!/usr/bin/env bash
# Write operations with a dashboards token on the held hour: dashboard check, put, diff
# and restore, generate, project put and token make.
# A dashboard of its own, door-write-TIME, is made from the landing's text, checked (a problem at
# its pointer, line and column, and nothing sent), changed, compared, refused on a stale base,
# restored by the undo its change printed, and removed; each version's author is the token's, and
# what is stored is the file's text byte for byte. The token is refused a project's change and an
# ingest token, in words; the owner's token sends the project back as it is (nothing written) and
# makes an ingest token into a new file of mode 600, never printed, used once against the OTLP
# receiver to show it works (a request of no rows, which stores nothing), and revoked at the end.
# The generator is run only where the landing is the owner's, to hear its refusal: a run on its
# own landing could write a version of the kept hour's landing.
# What it made is removed and revoked at the end, whatever happens.
# For a test of this step away from the lab: FD_OTLP and FD_CA (the OTLP receiver and its CA), and
# FD_SERVE (a command taking serve.sh's api-token arguments).
set -uo pipefail
. "$FD_ROOT/lab/tests/front_door/lib.sh"
serve="${FD_SERVE:-$FD_ROOT/lab/server/serve.sh}"
stamp="$(date +%s)"
writer=door-writer
slug="door-write-$stamp"
ingest="door-ingest-$stamp"
dash="/v1/projects/orchard/dashboards/$slug"
out="$FD_OUT"

# A token goes to curl in a file, never in its arguments, which ps shows to every user.
auth() { printf 'Authorization: Bearer %s\n' "$(tr -d '[:space:]' < "$1")" > "$FD_SECRETS/$2.auth"; }
auth "$INFR_TOKEN_FILE" owner
owner() { curl -s --max-time 20 -H @"$FD_SECRETS/owner.auth" "$@"; }
W() { INFR_TOKEN_FILE="$FD_SECRETS/$writer.token" infr "$@"; }
same() { if cmp -s "$1" "$2"; then fd_ok "$3"; else fd_fail "$3: $1 and $2 differ"; fi; }

cleanup() {
  # The dashboard, while it is live: removed on its current version.
  local head
  head="$(owner -o /dev/null -D - "$INFR_URL$dash" | sed -nE 's/^etag: *"([0-9]+)".*/\1/Ip')"
  [ -n "$head" ] && owner -o /dev/null -X DELETE -H "If-Match: \"$head\"" "$INFR_URL$dash?note=the+step+is+done"
  if [ -s "$FD_SECRETS/ingest.sender" ]; then
    owner -o /dev/null -X DELETE "$INFR_URL/v1/projects/orchard/tokens/$ingest?sender=$(cat "$FD_SECRETS/ingest.sender")"
  fi
  "$serve" api-token --revoke "$writer" > /dev/null 2>&1 || true
}
# Left by a run that stopped, and at the end.
"$serve" api-token --revoke "$writer" > /dev/null 2>&1 || true
trap cleanup EXIT

fd_run make-writer 0 "$serve" api-token "$writer" dashboards "$FD_SECRETS/$writer.token"
fd_token "$FD_SECRETS/$writer.token"
auth "$FD_SECRETS/$writer.token" "$writer"

# The copy: the landing's text, with its title its own and a tab after its end; bytes no
# formatter would keep.
fd_run get 0 infr dashboard get orchard overview -o "$out/landing.json"
sed -E '0,/"title": *"[^"]*"/s//"title": "door write"/' "$out/landing.json" > "$out/copy.json"
jq -e '.title == "door write"' "$out/copy.json" > /dev/null || { jq '.title = "door write"' "$out/landing.json" > "$out/copy.json"; }
printf '\t\n' >> "$out/copy.json"
sed -E '0,/"title": *"door write"/s//"title": "door write, changed"/' "$out/copy.json" > "$out/changed.json"
sed -E '0,/"fn": *"[a-z_]+"/s//"fn": "rates"/' "$out/copy.json" > "$out/bad.json"

# check: the PUT's own check, a problem at its pointer, line and column.
fd_run check 0 infr dashboard check orchard "$out/copy.json"
fd_has check out "^$out/copy.json is taken: checked against orchard at project version [0-9]+\$" "taken, at the project's version"
fd_run check-bad 1 infr dashboard check orchard "$out/bad.json"
fd_has check-bad err '^infr: not taken \(422\): the dashboard is not taken: [0-9]+ problems?, each said at its JSON pointer$' "the server's words"
fd_has check-bad err '^  /panels/[0-9]+/queries/[0-9]+/fn  .* \(line [0-9]+, column [0-9]+\)$' "the problem at its pointer, line and column"

# put: new, the bytes given; again, nothing sent; a problem, nothing sent.
fd_run put-new 0 W dashboard put orchard "$slug" "$out/copy.json" --new --note "a copy of the landing, by the front door's step 40"
fd_has put-new out "^version 1 of $slug in orchard, made new: there is no version before it to restore\$" "version 1, new"
fd_has put-new out "^next: infr dashboard verify orchard $slug --version 1, which asks every panel as the page does\$" "the next step, of the version written"
fd_run get-1 0 infr dashboard get orchard "$slug" -o "$out/stored-1.json"
same "$out/copy.json" "$out/stored-1.json" "version 1 is the file's text, byte for byte"
fd_run put-same 0 W dashboard put orchard "$slug" "$out/copy.json" --base-version 1 --note "the same again"
fd_has put-same out "^nothing was written: $out/copy.json is version 1 of $slug in orchard, byte for byte\$" "the same text sends nothing"
fd_run put-bad 1 W dashboard put orchard "$slug" "$out/bad.json" --base-version 1 --note "a problem"
fd_has put-bad err '^  /panels/[0-9]+/queries/[0-9]+/fn  .* \(line [0-9]+, column [0-9]+\)$' "the problem at its place"
fd_has put-bad err "^nothing was written: fix each problem in $out/bad.json, then put it again\$" "and nothing written"

# diff, then the change it shows.
fd_run diff 0 infr dashboard diff orchard "$slug" "$out/changed.json"
fd_has diff out "^$out/changed.json against version 1 of $slug in orchard: 1 other field\$" "one change"
fd_has diff out '^~ /title  "door write" -> "door write, changed"$' "the title, by pointer"
fd_has diff out '^the text, line by line: 2 lines differ$' "and the text"
fd_run diff-same 0 infr dashboard diff orchard "$slug" "$out/copy.json"
fd_has diff-same out "^$out/copy.json is version 1 of $slug in orchard, byte for byte: putting it would write nothing\$" "the same bytes, said"
fd_run put-change 0 W dashboard put orchard "$slug" "$out/changed.json" --base-version 1 --note "retitled"
fd_has put-change out "^version 2 of $slug in orchard \(was 1\); undo: infr dashboard restore orchard $slug 1 --base-version 2\$" "version 2, and its undo"

# A stale base: the current version, who wrote it, and nothing written.
fd_run put-stale 3 infr dashboard put orchard "$slug" "$out/copy.json" --base-version 1 --note "on a stale base"
fd_has put-stale err "^infr: stale \(412\): the dashboard $slug is at version 2, not 1: read it again, and make the change on version 2\$" "the server's words"
fd_has put-stale err "^  version 2 is by token:$writer, 20[0-9-]+ [0-9:]+ UTC: retitled\$" "who wrote version 2, when, and why"
fd_has put-stale err "^nothing was written: infr dashboard diff orchard $slug $out/copy.json shows what the file would change on version 2\$" "what to run"

# The undo, as printed.
undo="$(sed -nE 's/.*; undo: infr (.*)$/\1/p' "$out/put-change.out")"
# shellcheck disable=SC2086 # the command's words, as printed
fd_run restore 0 W $undo
fd_has restore out "^version 3 of $slug in orchard, restored from version 1 \(was 2\); undo: infr dashboard restore orchard $slug 2 --base-version 3\$" "version 3, restored from 1"
fd_run get-3 0 infr dashboard get orchard "$slug" -o "$out/stored-3.json"
same "$out/copy.json" "$out/stored-3.json" "version 3 is version 1's text, byte for byte"
fd_run restore-stale 3 W dashboard restore orchard "$slug" 2 --base-version 2
fd_has restore-stale err "^nothing was written: version 3 is current, made since version 2 was read: read it first \(infr dashboard get orchard $slug --version 3, or infr dashboard history orchard $slug\), and restore on it only if it should still be undone\$" "a stale restore says to read the current version first"
fd_lacks restore-stale err "--base-version 3" "and offers no restore on a version not read"
fd_run history 0 infr dashboard history orchard "$slug" --json
fd_json history "[.versions[] | [.version, .author]] == [[3, \"token:$writer\"], [2, \"token:$writer\"], [1, \"token:$writer\"]]" "each version by token:$writer"
fd_json history '.versions[0].note == "restored from version 1" and .versions[1].note == "retitled"' "each with its note"

# Removed by the token, on the version it read.
curl -s --max-time 20 -o "$out/remove.out" -w '%{http_code}' -H @"$FD_SECRETS/$writer.auth" -X DELETE -H 'If-Match: "3"' "$INFR_URL$dash?note=the+step+is+done" > "$out/remove.status"
[ "$(cat "$out/remove.status")" = 200 ] && fd_ok "remove: HTTP 200" || fd_fail "remove: HTTP $(cat "$out/remove.status"): $(head -c 300 "$out/remove.out")"
fd_run history-removed 0 infr dashboard history orchard "$slug" --json
fd_json history-removed ".versions[0] | .author == \"token:$writer\" and .removed == true" "the removal by token:$writer"

# A project and an ingest token: admin alone.
owner -o "$out/project.json" -D "$out/project.headers" "$INFR_URL/v1/projects/orchard"
pv="$(sed -nE 's/^etag: *"([0-9]+)".*/\1/Ip' "$out/project.headers")"
fd_run project-refused 4 W project put orchard "$out/project.json" --base-version "$pv"
fd_has project-refused err "^infr: refused \(403\): this token, $writer, may read and write dashboards; PUT /v1/projects/orchard needs the scope admin\$" "the 403's words"
fd_has project-refused err "^  a project needs a token of scope admin, and this one's is dashboards: " "and the scope it needs"
fd_run project-same 0 infr project put orchard "$out/project.json" --base-version "$pv"
fd_has project-same out "^nothing was written: version $pv of the project orchard holds this text already\$" "the project as it is: nothing written"
fd_run token-refused 4 W token make orchard "$ingest" --to "$FD_SECRETS/refused.token"
fd_has token-refused err "^  an ingest token needs a token of scope admin, and this one's is dashboards: " "an ingest token needs admin"
[ ! -e "$FD_SECRETS/refused.token" ] && fd_ok "token-refused: no file left" || fd_fail "token-refused: a file was left"
fd_run token 0 infr token make orchard "$ingest" --to "$FD_SECRETS/ingest.token"
fd_token "$FD_SECRETS/ingest.token"
sed -nE 's/.*, sender ([0-9a-f]{32}), .*/\1/p' "$out/token.out" > "$FD_SECRETS/ingest.sender"
fd_has token out "^made the ingest token $ingest of orchard, sender [0-9a-f]{32}, written to $FD_SECRETS/ingest.token, which only you can read\$" "its name, sender and file"
mode="$(stat -c %a "$FD_SECRETS/ingest.token" 2> /dev/null)"
[ "$mode" = 600 ] && fd_ok "token: the file is mode 600" || fd_fail "token: the file's mode is ${mode:-missing}, not 600"
if grep -qF -f <(tr -d '[:space:]' < "$FD_SECRETS/ingest.token") "$out/token.out" "$out/token.err"; then fd_fail "token: the token was printed"; else fd_ok "token: the token is not printed"; fi
# The token works, used once: an OTLP request of no rows, which the receiver takes and stores
# nothing of; a made-up token is refused the same request, so the 200 is the token's.
otlp="${FD_OTLP:-https://127.0.0.1:4318}"
ca="${FD_CA:-$FD_ROOT/lab/runs/server/data/ca.pem}"
auth "$FD_SECRETS/ingest.token" ingest
printf 'Authorization: Bearer %s\n' "made-up-$stamp-0000000000000000" > "$FD_SECRETS/made-up.auth"
send_none() { curl -s --max-time 20 --cacert "$ca" -o "$out/$1.out" -w '%{http_code}' -H @"$FD_SECRETS/$2.auth" -H 'Content-Type: application/x-protobuf' --data-binary @/dev/null "$otlp/v1/logs"; }
got="$(send_none ingest-once ingest)"
[ "$got" = 200 ] && fd_ok "token: the token is taken by the OTLP receiver, for a request of no rows" || fd_fail "token: the OTLP receiver answered $got to the token: $(head -c 300 "$out/ingest-once.out")"
got="$(send_none ingest-made-up made-up)"
[ "$got" = 401 ] && fd_ok "token: a made-up token is refused the same request (401)" || fd_fail "token: a made-up token got $got, not 401"
fd_run token-again 2 infr token make orchard "$ingest-2" --to "$FD_SECRETS/ingest.token"
fd_has token-again err "^infr: $FD_SECRETS/ingest.token is there already: a token is written to a new file only, so nothing was made\$" "never over a file"

# The generator: on the owner's landing, its refusal in its words; on its own, not run.
fd_run landing-history 0 infr dashboard history orchard overview --limit 1 --json
if [ "$(jq -r '.versions[0].author' "$out/landing-history.out")" != infrensic ]; then
  # At the hour's own times and K, with no versions named: the owner's landing is refused as the owner's.
  gen_times="$(sed -E 's/.*[?&]from=([0-9]+)&to=([0-9]+).*[?&]k=([0-9]+).*/--from \1 --to \2 --k \3/' <<<"$FD_AT")"
  # shellcheck disable=SC2086
  fd_run generate 3 W generate orchard $gen_times
  fd_has generate err "^infr: conflict \(409\): the landing is the owner's since version [0-9]+: the generator does not change it\$" "the owner's landing is not the generator's"
  # At a held address whose landing version is no longer the current one: refused for that, with what is current.
  landing_now="$(jq -r '.versions[0].version' "$out/landing-history.out")"
  at_old="$(sed -E "s/([?&])dv=[0-9]+/\1dv=$((landing_now + 7))/" <<<"$FD_AT")"
  fd_run generate-held 3 W generate orchard --at "$at_old"
  fd_has generate-held err "^infr: conflict \(409\): the landing overview is at version $landing_now, not $((landing_now + 7)): the generator examines what is current and wrote nothing" "a held address of another landing version is refused, with the current one"
else
  fd_ok "generate: not run: the landing is the generator's, and a run could write a version of the kept hour's landing"
fi
fd_end
