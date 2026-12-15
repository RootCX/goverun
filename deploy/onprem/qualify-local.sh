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
if [[ -z "${ROOTCX_TEST_CLI:-}" ]]; then cargo build --locked -p rootcx-cli --bin rootcx; fi
docker build --provenance=false -t rootcx-onprem-core:qualification-6 .
docker build --provenance=false -t rootcx-sql-connector:qualification-1 deploy/onprem/connector
images=(rootcx-onprem-core:qualification-6 rootcx-sql-connector:qualification-1)
for app in expenses procurement support review-agent; do
  tag="rootcx-$app:qualification-2"
  if [[ "$app" == review-agent ]]; then tag=rootcx-review-agent:poc; fi
  docker build --provenance=false -t "$tag" "examples/onprem-governance/apps/$app"
  images+=("$tag")
done
docker build --provenance=false -t rootcx-travel:qualification-1 deploy/onprem/tests/travel
images+=(rootcx-travel:qualification-1)
kind load docker-image "${images[@]}" --name "$name"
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
python3 -B deploy/onprem/tests/report.py "$state" "$out"
