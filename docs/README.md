# NextRS documentation

NextRS serves the output of an official `next build` from a Rust HTTP
server and runs Next.js's compiled server code in embedded V8. It is
experimental: start with the [project README](../README.md) for what it is
and what it is not.

## Using NextRS

| Page | Contents |
|---|---|
| [Getting started](getting-started.md) | Install, build, inspect and serve an application in four steps |
| [Installation](installation.md) | npm, pnpm and the standalone binary; requirements, supported platforms, verifying what you installed |
| [Compatibility](compatibility.md) | Tested Next.js versions and fixtures, the capability matrix, known gaps, unsupported features |
| [Configuration](configuration.md) | Every `nextrs start` option: runtime limits, memory and resource profiles, network policy, cache, images, reverse proxies, metrics |
| [Deployment](deployment.md) | Before deploying, the production process model, reverse proxies, Docker, probes, shutdown, metrics to watch |
| [Security](security.md) | Threat model, deployment hardening, isolation limits, network policy, Server Actions, trusted proxies, metrics and logs, the unsupported-feature bypass |
| [Upgrading](upgrading.md) | What changes between releases and what to do, from 0.1.0-rc.5 on |
| [Troubleshooting](troubleshooting.md) | Diagnostics, installer and launcher errors, runtime problems, reporting a problem |
| [Command-line interface](cli/README.md) | `inspect`, `start` and `doctor`; the [doctor reference](cli/doctor.md) |

## Understanding NextRS

| Page | Contents |
|---|---|
| [Architecture](architecture.md) | How a request is served: the request lifecycle, the V8 isolate pool, the cache, networking, image optimization |
| [Performance](performance.md) | Published results against `next start`, with their environment, limitations and raw data, including where NextRS is slower |
| [Distribution](distribution.md) | How one release binary reaches GitHub Releases and npm unchanged; the npm package layout and launcher |
| [Roadmap](roadmap.md) | Directions by capability |

## Contributing

| Page | Contents |
|---|---|
| [Contributing guide](../CONTRIBUTING.md) | How to propose a change, and what every change must pass |
| [Development](contributing/development.md) | Requirements, workspace layout, building from source, the JavaScript workspaces |
| [Architecture for contributors](contributing/architecture.md) | Repository structure, the engine experiments behind the choice of V8 |
| [Testing](contributing/testing.md) | Rust checks, comparison suites against `next start`, negative controls, CI |
| [Benchmarks](../benchmarks/README.md) | The benchmark drivers, their [methodology](../benchmarks/methodology.md) and how to reproduce published results |
| [Repository policy](contributing/repository-policy.md) | What belongs in this repository and what does not, and the check that enforces it |

The command-line help (`nextrs --help`, `nextrs start --help`) is the
authoritative list of options for the binary you are running. Release
guides, and the notes of rc.2 and later, are in [`release/`](../release/README.md); every
release's notes are on [GitHub Releases](https://github.com/nextrs-sh/nextrs/releases).
