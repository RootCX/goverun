#!/usr/bin/env bash
# End-to-end qualification on an isolated local Docker-backed kind cluster.
set -euo pipefail
umask 077
out=${1:?Usage: qualify-enterprise.sh NEW_EVIDENCE_DIRECTORY [--orm]}
[[ $# == 1 || ( $# == 2 && "$2" == --orm ) ]] || exit 2
mode=${2:-full}
duration=${GOVERUN_SOAK_SECONDS:-300}
[[ "$duration" =~ ^[1-9][0-9]{2}$ && "$duration" -ge 300 && "$duration" -le 900 ]] || {
  echo "Choose a duration between 300 and 900 seconds" >&2
  exit 2
}
mkdir "$out"
out=$(cd "$out" && pwd)
cd "$(dirname "$0")/../.."
unset PYTHONOPTIMIZE
export GP="$PWD" PYTHONDONTWRITEBYTECODE=1 ROOTCX_NO_UPDATE_CHECK=1
export PYTHONPATH="$PWD/deploy/onprem/tests:$PWD/examples/onprem-governance"
tests="$PWD/deploy/onprem/tests/enterprise"
endpoint=${DOCKER_HOST:-$(docker context inspect --format '{{.Endpoints.docker.Host}}')}
case "$endpoint" in unix://*) ;; *) echo "Local Docker is required" >&2; exit 1 ;; esac
export KIND_EXPERIMENTAL_PROVIDER=docker DOCKER_HOST="$endpoint"
unset DOCKER_CONTEXT
case "$(docker info --format '{{.Architecture}}')" in
  aarch64|arm64) platform=linux/arm64 ;;
  x86_64|amd64) platform=linux/amd64 ;;
  *) exit 2 ;;
esac
state=$(mktemp -d)
export ROOTCX_TEST_IMAGES="$state/images.json" KUBECONFIG="$state/kubeconfig"
name="rootcx-poc-$(openssl rand -hex 6)"
ctx="kind-$name"
printf '%s\n' "$name" > "$state/name"
cleanup() {
  local result=$?
  docker image rm --no-prune "goverun-claims:development-$name" >/dev/null 2>&1 || true
  if [[ $result != 0 && ${GOVERUN_KEEP_FAILED:-0} == 1 ]]; then
    echo "Local test failed. Private credentials and cluster retained in $state" >&2
    return
  fi
  if [[ -f "$KUBECONFIG" ]]; then kind delete cluster --name "$name" --kubeconfig "$KUBECONFIG"; fi
  python3 -c 'import shutil,sys;shutil.rmtree(sys.argv[1])' "$state"
}
trap cleanup EXIT
gvrkubectl(){ kubectl --kubeconfig "$state/kubeconfig" --context "$ctx" "$@"; }
load_images(){
  local archive="$state/$1.tar" node ref
  shift
  local tagged=()
  for ref in "$@"; do tagged+=("$ref-$name"); done
  docker image save --platform "$platform" -o "$archive" "${tagged[@]}"
  for node in $(kind get nodes --name "$name"); do
    [[ "$node" == "$name-"* ]] || exit 1
    docker exec -i "$node" ctr -n k8s.io images import --platform "$platform" --digests - < "$archive"
    for ref in "$@"; do
      if [[ "$ref" != */* ]]; then ref="docker.io/library/$ref";fi
      docker exec "$node" ctr -n k8s.io images tag --force "$ref-$name" "$ref"
    done
  done
  docker image rm --no-prune "${tagged[@]}" > /dev/null
}
cat > "$state/kind.yaml" <<'YAML'
kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
# Speed up the propagation of rotated fixture credentials on the test nodes.
kubeadmConfigPatches:
  - |
    kind: KubeletConfiguration
    apiVersion: kubelet.config.k8s.io/v1beta1
    syncFrequency: 5s
nodes:
  - role: control-plane
  - role: worker
  - role: worker
  - role: worker
YAML
kind create cluster --config "$state/kind.yaml" --name "$name" --kubeconfig "$KUBECONFIG" \
  --image kindest/node:v1.36.1@sha256:3489c7674813ba5d8b1a9977baea8a6e553784dab7b84759d1014dbd78f7ebd5 --wait 120s
curl -fsSL https://raw.githubusercontent.com/cloudnative-pg/cloudnative-pg/release-1.29/releases/cnpg-1.29.3.yaml -o "$state/operator.yaml"
echo "b6c2afe80d6e2103df28be49f6b72de87a27164081c95b8c2c496bab96b700fc  $state/operator.yaml" | shasum -a 256 -c -
pinned(){
  docker image inspect "$1@$2" > /dev/null 2>&1 || docker pull "$1@$2"
  docker tag "$1@$2" "$3-$name"
}
pinned ghcr.io/cloudnative-pg/cloudnative-pg sha256:cc0594bd9fd8cdd654dfbd91e4cf2c8fc1bfc4e3a09c4a90a2ab4ffc524f1db5 ghcr.io/cloudnative-pg/cloudnative-pg:1.29.3
pinned traefik sha256:31267173a15b4944e797a76ffd9c419707c8d8b32fe5b610f80cd0cfa05f372d traefik:v3.6
load_images operators ghcr.io/cloudnative-pg/cloudnative-pg:1.29.3 traefik:v3.6
sed 's/imagePullPolicy: Always/imagePullPolicy: IfNotPresent/g' "$state/operator.yaml" | gvrkubectl apply --server-side -f -
gvrkubectl -n cnpg-system rollout status deployment/cnpg-controller-manager --timeout=150s
helm package deploy/onprem/chart deploy/onprem/workload -d "$state"
cargo build --locked -p rootcx-cli --bin rootcx
target=$(cargo metadata --locked --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
export ROOTCX_TEST_CLI="$target/debug/rootcx"
if [[ -z "${GOVERUN_TEST_CLI:-}" ]]; then
  cargo build --locked -p goverun-cli --bin goverun
  export GOVERUN_TEST_CLI="$target/debug/goverun"
fi
"$GOVERUN_TEST_CLI" --version
if [[ "$mode" == full ]]; then
  cp tests/web/package*.json "$state/"
  npm ci --prefix "$state" --ignore-scripts --no-audit --no-fund
  export NODE_PATH="$state/node_modules"
  "$state/node_modules/.bin/playwright-core" install chromium
fi
pinned ghcr.io/rootcx/postgresql sha256:0b6588e34adb8ba0b34b87cb9799e0b1c6d56fec6397a8b0fb1a3874dd523c4d goverun-pg:16.14
images=(goverun-pg:16.14)
build(){
  docker build --provenance=false -t "$1-$name" "${@:3}" "$2"
  images+=("$1")
}
build rootcx-onprem-core:qualification-6 .
build rootcx-sql-connector:qualification-1 deploy/onprem/connector
for app in expenses procurement support;do
  build "rootcx-${app}:qualification-2" "examples/onprem-governance/apps/$app"
done
build rootcx-travel:qualification-1 deploy/onprem/tests/travel --build-arg "RUNTIME=rootcx-expenses:qualification-2-$name"
build goverun-claims:qualification examples/orm-expenses
docker tag "goverun-claims:qualification-$name" "goverun-claims:development-$name"
build rootcx-review-agent:poc examples/onprem-governance/apps/review-agent
if [[ "$mode" == full ]]; then
  "$GOVERUN_TEST_CLI" create "$state/tasks" --template next
  build goverun-tasks:qualification "$state/tasks"
fi
load_images workloads "${images[@]}"
run_test(){ python3 -B "$tests/$1" "$state" "${@:2}"; }
run_test images_local.py "${images[@]}"
run_test database.py
for ns in rootcx-poc-a rootcx-poc-b rootcx-poc-restore;do
  gvrkubectl -n "$ns" wait cluster.postgresql.cnpg.io/pg --for=condition=Ready --timeout=4m
done
run_test tenant_setup.py
run_test database_stability.py start
# Catch catalog and import failures before starting unrelated traffic.
if [[ "$mode" == --orm ]]; then
  run_test orm_import.py
  run_test orm_import.py --stress
fi
setup(){
  local step
  for step in demos agents; do python3 -B deploy/onprem/tests/profile.py "$step" "$state" "$1"; done
}
setup rootcx-poc-a &
left=$!
setup rootcx-poc-b &
right=$!
wait "$left"
wait "$right"
if [[ "$mode" == --orm ]]; then
  run_test governance.py
  for file in images orm paired framework-ha delegation orm-import orm-import-stress; do
    cp "$state/$file.json" "$out/"
  done
  python3 -B "$tests/verify_results.py" "$out" --orm | tee "$out/summary.json"
  exit 0
fi
run_test tasks.py
run_test edge.py
run_test web.py
run_test governance.py
run_test lifetime.py
run_test audit_recovery.py
run_test admission.py
run_test soak.py "$duration" &
traffic=$!
run_test agents.py "$((duration-30))" &
agents=$!
wait "$traffic"
wait "$agents"
run_test database_stability.py verify
run_test failover.py core application postgres
run_test governance.py after-failover
run_test revoked.py
run_test orm_import.py
run_test orm_import.py --stress
run_test recovery_target.py
openssl req -x509 -newkey rsa:3072 -nodes -days 1 -subj /CN=Goverun-DR -keyout "$state/dr.key" -out "$state/dr.crt"
ops(){ python3 -B "$GP/deploy/onprem/recovery.py" --kubeconfig "$state/kubeconfig" --context "$ctx" --namespace "$@"; }
ns=rootcx-poc-a
target=rootcx-poc-restore
ops "$ns" metrics --textfile "$state/health.prom"
ops "$ns" audit --certificate "$state/dr.crt" --output "$state/audit.cms" > "$state/export.json"
openssl cms -decrypt -binary -inform DER -in "$state/audit.cms" -recip "$state/dr.crt" -inkey "$state/dr.key" | \
  python3 -B "$tests/audit_check.py" "$state/audit.cms" "$state/export.json" > "$state/audit-check.json"
ops "$ns" backup "$state/snapshot" --certificate "$state/dr.crt" > "$state/receipt.json"
cat "$state/receipt.json"
receipt=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["manifest_sha256"])' "$state/receipt.json")
ops "$target" restore "$state/snapshot" --manifest-sha256 "$receipt" --certificate "$state/dr.crt" --key "$state/dr.key" --tenant-chart "$state"/goverun-[0-9]*.tgz --workload-chart "$state"/goverun-workload-[0-9]*.tgz > "$state/restore.json" 2> "$state/restore.log"
cat "$state/restore.json"
run_test verify_recovery.py
for file in images orm orm-import orm-import-stress paired paired-second revoked lifetime audit-recovery admission framework-ha delegation web-ha "soak-$duration" agent-soak database-stability core-failover application-failover postgres-failover receipt export audit-check restore-checked;do
  cp "$state/$file.json" "$out/"
done
cp "$state/health.prom" "$out/"
ops rootcx-poc-b metrics --textfile "$out/health-b.prom"
python3 -B "$tests/verify_results.py" "$out" "$duration" | tee "$out/summary.json"
(cd "$out" && shasum -a 256 ./*.json ./*.prom > SHA256SUMS)
echo "Local qualification completed. Evidence in $out"
