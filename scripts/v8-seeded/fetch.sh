#!/usr/bin/env bash
# Obtains the V8 library pin.env pins, verifies it, and says where it is:
#
#   scripts/v8-seeded/fetch.sh DESTDIR [SOURCE]
#
# SOURCE is a local path or https URL of ARCHIVE.gz (default: pin.env's
# ARCHIVE_URL). The compressed file must match ARCHIVE_GZ_SHA256, the
# library ARCHIVE_SHA256, and check.sh must pass. The library is stored as
# DESTDIR/ARCHIVE_SHA256/ARCHIVE, so a new pin is a new path (cargo rebuilds
# the v8 crate when RUSTY_V8_ARCHIVE changes, not when a file changes), and
# a verified copy there is reused. Prints RUSTY_V8_ARCHIVE=<path>; in GitHub
# Actions (GITHUB_ENV set) also exports it with NEXTRS_V8_REQUIRE_PINNED=1.
set -euo pipefail
dest=${1:?usage: fetch.sh DESTDIR [SOURCE]}
here=$(cd "$(dirname "$0")" && pwd)
# shellcheck source=pin.env
. "$here/pin.env"
source=${2:-$ARCHIVE_URL}
locked=$(awk '/^name = "v8"$/ { getline; gsub(/[^0-9.]/, ""); print; exit }' "$here/../../Cargo.lock")
[ "$locked" = "$V8_CRATE_VERSION" ] || {
  echo "Cargo.lock has v8 $locked, pin.env pins a library for $V8_CRATE_VERSION (README.md: updating)" >&2
  exit 1
}
case "$ARCHIVE_SHA256$ARCHIVE_GZ_SHA256" in
  *PENDING*) echo "pin.env has no pinned library yet" >&2; exit 1 ;;
esac
mkdir -p "$dest"
dest=$(cd "$dest" && pwd -P)
dir="$dest/$ARCHIVE_SHA256"
lib="$dir/$ARCHIVE"
verified() {
  [ -f "$lib" ] && echo "$ARCHIVE_SHA256  $lib" | sha256sum --check --quiet >/dev/null 2>&1
}
if ! verified; then
  [ -n "$source" ] || { echo "no SOURCE given and pin.env has no ARCHIVE_URL" >&2; exit 1; }
  mkdir -p "$dir"
  tmp=$(mktemp "$dir/.fetch.XXXXXX")
  trap 'rm -f "$tmp" "$tmp.a"' EXIT
  case "$source" in
    https://*) curl --fail --location --proto '=https' --tlsv1.2 --retry 3 --silent --show-error -o "$tmp" "$source" ;;
    http://* | ftp://*) echo "refusing a non-https SOURCE: $source" >&2; exit 1 ;;
    *) cp "$source" "$tmp" ;;
  esac
  echo "$ARCHIVE_GZ_SHA256  $tmp" | sha256sum --check --quiet || {
    echo "FAIL: $source does not match ARCHIVE_GZ_SHA256" >&2
    exit 1
  }
  gzip -d -c "$tmp" >"$tmp.a"
  echo "$ARCHIVE_SHA256  $tmp.a" | sha256sum --check --quiet || {
    echo "FAIL: the library in $source does not match ARCHIVE_SHA256" >&2
    exit 1
  }
  mv "$tmp.a" "$lib"
fi
GLIBC_MAX=$GLIBC_MAX "$here/check.sh" "$lib" "$ARCHIVE_SHA256" >&2
echo "RUSTY_V8_ARCHIVE=$lib"
if [ -n "${GITHUB_ENV:-}" ]; then
  {
    echo "RUSTY_V8_ARCHIVE=$lib"
    echo "NEXTRS_V8_REQUIRE_PINNED=1"
  } >>"$GITHUB_ENV"
fi
