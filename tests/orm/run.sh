#!/usr/bin/env bash
# Run only disposable local Compose projects. No Kubernetes or registry writes.
set -euo pipefail
umask 077
endpoint=${DOCKER_HOST:-$(docker context inspect --format '{{.Endpoints.docker.Host}}')}
case "$endpoint" in unix://*) ;; *) echo "Use a local Docker socket" >&2; exit 1 ;; esac
export DOCKER_HOST="$endpoint"
unset DOCKER_CONTEXT
here=$(cd "$(dirname "$0")" && pwd)
package=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
project="gvrtest$(openssl rand -hex 6)"
root=$(mktemp -d)
export GOVERUN_HOME="$root/home" GOVERUN_PROJECT="$project" COMPOSE_PROJECT_NAME="$project"
export npm_config_cache="$root/cache" npm_config_audit=false npm_config_fund=false
unset GOVERUN_DEV_DATABASE_URL COMPOSE_FILE GOVERUN_TOKEN
REAL_DOCKER=$(command -v docker)
export REAL_DOCKER TEST_PORTS="$root/ports.yaml"
export PATH="$root/bin/bin:$PATH"
config="$root/bin/lib/node_modules/goverun/runtime/compose.yaml"
dev="$project-dev"
apps=(claims procurement support inventory)
compose_files() {
  export COMPOSE_FILE="$config:$TEST_PORTS"
  for f in "$GOVERUN_HOME"/.goverun/*/app.yaml; do
    if [[ -f "$f" ]]; then COMPOSE_FILE+=":$f"; fi
  done
}
cleanup() {
  local result=$?
  set +e
  compose_files
  if [[ -f "$config" ]]; then "$REAL_DOCKER" compose -p "$project" down -v --remove-orphans >/dev/null 2>&1; fi
  "$REAL_DOCKER" rm -f -v "$dev" >/dev/null 2>&1
  for app in "${apps[@]}"; do
    "$REAL_DOCKER" image rm "$project-dev-$app" "$project-app-$app:local" >/dev/null 2>&1
  done
  python3 -c 'import shutil,sys;shutil.rmtree(sys.argv[1])' "$root"
  exit "$result"
}
trap cleanup EXIT
cd "$root"
npm install --global --prefix "$root/bin" --ignore-scripts --offline "$package"
# Change host port bindings only. Preserve the virtual host that cookies use.
cat > ports.yaml <<'YAML'
services:
  core:
    ports: !override ["127.0.0.1::9100","127.0.0.1::9101"]
YAML
cat > bin/bin/docker <<'SH'
#!/bin/bash
set -eu
if [[ "$1" == compose && "${2:-}" == -f && "$COMPOSE_PROJECT_NAME" == gvrtest* ]]; then
  shift
  files=()
  while [[ "$1" == -f ]]; do files+=(-f "$2"); shift 2; done
  exec "$REAL_DOCKER" compose "${files[@]}" -f "$TEST_PORTS" "$@"
fi
exec "$REAL_DOCKER" "$@"
SH
chmod +x bin/bin/docker
POSTGRES_PASSWORD=$(openssl rand -hex 18)
export POSTGRES_PASSWORD
docker run -d --name "$dev" -p 127.0.0.1::5432 -e POSTGRES_PASSWORD postgres:16 >/dev/null
port=$(docker port "$dev" 5432/tcp | cut -d: -f2)
for i in {1..60}; do
  if docker exec "$dev" pg_isready -h 127.0.0.1 -U postgres >/dev/null; then break; fi
  sleep 1
done
development() {
  docker exec -i "$dev" psql -XqAt -U postgres -v ON_ERROR_STOP=1 "$@"
}
for app in "${apps[@]}"; do
  cp -Rp "$here/$app" .
  development -c "CREATE SCHEMA $app"
  docker build -q -t "$project-dev-$app" "$app" >/dev/null
  case "$app" in
    claims) args=(python3 -B /app.py migrate) ;;
    procurement) args=(node node_modules/prisma/build/index.js db push --skip-generate) ;;
    *) args=(migrate) ;;
  esac
  DATABASE_URL="postgresql://postgres:$POSTGRES_PASSWORD@127.0.0.1:5432/postgres" \
    docker run --rm --network="container:$dev" -e DATABASE_URL "$project-dev-$app" "${args[@]}"
  (cd "$app"
    GOVERUN_DEV_DATABASE_URL="postgresql://postgres:$POSTGRES_PASSWORD@127.0.0.1:$port/postgres" \
      goverun inspect --link --schema "$app"
    node "$here/policy.cjs"
  )
done
unset POSTGRES_PASSWORD
development <<'SQL'
INSERT INTO claims.expenses(owner_id,reference) VALUES (gen_random_uuid(),'development-only');
SQL
refuse() {
  if (cd claims && goverun deploy) >failure 2>&1 || ! grep -Eq "$1" failure; then
    sed 's/#.*/#redacted/' failure; exit 1
  fi
  echo "Refused $2"
}
development -c 'CREATE UNIQUE INDEX unsafe ON claims.expenses(reference)'
refuse 'unique keys must include' 'global uniqueness'
development -c "DROP INDEX claims.unsafe; ALTER TABLE claims.expenses ADD COLUMN generated text GENERATED ALWAYS AS (upper(reference)) STORED"
refuse 'requires review' 'generated expression'
development -c "ALTER TABLE claims.expenses DROP COLUMN generated; ALTER TABLE claims.receipts ADD CONSTRAINT dangerous FOREIGN KEY(expense_id) REFERENCES claims.expenses(id) ON DELETE CASCADE"
refuse 'requires review' 'cascade'
development -c "ALTER TABLE claims.receipts DROP CONSTRAINT dangerous"
deploy() { (cd "$1" && goverun deploy) | sed 's/#.*/#redacted/'; }
for app in "${apps[@]}"; do deploy "$app"; done
compose_files
TEST_HTTP_PORT=$(docker compose port core 9101 | cut -d: -f2)
export TEST_HTTP_PORT
docker compose ps --format '{{.Service}} {{.State}}'
node "$here/load.cjs"
before=$(docker compose ps -q web-claims)
other=$(docker compose ps -q web-support)
development -c "ALTER TABLE claims.expenses ADD COLUMN unpublished text; UPDATE claims.expenses SET unpublished='dev-data'"
deploy claims
after=$(docker compose ps -q web-claims)
[[ -n "$before" && -n "$after" && "$before" != "$after" ]]
[[ -n "$other" && "$other" == "$(docker compose ps -q web-support)" ]]
echo "Only the redeployed app renewed its connection pool"
TEST_HTTP_PORT=$(docker compose port core 9101 | cut -d: -f2)
export TEST_HTTP_PORT
node "$here/load.cjs" evolution
development -c 'ALTER TABLE claims.expenses DROP COLUMN unpublished'
refuse '400|409|destructive|altered column' 'column removal'
node "$here/load.cjs" closed
development -c 'ALTER TABLE claims.expenses ADD COLUMN unpublished text'
deploy claims
TEST_HTTP_PORT=$(docker compose port core 9101 | cut -d: -f2)
export TEST_HTTP_PORT
node "$here/load.cjs" restored
goverun audit claims | grep '^Schema' | head -3
