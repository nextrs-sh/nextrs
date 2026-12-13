# Security

> [!CAUTION]
> **NextRS is experimental software. Do not expose it to untrusted traffic.**

This page is the full security notice. It describes what NextRS isolates,
what it does not, and what an operator must configure.

- [Threat model](#threat-model)
- [What NextRS does not guarantee](#what-nextrs-does-not-guarantee)
- [Deployment hardening](#deployment-hardening)
- [Network exposure](#network-exposure)
- [JavaScript execution and isolation](#javascript-execution-and-isolation)
- [Outbound network policy](#outbound-network-policy)
- [Cache contents](#cache-contents)
- [Resource limits](#resource-limits)
- [Server Actions](#server-actions)
- [Reverse proxies and forwarded headers](#reverse-proxies-and-forwarded-headers)
- [Proxies are not authorization](#proxies-are-not-authorization)
- [Metrics endpoint](#metrics-endpoint)
- [Logs](#logs)
- [Unsupported-feature bypass](#unsupported-feature-bypass)
- [Supply chain](#supply-chain)

## Threat model

**Deployment model.** One NextRS process serves one Next.js application,
built with `next build` by its owner. The application and its npm
dependencies are trusted code, but they may contain ordinary
vulnerabilities (SSRF, path traversal, prototype pollution, ReDoS) that a
client triggers through requests. The operator controls the command line,
the environment and the filesystem. Network traffic is untrusted.

**Trust boundaries.**

```text
client ──► [reverse proxy, optional] ──► NextRS HTTP layer and router (Rust)
                                              │
                                              ▼
                              V8 isolates: the application and Next.js
                                              │ every file, network, DNS,
                                              │ TLS, environment and cache
                                              ▼ operation is a call into Rust
                              capability policy (Rust) ──► host resources
```

- The HTTP layer, the router, static files, the image optimizer and the
  caches are Rust. They enforce request limits, header handling and
  routing before any JavaScript runs.
- Every capability JavaScript has goes through Rust, and Rust makes the
  decision: which files are readable, which destinations are reachable,
  which environment variables exist. A check made only in JavaScript is
  never the enforcement point, because code that reaches the underlying
  operation would skip it.
- **A V8 isolate is not a security boundary.** Isolates share one process
  and one V8 build. They separate memory and failures, not trust.

**Attackers in scope.**

| Attacker | What they can do | How NextRS responds |
|---|---|---|
| A remote client | Any HTTP/1.1 bytes, many connections, slow sends | Rust request limits, timeouts and caps; routing that fails closed |
| A client exploiting a vulnerable dependency through the application | Steers the URLs the app fetches, the paths it reads, the objects it builds, the regular expressions it runs | Rust capability policy: deny-by-default network, read-only filesystem limited to the build, explicit environment; CPU and heap limits per isolate |
| A client behind a misconfigured proxy | Forges `X-Forwarded-*`, `Forwarded` or client-address headers | `--trusted-proxy` / `--strip-forwarded-headers` ([below](#reverse-proxies-and-forwarded-headers)) |
| A hostile upstream the application talks to | Hostile responses, redirects, DNS answers, TLS peers | Redirects and every resolved address re-checked; TLS verified (only the operator can exempt a destination); response size and time limits |
| A tampered release or dependency | Changes the NextRS binary | Checksums, npm provenance, pinned build inputs ([Supply chain](#supply-chain)) |

**Out of scope.** Malicious application code (see below), applications of
different owners in one process, a compromised host or container runtime,
and the operator.

## What NextRS does not guarantee

- **No containment of malicious JavaScript.** The capability policy limits
  what ordinary vulnerable code can reach. It does not stop code that is
  hostile from the start, or that gains arbitrary execution: a V8 bug or a
  runtime bug can give such code the whole process. NextRS's JavaScript
  runtime is not hardened against code that tampers with built-in objects.
- **No multi-tenant isolation.** Never serve applications of different
  owners from one process.
- **No hard memory limit inside the process.** Heap limits, budgets and
  admission are best effort; the container's memory limit is the only hard
  limit, and an out-of-memory kill ends every request.
- **No fixes for the application's own Next.js or React version.** NextRS
  runs the application's code: keep `next` and `react` patched.
- **No WAF, rate limiting or authentication** of any endpoint, the
  metrics listener included.
- **Forwarded headers need configuration behind a proxy.** By default no
  client's forwarded headers are trusted; a deployment behind a reverse
  proxy must list it with `--trusted-proxy`.
- **V8 security fixes reach NextRS only through a NextRS release.**

## Deployment hardening

A checklist for running NextRS in production despite the warning above.

1. **Put a reverse proxy in front** that terminates TLS, enforces request
   timeouts and body limits (buffering request bodies, as nginx does by
   default), limits request rate and connections per client, and
   overwrites `X-Forwarded-Host`, `-Proto` and `-For`. Start NextRS with
   `--trusted-proxy <proxy address>`, or with `--strip-forwarded-headers`
   when clients connect directly.
2. **Run the container locked down:** an unprivileged user (the example
   image does), a read-only root filesystem, no added capabilities, no
   privilege escalation, the runtime's default seccomp profile. With
   Docker:

   ```bash
   docker run --read-only --cap-drop ALL --security-opt no-new-privileges \
     --tmpfs /tmp --memory 1g -p 3000:3000 my-app
   ```

   With a read-only root, mount the directories given to `--cache-dir` and
   `--image-cache-dir` as writable volumes (the example image's command
   uses both), or remove those options.
3. **Set a memory limit** on the container. Without a profile, NextRS
   sizes its V8 heaps from that limit and refuses to start when the limit
   cannot hold the isolates ([Memory](configuration.md#memory)). The image
   budgets and the data cache are sized separately: check the whole plan
   with `nextrs doctor --container-memory <MiB>`, which adds the budgets
   up against the limit. The heap limits bound the JavaScript heaps, not
   the process.
4. **Restrict egress at the network layer as well.** `--net-allow` is
   enforced in the process; a network policy or firewall that allows only
   the same destinations still holds if the process is compromised. Block
   the cloud metadata address (`169.254.169.254`) unless the application
   needs it.
5. **Grant only what the application uses:** the `--js-env` names it reads,
   the `--net-allow` destinations it calls, `--net-allow-addr` only for the
   private ranges it must reach.
6. **Keep secrets out of `public/`.** NextRS, like `next start`, does not
   serve files whose name starts with a dot, but every other file there is
   public, including files inside dot directories (`public/.git/config`).
7. **Do not rely on the proxy (middleware) alone for authorization.** Check
   the session in pages, route handlers and Server Actions too
   ([below](#proxies-are-not-authorization)).
8. **Keep `--metrics-addr` on loopback or a private network.** It has no
   authentication; `nextrs doctor --metrics-addr <addr>` says who can
   reach it.
9. **Do not use `--allow-unsupported`, `--skip-middleware`,
   `--ignore-skip-proxy-url-normalize`, `--pass-forwarded-headers` or
   `--v8-flags` in production.**
10. **Keep `next`, `react` and NextRS updated**, and watch the advisories
    of all three.

## Network exposure

`nextrs start` binds to `127.0.0.1` unless you pass `--host`, and it logs a
warning for any other address.

## JavaScript execution and isolation

- **The JavaScript engines are not hardened.** This applies to the embedded
  V8 executor and to the engine experiments. Do not put either in front of
  untrusted traffic.
- **A V8 isolate is a memory boundary, not a security boundary.** Run one
  application per process. Running untrusted applications side by side
  would also require operating-system sandboxing.
- **The executor's sandbox is narrow.** JavaScript can read only `.next` and
  `node_modules`; with custom cache handlers (next.config `cacheHandlers`
  or `cacheHandler`), also the handler files and the local modules they
  require through a literal relative path that Next's output file tracing
  (`*.nft.json`) also lists, and nothing else of the project. With
  `--allow-traced-files` (off by default), also the single data files those
  traces list (fonts, images, documents, data, certificates; never
  directories, dotfiles, env files, private keys, code or configuration
  formats; see [configuration.md](configuration.md)). The build's traces,
  not the application, decide what becomes readable, so a file the traces
  list should be one the deployment may expose to server code. Like any
  readable file, a granted file's contents are available to server code,
  which could also evaluate them; the type rules keep source code and
  secrets out of the grant, they do not make a file unexecutable. A
  workspace root taken from the build is used for these grants (and for
  custom cache handlers) only when it is not `/` and holds a `package.json`
  or a lockfile, and nothing under `/proc`, `/sys`, `/dev` or `/run` is
  granted. Only files
  whose real path lies inside the project (or, in a monorepo, the
  workspace root) are made readable: a handler or module outside it, or
  reached through a symbolic link that leads out of it, is not, and fails
  to load at startup. It cannot write files or spawn processes (it can write
  to the server's own standard output and error, as `console` does). It sees only
  `NODE_ENV=production`, the variables passed with `--js-env NAME`,
  `NEXT_SERVER_ACTIONS_ENCRYPTION_KEY` when it is set (as `next start`
  reads it), and, as `next start` sets them, `NEXT_DEPLOYMENT_ID`, `PORT`
  and `__NEXT_PRIVATE_ORIGIN` (the listening port and address); with
  `--load-env` (which also sets `__NEXT_PROCESSED_ENV`, as Next.js does),
  also the variables the project's `.env` files define (read by NextRS at
  startup, not by JavaScript: the files themselves stay unreadable to it).
- **`--v8-flags` is for experiments.** Heap and garbage-collector tuning
  flags are accepted; any other flag needs `--allow-unsafe-v8-flags`, and
  flags that expose engine internals, remove WebAssembly bounds checks or
  make the hash seed predictable are refused
  ([V8 flags](configuration.md#v8-flags)).
- **Every capability is checked in Rust.** The JavaScript shims report
  Node's errors, but the check that refuses a filesystem path, network
  destination, address, socket, lookup or TLS exception sits in the
  runtime's own operations, which application code cannot call directly.
  Tests call those operations with arguments no shim would pass, for each
  capability allowed and refused.

### Capability defaults

| Capability | Default | Override |
|---|---|---|
| Filesystem reads | `.next` and `node_modules` only, after resolving symbolic links; `/proc`, `/sys`, `/dev`, `/run` never | custom cache handlers' files; `--allow-traced-files` |
| Filesystem writes, subprocesses, workers, native addons, WebAssembly modules from files | none (no operation exists) | none |
| Standard output and error | writable (`console`, `fs.writeSync(1 or 2)`) | none |
| Environment | `NODE_ENV`, `NEXT_DEPLOYMENT_ID`, `PORT`, `__NEXT_PRIVATE_ORIGIN`, `NEXT_SERVER_ACTIONS_ENCRYPTION_KEY` when set | `--js-env NAME`, `--load-env` |
| Outbound `fetch`, sockets, `dns.lookup` | none | `--net-allow` (per destination; `tcp://` for sockets) |
| Non-public addresses (loopback, private, link-local, cloud metadata) | refused, after DNS and at every redirect | `--net-allow-addr` (for every allowed destination; start warns for metadata addresses) |
| TLS certificate verification | always | `--net-tls-insecure` per destination (signatures still verified) |
| Runtime internals (the op table, `Deno`, deno_core's bootstrap object) | unreachable | none |
| V8 flags | none | `--v8-flags` (tuning set); others with `--allow-unsafe-v8-flags` |

Configuration that would weaken these silently fails at start instead: an
unknown or refused V8 flag, a V8 flag outside the tuning set without the
acknowledgment, a `/0` address range, and timeouts that are negative, not a
number or out of range (they used to turn the timeout off).

## Outbound network policy

Network access is opt-in and checked in Rust. Without `--net-allow`, `fetch`
fails, external rewrites answer `502`, and TCP sockets (`node:net`,
`node:tls`) fail when they connect. With it, only the listed destinations
are reachable, and only at public addresses unless `--net-allow-addr` names a
range. Addresses are checked after DNS resolution, redirects are re-checked,
and proxy environment variables are ignored.

A rule allows one capability. `api.example.com` or `https://host:port`
allows requests; `tcp://host:port` allows a raw TCP connection (plain or
TLS) to exactly that host and port, for database and Redis clients. A
request rule never allows a socket to the same host and port, and a socket
rule never allows a request. Socket destinations are matched before any
name lookup, every address in the answer is checked (one address that is
not allowed refuses the whole answer), and the socket connects only to the
checked addresses, so a changing DNS answer cannot redirect it. Sockets are
bounded per isolate and per process (`--net-max-sockets`) and close with
their isolate. `dns.lookup` resolves only names some rule lists, checks
every address in the answer the same way, and its result grants nothing:
connecting to a returned address still needs a rule for that address. A
wildcard rule (`*.example.net`) lets the application choose the leftmost
labels, for lookups, sockets and fetch alike: the names it picks reach
that zone's resolvers, so list exact names where that matters.

A `Host` header the application sets on a `fetch` is not sent (as with
Node's `fetch`): every request's `Host` names the host of its URL, the
destination the policy checked, so an application cannot pick another
virtual host behind an allowed address. An explicit `Content-Length` must
match the body, or the fetch fails, never sending more than it declared
and never completing a request of another length; a streamed body that
is abandoned (its source fails, its fetch is aborted) never completes its
request either. Writes to standard output and error (`console`,
`fs.writeSync(1, …)`) block the isolate while the stream does, as in
Node.

Allow only what the application needs: an allowed destination receives
whatever the application sends it.

### TLS

Certificates are always verified: chain to a trusted root, validity and
server name (DNS name or IP address). `--net-ca-file` adds trust anchors (a
private CA) for `fetch` and sockets alike; the `ca` option of `tls.connect`
or `tls.createSecureContext` replaces the roots for that connection, as in
Node. Application code cannot turn verification off:
`rejectUnauthorized: false` is refused with `ERR_NEXTRS_TLS_VERIFY_REQUIRED`
before anything is contacted, unless the operator lists that destination in
`--net-tls-insecure`; even then the handshake signatures are verified, the
socket reports `authorized: false` with the verifier's finding, and the
connection is logged and counted. A `checkServerIdentity` callback runs
after the built-in name check and can only add a rejection. The
`NODE_TLS_REJECT_UNAUTHORIZED` environment variable has no effect. TLS 1.2
and 1.3 only, AEAD cipher suites only, no renegotiation and no session
resumption. For STARTTLS (`tls.connect({ socket })`), bytes the peer sends
after its "go ahead" reply are parsed as TLS: injected plaintext fails the
handshake instead of being read as protected data.

## Cache contents

The data cache is written by Rust, not by JavaScript. JavaScript passes cache
keys and values; file names are hashes of the keys, files are private to the
user, and the directory must be outside the paths JavaScript can read.
Cached responses can contain user data, so treat `--cache-dir` and
`--image-cache-dir` like application data. With `--cache-dir`, this
includes `"use cache"` and `"use cache: remote"` entries, which `next
start`'s built-in handler keeps in memory only: a cached function keyed by
a user's id stores that user's result on disk (mode 0700).
`"use cache: private"` results never reach the cache.

## Resource limits

CPU and heap limits are per isolate: there is no per-request CPU limit. A
request that keeps the CPU busy past `--js-stall-timeout`, or exhausts the
heap, terminates its whole isolate and fails every request in it. Run more
than one isolate to contain this.

Request bodies have a deadline as well as a size limit. A body that NextRS
reads before JavaScript runs (for the proxy, or for an external rewrite) must
arrive within `--request-timeout`. Otherwise the client gets `408` and the
connection closes (for an external rewrite whose upstream already
answered, the upload is aborted and the response ends instead). A body JavaScript reads is covered by the same deadline
as the handler. Connections are capped in total (`--max-connections`), not
per client: put a proxy that limits connections per client in front of a
public deployment.

Admission, queue, body, response-buffer, connection and image limits are
listed in [configuration.md](configuration.md). Image work is bounded by
memory as well as by count: each transformation reserves its estimated
memory before it starts, and source bytes held in memory have their own
budget.

`--net-ca-file` adds trust anchors for outbound connections (fetch and
sockets); it never turns certificate verification off, and it applies only
to destinations `--net-allow` already allows.

## Server Actions

- **Server Actions are public endpoints.** Anyone who has a page can call its
  actions, so authorization belongs in each action, as with `next start`.
- **Next's own checks run unchanged:** the `Origin` comparison (with
  `serverActions.allowedOrigins`), body limits and closure decryption. That
  comparison trusts `X-Forwarded-Host`; see
  [Reverse proxies](#reverse-proxies-and-forwarded-headers).
- **Self-requests stay in-process.** Next's requests to its own server
  (redirect payloads, forwarding an action to another page) are served
  inside the process and never use the network.
- **No automatic retries.** A request that reached JavaScript is never
  retried: if its isolate fails, the client gets a `502` and cannot know
  whether the mutation happened. Do not retry actions on `502` or `504`
  automatically.

## Reverse proxies and forwarded headers

Next.js trusts `X-Forwarded-Host` and `X-Forwarded-Proto` for the Server
Action origin check, redirects and absolute URLs. Without configuration,
NextRS removes these headers from every request; `next start` passes them
through from every client (`--pass-forwarded-headers` does the same).

- Behind a reverse proxy, list it with `--trusted-proxy CIDR`: its headers
  are kept and they are removed from every other connection. Without that,
  the proxy's headers are removed too ([configuration](configuration.md#reverse-proxies)
  lists the effects).
- With no proxy in front, use `--strip-forwarded-headers`.
- With a chain of proxies, list the one that connects to NextRS.
- **The trusted proxy must overwrite, not append.** Next uses the first
  `X-Forwarded-Host` value. A proxy that appends its value to the one the
  client sent lets the client's value win, even with `--trusted-proxy`.
- Removing them (the default, `--strip-forwarded-headers`, and untrusted
  peers with `--trusted-proxy`) also removes the client-address and original-host headers
  that CDNs and load balancers set (`X-Real-IP`, `True-Client-IP`,
  `CF-Connecting-IP`, `Fastly-Client-IP`, `X-Client-IP`,
  `X-Cluster-Client-IP`, `X-Original-Host`, `X-Host`, `X-Forwarded-Server`,
  `Fly-Client-IP` and similar). Next ignores those headers, but rate
  limiters, geo lookup and logging libraries often trust them. The list is
  not exhaustive: if the application trusts another header for the client's
  address, make the proxy set it.
- **`Host` is always the client's.** When `X-Forwarded-Host` is absent, Next
  uses `Host`. That is also true for `next start`, and a browser cannot
  choose `Host` for a cross-site request. Reject unexpected hosts at the
  proxy if the application relies on them.

`--trusted-proxy` never makes an `Origin` acceptable that Next would refuse;
it only decides whose forwarded headers Next sees. Next's internal headers
are removed from every client request regardless.

What pass-through allows: with it, a client that sends `Origin:
https://evil.example` together with `X-Forwarded-Host: evil.example` passes
Next's Server Action origin check, on `next start` and on NextRS with
`--pass-forwarded-headers` alike.
- A browser cannot add that header to a cross-site request without a CORS
  preflight. Other clients can, but they do not carry a victim's cookies.
- The default, `--strip-forwarded-headers` and `--trusted-proxy` close the
  case. Strip, a trusted proxy, an untrusted proxy, pass-through and
  `next start` were verified on a real application, Velasia Airways
  ([results](../benchmarks/certification/results/velasia-airways/http-security/)).
- Startup warns when `--pass-forwarded-headers` is used on a non-loopback
  `--host`.

Client-visible errors: NextRS's own error responses are fixed texts with an
`x-nextrs-error` code. JavaScript error messages are logged, never sent to
the client. A rewrite to another origin that the network policy refuses
answers `502` with a fixed text; the reason (the origin, or the class of
the address its host resolved to) is in the log only.

## Proxies are not authorization

NextRS runs `proxy.ts` exactly where and as `next start` does, including
Next's matcher semantics, so a matcher that misses a path misses it here
too. Check the session in Server Actions and route handlers as well.

With interception routes, the proxy sees the path the client requested,
never the intercepting route a soft navigation is rewritten to, and an
intercepting route's own path (`/(.)photo/1`, `/feed/(..)photo/1`) can be
requested directly, as with `next start`. A matcher written for
`/photo/:path*` does not run for those paths: cover them in the matcher
too, or, better, check authorization in the intercepting page or its
layout.

In matchers, `has`/`missing` conditions and `next.config` rules, the
class escapes `\d`, `\w` and `\b` are ASCII, as in Next.js (which compiles
these regular expressions without the `u` flag), and `\s` is JavaScript's
whitespace set. A request target with raw non-ASCII bytes is refused with
`400`, as Node does; percent-encoded, it is routed as `next start` routes
it.

Routing fails closed. NextRS evaluates the matchers' and `next.config`
rules' regular expressions in Rust, with a backtracking limit for patterns
that use lookarounds. When a request makes a pattern exceed it, so that
NextRS cannot tell whether a proxy matcher, a `has`/`missing` condition or
a header, redirect or rewrite rule applies, the request is answered `500`
and the route does not run. For `next.config` headers and redirects, the
proxy's matchers and `beforeFiles` rewrites, the proxy has not run either;
`afterFiles` and `fallback` rewrites and the headers applied to a matched
route are evaluated after the proxy, whose response is then discarded.
`next start` keeps evaluating instead. Matchers written as plain paths
(`/dashboard/:path*`) do not reach the limit; a matcher or condition with a
custom regular expression group that nests repetition can.

With a `basePath` and Next's `i18n` config, `request.nextUrl.pathname` in
the proxy is not always the path without them: on a Next.js 16.4.6 build
with `basePath`, `i18n` and `trailingSlash`, a request to
`/base/de/secret-pages/` (a locale other than the default) reaches the
proxy as `/base/de/secret-pages/`, while `/base/secret-pages/` reaches it
as `/secret-pages/`. NextRS runs Next's own proxy code and does the same
as `next start`. A check such as `pathname.startsWith("/secret")` then
misses the localized path: match both forms, or authorize in the page.

`Next-URL` is a request header, so a client can send it on any request,
and the response then is the intercepting view; such responses carry
`Vary: next-url`, as with `next start`. A CDN or shared cache in front of
NextRS that ignores `Vary` can store that view and serve it for the page:
make it key on `Next-URL`, or not cache those paths. (With a `basePath`,
the page's own responses do not vary on `Next-URL`, as with `next
start`.)

## Metrics endpoint

`--metrics-addr` exposes counters, per-isolate state, process memory and the
first line of the last isolate failure (which can contain application error
text, in `/metrics.json`). No request paths, headers, URLs or cache keys are
used as labels: every label comes from a fixed set, so the number of series
does not grow with traffic. Keep it on loopback or a private network;
`/readyz` and `/healthz` are meant for the orchestrator, not the public.

The endpoint has no authentication. Its listener is bounded on its own: at
most 16 connections at once, and 10 s to send a request's headers or to
accept the response. A client that opens connections to a reachable
metrics port and sends nothing is disconnected, and cannot take the file
descriptors the main listener needs. Startup warns when the address is not
loopback.

## Logs

NextRS writes its logs to stderr (`--log-format json` for collectors). It
keeps request data that can carry credentials out of them:

- **Never logged:** request headers and bodies, cookies, query strings, and
  environment variable values: `--js-env` names, `--load-env` files and the
  Server Actions key are logged by name only. (The exceptions are
  `NEXT_DEPLOYMENT_ID`, `PORT` and `__NEXT_PRIVATE_ORIGIN`: when NextRS
  replaces a value passed for them, as `next start` does, the warning shows
  both values.)
- **Requests** appear in JavaScript diagnostics (timeouts, handler errors)
  by method and path, without the query.
- **Outbound destinations** that the network policy refuses are named by
  origin only: in the error `fetch` or a socket raises in the application,
  and in NextRS's own warnings for remote images and rewrites to other
  origins. A refusal because of the address a host resolved to names that
  address, for the operator; NextRS never sends it to the client.
- **Image sources** in optimizer warnings are logged without their query
  or fragment (signed storage URLs carry tokens there).
- **Application errors** are logged with their message and stack, as the
  application produced them. An error message that includes a secret or
  request data is logged as it is: keep secrets out of error messages. In
  the text format, a message with line breaks spans several lines; the
  JSON format escapes them.

NextRS has no access log. Warnings about individual requests (a refused
rewrite, an image that could not be optimized) are not rate-limited: put
a rate limit on log ingestion, or at the reverse proxy, if clients can
trigger them at volume.

## Unsupported-feature bypass

`--allow-unsupported` removes a safety check. It lets NextRS start a build
that uses features it cannot apply (edge middleware, deployment-adapter
output that disagrees with the build's manifests). It does **not**
implement them. Edge middleware does not run at all then, so any
authorization it performs is skipped for every request: a build with edge
middleware also needs `--skip-middleware` to start, and a build that sets
`skipProxyUrlNormalize` with a proxy needs `--ignore-skip-proxy-url-normalize`
(the proxy would see normalized URLs, so a matcher written for the raw
form does not run). Each skipped feature is
logged at `error` level when the server starts. (Next's `i18n` config with App Router routes no longer
needs it: such a build starts with a warning and is served as `next
start` serves it; see [compatibility](compatibility.md).) A build with a proxy
started without the executor answers `501` for every request the proxy
matches, rather than skipping the proxy.

## Supply chain

- Release archives and the npm package carry the same binary, with a
  SHA-256 checksum in both ([installation](installation.md)); the npm
  package is published with provenance.
- From this release on, release builds link a V8 library pinned by
  SHA-256, and the release build refuses a library that does not match.
- Rust dependencies are locked (`Cargo.lock`) and checked against the
  RustSec advisory database on every change.
