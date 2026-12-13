# Upgrading

What changes for an existing deployment between NextRS releases, and what
to do about it. Every release so far is an experimental prerelease, and
prereleases may change defaults. Read the release notes on
[GitHub Releases](https://github.com/nextrs-sh/nextrs/releases) as well;
they also list security fixes.

- [From 0.1.0-rc.5](#from-010-rc5)

## From 0.1.0-rc.5

This release makes the defaults safer for deployments that receive
untrusted traffic. Most applications need no change. Deployments behind a
reverse proxy, in a container with a small memory limit, or started with
`--allow-unsupported` or `--v8-flags` should read the first section.

**Check first.** Run Doctor with the options you start with and the
container's memory limit; it reports each refusal below before you deploy:

```bash
npx nextrs doctor . <your nextrs start options> --container-memory <MiB>
```

### Changes that need action

| Change | Who is affected | What to do |
|---|---|---|
| **Forwarded headers are not trusted by default.** `X-Forwarded-*`, `Forwarded`, `X-Real-IP` and the client-address headers CDNs set are removed from every request unless the connection comes from an address listed with `--trusted-proxy`. rc.5 passed them through from every client, as `next start` does. | Deployments behind a reverse proxy or load balancer | Add `--trusted-proxy <proxy address or CIDR>` (`127.0.0.1` for a proxy on the same host). Without it, Next.js sees the scheme `http` and the proxy's address for every client, and Server Actions can answer `500`. `--pass-forwarded-headers` restores rc.5's behaviour, only behind a proxy that overwrites these headers on every request ([reverse proxies](configuration.md#reverse-proxies)) |
| **Edge middleware is never skipped silently.** With `--allow-unsupported`, a build with edge-runtime middleware also needs `--skip-middleware`. | Builds with edge middleware started with `--allow-unsupported` | Move the middleware to a Node.js `proxy.ts`. `--skip-middleware` starts the build with every request served without the middleware, so any authorization in it does not apply |
| **`skipProxyUrlNormalize` needs its own acknowledgment.** A build that sets it (or the former `skipMiddlewareUrlNormalize`) with a proxy needs `--ignore-skip-proxy-url-normalize` beside `--allow-unsupported`. | Builds with that setting | Remove the setting and write proxy matchers for normalized URLs. The flag starts the build with the proxy seeing normalized URLs |
| **V8 heaps follow a container's memory limit.** Without `--profile` or `--js-heap-limit`, the heaps are sized from a container limit below the machine's memory, as `--js-heap-limit auto` does. rc.5 kept V8's sizing from the machine's memory, which could grow past a container's limit. | Containers with a memory limit | Nothing, usually. `--profile performance` keeps V8's own sizing. An explicit `--js-heap-limit MIB` is applied as given |
| **Too little memory refuses to start.** When the container's limit cannot hold every isolate's minimum heap (64 MiB) beside NextRS's reserve, `nextrs start` exits with what it needs, for example 4 isolates in 256 MiB. | Small containers with several isolates | Use fewer `--isolates`, smaller caches or more memory. The error names the figures |
| **`--v8-flags` is checked.** Heap and garbage-collector tuning flags are accepted; other flags need `--allow-unsafe-v8-flags`, and flags that expose engine internals, remove WebAssembly bounds checks or fix the hash seed are refused. | Deployments with `--v8-flags` | Keep only tuning flags in production |
| **Invalid durations are start errors.** A negative, infinite or out-of-range `SECONDS` value (more than one year) stops startup with the option's name. | Command lines with such values | Correct the value |

### Changes in behaviour

| Area | rc.6 behaviour |
|---|---|
| **Image budgets** | Under a container memory limit, the defaults of `--image-memory-budget`, `--image-source-budget` and `--image-cache-max-memory` are a quarter, an eighth and a sixteenth of the limit (at most 1024, 512 and 64 MiB). Work above the budget is served unchanged rather than transformed. Set the flags to choose the budgets ([image optimization](configuration.md#image-optimization)) |
| **Data cache accounting** | `--cache-max-memory` counts entry keys and the bookkeeping of evicted pages, not only values, so the cache holds somewhat fewer entries for the same setting |
| **Request bodies** | A body read for the proxy (middleware) or for a rewrite to another origin answers `408` with `Connection: close` after `--request-timeout`. A new `--request-body-idle-timeout` (30 s) fails a body whose client stops sending it. Without `--native-buffer-budget`, request bodies buffered for the proxy share a bound of max(64 MiB, 4 × `--max-request-body`); beyond it, `503` |
| **Responses** | Static files above 4 MiB are streamed instead of read whole. A response with more than 2,048 header lines answers `502` |
| **Requests** | Request targets with raw non-ASCII bytes answer `400`, as `next start` does. Dotfiles under `public/` are not served, as `next start` does |
| **Cancelled requests** | A request whose client disconnects counts against its isolate until its JavaScript settles or a grace period passes, so abandoned work cannot pile up; a request whose client left before it started is not run |
| **Isolate recovery** | An isolate blocked in native code is replaced 30 s after its termination, and shutdown no longer waits for it. Failure logs name the routes in flight |
| **Node.js APIs** | `crypto.pbkdf2` work per call is limited (`ERR_NEXTRS_CRYPTO_LIMIT`). `Function.prototype.call`, `apply` and `bind` cannot be replaced by assignment on `Function.prototype` |
| **Routing** | Template-path parameters (`%5Bslug%5D` paths) follow `next start` |
| **Metrics listener** | `--metrics-addr` accepts at most 16 connections and allows 10 s to send a request's headers or accept the response |
| **Errors and logs** | A rewrite to another origin that the network policy refuses answers `502` with a fixed text; the reason is in the log. Image optimizer warnings name the source without its query. External-rewrite refusals are logged by origin |
| **Edge routes** | A Pages Router edge route's `501` names `export const config` (the Pages Router's runtime declaration) |
| **Doctor** | `nextrs doctor` accepts every `nextrs start` option and checks memory sizing (`--container-memory`), `--v8-flags`, the metrics address, network exceptions and the acknowledgments above ([Doctor](cli/doctor.md)) |

### Upgrading

1. Install the new version (prereleases use exact versions):
   `npm install --save-dev --save-exact @nextrs/cli@<version>`.
2. Run `nextrs doctor` as shown above, with your start options.
3. Add `--trusted-proxy` behind a reverse proxy.
4. Start it in a staging environment with your container's memory limit,
   and compare its responses with the previous version.
