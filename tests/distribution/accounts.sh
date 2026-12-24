#!/usr/bin/env bash
# Start a disposable installation on a local Docker host, never an existing profile.
set -euo pipefail
umask 077
endpoint=${DOCKER_HOST:-$(docker context inspect --format '{{.Endpoints.docker.Host}}')}
[[ "$endpoint" == unix://* ]] || exit 2
export DOCKER_HOST="$endpoint"
unset DOCKER_CONTEXT COMPOSE_FILE COMPOSE_PROJECT_NAME GOVERUN_TOKEN GOVERUN_SERVER GOVERUN_TEST_FIXTURES
here=$(cd "$(dirname "$0")" && pwd)
archive=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
state=$(mktemp -d)
export GOVERUN_HOME="$state/home" GOVERUN_PROJECT="gvnative$(node -p "require('node:crypto').randomBytes(4).toString('hex')")"
export npm_config_cache="$state/cache" PATH="$state/bin/bin:$PATH"
config="$state/bin/lib/node_modules/goverun/runtime/compose.yaml"
cleanup() {
  local status=$?
  if [[ -f "$config" && -d "$GOVERUN_HOME/.goverun" ]]; then
    files=(-f "$config")
    for path in "$GOVERUN_HOME"/.goverun/*/app.yaml; do
      if [[ -f "$path" ]]; then files+=(-f "$path"); fi
    done
    docker compose -p "$GOVERUN_PROJECT" "${files[@]}" down -v --remove-orphans || status=1
  fi
  for app in portal probe expenses; do
    if docker image inspect "$GOVERUN_PROJECT-app-$app:local" >/dev/null 2>&1; then
      docker image rm --no-prune "$GOVERUN_PROJECT-app-$app:local" >/dev/null || status=1
    fi
  done
  python3 -c 'import shutil,sys;shutil.rmtree(sys.argv[1])' "$state"
  exit "$status"
}
trap cleanup EXIT
cd "$state"
npm install --global --prefix "$state/bin" --ignore-scripts --offline --no-audit --no-fund "$archive"
if [[ "${GOVERUN_TEST_NO_WEB:-0}" == 1 ]]; then
  # Exercise the supported Core-only profile on this disposable install.
  grep -q '^ *GOVERUN_WEB_DOMAIN:' "$config"
  sed '/^ *GOVERUN_WEB_DOMAIN:/d' "$config" > "$state/no-web.yaml"
  cp "$state/no-web.yaml" "$config"
fi
cp -Rp "$here/portal" .
chmod 644 portal/server.mjs
cp -Rp "$here/../web/fixture" probe
chmod 644 probe/server.py
ports=$(node --input-type=module -e '
  import {createServer} from "node:net"
  const servers=[createServer(),createServer()]
  await Promise.all(servers.map(s=>new Promise(r=>s.listen(0,"127.0.0.1",r))))
  console.log(servers.map(s=>s.address().port).join(" "))
  servers.forEach(s=>s.close())')
read -r GOVERUN_CORE_PORT GOVERUN_WEB_PORT <<< "$ports"
export GOVERUN_CORE_PORT GOVERUN_WEB_PORT
if [[ "${GOVERUN_TEST_PASSKEYS:-0}" == 1 ]]; then
  node "$here/../web/passkeys.cjs"
else
  # Exercise the installed CLI with only Node and Docker on its search path.
  ln -s "$(command -v node)" "$state/bin/bin/node"
  ln -s "$(command -v docker)" "$state/bin/bin/docker"
  PATH="$state/bin/bin" node "$here/accounts.mjs"
fi
