# Roadmap

Where NextRS is going, by capability. These are directions, not
commitments: there are no dates, and priorities follow what the comparison
suites against `next start` and the measurements show. Full Next.js
compatibility is the aim, not a promise.

## Today

NextRS serves official `next build` output of Next.js 16.4.x on Linux
x86_64. Static files, prerendered pages, routing rules and image
optimization are served from Rust; dynamic rendering, Route Handlers,
Server Actions, ISR, Cache Components and `proxy.ts` run Next.js's own
compiled handlers in a supervised pool of embedded V8 isolates. Most of
this is **experimental**: it passes the comparison suites on the test
applications, with the gaps the [compatibility matrix](compatibility.md)
lists. Nothing has run in production.

## Directions

| Theme | Direction |
|---|---|
| **Developer experience** | `nextrs doctor` (from 0.1.0-rc.3) will keep growing. **Planned:** `nextrs dev`, a development workflow built around the official Next.js tooling; `nextrs preview`, to run and check a production build locally; clearer CLI errors, simpler configuration, more examples. |
| **Next.js compatibility** | Broader App Router and Pages Router coverage; more Node.js APIs and third-party packages, including database drivers; authentication and database integrations; the features refused today (WebSockets through external rewrites); new Next.js versions as they ship. The edge runtime was investigated for 0.1.0-rc.4 (Next.js 16.4.6 deprecates it in favour of `proxy.ts` and the Node.js runtime): its support is deferred and not scheduled, and edge routes and middleware stay refused with a diagnostic. |
| **Performance and efficiency** | Throughput, latency, CPU and memory under load; isolate scheduling and multi-core use; startup time; static and image serving; allocation and memory retention, including bounding concurrent compression-cache fills. Measured against `next start` on published workloads, only once correctness is established. |
| **Resource control** | Validating the opt-in resource controls (memory admission, external-memory and native buffer budgets, file-backed prerender storage) on dedicated Linux hardware in constrained containers, before any of them becomes a default or part of a profile. |
| **Reliability and security** | Per-request execution limits (today a runaway request terminates its whole isolate); predictable resource bounds; cache correctness; request isolation; graceful shutdown and recovery; network and dependency security; observability. |
| **Caching at scale** | A cache and regeneration coordination shared between processes or machines; an ISR fast path that avoids JavaScript on cache hits; the build-time fetch cache. |
| **Images** | AVIF and HEIF sources, faster AVIF output, PNG output closer to `sharp`'s size without visible loss. |
| **Testing and certification** | More and larger real-world applications, regression testing against `next start`, browser end-to-end runs, load, soak and fault-injection tests, cloud deployment validation, performance regression tracking. |
| **Deployment and platforms** | Docker and deployment recipes, CI/CD integration, cloud platform guides, broader Linux coverage, and other operating systems and architectures where feasible. |

## Influencing it

The most useful input is an application that does not work: open an
[issue](https://github.com/nextrs-sh/nextrs/issues) with the output of
`nextrs inspect` (and `nextrs doctor --json` from 0.1.0-rc.3). See
[CONTRIBUTING.md](../CONTRIBUTING.md).
