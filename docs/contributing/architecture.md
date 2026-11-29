# Architecture for contributors

Where each part of NextRS lives, and the research behind its design. For
how a request is served (the request lifecycle, the isolate pool, the
cache, networking and images), read the public
[architecture](../architecture.md) first.

## Repository structure

| Path | Responsibility |
|---|---|
| [`crates/nextrs-adapter`](../../crates/nextrs-adapter/) | Reads `.next` (Deployment Adapter output or internal manifests) into one build model with diagnostics |
| [`crates/nextrs-server`](../../crates/nextrs-server/) | axum HTTP server: routing, static and prerendered output, `/_next/image`, dispatch of dynamic routes to the executor |
| [`crates/nextrs-runtime`](../../crates/nextrs-runtime/) | Experimental embedded V8 executor (`deno_core`, `deno_web`, NextRS Node.js layer, filesystem sandbox, cache, network policy, Web Crypto) |
| [`crates/nextrs-image`](../../crates/nextrs-image/) | Image decoding (Rust decoders only), resizing with sharp's geometry, and encoding |
| [`crates/nextrs-cli`](../../crates/nextrs-cli/) | The `nextrs` binary: `inspect`, `start` and `doctor` |
| [`packages/next-adapter`](../../packages/next-adapter/) | Next.js Deployment Adapter that writes `.next/nextrs/build-output.json` |
| [`fixtures/`](../../fixtures/) | Next.js 16.4.6 fixtures: App Router, Pages Router, hybrid, i18n, proxies and authentication (see [compatibility.md](../compatibility.md#tested-versions-and-fixtures)) |
| [`tests/compat`](../../tests/compat/) | HTTP comparison suites against `next start` |
| [`tests/browser`](../../tests/browser/) | Chromium suites against `next start` |
| [`tests/data`](../../tests/data/) | Redacted `.next` snapshots used by `cargo test` |
| [`scripts`](../../scripts/) | Suite runners, routing vector generator, snapshot tooling |
| [`benchmarks`](../../benchmarks/) | Benchmark and soak drivers, raw results |
| [`experiments`](../../experiments/) | JavaScript engine research (not part of the runtime) |

## Engine experiments

The engine experiments are standalone crates outside the main workspace, so
`cargo test` never builds them.

- [`experiments/js-runtime`](../../experiments/js-runtime/) compares V8
  (`deno_core`) and QuickJS (`rquickjs`) on React SSR, RSC Flight and loading
  real Next.js route bundles. Run it with
  [`run-all.sh`](../../experiments/js-runtime/run-all.sh) after building the
  fixture.
- [`experiments/javascriptcore`](../../experiments/javascriptcore/README.md) is a
  bounded JavaScriptCore spike against the system WebKitGTK library.
- [`experiments/route-handler-harness`](../../experiments/route-handler-harness/harness.cjs)
  is a minimal Node.js host that calls Next.js route handlers directly and
  records the Node built-ins, files and environment variables they use.

