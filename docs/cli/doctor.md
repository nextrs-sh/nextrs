# nextrs doctor

> **Availability: v0.1.0, from 0.1.0-rc.3.** `nextrs doctor` ships in
> `@nextrs/cli@0.1.0-rc.3` and its GitHub Release binary. The earlier
> prereleases, 0.1.0-rc.1 and 0.1.0-rc.2, do **not** include it: there
> `nextrs doctor` is an unknown subcommand. Doctor was first developed for
> v0.2.0; it moved into v0.1.0 with its checks unchanged.

`nextrs doctor` checks whether an existing Next.js application and its
production build suit NextRS, and says what to change. It reads files only:
the project, its build and the memory cgroup it runs in. It never runs
`next build`, JavaScript or a server, and creates no V8 isolate. It
creates nothing, changes nothing in the project and makes no network
request.

- [Running it](#running-it)
- [What it checks](#what-it-checks)
- [Memory](#memory)
- [Severity, status and exit codes](#severity-status-and-exit-codes)
- [JSON output](#json-output)
- [Common findings](#common-findings)
- [What Doctor cannot tell you](#what-doctor-cannot-tell-you)

## Running it

```bash
nextrs doctor                  # the current directory
nextrs doctor ./my-next-app    # a project directory (or its .next directory)
nextrs doctor . --json         # one JSON document on stdout, for CI
nextrs doctor . --strict       # warnings fail too
```

Through npm, with `@nextrs/cli` 0.1.0-rc.3 or later installed as a
development dependency of the application:

```bash
npx nextrs doctor
npx nextrs doctor . --json
npx nextrs doctor . --strict
pnpm exec nextrs doctor .
```

Without adding a dependency, name the package and its version:

```bash
npx --yes @nextrs/cli@0.1.0-rc.6 doctor .
```

Bare `npx nextrs` runs the `nextrs` command of the project's installed
`@nextrs/cli`. Where that package is not installed, npx looks for an npm
package called `nextrs`, which is not NextRS, so use the scoped form above.

Run `next build` first. Without a production build, Doctor still checks the
environment and the installed Next.js, but it reports the assessment as
**incomplete**.

To check a planned command line, pass the options you will give
`nextrs start`. Doctor accepts every option of `nextrs start` and parses
it with the same code, so a start command line can be checked as it is
(replace `start` with `doctor`):

```bash
nextrs doctor . --host 0.0.0.0 --js-runtime embedded-v8 --isolates 4 \
  --net-allow api.example.com --cache-dir /var/cache/my-app \
  --trusted-proxy 10.0.0.0/8 --js-env DATABASE_URL \
  --metrics-addr 10.0.0.5:9100 --container-memory 2048
```

`--container-memory` is Doctor's own option: the memory limit of the
container `nextrs start` will run in, when Doctor runs somewhere else.

| Option | Checked |
|---|---|
| `--json` | Print the report as one JSON document |
| `--strict` | Exit `1` on warnings as well as blockers |
| `--ignore-adapter-output` | Read the internal manifests, as `nextrs start --ignore-adapter-output` does |
| `--js-runtime` | Without it, Doctor assumes `embedded-v8` and reports whether the build needs it. With `none`, it reports what `nextrs start` would refuse or answer `501` |
| `--host`, `--trusted-proxy`, `--strip-forwarded-headers`, `--pass-forwarded-headers` | The forwarded-header policy, and whether the bind address is public |
| `--net-allow`, `--net-allow-addr`, `--net-ca-file`, `--net-*` | Parsed as `nextrs start` parses them. External rewrites are checked against the allowlist |
| `--cache-dir`, `--no-shared-cache`, `--isolates` | Whether the directory is outside the build and `node_modules` and writable (it is never created); the refusal `start` applies to `--no-shared-cache` with several isolates |
| `--image-cache-dir` | Outside the project and writable (it is never created) |
| `--js-env NAME` | Whether the variable is set where Doctor runs. Only its presence is reported |
| `--load-env` | Whether the project's `.env` files can be loaded (regular files inside the project); values are never reported |
| `--max-request-body` | Compared with `serverActions.bodySizeLimit` |
| `--container-memory` | The deployment's container memory limit (MiB). Without it, Doctor reads the limit of the cgroup it runs in, as `nextrs start` does |
| `--isolates`, `--profile`, `--js-heap-limit`, `--compression-cache`, `--prerender-cache`, `--native-buffer-budget`, `--js-external-memory-limit`, `--cache-max-memory`, `--image-memory-budget`, `--image-source-budget`, `--image-cache-max-memory`, `--memory-*` | The heap sizing `nextrs start` would apply, its refusals, and the budgets' sum ([Memory](#memory)) |
| `--v8-flags`, `--allow-unsafe-v8-flags` | `nextrs start`'s allowlist: refused flags, flags outside the tuning set, heap-size flags that replace the heap limit |
| `--metrics-addr` | Loopback, private or public |
| `--net-tls-insecure`, `--net-allow-addr`, `--net-ca-file` | Destinations allowed to skip certificate verification, ranges that cover a cloud metadata address, extra certificate authorities |
| `--allow-unsupported`, `--skip-middleware`, `--ignore-skip-proxy-url-normalize` | Which unsupported features `nextrs start` would serve the build without, and whether each acknowledgment it asks for is given |
| Other `nextrs start` options (`--port`, `--allow-traced-files`, limits, timeouts) | Parsed as `nextrs start` parses them, so an invalid value is an invocation error (exit `2`); not otherwise checked |

Colors are used only when stdout is a terminal. They are off with
`NO_COLOR` or `TERM=dumb`, so CI logs get plain text. Diagnostic logging
(`RUST_LOG`) goes to stderr and never mixes with the report.

The native binary must be able to run at all. Release binaries need Linux
x86_64 with glibc 2.35 or later. On other systems the binary does not load,
so Doctor cannot report anything there; the npm launcher prints the reason
instead (see [troubleshooting](../troubleshooting.md#installation-and-launcher-errors)). Node.js
is not needed to run Doctor.

## What it checks

Doctor reuses what `nextrs start` runs, so the two cannot disagree:

- **Build reading:** the adapter's inspection, the same one behind
  `nextrs inspect`.
- **Version policy:** the adapter's version functions and diagnostics.
- **Startup checks:** `nextrs start`'s own preflight. It loads the routing
  rules, route patterns, stored responses and image configuration, with no
  executor, no socket and no cache directory.
- **Runtime options:** `start`'s own flag parsers and directory checks.

The project may be someone else's checkout, `.next` included, so Doctor
does not let it point elsewhere:

- **Build metadata through a link out of `.next`.** If `.next/BUILD_ID`,
  or a link among the files directly in `.next`, `.next/server` or
  `.next/nextrs`, resolves outside `.next`, Doctor does not read the build
  (`NEXTRS-DOC-108`, a warning; the assessment is incomplete). Otherwise a
  link to `/proc/self/environ` or a credentials file would be printed as
  the build ID. `nextrs start` and `nextrs inspect` do follow such links.
- **Doctor's own reads** (`package.json`, `.env` files, file traces,
  `required-server-files.json`) are made only from regular files inside the
  project, its `.next` or its monorepo root, with a size limit. The
  installed `node_modules/next/package.json` may be linked from a package
  store; only a version-shaped value is kept from it.
- **The startup checks** load every prerendered response into memory and
  list `public/`. Doctor runs them only when each stored response is a
  regular file inside `.next`, they total at most 1 GiB, and `public/`
  has no linked directories. Otherwise it reports them as not run
  (`NEXTRS-DOC-107`, unknown).
- **Text output** shows control characters from the project (in a package
  name, a route) escaped, so they cannot drive the terminal.

| Section | Checks |
|---|---|
| Environment | Platform, C library and glibc version, NextRS version, whether the path is a Next.js project, installed Next.js against the version policy |
| Build | `.next` present and readable, the Next.js version of the build (tested / untested / unsupported / advisories), installed versus build version, `node_modules/next` present when JavaScript runs, `nextrs start`'s startup checks, stale adapter output, missing `.next/static` |
| Compatibility | App Router, Pages Router, dynamic SSR, Route Handlers, `generateStaticParams`, Server Actions, ISR, Cache Components and Partial Prerendering, custom cache handlers, the Node.js proxy, edge middleware, `skipProxyUrlNormalize`, `next.config` rules, image optimization, edge-runtime routes, interception routes, `i18n`, `instrumentation.ts` |
| Node.js APIs | Native addons, TCP clients (database, cache, mail, queue drivers) and process-spawning packages in Next's file traces of each server entry |
| Runtime configuration | Whether `--js-runtime embedded-v8` is needed, outbound network for external rewrites, remote images and `fetch`, the data and image cache directories, forwarded headers and trusted proxies a loopback listener cannot hear from, `.env` files NextRS does not load, `--js-env` names, `NEXT_DEPLOYMENT_ID` with `runtimeServerDeploymentId`, the Server Actions key and body limit, the container memory limit, heap sizing and the sum of memory budgets, `--v8-flags`, the metrics address, network exceptions (`--net-tls-insecure`, metadata ranges), `--allow-unsupported` |

Each feature is classified with the statuses of the
[capability matrix](../compatibility.md#capability-matrix): `supported`,
`experimental`, `partial`, `unsupported`, and `unknown` for what no suite
covers. **Experimental means it works on the fixtures, not that it is
verified for your application.** A feature is never reported as
unsupported merely because its coverage is limited.

### How Node.js APIs are judged

`next build` writes a file trace (`.nft.json`) for every server entry. A
trace lists the files Next's tracer found reachable from that entry's
server code. Client-only imports, type imports and code removed by tree
shaking are not in it. Doctor reads the traces of `server/app`,
`server/pages`, the proxy and `instrumentation`. It does not read
`next-server.js.nft.json`, which describes `next start` itself (for
example, sharp for its image optimizer). Doctor reports:

- **native addons:** `.node` files;
- **TCP clients:** `pg`, `postgres`, `mysql`, `mysql2`, `mariadb`,
  `mongodb`, `mongoose`, `ioredis`, `redis`, `@redis/client`, `memcached`,
  `nodemailer`, `tedious`, `mssql`, `oracledb`, `cassandra-driver`,
  `amqplib`, `kafkajs`, `mqtt` and `nats`;
- **process spawners:** `puppeteer`, `playwright` and their `-core`
  packages, and `@sparticuz/chromium`.

These findings are warnings, not blockers. A traced package may be loaded
only on a path that never runs, or an optional addon may be loaded inside
`try`/`catch`. Doctor does not scan source text, so it cannot tell which
built-in modules (`node:http`, `node:net`, `node:child_process`, ...) the
code calls. It always says so with an `unknown` finding.

## Memory

`nextrs start` sizes its V8 heaps when it starts, from the memory limit of
the container it runs in ([configuration](../configuration.md#memory)).
Doctor applies the same function to the same figures, without starting an
isolate:

- **The limit (`NEXTRS-DOC-416`, info).** Read from the memory cgroup
  Doctor runs in, as `nextrs start` reads it, or taken from
  `--container-memory`. Run Doctor inside the container you deploy (for
  example `docker run … nextrs doctor /app`), or pass its limit.
- **The heap decision (`NEXTRS-DOC-416`).**
  - **error:** `nextrs start` would refuse to start, because the limit
    cannot hold the isolates' minimum heaps beside NextRS's reserve; the
    message is the one `nextrs start` prints.
  - **warning:** each isolate would get only the minimum heap; an explicit
    `--js-heap-limit` exceeds the memory; or V8 would size the heaps from
    the machine's memory under a container limit (`--profile performance`).
  - **info:** the heap limit each isolate gets.
- **The sum of the budgets (`NEXTRS-DOC-417`).** NextRS bounds several
  kinds of memory separately: the V8 heaps, its native reserve (an
  estimate), the compression cache, the prerender cache or native buffer
  budget, the data cache and the image optimizer's budgets. The heap
  sizing reserves room for some of them, not for the image budgets or the
  data cache. Doctor adds them up:
  - **warning:** the sum is above the limit. Each budget is enforced, but
    together they allow more than the container holds, so load that fills
    several of them at once can end in an out-of-memory kill.
  - **info:** the sum fits. This is never reported as a pass. The message
    lists what no budget bounds (ArrayBuffers without
    `--js-external-memory-limit`, fetch and socket buffers, the
    allocator's retained memory), and the application's own memory use is
    unknown to Doctor.

Without a heap limit (no container limit, or `--profile performance`),
V8 chooses each heap's limit when the isolate starts, so Doctor leaves the
heaps out of the sum and says so.

## Severity, status and exit codes

| Severity | Meaning | Text mark |
|---|---|---|
| `error` | A confirmed blocker: `nextrs start` refuses, or part of the app is known to answer `501` or fail | `✗` |
| `warning` | Likely to matter in production; not proven to break the app | `!` |
| `unknown` | Doctor could not decide. Never a failure, even with `--strict` | `?` |
| `info` | Context or a required option, with what to do | `i` |
| `pass` | A check that passed | `✓` |

The overall status is `blocked` (any error), then `incomplete` (no
readable build), then `warnings`, then `ok`.

| Exit code | Meaning |
|---|---|
| `0` | No confirmed blockers. Warnings and unknowns may remain |
| `1` | One or more confirmed blockers; with `--strict`, warnings too |
| `2` | Invalid arguments, or the check could not run (the path does not exist or is not a directory). Nothing is printed on stdout |

**Exit code 0 does not mean the application works under NextRS.** It
means Doctor found nothing that is known not to work. Test the build with
`nextrs start` and compare its responses with `next start`.

## JSON output

`--json` prints exactly one JSON document on stdout. The output is
deterministic: no timestamps, and findings in a fixed order (by section,
then check). Absolute paths of the machine are replaced by `.` (the
project), `<workspace>` (a monorepo root) and `~` (the home directory).
Environment variable values are never included: variables are reported by
name, and `.env` files are read only for their names.

```json
{
  "schemaVersion": 1,
  "cliVersion": "0.1.0-rc.3",
  "status": "incomplete",
  "complete": false,
  "strict": false,
  "exitCode": 0,
  "project": {
    "path": ".",
    "name": "my-app",
    "nextjsProject": true,
    "buildFound": false,
    "buildId": null,
    "metadataSource": null,
    "appRouter": null,
    "pagesRouter": null
  },
  "environment": {
    "os": "linux",
    "arch": "x86_64",
    "libc": "glibc",
    "glibcVersion": "2.39",
    "nextInstalled": "16.4.6",
    "nextBuild": null,
    "nextBuildSource": null
  },
  "findings": [
    {
      "code": "NEXTRS-DOC-101",
      "severity": "warning",
      "category": "build",
      "title": "Production build missing",
      "message": "No .next/BUILD_ID: route, feature and runtime-configuration checks need a production build, so this assessment is incomplete. Doctor never runs next build itself.",
      "component": ".next",
      "suggestion": "Run next build, then repeat nextrs doctor."
    }
  ],
  "summary": { "passed": 4, "info": 2, "warnings": 1, "errors": 0, "unknown": 0 }
}
```

A finding has a `code`, `severity`, `category` (`environment`, `build`,
`compatibility`, `node-apis`, `runtime-config`), `title` and `message`. It
may also have:

- `support`: the capability status;
- `component`: a route, file or option, relative to the project;
- `suggestion`;
- `docs`: a link;
- `inspectCode`: the `nextrs inspect` diagnostic the finding reports.

Codes are stable, so CI may match on them. A schema version change means a
field was removed or its meaning changed; new optional fields keep the
version.

## Common findings

| Code | Finding | What to do |
|---|---|---|
| `NEXTRS-DOC-101` | Production build missing | Run `next build`, then Doctor again |
| `NEXTRS-DOC-102` | Build metadata could not be read | Delete `.next` and rebuild; do not copy `.next` partially |
| `NEXTRS-DOC-104` | Next.js version unsupported (error) or untested (warning) | Build with Next.js 16.4.x, the tested line |
| `NEXTRS-DOC-006` | The version has published security advisories | Upgrade to 16.4.5 or later |
| `NEXTRS-DOC-105` | `node_modules/next` missing | Install production dependencies next to the build, or ship the standalone output with its `node_modules` |
| `NEXTRS-DOC-107` | `nextrs start` would fail to start (error), or its startup checks were not run (unknown) | Fix the rule, route or file the message names; when not run, start the build with `nextrs start` |
| `NEXTRS-DOC-108` | Build metadata links outside the build | Run Doctor on a build whose `.next` holds its own files |
| `NEXTRS-DOC-207`, `-212`, `-217` | Edge-runtime Server Actions, middleware or routes | Use the Node.js runtime (`proxy.ts` instead of edge middleware). With `--allow-unsupported --skip-middleware`, `-212` is a warning: the build starts and every request is served without the middleware |
| `NEXTRS-DOC-213` | `skipProxyUrlNormalize` with a proxy | Remove the setting and write matchers for normalized URLs. With `--allow-unsupported --ignore-skip-proxy-url-normalize` it is a warning: the proxy sees normalized URLs |
| `NEXTRS-DOC-209` | Cache Components (info, experimental) | Nothing to change: `"use cache"` and `"use cache: remote"` share one cache across isolates (unless custom handlers replace it), `"use cache: private"` results stay in their request |
| `NEXTRS-DOC-210` | Custom cache handlers (warning, experimental) | Handlers load as CommonJS or ES modules (a `.js` handler by its syntax: the project's `package.json` is not readable); their local modules must be required or imported by a literal path that the build traced, not through package `imports` or the project's name. Reach the store over `fetch` or an allowed TCP destination (`--net-allow tcp://…`), or keep `--isolates 1` for an in-memory handler (its state is per isolate). A handler that cannot load stops `nextrs start` |
| `NEXTRS-DOC-218` | Interception routes (info, experimental) | Nothing to change: soft navigations are rewritten to the intercepting route as `next start` rewrites them |
| `NEXTRS-DOC-219` | `i18n` config with App Router routes (warning, experimental) | Served as `next start` serves it (App Router routes are not localized); for localized App Router routes use `next-intl`'s middleware instead of Next's `i18n` config |
| `NEXTRS-DOC-224` | Intercepting routes whose own paths the proxy matcher misses while it covers the pages they intercept (warning, experimental) | A client can request an intercepting route's path directly, without the proxy (as with `next start`): check authorization in the intercepting page or its layout, or add the intercepting paths to the matcher. Doctor reads path patterns only, not `has`/`missing` conditions; a matcher is not authorization ([security.md](../security.md#proxies-are-not-authorization)) |
| `NEXTRS-DOC-225` | Route handlers that generate images with `next/og` (`ImageResponse`) at request time (warning, experimental) | They render with `@vercel/og`'s WebAssembly renderer; `sharp`, a native addon, is not loaded. Read fonts and images from `node_modules`, fetch them (with a `--net-allow` rule), or start with `--allow-traced-files`: project files, such as `assets/` read through `process.cwd()`, are readable only with it, and only when the build's file traces list them |
| `NEXTRS-DOC-301`, `-302`, `-303` | Native addons, TCP clients, process spawners in server code | Use pure-JavaScript, WebAssembly or `fetch`-based alternatives, or move the work behind an HTTP service |
| `NEXTRS-DOC-401` | Dynamic routes require `--js-runtime embedded-v8` | Start with `--js-runtime embedded-v8` |
| `NEXTRS-DOC-404`, `-405` | Cache directory unusable | Choose a directory outside the build and `node_modules`, writable by the service user |
| `NEXTRS-DOC-406` | The forwarded-header policy: removed by default (advice: behind a proxy, list it), or trusted from every client with `--pass-forwarded-headers` on a public address (warning) | `--trusted-proxy <proxy CIDR>` behind a proxy |
| `NEXTRS-DOC-407` | `.env` files are not loaded by NextRS (without `--load-env`), or with `--load-env` a file would stop startup | Pass each variable with `--js-env NAME`, or start with `--load-env`; with it, keep env files as regular files inside the project |
| `NEXTRS-DOC-409` | `NEXT_DEPLOYMENT_ID` required at runtime | Set it and pass `--js-env NEXT_DEPLOYMENT_ID` |
| `NEXTRS-DOC-413`, `-414`, `-415` | External rewrites, remote images or `fetch` need `--net-allow` | Add `--net-allow <host>` per destination (`--net-allow-addr` for private addresses) |
| `NEXTRS-DOC-416` | Container memory limit and heap sizing: `nextrs start` would refuse to start (error), give each isolate only the minimum heap or size the heaps from the machine's memory (warning) | Use fewer `--isolates`, give the container more memory, or drop `--profile performance` ([Memory](#memory)) |
| `NEXTRS-DOC-417` | The memory budgets add up to more than the container's limit (warning) | Lower the largest budgets (image budgets, `--cache-max-memory`), use fewer isolates, or give the container more memory |
| `NEXTRS-DOC-418` | `--v8-flags` refused (error), outside the tuning set or sizing the heap (warning) | Remove the flags in production; size heaps with `--js-heap-limit` |
| `NEXTRS-DOC-419` | Metrics on every interface or a public address (warning) | Bind `--metrics-addr` to loopback or a private address |
| `NEXTRS-DOC-420` | `--net-tls-insecure` destinations, `--net-allow-addr` ranges that cover a cloud metadata address (warning) | Trust the server's CA with `--net-ca-file`; narrow the range |
| `NEXTRS-DOC-421` | `--allow-unsupported` serves the build without features it uses (warning), or is not needed (info) | Remove the flag, or remove the features from the build |
| `NEXTRS-DOC-422` | `--trusted-proxy` ranges that a loopback listener never hears from (warning) | Trust `127.0.0.1` for a proxy on the same host, or bind `--host` to an address the proxy reaches |
| `NEXTRS-DOC-307` | Node.js API usage not fully analyzed | Exercise every server route under `nextrs start --js-runtime embedded-v8` and look for `NextRSUnsupportedError` |

Diagnostics of `nextrs inspect` that no check above covers are passed
through unchanged: `NEXTRS-DOC-190` (unsupported, an error), `-191`
(warning) and `-192` (info), with `inspectCode` naming them.

## What Doctor cannot tell you

- **Whether the application behaves the same as under `next start`.**
  Only the routes in NextRS's fixtures and certification applications have
  been verified.
- **Which Node.js built-ins or APIs the code calls,** or whether a traced
  package is used on a path that runs.
- **Which hosts server code fetches from.** Doctor knows only the
  destinations in the build's rewrites.
- **Runtime behavior under load:** memory, isolate stalls, timeouts.
  The memory checks compare configured limits and budgets; they do not
  measure the application, and a sum that fits is not a guarantee that
  the process stays inside the container.
- **Environment variables read at runtime** that are defined nowhere in
  `.env` files.
- **Builds it cannot read:** an unsupported platform, a corrupted `.next`
  (reported as a blocker), or build metadata linked from outside `.next`
  (reported as incomplete).

A `--deep` mode, with more static analysis that still runs nothing, is
future work. It is not implemented.
