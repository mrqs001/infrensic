#!/usr/bin/env bash
# infr projects on the kept hour, and the client's refusals before any connection.
set -uo pipefail
. "$FD_ROOT/lab/tests/front_door/lib.sh"
pv="$(sed -nE 's/.*[?&]pv=([0-9]+).*/\1/p' <<<"$FD_AT")"

fd_run projects 0 infr projects
# Orchard has four parts in the lab (people, frontend, backend, importer); columns are padded to the longest name.
fd_has projects out "^orchard +Orchard +version ${pv:-1} +4 parts +landing overview\$" "a line for orchard"
fd_run projects-json 0 infr projects --json
fd_json projects-json '[.projects[] | select(.name == "orchard" and .parts == 4 and .landing == "overview")] | length == 1' "orchard in the JSON"

# A config file other users can read is refused, by name, with status 2; fixed, it is read.
conf="$FD_SECRETS/00-config"
mkdir -p "$conf/infrensic"
printf 'url = "%s"\ntoken_file = "%s"\n' "$INFR_URL" "$INFR_TOKEN_FILE" > "$conf/infrensic/infr.toml"
chmod 644 "$conf/infrensic/infr.toml"
fd_run config-644 2 env -u INFR_URL -u INFR_TOKEN_FILE XDG_CONFIG_HOME="$conf" infr projects
fd_has config-644 err "the config file $conf/infrensic/infr.toml can be read by other users than its owner \\(its mode is 644\\)" "says which file"
fd_has config-644 err "run chmod 600 $conf/infrensic/infr.toml" "says how to fix it"
chmod 600 "$conf/infrensic/infr.toml"
fd_run config-600 0 env -u INFR_URL -u INFR_TOKEN_FILE XDG_CONFIG_HOME="$conf" infr projects

# A token file its group can read is refused, with status 2.
cp "$INFR_TOKEN_FILE" "$FD_SECRETS/00-token-640"
chmod 640 "$FD_SECRETS/00-token-640"
fd_run token-640 2 env INFR_TOKEN_FILE="$FD_SECRETS/00-token-640" infr projects
fd_has token-640 err "its mode is 640" "says the file's mode"

# Plain HTTP off loopback is refused before any connection; no server is not now.
fd_run off-loopback 2 env INFR_URL=http://192.0.2.1:7480 infr projects
fd_has off-loopback err "192.0.2.1 is not a loopback address" "says why"
fd_run no-server 5 env INFR_URL=http://127.0.0.1:1 infr projects
fd_end
