#!/usr/bin/env bash
# Run a fresh Core and a synthetic OIDC provider only on a local Docker host.
set -euo pipefail
umask 077
endpoint=${DOCKER_HOST:-$(docker context inspect --format '{{.Endpoints.docker.Host}}')}
[[ "$endpoint" == unix://* ]] || exit 2
export DOCKER_HOST="$endpoint"
unset DOCKER_CONTEXT COMPOSE_FILE GOVERUN_TOKEN
here=$(cd "$(dirname "$0")" && pwd)
archive=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
state=$(mktemp -d)
export GOVERUN_HOME="$state/home" npm_config_cache="$state/cache" PATH="$state/bin/bin:$PATH"
config="$state/bin/lib/node_modules/goverun/runtime/compose.yaml"
project="goverun-id-$(openssl rand -hex 6)"
compose() { docker compose -p "$project" -f "$config" -f "$state/identity.yaml" "$@"; }
cleanup() {
  local status=$?
  if [[ -f "$state/identity.yaml" ]]; then compose down -v >/dev/null 2>&1 || true; fi
  python3 -c 'import shutil,sys;shutil.rmtree(sys.argv[1])' "$state"
  exit "$status"
}
trap cleanup EXIT
cd "$state"
npm install --global --prefix "$state/bin" --ignore-scripts --offline "$archive"
export TEST_CORE=$(node -e 'console.log(require("fs").readFileSync(process.argv[1],"utf8").match(/core:\s+image: (\S+)/)[1])' "$config")
export TEST_SUBNET=$((RANDOM % 240 + 10)) TEST_ISSUER="$here/issuer.mjs"
export TEST_CLIENT_SECRET=$(openssl rand -hex 24)
cat > identity.yaml <<'YAML'
services:
  identity:
    image: ${TEST_CORE}
    pull_policy: never
    entrypoint: ["/opt/rootcx/resources/bun", "/issuer.mjs"]
    volumes: ["${TEST_ISSUER}:/issuer.mjs:ro"]
    ports: ["127.0.0.1::9340"]
    environment: {TEST_CLIENT_SECRET: "${TEST_CLIENT_SECRET}"}
  core:
    ports: !override ["127.0.0.1::9100"]
    environment:
      GOVERUN_LOCAL_IMPORT: "0"
      ROOTCX_OIDC_ISSUER: "http://identity:9340"
      ROOTCX_OIDC_CLIENT_ID: "trial"
      ROOTCX_OIDC_CLIENT_SECRET: "${TEST_CLIENT_SECRET}"
      ROOTCX_OIDC_BOOTSTRAP_SUB: "director"
      ROOTCX_PUBLIC_URL: "http://control:9100"
networks:
  default:
    ipam: {config: [{subnet: "10.${TEST_SUBNET}.51.0/24"}]}
  database:
    ipam: {config: [{subnet: "10.${TEST_SUBNET}.52.0/24"}]}
YAML
compose up --wait --no-build --quiet-pull
node "$here/identity.mjs" "http://$(compose port core 9100)" "http://$(compose port identity 9340)"
compose exec -T postgres sh -ec 'PGPASSWORD="$POSTGRES_PASSWORD" exec psql -h postgres -XqAt -U goverun -d goverun -v ON_ERROR_STOP=1' < "$here/../orm/evidence.sql" | tail -1
