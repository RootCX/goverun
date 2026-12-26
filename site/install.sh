#!/bin/sh
# Parse the whole block before starting a piped installation.
(
    set -eu
    installer=$(curl -q -fsSL --proto '=https' --proto-redir '=https' https://github.com/RootCX/goverun/releases/latest/download/install.sh)
    test -n "$installer"
    exec sh -c "$installer"
)
