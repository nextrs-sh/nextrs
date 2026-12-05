# Changelog

Notable changes to NextRS, newest first. Every version so far is an
experimental prerelease. Each release's full notes, with its validation,
known limitations and checksums, are on
[GitHub Releases](https://github.com/nextrs-sh/nextrs/releases); the notes
of rc.2 and later are also in [`release/`](release/README.md).

## Unreleased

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

### Changed

- Methods other than `GET` and `HEAD` on `public/` files answer `405` with
  `Allow: GET, HEAD` (as `/_next/static` files already did) instead of the
  not-found page. `next start` sets the same status and header but then
  answers `500`; the difference is documented.
- `node:net`, `node:tls`, `node:dns` and `node:assert` are compiled on
  their first `require` or `import` in each isolate instead of at every
  isolate's bootstrap. An isolate that never loads them keeps about
  260 KiB less V8 heap; the first load costs about 1–2 ms, once per
  isolate. The modules behave as before.
- With memory reclamation enabled (`--memory-reclaim-idle`,
  `--memory-pressure-reclaim`, or `--profile balanced` / `low-memory`),
  the native allocator also returns its free memory to the system after
  each isolate replacement (not after a failed bootstrap). An isolate's
  thread leaves what it freed in glibc's arena when it exits. Without
  reclamation (the default) nothing changes. Count:
  `nextrs_executor_allocator_trims_after_replacement_total`.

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
