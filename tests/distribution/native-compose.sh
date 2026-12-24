#!/usr/bin/env bash
# The candidate is a native executable. Tests take private copies and use
# disposable Compose projects, including their own local service ports.
set -euo pipefail
suite=${1:?Choose accounts, package, orm or web}
shift
if (( $# > 1 )); then echo 'Provide at most one candidate binary.' >&2; exit 2; fi
if (( $# )); then
  candidate="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
  [[ -f "$candidate" && -x "$candidate" ]] || { echo 'Provide a native executable.' >&2; exit 2; }
  export GOVERUN_TEST_BINARY="$candidate"
fi
cd "$(dirname "$0")/../.."
browser() {
  if [[ -z ${GOVERUN_TEST_CHROMIUM:-} ]]; then
    GOVERUN_TEST_CHROMIUM=$(command -v google-chrome || command -v chromium || true)
    if [[ -z "$GOVERUN_TEST_CHROMIUM" && -x '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' ]]; then
      GOVERUN_TEST_CHROMIUM='/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'
    fi
    export GOVERUN_TEST_CHROMIUM
  fi
  [[ -x "$GOVERUN_TEST_CHROMIUM" ]] || { echo 'Set GOVERUN_TEST_CHROMIUM to a Chrome or Chromium executable.' >&2; exit 2; }
}
case "$suite" in
  accounts)
    if [[ ${GOVERUN_TEST_PASSKEYS:-0} == 1 ]]; then
      browser
      filters=(onboarding::)
    elif [[ ${GOVERUN_TEST_NO_WEB:-0} == 1 ]]; then
      filters=(members::accounts_without_web_domain)
    else
      filters=(members::permissions_recovery_and_persistence)
    fi ;;
  package|web)
    browser
    filters=(package:: tasks::rust_task_list members::scale::load::reconcile_800_requests)
    if [[ "$suite" == web ]]; then filters+=(members::scale::orm::expenses::); fi ;;
  orm)
    filters=(members::scale::orm::)
    if [[ -z ${GOVERUN_TEST_CHROMIUM:-} ]]; then filters+=(--skip browser_row_permissions); fi ;;
  *) echo 'Choose accounts, package, orm or web.' >&2; exit 2 ;;
esac
exec cargo test --locked -p goverun-cli --test compose -- --ignored --test-threads=1 "${filters[@]}"
