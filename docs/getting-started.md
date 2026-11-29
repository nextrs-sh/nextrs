# Getting started

Serve an existing Next.js application with NextRS in four steps. You keep
building with Next.js; NextRS replaces only `next start`.

**You need:** Linux x86_64 with glibc 2.35 or later (Ubuntu 22.04+,
Debian 12+), a Next.js 16.4.x application, and Node.js for `next build`.
Running NextRS needs no Rust, Cargo or Node.js: the npm package carries a
precompiled binary. Other platforms are refused
([supported platforms](installation.md#supported-platforms)).

## 1. Install

In the application's directory:

```bash
npm install --save-dev @nextrs/cli@0.1.0-rc.2
```

Release candidates are installed by exact version. pnpm works the same way
(`pnpm add -D @nextrs/cli@0.1.0-rc.2`, then `pnpm exec nextrs …`). For the
standalone binary from GitHub Releases, see [installation](installation.md).

## 2. Build with Next.js, as usual

```bash
npx next build
```

## 3. Check the build

```bash
npx nextrs inspect .
```

`inspect` reports how each route will be served (from Rust, or by Next.js's
compiled handlers in embedded V8) and lists every `[unsupported]` feature.
NextRS refuses at startup to serve what it would serve incorrectly. From
0.1.0-rc.3, `npx nextrs doctor .` also checks the environment, Node.js API
use in the server code and the options you plan to use
([doctor](cli/doctor.md)).

## 4. Serve it

```bash
npx nextrs start . --js-runtime embedded-v8
```

NextRS listens on <http://127.0.0.1:3000> (`--host`, `--port`).
`--js-runtime embedded-v8` is required for anything dynamic: server
rendering, Route Handlers, Server Actions, ISR and `proxy.ts`. Without it,
only prerendered pages and static files are served.

Compare a few pages with `next start` on the same build before going
further: NextRS treats `next start` as the reference, and the
[compatibility matrix](compatibility.md#capability-matrix) and
[known gaps](compatibility.md#known-gaps) list every difference it knows of.

## Next

- **Server code that calls APIs or reads environment variables:** outbound
  `fetch` is denied unless `--net-allow` names the destination, and only
  variables named with `--js-env` are visible
  ([configuration](configuration.md#outbound-network)).
- **Deploying:** start the binary directly, not through `npx`, so that
  SIGTERM reaches it; Docker, probes and shutdown are in
  [deployment](deployment.md).
- **Before exposing it to traffic:** read the [security notice](security.md).
- **Something did not work:** [troubleshooting](troubleshooting.md).
