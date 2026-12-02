#!/usr/bin/env bash
# Named API tokens and their scopes, on the kept hour.
# serve.sh makes a read token and a dashboards token, each secret to a file of its own. With them:
# infr reads orchard; the read token is refused a dashboard's write with the 403's words; the
# dashboards token writes a dashboard of its own (made, changed, restored, removed), each version
# by token:door-token-editor in the history; it is refused a project's change and an ingest token, with the
# scope they need; once revoked it is the 401, on the next request. The file of tokens is mode 600
# and holds no secret. What it made is revoked at the end, whatever happens.
# For a test of this step away from the lab: FD_SERVE (a command taking serve.sh's api-token
# arguments) and FD_DATA (the server's --data, where api-tokens is).
set -uo pipefail
. "$FD_ROOT/lab/tests/front_door/lib.sh"
serve="${FD_SERVE:-$FD_ROOT/lab/server/serve.sh}"
list="${FD_DATA:-$FD_ROOT/lab/runs/server/data}/api-tokens"
reader=door-reader writer=door-token-editor
slug="door-token-editor-$(date +%s)"
dash="/v1/projects/orchard/dashboards/$slug"

# A token goes to curl in a file, never in its arguments, which ps shows to every user.
auth() { printf 'Authorization: Bearer %s\n' "$(tr -d '[:space:]' < "$1")" > "$FD_SECRETS/$2.auth"; }
# call NAME WHO METHOD PATH [curl options…]: the body in NAME.out, the status in NAME.status.
call() {
  local name="$1" who="$2" method="$3" path="$4"; shift 4
  curl -s --max-time 20 -o "$FD_OUT/$name.out" -w '%{http_code}' -H @"$FD_SECRETS/$who.auth" -X "$method" "$@" "$INFR_URL$path" > "$FD_OUT/$name.status" 2> "$FD_OUT/$name.err"
}
# status NAME WANT
status() {
  local got; got="$(cat "$FD_OUT/$1.status")"
  if [ "$got" = "$2" ]; then fd_ok "$1: HTTP $got"; else fd_fail "$1: HTTP $got, not $2: $(head -c 300 "$FD_OUT/$1.out")"; fi
}
revoked() { for n in "$reader" "$writer"; do "$serve" api-token --revoke "$n" > /dev/null 2>&1 || true; done; }
# Left by a run that stopped, and at the end.
revoked
trap revoked EXIT

for who in "$reader:read" "$writer:dashboards"; do
  name="${who%%:*}" scope="${who#*:}"
  fd_run "make-$name" 0 "$serve" api-token "$name" "$scope" "$FD_SECRETS/$name.token"
  fd_token "$FD_SECRETS/$name.token"
  fd_has "make-$name" out "^made the API token $name, of scope $scope: its secret is in .*, readable by you alone" "says what it made, and where the secret is"
  auth "$FD_SECRETS/$name.token" "$name"
done
fd_run make-reserved 1 "$serve" api-token infrensic admin "$FD_SECRETS/infrensic.token"
fd_has make-reserved err 'the name "infrensic" could be taken for an author the server writes itself' "no token is named as the generator"
[ ! -e "$FD_SECRETS/infrensic.token" ] && fd_ok "make-reserved: no file made" || fd_fail "make-reserved: a file was made"
mode="$(stat -c %a "$list" 2> /dev/null)"
[ "$mode" = 600 ] && fd_ok "api-tokens: mode 600" || fd_fail "api-tokens: mode ${mode:-missing}, not 600"
if grep -qF -f "$FD_SECRETS/$reader.token" -f "$FD_SECRETS/$writer.token" "$list"; then fd_fail "api-tokens: holds a secret"; else fd_ok "api-tokens: holds no secret"; fi

# Reading, through infr: any scope.
fd_run read-projects 0 env INFR_TOKEN_FILE="$FD_SECRETS/$reader.token" infr projects
fd_has read-projects out '^orchard ' "the read token lists orchard"
call landing "$reader" GET /v1/projects/orchard/dashboards/overview
status landing 200

# Writing a dashboard: not with read.
call read-put "$reader" PUT "$dash?note=refused" -H 'If-None-Match: *' -H 'Content-Type: application/json' --data-binary @"$FD_OUT/landing.out"
status read-put 403
fd_json read-put '.error == "this token, door-reader, may read; writing dashboards needs the scope dashboards" and .scope == "read" and .needs == "dashboards"' "the 403 says the scope it needs and the one it has"

# With dashboards: made, changed, restored, each by token:door-token-editor.
call put-new "$writer" PUT "$dash?note=a+copy+of+the+landing" -H 'If-None-Match: *' -H 'Content-Type: application/json' --data-binary @"$FD_OUT/landing.out"
status put-new 201
fd_json put-new '.version == 1' "version 1"
jq '.title = .title + " (door-token-editor)"' "$FD_OUT/landing.out" > "$FD_OUT/changed.json"
call put-change "$writer" PUT "$dash?note=retitled" -H 'If-Match: "1"' -H 'Content-Type: application/json' --data-binary @"$FD_OUT/changed.json"
status put-change 200
fd_json put-change '.version == 2' "version 2"
call restore-blind "$writer" POST "$dash/versions/1/restore"
status restore-blind 428
call restore "$writer" POST "$dash/versions/1/restore" -H 'If-Match: "2"'
status restore 200
fd_json restore '.version == 3' "version 3, restored from 1"
call history "$reader" GET "$dash/versions"
status history 200
fd_json history '[.versions[] | [.version, .author]] == [[3, "token:door-token-editor"], [2, "token:door-token-editor"], [1, "token:door-token-editor"]]' "each version by token:door-token-editor"

# Anything else: admin alone. The project as it is, sent back, and an ingest token.
call project "$reader" GET /v1/projects/orchard -D "$FD_OUT/project.headers"
status project 200
version="$(sed -nE 's/^etag: *"([0-9]+)".*/\1/Ip' "$FD_OUT/project.headers")"
call project-put "$writer" PUT /v1/projects/orchard -H "If-Match: \"$version\"" -H 'Content-Type: application/json' --data-binary @"$FD_OUT/project.out"
status project-put 403
fd_json project-put '.error == "this token, door-token-editor, may read and write dashboards; PUT /v1/projects/orchard needs the scope admin" and .needs == "admin"' "a project's change needs admin"
call ingest "$writer" POST /v1/projects/orchard/tokens -H 'Content-Type: application/json' --data-binary '{"name":"door-token-editor-sender"}'
status ingest 403
fd_json ingest '.needs == "admin"' "an ingest token needs admin"

# Removed by the token; then revoked, and the 401 on its next request.
call remove "$writer" DELETE "$dash?note=the+step+is+done" -H 'If-Match: "3"'
status remove 200
fd_run revoke 0 "$serve" api-token --revoke "$writer"
fd_has revoke out "^revoked the API token $writer: the server refuses it from its next request" "says it is revoked"
call after-revoke "$writer" GET /v1/projects
status after-revoke 401
fd_json after-revoke '.error == "the API answers only with its token, in a header `Authorization: Bearer TOKEN`"' "the 401's words, as before"
# The owner's token is as it was, and reads who removed it.
auth "$INFR_TOKEN_FILE" owner
call owner-history owner GET "$dash/versions"
status owner-history 200
fd_json owner-history '.versions[0] | .author == "token:door-token-editor" and .removed == true' "the removal by token:door-token-editor"
fd_end
