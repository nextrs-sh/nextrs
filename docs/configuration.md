# Configuration

The `nextrs` command line in full. `nextrs --help`, `nextrs inspect --help`
and `nextrs start --help` print the same options with their defaults.

- [Commands](#commands)
- [Building through the Deployment Adapter](#building-through-the-deployment-adapter)
- [Serving](#serving)
- [Runtime limits](#runtime-limits)
- [Outbound network](#outbound-network)
- [Cache](#cache)
- [Image optimization](#image-optimization)
- [Reverse proxies](#reverse-proxies)
- [Metrics](#metrics)

## Commands

```text
nextrs inspect <PATH> [--json]    Report what a build contains and what NextRS can serve
nextrs start <PATH> [OPTIONS]     Serve a build
```

`<PATH>` is the application directory (the one containing `.next`).
`cargo run --release --bin nextrs -- <command>` works in place of
`./target/release/nextrs`.

`nextrs inspect` on the [`next-app`](../fixtures/next-app/) fixture:

```text
NextRS Inspector

Next.js version:  16.4.6 (from .next/diagnostics/framework.json)
Metadata source:  internal .next manifests (undocumented)
App Router:       detected
Pages Router:     not detected

Routes:
  /               page           prerendered  (stored: html + rsc + 3 segments)
  /_global-error  page           prerendered  (framework; stored: html + rsc + 3 segments)
  /_not-found     page           prerendered  (framework; stored: html + rsc + 3 segments)
  /api/health     route handler  dynamic
  /books/[id]     page           dynamic  (params: nxtPid)
  /dynamic        page           dynamic
  /request-info   page           dynamic
...
```

Add `--json` to get the full inspection as JSON.

## Building through the Deployment Adapter

NextRS reads `.next` either from Next's internal manifests or from the output
of its [Deployment Adapter](https://nextjs.org/docs/app/api-reference/adapters)
([`packages/next-adapter`](../packages/next-adapter/)). The adapter is enabled
with an environment variable
([`adapterPath` / `NEXT_ADAPTER_PATH`](https://nextjs.org/docs/app/api-reference/config/next-config-js/adapterPath)),
so the application's `next.config` stays unchanged. `NEXT_ADAPTER_PATH` must
be an absolute path:

```bash
ADAPTER="$PWD/packages/next-adapter/index.mjs"
cd fixtures/next-app
NEXT_ADAPTER_PATH="$ADAPTER" npx next build
cd ../..
```

When `.next/nextrs/build-output.json` exists, NextRS reads it. Pass
`--ignore-adapter-output` to read the internal manifests instead.

For the Pages Router, NextRS reads routes and stored output from the same
manifests `next start` reads, for both kinds of build, and compares them
with the adapter's output at startup; if they disagree it refuses to start
(`pages-adapter-mismatch`). An adapter build keeps its `getStaticProps`
output under `.next/server/route-cache`; NextRS uses exactly the files the
build wrote there.

## Serving

| Option | Default | Purpose |
|---|---|---|
| `--host` | `127.0.0.1` | Bind address. Loopback by default for safety; a non-loopback address logs a warning |
| `--port`, `-p` | `3000` | Port |
| `--js-runtime` | `none` | `none` answers `501` for dynamic routes; `embedded-v8` executes them |
| `--js-env NAME` | none | Expose one host environment variable to JavaScript (repeatable). Nothing else is inherited; `NODE_ENV` is always `production`, `NEXT_DEPLOYMENT_ID` is the build's `deploymentId` (empty without one), and `PORT` and `__NEXT_PRIVATE_ORIGIN` are the `--port` and `http://<--host>:<--port>` (`localhost` for `0.0.0.0`, `[::1]` for `::`), as `next start` sets them; `--js-env` cannot replace these. Next's default `metadataBase` (`http://localhost:$PORT`) and Server Action redirects read them (a redirect's target is fetched in-process, never over the network). Only a build with `experimental.runtimeServerDeploymentId` reads `NEXT_DEPLOYMENT_ID` from `--js-env`, and refuses to start without it |
| `--load-env` | off | Load the project's `.env.production.local`, `.env.local`, `.env.production` and `.env` into `process.env`, as `next start` does: the same precedence (earlier files win) and `$NAME` expansion. Variables passed with `--js-env` (and `NODE_ENV`) take precedence over the files; no other host variable is read, so a variable set on the host but not passed with `--js-env` gets the file's value (startup warns, naming it). A file that is a symbolic link out of the project, a FIFO or larger than 4 MiB stops startup. Values are never logged |
| `--allow-traced-files` | off | Let JavaScript read the single project files that the build's output file traces (`*.nft.json`) list as read at runtime, such as a font a `next/og` route reads through `process.cwd()`, or JSON and Markdown content. Only regular files with a single hard link, inside the project (or a workspace root that holds a `package.json` or lockfile), whose traced and real paths both stay there, and only data types: fonts (`.ttf`, `.otf`, `.woff`, `.woff2`), images (`.png`, `.jpg`, `.jpeg`, `.gif`, `.webp`, `.avif`, `.svg`, `.ico`, `.bmp`), documents and data (`.json`, `.md`, `.mdx`, `.txt`, `.csv`, `.tsv`, `.xml`, `.html`, `.htm`, `.css`, `.pdf`), `.wasm`, and certificates (`.pem`, `.crt`). Never directories, files under a dot-directory or starting with `.` (`.env*`), env files (`*.env`, `env.*`), code, configuration formats, files without an extension, files holding a PEM or PGP private key, files in the cache directories or under `/proc`, `/sys`, `/dev`, `/run`. Startup logs a summary (every path at debug level), and a refused read of a project file says how project files become readable. The build's traces decide what is granted: review them for a build you did not produce |
| `--allow-unsupported` | off | Start despite unsupported features, including a build of an unsupported Next.js major (see [compatibility.md](compatibility.md#tested-versions-and-fixtures)). This does **not** add those features |
| `--skip-middleware` | off | With `--allow-unsupported`, also start a build with edge-runtime middleware, which then does not run for any request. Without it, such a build is refused |
| `--ignore-skip-proxy-url-normalize` | off | With `--allow-unsupported`, also start a build that sets `skipProxyUrlNormalize` with a proxy. NextRS does not apply the setting: the proxy sees normalized URLs, so a matcher written for the raw form (such as `/_next/data/...`) does not run for those requests. Without it, such a build is refused |
| `--log-format` | `text` | `text`, or `json` (one object per line on stderr). `NEXTRS_LOG_FORMAT=json` sets the default; levels come from `RUST_LOG` (default `nextrs=info`) |
| `--ignore-adapter-output` | off | Read internal manifests even if adapter output exists |

## Response compression

NextRS compresses responses as `next start` does, with the same switch:
`compress` in `next.config` (default `true`). Set `compress: false` and
rebuild to turn it off for both servers. That is useful for controlled
benchmarks, or behind a reverse proxy or CDN that compresses. No
command-line flag turns it off; `--compression-cache` only sizes the cache
of compressed copies described below.

- **Encoding:** gzip, at zlib's default level, when the request's
  `Accept-Encoding` makes `next start`'s middleware choose gzip. A client
  that accepts only deflate, or nothing, gets the response uncompressed.
  Brotli and zstd are not offered (nor does `next start` offer them).
- **What is compressed:** compressible types only (HTML, RSC payloads,
  JSON, JavaScript, CSS, SVG and other text), from 1 KiB up when the size
  is known; streamed responses of unknown size always. Never: images,
  fonts in WOFF/WOFF2, archives, responses that already have a
  `Content-Encoding`, `Cache-Control: no-transform`, HEAD, 204/304, and
  partial (206) responses.
- **Headers:** `Vary: Accept-Encoding` is added to every compressible
  response, compressed or not, after any `Vary` the response has (the RSC
  fields are kept). A compressed response has no `Accept-Ranges`, and its
  strong ETag becomes weak (`W/"…"`); `If-None-Match` still revalidates it
  with a `304`. A response compressed per request is streamed without a
  `Content-Length`; one served from the cache (below) has one.
- **Compression cache:** responses whose bytes cannot change are compressed
  once and the compressed copy is reused: files under `/_next/static`, and
  prerendered App Router pages (HTML, RSC payloads, segment prefetches)
  served from the build. Pages using ISR, Partial Prerendering, Draft Mode
  or revalidated since the build, all dynamic output (SSR, route handlers,
  Server Actions, streamed RSC), `public/` files and image optimizer
  results are compressed per request and never cached. A `/_next/static`
  file is keyed by its path and what the per-request `stat` reports (size,
  modification and change times, device and inode), so a file replaced on
  disk is compressed again. `--compression-cache MIB` (default `32`) bounds
  the memory; the least recently used copies are dropped beyond it, bodies
  over 4 MiB are not cached, and `0` turns the cache off. Concurrent first
  requests for one response compress it once. Hits, misses, evictions and
  the bytes held are on the metrics endpoint
  (`nextrs_compression_cache_*`).
- **Sizing the cache:** the cache helps only when it holds the gzip copies
  of the responses clients keep asking for. The gzip size of the build's
  JavaScript and CSS is an upper bound for `/_next/static`:
  `find .next/static -type f \( -name '*.js' -o -name '*.css' \) -size -4194305c -exec gzip -6 -c {} + | wc -c`
  (add the prerendered pages if they are large). The default 32 MiB holds
  that for most applications. If `nextrs_compression_cache_evictions`
  rises about as fast as `nextrs_compression_cache_misses` while
  `nextrs_compression_cache_hits` barely moves, the cache is smaller than
  the set in use. Every gzip request then compresses its response again,
  bodies over 64 KiB on the blocking thread pool. Throughput is close to
  that of `--compression-cache 0` on a mixed workload and lower on static
  files alone, and the process memory is much higher.
  The native allocator keeps the memory freed by the many pool threads:
  `nextrs_malloc_free_bytes` and the resident memory rise while
  `nextrs_malloc_in_use_bytes` stays flat. In a 90-minute test with a
  1 MiB cache against a 3.4 MiB gzip set, resident memory reached about
  870 MiB, against about 185 MiB with the cache off and about 220 MiB with
  the default size in 20-minute runs (`benchmarks/results/rc3`). It was still rising slowly
  when the test ended. Raise the size above the set in use, or set `0`.
  Lowering `--malloc-mmap-threshold` does not avoid it, and costs
  throughput.
- **Streaming:** each chunk a route writes is compressed and flushed
  before the next, so streamed HTML, RSC and Partial Prerendering responses
  arrive as progressively as without compression.
- **Scope:** only responses to clients. Next's requests to its own server
  (image sources, Server Action forwarding) are not compressed.
- **Secrets next to reflected input:** compression can leak a secret through
  response sizes when it shares a response with input an attacker controls
  (BREACH), with either server. Send such a response with
  `Cache-Control: no-transform`, or set `compress: false`.

## Byte ranges

Files under `/_next/static` and `public/` answer a single byte range with
`206 Partial Content`, as `next start` does, and advertise
`Accept-Ranges: bytes`. Prerendered pages and dynamic routes ignore
`Range` (as in `next start`). Where `next start` (the `send` package
behind Next's error handling) answers with an error page or an invalid
partial response, NextRS follows RFC 9110:

- an unsatisfiable range (`bytes=<size>-`, `bytes=-0`) is a `416` with
  `Content-Range: bytes */<size>` (`next start`: `500`);
- a malformed range (`bytes=abc`, `bytes=5-2`) is ignored: the full `200`
  (`next start`: `500`); several ranges also get the full `200`, as in
  `next start` (no `multipart/byteranges`);
- a suffix range longer than the file selects the whole file (`206`;
  `next start`: `500`);
- `HEAD` ignores `Range` and describes the full response (`next start`:
  `206` headers);
- `If-Range` uses the strong comparison: the weak ETag static files carry
  never matches, and a date matches only the exact `Last-Modified`
  (`next start` matches the weak ETag, and any later date);
- a partial response is always the uncompressed bytes, whatever
  `Accept-Encoding` says (`next start` gzips the partial body, so its
  `Content-Range` no longer describes what it sends). When the full
  response would be gzip, an `If-Range` is treated as not matching, so a
  download resumed from a compressed copy restarts in full;
- `If-None-Match` and `If-Modified-Since` are evaluated before `Range`: a
  `304` whatever the range.

Only the requested bytes are read from disk.

## Runtime limits

With `--js-runtime embedded-v8`. Durations are in seconds: `0`, or a
finite number from `0.001` to `31536000` (one year); `0` disables a
timeout. Any other value (negative, `NaN`, `inf`, under a millisecond,
larger) is refused at start. This applies to every option that takes `SECONDS`, the network and
image timeouts included.

| Option | Default | Purpose |
|---|---|---|
| `--isolates` | `1` | V8 isolates, each with its own thread, heap and event loop. Each extra isolate costs memory (on the fixture, about 10 MiB idle and 100-130 MiB under load) |
| `--max-concurrent` | `128` | Requests executing at once in one isolate |
| `--max-queued`, `--queue-timeout` | `512`, `10` | Requests waiting for an isolate, and for how long; beyond either, `503` with `Retry-After` |
| `--request-timeout` | `60` | Deadline per dynamic request, including `after()` work: `504`, or an aborted response if it already started. A request body read before JavaScript runs (for the proxy or an external rewrite) gets the same deadline of its own: `408` and the connection closes |
| `--js-stall-timeout` | `10` | Terminate and replace an isolate whose JavaScript runs this long **on the CPU** without yielding (affects every request in it). A turn that is blocked rather than computing (a slow disk, page faults, CPU throttling) is logged and ended only after 6 times this in wall time. Without a per-thread CPU clock (non-Linux), wall time decides |
| `--js-bootstrap-timeout` | `60` | Longest an isolate may take to start (loading Next's bundles); not judged by the stall limit. On the first start, expiry fails startup; later, the isolate is restarted with backoff |
| `--js-heap-limit` | `auto` under a container memory limit, else V8 default | Heap limit per isolate, in MiB, or `auto` (see [Memory](#memory)); reaching it replaces the isolate. Lower values trade throughput for memory |
| `--response-buffer` | `64` | Response KiB buffered per request before the renderer waits for the client |
| `--max-request-body` | `10` | Request body limit in MiB (`413`), whether a length is declared or the body is chunked |
| `--compression-cache` | `32` (`8` with `--profile low-memory`) | MiB of gzip copies of immutable responses (see [Response compression](#response-compression)); `0` compresses every response per request |
| `--max-connections`, `--write-timeout` | `1024`, `30` | Open connections; close clients that stop reading |
| `--request-body-idle-timeout` | `30` | While a request body is being read, fail it and close the connection when the client sends nothing for this long (`408` for a body buffered for the proxy); `0` turns it off |
| `--shutdown-grace` | `10` | On SIGINT/SIGTERM, time for in-flight requests to finish |
| `--metrics-addr` | off | See [Metrics](#metrics) |
| `--ready-min-isolates` | `1` | `/readyz` reports ready only with at least this many ready isolates |
| `--v8-flags` | none | Experimental: V8 flags for tuning experiments (e.g. `"--max-semi-space-size=8"`), values written `--flag=value`. Heap and garbage-collector tuning flags are accepted; see [V8 flags](#v8-flags) for the others |
| `--allow-unsafe-v8-flags` | off | Accept `--v8-flags` outside the tuning set (profiling, compiler, diagnostic flags). Not for production |
| `--profile` | none (`performance`'s settings, except that the heaps follow a container memory limit) | Presets for the memory settings below; see [Memory](#memory) |
| `--memory-reclaim-idle` | `0` (off) | Seconds without requests after which every isolate collects garbage and the native allocator returns its free memory, once per idle period |
| `--memory-pressure-reclaim` | `0` (off) | Percentage of the container's memory limit at which the same happens under load (at most every 10 s) |
| `--malloc-arena-max` | `0` (glibc default) | glibc malloc arenas; `MALLOC_ARENA_MAX` in the environment wins |

### Resource lifecycle and failure containment

- **Cancelled requests that keep running.** When a client disconnects or
  a request's deadline passes, its slot is given back at once, but the
  route's JavaScript is not stopped: a handler that ignores
  `request.signal` (a database query, a slow upstream) runs on. Such work
  still counts against its isolate until it settles: an isolate whose
  running and cancelled-but-running requests together reach twice
  `--max-concurrent` takes no new request (they queue, or go to another
  isolate) until some settle, so live JavaScript per isolate stays within
  twice `--max-concurrent`. Work still unsettled after the
  request's deadline once more (60 s without a deadline) stops counting
  and is logged (`abandoned-expired`). Metrics:
  `nextrs_executor_slot_abandoned_requests`,
  `nextrs_executor_requests_abandoned_total`,
  `nextrs_executor_abandoned_expired_total`,
  `nextrs_executor_abandoned_skips_total`.
- A request whose client left while it waited in an isolate's queue is
  dropped when the isolate reaches it, without running
  (`nextrs_executor_requests_skipped_closed_total`).
- A fetch started by such a handler after its request ended is aborted
  after the same grace as the request's other fetches.
- **Request bodies.** While the application reads a request body, a
  client that sends no part of it for `--request-body-idle-timeout` (30 s)
  fails the read (as an aborted body; `408` for a body buffered for the
  proxy) and the connection closes. Bodies the application does not read
  are not affected. Raise or disable it for long-lived streaming uploads
  with longer pauses.
- **Failures.** A stall, a heap-limit termination or an uncaught error
  ends the isolate and fails every request in it; the log line
  `requests in flight when the isolate ended` names their routes (the
  compiled entries, no URLs). An isolate whose thread does not end within
  30 s of its termination is blocked in native code (a hung filesystem, a
  stalled log pipe): the slot is replaced and the thread left to end on
  its own, its memory in use until it does
  (`nextrs_executor_isolates_wedged_total`); at most one such thread per
  slot is left. Shutdown does not wait for it.
- **Restart backoff.** Failures within 60 s double the delay before a
  restart (100 ms up to 30 s). A request that fails its isolate every
  time it is sent can keep restarting it several times a minute, each
  time failing the requests it shared the isolate with: use more than one
  isolate, and fix or block the route the failure log names.

A request that waits, on a slow database, an upstream API or a lock held
elsewhere, is not a stall: while it awaits, its isolate returns to the
event loop and serves other requests, and only `--request-timeout` ends it
(`504`). `--js-stall-timeout` is for JavaScript that keeps the isolate's
thread busy without yielding. Raising the stall limit does not help a slow
database; raising the request timeout, or a timeout in the database
client, does.

### V8 flags

`--v8-flags` passes flags to V8 for experiments. NextRS checks each flag
before any is applied:

- **Accepted:** heap and garbage-collector sizing and tracing:
  `--max-old-space-size`, `--max-semi-space-size`, `--min-semi-space-size`,
  `--max-heap-size`, `--initial-heap-size`, `--initial-old-space-size`,
  `--semi-space-growth-factor`, `--optimize-for-size`, `--memory-reducer`,
  `--single-threaded-gc`, `--trace-gc`, `--trace-gc-verbose`,
  `--trace-gc-nvp`, `--trace-gc-ignore-scavenger` and `--jitless` (either
  polarity, `_` or `-`). They are logged as experimental.
- **Accepted only with `--allow-unsafe-v8-flags`:** every other V8 flag
  (for example `--perf-basic-prof`, `--logfile=…`, `--no-opt`,
  `--stack-size=…`). They change how V8 compiles or checks code, can write
  files outside the application's read-only sandbox, and some end the
  process on errors. Start logs them as an error.
- **Refused:** flags that expose engine internals to application code
  (`--allow-natives-syntax`, any `--expose-*`), remove WebAssembly
  memory-safety checks (`--no-wasm-bounds-checks`, `--no-wasm-stack-checks`,
  `--experimental-wasm-skip-*`), V8 test configurations (`--fuzzing`,
  `--sandbox-testing`, `--abort-on-uncaught-exception`, …), and flags that
  make the string hash seed predictable (`--hash-seed`, `--random-seed`,
  `--predictable`, `--no-rehash-snapshot`), whatever their spelling, and
  any flag that switches one of these on through V8's own flag
  implications (for example `--run-as-security-poc`).

A value given as a separate word (`--max-semi-space-size 8`) is refused:
write `--max-semi-space-size=8`. Unknown flags are refused as before.

## Memory

Two budgets apply and they are different things:

- the **container's memory limit** (cgroup) covers the whole process: the
  V8 heaps, the native heap that Rust and V8 allocate from, thread stacks
  and the page cache of files read. The kernel enforces it by killing the
  process (OOM);
- a **V8 heap limit** covers one isolate's JavaScript heap. NextRS
  enforces it by replacing the isolate.

Without a profile, the heaps are sized from the container's memory limit
when there is one (as `--js-heap-limit auto`, below), and from the
machine's memory otherwise, as V8 does. `--profile performance` keeps
V8's own sizing inside a container too: V8 does not see a container
limit, so there the heap can grow past what the container allows and the
process is OOM-killed before V8 collects garbage harder. `next start`
sizes its heap from the container limit, as Node.js does.

- With `--profile performance` (and no `--js-heap-limit`), NextRS logs a
  warning at start when it runs under a container limit that V8's own
  heap sizes, for this many isolates, could exceed.
- `--js-heap-limit auto` budgets the memory the process may use over the
  whole isolate pool. The memory is the container's limit: the lowest
  `memory.max` or `memory.high` from the process's cgroup up to the top
  of the hierarchy it can see (v1: `hierarchical_memory_limit`), found
  through `/proc/self/cgroup` and `/proc/self/mountinfo`; or the
  machine's memory, whichever is lower. NextRS first reserves its own
  native memory (64 MiB for the binary's pages, the server and headroom,
  plus `--compression-cache`, plus the larger of `--prerender-cache` and
  `--native-buffer-budget` when given, plus 48 MiB per isolate for V8's external
  memory, the isolate's native allocations and the headroom granted when a
  heap reaches its limit), then divides the rest among the isolates:
  each heap's limit, never below 64 MiB (a warning says so when the
  container is too small for that many isolates). When the memory cannot
  hold even that minimum for every isolate next to the fixed reserve
  (64 MiB, the caches and 64 MiB of heap per isolate), `auto` refuses to
  start, with what it needs: heap growth would end in an out-of-memory
  kill of the whole process. For example, 4 isolates in 256 MiB, or one
  in 128 MiB with the default cache. An explicit `--js-heap-limit MIB` is
  applied as given (with a warning when the heaps and the reserve exceed
  the memory). The heap's other
  defaults (young generation, growth, initial limit) are V8's own for a
  machine with the container's memory divided by `--isolates`. In a
  256 MiB container with one isolate this is a 112 MiB heap limit (136
  with `--profile low-memory`); without any limit, V8's default. The
  decision is logged at startup and `nextrs_executor_heap_limit_bytes`
  reports the result. This differs from Node.js, which gives V8 the whole
  container (a 259 MiB heap limit in a 256 MiB container).
- Reaching a heap limit (explicit or `auto`) terminates and replaces that
  isolate: its in-flight requests fail, the others continue, and the
  process and its other isolates keep serving. V8 is allowed 64 MiB past
  the limit while the isolate unwinds (a smaller grant could abort the
  process on one large object). V8 may ask again before the termination
  takes effect, and each time gets another 64 MiB: one large allocation
  can take the process several times past the heap limit, and one beyond
  about three grants aborts the whole process.
  The heap limit is not a memory bound. A container OOM kill, by
  contrast, ends every request and restarts the process. An explicit `--js-heap-limit` larger than the container's
  limit across all isolates is logged as a warning, and so are
  `--v8-flags` heap-size flags, which override `--js-heap-limit`. The
  limit V8 applied is logged per isolate (`V8 heap limit in effect`).
- The budget is computed once, at startup. A container whose limit is
  changed while it runs (Kubernetes in-place resize) keeps its heaps'
  sizes until restarted; pressure reclamation reads the current limit.
- `--memory-reclaim-idle SECONDS`: after load, V8 shrinks its heaps on its
  own, but not always promptly (see [Memory per
  isolate](#memory-per-isolate)), and glibc keeps freed native memory in
  its arenas. After this many quiet seconds, each isolate runs a full,
  compacting collection and the allocator's free pages are released
  (`malloc_trim`). Quiet means at most about one request per 3 s (at
  least 3 in the window), so health checks and load-balancer probes do not
  keep a server from counting as idle. Once per idle period: only traffic
  above twice that rate re-arms it. The first request after it runs as
  usual.
- `--memory-pressure-reclaim PERCENT`: when the container's working set
  (usage minus inactive page cache) reaches this share of its limit, the
  same happens under load, with V8's critical memory-pressure response,
  at most every 10 s. Requests in an isolate wait for its collection, as
  for any full collection.
- `--malloc-arena-max N` caps glibc's arenas (default: 8 per CPU of the
  machine, not of the container). Measure before using it: a cap does not by
  itself lower retained memory. Compare it with `--memory-reclaim-idle`,
  whose trim returns the arenas' free memory to the system.
- With either reclamation enabled (by flag or profile), the allocator is
  also trimmed each time an isolate is replaced (after a crash, a stall
  or a heap-limit termination): the thread of the isolate that ended
  leaves the memory it freed in its arena. Not after a bootstrap that
  failed. Without reclamation (the default), replacements do not trim, so
  a server that replaces isolates (stalls, crashes, heap limits) keeps more
  resident memory: it rises with the first replacements and then levels
  off. Enable a reclamation option or profile if that matters for your
  deployment.

None of these is a process memory limit: they reduce what the process
holds, and the kernel still enforces the container's limit.

Before deploying to a container, check the plan with Doctor, which applies
the same sizing without starting anything:

```bash
nextrs doctor . --js-runtime embedded-v8 --container-memory 512 --isolates 2
```

It reports the heap limit each isolate would get, a refusal `nextrs start`
would make, and what the configured budgets add up to beside the limit
([Doctor, Memory](cli/doctor.md#memory)). Run inside the container itself,
it reads the container's limit as `nextrs start` does.

| Profile | `--js-heap-limit` | `--memory-reclaim-idle` | `--memory-pressure-reclaim` | `--malloc-arena-max` | `--compression-cache` |
|---|---|---|---|---|---|
| `performance` | V8 default | off | off | glibc default | 32 |
| `balanced` | `auto` | 30 | 90 | glibc default | 32 |
| `low-memory` | `auto` | 10 | 85 | glibc default | 8 |
| none (the default) | `auto` under a container memory limit below the machine's memory, else V8 default | off | off | glibc default | 32 |

Flags given explicitly win over the profile's values. When a pressure
reclamation leaves the working set above the threshold (the container is
full of live data, not garbage), the next one waits twice as long, up to
80 s, until the working set drops below the threshold again. Metrics:
`nextrs_memory_reclaims_total{trigger}`,
`nextrs_executor_memory_reclaims_total{trigger}`,
`nextrs_executor_memory_reclaim_heap_released_bytes_total`,
`nextrs_memory_reclaim_last_anon_{before,after_gc,after}_bytes` (before
the reclamation, after its V8 collections, after the allocator trim),
`nextrs_memory_reclaim_pressure_backoffs_total`,
`nextrs_executor_allocator_trims_after_replacement_total`,
`nextrs_cgroup_memory_{limit,working_set}_bytes`.

### Memory per isolate

Each isolate has its own V8 heap, so V8 memory grows with `--isolates`.
Under concurrent load an isolate's heap holds more than its live data:

- **The young generation.** Without a heap limit (`--profile
  performance`, or no profile outside a container), V8 sizes each heap
  from the machine's memory, not the container's. On a host with several GiB, the young generation (two
  semi-spaces) grows to tens of MiB per isolate within the first seconds
  of load and stays committed whatever the live data.
- **The old generation** fills towards a limit V8 sets at a multiple of
  the data that survived the last full collection, then is collected.
- **Libraries loaded per isolate** add their live heap to every isolate
  that loads them (an ORM's query engine, for example); routes that do not
  load them pay nothing.

`nextrs_executor_heap_total_bytes` is this committed memory, and
`nextrs_executor_heap_used_after_gc_bytes` the live data. To bound it, use
`--js-heap-limit auto` or `--profile balanced` (the young generation then
follows each isolate's share of the container's memory), or fewer isolates.

After load, V8 releases the committed memory by itself, but when depends on
the isolate. An isolate that rendered pages usually shrinks a few seconds
after the load stops. An isolate that only ran route handlers (API
routes, database queries) may keep its heap until V8's fallback, about
100 seconds after its last full collection. `--memory-reclaim-idle` (on in
the `balanced` and `low-memory` profiles) collects every isolate at the
configured time instead, and also returns the native allocator's free
memory; it is recommended for API-heavy applications whose idle memory
matters.

### Resource controls (experimental, opt-in)

Off by default and in every profile, until they are measured in
constrained containers on dedicated Linux hardware
([performance](performance.md#resource-efficiency)).
None of them is a memory guarantee.

- `--memory-admission`: before a dynamic request gets an isolate, the
  container's working set (re-read at most every 50 ms) plus the
  estimated cost of requests admitted since that reading decide.
  - **elevated**, from `--memory-admission-pressure` (85 %): at most
    `--memory-admission-max-active` JavaScript requests (default 4 per
    isolate), the rest wait in the queue in arrival order.
  - **critical**, from `--memory-admission-critical` (95 %): new and queued
    requests get **503** `executor-memory-pressure` with `Retry-After: 2`.
    They never reach JavaScript, so a refused Server Action did not run.
  - With no JavaScript request running, one is always admitted. When the
    requests running have all ended their responses and only finish
    post-response work (`waitUntil`, `after()`, clean-up), a new request
    waits in the queue (bounded by the queue limits and `--queue-timeout`)
    and is admitted as soon as they are done, instead of being refused: a
    client that sends its next request when the previous response ends is
    not refused for work that was already finishing. While a response is
    still being produced, critical refuses as described above.
  - Leaving a state takes 5 points of hysteresis and 1 s.
  - Without a reading for 2 s, admission behaves as elevated.
  - Queued requests are also bounded to 16 MiB of headers.
  - An isolate at 90 % of its heap limit takes no new requests while it
    has some.

  Each request is assumed to need `--memory-admission-reserve` (2 MiB,
  plus an upload's declared length). That is an estimate: an admitted
  request can use far more. How long the estimate counts is
  `--memory-admission-accounting`:
  - `sampled` (default): until the next reading. A request that
    allocates after it (waiting on a backend, a body) is not counted.
  - `committed`: until the request ends, less the working-set growth
    measured since, at most `--memory-admission-commitment-ttl` (2 s).
    It counts late allocations and holds more requests back meanwhile.
  - `--memory-admission-emergency PERCENT` (off; at least the critical
    threshold): from there, new JavaScript requests are refused even with
    none running, except one per `--memory-admission-emergency-interval`
    (5 s; 0: none until memory falls). Without it, critical admits one
    whenever none runs.
  - With the emergency state set, moving up into critical or emergency
    asks `--memory-pressure-reclaim` (if on) to reclaim at its next tick,
    not after its backoff. The budget is the container's limit or
  `--memory-admission-budget`. Set the budget lower when other processes
  share the container's cgroup: their usage counts, and NextRS cannot see
  it. Static files, prerendered pages and health checks are not gated,
  unless the build's proxy (middleware) runs for them: the proxy is
  JavaScript, and its requests are admitted like any other.
  Metrics: `nextrs_admission_*`,
  `nextrs_executor_rejected_total{reason="memory_pressure"}`.
- `--js-external-memory-limit MIB`: one limit, over all isolates, on the
  ArrayBuffer memory JavaScript allocates (`new ArrayBuffer`, typed
  arrays, `Buffer`). An allocation of 64 KiB or more that would cross it
  throws `RangeError: Array buffer allocation failed` in the request,
  after V8 has collected garbage; the isolate keeps serving. Smaller
  allocations are counted but always granted. Results that NextRS's Node
  polyfills copy into a Buffer (`fs.readFileSync`, one-shot `zlib`) and
  `Response`/`Blob` `.arrayBuffer()` are covered; `TextEncoder.encode`,
  `Buffer.from(string)`, resizable ArrayBuffers and the transient
  Rust-made buffers behind those copies are not. Metrics:
  `nextrs_external_memory_*`.
- Without `--native-buffer-budget`, static and `public/` files above
  4 MiB are still streamed in 64 KiB chunks (not read whole per request),
  and request bodies buffered whole for the proxy share a fixed bound of
  four times `--max-request-body` (at least 64 MiB): bodies reserve their
  bytes as they arrive, and one that finds no room within 2 s gets 503
  `native-buffer-budget`. A response chunk JavaScript writes is handed
  over in pieces of at most 1 MiB.
- `--native-buffer-budget MIB`: one byte budget for static and `public/`
  file bytes read for a response, and for request bodies buffered for
  the proxy. A request without room waits up to `--native-buffer-wait`
  (2 s), then gets 503 `native-buffer-budget`. The bytes are reserved
  before the read and released when the last reference to them is
  dropped (hyper's write queue, gzip, a compression cache fill). Files
  up to a quarter of the budget (at most 4 MiB) are read whole; larger
  files and ranges are streamed in chunks of a quarter of the budget (at
  most 64 KiB), each reserved before it is read. A proxy request
  body that cannot fit in the budget gets 413
  `native-buffer-budget-exceeded`. With a budget under 16 MiB, files
  between a quarter of it and 4 MiB are streamed and lose their cached
  gzip copy. Metrics: `nextrs_native_buffer_*` (kinds `static_file`,
  `static_stream`, `proxy_body`).
- `--prerender-cache MIB`: serves prerendered pages (HTML, RSC payloads,
  segment prefetches, static Pages Router pages) from their build files
  through a cache of at most this much memory, least recently used bodies
  dropped beyond it, instead of reading all of them into memory at
  startup. Startup and idle memory then stop growing with the size of the
  prerendered output. A file changed since startup is refused (`500`),
  never served: deploy a new build to a new directory, not over the
  running one. With `--native-buffer-budget`, cached and in-flight bodies
  are part of that budget: bodies above a quarter of it (or 4 MiB) are
  streamed from their files in budgeted chunks, and cached bodies are
  dropped when the budget needs their room. `0` keeps none in memory.
  Without the flag, every prerendered page is read at startup.
- `--js-young-semi-space MIB`: raises each isolate's young generation to
  3 × this (two semi-spaces and the large-object space). The room comes
  from the old generation, so `--js-heap-limit` is unchanged. It has no
  effect without `--js-heap-limit` (or a profile that sets it), and a
  warning says so. For CPU measurements; no size is recommended yet.

Process-fatal failures remain possible with all of them on. These
include a single very large JavaScript allocation, a native crash, and
the kernel's OOM kill. Run NextRS under a restart policy.

#### What these controls do and do not promise

| | Default | Profiles | Status |
|---|---|---|---|
| Container-aware heap limit (`--js-heap-limit auto`), idle and pressure reclamation | Off | On in `balanced` and `low-memory` | Opt-in; covered by the test suite |
| Memory admission, ArrayBuffer budget, native buffer budget, file-backed prerendering | Off | Off in every profile | **Experimental**; CI runs the comparison suites against `next start` with all four on |
| Young-generation floor (`--js-young-semi-space`) | Off | Off in every profile | **Experimental**; for CPU measurements only |

No deployment size is recommended yet. Their behaviour in small
containers (256 MiB to 1 GiB) under sustained load has not been
measured on dedicated hardware, so treat any container size as one to
test with your own application. In particular:

- **The budgets are independent.** The V8 heap limit, the ArrayBuffer
  budget, the native buffer budget, the image budgets and the caches each
  bound one kind of memory. Nothing coordinates them into one process
  limit, and some memory (thread stacks, V8's own native allocations,
  buffers made in Rust) is in none of them. Their sum is not a promise
  that the process fits a container.
- **A V8 heap limit is not a process memory limit** ([Memory](#memory)),
  and a single very large allocation can end the process.
- **The ArrayBuffer budget covers part of JavaScript's buffer use** (the
  list above): `TextEncoder`, `Buffer.from(string)` and resizable
  ArrayBuffers are outside it.
- **File-backed prerendering trades memory for disk reads.** A page not
  in the cache is read from its file. That lowers resident memory, but a
  cold read from a slow disk adds latency that the default (every page
  read at startup) does not have.
- **A small native buffer budget changes compression.** Files above a
  quarter of the budget are streamed in chunks; with a budget under
  16 MiB, files between a quarter of it and 4 MiB lose their cached gzip
  copy and are compressed per request.
- **Admission refuses requests.** Under memory pressure, memory
  admission makes JavaScript requests wait or answers `503` with
  `Retry-After`. Clients and load balancers should treat that as
  overload, not as an error in the application.
- **Do not overwrite a build in place.** With `--prerender-cache`, a
  prerendered file changed after startup is answered with `500`. Deploy
  each build to a new directory.

## Outbound network

Denied unless `--net-allow` is given. The same policy covers server-side
`fetch`, external rewrites, remote images and outbound TCP sockets
(`node:net`, `node:tls`, `node:dns`: database and Redis clients).

| Option | Default | Purpose |
|---|---|---|
| `--net-allow ORIGIN` | none | A destination JavaScript may reach (repeatable). For `fetch` and external rewrites: `api.example.com` (https, port 443 only), `api.example.com:8443`, `http://host:port`, or `*.example.com` (subdomains); fetch redirects must stay within these. For TCP sockets: `tcp://host:port` (`tcp://db.internal:5432`, `tcp://10.0.3.7:6379`, `tcp://[2001:db8::7]:5432`, `tcp://*.cache.example.net:6379`); the port is mandatory. A fetch rule never allows a socket and a `tcp` rule never allows a fetch; `dns.lookup` may resolve the host of any rule. A wildcard lets the application choose the subdomain it names |
| `--net-allow-addr CIDR` | none | A non-public address or range allowed hosts may resolve to (repeatable), e.g. `127.0.0.1` for a local API or `10.0.0.0/8` for a database on the private network. Loopback, private, link-local (cloud metadata) and other special ranges are refused otherwise. Applies to fetch and sockets alike, for every allowed destination (not per rule); start warns when a range covers a cloud instance-metadata address (`169.254.169.254`, `169.254.170.2`, `169.254.170.23`, `fd00:ec2::254`, `fd00:ec2::23`, `fd20:ce::254`, `100.100.100.200`, `192.0.0.192`, and the IPv4 ones in NAT64 form under `64:ff9b::/96`) |
| `--net-timeout`, `--net-body-timeout` | `30`, `30` | Fetch: time to the response head (including redirects and the request body); longest wait for the next body chunk |
| `--net-max-response` | `32` | Fetch: response body limit per fetch in MiB, after decompression |
| `--net-ca-file PEM` | none | Certificate authorities trusted beside the built-in roots (repeatable), as `NODE_EXTRA_CA_CERTS` does for `next start`: a private CA for internal API, image or database hosts, for `fetch` and `node:tls` alike. Certificates are always verified; this option never turns verification off |
| `--net-max-sockets COUNT` | `64` | Sockets: open and connecting TCP sockets per isolate; more fail at once with `ERR_NEXTRS_NET_LIMIT`. The process never holds more than `--isolates` times this. Each isolate has its own copy of a library's connection pool, so a pool of `max: 10` with `--isolates 4` is 40 connections at the database |
| `--net-connect-timeout SECONDS` | `10` | Sockets: connect timeout per address tried, and the longest wait for a name lookup (`net.connect` and `dns.lookup`). Addresses of a name are tried in the resolver's order, one after the other (no parallel attempts). Lookups run at most 16 at a time across the process (fixed), and count toward `--net-max-sockets` per isolate while in flight |
| `--net-tls-insecure DESTINATION` | none | Sockets: a `tcp://host:port` destination (covered by a `tcp://` rule in `--net-allow`, wildcards included) for which application code may pass `rejectUnauthorized: false` to `tls.connect` (repeatable). Without it, that option is refused with `ERR_NEXTRS_TLS_VERIFY_REQUIRED` before anything is contacted: the application cannot turn certificate verification off by itself. Listed destinations are logged at start and on each such connection, which is also counted (`nextrs_socket_tls_insecure_total`). Prefer `--net-ca-file` or the `ca` option with the provider's CA |

```bash
./target/release/nextrs start ./my-app --js-runtime embedded-v8 \
  --net-allow api.example.com --net-allow "*.cdn.example.net" \
  --net-allow tcp://db.internal:5432 --net-allow tcp://cache.internal:6379 \
  --net-allow-addr 10.0.0.0/8
```

Sockets follow the same steps as `fetch`: the destination is matched
against the rules before any name lookup, every address the name resolves
to is checked (the whole answer is refused if any address is not allowed),
and the socket connects only to those addresses. A name that resolves to
both `127.0.0.1` and `::1` (such as `localhost`) needs both in
`--net-allow-addr`, or a literal address in the rule. Sockets are not tied
to a request: a connection pool created during one request stays open for
the next, as under `next start`, and closes when its isolate is replaced
or the server stops.

## Cache

The fetch cache, `unstable_cache`, ISR pages and route output, and
`"use cache"` entries, shared by all isolates.

| Option | Default | Purpose |
|---|---|---|
| `--cache-dir DIR` | none (memory only) | Persist the cache (directory created with mode 0700). Must be outside `.next` and `node_modules`. Entries are namespaced by build ID and JavaScript environment |
| `--cache-max-memory`, `--cache-max-disk` | `50`, `1024` | MiB of entries kept in memory and on disk; least recently used entries are evicted. In memory, an entry counts its value, its key (twice) and a fixed overhead; so does the key of an evicted page that is remembered so that it is not served from the build again |
| `--cache-max-entry` | `2` | Larger data-cache values (`fetch`, `unstable_cache`) are not cached (MiB) |
| `--cache-max-response` | `16` | Larger ISR pages, route output and `"use cache"` values are not cached (MiB) |
| `--no-shared-cache` | off | Use Next's default handlers instead: separate per isolate, memory only. Refused with more than one isolate when the build has ISR or Server Actions |

## Image optimization

`/_next/image` needs no executor for public files and static imports.

| Option | Default | Purpose |
|---|---|---|
| `--image-concurrency N` | half the CPUs | Transformations at once, each on its own thread (never on the request threads or an isolate) |
| `--image-max-queued N` | 64 | Transformations that may wait; more answer `503` with `Retry-After` |
| `--image-max-input-pixels N` | 64,000,000 | Larger sources (width × height, read before decoding) are served unchanged, as `next start` does when sharp refuses them |
| `--image-timeout SECONDS` | the build's `imgOptTimeoutInSeconds` (7) | Then the source is served unchanged |
| `--image-memory-budget MIB` | 1024, or a quarter of a container's memory limit when that is less | Memory transformations may hold at once. Each reserves what its source's header says it will allocate before it starts, and waits in the queue otherwise; work larger than the whole budget is served unchanged. One decode may allocate at most this much (and at most 512 MiB) |
| `--image-source-budget MIB` | 512, or an eighth of a container's memory limit when that is less | Source image bytes held in memory at once (downloading, waiting, being transformed); beyond it, new image work answers `503` |
| `--malloc-mmap-threshold KIB` | 1024 | glibc's mmap threshold, set at startup so that freed image buffers leave the process's memory; `0` keeps glibc's adaptive default; `MALLOC_MMAP_THRESHOLD_` or `GLIBC_TUNABLES` take precedence |
| `--image-cache-dir DIR` | none (memory only) | Persist optimized images (mode 0700, outside the project); entries are per build, checksummed, written atomically |
| `--image-cache-max-memory MIB` / `--image-cache-max-disk MIB` | 64 (or a sixteenth of a container's memory limit when that is less) / 1024 | Cache sizes (the build's `images.maximumDiskCacheSize` applies when lower) |

Under a container memory limit below the machine's memory, the defaults
of `--image-memory-budget`, `--image-source-budget` and
`--image-cache-max-memory` are lowered to fit it (64, 32 and 16 MiB in a
256 MiB container), and the start log says so. Work estimated above the
memory budget is then served unchanged rather than transformed; a source
larger than the source budget answers `503` (Next's default
`images.maximumResponseBody` is 50 MB, so in a container under about
400 MiB a source that large is refused unless the flag is raised). Set the
flags to choose the budgets yourself; the profiles do not change them.

These budgets, the data cache (`--cache-max-memory`) and the V8 heaps are
sized separately: the heap budget reserves the compression cache and the
prerender or native-buffer budget, not the image budgets or the data
cache. Under heavy image work and a full data cache, the process can
still exceed a small container; lower these budgets there. `nextrs doctor`
adds these budgets up and compares the sum with the container's limit
(`NEXTRS-DOC-417`, [Doctor](cli/doctor.md#memory)).

Remote images are fetched only when `images.remotePatterns` (the
application) **and** `--net-allow` (the operator) both allow the URL, and
every redirect is checked again. A host resolving to a private or loopback
address also needs `dangerouslyAllowLocalIP` and `--net-allow-addr`; every
address the host resolves to must be allowed (`localhost` resolves to both
`127.0.0.1` and `::1`). With an absolute `assetPrefix`, static imports are
fetched from that origin, which `--net-allow` must include.

## Reverse proxies

Next.js trusts `X-Forwarded-Host` and `X-Forwarded-Proto` (for the Server
Action origin check, redirects and absolute URLs).

| Option | Default | Purpose |
|---|---|---|
| `--trusted-proxy CIDR` | none | Address or range of a reverse proxy (repeatable). Only connections from these addresses keep `X-Forwarded-*`, `X-Real-IP`, `Forwarded` and the client-address headers CDNs set (`True-Client-IP`, `CF-Connecting-IP`, `Fastly-Client-IP`, `X-Client-IP`, `X-Cluster-Client-IP`, `X-Original-Host`, `X-Host`); they are removed from every other request. The proxy must overwrite these headers, not append to them |
| `--strip-forwarded-headers` | off | Remove those headers from every request (no proxy in front) |
| `--pass-forwarded-headers` | off | Pass them through from every client, as `next start` does. Only behind a proxy that overwrites all of them on every request |

Without any of these options the headers are removed from every request,
and the first request that had any logs a warning. **This differs from
`next start`**, which passes them through from every client. Behind a
reverse proxy that is not listed with `--trusted-proxy`, Next.js then sees:

- the scheme `http`, so absolute URLs and redirects it builds (and auth
  callback URLs such as Auth.js's) use `http://`;
- the proxy's address as every client's (`X-Forwarded-For`), so rate
  limits and logs that key on it see one client;
- the `Host` the proxy sends. Server Actions keep working only if the
  proxy forwards the public `Host` (nginx's default `Host $proxy_host`
  does not: then every action answers `500`).

List the proxy with `--trusted-proxy`, or pass `--pass-forwarded-headers`
to keep the previous behaviour. With a chain of proxies, list the one that
connects to NextRS. `--trusted-proxy` never makes
an `Origin` acceptable that Next would refuse; it only decides whose
forwarded headers Next sees.

## Metrics

`--metrics-addr ADDR` serves these on a separate address. It has no
authentication: keep it on loopback or a private network; see
[security.md](security.md#metrics-endpoint). The listener has its own
limits: at most 16 connections at once (more wait in the kernel's accept
backlog), and 10 s to send a request's headers or to accept the
response, so idle or slow clients of the port cannot hold connections or
file descriptors. Its own requests are not counted in the HTTP metrics.

| Path | Content |
|---|---|
| `/metrics` | Prometheus text |
| `/metrics.json` | The same as JSON, plus native allocator detail |
| `/healthz` | Liveness: 200 while at least one isolate is ready |
| `/readyz` | Readiness: 503 once graceful shutdown begins, or with fewer than `--ready-min-isolates` ready isolates |

The metrics cover:

| Group | Metrics |
|---|---|
| HTTP | `nextrs_http_requests_total{class}`, `nextrs_http_response_head_seconds` and `nextrs_http_request_duration_seconds` histograms, `nextrs_http_requests_in_flight`, `nextrs_http_response_bodies_total{outcome=completed,aborted,failed}`, `nextrs_http_connections_open`/`_total`, `nextrs_http_draining` |
| Serving stages | `nextrs_http_served_total{via}`: what answered each client request (`static`, `public`, `image`, `prerendered` from memory, `executor` for Next's handler in an isolate, `redirect`, `not_found`, `other`); `nextrs_http_routing_seconds` and `nextrs_http_served_head_seconds{via}` histograms with buckets from 25 µs; `nextrs_http_proxy_runs_total` |
| Compression | `nextrs_compression_cache_*` (hits, misses, coalesced, bypassed, evictions, entries, held bytes, `fills_in_flight`, `fill_micros`); `nextrs_compression_stream_*` for responses compressed as they stream (responses, input and output bytes, input frames, encoder seconds) |
| Executor | Isolates, ready isolates, queue, rejections by reason, restarts and failures per slot, heap gauges and `nextrs_executor_full_gcs_total` per slot, execution and queue time |
| V8 memory | Per slot: `nextrs_executor_heap_space_committed_bytes`/`_used_bytes{space}` (V8's heap spaces), `nextrs_executor_heap_generation_committed_bytes`/`_used_bytes{generation=young,old}`, `nextrs_executor_heap_physical_bytes`, `nextrs_executor_v8_malloced_bytes`/`_peak_bytes` (V8's own allocations outside the heap), `nextrs_executor_gc_total{kind=young,full}`, `nextrs_executor_gc_pause_seconds_total{kind}` and `_pause_max_seconds{kind}`, `nextrs_executor_near_heap_limit_calls_total`/`_declined_total`; all isolates: the `nextrs_v8_gc_pause_seconds{kind}` histogram. Heap figures are sampled at most once a second and after full collections; a pause is the main-thread time of a collection, not its incremental or concurrent work |
| Shared cache | Hits, misses, entries, memory and storage bytes, evictions, errors by reason; `nextrs_cache_value_bytes_total` (entry bytes copied to JavaScript) and `nextrs_cache_reused_total` (lookups served from an isolate's decoded copy of an unchanged entry) |
| Images | `nextrs_image_*`: queue, in flight, transforms, rejections, memory reservations, cache |
| Outbound network | `nextrs_fetch_*` (requests, in flight, failures by reason, time to the response head); `nextrs_socket_connects_total`, `nextrs_socket_failures_total{reason}`, `nextrs_sockets_open{tls}`, `nextrs_socket_bytes_total{direction}`, `nextrs_socket_closed_total{by}`, `nextrs_socket_connect_seconds` histogram (TCP connect, or the TLS handshake for an upgrade), `nextrs_socket_tls_insecure_total`, `nextrs_dns_lookups_total{result}` (`dns.lookup` calls: ok, denied, not_found, error); `nextrs_external_rewrite_*` |
| Process | `nextrs_process_resident_memory_bytes`, `_anon_bytes`, `_file_bytes`, `_peak_bytes`, `nextrs_process_virtual_memory_bytes` (address space, mostly reserved and not resident), `nextrs_process_swap_bytes`, `nextrs_process_cpu_seconds_total`, `_threads`, `_open_fds`, `_uptime_seconds`, and `nextrs_malloc_in_use_bytes`/`_free_bytes`/`_releasable_bytes` |
| Container | Where the process sees its memory cgroup: `nextrs_cgroup_memory_usage_bytes`, `_working_set_bytes` (usage minus inactive page cache), `_limit_bytes`, `_peak_bytes`, `nextrs_cgroup_memory_stat_bytes{item}` (anon, file, kernel, sock, shmem, active and inactive file), `nextrs_cgroup_memory_events_total{event}` (low, high, max, oom, oom_kill) and `nextrs_cgroup_memory_pressure_stall_seconds_total{kind=some,full}`; events and pressure need cgroup v2. Read when scraped |

Every label comes from a fixed set (status class, outcome, reason, slot, heap
space, collection kind, cgroup item). No
path, host or header value is ever a label.

The metrics listener works with or without `--js-runtime embedded-v8`.
