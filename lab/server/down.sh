#!/usr/bin/env bash
# Stops the two database containers. Their data stays under lab/runs/server unless up.sh --wipe is used.
set -euo pipefail
docker rm -f infr-server-clickhouse infr-server-postgres >/dev/null 2>&1 || true
echo "databases down"
