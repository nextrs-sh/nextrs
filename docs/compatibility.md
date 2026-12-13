# Compatibility

What NextRS serves today, how it was checked, and where it differs from
`next start`. NextRS treats `next start` as the reference: a response counts
as compatible only when it matches what the official server returns for the
same build.

- [Tested versions and fixtures](#tested-versions-and-fixtures)
- [Capability matrix](#capability-matrix)
- [What works today](#what-works-today)
- [Known gaps](#known-gaps)
- [Unsupported features](#unsupported-features)

## Tested versions and fixtures

- **Pinned baseline:** Next.js 16.4.6 (React 19.3.1). Only this version gates
  CI.
- **Also passing:** the same comparison suites on 16.4.5. CI runs it without
  gating.
- **No longer buildable:** 16.4.0–16.4.4. Next's own `next build` refuses
  them because of security advisories. For 16.4.3 and 16.4.4 these are two
  `'use cache'` cache-leak advisories, GHSA-mfr8-8qww-v76h and
  GHSA-vc7v-qv4w-wrv8, fixed in 16.4.5. The baseline was earlier
  16.4.3, the version the full benchmark matrix of 2026-11-16 measured.
- **Version policy at startup:**
  - a 16.4.x build runs;
  - a 16.x build older than 16.4.5 (one made before Next refused to build
    those versions) also starts with a `next-version-has-advisories`
    warning: published Next.js advisories affect it, and NextRS runs Next's
    own handlers;
  - another 16.x minor starts with an `untested-next-version` warning;
  - a build of another major, such as 15.x, is refused with
    `unsupported-next-version`, which names the version and where it was
    read from;
  - an unknown version starts with a warning.
  `--allow-unsupported` overrides the refusal, and behaviour is then
  undefined.
- **Node.js runtime only.**

The comparison suites run against small applications in
[`fixtures/`](../fixtures/). Beyond them, independent sample applications
and one larger application, the unchanged Velasia Airways web frontend
(App Router, Cache Components, Server Actions), were checked with their own
HTTP and browser suites at 1 and 4 isolates
([`benchmarks/certification/`](../benchmarks/certification/)). Only the
routes these applications use have been verified. Other applications may
use code paths none of them reach.

| Fixture | Covers |
|---|---|
| [`next-app`](../fixtures/next-app/) | Static and prerendered pages, dynamic SSR, streaming, Route Handlers, request isolation, data fetching and the data cache, ISR, Server Actions |
| [`next-cache-components`](../fixtures/next-cache-components/) | `"use cache"`, `"use cache: private"`, `"use cache: remote"`, `cacheLife`, `cacheTag`, Partial Prerendering shells, an interception route whose page and intercepting modal share a cached entry |
| [`next-cache-handlers`](../fixtures/next-cache-handlers/) | Custom `cacheHandlers` (default and remote) and a legacy `cacheHandler`, written as Next's documentation writes them; `cacheMaxMemorySize: 0`; the handlers across an isolate replacement |
| [`next-ecosystem-db`](../fixtures/next-ecosystem-db/) | Database drivers and ORMs against real PostgreSQL 17, MySQL 8.4 and MongoDB 7: postgres.js, pg, drizzle-orm (on both), Prisma 7 with `@prisma/adapter-pg` and with a fetch-based adapter, mongodb and mysql2; queries, transactions, pools, failures (refused, timeouts, wrong password, untrusted certificates, server-side termination), verified TLS, a database restart, isolate replacement and graceful shutdown |
| [`next-ecosystem-redis`](../fixtures/next-ecosystem-redis/) | node-redis and ioredis against real Redis servers (`requirepass`, ACL users, verified TLS); Redis-backed custom cache handlers: an ES module `"use cache"` handler, CommonJS ones, a legacy `cacheHandler` as CommonJS and as an ES module class; what an ES module handler may import and read |
| [`next-proxy`](../fixtures/next-proxy/) | `proxy.ts`, `next.config` headers, redirects and rewrites, `basePath`, `trailingSlash`, `assetPrefix`, case-sensitive routes |
| [`next-auth-proxy`](../fixtures/next-auth-proxy/) | A `jose` session proxy (the Next.js authentication guide's pattern) |
| [`next-jwks-proxy`](../fixtures/next-jwks-proxy/) | `jose` verifying tokens against an OpenID provider's JWKS |
| [`next-authjs`](../fixtures/next-authjs/) | Auth.js v5: credentials and OpenID Connect sign-in |
| [`next-intl-proxy`](../fixtures/next-intl-proxy/) | `next-intl` locale routing (`always`, `as-needed`, localized pathnames, domains) |
| [`next-platform-proxy`](../fixtures/next-platform-proxy/) | A proxy that fetches, external rewrites, `waitUntil`, `instrumentation.ts`, Draft Mode, `dynamicParams = false` |
| [`next-otel`](../fixtures/next-otel/) | OpenTelemetry through `@vercel/otel` |
| [`next-image`](../fixtures/next-image/) | `next/image` and `/_next/image` with local and remote sources |
| [`next-og`](../fixtures/next-og/) | `next/og` `ImageResponse`: route handler images, dynamic `icon`, `apple-icon`, `opengraph-image` and `twitter-image` (also `generateImageMetadata`), a prerendered image, rendering failures |
| [`next-pages`](../fixtures/next-pages/) | The Pages Router: every data function, ISR, Preview Mode, API routes, `/_next/data`, a proxy (also built with the deployment adapter) |
| [`next-hybrid`](../fixtures/next-hybrid/) | App Router and Pages Router in one build (also built with the deployment adapter) |
| [`next-pages-i18n`](../fixtures/next-pages-i18n/) | Next's native `i18n` config: sub-path locales with and without detection, `basePath` + `trailingSlash`, domain locales, a path `assetPrefix`, a build without a proxy, and a deployment-adapter build |
| [`next-pages-app-gip`](../fixtures/next-pages-app-gip/) | A custom App with `getInitialProps` beside page `getInitialProps`, `getServerSideProps` and `getStaticProps` |
| [`next-i18n-app`](../fixtures/next-i18n-app/) | Next's native `i18n` config beside App Router routes: static and dynamic App Router pages and route handlers (also under `/api`), a locale-named App Router segment, Pages Router pages and API routes, a proxy, sub-path and domain locales (also built with `basePath` + `trailingSlash`) |
| [`next-intercept`](../fixtures/next-intercept/) | Interception routes: `(.)`, `(..)`, `(..)(..)`, `(...)`, a marker on a dynamic segment, parallel `@modal` and nested `@panel` slots with default pages, catch-all and prerendered intercepting pages, route groups around and inside intercepting segments, a Server Action revalidating an intercepted page, a proxy rewriting onto them (also built with `basePath`) |

The suites that compare these fixtures are described in
[testing.md](contributing/testing.md).

## Capability matrix

| Capability | Status | Notes |
|---|---|---|
| Static assets (`/_next/static`, `public/`) | ✅ Supported | Served from the build output, with ETags (none with `generateEtags: false`, as with `next start`) and immutable caching for hashed assets; Content-Type as `next start`'s `send` package gives it (its MIME table and Next's additions). `next.config` `headers()` and proxy response headers override Content-Type, Cache-Control, ETag, Last-Modified and Accept-Ranges, as with `next start` (conditional requests are checked against an overridden ETag or Last-Modified). Methods other than `GET` and `HEAD` get `405` with `Allow: GET, HEAD` (see [Known gaps](#known-gaps) for `public/` files) |
| Prerendered App Router pages | ✅ Supported | HTML stored by `next build` |
| Prerendered RSC payloads | ✅ Supported | Full payloads and segment prefetches, including the `_rsc` cache-busting check (also applied, as by `next start`, to RSC requests for dynamic pages and route handlers; off with `experimental.validateRSCRequestHeaders: false`). A segment prefetch for a segment the prerender does not hold gets `next start`'s empty `404` with `x-nextjs-postponed: 2` (a cache miss to the client); the segment header counts only with `next-router-prefetch: 1`, as in `next start` |
| Not-found handling | ✅ Supported | Serves the prerendered not-found page with a `404` |
| Build inspection and unsupported-feature detection | ✅ Supported | `nextrs inspect` and the startup check |
| Dynamic App Router pages (SSR, streaming) | 🧪 Experimental | Requires `--js-runtime embedded-v8`; otherwise `501` |
| Route Handlers (`route.ts`, Node.js runtime) | 🧪 Experimental | Requires `--js-runtime embedded-v8`; otherwise `501` |
| Streamed request bodies | 🧪 Experimental | Pulled as the handler reads them; `--max-request-body` limit, including chunked uploads |
| Multi-core isolate pool | 🧪 Experimental | `--isolates N`; bounded admission, supervision and restart per isolate |
| Outbound `fetch` from server code | 🧪 Experimental | Denied unless `--net-allow` names the destination; hosts must resolve to public addresses (or `--net-allow-addr` ranges); redirects re-checked |
| Outbound TCP client sockets (`node:net`) | 🧪 Experimental | `net.Socket`, `net.connect`/`createConnection`, `isIP`; Node's events, error codes and backpressure (compared against Node 22 on the same scripts). Denied unless `--net-allow tcp://host:port` names the destination, with the same address checks as `fetch`; capped per isolate (`--net-max-sockets`). No listening servers, IPC sockets, `fd`, `localAddress` binding or `lookup` option (see the `node:dns` row for lookups). See [Known gaps](#known-gaps) |
| Name lookups (`node:dns`) | 🧪 Experimental | `dns.lookup` and `dns.promises.lookup` (`family`, `all`, `order`/`verbatim`, `setDefaultResultOrder`; `hints` accepted and ignored), through the same bounded resolver as the sockets, for names a `--net-allow` rule lists (any scheme or port) only, capped per isolate like sockets; every address in the answer is checked as for a connect before the `family` filter (one disallowed AAAA record refuses a `family: 4` lookup too). Names are parsed as URL hosts (case, trailing dot, IDNA, percent-encoding normalised) and names that are not hosts fail with `ENOTFOUND`; `getServers()` is empty; `lookup` returns `{}` rather than Node's request object. The `resolve*` family, `reverse`, `lookupService`, `Resolver` and `setServers` need a DNS protocol client NextRS does not ship: Node's shape, `ERR_NEXTRS_UNSUPPORTED` when used (so no `mongodb+srv://`, no ioredis `useSRVRecords`). Connecting to an address a lookup returned still needs a rule for that address: the lookup result is not an allowance |
| TLS client connections (`node:tls`) | 🧪 Experimental | `tls.connect` (direct, and STARTTLS over a connected `net.Socket`), `TLSSocket` (`getPeerCertificate`, `getProtocol`, `getCipher`, `alpnProtocol`, `authorized`), `createSecureContext` (`ca`, `cert`/`key`, `ALPNProtocols`, `minVersion`/`maxVersion`), `checkServerIdentity`. Certificates are always verified against the built-in roots, `--net-ca-file` or the connection's `ca`; `rejectUnauthorized: false` needs the operator's `--net-tls-insecure` (see [security.md](security.md#tls)). TLS 1.2 and 1.3 only; no session resumption, renegotiation, `pfx`, `ciphers`/`ecdhCurve` control, OCSP or X509Certificate objects; `tls.rootCertificates` is empty (the roots are compiled in as trust anchors, not PEM); a server certificate that is itself a CA certificate (a self-signed certificate made with `CA:TRUE`, trusted by passing it as `ca`) is refused where Node accepts it: issue the server a certificate from a CA, as production certificates are |
| ES modules from `node_modules` (`import()`, static imports, `node:` built-ins, `require()` of ES modules) | 🧪 Experimental | Resolved as Node.js 22 resolves them (`exports`, `imports`, conditions, self-reference, real paths), checked against Node 22.20 on a test corpus. CommonJS modules import with the named exports Node finds (its `cjs-module-lexer`); `node:` built-ins import with Node's export names; JSON modules need `with { type: "json" }`; `require()` loads ES modules without top-level `await`, as Node 22.12+ does. Only files the read policy allows load (the build output and `node_modules`). Not supported: `data:` and `http(s):` imports, `.wasm` imports, native addons, loader hooks (`module.register`), `import()` inside `node:vm` code. Differences: a resolution or load failure reached through `import()` has the code `ERR_MODULE_NOT_FOUND` whatever its cause (its message is Node's, possibly followed by a source location), and an error thrown by an ES module while `require()` loads it reaches the caller as a copy without its own properties |
| Next.js data cache (`fetch` cache, `unstable_cache`, `revalidateTag`) | 🧪 Experimental | One cache for all isolates; persisted across restarts with `--cache-dir` |
| `generateStaticParams` | 🧪 Experimental | Listed params are served prerendered; with the executor, other params are rendered on their first request and cached, or answer `404` with `dynamicParams = false` |
| Draft Mode (`draftMode()`) | 🧪 Experimental | Requires `--js-runtime embedded-v8`. Requests with the draft cookie go to Next's handler (on-demand rendering; invalid cookies cleared) instead of the prerender |
| `instrumentation.ts` (`register`, `onRequestError`) | 🧪 Experimental | Registered by Next's compiled handlers and proxy before they run: once per isolate (N registrations with `--isolates N`) |
| Server Actions (forms, client calls, bound and closure actions, uploads, redirects, cookies) | 🧪 Experimental | Requires `--js-runtime embedded-v8` (otherwise a startup refusal); Node.js runtime only; also on ISR pages and in builds with interception routes |
| `proxy.ts` / `middleware.ts` (Node.js runtime) | 🧪 Experimental | Requires `--js-runtime embedded-v8` (otherwise a startup refusal). Next's compiled proxy runs in the isolate pool before every matched request, prerendered and cached pages included: redirects, rewrites, request and response headers, cookies, direct responses. A proxy error, timeout or isolate failure never falls through to the route |
| ISR (`revalidate`, on-demand `revalidatePath`/`revalidateTag`/`updateTag`) | 🧪 Experimental | Requires `--js-runtime embedded-v8`. Next's handler regenerates; pages are stored in the shared cache (persisted with `--cache-dir`) and seen by every isolate |
| Cache Components (`"use cache"`, `"use cache: private"`, `"use cache: remote"`, `cacheLife`, `cacheTag`) | 🧪 Experimental | `"use cache"` and `"use cache: remote"` functions share one cache across isolates; `"use cache: private"` results stay in their request (also for soft navigations and runtime prefetches), as with `next start`, and never reach the shared cache; Partial Prerendering shells are completed by Next's handler. `cacheMaxMemorySize: 0` turns `"use cache"` caching off, as in Next |
| Custom cache handlers (`cacheHandlers`, `cacheHandler`) | 🧪 Experimental | Loaded in every isolate as CommonJS or ES modules, as `next start` loads them; Next calls them as in `next start`. A legacy `cacheHandler` replaces the shared cache for ISR and `fetch` entries, and prerendered pages are then served through it, as `next start` does; its revalidations also reach `"use cache"` entries in the shared cache. A legacy `cacheHandler` written as an ES module has its class's `revalidateTag` extended in place (an instance's own `revalidateTag` is not). The project's `package.json` is not readable: a `.js` handler is an ES module when its syntax is a module's, and handlers cannot use package `imports` (`#…`) or import the project by its package name. Not supported: handlers that require or import local modules by a computed path or a directory path (startup refusal) |
| `next.config` headers, redirects, rewrites (beforeFiles, afterFiles, fallback; `has`/`missing`) | 🧪 Experimental | Applied in Rust in `next start`'s order from `routes-manifest.json`; no executor needed |
| Rewrites to another origin (config or proxy) | 🧪 Experimental | Forwarded as `next start` forwards them, only to destinations `--net-allow` permits (the same policy as `fetch`, checked for every connection); otherwise `502` (`external-rewrite-denied`) and nothing is sent. WebSocket upgrades answer `501` |
| Response compression (`compress`) | 🧪 Experimental | gzip, decided as `next start`'s compression middleware decides it; on unless `compress: false`. Streaming is preserved. `/_next/static` files and prerendered pages are compressed once and the copy reused (bounded by `--compression-cache`). Differences from `next start` under [Known gaps](#known-gaps); details in [configuration.md](configuration.md#response-compression) |
| Preconditions (`If-Match`, `If-Unmodified-Since`) on `/_next/static` and `public/` files | 🧪 Experimental | `412` when they fail (RFC 9110; `next start` answers `500`), evaluated before `304` and ranges. Differences under [Known gaps](#known-gaps) |
| Byte ranges (`Range`, `If-Range`) on `/_next/static` and `public/` files | 🧪 Experimental | A single byte range gets `206`, as with `next start`; `416` for unsatisfiable ranges; several ranges get the full response. Differences under [Known gaps](#known-gaps); details in [configuration.md](configuration.md#byte-ranges) |
| `deploymentId` (and `NEXT_DEPLOYMENT_ID` at build time) | 🧪 Experimental | The routes-manifest `onMatchHeaders` rules Next writes for it are applied as `next start` applies them (`x-nextjs-deployment-id` on RSC and `/_next/data` responses that matched a route or file); the JavaScript runtime gets `NEXT_DEPLOYMENT_ID` as `next start` sets it. Client navigation stays client-side; a response from another deployment makes the client load the page in full, as with `next start`. Malformed or unknown `onMatchHeaders` entries are refused at startup. No server-side skew routing (neither does `next start`) |
| `basePath`, `trailingSlash`, `assetPrefix`, `experimental.caseSensitiveRoutes` | 🧪 Experimental | Tested in separate fixture builds, including `basePath` with `trailingSlash` |
| Image optimization (`/_next/image`, `next/image`) | 🧪 Experimental | Answered in Rust, no executor needed for public files and static imports: Next's validation, cache keys, headers and 304s; JPEG, PNG, WebP, GIF and TIFF sources; WebP, AVIF, JPEG and PNG output; EXIF orientation and colour profiles; remote sources only where both `images.remotePatterns` and `--net-allow` allow them. AVIF/HEIF and JPEG-compressed TIFF sources are served unchanged (see [Known gaps](#known-gaps)) |
| Pages Router (`pages/`): pages, `getServerSideProps`, `getStaticProps`/`getStaticPaths`, API routes, `/_next/data` | 🧪 Experimental | Pages without data functions are served from Rust as `next start` serves them; everything else runs Next's compiled page and API handlers (requires `--js-runtime embedded-v8`, otherwise `501`): every `fallback` mode, ISR and on-demand `res.revalidate`, Preview Mode, `getInitialProps`, the custom App, Document, 404, 500 and `_error` pages. Hybrid `app/` + `pages/` builds are supported, as are builds made with a deployment adapter (`NEXT_ADAPTER_PATH`; checked against the build's manifests at startup). Not with the edge runtime |
| Next's `i18n` config (Pages Router) | 🧪 Experimental | Sub-path and domain locales, `localeDetection`, the `NEXT_LOCALE` cookie and `Accept-Language` (Next's own matching), locale-prefixed pages, data routes, ISR and 404 pages, `basePath` and `trailingSlash`, the proxy, as next start applies them; also from deployment-adapter builds. Domain locales follow the `Host` header only, as in next start |
| Interception routes (`(.)`, `(..)`, `(..)(..)`, `(...)`) | 🧪 Experimental | A soft navigation's `Next-URL` header selects the intercepting route through the build's interception rewrites, as in `next start`: prerendered intercepting pages are served from Rust, dynamic ones by Next's handler; responses for paths that could be intercepted vary on `Next-URL`. Tested with parallel and nested slots, default pages, dynamic and catch-all params, a marker on a dynamic segment and `basePath`, over HTTP and in Chromium |
| Edge runtime routes | ⛔ Unsupported | Answers `501` |
| Edge-runtime middleware | ⛔ Unsupported | Startup refusal |
| Next's `i18n` config with App Router routes | 🧪 Experimental | Next builds it with a warning ("i18n configuration ... is unsupported in App Router") and does not localize App Router routes; NextRS serves the build as `next start` does: the locale redirect and detection for `/`, Pages Router routes under every locale, App Router routes only without a locale prefix or under the default locale (static routes), or only without a locale prefix (dynamic routes), the App Router not-found page for the rest. On a domain whose default locale is not the config's, static App Router routes are not found at all and dynamic ones are served. Not a way to localize App Router routes: use a middleware such as `next-intl`'s (no `i18n` config) for that |

Every refusal is a `501` response with an `x-nextrs-unsupported` header that
names the missing feature. NextRS returns this rather than an answer that
might be wrong. Without `--js-runtime embedded-v8`, every dynamic route
answers `501` with `x-nextrs-unsupported: javascript-required`, and a build
with Server Actions, ISR or a proxy is refused at startup (unless
`--allow-unsupported` is given).

## What works today

- **Build output inspection:** `nextrs inspect` reports the Next.js version,
  routes, how each one is rendered, what is stored for it, and diagnostics.
- **Static and prerendered serving:** hashed assets, `public/` files,
  prerendered HTML, RSC payloads and segment prefetches, and the not-found
  page, served from Rust.
- **Experimental dynamic rendering:** with `--js-runtime embedded-v8`, the
  fixtures' dynamic pages and Route Handlers render through Next's
  unmodified compiled handlers. Responses stream, and request-scoped state
  (`headers()`, `cookies()`, params, `React.cache`, `after()`) stays
  isolated between concurrent requests.
- **A bounded, supervised executor:** a configurable pool of V8 isolates
  (`--isolates`), each on its own thread. Admission is bounded (busy pools
  answer `503` with `Retry-After`). Responses apply backpressure to the
  renderer, so a slow client cannot grow server memory. Request bodies
  stream into the handler, with a size limit for any framing. A failed or
  stuck isolate is terminated and replaced while the others keep serving.
- **Outbound fetch, as a capability:** with `--net-allow`, server code can
  call allowed APIs. Addresses are checked after DNS resolution by the same
  resolver the client connects with, so DNS tricks, redirects and encoded
  IP literals cannot reach loopback, private networks or cloud metadata
  services. Responses stream with backpressure, and every fetch is bounded
  by timeouts and a size limit and aborted when its request ends.
- **A shared data cache:** cached `fetch` results and `unstable_cache`
  entries live in one Rust store for every isolate, follow Next's
  revalidation and tag rules, and persist across restarts with
  `--cache-dir`. JavaScript never gets file access to it.
- **ISR and Cache Components:** time-based and on-demand ISR, unlisted
  `generateStaticParams` params and ISR route handlers are regenerated by
  Next's own handler and stored in the same shared cache, so every isolate
  serves the same generation and the cache survives restarts with
  `--cache-dir`. A page missing in one isolate while another regenerates it
  waits for that result. `"use cache"` functions share one cache too.
- **Pages Router:** existing `pages/` applications run without changes.
  Pages without data functions are served from Rust; `getServerSideProps`,
  `getStaticProps` (from the shared cache, every `fallback` mode, ISR),
  API routes, Preview Mode and `/_next/data` requests run Next's compiled
  handlers, and the custom App, Document and error pages are Next's own.
  The proxy runs in front of pages and their data routes exactly as in
  `next start`. App Router and Pages Router routes can share one build.
- **Server Actions:** form actions (with and without JavaScript), Server
  Functions called from client code, bound arguments and encrypted
  closures, file uploads, redirects, cookies and errors behave as they do
  under `next start`. Next's compiled handler does the work: NextRS routes
  the requests and provides the Web APIs it needs (`FormData`, multipart
  parsing, `crypto.subtle`). Mutations are never retried automatically.
- **Web Crypto for authentication libraries:** ECDSA (P-256, P-384),
  RSASSA-PKCS1-v1_5, RSA-PSS and Ed25519 signatures; `raw`, `spki`, `pkcs8`
  and `jwk` keys; HMAC, HKDF, AES-GCM and AES-CBC. Results match Node's on a
  shared test file. Signatures use `ring`, key formats the RustCrypto
  format crates, and key material stays in Rust.
- **Proxy and routing rules:** an unchanged `proxy.ts` runs as Next compiled
  it, at the point in the pipeline where `next start` runs it (after
  `next.config` headers and redirects, before rewrites, files, prerendered
  pages, ISR, routes and Server Actions). `next.config` headers, redirects
  and rewrites, `basePath` and `trailingSlash` are applied from Next's own
  compiled rules; the routing functions are checked against Next's own on
  thousands of generated cases. Tested with real proxies: `jose` session
  verification, `jose` verifying RS256, PS256, ES256, ES384 and EdDSA tokens
  against an OpenID provider's JWKS (key rotation, provider failures),
  Auth.js v5 (credentials and OpenID Connect sign-in, encrypted JWT
  sessions, its `authorized` callback as the proxy), `next-intl`'s locale
  middleware in all its routing modes, a proxy that fetches, rewrites to
  other origins and schedules `waitUntil` work, and OpenTelemetry through
  `@vercel/otel`.
- **Image optimization:** `/_next/image` is answered in Rust with Next's
  request semantics, memory-safe Rust decoders with resource limits, local
  sources resolved through routing, remote sources (HTTP and HTTPS,
  private CAs through `--net-ca-file`) under the network policy, `assetPrefix`
  builds (a path or an absolute origin), memory-weighted admission and an
  image cache.
- **Unsupported-feature detection:** `nextrs start` refuses builds it would
  serve incorrectly, instead of silently skipping middleware, redirects or
  security headers.

## Known gaps

- **Dynamic SSR beyond the fixtures:** only the fixtures' routes have been
  verified.
- **Pages Router gaps:** edge-runtime pages and API routes are not
  supported. Each `getStaticProps` cache hit runs Next's handler (only
  pages without data functions are answered without JavaScript). Next's
  `i18n` config localizes Pages Router routes only (App Router routes beside
  it are served as `next start` serves them, see the matrix); with a path
  `assetPrefix` (tested with `/cdn`), requests under the prefix are kept
  out of locale routing as `next start` keeps them, so `/cdn/_next/...`
  serves the asset, and a page path under the prefix renders the page
  without it under the default locale (`/cdn/about` is `/about`), as in
  `next start`; pages whose names need percent-encoding are untested under
  a locale. With `--cache-dir`, `getStaticProps` redirects and not-found
  results survive a restart (next start runs `getStaticProps` again for
  them; status and body are the same). Behaviours of next start that
  NextRS reproduces and applications should know: with `basePath` and
  `i18n` together, the proxy sees the basePath and a non-default locale in
  `nextUrl.pathname`; a `next.config` rewrite into a protected path skips
  the proxy.
- **Interception routes:** `Next-URL` is a request header any client can
  send, so it selects which existing intercepting route answers, as with
  `next start`, also for a document request (which then gets the
  intercepting route's HTML for the page's URL); it reaches no route that
  does not exist. Such responses carry `Vary: Next-URL`: a shared cache or
  CDN in front must honour it (or remove `Next-URL` from document
  requests). With a
  `basePath`, `next start` (and NextRS, reproducing it) does not add
  `Next-URL` to `Vary` for the intercepted page's own path, only for the
  intercepting route's response. Only the fixture's route shapes have
  been verified, and these combinations with other features: a proxy
  rewriting onto interception routes, interception routes in a Cache
  Components build (a page and its intercepting route sharing a `"use
  cache"` entry, `"use cache: private"` values per user), `basePath`,
  route groups (a group whose routes have a parallel slot with
  intercepting routes, and a group nested inside an intercepting
  segment), a Server Action posted from an intercepting route that
  expires a tag the prerendered page and its prerendered intercepting
  route both read (both render again), and custom cache handlers (a page
  and its prerendered intercepting route cached through them, before and
  after `revalidatePath`). Not tested together with interception routes:
  Next's `i18n` config.
- **Execution limits are per isolate, not per request:** many requests share
  an isolate. A request that keeps the CPU busy past `--js-stall-timeout`
  is stopped by terminating its **whole isolate**, which fails the other
  requests in it. Per-request deadlines (`--request-timeout`) cancel the
  request but do not interrupt running JavaScript.
- **Caching limits:** one cache directory serves one process (no sharing
  between processes or machines). Concurrent regenerations of one page are
  coalesced across the isolates of a process, not across processes. Each
  ISR request runs Next's handler in JavaScript, even for a cache hit. The
  build-time fetch cache (`.next/cache/fetch-cache`) is not reused. Cache
  entries and revalidated tags survive a restart with `--cache-dir`, where
  `next start` forgets its tags and `"use cache"` entries. Module state is
  per isolate, custom cache handlers' included: with `--isolates N` an
  in-memory handler is N handlers (as with N `next start` processes), and
  a handler sees only its isolate's calls; share their state through a
  service, or keep one isolate. Handlers whose local modules are required
  or imported by a computed path or by a directory path
  (`require("./lib")` for `lib/index.js`; name the file) are refused at
  startup: NextRS makes only the handler files and the local modules they
  require or import by a literal path readable, when Next's build traces
  list them and they lie inside the project.
  Clients that need TCP sockets (Redis's, database drivers) connect only to
  destinations `--net-allow tcp://host:port` allows, and fail on the first
  cache call of a request otherwise.
- **Outbound fetch gaps:** no `data:` URLs, client certificates, proxies or
  HTTP/2. Private certificate authorities are added with `--net-ca-file`.
  A `Host` request header is accepted and not sent, as by Node's `fetch`:
  `Host` always names the URL's host. An explicit `Content-Length` is
  honoured as Node honours it (a streamed body is sent with it instead of
  chunked, which signing clients such as the AWS SDK's `FetchHttpHandler`
  need); a value that is not a decimal length fails the fetch
  (`UND_ERR_INVALID_ARG`), also one Node reads leniently (`11abc`), and so
  does a body of another length (`UND_ERR_REQ_CONTENT_LENGTH_MISMATCH`),
  where Node waits forever for a body that is too short. A byte body of
  another length is refused before anything is sent; a streamed one ends
  its connection, never sending more than declared and never completing a
  request of another length. A streamed body whose source fails or whose
  fetch is aborted also ends its connection instead of completing the
  request. A fetch still open when its request ends is detached
  (a shared or background fetch completes) and aborted after a grace as
  long as the request's deadline; a response body nobody started to read
  is released when its request's handler finishes.
- **`next/og` (`ImageResponse`):** request-time images (a dynamic
  `opengraph-image` or `icon`, a route handler returning `ImageResponse`)
  render with `@vercel/og`'s WebAssembly renderer. Compared with
  `next start` on Next.js 16.4.6 (2026-12-04): the same status, headers and
  image size, and the same PNG bytes as `next start` without `sharp`.
  `sharp` is a native addon and is not loaded; where `next start` uses it,
  its PNG bytes differ. Rendering is always the WebAssembly path, so a
  request-time image costs more CPU per render than under a `next start`
  that has `sharp`, and every render occupies its isolate until it ends.
  For images requested often, prefer a statically generated image or one
  with `revalidate`, which is rendered once and then served from the
  cache. Native rasterization is not available. Fonts and images the route reads must be in
  `node_modules` or the build output, unless `--allow-traced-files` is on:
  Next's documented pattern of reading a font from the project
  (`readFile(join(process.cwd(), "assets/…"))`) fails when the route runs
  without it (fetch the font instead, with a `--net-allow` rule for its
  host). With it, files the build's output file traces list are readable
  (see [configuration.md](configuration.md)). `nextrs doctor` lists these routes
  (`NEXTRS-DOC-225`).
- **HTML-limited bots on fully static Cache Components routes
  (intentional divergence):** for a route of a Cache Components (Partial
  Prerendering) build whose prerender has no dynamic part, `next start`
  renders the page on demand when the user agent matches
  `htmlLimitedBots`, so the metadata is in `<head>`; NextRS serves the
  prerender, whose `<head>` carries the same metadata (compared with
  `next start` on Next.js 16.4.6). The response's `Cache-Control` is the
  prerender's (`s-maxage=31536000`) where `next start` sends
  `private, no-cache, no-store`, and the Flight data in the document is
  laid out differently. Shells with a dynamic part are completed by
  Next's handler, as with `next start`.
- **`public/` files and other methods (intentional divergence):** a
  `POST`, `PUT`, `DELETE` or `OPTIONS` request for a `public/` file gets
  `405 Method Not Allowed` with `Allow: GET, HEAD`. `next start` sets the
  same status and `Allow` header, then renders its `/405` page, which an
  App Router build does not have, and answers `500 Internal Server Error`.
- **`.env` files:** `next start` loads `.env`, `.env.production` and their
  `.local` variants at runtime; NextRS does so only with `--load-env`. With
  it, precedence and `$NAME` expansion are those of Next.js 16.4's
  `@next/env` (checked against it on a corpus of files), with these
  differences: the host environment counts only for variables passed with
  `--js-env` (a variable also set on the host gets the file's value, and a
  `$NAME` reference to a host-only variable expands without it; startup
  names both); env files must be regular files inside the project; and two
  corner cases of the parser (U+2028/U+2029 as line ends, and `$NAME`
  references to `Object.prototype` member names such as `$constructor`)
  are not reproduced. As in Next.js, an explicit value that contains `$` is
  itself expanded when a file defines the same name. Without `--load-env`, `nextrs start` logs which files
  define variables that are not passed with `--js-env` (names only) and
  `nextrs doctor` reports them (`NEXTRS-DOC-407`); pass each variable server
  code needs with `--js-env NAME`, or use `--load-env`.
- **Node.js API coverage:** NextRS provides a narrow Node.js layer.
  `node:crypto` ciphers other than AES-GCM, and asymmetric `KeyObject`s
  and operations (`crypto.publicEncrypt`, for example), are not
  implemented. So mysql2 cannot complete MySQL 8's `caching_sha2_password`
  full authentication over a plaintext connection, which encrypts the
  password with the server's RSA key (the first login of a user after the
  server's authentication cache was emptied; it fails with
  `NextRSUnsupportedError`). Connect to MySQL over TLS, as the database
  certification does.
  `assert` and `assert/strict` implement the assertions (with Node's
  `AssertionError` fields); `assert(value)` reports the value rather than
  the source expression, deep-equality failures print both values rather
  than a diff, and `CallTracker`, `partialDeepStrictEqual` and `Assert`
  are unavailable. `fs` reads project files only; the one write it
  offers is to standard output and error: `fs.write`, `fs.writeSync`,
  `fs.fsync` and `fs.fsyncSync` on file descriptors 1 and 2, as pino's
  default destination uses them (bytes as given; any other descriptor is
  `EBADF`; positional writes are unsupported; `fs.write` writes at once
  and calls back on the next tick). pino transports need `worker_threads`
  and do not work. Node's `http` and `https` modules (use `fetch`), `zlib`
  streams and Brotli (the one-shot deflate, inflate, gzip, gunzip and unzip
  codecs work), `child_process`, worker threads (`worker_threads.Worker`)
  and native addons are unavailable. `worker_threads` describes the main
  thread and offers `markAsUncloneable`, as undici uses it: cloning a
  marked object (`structuredClone`, `postMessage`) throws a
  `DataCloneError`, as in Node; the mark is a non-enumerable own symbol
  property rather than Node's hidden one, objects that inherit from a
  marked object are refused too, and a non-extensible object cannot be
  marked. `net` offers outbound client sockets only, to destinations
  `--net-allow tcp://host:port` names: no servers, IPC sockets,
  `localAddress` binding or custom `lookup`; socket event callbacks run
  outside the request's `AsyncLocalStorage` store (code awaiting the socket
  keeps its store; a pooled connection retains no request); addresses of a
  name are tried one after the other (no `autoSelectFamily` parallel
  attempts); `write()` reports backpressure as soon as the written bytes
  exceed the high-water mark, so `false` and `'drain'` are more frequent
  than under Node on a fast link; the `'lookup'` event is not emitted;
  `resetAndDestroy()` closes like `destroy()` (FIN, or RST only when
  unread data is pending); an empty `host` is refused rather than read as
  `localhost`; `keepAliveInitialDelay` is applied in milliseconds;
  corked writes are joined into one buffer. A connected socket the
  application drops without `destroy()` stays open (as in Node) and keeps
  its `--net-max-sockets` slot until the isolate is replaced. `tls` offers
  client connections only (TLS 1.2 and 1.3, always verified; differences
  under the capability matrix). `dns` offers `lookup` only, for listed
  names. Database drivers that need `dns.resolve*` (`mongodb+srv`), that
  connect to addresses a lookup returned without a rule for them (ioredis
  Cluster discovery), and Auth.js database adapters and email providers,
  still do not work. `vm` runs scripts in a new
  context (`runInNewContext`; the sandbox is copied in and out, not
  contextified). A module NextRS does not implement still has Node's
  shape (the members of the Node.js version NextRS reports): its functions
  and classes exist and throw `ERR_NEXTRS_UNSUPPORTED` when used, its
  constants have Node's values, and other names read as `undefined`, as in
  Node; so feature checks such as `typeof http.request` see Node's API.
  `diagnostics_channel` is implemented as in Node (channels, stores,
  tracing channels), per isolate. `constants` and `os.constants` have this
  platform's values. `os.hostname()`, `os.release()`, `os.homedir()` and
  `os.cpus()` return the host's values (the CPUs of the host, not a
  container's CPU quota); a path returned this way grants no access to it.
  Other `os` host details (memory, network interfaces, user, load) are not
  implemented. Web Crypto has PBKDF2
  (`deriveBits` from a raw key) but no ECDH, RSA-OAEP, AES-KW, `deriveKey`
  or key wrapping, no P-521 (ES512), no RSA key generation, and refuses RSA
  keys under 2048 bits. PBKDF2 (`crypto.pbkdf2Sync`, `crypto.pbkdf2`,
  `subtle.deriveBits`) runs on the request's isolate, where it cannot be
  interrupted, so one call's work is limited: iterations × output blocks
  (the key length divided by the digest's length, rounded up) at most
  8,388,608. Above it, `pbkdf2Sync` throws a `RangeError` with code
  `ERR_NEXTRS_CRYPTO_LIMIT` and `deriveBits` rejects with an
  `OperationError`, at once. Node accepts up to 2^31 - 1 iterations.
  Next.js's own use (100,000 iterations, one block) and common password
  hashing settings are far below the limit.
- **Responses:** a JavaScript response with more than 2,048 header lines
  (each `Set-Cookie` value counts) is answered `502`
  (`too-many-response-headers`) rather than sent with some of its headers
  missing; so is a proxy (middleware) result with more.
- **Route templates and regular expressions:** a dynamic route requested
  by its own template path (`/blog/%5Bslug%5D`) renders with the
  placeholder as its param, as `next start` does; earlier releases took it
  from a same-named query parameter. Routing regular expressions are read
  as JavaScript reads them without the `u` flag: an escaped character
  JavaScript gives no meaning to is that character (`\z` is `z`,
  `\x{41}` is 41 `x`s).
- **Proxy limits:** edge-runtime middleware and `skipProxyUrlNormalize`
  are refused. A request body that reaches the proxy
  is buffered for the proxy and the route; above `proxyClientMaxBodySize`
  (10 MB by default) NextRS answers `413`, where `next start` truncates it.
  Each proxied request takes one more trip through an isolate. A request
  for which a matcher or rule regular expression exceeds the regex
  engine's backtracking limit is answered `500` without running the route
  (nor the proxy, when the rule comes before it; `next start` keeps
  evaluating; see
  [security.md](security.md#proxies-are-not-authorization)). External
  rewrites do not forward hop-by-hop headers or Next's internal headers,
  and do not proxy WebSockets. `waitUntil` work ends with its request's
  deadline. Only the fixtures' proxies and rules have been verified.
- **RSC cache-busting redirect after a proxy rewrite (intentional
  divergence):** an RSC request whose `_rsc` value is missing or wrong is
  redirected (`307`) to the path the client requested, with its other query
  parameters and the expected `_rsc` value; following it once serves the
  payload. `next start` 16.4.x redirects such a request to the rewrite's
  internal destination instead (its own source says the redirect should
  stay public-facing), which discloses where the proxy rewrites to and
  sends the client there directly. NextRS keeps the public path. The client
  router always sends the expected value, so browser navigation never
  follows this redirect.
- **Image optimization gaps:** AVIF/HEIF and JPEG-compressed TIFF sources
  are served unchanged (no decoder), where `next start` converts them.
  PNG output is lossless (indexed only when the image has at most 256
  colours), so it is larger than sharp's quantized palette PNG; WebP and
  JPEG output are equivalent to `next start`'s. AVIF encoding (rav1e
  without assembly) is about 2.7× slower than sharp's, and its output is
  smaller but less faithful at the same quality setting; large AVIF outputs
  can exceed the transformation timeout and are then served unchanged.
  Work whose estimated memory exceeds `--image-memory-budget` is served
  unchanged. The image cache is in memory unless `--image-cache-dir` is given;
  `images.customCacheHandler` is ignored. Remote images need `--net-allow`
  (and, for loopback or private addresses, both `dangerouslyAllowLocalIP`
  and `--net-allow-addr`).
- **Compression differences:** gzip only: where `next start` would send
  deflate (a client that accepts deflate but not gzip) NextRS sends the
  response uncompressed. Partial (206) responses are never compressed
  (`next start` compresses the partial body). A compressed response's
  strong ETag becomes weak, and its `Accept-Ranges` is removed (`next
  start` keeps both). A compressed copy served from the compression cache
  has a `Content-Length` (`next start` streams it chunked).
- **Range requests:** where `next start` answers `500` (unsatisfiable or
  malformed ranges) NextRS sends `416` or the full `200`; `HEAD` ignores
  `Range`; `If-Range` compares strongly, so the weak ETag of a static file
  never matches (`next start` matches it); a range is always served from
  the uncompressed bytes. See [configuration.md](configuration.md#byte-ranges).
  `multipart/byteranges` is not implemented (several ranges get the full
  response, as with `next start`).
- **Preconditions on static files (`If-Match`, `If-Unmodified-Since`):**
  evaluated for `/_next/static` and `public/` files as RFC 9110 specifies,
  before `If-None-Match`, `If-Modified-Since` and `Range`. A failed one is
  a `412 Precondition Failed` (plain text, no `Cache-Control`); `next start`
  answers it with its `500` error page. `If-Match` uses the strong
  comparison, so the weak ETag every static file has (`W/"<size>-<mtime>"`,
  as with `next start`) never satisfies it and only `*` does; `next start`
  compares weakly. `If-Unmodified-Since` accepts HTTP-dates only (other
  date formats are ignored; `next start` reads anything `Date.parse`
  reads). Pages, route handlers and `/_next/image` are unchanged: as with
  `next start`, their revalidation ignores both headers.
- **Deployment ID source:** NextRS uses the `deploymentId` recorded in the
  build. `next start` evaluates `next.config` again when it starts, so a
  `NEXT_DEPLOYMENT_ID` different from the build's at start time changes
  what its handlers render but not its routing headers; NextRS keeps the
  build's throughout. Start both with the build's ID.
- **Browser verification:** Server Actions, proxies, real-world proxy
  applications, `next/image`, the Pages Router, navigation between the
  App Router and the Pages Router, and interception routes (soft and hard
  navigation, refresh, history, closing a modal) are tested in Chromium
  against `next start`. The other fixture pages are compared by their HTML and RSC
  bytes only.

## Unsupported features

| Feature | Behavior |
|---|---|
| A deployment-adapter build whose Pages Router output disagrees with its manifests | Startup refusal (`pages-adapter-mismatch`) |
| Edge-runtime middleware | Startup refusal |
| Edge runtime routes | `501` |
| Server Actions on the edge runtime | Startup refusal |
| `skipProxyUrlNormalize` with a proxy | Startup refusal |
| WebSocket upgrades on external rewrites | `501` |

`--allow-unsupported` starts a build despite a refusal; a build with edge
middleware also needs `--skip-middleware`, because the middleware then
does not run at all, and a build that sets `skipProxyUrlNormalize` with a
proxy also needs `--ignore-skip-proxy-url-normalize`, because the proxy's
matchers then see normalized URLs. It does **not** implement the missing feature; see [security.md](security.md#unsupported-feature-bypass).
