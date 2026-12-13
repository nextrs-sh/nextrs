# The pinned V8 library

NextRS links V8 through the `v8` crate (rusty_v8). rusty_v8's prebuilt
static libraries are built with V8's default
`v8_enable_seeded_array_index_hash = false`, so V8 hashes integer-like
strings (`"123456789"`) by their value, and request data can be made to
collide in V8's string table. CI and release builds therefore link a
library built from the same rusty_v8 sources with that argument turned on.
The runtime also gives each process its own hash seed
(`--rehash-snapshot --hash-seed=0`), without which V8 keeps the seed baked
into its startup snapshot.

| File | What it does |
|---|---|
| `pin.env` | The pin: crate version, rusty_v8 and V8 commits, submodule list hash, added GN arguments, glibc floor, the library's and its `.gz` copy's SHA-256, and where it is downloaded from |
| `build.sh WORKDIR OUTDIR` | Builds the library from the pinned sources, verifying them first; writes the library, its `.gz`, `SHA256SUMS` and `BUILD-INFO.json` (sources, GN arguments, toolchain, host, times) |
| `fetch.sh DESTDIR [SOURCE]` | Downloads (or copies) the `.gz`, verifies both checksums and `check.sh`, stores it under `DESTDIR/<sha256>/`, prints `RUSTY_V8_ARCHIVE=…` |
| `check.sh FILE [SHA256]` | Checks a library or a linked `nextrs` binary: seeded hash compiled in; for a library, no glibc 2.38 C23 entry points; for a binary, no glibc symbol above `GLIBC_MAX`. The per-process seed is a behaviour, checked by the `hash_seed` test, not by `check.sh` |

## Building locally

```bash
eval "$(scripts/v8-seeded/fetch.sh ~/.cache/nextrs-v8)"   # sets RUSTY_V8_ARCHIVE
export RUSTY_V8_ARCHIVE NEXTRS_V8_REQUIRE_PINNED=1
cargo test --workspace
```

Without `RUSTY_V8_ARCHIVE` the `v8` crate downloads rusty_v8's prebuilt
library: everything builds, but `hash_seed` and the `executor` test
`colliding_integer_strings_do_not_flood_the_string_table` fail, as they
should.

## How builds are kept on the pinned library

1. **CI and release workflows** run `.github/actions/v8-library` (that is,
   `fetch.sh`) before any cargo command. It sets `RUSTY_V8_ARCHIVE` and
   `NEXTRS_V8_REQUIRE_PINNED=1`.
2. **`crates/nextrs-runtime/build.rs`**: with `NEXTRS_V8_REQUIRE_PINNED=1`,
   the build fails unless `RUSTY_V8_ARCHIVE` is a local file with the
   pinned SHA-256 (and `V8_FROM_SOURCE` is unset). The `v8` crate's own
   build script would otherwise fall back to its prebuilt library without a
   word.
3. **Tests**: `hash_seed` (two processes must hash strings differently) and
   the `executor` flooding test fail on an unseeded library.
4. **The binary**: the release workflow runs `check.sh` on
   `target/dist/nextrs`; `package-release.sh --v8-library` runs it again
   and records the library's name and SHA-256 in `BUILD-INFO.json` and the
   manifest; `publish-release.sh verify` refuses artifacts whose manifest
   does not name the pinned library.

## Updating the library

When the `v8` crate changes (a deno_core or rusty_v8 update), or rusty_v8's
build configuration changes:

1. Update `Cargo.lock` (the deno_core bump brings its `v8`).
2. In `pin.env`, set `V8_CRATE_VERSION`, `RUSTY_V8_COMMIT` (the commit of
   rusty_v8's `v<version>` tag) and `V8_COMMIT` (its `v8` submodule).
3. Confirm that V8 still has the argument and that it still defaults to
   off: `grep -n seeded_array_index_hash v8/BUILD.gn` in the rusty_v8
   checkout. If upstream turns it on in its prebuilts, this whole
   directory can go.
4. Run `build.sh` with a fresh `WORKDIR`. The first run stops at the
   submodule check and names the file to review: review the submodule
   changes (V8, ICU, libc++, Chromium's build and clang), then set
   `SUBMODULES_SHA256` and run it again. About an hour on 8 cores and 20 GB
   of disk.
5. Run the tests with the new library, including `hash_seed`, the
   `executor` flooding test, and build a
   `--profile dist` binary and run `check.sh` on it.
6. Store the `.gz` and its `BUILD-INFO.json` where releases download it
   from, then set `ARCHIVE_SHA256`, `ARCHIVE_GZ_SHA256` and `ARCHIVE_URL`
   in one commit.

Changing `GN_ARGS` or `GLIBC_MAX` follows the same steps.

## What the pin does and does not guarantee

The pin identifies one build by its SHA-256, and its `BUILD-INFO.json`
records what it was made from: the commits, the submodule list, the GN
arguments, the sysroot and the toolchain. Two independent builds from the
same pin (fresh clones in different directories, on one host, no compiler
cache) produced byte-identical libraries. Builds on other hosts are
expected to match as well, since Chromium's toolchain, sysroot and
relative paths are what make the output deterministic, but this has not
been checked yet. `check.sh` and the tests verify the behaviour that
matters here whatever the bytes.
