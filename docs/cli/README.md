# Command-line interface

The `nextrs` binary has three commands. `nextrs <command> --help` is the
authoritative reference for the binary you are running.

| Command | What it does |
|---|---|
| `nextrs inspect <app>` | Reads a `next build` output (`<app>` or its `.next` directory) and reports what it contains and how NextRS would serve each route, including anything it cannot serve. `--json` prints the full inspection; `--ignore-adapter-output` reads the internal manifests even when Deployment Adapter output is present. |
| `nextrs start <app>` | Serves the build. Prerendered output and static files are served from Rust; dynamic routes need `--js-runtime embedded-v8`, or they answer `501`. Binds to `127.0.0.1:3000` by default (`--host`, `--port`). Every option is in the [configuration reference](../configuration.md). |
| `nextrs doctor [<app>]` | **From 0.1.0-rc.3** (not in rc.1 or rc.2). Checks, without running anything, whether a project and its build suit NextRS: environment, installed Next.js, Node.js API use in the server code, and the runtime options you plan to pass. Exit `0`: no confirmed blockers (not a guarantee of compatibility); `1`: blockers (with `--strict`, warnings too); `2`: invalid arguments, or the check could not run. See [doctor](doctor.md). |

**Global option:** `--log-format text|json` sets the log line format on
stderr (`NEXTRS_LOG_FORMAT` sets the default). Levels and targets come from
`RUST_LOG` (default `nextrs=info`).

**Through npm:** with `@nextrs/cli` installed as a development dependency,
run `npx nextrs …` or `pnpm exec nextrs …` during development. In
production, start `node_modules/.bin/nextrs` directly so that signals reach
the server ([deployment](../deployment.md#running-in-production)).
