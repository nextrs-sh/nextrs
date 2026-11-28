#!/usr/bin/env bash
# Runs NEXTRS_REAL_BIN with NEXTRS_START_ARGS added to every `start`, so a
# suite that starts NextRS itself (scripts/compat-suite.sh and the suites it
# runs with --nextrs) runs against a server with extra flags, without
# changing any suite:
#
#   NEXTRS_BIN="$PWD/scripts/nextrs-with-args.sh" \
#   NEXTRS_REAL_BIN="$PWD/target/release/nextrs" \
#   NEXTRS_START_ARGS="--native-buffer-budget 64 --prerender-cache 8" \
#     scripts/compat-suite.sh --out compat-out
#
# NEXTRS_START_ARGS is split on whitespace (flags and plain values only).
# Other subcommands pass through unchanged. Used by the CI resource-control
# job (RE-5.1C).
set -euo pipefail
real="${NEXTRS_REAL_BIN:?set NEXTRS_REAL_BIN to the nextrs binary}"
if [[ "${1:-}" == start ]]; then
  shift
  # shellcheck disable=SC2206 # deliberate word splitting of plain flags
  extra=(${NEXTRS_START_ARGS:-})
  exec "$real" start "$@" "${extra[@]}"
fi
exec "$real" "$@"
