#!/usr/bin/env bash
set -euo pipefail
exec bash "$(dirname "$0")/../distribution/native-compose.sh" orm "$@"
