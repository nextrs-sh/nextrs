# Development

How to set up a development environment, build NextRS and run its checks.
The [contributing guide](../../CONTRIBUTING.md) covers the workflow; this
page covers the tools.

- [Requirements](#requirements)
- [Workspace layout](#workspace-layout)
- [Build from source](#build-from-source)
- [JavaScript workspaces](#javascript-workspaces)
- [Checks before a pull request](#checks-before-a-pull-request)
- [Benchmarks](#benchmarks)

## Requirements

| Tool | Version | Used for |
|---|---|---|
| Linux x86_64 | glibc 2.35+ | The only tested and released platform. Other platforms may build but are untested. |
| Rust | 1.98.0, with `rustfmt` and `clippy` | The toolchain CI and releases pin (`.github/workflows/`). The crates declare `rust-version = "1.88"`, but only 1.98.0 is tested. |
| Node.js | 20.9 or later for `next build`; CI uses 22.20.0 | Building the fixtures, the comparison suites, the browser suites and the benchmark drivers. |
| Network access | first build | `rusty_v8` downloads a prebuilt static V8 library. |

The test fixtures pin Next.js 16.4.6 and React 19.3.1 in their lockfiles.
`cargo test` links V8, so the first build takes a while and needs several
GiB of disk under `target/`.

## Workspace layout

The Cargo workspace (`Cargo.toml`) has five crates under `crates/`; see the
[contributor architecture guide](architecture.md#repository-structure) for
what each does. Three Rust projects are deliberately outside the workspace
and build on their own:

- `benchmarks/loadgen`, the load generator (`--manifest-path
  benchmarks/loadgen/Cargo.toml`);
- `experiments/js-runtime` and `experiments/javascriptcore`, the engine
  experiments (they link other JavaScript engines).

## Build from source

For contributors, or to try a change before it is released. The release
channels (npm and GitHub Releases) never build from source.

**You need:** Linux x86_64 (the tested platform; other platforms may build
but are untested), Rust 1.98.0 (the toolchain CI and releases use), Node.js
20.9 or later for `next build`, and network access for the first build,
which downloads a prebuilt V8 library.

```bash
# 1. Build the CLI (V8 is linked statically, so this takes a while)
git clone https://github.com/nextrs-sh/nextrs.git
cd nextrs
cargo build --release -p nextrs-cli

# 2. Build the example application with Next.js
(cd fixtures/next-app && npm ci && npx next build)

# 3. Serve it
./target/release/nextrs start fixtures/next-app --port 3001 --js-runtime embedded-v8
```

Then try `curl -i http://127.0.0.1:3001/` (a prerendered page, served from
Rust) and `curl -i http://127.0.0.1:3001/books/42` (a dynamic page, rendered
by Next.js in V8).

- **If the build runs out of memory,** limit parallel jobs:
  `cargo build --release -j 2 -p nextrs-cli`.
- **A source build includes unreleased work,** such as `nextrs doctor`
  before 0.1.0-rc.3 is published.
- **Release binaries** are built with `cargo build --locked --profile dist`;
  see [testing](testing.md) for the checks every change must pass.
- NextRS is not published on crates.io; the crate named `nextrs` there is
  an unrelated project.

## JavaScript workspaces

There is no root `package.json`. Each JavaScript project installs on its
own, with `npm ci` against its committed lockfile:

| Directory | What it is |
|---|---|
| `fixtures/*` | Next.js applications the suites build and compare (`npm ci && npx next build`) |
| `tests/browser` | Chromium suites (playwright-core); install the browser with `npx playwright-core install chromium-headless-shell` |
| `packages/cli` | The npm package `@nextrs/cli`: a POSIX `sh` launcher; the binary is added at packaging time ([distribution](../distribution.md)) |
| `packages/next-adapter` | The Next.js Deployment Adapter that writes `.next/nextrs/build-output.json` |
| `crates/nextrs-runtime/js` | The runtime's own JavaScript, compiled into the binary; `vendor/` holds pinned, unmodified copies of Deno extension sources and npm polyfills, checked by the `embedded_js` tests |

## Checks before a pull request

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
python3 scripts/governance-check.py     # repository policy: no internal artifacts, secrets or large files
```

Changes to serving behaviour should also pass the comparison suites
against `next start`. [Testing](testing.md) explains every suite and how to
run it, including the tests that need a real fixture build.

## Benchmarks

The benchmark drivers, their method and how to reproduce the published
results are in [`benchmarks/`](../../benchmarks/README.md). New output
under `benchmarks/results/` is ignored by git; commit results only as
published evidence ([repository policy](repository-policy.md)).
