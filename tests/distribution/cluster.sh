#!/bin/sh
# A private filesystem fixture implements only the expected kubectl operations.
# OpenSSL and the Helm archive reader are real. No kubeconfig leaves this test.
set -eu
binary=${1:?pass the path to the native CLI}
umask 077
state=$(mktemp -d)
trap 'rm -rf "$state"' EXIT
export TEST_STATE="$state" TEST_HELM="$(command -v helm)"
export HOME="$state" GOVERUN_HOME="$state/profile" GOVERUN_TOKEN=fixture-token
export PATH="$state/bin:$PATH"
mkdir "$state/bin" "$state/secrets"
conf="$state/empty config"
printf '{}\n' > "$conf"
pki="$state/private pki"
cat > "$state/bin/kubectl" <<'STUB'
#!/bin/sh
set -eu
test -z "${GOVERUN_TOKEN-}${GOVERUN_HOME-}"
cd "$TEST_STATE"
test "$1" = --kubeconfig && test "$2" = "$TEST_STATE/empty config" || exit 2
test "$3 $4 $5 $6" = "--context preview -n gov-test" || exit 3
shift 6
printf '%s\n' "$*" >> calls
case "$*" in
    "get namespace gov-test --ignore-not-found -o name") if test -f ns; then echo namespace/gov-test; fi ;;
    "create namespace gov-test") touch ns ;;
    "label namespace gov-test pod-security.kubernetes.io/enforce=restricted") touch restricted ;;
    "get namespace gov-test -o json")
        test -f ns
        if test -f restricted; then mode=restricted; else mode=baseline; fi
        printf '{"metadata":{"uid":"fixture-uid","labels":{"pod-security.kubernetes.io/enforce":"%s"}}}\n' "$mode" ;;
    "get service core --ignore-not-found -o name") if test -f installed; then echo service/core; fi ;;
    "get svc pg-rw -o name --ignore-not-found") if test -f managed; then echo service/pg-rw; fi ;;
    "get secret "*" -o json --ignore-not-found")
        if test -f "secrets/$3"; then cat "secrets/$3"; fi ;;
    "create -f -"|"replace -f -")
        cat > pending
        name=$(jq -er .metadata.name pending)
        test "$(jq -r '.kind' pending)" = Secret
        if test "$1" = create; then
            test ! -e "secrets/$name"
            version=1
        else
            last=$(jq -er .metadata.resourceVersion "secrets/$name")
            test "$(jq -er .metadata.resourceVersion pending)" = "$last"
            version=$((last + 1))
        fi
        jq --arg version "$version" '.metadata.resourceVersion=$version' pending > "secrets/$name"
        printf '%s %s\n' "$1" "$name" >> updates
        ;;
    "get deploy "*" --ignore-not-found -o name") echo "deployment/$3" ;;
    "rollout restart deploy/"*|"rollout status deploy/"*|"wait --for=condition=Ready cluster.postgresql.cnpg.io/pg --timeout=10m") ;;
    *) exit 30 ;;
esac
STUB
cat > "$state/bin/helm" <<'STUB'
#!/bin/sh
set -eu
test "$1" = --kubeconfig && test "$2" = "$TEST_STATE/empty config" || exit 2
test "$3 $4 $5 $6" = "--kube-context preview -n gov-test" || exit 3
shift 6
test "$1 $2" = "upgrade --install"
name=$("$TEST_HELM" show chart "$4" | awk '/^name:/ {print $2}')
case "$name/$3" in goverun/goverun|goverun-database/goverun-db) ;; *) exit 4 ;; esac
printf '%s\n' "$*" >> "$TEST_STATE/helm-calls"
STUB
chmod +x "$state/bin/"*
boot() {
    "$binary" operator bootstrap --kubeconfig "$conf" --context preview --namespace gov-test --pki "$pki" "$@"
}
reject() {
    message=$1
    shift
    if boot "$@" > "$state/out" 2>&1; then echo "Missing refusal for $message"; exit 1; fi
    grep -Fq "$message" "$state/out" || { cat "$state/out"; exit 1; }
}
reject 'Invalid application identifier' --app 'bad/name'
reject 'Choose --replicated' --replicated --database-values "$conf"
reject 'values file' --install --values "$state/missing"
(export HELM_KUBEAPISERVER=https://example.invalid; reject 'connection overrides' --install)
test ! -f "$state/calls"
touch "$state/ns"
reject 'restricted Pod Security'
test ! -e "$pki"
rm "$state/ns"
standard() { boot --direct --enroll --app reports --app=travel_ledger "$@"; }
standard > "$state/out"
grep -q 'Updated certificate sets: 4' "$state/out"
test "$(cat "$pki/namespace")" = fixture-uid
test "$(wc -l < "$state/updates" | tr -d ' ')" = 13
test ! -e "$state/helm-calls"
test -z "$(find "$pki" -type f \( -name ca.key -o -name installation-key \) -perm -004 -print)"
if grep -Fqf "$pki/installation-key" "$state/out"; then exit 1; fi
digest=$(tr -d '\n' < "$pki/installation-key" | openssl dgst -sha256 -r | awk '{print $1}')
test "$(jq -er .stringData.sha256 "$state/secrets/goverun-enrollment")" = "$digest"
test "$(jq '.stringData | length' "$state/secrets/goverun-enrollment")" = 1
decode() { jq -er --arg key "$2" '.data[$key]' "$state/secrets/$1" | openssl base64 -A -d; }
decode postgres-tls tls.crt > "$state/pg.crt"
openssl verify -CAfile "$pki/workloads/ca.crt" -verify_hostname postgres.gov-test.svc "$state/pg.crt" >/dev/null
for cert in "$pki/workloads/ca.crt" "$state/pg.crt"; do
    openssl x509 -in "$cert" -noout -text > "$state/cert"
    grep -q ecdsa-with-SHA256 "$state/cert"
    grep -q prime256v1 "$state/cert"
done
decode ingress-client client.p12 | openssl pkcs12 -info -nokeys -passin pass: > "$state/client" 2> "$state/info"
grep -q 'BEGIN CERTIFICATE' "$state/client"
grep -q 'AES-256-CBC' "$state/info"
decode rx-travel-ledger-direct tls.crt > "$state/direct.crt"
openssl verify -CAfile "$pki/api/ca.crt" -verify_hostname travel-ledger.direct.rootcx.internal "$state/direct.crt" >/dev/null
if cmp -s "$pki/api/ca.crt" "$pki/workloads/ca.crt"; then exit 1; fi
cp "$pki/workloads/ca.crt" "$state/saved-ca"
cp "$pki/api/ca.crt" "$state/saved-api"
: > "$state/updates"
standard > "$state/out"
grep -q 'Updated certificate sets: 0' "$state/out"
test ! -s "$state/updates"
touch "$state/installed"
standard --rotate > "$state/out"
test "$(grep -c '^replace ' "$state/updates")" = 8
test "$(grep '^rollout restart' "$state/calls" | head -1)" = 'rollout restart deploy/postgres'
test "$(grep -c '^rollout restart' "$state/calls")" = 4
cmp "$pki/workloads/ca.crt" "$state/saved-ca"
cmp "$pki/api/ca.crt" "$state/saved-api"
reject 'PostgreSQL profile' --replicated --install
# A legacy client archive needs one renewal even before its next scheduled date.
jq 'del(.metadata.annotations["goverun.io/pkcs12"])' "$state/secrets/ingress-client" > "$state/pending"
mv "$state/pending" "$state/secrets/ingress-client"
: > "$state/updates"
standard > "$state/out"
test "$(cat "$state/updates")" = 'replace ingress-client'
chmod 644 "$pki/workloads/ca.key"
reject 'insecure CA key'
chmod 600 "$pki/workloads/ca.key"
printf 'another-uid' > "$pki/namespace"
reject 'different namespace'
printf 'fixture-uid' > "$pki/namespace"
jq '.data["ca.crt"]="unmanaged"' "$state/secrets/gateway" > "$state/pending"
mv "$state/pending" "$state/secrets/gateway"
reject 'unmanaged credentials' --rotate
rm "$state/secrets/database"
reject 'database missing'
# A fresh replicated tenant uses a typed Secret and no standalone PostgreSQL leaf.
mv "$state/secrets" "$state/original"
mkdir "$state/secrets"
rm "$state/installed"
pki="$state/managed pki"
boot --replicated --install --values "$conf" > "$state/out"
test "$(jq -er .type "$state/secrets/database")" = kubernetes.io/basic-auth
test ! -e "$state/secrets/postgres-tls"
grep -q 'database.enabled=true --set cloudNativePG=true --set replicatedCore=true --set directApi=false' "$state/helm-calls"
boot --database-values "$conf" --install --direct > "$state/out"
grep -q 'upgrade --install goverun-db' "$state/helm-calls"
grep -q 'wait --for=condition=Ready' "$state/calls"
grep -q 'database.enabled=false --set cloudNativePG=true --set replicatedCore=true --set directApi=true' "$state/helm-calls"
echo 'Verified native tenant bootstrap, private CA reuse, renewal, restart order and database profiles.'
