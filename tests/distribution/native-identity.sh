#!/usr/bin/env bash
# The application, database and issuer are disposable. No external IdP is used.
set -euo pipefail
umask 077
if (( $# > 1 )); then echo 'Provide at most one candidate binary.' >&2; exit 2; fi
if (( $# )); then
  candidate="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
  [[ -f "$candidate" && -x "$candidate" ]] || { echo 'Provide a native executable.' >&2; exit 2; }
  export GOVERUN_TEST_BINARY="$candidate"
fi
cd "$(dirname "$0")/../.."
if [[ -n ${DOCKER_CONTEXT:-} || -z ${DOCKER_HOST:-} ]]; then
  DOCKER_HOST=$(docker context inspect --format '{{.Endpoints.docker.Host}}')
fi
[[ "$DOCKER_HOST" == unix:///* ]] || exit 2
export DOCKER_HOST
unset DOCKER_CONTEXT COMPOSE_FILE COMPOSE_PROJECT_NAME COMPOSE_PROFILES GOVERUN_TOKEN GOVERUN_SERVER
export COMPOSE_DISABLE_ENV_FILE=1
state=$(mktemp -d)
project="goverun-id-$(openssl rand -hex 6)"
compose() { docker compose -p "$project" -f "$PWD/compose.yaml" -f "$state/identity.yaml" "$@"; }
cleanup() {
  local status=$?
  if [[ -f "$state/identity.yaml" ]]; then
    compose down -v >/dev/null 2>&1 || status=1
    rm -f "$state/identity.yaml"
  fi
  rmdir "$state"
  exit "$status"
}
trap cleanup EXIT
TEST_CLIENT_SECRET=$(openssl rand -hex 24)
export TEST_CLIENT_SECRET TEST_SUBNET=$((RANDOM % 240 + 10))
cat > "$state/identity.yaml" <<'YAML'
services:
  identity:
    image: ${GOVERUN_TEST_ISSUER_IMAGE:-goverun-test-identity:local}
    pull_policy: never
    ports: ["127.0.0.1::9340"]
    environment: {TEST_CLIENT_SECRET: "${TEST_CLIENT_SECRET}"}
  core:
    image: ${GOVERUN_BUILD_CORE_IMAGE:-goverun-core:local}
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
issuer=$(compose port identity 9340)
core=$(compose port core 9100)
[[ $issuer =~ ^127\.0\.0\.1:[0-9]+$ && $core =~ ^127\.0\.0\.1:[0-9]+$ ]]
curl --noproxy '*' -fsS --max-time 3 --retry 10 --retry-connrefused --retry-delay 1 \
  "http://$issuer/.well-known/openid-configuration" >/dev/null
GOVERUN_TEST_CORE="$core" GOVERUN_TEST_ISSUER="$issuer" \
  cargo test --locked -p goverun-cli --test identity -- --ignored
compose exec -T postgres sh -ec 'PGPASSWORD="$POSTGRES_PASSWORD" exec psql -h postgres -XqAt -U goverun -d goverun -v ON_ERROR_STOP=1' < tests/orm/evidence.sql | tail -1
