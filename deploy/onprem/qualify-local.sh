#!/usr/bin/env bash
set -euo pipefail
umask 077
root=$(cd "$(dirname "$0")/../.." && pwd)
out=${1:?Usage: qualify-local.sh NEW_REPORT.json}
case "$out" in /*) ;; *) out="$PWD/$out";; esac
[[ ! -e "$out" ]] || { echo "Choose a new report path" >&2; exit 2; }
cd "$root"
ROOTCX_QUALIFICATION_REVISION=$(git rev-parse HEAD 2>/dev/null || echo unversioned)
export ROOTCX_QUALIFICATION_REVISION
endpoint=${DOCKER_HOST:-$(docker context inspect --format '{{.Endpoints.docker.Host}}')}
case "$endpoint" in unix://*) ;; *) echo "A local Docker socket is required" >&2; exit 1;; esac
export KIND_EXPERIMENTAL_PROVIDER=docker
state=$(mktemp -d)
export ROOTCX_TEST_IMAGES="$state/images.json"
name="rootcx-poc-$(openssl rand -hex 6)"
printf '%s\n' "$name" > "$state/name"
export KUBECONFIG="$state/kubeconfig"
cleanup() {
  outcome=$?
  if [[ "$outcome" != 0 && "${ROOTCX_KEEP_FAILED:-0}" == 1 ]]; then
    echo "Failed qualification retained in private directory $state (cluster $name)" >&2
    return
  fi
  if [[ -f "$KUBECONFIG" ]]; then kind delete cluster --name "$name" --kubeconfig "$KUBECONFIG"; fi
  python3 -c 'import shutil,sys;shutil.rmtree(sys.argv[1])' "$state"
}
trap cleanup EXIT
kind create cluster --name "$name" --kubeconfig "$KUBECONFIG" --image kindest/node:v1.36.1@sha256:3489c7674813ba5d8b1a9977baea8a6e553784dab7b84759d1014dbd78f7ebd5 --wait 120s
helm package deploy/onprem/chart deploy/onprem/workload -d "$state"
if [[ -z "${ROOTCX_TEST_CLI:-}" ]]; then
  cargo build --locked -p rootcx-cli --bin rootcx
  export ROOTCX_TEST_CLI="${CARGO_TARGET_DIR:-$root/target}/debug/rootcx"
fi
if [[ -z "${GOVERUN_TEST_CLI:-}" ]]; then
  cargo build --locked -p goverun-cli --bin goverun
  GOVERUN_TEST_CLI="$(cargo metadata --locked --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')/debug/goverun"
  export GOVERUN_TEST_CLI
fi
"$GOVERUN_TEST_CLI" --version
images=()
staged=()
build() {
  local unique="$1-$name"
  docker build --provenance=false -t "$unique" "$2"
  images+=("$1")
  staged+=("$unique")
}
build rootcx-onprem-core:qualification-6 .
build rootcx-sql-connector:qualification-1 deploy/onprem/connector
for app in expenses procurement support; do
  build "rootcx-$app:qualification-2" "examples/onprem-governance/apps/$app"
done
build rootcx-review-agent:poc examples/onprem-governance/apps/review-agent
build rootcx-travel:qualification-1 deploy/onprem/tests/travel
kind load docker-image "${staged[@]}" --name "$name"
for tag in "${images[@]}"; do
  docker exec "$name-control-plane" ctr -n k8s.io images tag --force \
    "docker.io/library/$tag-$name" "docker.io/library/$tag"
done
docker image rm --no-prune "${staged[@]}" >/dev/null
python3 -B deploy/onprem/tests/images.py "$state" "${images[@]}"
for tenant in rootcx-poc-a rootcx-poc-b; do
  for step in initialize demos agents; do python3 -B deploy/onprem/tests/profile.py "$step" "$state" "$tenant"; done
done
if [[ "${ROOTCX_POOL_BENCHMARK:-0}" == 1 ]]; then
  python3 -B deploy/onprem/tests/pool_benchmark.py "$state" "$out"
  exit 0
fi
for step in load framework direct fourth rotation recovery upgrade; do
  python3 -B deploy/onprem/tests/qualify.py "$step" "$state"
done
python3 -B deploy/onprem/tests/console.py "$state"
python3 -B deploy/onprem/tests/report.py "$state" "$out"
