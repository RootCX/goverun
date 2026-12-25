#!/bin/sh
set -eu
version=$1
dist=$2
case "$version" in
    ''|*[!0-9a-z.-]*) echo "Invalid version" >&2; exit 1 ;;
esac
root=$(dirname "$0")
hash() {
    if command -v sha256sum >/dev/null 2>&1; then
        digest=$(sha256sum < "$dist/goverun-$1")
    else
        digest=$(shasum -a 256 < "$dist/goverun-$1")
    fi
    printf '%s' "${digest%% *}"
}
for script in install.sh install.ps1; do
    cp "$root/$script.in" "$dist/$script.in"
done
for os in macos linux windows; do
    script=install.sh
    suffix=
    if [ "$os" = windows ]; then script=install.ps1; suffix=.exe; fi
    for arch in aarch64 x86_64; do
        token=$(printf '%s_%s' "$os" "$arch" | tr '[:lower:]' '[:upper:]')
        digest=$(hash "$os-$arch$suffix")
        test "${#digest}" -eq 64
        sed -e "s/@VERSION@/$version/g" -e "s/@$token@/$digest/g" "$dist/$script.in" > "$dist/$script"
        mv "$dist/$script" "$dist/$script.in"
    done
done
for script in install.sh install.ps1; do
    if grep -q '@[A-Z_0-9]*@' "$dist/$script.in"; then exit 1; fi
    mv "$dist/$script.in" "$dist/$script"
done
