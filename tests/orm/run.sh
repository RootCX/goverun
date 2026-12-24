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
export GOVERUN_TEST_FIXTURES=1
export GOVERUN_HOME="$root/home" GOVERUN_PROJECT="$project" COMPOSE_PROJECT_NAME="$project"
export npm_config_cache="$root/cache" npm_config_audit=false npm_config_fund=false
unset GOVERUN_DEV_DATABASE_URL COMPOSE_FILE GOVERUN_TOKEN
REAL_DOCKER=$(command -v docker)
TEST_PORTS="$GOVERUN_HOME/.goverun/test_config/app.yaml"
export PATH="$root/bin/bin:$PATH"
config="$root/bin/lib/node_modules/goverun/runtime/compose.yaml"
dev="$project-dev"
apps=(claims procurement support inventory shop)
compose_files() {
  export COMPOSE_FILE="$config"
  for f in "$GOVERUN_HOME"/.goverun/*/app.yaml; do
    if [[ -f "$f" ]]; then COMPOSE_FILE+=":$f"; fi
  done
}
cleanup() {
  local result=$?
  set +e
  compose_files
  "$REAL_DOCKER" rm -fv "$project-recipient" >/dev/null 2>&1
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
# All Goverun invocations must work without the host's PostgreSQL tools.
ln -s "$(command -v node)" "$root/bin/bin/node"
ln -s "$REAL_DOCKER" "$root/bin/bin/docker"
goverun() { PATH="$root/bin/bin" "$root/bin/bin/goverun" "$@"; }
# Change host port bindings only. Preserve the virtual host that cookies use.
mkdir -m 755 policies
mkdir fixture
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj '/CN=recipient' \
  -addext "subjectAltName=DNS:recipient" -keyout fixture/recipient.key -out fixture/ca.pem 2>/dev/null
cp "$here/receiver.py" fixture/
cp fixture/ca.pem policies/
chmod 644 policies/ca.pem
export TEST_ACTIONS="$root/policies"
mkdir -p "$(dirname "$TEST_PORTS")"
cat > "$TEST_PORTS" <<YAML
services:
  core:
    volumes: ["$TEST_ACTIONS:/actions:ro"]
    environment: {GOVERUN_ACTIONS_FILE: /actions/actions.json, SSL_CERT_FILE: /actions/ca.pem}
    ports: !override ["127.0.0.1::9100","127.0.0.1::9101"]
YAML
# Keep test networks small on hosts that already run other Compose projects.
subnet=$((RANDOM % 240 + 10))
index=0
echo 'networks:' >> "$TEST_PORTS"
for net in default database "${apps[@]/#/net-}"; do
  printf '  %s:\n    ipam: {config: [{subnet: "10.%d.%d.0/24"}]}\n' "$net" "$subnet" "$index" >> "$TEST_PORTS"
  index=$((index+1))
done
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
    claims|shop) args=(python3 -B /app.py migrate) ;;
    procurement) args=(node node_modules/prisma/build/index.js db push --skip-generate) ;;
    *) args=(migrate) ;;
  esac
  DATABASE_URL="postgresql://postgres:$POSTGRES_PASSWORD@127.0.0.1:5432/postgres" \
    docker run --rm --network="container:$dev" -e DATABASE_URL "$project-dev-$app" "${args[@]}"
  (cd "$app"
    GOVERUN_DEV_DATABASE_URL="postgresql://postgres:$POSTGRES_PASSWORD@127.0.0.1:$port/postgres" \
      goverun inspect --link --schema "$app"
    if [[ "$app" == shop ]]; then node policy.cjs; else node "$here/policy.cjs"; fi
  )
done
# The development container has no TLS. Required TLS must fail before
# inspection, even when the credentials work over the local connection.
reject_inspection() {
  if (cd claims && GOVERUN_DEV_DATABASE_URL="postgresql://postgres:$POSTGRES_PASSWORD@$1:$port/postgres$2" \
    goverun inspect --catalog) >failure 2>&1; then
    echo 'Expected inspection to reject this connection' >&2
    exit 1
  fi
  grep -q 'Could not inspect' failure
  if grep -Fq "$POSTGRES_PASSWORD" failure; then exit 1; fi
}
reject_inspection 127.0.0.1 '?sslmode=require'
echo 'Refused plaintext inspection with required TLS'
export -n POSTGRES_PASSWORD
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
goverun seed --app shop shop/products.json
goverun seed --app shop shop/users.json
node "$here/load.cjs"
# Exercise the packaged connector from an app container, without a user ticket.
docker compose exec -T web-claims python3 -B - <<'PYTHON'
import os
import psycopg2
from contextlib import closing

def connect(options):
    return psycopg2.connect(os.environ["DATABASE_URL"], options=options, connect_timeout=5)

for options in ("-c extra_float_digits=3", "-c extra_float_digits=-2", ""):
    with closing(connect(options)) as db, db.cursor() as cur:
        cur.execute("SELECT current_setting('extra_float_digits'), count(*) FROM claims.expenses")
        assert cur.fetchone() == ("1", 0), "startup setting or unbound access leaked"
try:
    connect("-c extra_float_digits=3 -c goverun.unknown=1").close()
except psycopg2.OperationalError as error:
    assert "unsupported startup parameter" in str(error), "unexpected connection failure"
else:
    raise AssertionError("an unrelated startup parameter was accepted")
print("SQL startup verified server float format, unbound reads and rejection of unknown settings")
PYTHON
node "$here/shop/load.cjs"
# Add one restricted table to the existing shop after its first rollout.
development -c 'CREATE TABLE shop.statements(id serial PRIMARY KEY, balance integer NOT NULL)'
node -e 'const p=require("./shop/governance.json")
p.tables.statements={scope:"mapped",owner:"id",protectedRead:true,select:["balance"],insert:[],update:[],delete:false}
require("node:fs").writeFileSync("shop/governance.json", JSON.stringify(p))'
deploy shop
printf '%s' '{"table":"statements","rows":[{"id":1,"balance":17},{"id":42,"balance":89}]}' > statements.json
goverun seed --app shop statements.json
docker run -d --name "$project-recipient" --network "${project}_default" --network-alias recipient \
  --user 0 -v "$root/fixture:/fixture:ro" "$project-dev-shop" python3 -B /fixture/receiver.py >/dev/null
TEST_HTTP_PORT=$(docker compose port core 9101 | cut -d: -f2)
export TEST_CORE_PORT=$(docker compose port core 9100 | cut -d: -f2)
node "$here/actions.cjs"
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
goverun audit claims --raw | grep '^Schema' | head -3

# Enable TLS on the disposable source only after testing local non-TLS links.
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj '/CN=dev' \
  -addext "subjectAltName=IP:127.0.0.1" -keyout server.key -out server.crt 2>/dev/null
docker cp server.key "$dev:/tmp/server.key"
docker cp server.crt "$dev:/tmp/server.crt"
docker exec "$dev" chown postgres:postgres /tmp/server.key /tmp/server.crt
docker exec "$dev" chmod 600 /tmp/server.key
development <<'SQL'
ALTER SYSTEM SET ssl_key_file = '/tmp/server.key';
ALTER SYSTEM SET ssl_cert_file = '/tmp/server.crt';
ALTER SYSTEM SET ssl = on;
SELECT pg_reload_conf();
SQL
for i in {1..20}; do
  if [[ "$(development -c 'SHOW ssl')" == on ]]; then break; fi
  sleep 1
done
# A private CA must be trusted explicitly and must match the requested host.
reject_inspection 127.0.0.1 ''
reject_inspection localhost '?sslmode=verify-full&sslrootcert=../server.crt'
(cd claims && GOVERUN_DEV_DATABASE_URL="postgresql://postgres:$POSTGRES_PASSWORD@127.0.0.1:$port/postgres?sslmode=verify-full&sslrootcert=../server.crt" \
  goverun inspect --catalog) >catalog
grep -q '^expenses ' catalog
echo 'Verified TLS, rejected unknown CA and wrong hostname'
