#!/bin/sh
# Parse the whole block before starting a piped installation.
(
    set -eu
    umask 077

    fail() { printf '%s\n' "$*" >&2; exit 1; }
    on_path() {
        case ":${PATH:-}:" in
            *":$1:"*|*":$1/:"*) return 0 ;;
            *) return 1 ;;
        esac
    }
    checksum() {
        if command -v sha256sum >/dev/null 2>&1; then
            sum=$(sha256sum < "$1") || return 1
        else
            sum=$(shasum -a 256 < "$1") || return 1
        fi
        printf '%s\n' "${sum%% *}"
    }

    installer=$(curl -q -fsSL --proto '=https' --proto-redir '=https' https://github.com/RootCX/goverun/releases/latest/download/install.sh)
    test -n "$installer"
    # Preserve the release installer's explicit destination for automation.
    if [ -n "${GOVERUN_INSTALL_DIR:-}" ]; then
        exec sh -c "$installer"
    fi

    # A piped shell cannot change its parent's PATH. Only use known bin
    # directories, and keep upgrades in the location the shell resolves.
    current=$(command -v goverun || :)
    dest=
    for dir in "$HOME/.local/bin" "$HOME/bin" /usr/local/bin; do
        case "$current" in
            "$dir/goverun"|"$dir//goverun") dest=$dir; break ;;
            '') if on_path "$dir"; then dest=$dir; break; fi ;;
        esac
    done
    if [ -z "$dest" ]; then
        [ -z "$current" ] || fail "Found another goverun at $current. Nothing changed. Choose a destination with GOVERUN_INSTALL_DIR."
        fail 'No supported bin directory in PATH. Set GOVERUN_INSTALL_DIR to an absolute directory on PATH and retry.'
    fi
    target="$dest/goverun"
    receipt="$dest/.goverun.sha256"
    for file in "$target" "$receipt"; do
        if [ -L "$file" ] || { [ -e "$file" ] && [ ! -f "$file" ]; }; then
            fail "Refusing to replace $file."
        fi
    done

    # Download, validate and run --version as the invoking user. Only the
    # final filesystem operations in /usr/local/bin can require sudo.
    stage=$(mktemp -d "${TMPDIR:-/tmp}/goverun.XXXXXXXX")
    pending=
    elevate=no
    put() {
        if [ "$elevate" = yes ]; then
            /usr/bin/sudo "$@"
        else
            "$@"
        fi
    }
    cleanup() {
        rm -rf "$stage"
        if [ -n "$pending" ]; then
            put /bin/rm -f "$pending/goverun" "$pending/sha256"
            put /bin/rmdir "$pending"
        fi
    }
    trap cleanup EXIT
    trap 'exit 1' HUP INT TERM
    GOVERUN_INSTALL_DIR="$stage" sh -c "$installer" >/dev/null
    checksum "$stage/goverun" > "$stage/sha256"

    # Adopt an identical pre-existing release, but never execute an unknown
    # binary or replace one whose bytes differ from the last installation.
    if [ -f "$target" ]; then
        if cmp -s "$target" "$stage/goverun"; then
            if [ -x "$target" ] && cmp -s "$receipt" "$stage/sha256"; then
                printf 'Goverun is up to date. Run goverun up to start.\n'
                exit 0
            fi
        elif [ ! -f "$receipt" ] || [ "$(checksum "$target")" != "$(cat "$receipt")" ]; then
            fail "Unrecognized or modified executable at $target. Nothing changed."
        fi
    fi

    if [ "$dest" = /usr/local/bin ] && [ ! -w "$dest" ]; then
        if [ -L /usr/local ] || [ -L "$dest" ]; then
            fail "Refusing privileged installation through a symbolic link."
        fi
        if [ "$(id -u)" != 0 ] && { [ -d "$dest" ] || [ ! -w /usr/local ]; }; then
            [ -x /usr/bin/sudo ] || fail "No write access to $dest. Set GOVERUN_INSTALL_DIR to a writable directory on PATH."
            printf 'Administrator permission is needed to install Goverun in /usr/local/bin.\n' >&2
            elevate=yes
        fi
    fi
    if [ ! -d "$dest" ]; then
        if [ "$dest" = /usr/local/bin ]; then
            put /bin/mkdir -m 755 -p /usr/local/bin
        else
            mkdir -p "$dest"
        fi
    fi

    # Prepare the replacement on the destination filesystem for an atomic move.
    pending=$(put /usr/bin/mktemp -d "$dest/.goverun.XXXXXXXX") || exit 1
    [ -n "$pending" ] || exit 1
    put /usr/bin/install -m 755 "$stage/goverun" "$pending/goverun"
    put /usr/bin/install -m 644 "$stage/sha256" "$pending/sha256"
    put /bin/mv -f "$pending/goverun" "$target"
    put /bin/mv -f "$pending/sha256" "$receipt"
    printf 'Installed Goverun in %s. Run goverun up to start.\n' "$dest"
)
