#!/usr/bin/env bash
# Compare the stand-in application's project and dashboard API answers with its
# recorded requests. The server serves the page built from this checkout.
# The seven-panel dashboard is checked at the held time and in following mode.
#
# The lab server is wiped and started with the pinned test database. Two projects, standin and
# other, are made through the API with their tokens; gate-loose is a token of no project. The
# stand-in runs one instance for each (lab/targets/standin/instances.toml), each a real web
# server, its store, a jobs service and their client, sending OTLP straight to the server. Then
# `infr-lab standin-check` asks the API every question at one K and compares each answer with
# the truth the stand-in wrote.
# Pass: every check line ok, no panic in the server's log, and no command failing. DB-IP's
# database is fetched, and the gate fails when it cannot be, unless it is given --offline.
# usage: projects.sh [--offline]
set -euo pipefail
export LC_ALL=C
root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$root"
offline=0
[ "${1:-}" = --offline ] && offline=1
serve="$root/lab/server/serve.sh"
state="$root/lab/runs/server"
out="$root/lab/runs/projects"
export CARGO_HOME="$root/target/cargo-home" CARGO_TARGET_DIR="$root/target/host"
lab="$CARGO_TARGET_DIR/release/infr-lab"
server="$CARGO_TARGET_DIR/release/infr-server"
config=lab/targets/standin/instances.toml
API=http://127.0.0.1:7480
status=0
check() { if eval "$2"; then echo "  ok   $1"; else echo "  FAIL $1"; status=1; fi; }
die() { echo "FAIL $*"; exit 1; }

echo "== 1. the build, the page's build, the test database, and the server, empty"
cargo build -q --release -p infr-server -p infr-lab
# The served page must identify the build checked here.
built="$(node ui/scripts/build-name.mjs)"
said="$(cd ui && pnpm build 2>&1)" || die "pnpm build failed: $(tail -5 <<<"$said")"
[ "$(node ui/scripts/build-name.mjs)" = "$built" ] || die "the tree changed while the page was built: run the gate again"
grep -q "data-build=\"$built\"" ui/dist/index.html || die "ui/dist/index.html does not say data-build=\"$built\""
echo "  the page is built as $built"
geo="$(lab/server/geo-db.sh test)"
"$serve" stop
"$serve" wipe
log_from=$(stat -c %s "$state/infr-server.log" 2>/dev/null || echo 0)
"$serve" start --geo-db "$geo"
. "$state/env"
export INFR_CLICKHOUSE_URL INFR_CLICKHOUSE_PASSWORD INFR_POSTGRES_URL
# gate-loose is of no project, so the wipe keeps it: revoked here when it is live.
revoke_loose() {
  local said
  if ! said="$("$server" ingest-token --revoke --name gate-loose 2>&1)"; then
    case "$said" in *"no live token named gate-loose") [ "${1:-}" = if-live ] || die "gate-loose was not live" ;; *) die "revoking gate-loose: $said" ;; esac
  fi
}
revoke_loose if-live

echo "== 2. the projects and their tokens"
auth="Authorization: Bearer $(cat "$state/data/api-token")"
# A token response can remain on disk if the run is interrupted.
umask 077
rm -rf "$out"; mkdir -p "$out"
# Prints the answer's status; its body is in $out/answer.
api() { curl -s -o "$out/answer" -w '%{http_code}' -H "$auth" "$@"; }
for p in standin other; do
  file=schema/examples/standin.project.json
  [ "$p" = other ] && file=lab/targets/standin/other.project.json
  code=$(api -X PUT -H 'If-None-Match: *' --data-binary @"$file" "$API/v1/projects/$p")
  check "$p is made with its starter" '[ "$code" = 201 ] && jq -e ".starter != null" "$out/answer" >/dev/null'
  code=$(api "$API/v1/projects/$p/state")
  check "$p's state gives its starter" '[ "$code" = 200 ] && jq -e ".starter.slug != null and .starter.version == 1" "$out/answer" >/dev/null'
  code=$(api -X POST --data-binary "{\"name\": \"gate-$p\"}" "$API/v1/projects/$p/tokens")
  [ "$code" = 201 ] || die "the token of $p: $code $(cat "$out/answer")"
  (umask 077; jq -r .token "$out/answer" > "$out/$p.token")
done
(umask 077; "$serve" ingest-token gate-loose cluster:gate > "$out/gate-loose.token")
check "the token files, and the answer they came in, are private to the current user" '[ "$(stat -c %a "$out"/standin.token "$out"/other.token "$out"/gate-loose.token "$out"/answer | sort -u)" = 600 ] && [ "$(stat -c %a "$out")" = 700 ]'

echo "== 3. a dashboard of every type, kept as it was sent"
dash=schema/examples/every-type.dashboard.json
code=$(api -X PUT -H 'If-None-Match: *' --data-binary @"$dash" "$API/v1/projects/standin/dashboards/flow-check")
check "flow-check is kept" '[ "$code" = 201 ]'
code=$(api "$API/v1/projects/standin/dashboards/flow-check")
check "flow-check comes back as the file that was sent" '[ "$code" = 200 ] && cmp -s "$out/answer" "$dash"'
code=$(api -X PUT -H 'If-Match: "1"' --data-binary @"$dash" "$API/v1/projects/standin/dashboards/flow-check")
check "the same file again is unchanged" '[ "$code" = 200 ] && jq -e ".unchanged == true" "$out/answer" >/dev/null'
landing=schema/examples/standin.dashboard.json
code=$(api -X PUT -H 'If-Match: "1"' --data-binary @"$landing" "$API/v1/projects/standin/dashboards/overview")
check "the stand-in's landing is put over its starter, as version 2" '[ "$code" = 200 ] && [ "$(jq -r .version "$out/answer")" = 2 ]'
code=$(api "$API/v1/projects/standin/state")
check "standin's state then has no starter" '[ "$code" = 200 ] && jq -e ".starter == null" "$out/answer" >/dev/null'

echo "== 4. the stand-in, $(grep -m1 '^duration_s' "$config" | tr -d ' ') of traffic, and its checks"
"$lab" standin --config "$config" --truth-dir "$out/truth" 2> "$out/standin.log" || die "the stand-in did not finish: $(tail -3 "$out/standin.log")"
if ! "$lab" standin-check --config "$config" --truth-dir "$out/truth" --api "$API" --token-file "$state/data/api-token" > "$out/check.txt" 2>&1; then status=1; fi
sed 's/^/  /' "$out/check.txt"
check "standin-check ran every check" '[ "$(grep -cE "^(ok|FAIL) " "$out/check.txt")" = 24 ]'

echo "== 5. the stand-in's landing, held over the run, and its pictures"
"$serve" ui-link > "$out/link"
# The run's start and end, each a line of its own; spans and exports carry other start_ns.
# Times to the nanosecond, read as text: they are past what a double holds.
from=$(grep -oE '^\{"start_ns":[0-9]+\}$' "$out/truth/standin.jsonl" | tr -dc 0-9)
to=$(grep -oE '^\{"end_ns":[0-9]+\}$' "$out/truth/standin.jsonl" | tr -dc 0-9)
[ -n "$from" ] && [ -n "$to" ] || die "the stand-in's truth gives no start and end"
# standin-check's versions renamed web to front, as version 2 of the project. The held board is
# of version 1; the following one shows the project as it is now, so version 3 is version 1 again.
code=$(api -X PUT -H 'If-Match: "2"' --data-binary @schema/examples/standin.project.json "$API/v1/projects/standin")
check "the stand-in's project is put back as it was made, as version 3" '[ "$code" = 200 ] && [ "$(jq -r .version "$out/answer")" = 3 ]'
k=$(curl -sf -H "$auth" "$API/v1/now?project=standin" | jq -r .k)
board="?view=board&project=standin&dash=overview&dv=2&pv=1&from=$from&to=$to&v=$to&k=$k"
# All seven panels identify this build. Each flow edge has a positive figure
# and a dot. The web error fraction can be zero in the last ten-second window.
jq -n --arg address "$board" --arg build "$built" --argjson ids "$(jq -c '[.panels[].id]' "$landing")" '{
  address: $address, build: $build, panels: $ids,
  figures: ({"flow/web/0": {between: [0, 1]}} + (["flow/web/1", "flow/store/0", "flow/landing/0", "flow/curated/0", "flow/output/0"] | map({key: ., value: {above: 0}}) | from_entries)),
  edges: (["flow/web>store", "flow/web>landing", "flow/landing>curated", "flow/curated>output"] | map({key: ., value: {value: {above: 0}, dots: true}}) | from_entries)
}' > "$out/want.json"
export PLAYWRIGHT_BROWSERS_PATH="$root/target/ms-playwright"
if (cd ui && node scripts/board-check.mjs "$out/link" "$board" "$out/want.json") > "$out/board-check.txt" 2>&1; then checked=0; else checked=1; fi
sed 's/^/  /' "$out/board-check.txt"
check "board-check.mjs: the page is the build made, and its seven panels are ok" '[ "$checked" = 0 ] && [ "$(grep -c "^ok " "$out/board-check.txt")" = 7 ] && ! grep -qv "^ok " "$out/board-check.txt"'
# Following, with no agent: on the server's clock.
check "the stand-in's landing is pictured, held and following" '(cd ui && node scripts/views.mjs "$out/link" "$out/shots" "standin::$board::settled" "standin-following::?view=board&project=standin::settled") > "$out/shots.txt" 2>&1'
sed 's/^/  /' "$out/shots.txt"

echo "== 6. what the generator makes of the stand-in's run, read only"
# GET …/generated leaves the landing unchanged. Compare each panel type,
# metric, aggregation and grouping with the stand-in dashboard fixture.
generated=crates/infr-server/tests/generated/standin.dashboard.json
measures='[.panels[] | .type + " " + ([.queries[]? | [.kind, (.name // ""), ((.by // []) | join(",")), (.fn // ""), ((.agg // []) | join(","))] | join(":")] | unique | join(" "))] | sort | .[]'
code=$(api "$API/v1/projects/standin/generated?from=$from&to=$to&k=$k")
cp "$out/answer" "$out/generated.json"
check "the stand-in's evidence over the run is complete" '[ "$code" = 200 ] && jq -e ".evidence.complete == true and .document != null" "$out/generated.json" >/dev/null'
jq -r ".document | $measures" "$out/generated.json" > "$out/generated.measures" 2>/dev/null || true
jq -r "$measures" "$generated" > "$out/generated.want"
check "its document is the stand-in's by measure: $(wc -l < "$out/generated.want") panels" 'diff "$out/generated.want" "$out/generated.measures" > "$out/generated.diff"'
sed 's/^/  /' "$out/generated.diff"
check "it has no heatmap and no gpu" '! grep -qE "^heatmap |name\":\"[^\"]*gpu" "$out/generated.measures" && ! jq -e "[.document.panels[].id] | index(\"gpu\")" "$out/generated.json" >/dev/null'
check "and it wrote nothing: the landing is still version 2" '[ "$(curl -s -o /dev/null -w "%header{etag}" -H "$auth" "$API/v1/projects/standin/dashboards/overview")" = "\"2\"" ]'

echo "== 6b. Logs and Traces of standin, on the page, read only"
# Explore's Logs and Traces of standin, held over the run at the K above and at the
# project's version 3 (version 1's parts again), each opened as a board's drawer links a part.
# Logs of the part web counts one line for each request of the truth ("N lines in the range");
# Traces of the part store lists the /item requests' traces, a page of 100 at most, and says
# more matched exactly when the truth has more. Every question the page asked is of standin at
# version 3, and of the part. Nothing is written.
requests=$(jq -s '[.[] | select(.request_id != null)] | length' "$out/truth/standin.jsonl")
items=$(jq -s '[.[] | select(.request_id != null and .route == "/item/{id}")] | length' "$out/truth/standin.jsonl")
held="from=$from&to=$to&v=$to&k=$k"
signals_said=$(cd ui && node --input-type=module - "$out/link" "?view=logs&project=standin&pv=3&$held&part=web" "?view=traces&project=standin&pv=3&$held&part=store" <<'EOF' 2>&1
import { failsInWords, goto } from "./scripts/navigation.mjs";
import { chromium } from "@playwright/test";
import { readFileSync } from "node:fs";
import { settled } from "./scripts/settled.mjs";
const [linkFile, logs, traces] = process.argv.slice(2);
const link = readFileSync(linkFile, "utf8").trim();
failsInWords(link);
const browser = await chromium.launch();
const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
const asked = [];
page.on("request", (r) => { const u = new URL(r.url()); if (/^\/v1\/app\/(logs|traces)/.test(u.pathname)) asked.push(u); });
const scoped = () => asked.every((u) => u.searchParams.get("project") === "standin" && u.searchParams.get("project_version") === "3" && u.searchParams.get("part") !== null);
await goto(page, link.replace("/#", `/${logs}#`), link);
await page.locator("[data-testid=lines-count]").waitFor({ timeout: 60_000 });
await settled(page);
const lines = await page.locator("[data-testid=lines-count]").getAttribute("data-value");
const part = await page.locator("[data-testid=part]").inputValue();
const logsScoped = asked.length > 0 && scoped();
asked.length = 0;
await goto(page, link.replace("/#", `/${traces}#`), link);
await page.locator("table.traces tbody tr").first().waitFor({ timeout: 60_000 });
await settled(page);
const rows = await page.locator("table.traces tbody tr").count();
const more = await page.getByText("More traces matched than the 100 shown.").count();
console.log(JSON.stringify({ lines: Number(lines), part, logs_scoped: logsScoped, rows, more: more > 0, traces_scoped: asked.length > 0 && scoped() }));
await browser.close();
EOF
) || true
echo "  the page: $signals_said; the truth: $requests requests, $items of /item"
check "Logs of standin's part web, chosen in the menu, counts the truth's $requests requests' lines, every question of standin at version 3 and its part" 'jq -e --argjson n "$requests" ".lines == \$n and .part == \"web\" and .logs_scoped" <<<"$signals_said" >/dev/null'
check "Traces of standin's part store lists its $items /item traces, 100 at most, and says more matched exactly when there are" 'jq -e --argjson n "$items" ".rows == ([\$n, 100] | min) and .more == (\$n > 100) and .traces_scoped" <<<"$signals_said" >/dev/null'

echo "== 7. DB-IP's database"
revoke_loose
if dbip="$(lab/server/geo-db.sh dbip 2> "$out/dbip.log")"; then
  check "places_in_each_database, with DB-IP's IP to City Lite" 'INFR_GEO_DB="$dbip" INFR_REQUIRE_SQL=1 cargo test -q -p infr-server --test enrich places_in_each_database > "$out/dbip-test.txt" 2>&1 && grep -q "^test result: ok. 1 passed" "$out/dbip-test.txt"'
elif [ "$offline" = 1 ]; then
  echo "  offline: DB-IP's IP to City Lite was not fetched, so its part of places_in_each_database did not run"
else
  echo "  FAIL DB-IP's IP to City Lite could not be fetched: $(tail -1 "$out/dbip.log"). Give --offline to run without it."
  status=1
fi

echo "== 8. the suites, with the server stopped"
"$serve" stop
if INFR_REQUIRE_SQL=1 cargo test -q -p infr-resolve -p infr-server -p infr-lab > "$out/suites.txt" 2>&1; then
  echo "  ok   every suite of infr-resolve, infr-server and infr-lab: $(grep '^test result' "$out/suites.txt" | awk '{p += $4; f += $6} END {print p " passed, " f " failed"}')"
else
  echo "  FAIL the suites: $(grep -E '^test result: FAILED|^error' "$out/suites.txt" | head -3)"
  status=1
fi

echo "== 9. the server's log"
panics=$(tail -c +$((log_from + 1)) "$state/infr-server.log" | grep -c panicked || true)
check "no panic in the server's log" '[ "$panics" = 0 ]'
if [ "$status" = 0 ]; then echo "PASS projects.sh"; else echo "FAIL projects.sh"; exit 1; fi
