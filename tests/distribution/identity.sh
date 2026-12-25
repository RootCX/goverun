#!/usr/bin/env bash
set -euo pipefail
exec bash "$(dirname "$0")/native-identity.sh" "$@"
