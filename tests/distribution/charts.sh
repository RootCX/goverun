#!/bin/sh
# Verify embedded artifacts with real Helm rendering and no Kubernetes connection.
set -eu
binary=${1:?pass a native executable built with GOVERUN_RELEASE_IMAGES}
manifest=${2:?pass the same input image manifest}
state=$(mktemp -d)
trap 'rm -rf "$state"' EXIT
version=$("$binary" --version)
bundle="$state/portable resources"
"$binary" resources "$bundle"
"$binary" skill install "$state/skill"
diff -r "$state/skill" "$bundle/skills/goverun"
test -f "$state/skill/SKILL.md"
test ! -e "$state/skill/scripts"
test -s "$bundle/NOTICE"
test -s "$bundle/LICENSE.md"
jq -S '{core,sql,connector,builder}' "$manifest" > "$state/expected"
jq -S '{core,sql,connector,builder}' "$bundle/images.json" > "$state/actual"
cmp "$state/expected" "$state/actual"
core=$(jq -er .core "$manifest")
connector=$(jq -er .connector "$manifest")
tenant="$bundle/goverun-$version.tgz"
workload="$bundle/goverun-workload-$version.tgz"
database="$bundle/goverun-database-$version.tgz"

tar -xOf "$tenant" "goverun/charts/goverun-database-$version.tgz" > "$state/embedded.tgz"
cmp "$database" "$state/embedded.tgz"
helm show values "$tenant" > "$state/values"
grep -Fqx "coreImage: $core" "$state/values"
grep -Fqx "connectorImage: $connector" "$state/values"
if builder=$(jq -er .builder "$manifest"); then
    grep -Fq "workerImage: $builder" "$state/values"
fi
helm template goverun "$tenant" --set delivery=true > "$state/tenant.yaml"
grep -Fq "$core" "$state/tenant.yaml"
helm template app "$workload" --set appId=portal,gatewayIP=192.0.2.1 \
    --set-string image="$core" > "$state/app.yaml"
grep -Fq "$connector" "$state/app.yaml"
grep -Fq 'for port in 8080 15432 8443' "$state/app.yaml"
helm template app "$workload" --set appId=portal,gatewayIP=192.0.2.1,sqlAccess=false \
    --set-string image="$core" > "$state/http.yaml"
grep -Fq 'for port in 8080 8443' "$state/http.yaml"
if grep -Fq python3 "$state/app.yaml" "$state/http.yaml"; then exit 1; fi
helm template db "$database" --set-string 'apiCidrs[0]=192.0.2.1/32' \
    --set-string image="registry.invalid/db:16.13@sha256:$(printf '%064d' 1)" > "$state/database.yaml"
test -s "$state/database.yaml"
echo "Verified three embedded Helm packages for Goverun $version."
