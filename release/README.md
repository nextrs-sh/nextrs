# NextRS v0.1.0 — installation and operation

NextRS serves the output of an official Next.js `next build` from a single
Rust binary with embedded V8. This guide covers the v0.1.0 release
candidates: installing the binary, running an application, and operating it.

> [!WARNING]
> **Experimental release.** v0.1.0 is the first release of NextRS, marked
> as a **prerelease**. It is tested on a defined scope (below) and on one
> real application. It is not a drop-in replacement for every Next.js
> application, and it has not run in production anywhere. Read
> [Known limitations](#18-known-limitations) before you deploy it.

Contents:

1. [Requirements](#1-requirements)
2. [Installation](#2-installation)
3. [Quick start](#3-quick-start)
4. [Building the application](#4-building-the-application)
5. [Running NextRS](#5-running-nextrs)
6. [Environment variables](#6-environment-variables)
7. [Outbound network allowlist](#7-outbound-network-allowlist)
8. [Reverse proxies and forwarded headers](#8-reverse-proxies-and-forwarded-headers)
9. [Caches](#9-caches)
10. [Image optimization limits](#10-image-optimization-limits)
11. [Isolates and memory](#11-isolates-and-memory)
12. [Health and readiness](#12-health-and-readiness)
13. [Metrics and logging](#13-metrics-and-logging)
14. [Graceful shutdown](#14-graceful-shutdown)
15. [Production example](#15-production-example)
16. [Troubleshooting](#16-troubleshooting)
17. [Compatibility](#17-compatibility)
18. [Known limitations](#18-known-limitations)
19. [Reporting security issues](#19-reporting-security-issues)
20. [Verifying a release](#20-verifying-a-release)

## 1. Requirements

**To run NextRS:**

- **Platform:** Linux on x86_64, with glibc 2.35 or later. This includes
  Ubuntu 22.04 and later, and Debian 12 and later. Other platforms and
  architectures have no release binary and are untested.
- **Runtime:** none. The binary needs no Rust toolchain, no Node.js and no
  Deno.
  - V8, and the JavaScript of Deno's web APIs that NextRS uses, are
    compiled into the binary. It reads no file of the machine it was built
    on.
  - The only shared libraries it loads are the C library's (`libc.so.6`,
    `libm.so.6`, `ld-linux-x86-64.so.2`) and `libgcc_s.so.1`, which every
    glibc distribution installs, including minimal container images such as
    `debian:12-slim`.
  - TLS uses a bundled Mozilla root store, so no system CA package is
    needed.

**To build your application:** Node.js and the official Next.js toolchain,
as usual. `next build` is not replaced.

**Supported applications:** Next.js 16.4.x, built with `next build`.

| Version | Status |
|---|---|
| 16.4.6 (React 19.3.1) | Primary tested version |
| 16.4.5 | Also tested |
| Other 16.x | Start with an `untested-next-version` warning |
| Other majors | Refused at startup |

Your application's backend services are separate. A database, an API or
an authentication server written for Node.js still runs on Node.js. NextRS
replaces only the Next.js web server process.

## 2. Installation

Download the archive and its checksum from the GitHub release, verify the
checksum, and put the binary on your `PATH`:

```bash
V=0.1.0-rc.6
curl -LO https://github.com/nextrs-sh/nextrs/releases/download/v$V/nextrs-v$V-linux-x86_64.tar.gz
curl -LO https://github.com/nextrs-sh/nextrs/releases/download/v$V/nextrs-v$V-linux-x86_64.tar.gz.sha256
sha256sum -c nextrs-v$V-linux-x86_64.tar.gz.sha256
tar -xzf nextrs-v$V-linux-x86_64.tar.gz
sudo install -m 0755 nextrs-v$V-linux-x86_64/nextrs /usr/local/bin/nextrs
nextrs --version        # nextrs 0.1.0-rc.6
```

The archive contains:

| File | Contents |
|---|---|
| `nextrs` | The binary |
| `README.md` | This guide |
| `RELEASE-NOTES.md` | The release notes |
| `BUILD-INFO.json` | Version, source commit (and the commit the binary was built at), compiler, Cargo profile, minimum glibc, shared libraries, binary checksum |
| `LICENSE-MIT`, `LICENSE-APACHE` | NextRS's licenses (MIT or Apache-2.0, at your option) |
| `THIRD-PARTY.md` | The statically linked crates, V8 and its C/C++ libraries, and their licenses |
| `THIRD-PARTY-LICENSES.txt` | Their license and notice texts |

**With npm or pnpm.** The same binary is published as the npm package
`@nextrs/cli`, for Linux x86_64 with glibc 2.35 or later. Add it to the
Next.js application as a development dependency:

```bash
npm install -D @nextrs/cli@0.1.0-rc.6      # or: pnpm add -D @nextrs/cli@0.1.0-rc.6
npx next build                              # Node.js builds the application
npx nextrs start . --js-runtime embedded-v8
```

Installing it needs no Rust or Cargo:

- the package has no install scripts and no dependencies;
- its `native/nextrs` is this archive's binary, byte for byte;
- `BUILD-INFO.json` is included.

**In production,** start `node_modules/.bin/nextrs`, or the copied binary,
directly. Don't use `npx` or `npm start`: an npm wrapper does not reliably
pass SIGTERM on to the server. A prerelease is published under the
dist-tag `next`, so install it with its exact version.

To build from source instead, see the repository README. NextRS is not
published on crates.io; the crate named `nextrs` there is an unrelated
project.

## 3. Quick start

```bash
cd my-app
npx next build
nextrs start . --js-runtime embedded-v8
```

The application is served at <http://127.0.0.1:3000>. Then run:

```bash
nextrs inspect .   # how each route will be served, and anything unsupported
nextrs doctor .    # environment, build, Node.js APIs and runtime options: what to change
```

`nextrs doctor` (from 0.1.0-rc.3) reads files only: it runs no
JavaScript, no build and no server. Exit code `0` means no confirmed
blockers, not that the application works; compare it with `next start`.

**`--js-runtime embedded-v8` is required** for anything dynamic: server
rendering, route handlers, Server Actions, ISR, `proxy.ts` and middleware.

- **Without it, NextRS runs no JavaScript.** It serves prerendered pages
  and static files from Rust, and answers dynamic routes with `501`.
- **A build that needs JavaScript is refused at startup** without it, for
  example one with Server Actions or ISR.

Most applications also need some configuration:

- environment variables (§6);
- outbound fetch destinations (§7);
- a forwarded-header policy (§8).

Not every application runs without it.

## 4. Building the application

Use the official toolchain, unchanged.

- **Standalone output.** Builds with `output: 'standalone'` are supported.
  Point NextRS at the standalone directory, or at the project; both are
  read.
- **Monorepos.** pnpm and npm workspaces are supported. NextRS finds the
  workspace root and lets the application read its `node_modules` (read
  only).
- **Deployment Adapter (optional).** `@nextrs/next-adapter`, in
  `packages/next-adapter` of the repository, writes build metadata through
  the Next.js Deployment Adapter API. Without it, NextRS reads Next's
  internal manifests, and `nextrs inspect` says which source it used.
- **Node APIs.** Code that needs `http` or `https` (servers or clients;
  use `fetch`), listening sockets, `child_process`, native addons or `zlib`
  streams cannot run inside NextRS (§18). Outbound TCP and TLS clients
  (`node:net`, `node:tls`) work for the destinations `--net-allow
  tcp://host:port` names (§7).

## 5. Running NextRS

```text
nextrs start <app> [--host 127.0.0.1] [--port 3000] --js-runtime embedded-v8 [options]
```

- **Bind address.** NextRS binds to `127.0.0.1` by default. Use `--host
  0.0.0.0` to listen on all interfaces; it then logs a warning.
- **All options.** `nextrs start --help` lists every option. The
  [configuration reference](../docs/configuration.md) explains each
  one.
- **Read-only.** NextRS does not write to the application directory, which
  can be read-only.

## 6. Environment variables

**JavaScript sees no host environment variables by default.** Expose each
one by name:

```bash
nextrs start . --js-runtime embedded-v8 --js-env DATABASE_API_URL --js-env AUTH_SECRET
```

- `NODE_ENV` is always `production`.
- Variables inlined at build time (`NEXT_PUBLIC_*`) are already in the
  build.
- If the application validates its environment at startup, as in
  `instrumentation.ts`, a missing variable fails startup, and the error
  names it.

## 7. Outbound network allowlist

**`fetch` and TCP sockets from application code may reach only the
destinations you allow.**

```bash
--net-allow https://api.example.com      # one origin
--net-allow '*.example.com'              # a domain and its subdomains (https)
--net-allow http://10.0.0.5:8080         # plain HTTP must be explicit
--net-allow tcp://db.internal:5432       # a TCP socket (node:net, node:tls): database, Redis
--net-allow-addr 10.0.0.0/8              # private addresses an allowed host may resolve to
```

| Rule | Behaviour |
|---|---|
| A host with no scheme | Means https |
| Loopback, private and link-local addresses | Refused unless listed with `--net-allow-addr`, even for an allowed host name (SSRF protection) |
| A refused fetch | Rejects in JavaScript, and the log names the host |
| Private certificate authorities | Add with `--net-ca-file ca.pem` (as `NODE_EXTRA_CA_CERTS` does for `next start`) |
| TCP sockets | Only `tcp://host:port` rules allow them; a fetch rule never allows a socket, nor a `tcp` rule a fetch |
| TLS on sockets | Certificates are always verified; an application that turns verification off is refused unless the destination is listed with `--net-tls-insecure` |
| Limits | `--net-timeout`, `--net-body-timeout`, `--net-max-response`; sockets: `--net-max-sockets`, `--net-connect-timeout` |

## 8. Reverse proxies and forwarded headers

**Choose a policy for every deployment.** Next.js trusts `X-Forwarded-Host`
and `X-Forwarded-Proto` for the Server Action origin check, for redirects
and for absolute URLs.

| Deployment | Use |
|---|---|
| Clients connect to NextRS directly | `--strip-forwarded-headers` |
| Behind a reverse proxy or load balancer | `--trusted-proxy <CIDR of the proxy that connects to NextRS>` |
| Behind a chain of proxies | `--trusted-proxy` with the last hop, the one that connects to NextRS |
| Behind a proxy that overwrites every forwarded header, when its address cannot be listed | `--pass-forwarded-headers` (`next start`'s behaviour) |

- **With `--trusted-proxy`,** forwarded headers are kept only on
  connections from the listed addresses. They are removed from every other
  connection.
- **With `--strip-forwarded-headers`,** they are removed from every request.
- **With `--pass-forwarded-headers`,** they pass through from every client,
  as on `next start`.
- **Configure the proxy as well.** It should overwrite these headers, not
  append to them.

**The default removes them** (from 0.1.0-rc.6). Without any of these
flags, `X-Forwarded-*`, `Forwarded`, `X-Real-IP` and the client-address
headers CDNs set are removed from every request, and the first request
that had any logs a warning. **This differs from `next start`**, which
passes them through. Behind a proxy that is not listed with
`--trusted-proxy`, Next.js then sees the scheme `http` (absolute URLs and
redirects use `http://`), the proxy's address as every client's, and the
`Host` the proxy sends: Server Actions keep working only if the proxy
forwards the public `Host`. See
[Upgrading](../docs/upgrading.md) and the
[configuration reference](../docs/configuration.md#reverse-proxies).

What `--pass-forwarded-headers` allows: a non-browser client can send
`Origin: https://evil.example` together with `X-Forwarded-Host:
evil.example`. That request then passes Next's Server Action origin check,
on `next start` and on NextRS alike.

- **Browsers are not affected.** A browser cannot add that header to a
  cross-site request without a CORS preflight.
- **No victim cookies are exposed.** Clients that can add the header do
  not carry a victim's cookies.
- **The default, `--trusted-proxy` and `--strip-forwarded-headers` close
  the case.**

What the flags never do:

- Neither flag makes an `Origin` acceptable that Next.js would refuse.
- Next's internal headers are removed from every client request regardless.

**Load balancer idle timeout.** NextRS closes an idle HTTP/1.1 keep-alive
connection after 30 seconds. Give the load balancer or proxy an idle
timeout below 30 s towards NextRS. Otherwise a request it sends at that
instant can be reset.

- Browsers retry such a request.
- Proxies retry it only if they are configured to retry idempotent
  requests.

## 9. Caches

| Cache | Default | Persistent option |
|---|---|---|
| Data and response cache (fetch cache, `unstable_cache`, `'use cache'`, ISR pages) | In memory, shared by all isolates | `--cache-dir DIR` (created with mode 0700, outside the build) |
| Optimized images | In memory | `--image-cache-dir DIR` |
| Gzip copies of immutable responses (`/_next/static` files, prerendered App Router pages) | In memory, `--compression-cache 32` MiB | None: `--compression-cache 0` compresses every response per request |

- **Size limits:** `--cache-max-memory`, `--cache-max-disk`,
  `--cache-max-entry`, `--cache-max-response`, `--image-cache-max-memory`,
  `--image-cache-max-disk`.
- **Caches are per instance.** Two NextRS processes do not share entries,
  and `revalidateTag` or `revalidatePath` on one does not reach the other.
  Run one instance, or accept per-instance staleness.
- **Disk errors.** A disk error, such as a full or read-only volume,
  degrades the cache to memory. The error is counted, and serving
  continues.

**Response compression.** NextRS gzips responses as `next start`'s
compression middleware does, with the same switch: `compress` in
`next.config` (default `true`). Set `compress: false` and rebuild to turn
it off, for example behind a CDN that compresses. Responses whose bytes
cannot change are compressed once and the copy reused, within
`--compression-cache`. Dynamic output (SSR, route handlers, Server Actions,
streamed RSC), ISR and partial-prerendering pages and `public/` files are
compressed per request and never cached. Streaming is preserved. Details
and the differences from `next start`: the
[configuration reference](../docs/configuration.md#response-compression).

**Byte ranges.** Files under `/_next/static` and `public/` answer a single
`Range` with `206 Partial Content`. Unsatisfiable ranges get `416`, as
RFC 9110 specifies (`next start` answers `500`).

## 10. Image optimization limits

`/_next/image` is served natively, with no `sharp`. The defaults are safe:

| Option | Default | Effect |
|---|---|---|
| `--image-concurrency` | half the CPUs | Transformations at once |
| `--image-max-queued` | 64 | Beyond this, `503` |
| `--image-memory-budget` | 1024 MiB | Memory transformations may reserve at once |
| `--image-source-budget` | 512 MiB | Source bytes held at once |
| `--image-max-input-pixels` | 64,000,000 | Larger sources are served unchanged |
| `--image-timeout` | the build's `imgOptTimeoutInSeconds` (7 s) | Then the source is served unchanged |

**Throughput.** The default leaves half the CPUs for rendering. Image
transformation throughput scales with `--image-concurrency` until the CPUs
are busy. The measured rates for a 1600×1200 JPEG to 640 px WebP, on 4
CPUs, were:

| Server | Workers | Images/s |
|---|---|---|
| NextRS | 2 | 56 |
| NextRS | 4 | 108 |
| `next start` with `sharp` | — | 81–84 |

- **When to raise it.** Do so for image-heavy sites with idle CPU.
- **What it costs.** Raising it lets transforms compete with server
  rendering for CPU.
- **Memory.** It stays bounded by `--image-memory-budget` either way.

The build's `images` configuration applies unchanged: `remotePatterns`,
`localPatterns`, sizes, qualities, formats and `dangerouslyAllowSVG`.

Remote image sources also need `--net-allow`.

## 11. Isolates and memory

| Option | Effect |
|---|---|
| `--isolates N` | V8 isolates for dynamic routes. Each has its own thread, heap and event loop. Use about one per core you give to rendering. |
| `--js-heap-limit MIB` | V8 heap limit per isolate. An isolate that reaches it is replaced, and its in-flight requests fail. |
| `--max-concurrent`, `--max-queued`, `--queue-timeout` | Admission: excess requests get `503` instead of unbounded queueing. |
| `--request-timeout` | Deadline per dynamic request (default 60 s). Expiry gives a `504`. |
| `--js-stall-timeout` | An isolate whose JavaScript runs this long on the CPU without yielding is replaced (default 10 s). |

**Size the container.** Allow `isolates × js-heap-limit`, plus a few
hundred MiB of native memory for caches, images and buffers.

Measured on one test machine in six-hour mixed soaks (2026-11-18; raw
data in the repository, `benchmarks/results/phase3c/soak-i1/` and
`soak-i4/`, `plateau.md`):

| Isolates | Steady RSS under mixed load |
|---|---|
| 4 | about 0.8–1.2 GiB |
| 1 | about 0.47 GiB |

**Containers (from 0.1.0-rc.6).** Under a container memory limit below
the machine's memory, and without `--profile` or `--js-heap-limit`, V8
sizes its heaps from the container's limit (as `--js-heap-limit auto`), and
`nextrs start` refuses to start when the limit is too small for the
isolates. The image budgets also follow the limit. `nextrs doctor
--container-memory MIB` applies the same sizing without starting anything,
and reports the sum of the configured budgets beside the limit.
`--memory-reclaim-idle` and `--memory-pressure-reclaim` return memory after
load and under pressure; `--profile balanced` and `--profile low-memory`
set them with `auto`. Further resource controls (memory-aware admission,
buffer budgets, file-backed prerendering) are experimental and off by
default and in every profile. None of them is a process memory limit, and
no container size is validated yet. See the
[configuration reference](../docs/configuration.md#memory).

**State is per isolate.** Module-level JavaScript state, such as an
in-memory counter or a cache in a module variable, is separate in each
isolate, as it would be in separate Node.js processes.

## 12. Health and readiness

Enable the operations listener with `--metrics-addr 127.0.0.1:9100`. Keep
it on loopback or a private network.

| Endpoint | Meaning |
|---|---|
| `GET /healthz` | Liveness: at least one isolate is ready |
| `GET /readyz` | Readiness: not shutting down, and at least `--ready-min-isolates` isolates ready |

**Startup.** The HTTP listener opens only after every isolate has loaded
the build and run the application's `instrumentation` `register()`.

## 13. Metrics and logging

**Metrics** are on the operations listener:

| Endpoint | Format |
|---|---|
| `GET /metrics` | Prometheus text |
| `GET /metrics.json` | JSON |

They cover the executor, HTTP, fetch, caches, images and process memory.
The [operations guide](../docs/deployment.md) lists the metrics
worth alerting on.

**Logs** go to stderr:

- `--log-format json` (or `NEXTRS_LOG_FORMAT=json`) gives one JSON object
  per line.
- `RUST_LOG` sets levels; the default is `nextrs=info`.
- JavaScript error messages are logged, never sent to clients.
- NextRS's own error responses are fixed texts with an `x-nextrs-error`
  code.

NextRS writes no per-request access log in v0.1.0. Use your proxy's
access log.

## 14. Graceful shutdown

On SIGTERM or SIGINT:

1. `/readyz` turns `503`.
2. NextRS stops accepting connections.
3. In-flight requests get up to `--shutdown-grace` seconds (default 10).
4. Isolates stop, and the process exits 0.

Give your orchestrator a termination grace period longer than
`--shutdown-grace`.

**Requests are never replayed.** Requests still running when the process is
killed are lost.

## 15. Production example

```bash
nextrs start /srv/app --host 0.0.0.0 --port 3000 \
  --js-runtime embedded-v8 --isolates 4 --js-heap-limit 1024 \
  --js-env DATABASE_API_URL --net-allow https://api.internal --net-allow-addr 10.0.0.0/8 \
  --trusted-proxy 10.0.1.0/24 \
  --cache-dir /var/cache/nextrs/data --image-cache-dir /var/cache/nextrs/images \
  --metrics-addr 127.0.0.1:9100 --ready-min-isolates 2 --log-format json
```

Run it as an unprivileged user that can write only the two cache
directories.

## 16. Troubleshooting

| Symptom | Cause and fix |
|---|---|
| Startup refused: `unsupported-next-version` | The build is not Next.js 16. Rebuild with 16.4.x. |
| Startup refused: features need JavaScript | Add `--js-runtime embedded-v8`. |
| Startup fails with an application error | Usually a missing `--js-env`; the error names it. Compare with `next start` under the same environment. |
| Dynamic routes answer `501` | `--js-runtime embedded-v8` is missing. |
| `fetch` fails inside the application | The destination is not allowed. The log names it. Add `--net-allow`, and `--net-allow-addr` for private addresses. |
| Server Actions answer `500` behind a proxy | The public host does not reach Next. List the proxy with `--trusted-proxy`, and make it set `X-Forwarded-Host` and `X-Forwarded-Proto`. |
| Occasional `503` under load | Admission control: isolates or the image queue are full. Add isolates or instances. Raise `--max-queued` only if latency allows. |
| `502` after an isolate restart | The request's isolate was replaced: a CPU stall, the heap limit, or a crash. The log names the reason. NextRS does not retry, so do not auto-retry mutations. |
| Connection resets through a load balancer | Its idle timeout towards NextRS is 30 s or more. Set it below 30 s. |
| Memory keeps rising | Compare heap after GC (application state) with anonymous RSS (native). See the [operations runbook](../docs/deployment.md). |

## 17. Compatibility

Tested in v0.1.0 against `next start`, on Next.js 16.4.6 and 16.4.5 on
Linux (some of these are classed *experimental* or *partial* in the
capability matrix):

- **App Router:** server rendering, streaming and RSC, Server Actions, ISR
  and on-demand revalidation, Cache Components and partial prerendering.
- **Pages Router:** `getServerSideProps`, `getStaticProps` with ISR, API
  routes, i18n, Preview and Draft Mode.
- **Routing and requests:** `proxy.ts` and middleware, rewrites, redirects
  and headers; `deploymentId` builds (the routes-manifest `onMatchHeaders`
  rules and `NEXT_DEPLOYMENT_ID`), and RSC request validation for route
  handlers.
- **HTTP:** gzip response compression, single byte ranges,
  `If-None-Match` / `If-Modified-Since` revalidation, and `If-Match` /
  `If-Unmodified-Since` on static files.
- **Images:** `next/image` optimization.
- **Integrations:** Auth.js, and `jose`-based sessions.
- **Instrumentation:** `instrumentation.ts`.

The full matrix, including partially supported, experimental and
unsupported features, is `docs/compatibility.md` in the repository.

NextRS does not claim compatibility with every Next.js application.

## 18. Known limitations

1. **Node.js APIs are a subset.** `http` and `https`, listening sockets,
   UDP, `child_process`, worker threads, native addons and `zlib` streams
   are unavailable; `dns` offers `lookup` only.
   - Database and Redis clients that use outbound `node:net`/`node:tls`
     work under `--net-allow tcp://host:port` (from 0.1.0-rc.5).
   - Drivers that need `dns.resolve*` (`mongodb+srv`), listening sockets
     or native addons do not work.
2. **Web Crypto is partial.** `deriveKey`, `wrapKey`, `unwrapKey` and some
   algorithms throw an explicit error.
3. **Timers are about 1 ms later than Node's.** This comes from Tokio's
   timer granularity.
4. **Caches and JavaScript state are per instance and per isolate**
   (§9, §11).
5. **Mutations are dispatched at most once.**
   - If an isolate is replaced while a Server Action runs, the client gets
     a `502`. The mutation may or may not have been applied.
   - Use idempotency keys for effects that must happen exactly once.
6. **Forwarded headers are removed by default** (from 0.1.0-rc.6): behind
   a reverse proxy, list it with `--trusted-proxy` (§8).
7. **Pages Router tail latency.** Proxied Pages Router p99 is higher than
   that of an earlier build (`964995c`) under open-loop load, a measured
   GC trade-off.
8. **Image transformation throughput at the defaults** is about 0.67× of
   `sharp`'s, because `--image-concurrency` defaults to half the CPUs.
   - Each transformation costs about 20 % less CPU than with `sharp`.
   - At one worker per CPU, NextRS measured 1.3× `next start`'s rate (§10).
9. **No access log or request ID** in v0.1.0.
10. **Single-machine evidence.** All performance and soak evidence comes
    from one x86_64 machine.
11. **HTTP differences from `next start`,** by design:
    - gzip only: a client that accepts deflate but not gzip gets the
      response uncompressed;
    - a compressed response's ETag is weak, and it has no `Accept-Ranges`;
    - a gzip copy served from the compression cache has a `Content-Length`
      (`next start` streams it chunked);
    - a partial (`206`) response is always the uncompressed bytes;
    - `416` for unsatisfiable ranges, and the full `200` for malformed
      ones, where `next start` answers `500`;
    - `If-Range` uses the strong comparison, so a static file's weak ETag
      never matches.
12. **Not implemented:** `multipart/byteranges` (several ranges get the
    full response, as with `next start`). `If-Match` and
    `If-Unmodified-Since` are evaluated on static and `public/` files only
    (from 0.1.0-rc.3); pages, route handlers and `/_next/image` ignore
    them, as `next start` does.
13. **Memory settings and resource controls are not validated for a
    container size** (§11). None of them is a process memory limit.
14. **The edge runtime is unsupported.** Edge-runtime middleware and edge
    Server Actions are refused at startup; edge runtime routes answer
    `501`. Use `proxy.ts` and the Node.js runtime.
15. **Custom cache handlers** (CommonJS, or ES modules from 0.1.0-rc.5):
    their state is per isolate. Clients that need TCP sockets (Redis,
    database drivers) connect only to destinations `--net-allow
    tcp://host:port` allows.
16. **Memory after isolate replacements.** Each replaced isolate (a stall
    past `--js-stall-timeout`, a crash, or its heap limit) leaves the
    memory its thread freed in the native allocator. By default it is
    kept: resident memory rises with the first replacements, then levels
    off. With a reclamation option or profile (`--memory-reclaim-idle`,
    `--memory-pressure-reclaim`, `--profile balanced` or `low-memory`) the
    allocator is also trimmed after each replacement (from 0.1.0-rc.5),
    and `--memory-reclaim-idle` returns the rest once the server is idle.
17. **Idle V8 memory after load.** An isolate that only ran route handlers
    (API routes, database queries) may keep the heap it grew under load
    for about 100 seconds after the load stops, until V8's own fallback
    collects it; isolates that rendered pages shrink within seconds.
    `--memory-reclaim-idle` collects every isolate at the configured time.
18. **Native addons are not supported**, and `node:crypto` lacks
    asymmetric operations (`crypto.publicEncrypt`, asymmetric
    `KeyObject`s) and ciphers other than AES-GCM.

## 19. Reporting security issues

**Do not open a public issue for a vulnerability.** Report it privately
through GitHub's private vulnerability reporting on the repository
(Security → Report a vulnerability). See `SECURITY.md` in the repository.

## 20. Verifying a release

Verify the download against the published checksum:

```bash
sha256sum -c nextrs-v0.1.0-rc.6-linux-x86_64.tar.gz.sha256
```

`BUILD-INFO.json` records the commit, compiler and profile the binary was
built from, and the binary's own SHA-256. To build the same source
yourself:

```bash
git checkout v0.1.0-rc.6
cargo +1.98.0 build --locked --profile dist -p nextrs-cli
```

**A rebuild is not bit-identical to the published binary.** Builds are
not yet reproducible bit for bit. Two builds of the same commit with the
same toolchain differ in a few kilobytes of code. Compare the version and
commit, not the checksum.

The `dist` profile is `release` with fat LTO and one codegen unit. It sets
no CPU-specific flags, so the binary runs on any x86_64 CPU.
