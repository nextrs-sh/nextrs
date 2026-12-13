# Troubleshooting

What to check when NextRS does not install, does not start, or does not
serve an application the way `next start` does.

- [Diagnose first](#diagnose-first)
- [Installation and launcher errors](#installation-and-launcher-errors)
- [Runtime problems](#runtime-problems)
- [Reporting a problem](#reporting-a-problem)

## Diagnose first

| Command | What it tells you |
|---|---|
| `nextrs inspect <app>` | How each route of the build will be served, and every `[unsupported]` diagnostic. NextRS refuses at startup what it cannot serve correctly. |
| `nextrs doctor <app>` (from 0.1.0-rc.3) | Read-only checks of the environment, the installed Next.js, Node.js API use in the server code and the planned options (pass your `nextrs start` options, and `--container-memory` for the deployment's limit), each with what to change. See [doctor](cli/doctor.md). |
| `nextrs start --help` | Every option of the binary you are running. |
| `--log-format json` | Structured logs; executor errors are logged under `nextrs::executor` with the route. |
| `--metrics-addr` | Prometheus metrics; [deployment](deployment.md#what-to-watch) lists the ones that explain overload, isolate restarts and memory. |

## Installation and launcher errors

| Message | Cause | Fix |
|---|---|---|
| `npm error code EBADPLATFORM … Unsupported platform for @nextrs/cli` | not Linux x64 glibc | Use a supported system or image. There is no build from source behind the package. |
| `nextrs: this package holds a Linux x86_64 binary; this system is '…'` | another OS or CPU (pnpm installs it; npm would refuse) | The same. |
| `nextrs: NextRS needs glibc 2.35 or later; this system has glibc 2.31` | the distribution is too old (Ubuntu 20.04, Debian 11) | Ubuntu 22.04+, Debian 12+, or a newer base image |
| `nextrs: this system uses musl libc (for example Alpine Linux)` | Alpine, after a forced install | A glibc image such as `debian:12-slim` |
| `nextrs: the native binary is missing: …` | the package directory was modified or pruned | `rm -rf node_modules && npm ci` (or `pnpm install --force`) |
| `nextrs: the native binary is not executable: …` | the file mode was lost, for example after copying through a tool that drops modes | Reinstall, or `chmod 0755` the path shown |
| `error while loading shared libraries: libgcc_s.so.1` | a stripped image without the GCC runtime library | Use a base image with `libgcc_s` (any Debian or Ubuntu image) |
| `npm error code EINTEGRITY` / `ERR_PNPM_TARBALL_INTEGRITY` | the downloaded tarball is not the one the lockfile recorded | Do not override. Find out why the tarball changed. |
| The server keeps running after the process manager stopped `npx` | `npx` / `npm start` under a process manager | Start `node_modules/.bin/nextrs` or the native binary directly (see above) |

For runtime errors, such as startup refusals, `501`, `fetch` failures or
proxies, see [`release/README.md`, Troubleshooting](../release/README.md#16-troubleshooting).

## Runtime problems

| Situation | Steps |
|---|---|
| Startup refused, `unsupported-next-version` | Rebuild the application with Next.js 16.4.x. `--allow-unsupported` starts it anyway, with undefined behaviour |
| Startup refused: `--js-heap-limit auto: … cannot hold N isolate(s)` | The container's memory limit cannot hold the isolates' minimum heaps beside NextRS's reserve; the message says how much is needed. Use fewer `--isolates`, smaller caches, or more memory. `nextrs doctor --container-memory <MiB>` shows the same decision before deploying. An explicit `--js-heap-limit MIB` starts anyway, at the risk of an out-of-memory kill |
| Startup refused: `pass --skip-middleware as well` or `pass --ignore-skip-proxy-url-normalize as well` | The build has edge middleware, or sets `skipProxyUrlNormalize` with a proxy. `--allow-unsupported` alone no longer skips them: the middleware would not run at all, or the proxy's matchers would see normalized URLs. Use a Node.js `proxy.ts`, or remove the setting; the extra flags start the build without that protection |
| Startup refused: `V8 flag not allowed` or `need --allow-unsafe-v8-flags` | `--v8-flags` accepts heap and garbage-collector tuning flags only. Remove the others in production |
| Redirects and absolute URLs use `http://`, the wrong host, or one client address for everyone, behind a proxy | Forwarded headers are removed unless the connection comes from `--trusted-proxy`. List the proxy's address (`127.0.0.1` for a proxy on the same host); the first request with such headers logs a warning naming the option |
| Rewrites to another origin answer `502` with `x-nextrs-error: external-rewrite-denied` | The destination is not allowed by `--net-allow`, or its host resolves to a private address not in `--net-allow-addr`. The warning in the log names the origin and the reason; the client sees a fixed text |
| Startup fails with an application error | Usually a missing `--js-env` variable: startup names unset ones. Run the build under `next start` with the same environment to compare |
| Server Actions answer 500 behind a proxy | The public host is not reaching Next. Add the proxy with `--trusted-proxy` and make it set `X-Forwarded-Host` and `-Proto` |
| `fetch` fails in the application | The destination or its address is not allowed. Logs name the refused host. Add `--net-allow` (and `--net-allow-addr` for private ranges) |
| Repeated `cpu_stall` restarts | Usually a route does synchronous work longer than `--js-stall-timeout`: fix the route, or raise the limit knowing it affects every request on that isolate. The same reason is reported when a turn is blocked off the CPU (a very slow disk, heavy swapping or CPU throttling) for 6 times the limit; the error log gives `cpu_ms` and `busy_ms` (wall time), and `cpu_ms` far below `busy_ms` points to the host |
| Requests to a slow database end with `504` | That is `--request-timeout`, not a stall: a request waiting on I/O does not block its isolate. Raise `--request-timeout`, or set a timeout in the database client |
| Memory stays high for a minute or two after load | V8 shrinks heaps after load by itself, sooner for isolates that rendered pages than for ones that only served route handlers (see [configuration.md, Memory per isolate](configuration.md#memory-per-isolate)). Use `--memory-reclaim-idle` or `--profile balanced` to reclaim at a set time |
| Memory keeps rising | Compare heap after GC (application state) with anonymous RSS (native). Lower `--js-heap-limit`, `--cache-max-memory` or `--image-memory-budget`, or add `--v8-flags="--max-semi-space-size=8 --min-semi-space-size=8"` (measured: about a third less anonymous memory, and up to 10 % less peak throughput on render-heavy routes) |
| Memory rises after isolate restarts, then levels off | Each replaced isolate (a stall, crash or heap limit; `nextrs_executor_restarts_total`) leaves the memory its thread freed in the native allocator. By default it is kept. Any reclamation option or profile (`--memory-reclaim-idle`, `--memory-pressure-reclaim`, `--profile balanced`) also returns it after each replacement (`nextrs_executor_allocator_trims_after_replacement_total`); see [configuration.md, Memory](configuration.md#memory) |
| Disk full on the cache volume | Serving continues from memory; `nextrs_cache_errors_total` rises. Free space, or lower `--cache-max-disk` |

## Reporting a problem

Open an [issue](https://github.com/nextrs-sh/nextrs/issues) with the
NextRS version (`nextrs --version`), the Next.js version, the command line,
the output of `nextrs inspect` (and `nextrs doctor --json` from
0.1.0-rc.3), and, for a difference from `next start`, the request and both
responses. Report security issues privately, as
[SECURITY.md](../SECURITY.md) describes.
