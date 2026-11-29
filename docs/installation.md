# Installing NextRS

**Next.js still builds with Node.js. NextRS runs the production web server
in Rust and embedded V8.** Installing NextRS never needs Rust, Cargo or a
compiler: every channel delivers the same precompiled binary.

> [!IMPORTANT]
> **Availability.** NextRS is an experimental prerelease. Release candidates
> are published on both channels, with the same binary:
>
> - **npm:** `@nextrs/cli`, under the dist-tag `next`. Install a release
>   candidate by its exact version, as below.
> - **GitHub:** [Releases](https://github.com/nextrs-sh/nextrs/releases),
>   with the archive, its checksum and manifest.
>
> The commands below name **0.1.0-rc.3**, the next release candidate,
> which is not published yet. Until it is, use **0.1.0-rc.2**, the
> current one (it has no `nextrs doctor`).

## Contents

1. [Requirements](#requirements)
2. [Supported platforms](#supported-platforms)
3. [Install with npm](#install-with-npm)
4. [Install with pnpm](#install-with-pnpm)
5. [Try it without installing](#try-it-without-installing)
6. [Install the standalone binary](#install-the-standalone-binary)
7. [npm or standalone: differences](#npm-or-standalone-differences)
8. [Verifying what you installed](#verifying-what-you-installed)
9. [Next steps](#next-steps)

## Requirements

| Step | Needs |
|---|---|
| **Building the application** (`next build`) | Node.js and a package manager, as for any Next.js project. With the npm package, the same package manager installs NextRS. |
| **Running the server** | The `nextrs` binary, and a Linux x86_64 system with glibc 2.35 or later, `libgcc_s.so.1` and `libm.so.6` (present on every glibc distribution). No Node.js, Rust, Cargo or CA bundle: TLS uses NextRS's built-in Mozilla roots. |

**Two other things are unchanged:**

- **Supported builds.** NextRS serves official `next build` output of
  Next.js 16.4.x, tested on 16.4.6 and 16.4.5. See
  [compatibility](compatibility.md).
- **Your backends.** A database, an API or an authentication service written
  for Node.js keeps running on Node.js. NextRS replaces only the Next.js web
  server process.

## Supported platforms

| | Supported | Not supported (refused) |
|---|---|---|
| OS | Linux | macOS, Windows |
| CPU | x86_64 (`x64`) | arm64 and every other CPU |
| C library | glibc 2.35+ (tested on Ubuntu 22.04, Ubuntu 24.04 and Debian 12) | musl (Alpine), and glibc older than 2.35 (Ubuntu 20.04, Debian 11) |

**Other platforms are refused, at install or at the first run.**

- **Another OS, CPU or libc with npm:** the install stops with
  `EBADPLATFORM`.
- **The same with pnpm:** pnpm installs the package, because it checks these
  fields only for optional dependencies. `nextrs` then refuses to start and
  names the problem.
- **glibc older than 2.35:** this cannot be declared to npm. The package
  installs, then `nextrs` exits with a message naming the requirement.

**Nothing is ever compiled as a fallback.**

## Install with npm

Add NextRS as a development dependency of the application:

```bash
npm install --save-dev @nextrs/cli@0.1.0-rc.3
npx next build
npx nextrs start . --js-runtime embedded-v8
```

**What installing does.** It downloads one package, about 29 MB compressed
and 90 MB on disk. The package has no dependencies and no install scripts,
so the install is the same with `--ignore-scripts`.

**`--js-runtime embedded-v8` is required** for anything dynamic: server
rendering, route handlers, Server Actions, ISR and middleware. Without it,
NextRS serves only prerendered pages and static files. A build that needs
JavaScript is refused at startup.

**Check the build before serving it:**

```bash
npx nextrs inspect .
```

It reports how each route will be served, and anything unsupported.

From 0.1.0-rc.3 (rc.1 and rc.2 do not have it), `npx nextrs doctor .`
also checks the environment, the installed Next.js,
Node.js APIs in the server code and the runtime options you plan to use,
and says what to change. It runs nothing and changes nothing. See
[doctor.md](cli/doctor.md).

**Using an npm script.** For `npm run`, add:

```json
{ "scripts": { "serve:nextrs": "nextrs start . --js-runtime embedded-v8" } }
```

npm scripts and `npx` are fine during development. For a production
process, see [Running in production](deployment.md#running-in-production).

## Install with pnpm

```bash
pnpm add -D @nextrs/cli@0.1.0-rc.3
pnpm exec next build
pnpm exec nextrs start . --js-runtime embedded-v8
```

**pnpm 10 is fine as it is.** It does not run dependency build scripts unless
they are allowed. NextRS has none, so nothing needs to be allowed.

## Try it without installing

In an application that has already run `next build`:

```bash
npx --yes @nextrs/cli@0.1.0-rc.3 start . --js-runtime embedded-v8
pnpm --package=@nextrs/cli@0.1.0-rc.3 dlx nextrs start . --js-runtime embedded-v8
```

## Install the standalone binary

Without npm, download the archive from GitHub Releases, verify it and put
the binary on your `PATH`:

```bash
V=0.1.0-rc.3
curl -LO https://github.com/nextrs-sh/nextrs/releases/download/v$V/nextrs-v$V-linux-x86_64.tar.gz
curl -LO https://github.com/nextrs-sh/nextrs/releases/download/v$V/nextrs-v$V-linux-x86_64.tar.gz.sha256
sha256sum -c nextrs-v$V-linux-x86_64.tar.gz.sha256
tar -xzf nextrs-v$V-linux-x86_64.tar.gz
sudo install -m 0755 nextrs-v$V-linux-x86_64/nextrs /usr/local/bin/nextrs
nextrs --version
```

The full guide, covering operation, caches, limits and the archive layout,
is [`release/README.md`](../release/README.md).

## npm or standalone: differences

| | npm / pnpm | Standalone archive |
|---|---|---|
| Binary | the same bytes (SHA-256 `binary_sha256` in both manifests) | the same bytes |
| Installs with | your project's package manager; version pinned in the lockfile with an integrity hash | curl, sha256sum, tar |
| Location | `node_modules/@nextrs/cli/native/nextrs`, run through `node_modules/.bin/nextrs` | where you install it, e.g. `/usr/local/bin/nextrs` |
| Startup | a POSIX `sh` launcher checks the platform, then `exec`s the binary (a few ms) | the binary directly |
| Checksum record | `BUILD-INFO.json` in the package; the lockfile's integrity | `.sha256` file; `BUILD-INFO.json` |
| Includes | binary, launcher, `BUILD-INFO.json`, licenses, third-party notices | the same, plus this guide and the release notes |
| Needs Node.js to run | no | no |

## Verifying what you installed

```bash
sha256sum node_modules/@nextrs/cli/native/nextrs
node -p "require('@nextrs/cli/BUILD-INFO.json').binary_sha256"
node -p "require('@nextrs/cli/package.json').nextrs"
```

**The two checksums must be equal.** They must also equal `binary_sha256`
in the GitHub release manifest of the same version. The `nextrs` block of
`package.json` records:

- the binary commit and the release commit;
- the archive checksum;
- the minimum glibc;
- the compiler.

**Integrity at install.** npm and pnpm record each package's `sha512`
integrity in the lockfile. A tarball that changed afterwards fails
`npm ci` with `EINTEGRITY`, and fails pnpm with
`ERR_PNPM_TARBALL_INTEGRITY`.

## Next steps

- **Run it in production, or in Docker:** [deployment](deployment.md)
  covers the process model (start the binary, not `npx`, so that SIGTERM
  reaches it), the tested Docker image, probes and shutdown.
- **An install or startup error:** [troubleshooting](troubleshooting.md)
  lists every installer and launcher message with its cause and fix.
- **Build NextRS from source:** see
  [development](contributing/development.md#build-from-source).
