#!/usr/bin/env bash
# The lab's geo databases, each fetched once and kept.
#   test: MaxMind's GeoIP2-City-Test.mmdb, from a fixed commit of github.com/maxmind/MaxMind-DB,
#         to target/lab-cache/. A file whose SHA-256 is not the pinned one is refused and removed,
#         on every run, whether it was fetched now or before.
#   dbip: DB-IP's "IP to City Lite", this month's release, to lab/runs/server/geo/dbip-city-lite.mmdb.
#         It is under CC BY 4.0, and docs/credits.md has its notice in DB-IP's words. It is fetched
#         again when a new month's release is out.
# The first run of each needs the internet. Prints the file's path.
# usage: geo-db.sh test|dbip
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"

test_commit=1b0113ab55f0428c00fe30b9709742ac52f4e9cc
test_sha256=1394af009121820d43b620fea19fc4b6f09141698091c00f70f225a982389035

case "${1:-}" in
  test)
    file="$root/target/lab-cache/GeoIP2-City-Test.mmdb"
    mkdir -p "$(dirname "$file")"
    if [ ! -s "$file" ]; then
      curl -sSfL -o "$file.part" "https://raw.githubusercontent.com/maxmind/MaxMind-DB/$test_commit/test-data/GeoIP2-City-Test.mmdb"
      mv "$file.part" "$file"
    fi
    got="$(sha256sum "$file" | cut -d' ' -f1)"
    if [ "$got" != "$test_sha256" ]; then
      rm -f "$file"
      echo "geo-db.sh: refused $file: its SHA-256 is $got, not the pinned $test_sha256. It was removed." >&2
      exit 1
    fi
    echo "$file" ;;
  dbip)
    dir="$root/lab/runs/server/geo"; file="$dir/dbip-city-lite.mmdb"
    mkdir -p "$dir"
    # A month's release is out on its first day. Until it is, last month's is the newest.
    for month in "$(date -u +%Y-%m)" "$(date -u -d "$(date -u +%Y-%m-01) -1 day" +%Y-%m)"; do
      if [ -s "$file" ] && [ "$(cat "$dir/month" 2>/dev/null)" = "$month" ]; then echo "$file"; exit 0; fi
      url="https://download.db-ip.com/free/dbip-city-lite-$month.mmdb.gz"
      if curl -sSfL -o "$dir/download.gz" "$url"; then
        gunzip -c "$dir/download.gz" > "$file.part"
        mv "$file.part" "$file"; rm -f "$dir/download.gz"
        echo "$month" > "$dir/month"
        echo "$file"; exit 0
      fi
      rm -f "$dir/download.gz"
    done
    echo "geo-db.sh: DB-IP's IP to City Lite could not be fetched from https://download.db-ip.com/free/ for this month or the last" >&2
    exit 1 ;;
  *) echo "usage: geo-db.sh test|dbip" >&2; exit 2 ;;
esac
