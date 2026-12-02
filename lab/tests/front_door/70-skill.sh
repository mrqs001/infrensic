#!/usr/bin/env bash
# The skill on the kept hour. infr skill prints skills/infrensic/SKILL.md byte for byte, and
# skill install writes it, keeps a file that differs, and writes over it with --force. Then the
# skill's worked example is held to the hour: its ask answers, its document is taken by orchard's
# check, and, saved as a dashboard of its own, every panel of it is answered at the hour's frame.
# The dashboard is removed at the end, whatever happens.
set -uo pipefail
. "$FD_ROOT/lab/tests/front_door/lib.sh"
skill="$FD_ROOT/skills/infrensic/SKILL.md"
out="$FD_OUT"
slug="door-skill-$(date +%s)"
dash="/v1/projects/orchard/dashboards/$slug"
same() { if cmp -s "$1" "$2"; then fd_ok "$3"; else fd_fail "$3: $1 and $2 differ"; fi; }

# A token goes to curl in a file, never in its arguments, which ps shows to every user.
printf 'Authorization: Bearer %s\n' "$(tr -d '[:space:]' < "$INFR_TOKEN_FILE")" > "$FD_SECRETS/skill-owner.auth"
owner() { curl -s --max-time 20 -H @"$FD_SECRETS/skill-owner.auth" "$@"; }
cleanup() {
  local head
  head="$(owner -o /dev/null -D - "$INFR_URL$dash" | sed -nE 's/^etag: *"([0-9]+)".*/\1/Ip')"
  [ -n "$head" ] && owner -o /dev/null -X DELETE -H "If-Match: \"$head\"" "$INFR_URL$dash?note=the+step+is+done"
}
trap cleanup EXIT

# infr skill: the file, byte for byte, from the binary.
fd_run skill 0 infr skill
same "$out/skill.out" "$skill" "skill: the file byte for byte"
fd_run skill-json 0 infr skill --json
fd_json skill-json '.name == "infrensic" and .lines <= 250' "named infrensic, at most 250 lines"
if jq -j .text "$out/skill-json.out" | cmp -s - "$skill"; then fd_ok "skill-json: its text is the file"; else fd_fail "skill-json: its text differs from the file"; fi

# infr skill install: written, left as it is, kept when it differs, and written over with --force.
fd_run install 0 infr skill install "$out/skills"
fd_has install out "^wrote the skill to $out/skills/infrensic/SKILL.md, [0-9]+ lines\$" "where it went"
same "$out/skills/infrensic/SKILL.md" "$skill" "install: the file byte for byte"
fd_run install-again 0 infr skill install "$out/skills"
fd_has install-again out 'holds this skill already: nothing written$' "the same file is left as it is"
printf -- '---\nname: infrensic\ndescription: an older skill\n---\n' > "$out/skills/infrensic/SKILL.md"
fd_run install-other 3 infr skill install "$out/skills"
fd_has install-other err 'holds other text than this infr.s skill, and is kept: .* give --force to write over it$' "a file that differs is kept, in words"
if grep -q 'an older skill' "$out/skills/infrensic/SKILL.md"; then fd_ok "install-other: the file is kept"; else fd_fail "install-other: the file was written over"; fi
fd_run install-force 0 infr skill install "$out/skills" --force
fd_has install-force out '^wrote the skill over ' "written over, in words"
same "$out/skills/infrensic/SKILL.md" "$skill" "install-force: the file byte for byte"

# The worked example on the kept hour: its ask, with the hour's address.
ask="$(awk '/^```sh$/ { on = 1; next } /^```/ { on = 0 } on && /^infr ask /' "$skill" | head -1)"
[ -n "$ask" ] || fd_fail "the skill holds an infr ask"
read -r -a asked <<<"${ask#infr }"
fd_run example-ask 0 infr "${asked[@]}" --at "$FD_AT"
fd_has example-ask out '^  label\.route=/api/orders +at V [0-9.]+' "p95 by route, /api/orders among them"

# Its document: taken by orchard's check, then saved as a dashboard of its own and verified at the
# hour's frame (the address is the landing's, so its from, to and k are given).
awk '/^```json backend\.json$/ { on = 1; next } /^```/ { on = 0 } on' "$skill" > "$out/backend.json"
[ -s "$out/backend.json" ] || fd_fail "the skill holds the document backend.json"
fd_run example-check 0 infr dashboard check orchard "$out/backend.json"
fd_has example-check out 'is taken: checked against orchard at project version [0-9]+$' "the example is taken"
fd_run example-put 0 infr dashboard put orchard "$slug" "$out/backend.json" --new --note "the skill's worked example, on the kept hour"
fd_has example-put out "^version 1 of $slug in orchard, made new" "saved new"
from="$(sed -nE 's/.*[?&]from=([0-9]+).*/\1/p' <<<"$FD_AT")"
to="$(sed -nE 's/.*[?&]to=([0-9]+).*/\1/p' <<<"$FD_AT")"
k="$(sed -nE 's/.*[?&]k=([0-9]+).*/\1/p' <<<"$FD_AT")"
fd_run example-verify 0 infr dashboard verify orchard "$slug" --from "$from" --to "$to" --k "$k"
fd_has example-verify out '^latency +stat +answered +[0-9.]+ m?s' "the p95, answered"
fd_has example-verify out '^failed +ring +answered +[0-9.]+%' "the share failed, answered"
fd_has example-verify out '^answered +timeseries +answered +2 lines; at V: ok [0-9.]+ req/s, failed [0-9.]+ req/s$' "answered and failed, two lines named"
fd_has example-verify out '^3 panels: 3 answered$' "every panel answered"
fd_end
