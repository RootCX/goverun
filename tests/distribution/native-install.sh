#!/bin/sh
# Exercise the release scripts offline. Only curl's transport is substituted.
set -eu
binary=${1:?pass the path of a native Goverun binary}
version=$("$binary" --version)
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
export HOME="$root/user home" GOVERUN_INSTALL_DIR="$root/user home/.local/bin"
export PATH="$root/tools:$GOVERUN_INSTALL_DIR:/usr/bin:/bin"
export ASSETS="$root/assets"
mkdir -p "$ASSETS" "$root/tools"
for arch in aarch64 x86_64; do
    for os in macos linux windows; do
        suffix=
        if [ "$os" = windows ]; then suffix=.exe; fi
        cp "$binary" "$ASSETS/goverun-$os-$arch$suffix"
    done
done
cat > "$root/tools/curl" <<'EOF'
#!/bin/sh
set -eu
while [ "$#" -gt 3 ]; do shift; done
case "$1" in
    https://github.com/RootCX/goverun/releases/download/v*/goverun-*) ;;
    *) exit 1 ;;
esac
test "$2" = -o
cp "$ASSETS/${1##*/}" "$3"
if [ -n "${CORRUPT:-}" ]; then printf 'altered' >> "$3"; fi
EOF
chmod +x "$root/tools/curl"
scripts/render-installers.sh "$version" "$ASSETS"
sh < "$ASSETS/install.sh"
test "$(goverun --version)" = "$version"
sh < "$ASSETS/install.sh"
if CORRUPT=1 sh < "$ASSETS/install.sh" 2>"$root/error"; then exit 1; fi
grep -q 'checksum mismatch' "$root/error"
scripts/render-installers.sh 0.0.0-wrong "$ASSETS"
if sh < "$ASSETS/install.sh" 2>"$root/error"; then exit 1; fi
grep -q 'Unexpected Goverun version' "$root/error"
cmp "$binary" "$GOVERUN_INSTALL_DIR/goverun"
test "$(ls -A "$GOVERUN_INSTALL_DIR")" = goverun
