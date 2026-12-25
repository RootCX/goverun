#!/bin/sh
# Exercise the release scripts offline. Only curl's transport is substituted.
set -eu
binary=${1:?pass the path of a native Goverun binary}
version=$("$binary" --version)
root=$(mktemp -d)
cleanup=$(command -v rm)
trap '"$cleanup" -rf "$root"' EXIT
export HOME="$root/user home" GOVERUN_INSTALL_DIR="$root/user home/.local/bin"
export ASSETS="$root/assets"
mkdir -p "$ASSETS" "$root/tools"
for tool in sh uname dirname mkdir rmdir mktemp sed cp mv rm ls grep cmp cat tr chmod shasum sha256sum; do
    if which_tool=$(command -v "$tool"); then ln -s "$which_tool" "$root/tools/$tool"; fi
done
export PATH="$root/tools:$GOVERUN_INSTALL_DIR"
for tool in node npm npx bun cargo rustc; do
    if command -v "$tool" >/dev/null 2>&1; then exit 1; fi
done
case "$(uname -s)" in
    Linux) system=linux ;;
    Darwin) system=macos ;;
    *) exit 1 ;;
esac
case "$(uname -m)" in
    arm64|aarch64) machine=aarch64 ;;
    x86_64|amd64) machine=x86_64 ;;
    *) exit 1 ;;
esac
export EXPECTED_ASSET="goverun-$system-$machine"
export EXPECTED_VERSION="$version"
for arch in aarch64 x86_64; do
    for os in macos linux windows; do
        suffix=
        if [ "$os" = windows ]; then suffix=.exe; fi
        asset="goverun-$os-$arch$suffix"
        if test "$asset" = "$EXPECTED_ASSET"; then
            cp "$binary" "$ASSETS/$asset"
        else
            printf '%s\n' "$asset" > "$ASSETS/$asset"
        fi
    done
done
cat > "$root/tools/curl" <<'EOF'
#!/bin/sh
set -eu
if [ "$#" = 7 ] && [ "$7" = "https://github.com/RootCX/goverun/releases/latest/download/install.sh" ]; then
    if [ "${INTERRUPTED:-}" ]; then printf '%s\n' ': > "$ASSETS/incomplete"'; exit 18; fi
    cat "$ASSETS/install.sh"
    exit 0
fi
while [ "$#" -gt 3 ]; do shift; done
test "$1" = "https://github.com/RootCX/goverun/releases/download/v$EXPECTED_VERSION/$EXPECTED_ASSET"
test "$2" = -o
cp "$ASSETS/${1##*/}" "$3"
if [ -n "${CORRUPT:-}" ]; then printf 'altered' >> "$3"; fi
EOF
chmod +x "$root/tools/curl"
scripts/render-installers.sh "$version" "$ASSETS"
install_latest() {
    goverun_install=$(curl -q -fsSL --proto '=https' --proto-redir '=https' https://github.com/RootCX/goverun/releases/latest/download/install.sh) && sh -c "$goverun_install"
}
export INTERRUPTED=1
if install_latest; then exit 1; fi
test ! -e "$ASSETS/incomplete"
test ! -e "$GOVERUN_INSTALL_DIR/goverun"
unset INTERRUPTED
install_latest
test "$(goverun --version)" = "$version"
sh < "$ASSETS/install.sh"
if CORRUPT=1 sh < "$ASSETS/install.sh" 2>"$root/error"; then exit 1; fi
grep -q 'checksum mismatch' "$root/error"
scripts/render-installers.sh 0.0.0-wrong "$ASSETS"
if EXPECTED_VERSION=0.0.0-wrong sh < "$ASSETS/install.sh" 2>"$root/error"; then exit 1; fi
grep -q 'Unexpected Goverun version' "$root/error"
cmp "$binary" "$GOVERUN_INSTALL_DIR/goverun"
test "$(ls -A "$GOVERUN_INSTALL_DIR")" = goverun

# Distinct synthetic executables exercise every supported Unix uname mapping,
# independently of the real native executable that was tested above.
mkdir "$root/matrix"
cat > "$root/matrix/uname" <<'EOF'
#!/bin/sh
case "$1" in
    -s) echo "$SYSTEM" ;;
    -m) echo "$CPU" ;;
    *) exit 1 ;;
esac
EOF
chmod +x "$root/matrix/uname"
export PATH="$root/matrix:$PATH"
for os in macos linux; do
    for arch in aarch64 x86_64; do
        printf '%s\n' '#!/bin/sh' "# $os-$arch" "echo '$version'" > "$ASSETS/goverun-$os-$arch"
    done
done
scripts/render-installers.sh "$version" "$ASSETS"
for system in Linux Darwin; do
    case "$system" in Linux) os=linux ;; Darwin) os=macos ;; esac
    for cpu in aarch64 arm64 amd64 x86_64; do
        case "$cpu" in aarch64|arm64) arch=aarch64 ;; amd64|x86_64) arch=x86_64 ;; esac
        asset="goverun-$os-$arch"
        SYSTEM="$system" CPU="$cpu" EXPECTED_ASSET="$asset" sh < "$ASSETS/install.sh" >/dev/null
        cmp "$ASSETS/$asset" "$GOVERUN_INSTALL_DIR/goverun"
    done
done
if SYSTEM=Linux CPU=unknown sh < "$ASSETS/install.sh" 2>"$root/error"; then exit 1; fi
grep -q 'Unsupported CPU' "$root/error"
if SYSTEM=unknown CPU=x86_64 sh < "$ASSETS/install.sh" 2>"$root/error"; then exit 1; fi
grep -q 'supports macOS and Linux' "$root/error"
cmp "$ASSETS/$asset" "$GOVERUN_INSTALL_DIR/goverun"
