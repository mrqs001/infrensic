#!/usr/bin/env bash
# The OpenAPI document at /v1/openapi.json, on the kept hour.
#   - it is served with no token, and is schema/api/openapi.json byte for byte;
#   - it is OpenAPI 3.1, and /v1/app/series lists each field of the app-series binding, then the page's;
#   - each documented GET path with no {param} is on the live server: 401 without the token, never 404;
#   - each documented GET example, asked with the token on the kept hour, answers exactly the
#     status its x-example promises, in the shape its operation documents for that status: JSON
#     where it says JSON, of the type its schema gives (an object or a list), with each member the
#     schema requires. Their answers are kept in FD_OUT/examples/.
# Nothing is written: only GETs are asked.
set -uo pipefail
. "$FD_ROOT/lab/tests/front_door/lib.sh"
url="${INFR_URL:-http://127.0.0.1:7480}"
file="$FD_ROOT/schema/api/openapi.json"

# No token at all: not in a header, not in the environment.
fd_run openapi 0 env -u INFR_TOKEN -u INFR_TOKEN_FILE curl -sS --max-time 10 -o "$FD_OUT/openapi.json" -w '%{http_code}\n' "$url/v1/openapi.json"
fd_has openapi out '^200$' "answers 200 with no token"
if cmp -s "$FD_OUT/openapi.json" "$file"; then fd_ok "openapi: the body is schema/api/openapi.json byte for byte"; else fd_fail "openapi: the body is not schema/api/openapi.json byte for byte"; fi
cp "$FD_OUT/openapi.json" "$FD_OUT/doc.out"
fd_json doc '.openapi | startswith("3.1.")' "it is OpenAPI 3.1"
fd_json doc '(.paths | keys | length) >= 40' "it documents at least 40 paths"
jq -r '.paths["/v1/app/series"].get.parameters[].name' "$file" > "$FD_OUT/series-params.out"
fd_has series-params out '^by$' "/v1/app/series lists by"
fd_json doc '[.paths["/v1/app/series"].get.parameters[].name] | index("name") < index("from") and index("by") < index("from") and (["from","to","k","step_s","project","project_version"] - . | length) == 0' "/v1/app/series lists the binding's fields, then the page's"
echo "the document has $(jq '.paths | keys | length' "$file") paths and $(jq '[.paths[] | keys[]] | length' "$file") operations"

# Each documented GET path with no {param}: on the server, and behind the token.
missing=0
while IFS= read -r p; do
  [ "$p" = "/v1/openapi.json" ] && continue
  got="$(curl -s --max-time 10 -o /dev/null -w '%{http_code}' "$url$p")"
  if [ "$got" != 401 ]; then fd_fail "GET $p without the token answered $got, not 401"; missing=$((missing + 1)); fi
done < <(jq -r '.paths | to_entries[] | select(.value.get) | .key | select(contains("{") | not)' "$file")
[ "$missing" = 0 ] && fd_ok "each documented GET path is on the server, and answers 401 without the token"

# Each documented GET example, with the token, on the kept hour. The token goes to curl in a file.
auth="$FD_SECRETS/10-api-auth"
printf 'Authorization: Bearer %s\n' "$(tr -d '[:space:]' < "$INFR_TOKEN_FILE")" > "$auth"
mkdir -p "$FD_OUT/examples"
# shape ID: whether an example's answer is of the type its documented schema gives, with each
# member that schema requires; a schema by $ref is read where it points.
shape() {
  jq -e --slurpfile doc "$file" --arg id "$1" '
    $doc[0] as $d
    | first($d.paths[][] | objects | select(.operationId? == $id)) as $op
    | ($op["x-example"].status | tostring) as $st
    | ($op.responses[$st].content["application/json"].schema // {}) as $s0
    | (if $s0["$ref"] then $d | getpath($s0["$ref"] | ltrimstr("#/") | split("/")) else $s0 end) as $s
    | if $s.type == "object" then (type == "object") and ([($s.required // [])[] as $k | has($k)] | all)
      elif $s.type == "array" then type == "array"
      else true end' "$FD_OUT/examples/$1.json" > /dev/null 2>&1
}
asked=0 off=0
while IFS=$'\t' read -r id line promised json; do
  target="${line#GET }"
  got="$(curl -s --max-time 30 -H @"$auth" -o "$FD_OUT/examples/$id.json" -w '%{http_code}' "$url$target")"
  asked=$((asked + 1))
  echo "  $id: GET $target: $got, its example promises $promised"
  if [ "$got" != "$promised" ]; then fd_fail "$id: GET $target answered $got, not the $promised its example promises"; off=$((off + 1)); continue; fi
  if [ "$json" = yes ]; then
    if ! jq -e . "$FD_OUT/examples/$id.json" > /dev/null 2>&1; then
      fd_fail "$id: its answer is not JSON"; off=$((off + 1))
    elif ! shape "$id"; then
      fd_fail "$id: its answer is not of the shape its operation documents for $promised"; off=$((off + 1))
    fi
  fi
done < <(jq -r '.paths[] | .get // empty | select(.["x-example"]) | [.operationId, .["x-example"].request, (.["x-example"].status | tostring), (if .responses[(.["x-example"].status | tostring)].content["application/json"] then "yes" else "no" end)] | @tsv' "$file")
[ "$asked" -ge 40 ] || { fd_fail "only $asked GET examples were asked, fewer than the 40 the document holds"; off=$((off + 1)); }
[ "$off" = 0 ] && fd_ok "each of the $asked GET examples answers the status its example promises, in its documented shape"
rm -f "$auth"
fd_end
