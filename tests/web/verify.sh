#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
[[ "${COMPOSE_PROJECT_NAME:-}" =~ ^gvrtest[a-z0-9_-]*$ && ! -d .goverun && ! -e apps/probe && ! -e apps/tasks ]] || {
  echo "Use a fresh checkout with COMPOSE_PROJECT_NAME=gvrtest and free ports 9100 and 9101." >&2
  exit 1
}
export GOVERUN_TEST_FIXTURES=1
./goverun up
./goverun create tasks
./goverun deploy tasks | sed 's/#.*/#redacted/'
cp -R tests/web/fixture apps/probe
./goverun deploy probe | sed 's/#.*/#redacted/'
docker compose -f compose.yaml -f .goverun/probe/app.yaml -f .goverun/tasks/app.yaml \
  exec -T web-probe python3 - < tests/web/isolation.py
node tests/web/transport.cjs
node tests/web/load.cjs
# Keep the server running. A Server Action must still acquire SQL after a burst of SSR reads.
node tests/web/browser.cjs
