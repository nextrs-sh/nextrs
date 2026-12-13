#!/usr/bin/env bash
# Builds the V8 static library pin.env describes: rusty_v8 at
# RUSTY_V8_COMMIT, from source, with rusty_v8's release configuration plus
# pin.env's GN_ARGS. Verifies the sources against the pin first, and the
# result with check.sh after. Writes to OUTDIR:
#
#   ARCHIVE, ARCHIVE.gz   the library, and its gzip -n copy
#   SHA256SUMS            both
#   BUILD-INFO.json       sources, GN arguments, toolchain, host, times
#   args.gn, gn-args.txt, submodules.txt, cargo.log
#
#   scripts/v8-seeded/build.sh WORKDIR OUTDIR
#
# WORKDIR keeps the sources and the build (about 20 GB); a rerun reuses
# them. Build a library to pin from a fresh WORKDIR: untracked or ignored
# files in a reused one are not checked (BUILD-INFO.json says which). CARGO_BUILD_JOBS bounds the parallel compile jobs. It does not
# change pin.env: a new library is pinned by hand (README.md).
set -euo pipefail
work=${1:?usage: build.sh WORKDIR OUTDIR}
out=${2:?usage: build.sh WORKDIR OUTDIR}
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
# shellcheck source=pin.env
. "$here/pin.env"
locked=$(awk '/^name = "v8"$/ { getline; gsub(/[^0-9.]/, ""); print; exit }' "$root/Cargo.lock")
[ "$locked" = "$V8_CRATE_VERSION" ] || {
  echo "Cargo.lock has v8 $locked, pin.env $V8_CRATE_VERSION: update pin.env first" >&2
  exit 1
}
mkdir -p "$work" "$out"
work=$(cd "$work" && pwd)
out=$(cd "$out" && pwd)
src="$work/rusty_v8-$V8_CRATE_VERSION"
fresh=false
if [ ! -d "$src/.git" ]; then
  fresh=true
  git clone --depth 1 --branch "v$V8_CRATE_VERSION" --recurse-submodules --shallow-submodules \
    https://github.com/denoland/rusty_v8.git "$src"
fi
# The sources must be exactly the pinned ones: the tag could move, and a
# reused WORKDIR could have been changed.
[ "$(git -C "$src" rev-parse HEAD)" = "$RUSTY_V8_COMMIT" ] || {
  echo "rusty_v8 is at $(git -C "$src" rev-parse HEAD), not $RUSTY_V8_COMMIT" >&2
  exit 1
}
[ "$(git -C "$src/v8" rev-parse HEAD)" = "$V8_COMMIT" ] || {
  echo "v8 is at $(git -C "$src/v8" rev-parse HEAD), not $V8_COMMIT" >&2
  exit 1
}
# A "-" (not checked out), "+" (another commit) or "U" (conflict) prefix
# means the tree is not the pinned one.
substatus=$(git -C "$src" submodule status --recursive)
if printf '%s\n' "$substatus" | grep -q '^[-+U]'; then
  printf '%s\n' "$substatus" | grep '^[-+U]' >&2
  echo "submodules are not all checked out at their pinned commits" >&2
  exit 1
fi
printf '%s\n' "$substatus" | awk '{ print $1, $2 }' >"$out/submodules.txt"
submodules=$(sha256sum <"$out/submodules.txt" | cut -d' ' -f1)
[ "$submodules" = "$SUBMODULES_SHA256" ] || {
  echo "submodules differ from the pin ($submodules): see $out/submodules.txt" >&2
  exit 1
}
if [ -n "$(git -C "$src" status --porcelain --ignore-submodules=none --untracked-files=no)" ]; then
  echo "$src has local changes" >&2
  exit 1
fi
# Chromium's sysroot (use_sysroot=true): a Debian bullseye root whose
# tarball checksum Chromium pins in sysroots.json.
case " $GN_ARGS " in
  *" use_sysroot=true "*) python3 "$src/build/linux/sysroot_scripts/install-sysroot.py" --arch=amd64 ;;
esac
started=$(date -u +%FT%TZ)
marker="$work/.build-started"
touch "$marker"
status=0
# Nothing from the caller's environment may change the build (rusty_v8's
# build script reads these), and no compiler cache: every object is
# compiled from the pinned sources by this build.
(
  cd "$src"
  env -u CCACHE -u SCCACHE -u CLANG_BASE_PATH -u CXXSTDLIB -u DENO_TRYBUILD -u DOCS_RS -u GN \
    -u NINJA -u RUSTY_V8_ARCHIVE -u RUSTY_V8_MIRROR -u RUSTY_V8_SRC_BINDING_PATH \
    -u V8_FORCE_DEBUG -u DISABLE_CLANG -u EXTRA_GN_ARGS -u RUSTFLAGS -u CARGO_ENCODED_RUSTFLAGS \
    CCACHE_DISABLE=1 SCCACHE_DISABLE=1 V8_FROM_SOURCE=1 PRINT_GN_ARGS=1 GN_ARGS="$GN_ARGS" \
    cargo build --release --locked --features "$CARGO_FEATURES"
) >"$out/cargo.log" 2>&1 || status=$?
gn_out="$src/target/release/gn_out"
archive="$gn_out/obj/librusty_v8.a"
if [ "$status" != 0 ]; then
  # rusty_v8's last step generates Rust bindings with bindgen, which needs
  # libclang. NextRS does not use them (the crate's shipped bindings are
  # used with RUSTY_V8_ARCHIVE), so that failure alone is accepted, and
  # only once the library was written by this build.
  if grep -q 'Unable to find libclang\|Unable to generate bindings' "$out/cargo.log" &&
    [ "$archive" -nt "$marker" ]; then
    echo "note: rusty_v8's bindgen step failed (no libclang); the library was built" >&2
  else
    tail -40 "$out/cargo.log" >&2
    exit "$status"
  fi
fi
finished=$(date -u +%FT%TZ)
cp "$gn_out/args.gn" "$out/args.gn"
dupes=$(sed -n 's/^\([a-z_0-9]*\) = .*/\1/p' "$out/args.gn" | sort | uniq -d)
[ -z "$dupes" ] || { echo "args.gn sets these more than once: $dupes" >&2; exit 1; }
for arg in $GN_ARGS; do
  grep -qx "${arg%%=*} = ${arg#*=}" "$out/args.gn" || {
    echo "args.gn does not set $arg" >&2
    exit 1
  }
done
grep -A3 '^\[v8 ' "$out/cargo.log" | grep -v '^--$' >"$out/gn-args.txt" || true
cp "$archive" "$out/$ARCHIVE"
gzip -n -9 -c "$out/$ARCHIVE" >"$out/$ARCHIVE.gz"
GLIBC_MAX=$GLIBC_MAX "$here/check.sh" "$out/$ARCHIVE"
(cd "$out" && sha256sum "$ARCHIVE" "$ARCHIVE.gz" >SHA256SUMS)
sha=$(sha256sum "$out/$ARCHIVE" | cut -d' ' -f1)
gz_sha=$(sha256sum "$out/$ARCHIVE.gz" | cut -d' ' -f1)
clang="$src/target/release/clang/bin/clang"
[ -x "$clang" ] || clang=$(find "$src/target" -path '*/clang/bin/clang' -type f 2>/dev/null | head -1)
version() { "$@" 2>/dev/null | head -1 || echo unknown; }
sysroot_sha=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["bullseye_amd64"]["Sha256Sum"])' \
  "$src/build/linux/sysroot_scripts/sysroots.json" 2>/dev/null || echo none)
cat >"$out/BUILD-INFO.json" <<JSON
{
  "archive": "$ARCHIVE",
  "archive_sha256": "$sha",
  "archive_gz_sha256": "$gz_sha",
  "archive_bytes": $(stat -c %s "$out/$ARCHIVE"),
  "v8_crate_version": "$V8_CRATE_VERSION",
  "rusty_v8_commit": "$RUSTY_V8_COMMIT",
  "v8_commit": "$V8_COMMIT",
  "submodules_sha256": "$submodules",
  "gn_args_added": "$GN_ARGS",
  "args_gn_sha256": "$(sha256sum "$out/args.gn" | cut -d' ' -f1)",
  "cargo_features": "$CARGO_FEATURES",
  "target": "$TARGET",
  "sysroot_tarball_sha256": "$sysroot_sha",
  "clang": "$(version "$clang" --version)",
  "gn": "$(version "$src/target/release/ninja_gn_binaries/gn/gn" --version)",
  "ninja": "$(version "$src/target/release/ninja_gn_binaries/ninja/ninja" --version)",
  "rustc": "$(cd "$src" && version rustc --version)",
  "build_script_status": $status,
  "fresh_clone": $fresh,
  "cc_wrapper": "$(sed -n 's/^cc_wrapper = //p' "$out/args.gn" | tr -d '"') (CCACHE_DISABLE=1: pass-through)",
  "builder_host": "$(uname -srm)",
  "started": "$started",
  "finished": "$finished",
  "nextrs_commit": "$(git -C "$root" rev-parse HEAD)"
}
JSON
cat "$out/SHA256SUMS"
echo "pin.env: ARCHIVE_SHA256=$sha ARCHIVE_GZ_SHA256=$gz_sha"
