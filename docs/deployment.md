# Deployment

How to run NextRS in a production-like deployment: what to check before
deploying, how to start the process so that signals reach it, Docker,
health probes, shutdown and the metrics worth watching. NextRS is
experimental software and has not run in production; read the
[security notice](security.md) first. For every option, see
[configuration.md](configuration.md); when something goes wrong, see
[troubleshooting](troubleshooting.md).

## Before deploying

1. Build the application with `next build` as usual (`output: 'standalone'`
   works, monorepos included).
2. Run `nextrs inspect <app>`.
   - The Next.js version must be 16.x; it is tested on 16.4.x. A build of
     another major is refused at startup.
   - Read every `[unsupported]` diagnostic.
3. List the environment variables the application reads (`--js-env NAME`
   for each) and the origins it fetches (`--net-allow`, plus
   `--net-allow-addr` for private addresses).
4. Choose the forwarded-header policy:

   | Deployment | Flags |
   |---|---|
   | Behind a proxy or load balancer | `--trusted-proxy <proxy CIDR>` |
   | Clients connect directly | `--strip-forwarded-headers` (or nothing: the headers are removed by default) |

5. Size it.
   - `--isolates`: about one per CPU core you give to rendering.
   - Give the container a memory limit. Without a profile, NextRS sizes
     the V8 heaps from it (as `--js-heap-limit auto`), and refuses to
     start when the limit cannot hold the isolates. An explicit
     `--js-heap-limit MIB` is applied as given.
   - In containers of 512 MiB or less, consider `--profile balanced` or
     `--profile low-memory`, which also reclaim memory after load
     ([Memory](configuration.md#memory)).
6. Check the plan with Doctor, using the same options and the container's
   limit:

   ```bash
   nextrs doctor /srv/app --host 0.0.0.0 --js-runtime embedded-v8 --isolates 4 \
     --trusted-proxy 10.0.1.0/24 --metrics-addr 10.0.1.20:9100 --container-memory 2048
   ```

   It reports what `nextrs start` would refuse, the heap each isolate
   gets, whether the memory budgets together exceed the limit, and
   security-relevant options ([Doctor](cli/doctor.md)).

## Example

```bash
nextrs start /srv/app --host 0.0.0.0 --port 3000 \
  --js-runtime embedded-v8 --isolates 4 \
  --js-env DATABASE_API_URL --net-allow https://api.internal --net-allow-addr 10.0.0.0/8 \
  --trusted-proxy 10.0.1.0/24 \
  --cache-dir /var/cache/nextrs/data --image-cache-dir /var/cache/nextrs/images \
  --metrics-addr 127.0.0.1:9100 --ready-min-isolates 2 --log-format json
```

The heaps are sized from the container's memory limit. `--net-allow-addr
10.0.0.0/8` is needed only because `api.internal` resolves to a private
address; keep such ranges as narrow as the destinations.

## Behind a reverse proxy

NextRS removes `X-Forwarded-*`, `Forwarded`, `X-Real-IP` and the
client-address headers CDNs set from every request, unless the
connection comes from an address listed with `--trusted-proxy`
([reverse proxies](configuration.md#reverse-proxies)). The proxy must
overwrite those headers, not append to them, and should forward the
public `Host`.

nginx on the same host:

```nginx
location / {
    proxy_pass http://127.0.0.1:3000;
    proxy_http_version 1.1;
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-Host $host;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_set_header X-Forwarded-For $remote_addr;
    client_max_body_size 10m;
    proxy_read_timeout 60s;
}
```

```bash
nextrs start /srv/app --port 3000 --js-runtime embedded-v8 --trusted-proxy 127.0.0.1
```

NextRS listens on loopback by default, so the proxy on the same host is
the only client, and `--trusted-proxy 127.0.0.1` names it. With the proxy
on another machine (or a load balancer in front of a container), bind
`--host` to an address it reaches and list the proxy's address or subnet
instead. With a chain of proxies, list the one that connects to NextRS.
Behind a proxy that is not listed, Next.js sees the scheme `http` and the
proxy's address for every client, and Server Actions answer `500` unless
the proxy forwards the public `Host`.

## Running in production

**The serving process is always the native `nextrs` binary.** What differs
is whether anything stays between it and the process manager:

| How you start it | Processes | Signals (SIGTERM from systemd, Kubernetes, `docker stop`) |
|---|---|---|
| `node_modules/.bin/nextrs start …` (npm or pnpm) | `nextrs` only: the launcher replaces itself | reach the server; graceful shutdown, exit 0 |
| `node_modules/@nextrs/cli/native/nextrs start …`, or a copied binary | `nextrs` only | reach the server; graceful shutdown, exit 0 |
| `npx nextrs start …`, `npm start` | npm (Node.js) → `sh -c` → `nextrs` | **not reliable.** On Debian and Ubuntu, `/bin/sh` (dash) dies on SIGTERM without passing it on. npm exits 143, and the server keeps running, orphaned. |
| `pnpm exec nextrs start …` | pnpm (Node.js) → `nextrs` | reach the server; pnpm reports 143 |

**What to use:**

- **Production and process managers:** `node_modules/.bin/nextrs`, or the
  native binary itself, as the process the manager starts.
- **Shell wrappers:** end them with `exec`.
- **Terminals:** Ctrl-C signals the whole process group, so `npx` and
  `pnpm exec` stop cleanly there.

For example:

```bash
exec ./node_modules/.bin/nextrs start . --host 0.0.0.0 --port 3000 --js-runtime embedded-v8 \
  --trusted-proxy 10.0.0.0/8 --cache-dir /var/cache/nextrs/data
```

Configuration, the network allowlist, forwarded headers, caches, health
endpoints and shutdown are in [`release/README.md`](../release/README.md)
and [configuration.md](configuration.md).

## Docker

[`examples/docker/Dockerfile`](../examples/docker/Dockerfile) is a tested
multi-stage build.

**Build stage** (`node:22-bookworm-slim`):

1. `npm ci` installs the application's dependencies, with `@nextrs/cli`
   as a devDependency.
2. `next build` builds with `output: "standalone"`.
3. The installed binary is checked against `BUILD-INFO.json`.

**Runtime stage** (`debian:12-slim`). It contains:

- `/usr/local/bin/nextrs`;
- the standalone output, with `.next/static` and `public`;
- the license files.

It has no Node.js, npm or Rust. NextRS is PID 1 and runs as an unprivileged
user.

**Keep NextRS as PID 1.**

- **Use the exec form.** The example uses
  `ENTRYPOINT ["/usr/local/bin/nextrs"]`. The shell form
  (`ENTRYPOINT nextrs …`) makes `/bin/sh` PID 1, and `docker stop` then
  waits for its timeout and kills the server.
- **Don't start an npm wrapper as the container's command.** Images that
  keep Node.js should still not run `npm start` or `npx nextrs` (or
  `pnpm exec`). Those make npm PID 1 with a shell in between, and SIGTERM
  may never reach the server.
- **Point at the binary.** Run `node_modules/.bin/nextrs` or the native
  binary instead.
- **An init.** If you need one for zombie reaping (`docker run --init`,
  tini), NextRS runs as its child: the init forwards SIGTERM to it. This
  variant has not been tested with the example image.

```bash
docker build -t my-app .
docker run --rm -p 3000:3000 my-app
```

In production, give the container a memory limit and lock it down (see
[deployment hardening](security.md#deployment-hardening)):

```bash
docker run --rm -p 3000:3000 --memory 1g \
  --read-only --tmpfs /tmp --cap-drop ALL --security-opt no-new-privileges \
  -v nextrs-cache:/var/cache/nextrs my-app
```

To check the image's command line against the container's limit, run
Doctor in the same container (the image's entry point is `nextrs`):
`docker run --rm --memory 1g my-app doctor /app --js-runtime embedded-v8`,
with the options of your `CMD`.

**Edit the `CMD` for your application:**

- `--js-env NAME` for each environment variable its JavaScript reads;
- `--net-allow` for each outbound destination;
- `--trusted-proxy` behind a load balancer.

**Base images.** The runtime base image must have glibc 2.35 or later and
`libgcc_s`:

- **Tested with this Dockerfile:** `debian:12-slim`.
- **Tested for the binary itself** (clean-install and npm tests):
  `ubuntu:22.04` and `ubuntu:24.04`.
- **Untested:** distroless and `scratch` images.
- **Fail:** Alpine (musl).

## Probes

| Probe | Endpoint (metrics listener) | Meaning |
|---|---|---|
| Liveness | `GET /healthz` | At least one isolate is ready |
| Readiness | `GET /readyz` | Not shutting down, and at least `--ready-min-isolates` isolates ready |

The HTTP listener opens only after every isolate has loaded the build and
run the application's `instrumentation` `register()`. A configuration error
(a missing required variable, an instrumentation exception) fails startup.

## Shutdown

On SIGTERM:

1. `/readyz` turns 503.
2. New connections are refused.
3. In-flight requests get up to `--shutdown-grace` seconds (default 10).
4. The process exits.

Give the orchestrator a termination grace longer than `--shutdown-grace`.
In-flight work is lost if the process is killed. NextRS never replays a
request.

## What to watch

| Symptom | Metric | Typical cause and response |
|---|---|---|
| Overload | `nextrs_executor_rejected_total{reason="overloaded"|"queue_timeout"}`, `nextrs_executor_queued_requests`, `nextrs_image_overloaded` | More traffic than the isolates (or image workers) handle: add isolates or instances, or raise `--max-queued` only if latency allows |
| Isolate failures | `nextrs_executor_failures_total{reason}`, `nextrs_executor_restarts_total` | `cpu_stall`: a request ran JavaScript without yielding past `--js-stall-timeout`. `heap_limit`: an isolate reached `--js-heap-limit`. Find the route in the logs (`nextrs::executor` errors) |
| Memory pressure | `nextrs_process_resident_memory_anon_bytes`, `nextrs_executor_heap_used_after_gc_bytes`, `nextrs_malloc_free_bytes` | Heap after GC rising steadily is application state. Free malloc bytes are retained by the allocator, not leaked. |
| Undersized compression cache | `nextrs_compression_cache_evictions`, `nextrs_compression_cache_misses`, `nextrs_compression_cache_hits` | Evictions rising about as fast as misses: the gzip copies in use do not fit, every request compresses again and resident memory grows (allocator retention). Raise `--compression-cache` or set `0`; see [Response compression](configuration.md#response-compression) |
| Slow responses | `nextrs_http_response_head_seconds`, `nextrs_http_request_duration_seconds` | Compare against upstream latency (`nextrs_fetch_duration_seconds`) |
| Where time goes | `nextrs_http_served_total{via}`, `nextrs_http_served_head_seconds{via}`, `nextrs_http_routing_seconds` | Which requests reach JavaScript (`via="executor"`: ISR and Partial Prerendering pages, dynamic routes, actions) and how long each source takes to its response head. Routing time includes the proxy (`nextrs_http_proxy_runs_total`) |
| Client disconnects | `nextrs_http_response_bodies_total{outcome="aborted"}` | Normal at a low rate |
| Broken streams | `nextrs_http_response_bodies_total{outcome="failed"}` | An application error after the response started; see logs |
| Cache problems | `nextrs_cache_errors_total{reason}` | Disk errors degrade the cache to memory. Check the cache volume |

