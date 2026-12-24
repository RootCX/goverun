#!/usr/bin/env bash
# Exercise the packaged CLI from a clean directory, with no checkout on the CLI path.
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
archive=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
state=$(mktemp -d)
export GOVERUN_TEST_FIXTURES=1
export GOVERUN_HOME="$state/home" GOVERUN_PROJECT="gvrtest$(openssl rand -hex 6)"
export npm_config_cache="$state/cache" npm_config_audit=false npm_config_fund=false
export PATH="$state/bin/bin:$PATH"
cleanup() {
  local outcome=$?
  if [[ -d "$GOVERUN_HOME/.goverun" ]]; then
    local config=(-f "$state/bin/lib/node_modules/goverun/runtime/compose.yaml") path
    for path in "$GOVERUN_HOME"/.goverun/*/app.yaml; do
      if [[ -f "$path" ]]; then config+=(-f "$path"); fi
    done
    docker compose -p "$GOVERUN_PROJECT" "${config[@]}" down -v
  fi
  python3 -c 'import shutil,sys;shutil.rmtree(sys.argv[1])' "$state"
  exit "$outcome"
}
trap cleanup EXIT
cd "$state"
npm install --global --prefix "$state/bin" --ignore-scripts --offline "$archive"
goverun --version
for file in Dockerfile .dockerignore server.mjs; do
  cmp "$repo/examples/hello/$file" "$state/bin/lib/node_modules/goverun/templates/hello/$file"
done
test -s "$state/bin/lib/node_modules/goverun/skills/goverun/SKILL.md"
test -s "$state/bin/lib/node_modules/goverun/skills/goverun/references/assistants.md"
goverun operator bootstrap --help >/dev/null
goverun operator recover --help >/dev/null
goverun operator --help >/dev/null
npx -y --offline --package="$archive" goverun init tasks | sed 's/#.*/#redacted/'
test -s tasks/package-lock.json
test -s tasks/.dockerignore
cp -R "$repo/tests/distribution/portal" .
cp -R portal Job-Tracker
(cd Job-Tracker && goverun check --trial --app portal)
test ! -e "$GOVERUN_HOME/.goverun/job_tracker"
(cd portal && goverun check --trial)
test ! -e "$GOVERUN_HOME/.goverun/portal"
(cd portal && goverun deploy) | sed 's/#.*/#redacted/'
goverun ps --json | node -e 'const apps=JSON.parse(require("fs").readFileSync(0))
  for (const id of ["portal","tasks"]) require("node:assert").ok(apps.some(a=>a.app===id && a.status==="running"))'
(cd portal && goverun describe --json) | node -e 'const app=JSON.parse(require("fs").readFileSync(0))
  require("node:assert").ok(app.registered && !app.components.connector && !app.tables.length)'
goverun access portal --user dev --json | node -e 'const result=JSON.parse(require("fs").readFileSync(0))
  require("node:assert").ok(result.users[0].invoke && !result.needsLink)'
test ! -e "$GOVERUN_HOME/.goverun/portal/password"
if grep -q DATABASE_URL "$GOVERUN_HOME/.goverun/portal/app.yaml"; then exit 1;fi
goverun stop
goverun up
(cd tasks && goverun deploy) | sed 's/#.*/#redacted/'
export NODE_PATH="$repo/tests/web/node_modules" GOVERUN_CLI="$(command -v goverun)"
cp -R "$repo/tests/web/fixture" probe
(cd probe && goverun deploy) | sed 's/#.*/#redacted/'
export COMPOSE_PROJECT_NAME="$GOVERUN_PROJECT"
export COMPOSE_FILE="$state/bin/lib/node_modules/goverun/runtime/compose.yaml"
for file in "$GOVERUN_HOME"/.goverun/*/app.yaml; do COMPOSE_FILE+=":$file"; done
docker compose exec -T web-probe python3 - < "$repo/tests/web/isolation.py"
node "$repo/tests/web/transport.cjs"
node "$repo/tests/web/load.cjs"
node "$repo/tests/web/browser.cjs"
goverun audit portal >/dev/null
