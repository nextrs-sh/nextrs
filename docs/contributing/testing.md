# Testing

How NextRS is checked against `next start`, how to run the checks, and how
the benchmarks and soaks are measured.

- [Rust checks](#rust-checks)
- [Comparison suites](#comparison-suites)
- [Running a comparison by hand](#running-a-comparison-by-hand)
- [Oracle checks and negative controls](#oracle-checks-and-negative-controls)
- [Continuous integration](#continuous-integration)
- [Benchmarks and soaks](#benchmarks-and-soaks)

## Rust checks

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

`cargo test` links V8 through `nextrs-runtime`. The unit and HTTP tests use
[`tests/data`](../../tests/data/), redacted snapshots of real Next.js 16.4.3
`.next` output (default and adapter builds), so they do not need Node.js.
The executor's own tests (backpressure, supervision and fault injection,
deadlines, the isolate pool, request bodies) use small handler fixtures and
need no Next.js build. Outbound fetch is tested against local upstreams
only, never public services.

Tests that need the real fixture build are ignored by default. They cover
dynamic routes, the proxy, and reliability over real sockets: slow and
disconnecting clients, body limits, overload, CPU stalls and shutdown, plus
process memory with paused clients.

```bash
(cd fixtures/next-app && npm ci && npx next build)
cargo test -p nextrs-server --test dynamic --test reliability --test memory --test proxy -- --ignored
```

[`scripts/snapshot-build.mjs`](../../scripts/snapshot-build.mjs) regenerates a
snapshot from a `.next` directory and replaces build-time secrets with
placeholders.

## Comparison suites

A response counts as compatible only when it matches what `next start`
returns for the same build. [`scripts/compat-suite.sh`](../../scripts/compat-suite.sh)
builds the fixtures (optionally against another Next.js version, in a
temporary copy) and runs the suites against both servers:

```bash
scripts/compat-suite.sh --isolates 1 --out compat-out \
  --browser --cache-components --intercept --proxy --proxy-combinations --images --pages --og
scripts/realworld-suite.sh --isolates 1 --out realworld-out --browser
```

`--next 16.4.5` runs the same suites against another Next.js release;
`--only-images`, `--only-pages` and `--only-og` run the image, the Pages
Router or the `next/og` suites alone, `--only-i18n` the native i18n
suites. `--adapter` also builds the
Pages Router, hybrid and i18n fixtures with the deployment adapter and runs
the same suites on those builds (next start serving the same build).
`--deployment-id ID` builds every fixture with `NEXT_DEPLOYMENT_ID=ID`
(starting `next start` with it too) and adds the deployment ID suites.
The suite listens on ten consecutive ports from a random free base;
`NEXTRS_COMPAT_PORT_BASE=PORT` fixes the base instead, to keep several runs
on one host apart (the ten ports must be free).

| Suite | What it checks |
|---|---|
| [`compare.mjs`](../../tests/compat/compare.mjs) | Status, headers and body of every fixture case against `next start`. An explicit `501` is reported as UNSUPPORTED, never as a match |
| [`semantic.mjs`](../../tests/compat/semantic.mjs) | Server-rendered DOM and the parsed RSC Flight tree, for output that is equivalent but chunked differently |
| [`isolation.mjs`](../../tests/compat/isolation.mjs) | Many overlapping requests with unique headers, cookies and params, plus client aborts: no request may see another's data |
| [`streaming.mjs`](../../tests/compat/streaming.mjs) | The Suspense shell reaches the client before the delayed boundary content; with `--encoding gzip`, also when the response is gzip-compressed and decoded as it arrives |
| [`http-rc2.mjs`](../../tests/compat/http-rc2.mjs) | RSC requests to route handlers and pages (methods, router headers, queries, malformed `rsc` values: status and `_rsc` redirect target equal to `next start`'s); byte ranges on a static file (equal to `next start`, or one of the listed RFC 9110 differences, every `206`/`416` checked against the file); gzip copies of prerendered pages, RSC payloads and static files identical across requests and decoding to `next start`'s bytes, dynamic output still streamed |
| [`deployment-id.mjs`](../../tests/compat/deployment-id.mjs) | A `deploymentId` build (`--deployment-id ID`): `x-nextjs-deployment-id` per request kind (document, RSC, prefetch, HEAD, another deployment's client, unmatched paths, static files, Server Actions), `data-dpl-id` and `?dpl=` assets, no build ID in RSC payloads |
| [`features.mjs`](../../tests/compat/features.mjs) | Isolation beyond headers: `React.cache`, concurrent Suspense, error boundaries, `after()`, concurrent uploads, and the intended scope of `unstable_cache` |
| [`data.mjs`](../../tests/compat/data.mjs) | Server-side `fetch` and the data cache through a local upstream ([`upstream.mjs`](../../tests/compat/upstream.mjs)) that counts requests: caching modes, revalidation, tags, cache identity, dedupe, errors, cancellation, sharing across isolates |
| [`restart.mjs`](../../tests/compat/restart.mjs) | Cache persistence across a restart of both servers: data entries and an ISR page |
| [`isr.mjs`](../../tests/compat/isr.mjs) | Fresh and stale serving, background regeneration, on-demand params, ISR route handlers, 100 concurrent requests on a stale page, failed regeneration, Server Actions that revalidate, visibility in every isolate, private routes and cache poisoning attempts |
| [`intercept.mjs`](../../tests/compat/intercept.mjs) | Interception routes ([`next-intercept`](../../fixtures/next-intercept/), default and `basePath` builds): document and RSC requests with and without `Next-URL` from each intercepting level, prefetches and segment prefetches, the intercepting routes' own paths, `Vary`, `x-nextjs-rewritten-path`, a dynamic-segment marker, route groups around and inside intercepting segments, a Server Action and route handler in the same build, a Server Action from an intercepting route that expires a tag the page and its intercepting route read, 240 overlapping requests that differ only by `Next-URL` and identity, and a proxy rewriting onto the interception routes (soft navigations sent as the client router sends them; two known differences in the `_rsc` redirect after a proxy rewrite) |
| [`cache-components.mjs`](../../tests/compat/cache-components.mjs) | `"use cache"`, `cacheLife` and `cacheTag`, sharing across isolates, metadata in `<head>` for HTML-limited bots, and an entry across a restart |
| [`cache-private.mjs`](../../tests/compat/cache-private.mjs) | `"use cache: private"` with 40 concurrent users (cookies and headers), anonymous after a user, soft navigations and runtime prefetches, deduplication within a request; `"use cache: remote"`; a scan of NextRS's persisted cache for every identity used (with a positive control and a self-test of the scan) |
| [`cache-intercept.mjs`](../../tests/compat/cache-intercept.mjs) | Interception routes in a Cache Components build ([`next-cache-components`](../../fixtures/next-cache-components/) `app/album`): which page answers for hard, soft (with and without `Next-URL`) and prefetch requests in an interleaved order, `Vary`, a page and its intercepting route sharing one `"use cache"` entry, and concurrent soft navigations of two users each seeing its own `"use cache: private"` value |
| [`cache-handlers.mjs`](../../tests/compat/cache-handlers.mjs) | Custom `cacheHandlers` and `cacheHandler` ([`next-cache-handlers`](../../fixtures/next-cache-handlers/): default, `cacheMaxMemorySize: 0`, legacy handler only): every handler call compared with `next start`'s, cached values, `revalidateTag` and `revalidatePath` through the handlers, a prerendered page served through a legacy handler; `compat-suite.sh` also runs the default build's suite again after NextRS replaced its isolate (handlers reloaded, state empty, as after a `next start` restart) |
| [`redis-clients.mjs`](../../tests/compat/redis-clients.mjs) | node-redis and ioredis ([`next-ecosystem-redis`](../../fixtures/next-ecosystem-redis/)) against real Redis servers, 1 and 4 isolates: commands, expiry, `MULTI`/`EXEC` and `WATCH`, reconnection after `CLIENT KILL` and after a Redis restart, `requirepass` and ACL users (and wrong credentials), verified TLS against a TLS-only Redis with a test CA and its negative controls (wrong CA, system roots, wrong server name, `rejectUnauthorized: false`), a destination `--net-allow` does not list, a node-redis pool; the connections each step leaves open, those left after `SIGTERM` and after an isolate is replaced |
| [`redis-cache-handlers.mjs`](../../tests/compat/redis-cache-handlers.mjs) | Redis-backed custom cache handlers ([`next-ecosystem-redis`](../../fixtures/next-ecosystem-redis/): an ES module `"use cache"` handler with node-redis, CommonJS ones with ioredis, a legacy `cacheHandler` as CommonJS and as an ES module class), 1 and 4 isolates and 4 without the shared cache: writes and reads, expiry, `revalidateTag`, `updateTag`, `revalidatePath`, time-based ISR, a cached route handler, concurrent first requests, entries and invalidations visible across isolates, a handler that throws, Redis stopped and restarted, the server restarted, an isolate replaced, the handlers' connections; what the ES module handler can import and read (relative ES and CommonJS modules, a package's `exports`, a CommonJS package's named exports) and what NextRS must refuse (untraced and computed imports, `.env`, `next.config.*`, the project's `package.json`, a link leading out of the project, files outside it); a handler importing through such a link must stop NextRS's start |
| [`actions.mjs`](../../tests/compat/actions.mjs) | Server Actions: origin (CSRF) and method checks, invalid and foreign action IDs, encrypted closures (valid and tampered), body limits, hostile payloads, concurrent mutations, disconnects, cache invalidation; NextRS's own limits, isolate failure (no replay) and deadlines |
| [`proxy.mjs`](../../tests/compat/proxy.mjs) | `proxy.ts`: continue, redirects, rewrites, header and cookie changes, matchers with `has`/`missing`, direct responses, errors, bodies, protected prerendered and ISR pages, Server Actions through the proxy (checked against an upstream ledger), internal-header and path-normalization bypass attempts; timeout, stall and abort handling |
| [`routing-config.mjs`](../../tests/compat/routing-config.mjs) | `next.config` headers, redirects and rewrites in default, `basePath`, `trailingSlash` and combined builds |
| [`config-flags.mjs`](../../tests/compat/config-flags.mjs) | `assetPrefix` and `experimental.caseSensitiveRoutes` builds |
| [`auth-proxy.mjs`](../../tests/compat/auth-proxy.mjs) | A `jose` session proxy: valid, expired, re-signed, tampered and malformed sessions, protected routes of every kind, bypass attempts, login and logout, concurrent identities |
| [`jwks-proxy.mjs`](../../tests/compat/jwks-proxy.mjs) | `jose` with a remote JWKS against a local OpenID provider ([`oidc-stub.mjs`](../../tests/compat/oidc-stub.mjs)): five signature algorithms, claim failures, tampering, algorithm confusion, key rotation, provider failures, the network policy |
| [`authjs.mjs`](../../tests/compat/authjs.mjs) | Auth.js v5: credentials sign-in with CSRF, the OpenID Connect code flow with PKCE, state and nonce, forged callbacks and ID tokens, sign-out, a protected Server Action, concurrent users, an executor restart |
| [`intl-proxy.mjs`](../../tests/compat/intl-proxy.mjs), [`intl-variants.mjs`](../../tests/compat/intl-variants.mjs) | `next-intl` locale detection, redirects, prefixed routes, RSC, locale-aware Server Actions, and its other routing modes |
| [`platform-proxy.mjs`](../../tests/compat/platform-proxy.mjs) | A proxy that fetches before deciding, external rewrites, `waitUntil`, `instrumentation.ts`, Draft Mode, `dynamicParams = false` and ISR fallback |
| [`proxy-shutdown.mjs`](../../tests/compat/proxy-shutdown.mjs) | NextRS only: graceful shutdown with proxy work in flight (Server Actions never run twice) |
| [`otel.mjs`](../../tests/compat/otel.mjs) | OpenTelemetry through `@vercel/otel` to a local collector: trace propagation, span nesting across awaits, concurrent traces, export failures |
| [`ecosystem-db.mjs`](../../tests/compat/ecosystem-db.mjs) | Database drivers and ORMs ([`next-ecosystem-db`](../../fixtures/next-ecosystem-db/): postgres.js, pg, drizzle-orm on both, Prisma 7 with `@prisma/adapter-pg` and a fetch-based adapter, mongodb, mysql2) against real PostgreSQL, MySQL and MongoDB servers ([`ecosystem-db-services.sh`](../../tests/compat/ecosystem-db-services.sh) starts them in Docker with a test CA made for the run): queries, transactions and rollback, pools and pool exhaustion, refused connections, connect timeouts, wrong passwords, verified TLS (PostgreSQL STARTTLS, MySQL) and untrusted certificates, server-side termination, a database restart, isolate replacement and graceful shutdown, with the connections each server still holds counted on the database side. Outcomes are compared with `next start`; the known differences are listed in the script |
| [`image.mjs`](../../tests/compat/image.mjs) | `/_next/image`: parameter validation, traversal attempts, formats, sizes, orientation, colour profiles, alpha, animated and corrupt sources, decompression bombs, conditional requests, cache behaviour, remote sources through a local upstream ([`image-upstream.mjs`](../../tests/compat/image-upstream.mjs)). Images are compared decoded: format, size and alpha exactly, pixels by fidelity to an unencoded reference |
| [`image-https.mjs`](../../tests/compat/image-https.mjs) | HTTPS image sources, with a test CA made for each run ([`image-certs.sh`](../../tests/compat/image-certs.sh)): trusted, untrusted and mismatched certificates, redirects, body limits, timeouts, slow bodies, clients that leave, concurrent downloads |
| [`og.mjs`](../../tests/compat/og.mjs) | `next/og` `ImageResponse` ([`next-og`](../../fixtures/next-og/), `--og`): route handler images (custom headers, the status option, a font from `node_modules`), dynamic `icon` and `apple-icon`, dynamic `opengraph-image` and `twitter-image` at the URLs the page's metadata gives (also `generateImageMetadata`), a prerendered image, rendering failures, 16 concurrent renders, renders after an isolate replacement, and the default read policy refusing a font from the project's files. Each image is checked as a PNG (every chunk's CRC, the decompressed rows) of the size the route or metadata declares. The reference is `next start` with `sharp` made unresolvable ([`og-no-sharp.mjs`](../../tests/compat/og-no-sharp.mjs)), which renders with the same WebAssembly renderer as NextRS: status, headers and PNG bytes must be equal. `next start` with `sharp` runs alongside: same status, headers and image size |
| [`image-asset-prefix.mjs`](../../tests/compat/image-asset-prefix.mjs) | `next/image` on `assetPrefix` builds (a path, and an absolute origin served by a local CDN stand-in): rendered image URLs, every optimized URL, prefixed static media |
| [`pages.mjs`](../../tests/compat/pages.mjs) | The Pages Router ([`next-pages`](../../fixtures/next-pages/), default, `basePath` and `trailingSlash` builds): static pages, the custom App and Document, 404/500 and blocked pages, `getServerSideProps` (params, query, headers, cookies, fetch, redirects, `notFound`, errors), `getStaticProps` with every `fallback` mode, ISR (stale, regenerated, failed regeneration, on-demand `res.revalidate`), `/_next/data` routes, API routes (JSON, forms, raw bodies, limits, streams, cookies, errors, a mutation ledger), Preview Mode (including a cookie minted by the other server), the proxy in front of pages and their data routes, RSC and conditional requests |
| [`pages-isolation.mjs`](../../tests/compat/pages-isolation.mjs) | Overlapping `getServerSideProps`, data-route and API requests, each with its own identity, plus clients that leave and mutations that must run once |
| [`hybrid.mjs`](../../tests/compat/hybrid.mjs) | App Router and Pages Router in one build ([`next-hybrid`](../../fixtures/next-hybrid/)): both routers' pages, route handlers and API routes, data and RSC requests, the App Router not-found page answering for both, a rewrite between them, `next/image`, one proxy in front of both |
| [`pages-i18n.mjs`](../../tests/compat/pages-i18n.mjs) | Next's native `i18n` ([`next-pages-i18n`](../../fixtures/next-pages-i18n/): default, no detection without a proxy, `basePath` + `trailingSlash`, domain locales, a path `assetPrefix`, and a deployment-adapter build): the locale redirect for `/` (`Accept-Language`, `NEXT_LOCALE`, domains), prefixes, case and encoding, pages of every kind per locale, data routes, localized 404 pages, API routes under a locale, rules with and without `locale: false`, the proxy and bypass attempts, ISR and on-demand revalidation per locale, Preview Mode, concurrent identities, middleware prefetches |
| [`i18n-app.mjs`](../../tests/compat/i18n-app.mjs) | Next's `i18n` config beside App Router routes ([`next-i18n-app`](../../fixtures/next-i18n-app/): sub-path and domain locales, and `basePath` with `trailingSlash`): the root redirect (`Accept-Language`, `NEXT_LOCALE`), static and dynamic App Router pages and route handlers with and without a locale prefix, `/api` under a locale, Pages Router pages, data and API routes per locale, a locale-named App Router segment, config redirects and rewrites into either router, the proxy protecting both routers under every locale, locale spellings |
| [`pages-app-gip.mjs`](../../tests/compat/pages-app-gip.mjs) | A custom App with `getInitialProps` ([`next-pages-app-gip`](../../fixtures/next-pages-app-gip/)): App and page initial props, request headers and cookies, data routes, a redirect, the error page, concurrent identities |
| [`browser/deployment-id.mjs`](../../tests/browser/deployment-id.mjs) | A `deploymentId` build in Chromium: client navigation stays client-side, a response claiming another deployment makes the client load the page in full, a Server Action sends the deployment ID |
| [`browser/actions.mjs`](../../tests/browser/actions.mjs) | Server Actions in Chromium (playwright-core), with and without JavaScript: what a user sees, cookies, every action request's status and headers |
| [`browser/proxy.mjs`](../../tests/browser/proxy.mjs) | Client-side navigation through the proxy and config rules |
| [`browser/realworld.mjs`](../../tests/browser/realworld.mjs) | The `jose` and `next-intl` applications: login and logout, redirects back, a protected mutation, language detection, locale switching |
| [`browser/image.mjs`](../../tests/browser/image.mjs) | `next/image`: selected sources and colours, lazy loading, preload, blur placeholders, responsive selection, broken sources, revalidation |
| [`browser/pages.mjs`](../../tests/browser/pages.mjs) | The Pages Router in Chromium: hydration with the custom App, Document and global CSS, client navigation through `/_next/data`, back/forward and reload, redirects and `notFound` during client navigation, fallback pages, Preview Mode, a protected page reached by the client router |
| [`browser/pages-i18n.mjs`](../../tests/browser/pages-i18n.mjs) | Native i18n in Chromium: hydration under a locale, switching with `next/link`, client navigation through localized data routes, history, detection from the browser language and the cookie, a protected page, the localized 404 |
| [`browser/i18n-app.mjs`](../../tests/browser/i18n-app.mjs) | The `i18n` config beside App Router routes in Chromium: App Router client navigation, links into the Pages Router and between its locales, a Pages Router link to an App Router route under a locale, history and reload, detection from the browser language and the cookie |
| [`browser/pages-app-gip.mjs`](../../tests/browser/pages-app-gip.mjs) | A custom App's `getInitialProps` in Chromium: hydration, client navigation (initial props computed in the browser or carried by the data route), the redirect, history, the error page |
| [`browser/intercept.mjs`](../../tests/browser/intercept.mjs) | Interception routes in Chromium: a modal opened by soft navigation, the same URL loaded directly and reloaded, back and forward, closing the modal, a nested slot, a catch-all, interception from nested layouts and a dynamic-segment marker, each also asserted |
| [`browser/hybrid.mjs`](../../tests/browser/hybrid.mjs) | Navigation between the App Router and the Pages Router: links both ways, back/forward, reload, cookie continuity, authenticated pages in each router, an optimized image |

Each script documents its usage in its header comment. Recorded runs are kept
next to the scripts as JSON (`tests/compat/*.json`).

## Running a comparison by hand

Start the official server on port 3000 and NextRS on port 3001, then run the
scripts from the repository root:

```bash
(cd fixtures/next-app && npx next start -H 127.0.0.1 -p 3000 &)
./target/release/nextrs start ./fixtures/next-app --port 3001 --js-runtime embedded-v8 &

node tests/compat/compare.mjs   --baseline http://127.0.0.1:3000 --candidate http://127.0.0.1:3001
node tests/compat/semantic.mjs  --baseline http://127.0.0.1:3000 --candidate http://127.0.0.1:3001
node tests/compat/isolation.mjs --target http://127.0.0.1:3001
node tests/compat/streaming.mjs --target http://127.0.0.1:3001
```

`semantic.mjs`, `isolation.mjs` and `streaming.mjs` exercise dynamic routes,
so NextRS must run with `--js-runtime embedded-v8`. For proxy comparisons,
start `next start` with `-H 0.0.0.0`: bound to `127.0.0.1` it proxies
rewrites to itself differently.

## Oracle checks and negative controls

Every critical scenario also states its expected outcome, checked on both
servers: when the two servers agree on a wrong answer (a fixture or test
defect), the suite reports `ORACLE-FAIL` instead of a match.

Negative controls (`realworld-suite.sh --negative-controls`, and the
`negative-controls` cargo feature for the image engine and the Pages Router,
run by [`pages-negative-controls.sh`](../../scripts/pages-negative-controls.sh))
rerun the suites with deliberate defects (a repeated mutation, an action that
never runs, credentials dropped, another user's data, lost cookies, wrong
redirects, broken image limits, the wrong page or data route selected, a
skipped `getServerSideProps` or API handler, wrong route parameters, the
proxy skipped for data requests or locale-prefixed paths, the default
locale for every request, locale-free lookups of stored pages, dropped
Preview Mode cookies) and must fail. The Pages Router runner first runs the
same binary without a defect, which must pass. The deployment-adapter
cross-check has Rust tests instead (`adapter_pages_tests`). Release builds
never enable the feature.

## Continuous integration

[`.github/workflows/ci.yml`](../../.github/workflows/ci.yml) runs on pushes to
`main` and on pull requests:

- `cargo fmt`, `clippy -D warnings` and `cargo test` (Rust 1.98.0)
- `cargo audit` against the RustSec database
- The fixture-dependent ignored tests
- `compat-suite.sh` and `realworld-suite.sh` on the pinned Next.js 16.4.6 with
  1 and 4 isolates (gating), and on 16.4.5 (reported, not gating)
- Graceful shutdown with proxy work in flight
- `ecosystem-db.mjs` against PostgreSQL 17, MySQL 8.4 and MongoDB 7 in Docker
- The Redis suites (`redis-clients.mjs`, `redis-cache-handlers.mjs`) against
  Redis servers in docker: plain, `requirepass`, TLS with a CA made in the job

## Security monitoring

- [`security-audit.yml`](../../.github/workflows/security-audit.yml) runs
  `cargo audit` against the RustSec database every Monday, and on demand,
  so that an advisory published for a crate in `Cargo.lock` is noticed
  without a new commit. Pull requests and pushes to `main` run the same
  audit in `ci.yml`.
- [Dependabot](../../.github/dependabot.yml) proposes updates of the
  GitHub Actions the workflows use, weekly, as one grouped pull request.
  Review what each update changes before merging, as for any dependency;
  an action referenced by commit is updated to the new commit.

**When the audit fails:**

1. Read the advisory. Decide whether the vulnerable code is in what
   NextRS ships (`cargo tree -i <crate>` from the workspace) or only in a
   development or optional dependency.
2. Update the smallest set of crates that fixes it (`cargo update -p
   <crate>`), and let the whole CI run on the pull request. A
   vulnerability in a shipped crate blocks a release until it is fixed or
   a documented exception is accepted.
3. If no fixed version exists, record the assessment, and the reason any
   exception is safe, in the pull request that adds the exception.
4. A vulnerability in NextRS itself is reported privately, as
   [SECURITY.md](../../SECURITY.md) describes, never in a public issue.

**Engine updates.** `v8`, `deno_core` and the Next.js baseline of the
fixtures are pinned exactly. They move deliberately, one at a time, each
with the whole CI and the comparison suites. A security fix in V8 reaches
NextRS users only through a NextRS release.

## Benchmarks and soaks

Published benchmark results and their limitations are in
[performance](../performance.md); the method is in
[benchmarks/methodology.md](../../benchmarks/methodology.md), and the
benchmark and soak drivers in [benchmarks/README.md](../../benchmarks/README.md#drivers).
