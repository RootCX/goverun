#!/usr/bin/env bash
set -euo pipefail
exec bash "$(dirname "$0")/native-compose.sh" accounts "$@"
