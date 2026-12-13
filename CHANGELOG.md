# Changelog

Notable changes to NextRS, newest first. Every version so far is an
experimental prerelease. Each release's full notes, with its validation,
known limitations and checksums, are on
[GitHub Releases](https://github.com/nextrs-sh/nextrs/releases); the notes
of rc.2 and later are also in [`release/`](release/README.md).

## 0.1.0-rc.6

Notes: [`release/v0.1.0-rc.6-release-notes.md`](release/v0.1.0-rc.6-release-notes.md).
"Security and Production Resilience". An experimental prerelease, like
every version so far. **Defaults changed:** forwarded headers are removed
unless they come from `--trusted-proxy`, and V8 heaps follow a container's
memory limit. Read [`docs/upgrading.md`](docs/upgrading.md) before
upgrading.

### Security

- Fixes for the vulnerabilities described in the advisories published with
  this release: [GHSA-5f9r-r83x-63j8](https://github.com/nextrs-sh/nextrs/security/advisories/GHSA-5f9r-r83x-63j8), [GHSA-4hfq-35mp-grf2](https://github.com/nextrs-sh/nextrs/security/advisories/GHSA-4hfq-35mp-grf2), [GHSA-w8pv-c429-58rm](https://github.com/nextrs-sh/nextrs/security/advisories/GHSA-w8pv-c429-58rm), [GHSA-5xw7-x7c2-p2hq](https://github.com/nextrs-sh/nextrs/security/advisories/GHSA-5xw7-x7c2-p2hq),
  [GHSA-qqgh-7xxm-8h7w](https://github.com/nextrs-sh/nextrs/security/advisories/GHSA-qqgh-7xxm-8h7w). Upgrade every deployment.
- **Forwarded headers are trusted only from `--trusted-proxy`.**
  `X-Forwarded-*`, `Forwarded`, `X-Real-IP` and the client-address headers
  CDNs set are removed from every other connection, and the first request
  that had any logs a warning. `--pass-forwarded-headers` keeps rc.5's
  behaviour ([reverse proxies](docs/configuration.md#reverse-proxies)).
- **Unsupported features need explicit acknowledgments.** With
  `--allow-unsupported`, edge-runtime middleware also needs
  `--skip-middleware`, and `skipProxyUrlNormalize` with a proxy needs
  `--ignore-skip-proxy-url-normalize`.
- **`--v8-flags` is checked:** heap and garbage-collector tuning flags are
  accepted, other flags need `--allow-unsafe-v8-flags`, and flags that
  expose engine internals, remove WebAssembly bounds checks or fix the hash
  seed are refused.
- The V8 library is built from source with a seeded array-index hash, and
  the build refuses any library other than the pinned one.
- `crypto.pbkdf2` work per call is limited (`ERR_NEXTRS_CRYPTO_LIMIT`), and
  `Function.prototype.call`, `apply` and `bind` cannot be replaced by
  assignment.
- A rewrite to another origin that the network policy refuses answers a
  fixed text; the reason and the origin go to the log. Image warnings omit
  query strings.

### Changed

- **V8 heaps follow a container's memory limit** by default (as
  `--js-heap-limit auto`), and a limit too small for the isolates' minimum
  heaps refuses to start with the figures. `--profile performance` keeps
  V8's own sizing.
- Under a container limit, the image budgets default to a quarter, an
  eighth and a sixteenth of it.
- `--cache-max-memory` counts entry keys and the bookkeeping of evicted
  pages.
- Request bodies read for the proxy or a rewrite to another origin answer
  `408` after `--request-timeout`; a new `--request-body-idle-timeout`
  (30 s) fails a stalled body; proxy-buffered bodies share a bound without
  `--native-buffer-budget`.
- Static files above 4 MiB stream. More than 2,048 response header lines
  answer `502`.
- A cancelled request counts against its isolate until its JavaScript
  settles; a request whose client left before it started is not run.
- An isolate blocked in native code is replaced 30 s after its
  termination, and shutdown no longer waits for it.
- The metrics listener accepts at most 16 connections and has deadlines.
- Invalid durations are start errors.
- `nextrs doctor` accepts every `nextrs start` option and checks container
  memory sizing (`--container-memory`), the sum of the memory budgets,
  `--v8-flags`, the metrics address, network exceptions, the
  acknowledgments and trusted-proxy reachability.

### Fixed

- Request targets with raw non-ASCII bytes answer `400`, and dotfiles under
  `public/` are not served, as `next start` does.
- Template-path parameters follow `next start`.
- A Pages Router edge route's `501` names `export const config`.
- A scaled JPEG transformation reserves, against `--image-memory-budget`,
  the coefficient rows its decoder may queue; it could use more than it
  reserved.

### Documentation

- A security model in the README, a new [upgrading guide](docs/upgrading.md),
  a threat model, and the reverse-proxy and container-sizing sections of
  the deployment guide.

### Tests and CI

- Regression tests for each fixed vulnerability; a weekly dependency audit
  and Dependabot for GitHub Actions; the release workflow verifies the V8
  library, the packages and the artifacts against the build job's hashes.

## 0.1.0-rc.5

Notes: [`release/v0.1.0-rc.5-release-notes.md`](release/v0.1.0-rc.5-release-notes.md).
"Compatibility Expansion II and Runtime Hardening". An experimental
prerelease, like every version so far. No `nextrs start` option default
changed: the new capabilities are opt-in (`--net-allow tcp://…`,
`--load-env`, `--allow-traced-files`), and memory reclamation stays off by
default. The edge runtime stays unsupported.

### Added

- **Outbound TCP and TLS client sockets** (experimental): `node:net`,
  `node:tls` (direct and STARTTLS), `dns.lookup` and `node:assert`, for
  database and Redis clients. A socket reaches only a destination that a
  new rule form, `--net-allow tcp://host:port`, names (a fetch rule never
  allows a socket, nor a `tcp` rule a fetch), with `fetch`'s address
  checks. Certificates are always
  verified (against the built-in roots, `--net-ca-file` or the
  connection's `ca`); `rejectUnauthorized: false` is refused unless the
  operator lists the destination with `--net-tls-insecure`. Limits:
  `--net-max-sockets` (64 per isolate) and `--net-connect-timeout` (10 s).
  The four modules are compiled on their first `require` or `import` in
  each isolate. Metrics: `nextrs_socket_*`, `nextrs_sockets_open`,
  `nextrs_dns_lookups_total`.
  No listening servers, UDP or `dns.resolve*`
  ([outbound network](docs/configuration.md#outbound-network)).
- **ES modules** (experimental): packages whose server code is ES modules,
  `import()` and static imports from `node_modules`, `node:` built-ins as
  ES modules, and `require()` of ES modules (without top-level `await`, as
  in Node 22.12+), resolved as Node.js 22 resolves them. Only files the
  read policy allows load; `data:`, `http(s):` and `.wasm` imports and
  native addons are refused. Custom cache handlers may be ES modules.
- **`next/og` images at request time** (experimental): a dynamic
  `opengraph-image`, `icon` or a route handler returning `ImageResponse`
  renders with `@vercel/og`'s WebAssembly renderer, with the same status,
  headers and PNG bytes as `next start` without `sharp`. `nextrs start`
  and `nextrs doctor` name these routes (`NEXTRS-DOC-225`); a font read
  from the project needs `--allow-traced-files`.
- **`--load-env`** (off by default): loads the project's
  `.env.production.local`, `.env.local`, `.env.production` and `.env` as
  `next start` does (same precedence and `$NAME` expansion). Values passed
  with `--js-env` win; values are never logged. `nextrs doctor
  --load-env` checks the files. Without it, `nextrs start` names the
  `.env` files whose variables are not passed (names only).
- **`--allow-traced-files`** (off by default): JavaScript may read the
  single project data files (fonts, images, documents, data) the build's
  output file traces list; never directories, dotfiles, env files,
  private keys, code or configuration formats.
- **More of Node's built-ins:** `diagnostics_channel` (channels, stores,
  tracing channels, per isolate), `node:constants` and `os.constants`,
  `os.hostname()`, `os.release()`, `os.homedir()` and `os.cpus()` (host
  values), `fs.write`/`writeSync`/`fsync`/`fsyncSync` on standard output
  and error (pino's default destination), and
  `worker_threads.markAsUncloneable` (undici). mysql2, redis, ioredis and
  undici no longer fail while loading.
- **`nextrs doctor`** warns about intercepting routes outside the proxy
  matcher whose intercepted pages it covers (`NEXTRS-DOC-224`).

### Changed

- Methods other than `GET` and `HEAD` on `public/` files answer `405` with
  `Allow: GET, HEAD` (as `/_next/static` files already did) instead of the
  not-found page. `next start` sets the same status and header but then
  answers `500`; the difference is documented.
- With memory reclamation enabled (`--memory-reclaim-idle`,
  `--memory-pressure-reclaim`, or `--profile balanced` / `low-memory`),
  the native allocator also returns its free memory to the system after
  each isolate replacement (not after a failed bootstrap). An isolate's
  thread leaves what it freed in glibc's arena when it exits. Without
  reclamation (the default) nothing changes. Count:
  `nextrs_executor_allocator_trims_after_replacement_total`.
- **A Node.js module NextRS does not implement has Node's shape:** its
  functions and classes exist and throw `ERR_NEXTRS_UNSUPPORTED` when
  called, its constants have Node's values, and other names are
  `undefined` (before, every name read as a throwing function).
- **`require()` resolves as Node 22 does:** package `imports` (`#…`)
  resolve, `.cjs` is no longer probed, a missing `exports` target is
  `MODULE_NOT_FOUND`, and bare `test` and `sqlite` resolve as packages.
- **Memory admission at `critical`:** when the running requests have all
  ended their responses and only finish post-response work (`waitUntil`,
  `after()`), a new request waits in the queue (bounded by `--max-queued`
  and `--queue-timeout`) instead of being refused (#78).
- An edge-runtime route's `501` names the edge runtime (#80).

### Fixed

- **Cache revalidation after a wall-clock step** (#58): the shared data
  and ISR cache stamped entries and tag revalidations with the wall clock,
  while Next.js judges them on `performance.timeOrigin +
  performance.now()`, and each isolate took its time origin from the wall
  clock when it started. After the wall clock stepped (an NTP step,
  `date -s`, a VM restored from a snapshot), a step forward served a
  `revalidateTag(tag, { expire: 0 })` entry once more, and a step back
  kept `revalidateTag` from expiring entries written before it and made a
  time-based ISR page regenerate on almost every request. (`next start`
  behaves the same.) The cache and every isolate now share one clock per
  process, anchored to the wall clock at startup and advanced by the
  monotonic clock, so a step no longer changes any cache decision.
  `Date.now()` is unchanged. With `--cache-dir`, a restarted server
  continues the persisted cache's timeline when its times are ahead of the
  wall clock (by at most 7 days).
- **Pages Router edge routes:** a Pages Router page or API route with
  `export const config = { runtime: "edge" }` was taken for a Node.js route:
  with `--js-runtime embedded-v8` it answered `500`, and `nextrs doctor`
  did not list it with the edge-runtime routes. It now answers the edge
  route `501`, like an App Router edge route, and doctor reports it
  (`NEXTRS-DOC-217`).
- **Segment prefetch misses:** a segment prefetch for a segment the
  prerender does not hold answers `next start`'s empty `404` with
  `x-nextjs-postponed: 2` instead of `501`; the segment header is read
  only with `next-router-prefetch: 1`, as in `next start` (otherwise the
  full payload is served).
- **`i18n` with a path `assetPrefix`:** assets requested under the prefix
  (`/cdn/_next/static/...`) were given the default locale and answered
  `404`; the prefix is now stripped before locale routing, as
  `next start` strips it.
- **`generateEtags: false`** now also removes the ETag of `/_next/static`
  and `public/` files, as `next start` does.
- **`process.env.PORT` and `process.env.__NEXT_PRIVATE_ORIGIN`** are set
  from `--port` and `--host`, as `next start` sets them, so Next's default
  `metadataBase` names the server's port instead of `3000`. Server Action
  redirects to that origin are served in-process.
- **Per-isolate V8 heap metrics on an idle isolate:** the heap figures
  were sampled only while the isolate ran event-loop turns, so after V8
  had shrunk an idle isolate's heap the metrics kept the figure from under
  load. They are now also recorded after every full GC.
  `nextrs_executor_heap_total_bytes` is described as the heap
  *committed* (V8's `total_heap_size`, including free space and both
  young-generation semispaces), not *reserved*; its name and value are
  unchanged.
- **Content-Type of static files** is `next start`'s (its `send`
  package's); PDF, MP4, CSV, `.webmanifest` and many other types were
  served as `application/octet-stream`.
- **`next.config` `headers()` and proxy response headers** now override
  Content-Type, Cache-Control, ETag, Last-Modified and Accept-Ranges on
  static files, as in `next start`; they were silently dropped.
- **`fetch` with `Content-Length` or `Host`:** an explicit
  `Content-Length` is honoured (a streamed body is sent with it instead of
  chunked) and a `Host` header is accepted and not sent, as by Node's
  `fetch` (the AWS SDK's `FetchHttpHandler` failed).
- **`Vary` on interceptable paths:** when an interception rewrite's
  pattern could not be evaluated (regex backtracking limit), the response
  left `Next-Url` out of `Vary`; it now includes it.
- **`nextrs doctor`'s Node.js note** (`NEXTRS-DOC-307`) no longer lists
  `net`, `dns` and `vm` among the unavailable modules.
- **Keep-alive after a request body left unread** (#116): a response that left
  before the request body was read to its end (a route that ignores the
  body, an isolate that failed while reading it, a response streamed before
  the body ended) could omit `Connection: close` although the server then
  closed the connection, so a keep-alive client reusing it lost its next
  request (`EPIPE` or `ECONNRESET`). Such a response now always says
  `Connection: close`. A body read to its end keeps the connection
  reusable as before; a small body a route ignores now also closes the
  connection (one reconnect, where it was sometimes kept).
- **`node:vm`:** an exception thrown while the sandbox was copied in was
  lost; it now reaches the caller.

### Security

- **Routing fails closed:** a request for which a proxy matcher, a
  `has`/`missing` condition or a `next.config` rule cannot be evaluated
  (regex backtracking limit) is answered `500` without running the route
  (nor the proxy, for rules before it). `next start` keeps evaluating; the difference is documented
  ([security](docs/security.md#proxies-are-not-authorization)).
- **Narrower file grants for custom cache handlers:** a handler's local
  module is readable only when a literal relative `require` or `import`
  reaches it, the build's output file traces list it, and its real path
  is inside the project or workspace root; without `*.nft.json` traces,
  a handler with local modules stops `nextrs start`. A workspace root of
  `/`, or one without a `package.json` or lockfile, grants nothing.
- **Abandoned uploads to the application itself:** a streamed body Next
  sends to its own server (a forwarded Server Action re-POSTs the
  client's upload) ended as if complete when its source failed, so the
  forwarded request could read a truncated body as whole. It now ends
  with an error, as outbound uploads already did.
- **`node:vm` memory safety:** an isolate replaced or stopped while
  `node:vm` contexts were alive could crash the process (a use-after-free
  during the isolate's teardown).
- **Abandoned streamed uploads:** a streamed `fetch` body whose source
  failed or whose fetch was aborted could reach the upstream as a whole
  request; the connection is now dropped instead.

### Tests and CI

- `benchmarks/replacement_retention.mjs` measures the memory each isolate
  replacement leaves behind, side by side for several configurations (#82).
- CI compares NextRS with `next start` on real services: postgres.js,
  pg, drizzle-orm, Prisma 7, mongodb and mysql2 (TLS) on PostgreSQL, MySQL
  and MongoDB; node-redis, ioredis and Redis cache handlers; and `next/og`
  images, byte for byte.

## 0.1.0-rc.4

Notes: [`release/v0.1.0-rc.4-release-notes.md`](release/v0.1.0-rc.4-release-notes.md).
"Compatibility Expansion I — App Router, Caching and Runtime Correctness".
An experimental prerelease, like every version so far. No `nextrs start`
option or default changed. The edge runtime stays unsupported (edge
middleware and edge Server Actions refused at startup, edge routes `501`).

### Added

- **Next's `i18n` config with App Router routes** (experimental): such a
  build is no longer refused at startup. Next builds it with a warning and
  does not localize App Router routes; NextRS serves it as `next start`
  does, App Router routes only without a locale prefix or under the
  default locale, Pages Router routes under every locale. `nextrs start`
  logs the warning and `nextrs doctor` reports it (`NEXTRS-DOC-219`).
- **Interception routes** (experimental): `(.)`, `(..)`, `(..)(..)` and
  `(...)` segments, with parallel slots and default pages, dynamic and
  catch-all params and a marker on a dynamic segment. Soft navigations
  are rewritten to the intercepting route from the `Next-URL` header as
  `next start` rewrites them; the executor no longer answers `501` for
  builds that contain them, and Server Actions are routed in them.
- **Custom cache handlers** (experimental): next.config `cacheHandlers`
  and the legacy `cacheHandler`, written in CommonJS as Next's
  documentation writes them, are loaded and called as `next start` calls
  them. With a legacy `cacheHandler`, prerendered pages are served through
  it, as `next start` does, and its revalidations also reach `"use cache"`
  entries. A handler that cannot load (an ES module) stops `nextrs start`
  with its error; clients that need TCP sockets fail when they connect.
  `nextrs doctor` reports custom handlers (`NEXTRS-DOC-210`).
- **`"use cache: private"` and `"use cache: remote"`** are certified:
  private results stay in their request, as with `next start`, and never
  reach the shared cache (tested with concurrent users, soft navigations
  and runtime prefetches, and a scan of the persisted cache).

### Fixed

- A soft navigation (an RSC request with `Next-URL`) to a path an
  interception route intercepts answered `500`, even for a build served
  without the executor: the intercepting route's destination did not
  compile.
- Prerendered pages and RSC payloads for paths that could be intercepted
  now vary on `Next-URL`, as with `next start`, so the client router does
  not reuse a modal's payload for the page or the page's for the modal.
- A build with custom cache handlers answered `500` on every App Router
  request ("Module loading is not supported").
- `cacheMaxMemorySize: 0` did not turn `"use cache"` caching off.
- A promise rejected inside `vm.runInNewContext` (even one handled later)
  crashed the whole process with a segmentation fault; vm contexts now
  share the main realm's rejection tracking, as in Node.

## 0.1.0-rc.3

Notes: [`release/v0.1.0-rc.3-release-notes.md`](release/v0.1.0-rc.3-release-notes.md).
An experimental prerelease, like every version so far. `nextrs start`
behaves as in rc.2 unless you pass one of the new options; no default
changed.

### Added

- **`nextrs doctor`:** read-only checks of whether a project and its
  production build suit NextRS (environment, build, compatibility, Node.js
  API use, the planned runtime options), with stable finding codes, JSON
  output and exit codes ([doctor](docs/cli/doctor.md)).
- **Memory settings for containers,** all opt-in:
  `--js-heap-limit auto` (a V8 heap budget sized from the container's
  memory limit), `--memory-reclaim-idle` and `--memory-pressure-reclaim`
  (garbage collection and returning free native memory after load and
  under pressure), `--malloc-arena-max`, and the `--profile balanced` and
  `--profile low-memory` presets
  ([memory](docs/configuration.md#memory)).
- **`If-Match` and `If-Unmodified-Since`** are evaluated for
  `/_next/static` and `public/` files; a failed precondition is a `412`.
- Metrics for the serving stage, streamed gzip, cache transfers, memory
  reclamation, admission, nested requests and the native buffer budget.

### Improved

- **Idle CPU:** each isolate's heartbeat is event-driven instead of a
  25 ms timer.
- **Fewer allocations and copies:** multipart bodies are parsed in place;
  cache entries are serialized outside the shared store's lock and
  without a copy of the value; prerendered responses build their headers
  once; the parsed build metadata is freed once the server is built.
- An isolate reuses its decoded copy of an unchanged response-cache entry
  instead of decoding it on every request (RSC payloads of ISR and
  Partial Prerendering pages).
- **Nested requests** (a Server Action or `res.revalidate` calling its own
  server) take a bounded extra slot instead of queueing behind the request
  that made them.

### Fixed

- `performance.timeOrigin` could be early by a scheduling delay for an
  isolate's whole life, so with several isolates a `revalidateTag` was
  sometimes not visible on one of them until that delay had passed.

### Security and reliability

- `url` 2.5.8 → 2.5.9 (RUSTSEC-2026-0592, a stack overflow in
  `Url::origin()` on nested `blob:` URLs).
- Nested requests are bounded per isolate and over the pool; a nested
  fetch beyond the bound fails at once instead of waiting.
- The release workflow's third-party actions are pinned to commits.

### Experimental

Off by default and in every profile; for testing, not yet for production
([resource controls](docs/configuration.md#resource-controls-experimental-opt-in)):

- memory-aware request admission (`--memory-admission` and its options,
  with sampled or committed accounting and an optional emergency state);
- an ArrayBuffer memory budget over all isolates
  (`--js-external-memory-limit`);
- a native buffer budget for static files, prerendered bodies and proxy
  request bodies (`--native-buffer-budget`), with large files streamed
  in budgeted chunks;
- file-backed prerendered output with a bounded in-memory cache
  (`--prerender-cache`);
- a young-generation floor for CPU experiments (`--js-young-semi-space`).

### Known limitations

- **No validated container size.** Behaviour in small containers (256 MiB
  to 1 GiB) under sustained load has not yet been measured on dedicated
  hardware, and no deployment size is recommended. A V8 heap limit is not
  a process memory limit, the budgets are independent of each other, and
  process-fatal failures (one very large allocation, the kernel's OOM
  kill) remain possible with every control on.
- The ArrayBuffer budget does not cover `TextEncoder`,
  `Buffer.from(string)` or resizable ArrayBuffers.
- A slow client can hold its share of the native buffer budget while it
  sends a proxied request body; without a budget, static files are read
  whole into memory for each response.
- Everything listed under the release guide's
  [known limitations](release/README.md#18-known-limitations) still
  applies.

### Documentation

- Public documentation moved from `engineering/` to [`docs/`](docs/README.md),
  with new getting-started, deployment, troubleshooting and CLI pages, a
  capability roadmap, and a [contributing guide](CONTRIBUTING.md). The old
  pages remain as redirects.
- [Benchmark methodology](benchmarks/methodology.md) and an index of the
  [published results](benchmarks/README.md#published-results).

## 0.1.0-rc.2 (2026-11-21)

Notes: [`release/v0.1.0-rc.2-release-notes.md`](release/v0.1.0-rc.2-release-notes.md).

- Builds with a Next.js **deployment ID** are served instead of refused.
- **Gzip response compression,** as `next start` does, with a bounded
  cache of the compressed copies of immutable responses
  (`--compression-cache`, 32 MiB by default).
- **HTTP byte ranges** for static and `public/` files.
- **RSC requests to route handlers** behave as on `next start`.

## 0.1.0-rc.1 (2026-11-20)

The first release candidate: App Router and Pages Router rendering
through Next.js's compiled handlers in embedded V8, Server Actions, ISR,
`proxy.ts` and middleware on the Node.js runtime, `next/image` optimization
in Rust, a shared data and response cache, outbound `fetch` behind an
allowlist, and health, readiness and metrics endpoints. Published on
GitHub Releases and on npm as `@nextrs/cli`.

An earlier rc.1 build (binary SHA-256 `621da204…e34bfc`) read JavaScript
from the build machine at run time and was withdrawn;
[`release/WITHDRAWN.txt`](release/WITHDRAWN.txt) lists it, and the
packaging scripts refuse it.
