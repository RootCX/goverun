#!/usr/bin/env bash
# A dedicated local cluster, fresh images, organization and credentials.
# No user kubeconfig is read or changed. Requires the host's local Docker daemon.
set -euo pipefail
umask 077
cd "$(dirname "$0")/../.."
endpoint=${DOCKER_HOST:-$(docker context inspect --format '{{.Endpoints.docker.Host}}')}
case "$endpoint" in unix://*) ;; *) echo "Use a local Docker socket" >&2; exit 1 ;; esac
export KIND_EXPERIMENTAL_PROVIDER=docker
state=$(mktemp -d)
name="gv-check-$(openssl rand -hex 6)"
export KUBECONFIG="$state/config"
export TEST_KIND="$name"
export TEST_KIND_STATE="$state"
images=()
cleanup() {
    local status=$?
    if [[ -f "$KUBECONFIG" ]]; then
        if [[ $status != 0 ]]; then
            kubectl --kubeconfig "$KUBECONFIG" --context "kind-$name" -n gv-test get pods \
                -o 'custom-columns=NAME:.metadata.name,PHASE:.status.phase,READY:.status.containerStatuses[*].ready,WAIT:.status.containerStatuses[*].state.waiting.reason' || true
        fi
        kind delete cluster --name "$name" --kubeconfig "$KUBECONFIG"
    fi
    if (( ${#images[@]} )); then docker image rm --no-prune "${images[@]}" >/dev/null; fi
    rm -rf "$state"
}
trap cleanup EXIT
node_image=kindest/node:v1.36.1@sha256:3489c7674813ba5d8b1a9977baea8a6e553784dab7b84759d1014dbd78f7ebd5
db_image=ghcr.io/rootcx/postgresql@sha256:0b6588e34adb8ba0b34b87cb9799e0b1c6d56fec6397a8b0fb1a3874dd523c4d
tag() {
    local image="$name-$1:qualification"
    docker tag "$2" "$image"
    images+=("$image")
}
tag core "${TEST_CORE_IMAGE:-goverun-core:local}"
tag connector "${TEST_CONNECTOR_IMAGE:-goverun-connector:local}"
tag expenses "${TEST_EXPENSES_IMAGE:-goverun-expenses:local}"
docker image inspect "$db_image" >/dev/null 2>&1 || docker pull "$db_image"
tag postgres "$db_image"
workers=("$name-worker" "$name-worker2")
if [[ ${TEST_KIND_MANAGED:-0} == 1 ]]; then
    workers+=("$name-worker3")
    cnpg_image=ghcr.io/cloudnative-pg/cloudnative-pg@sha256:cc0594bd9fd8cdd654dfbd91e4cf2c8fc1bfc4e3a09c4a90a2ab4ffc524f1db5
    docker image inspect "$cnpg_image" >/dev/null 2>&1 || docker pull "$cnpg_image"
    tag cnpg "$cnpg_image"
    if [[ -n ${TEST_KIND_CNPG_MANIFEST:-} ]]; then
        cp "$TEST_KIND_CNPG_MANIFEST" "$state/operator.yaml"
    else
        curl --proto '=https' -fsSL https://raw.githubusercontent.com/cloudnative-pg/cloudnative-pg/release-1.29/releases/cnpg-1.29.3.yaml -o "$state/operator.yaml"
    fi
    echo "b6c2afe80d6e2103df28be49f6b72de87a27164081c95b8c2c496bab96b700fc  $state/operator.yaml" | shasum -a 256 -c -
fi
docker build --provenance=false -q -t "$name-portal:qualification" examples/hello-rust
images+=("$name-portal:qualification")
# Two replicas must never land on the same host.
cat > "$state/kind.yaml" <<'YAML'
kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
kubeadmConfigPatches:
  - |
    kind: KubeletConfiguration
    apiVersion: kubelet.config.k8s.io/v1beta1
    syncFrequency: 5s
nodes:
  - role: control-plane
  - role: worker
  - role: worker
YAML
if [[ ${TEST_KIND_MANAGED:-0} == 1 ]]; then echo '  - role: worker' >> "$state/kind.yaml"; fi
kind create cluster --config "$state/kind.yaml" --name "$name" --image "$node_image" --kubeconfig "$KUBECONFIG" --wait 120s
# Docker Desktop may cache only the local architecture of a multi-platform
# index. Import exactly the node platform, including the selected digests.
case $(docker exec "$name-control-plane" uname -m) in
    aarch64|arm64) platform=linux/arm64 ;;
    x86_64) platform=linux/amd64 ;;
    *) echo "Unsupported local architecture" >&2; exit 1 ;;
esac
docker image save --platform "$platform" -o "$state/images.tar" "${images[@]}"
# Use real immutable digests without a registry or a network pull from the node.
for worker in "${workers[@]}"; do
    docker exec -i "$worker" ctr -n k8s.io images import --platform "$platform" --digests --no-unpack - < "$state/images.tar"
    ctr=(docker exec "$worker" ctr -n k8s.io images)
    for image in "${images[@]}"; do
        source="docker.io/library/$image"
        digest=$("${ctr[@]}" ls "name==$source" | awk 'NR==2 {print $3}')
        [[ $digest =~ ^sha256:[0-9a-f]{64}$ ]]
        ref="${source%:*}@$digest"
        "${ctr[@]}" tag --force "$source" "$ref" >/dev/null
        base=${image#"$name-"}
        printf '%s' "$ref" > "$state/${base%:*}.image"
        if [[ ${base%:*} == cnpg ]]; then
            "${ctr[@]}" tag --force "$source" ghcr.io/cloudnative-pg/cloudnative-pg:1.29.3 >/dev/null
        fi
    done
done
if [[ ${TEST_KIND_MANAGED:-0} == 1 ]]; then
    cluster=(kubectl --kubeconfig "$KUBECONFIG" --context "kind-$name")
    sed 's/imagePullPolicy: Always/imagePullPolicy: IfNotPresent/g' "$state/operator.yaml" |
        "${cluster[@]}" apply --server-side -f - >/dev/null
    "${cluster[@]}" -n cnpg-system rollout status deployment/cnpg-controller-manager --timeout=150s
    "${cluster[@]}" -n default get svc kubernetes -o json | jq -er '.spec.clusterIP' > "$state/addresses"
    "${cluster[@]}" -n default get endpointslices -l kubernetes.io/service-name=kubernetes -o json |
        jq -er '.items[].endpoints[].addresses[]' >> "$state/addresses"
fi
cargo test --locked -p goverun-cli --test remote kind:: -- --ignored --test-threads=1 --nocapture
