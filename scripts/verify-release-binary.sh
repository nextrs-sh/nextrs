#!/usr/bin/env bash
# Checks a NextRS binary built for release (the dist profile, no test
# features):
#
#   scripts/verify-release-binary.sh BINARY [--json OUT]
#
# Every check is recorded as pass/fail; any failure makes the exit status 1.
#
#   v8-library     scripts/v8-seeded/check.sh: the seeded V8 library is
#                  linked, glibc floor 2.35
#   no-test-hooks  none of the strings that only test builds contain (the
#                  raw-op test hook, fault injection) is in the binary
#   defaults       the binary carries the secure defaults' flags and
#                  messages: forwarded headers, edge middleware, the URL
#                  normalization acknowledgment, container memory sizing
#   help           `start --help` lists those flags
#
# Strings prove that code is present, not that it runs; the behaviour is
# checked by scripts/release-smoke.sh and scripts/container-memory-check.sh.
set -uo pipefail
BIN=${1:?usage: verify-release-binary.sh BINARY [--json OUT]}
shift
JSON=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --json) JSON="$2"; shift 2 ;;
    *) echo "unknown argument $1" >&2; exit 2 ;;
  esac
done
[[ -x $BIN ]] || { echo "not an executable file: $BIN" >&2; exit 2; }
here=$(cd "$(dirname "$0")" && pwd)
results=() failed=0
record() { # name pass|fail detail
  results+=("$1	$2	$3")
  printf '%-14s %s  %s\n' "$1" "$2" "$3"
  [[ $2 == pass ]] || failed=1
}
count() { LC_ALL=C grep -a -c -F -- "$1" "$BIN"; }

if out=$("$here/v8-seeded/check.sh" "$BIN" 2>&1); then
  record v8-library pass "$out"
else
  record v8-library fail "$out"
fi

# Only a build with the runtime's `fault-injection` feature (tests) has
# these: the raw-op test hook's global and switch, the isolate-creation
# fault, the native-block fault.
found=()
for m in __nextrsTestRawOps NEXTRS_TEST_RAW_OPS NEXTRS_FAULT_ISOLATE_CREATE_MS block-native:; do
  [[ $(count "$m") == 0 ]] || found+=("$m")
done
if [[ ${#found[@]} == 0 ]]; then
  record no-test-hooks pass "no test-only strings"
else
  record no-test-hooks fail "test-only strings present: ${found[*]}"
fi

missing=()
for m in --pass-forwarded-headers --skip-middleware --ignore-skip-proxy-url-normalize \
  'X-Forwarded-* headers were removed from a request' 'cannot hold' 'image budgets sized from the container'; do
  [[ $(count "$m") != 0 ]] || missing+=("$m")
done
if [[ ${#missing[@]} == 0 ]]; then
  record defaults pass "secure-default flags and messages present"
else
  record defaults fail "missing: ${missing[*]}"
fi

if help=$("$BIN" start --help 2>&1); then
  absent=()
  for flag in --trusted-proxy --pass-forwarded-headers --skip-middleware \
    --ignore-skip-proxy-url-normalize --js-heap-limit --image-memory-budget; do
    grep -q -F -- "$flag" <<<"$help" || absent+=("$flag")
  done
  if [[ ${#absent[@]} == 0 ]]; then
    record help pass "start --help lists the flags"
  else
    record help fail "start --help lacks: ${absent[*]}"
  fi
else
  record help fail "start --help exited non-zero"
fi

if [[ -n $JSON ]]; then
  {
    printf '{"binary":"%s","sha256":"%s","checks":[' "$BIN" "$(sha256sum "$BIN" | cut -d' ' -f1)"
    sep=""
    for r in "${results[@]}"; do
      IFS=$'\t' read -r name status detail <<<"$r"
      detail=${detail//\\/\\\\}; detail=${detail//\"/\\\"}
      printf '%s{"name":"%s","status":"%s","detail":"%s"}' "$sep" "$name" "$status" "$detail"
      sep=","
    done
    printf ']}\n'
  } >"$JSON"
fi
exit $failed
