#!/usr/bin/env bash
# Checks a rusty_v8 static library, or a NextRS binary linked with one:
#
#   scripts/v8-seeded/check.sh librusty_v8.a|nextrs [SHA256]
#
# - V8's seeded array-index hash is compiled in: V8's default hash seed
#   (HashSeed::Data, kDefaultSeed) is 56 bytes with it, 32 without, and
#   every copy must agree;
# - glibc: a library must not call glibc's C23 entry points (__isoc23_*,
#   glibc 2.38: built against newer headers than the release floor); a
#   binary must need no glibc symbol version above GLIBC_MAX (default
#   2.35, the floor of release builds on ubuntu-22.04; weak references do
#   not count);
# It does not check that NextRS sets the per-process seed flags
# (--rehash-snapshot, --hash-seed=0): no string in a binary proves code
# runs. The hash_seed test checks that behaviour (two processes must hash
# strings differently), and every CI and release test job runs it with
# the pinned library on the same commit.
# With SHA256, the file's hash must match too (a pinned library).
set -euo pipefail
file=${1:?usage: check.sh FILE [SHA256]}
glibc_max=${GLIBC_MAX:-2.35}
if [ -n "${2:-}" ]; then
  echo "${2}  $file" | sha256sum --check --quiet || { echo "FAIL: $file does not match the pinned SHA-256" >&2; exit 1; }
fi
sizes=$(nm -S -C "$file" 2>/dev/null | awk '/kDefaultSeed/ { print $2 }' | sort -u)
case "$sizes" in
  0000000000000038) ;;
  0000000000000020) echo "FAIL: $file has the unseeded hash (kDefaultSeed 32 bytes)" >&2; exit 1 ;;
  *) echo "FAIL: cannot tell (kDefaultSeed sizes: '${sizes:-none}'; stripped binary?)" >&2; exit 1 ;;
esac
if [ "$(head -c 7 "$file")" = '!<arch>' ]; then
  c23=$(nm -u "$file" 2>/dev/null | awk '$2 ~ /^__isoc23_/ { print $2 }' | sort -u | tr '\n' ' ')
  [ -z "$c23" ] || { echo "FAIL: $file calls glibc 2.38 C23 functions: $c23" >&2; exit 1; }
  echo "OK: $file: seeded array-index hash; no glibc C23 entry points"
else
  # Weak references (Rust's standard library probes pidfd_spawnp and
  # others at run time) resolve to null on an older glibc instead of
  # failing to load: only strong ones set the floor.
  newest=$(objdump -T "$file" | grep -Ev '^[0-9a-f]+ +w ' | grep -o 'GLIBC_[0-9][0-9.]*' | sed 's/GLIBC_//' | sort -uV | tail -1)
  [ "$(printf '%s\n%s\n' "$newest" "$glibc_max" | sort -V | tail -1)" = "$glibc_max" ] || {
    echo "FAIL: $file needs glibc $newest, above $glibc_max" >&2
    exit 1
  }
  echo "OK: $file: seeded array-index hash; glibc <= $glibc_max (needs $newest)"
fi
