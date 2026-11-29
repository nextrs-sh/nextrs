# Performance

Measurements of NextRS against the official Next.js server (`next start`),
with their conditions, their limitations and the raw data behind every
figure. How the benchmarks work and how to reproduce them:
[benchmarks](../benchmarks/README.md).

> [!NOTE]
> Compression. After `0.1.0-rc.1`, NextRS gzips responses as `next start`
> does. Every result on this page was measured with requests that do not
> accept compression (the load generator sends no `Accept-Encoding`, the
> Node.js drivers send `identity`), so both servers sent the same
> uncompressed bytes and the results are unaffected. When comparing with
> clients that accept gzip (browsers, k6, most HTTP libraries), both
> servers compress and spend CPU on it; to compare without it, build with
> `compress: false` in `next.config`, which turns it off for both.

> [!IMPORTANT]
> Results are specific to the tested workloads, hardware, and runtime
> configurations. They are not guarantees of production performance.

- [A real application: static assets and RSC payloads (2026-11-26)](#a-real-application-static-assets-and-rsc-payloads-2026-11-26)
- [README chart (NextRS f5c480d, 2026-11-18)](#readme-chart-nextrs-f5c480d-2026-11-18)
- [Image capacity (2026-11-19)](#image-capacity-2026-11-19)
- [Full matrix (2026-11-16)](#full-matrix-2026-11-16)
  - [Environment](#environment)
  - [Method](#method)
  - [Results](#results)
  - [Where NextRS is not ahead](#where-nextrs-is-not-ahead)
  - [Reproducing](#reproducing)
- [Resource efficiency](#resource-efficiency)
- [Historical results (2026-11-03)](#historical-results-2026-11-03)

## A real application: static assets and RSC payloads (2026-11-26)

A local reproduction of a first cloud comparison of the unmodified
[Velasia Airways](https://github.com/nextrs-sh/velasia-airways) storefront,
in which NextRS 0.1.0-rc.2 was faster than `next start` on static assets
and about 1 ms slower on RSC payloads. Both servers served the same build,
with 2 CPUs and 1 GiB each, NextRS with one isolate. The investigation
found the cause of the RSC gap (the cache handler decoded the whole stored
entry, 305–489 KiB, on every request; `next start` reuses a decoded
object) and changed only that.

| Metric | `next start` (Node.js 24.18.0) | NextRS before (`80f6d80`) | NextRS after (`91a7729`) |
|---|---:|---:|---:|
| Static throughput, closed loop, 16 connections | 391 req/s | 4,156 req/s | 4,252 req/s |
| RSC throughput, closed loop, 8 connections | 301 req/s | 244 req/s | 548 req/s |
| RSC p95 at 50 req/s | 47.7 ms | 29.4 ms | 16.0 ms |
| CPU per request, static | 4.57 ms | 0.447 ms | 0.438 ms |
| CPU per request, RSC | 5.02 ms | 6.01 ms | 2.98 ms |
| Idle memory (process RSS) | 102 MiB | 68.0 MiB | 68.3 MiB |
| Peak memory (process RSS) | 230 MiB | 302 MiB | 230 MiB |
| Memory after 60 s recovery | 230 MiB | 134 MiB | 130 MiB |

Medians of 3 rounds (`gated-20261126`). **Limitations:** one shared host
(Intel Core i5-8259U, Docker Desktop), with runs taken only while
contention was low; not a cloud result. Static p95 varied between 3.5 and
38.8 ms across rounds on both NextRS builds and is not reported as a
difference. Gzip encoding is about half of NextRS's CPU per RSC response,
as it is for `next start`. Four isolates on 2 CPUs were slower than one,
and each isolate added 150–175 MiB of peak memory under RSC load: size
isolates to at most the CPUs, and measure.

Raw data: [`benchmarks/results/series1/`](../benchmarks/results/series1/).
Drivers: [`benchmarks/series1/`](../benchmarks/series1/README.md).

## README chart (NextRS f5c480d, 2026-11-18)

The README chart comes from the final run of 2026-11-18: dynamic
App Router SSR (`/books/[id]`), `next start` against NextRS at 1 and 4
isolates, Next.js 16.4.6, Node.js 24.18.0. The environment and method are
those of the [full matrix](#full-matrix-2026-11-16) below: server
on CPUs 0–3 and load generator on CPUs 4–5 of one Intel Core i5-9400F,
3 interleaved rounds, medians reported.

| | `next start` | NextRS · 1 isolate | NextRS · 4 isolates |
|---|---:|---:|---:|
| Throughput, closed loop, 32 connections | 611 req/s | 736 req/s | 1,898 req/s |
| p95, open loop at 305 req/s | 6.26 ms | 3.30 ms | |
| Anonymous memory after load | 376 MiB | 141 MiB | |
| CPU per request | 1.92 ms | 1.75 ms | |

The chart's headline figures compare NextRS with one isolate (one
JavaScript thread, as `next start` has) against `next start`. Each is
computed from the medians in `summary.json`
(`workloads[0].configs.<config>.<mode>.<field>`) and rounded to a whole
percent:

| Headline | Field | Computation | Exact |
|---|---|---|---|
| +20% throughput | `closed.rps` | 735.88 / 611.12 − 1 | +20.4 % |
| 47% lower p95 latency | `open.p95_ms` | 1 − 3.297 / 6.263 | 47.4 % |
| 63% less anonymous memory | `closed.anon_end_mib` | 1 − 140.7 / 375.6 | 62.5 % |
| 9% less CPU per request | `closed.cpu_ms_per_req` | 1 − 1.7458 / 1.9224 | 9.2 % |
| 3.11× throughput at 4 isolates | `closed.rps` | 1,898.45 / 611.12 | 3.107× |

The ratios equal the `ratios` entries of the same file, whose 95 %
bootstrap intervals all exclude 1. The four-isolate figure is not an
equal-worker comparison: the four isolates are extra parallel JavaScript
within the same four server CPUs, against one `next start` process. They
use more memory than one isolate (509 MiB of anonymous memory after load).

**Provenance.** The measured binary is identified by its SHA-256,
`3597a25176abfe8a6d0bc11ba30084919ec451ab000000ef4f17b176f70d897c`
(`environment.json`, `nextrs_binary_sha256`). The run's records give it
as built at `f5c480d`, whose runtime code is that of `1b25c3c`; the
workspace version at that commit was 0.0.0. `environment.json` also records
`nextrs_dirty: true`: tracked files had uncommitted changes when the run
started, and which ones is not recorded, so the commit alone does not
identify the measured bytes. It is a pre-release build, not the
v0.1.0-rc.1 release-candidate binary, and its results do not transfer to
that binary without a new measurement.

Raw data: [`benchmarks/results/phase3c/final-bench-f5c480d/readme/`](../benchmarks/results/phase3c/final-bench-f5c480d/readme/).
The same run also re-measured ten of the matrix workloads against the
`6c1101d` and `952935b` builds: [`fixtures/`](../benchmarks/results/phase3c/final-bench-f5c480d/fixtures/)
(`compare-*.md`).

The chart has four SVGs: [desktop](../.github/assets/nextrs-benchmarks.svg)
and [narrow screens](../.github/assets/nextrs-benchmarks-mobile.svg), each
with a dark variant. Their figures, labels and layout come from the run,
through the generator:

```sh
node benchmarks/phase3a/chart.mjs benchmarks/results/phase3c/final-bench-f5c480d/readme \
  --workload app/ssr --configs next-start,nextrs-i1,nextrs-i4
node --test benchmarks/phase3a/chart.test.mjs
```

`chart.mjs` reads every figure, the date, versions, hardware and the
connection count from the result directory, and computes the percentages;
the test checks the calculations, the labels and the SVG markup.

> [!NOTE]
> **Colours edited by hand.** The 2026-11-28 rebrand restyled the
> committed SVGs in cobalt blue and added the dark variants by hand;
> `chart.mjs` still draws its one earlier palette (dark, orange). With
> colours set aside,
> the generated desktop and narrow-screen charts are identical to the
> committed ones. The test's check that the committed files are exactly
> the generator's output fails until the generator draws the new palette;
> CI does not run this test.

## Image capacity (2026-11-19)

In the full matrix, `next start` transforms more images per second than
NextRS with its defaults (`image/image-transform`: 85 against 56). A later
run measured how that depends on NextRS's number of image
workers (`--image-concurrency`), on the same four server CPUs, closed loop,
32 connections, medians of 3 interleaved rounds:

| Server | Image workers | Images/s | CPU per image |
|---|---|---:|---:|
| NextRS | 2 (the default: half the CPUs) | 56 | 36.3 ms |
| NextRS | 4 | **108** | 36.6 ms |
| `next start` (`sharp`) | | 81–84 (median 83.5) | 46.3 ms |

NextRS's workers transform images with about 20 % less CPU each than
`sharp`; at the default two workers it completes fewer per second. More
workers leave less CPU for rendering on a server that does both.

An earlier comparison of 2, 3 and 6 workers had reported no scaling. Its
harness dropped `--args` values that begin with `--`, so every
configuration ran the default; the bug is fixed in `run.mjs`.

Binary: SHA-256 `621da204…e34bfc`, an earlier v0.1.0-rc.1 build that was
later withdrawn (it read Deno's JavaScript from the build machine's Cargo
registry at isolate start; see `release/WITHDRAWN.txt`). The fix changed
only how the JavaScript runtime loads that code, not the image code, but
these figures are not a measurement of the current release-candidate
binary. Medians are computed from `rows.jsonl` (`rps`, `cpu_ms_per_req`).
Raw data: [`benchmarks/results/phase3d/image-capacity/`](../benchmarks/results/phase3d/image-capacity/).

## Full matrix (2026-11-16)

All 24 workloads, measured on 2026-11-16 at `6c1101d` (Next.js
16.4.3). The earlier README charts came from this run. It is a separate
dataset from the README chart: the 24 workloads were not re-run on
`f5c480d` (the 2026-11-18 run re-measured ten of them, see above). Next.js
16.4.3 is the version measured then, not a recommended deployment version:
`next build` now refuses it because of security advisories
([compatibility](compatibility.md#tested-versions-and-fixtures)).

Raw data: [`benchmarks/results/phase3a/matrix-final-6c1101d/`](../benchmarks/results/phase3a/matrix-final-6c1101d/)
(`rows.jsonl` holds one row per cell, with every round;
`environment.json` records the conditions; `summary.md` and the
`compare-*.md` files hold the tables with bootstrap intervals).

### Environment

| | |
|---|---|
| Date | 2026-11-16 |
| NextRS | `6c1101d` (release profile, default allocator) |
| Next.js | 16.4.3, the same `.next` build served by both servers |
| Node.js | 24.18.0 (for `next start`) |
| CPU | Intel Core i5-9400F, 6 cores, `performance` governor, turbo on |
| Memory | 16 GiB, no cgroup limit |
| Kernel | Linux 7.3 |
| Placement | server on CPUs 0–3, load generator on CPUs 4–5, one host |
| Load generator | `benchmarks/loadgen` (Rust, HTTP/1.1 keep-alive); checks every response body |

### Method

- **Configurations.**
  - `next start`.
  - NextRS with 1, 2 and 4 V8 isolates.
  - NextRS at `964995c`, an earlier build, with 1 isolate, as the
    baseline.

  Isolates are parallelism within the same 4 CPUs. NextRS with 1 isolate
  runs JavaScript on one thread, as `next start` does.
- **Runs.**
  - 3 rounds per workload.
  - Configurations run interleaved, in a shuffled order each round.
  - Each run uses a new server process.
  - Medians are reported. Differences count only when the 95 % bootstrap
    interval of the ratio excludes 1.
- **Closed loop:** 32 connections, 5 s warm-up, 10 s measured. Used for
  throughput, CPU per request and memory.
- **Open loop:** a fixed arrival rate, the same for every configuration,
  equal to half of the slowest configuration's closed-loop throughput.
  Latency is coordinated-omission-aware. Used for p95 latency.
- **Correctness checks.** Each response is checked against an expected
  body. A run with any failed check, or failed oracle preflight, is
  invalid. All 720 cells of this run were valid.
- **Load-limited cells (⚑).** On the three cheapest workloads the load
  generator saturates before NextRS, so those figures are lower bounds.
- **CPU** is process-tree user plus system time, divided by the number of
  requests.
- **Anonymous RSS** is the process tree's anonymous memory after load. It
  excludes file-backed pages of the binary and of `node_modules`.

### Results

Medians of 3 rounds. ⚑: load generator limited, so req/s is a lower bound.

| Workload | `next start` req/s | NextRS 1 isolate req/s | NextRS 4 isolates req/s | CPU ms/req `next start` → NextRS 1 | open-loop p95 ms `next start` → NextRS 1 | anon RSS MiB `next start` → NextRS 1 |
|---|---:|---:|---:|---|---|---|
| app/static-file | 9,831 | 68,368 | 68,014 | 0.127 → 0.053 | 0.41 → 0.22 | 268 → 25 |
| app/prerendered | 3,117 | 121,896 ⚑ | 122,034 ⚑ | 0.335 → 0.022 | 0.64 → 0.30 | 294 → 23 |
| app/ssr | 654 | 781 | 2,074 | 1.800 → 1.642 | 5.25 → 2.89 | 348 → 156 |
| app/ssr-identity | 705 | 886 | 2,256 | 1.650 → 1.473 | 4.37 → 2.88 | 359 → 146 |
| app/rsc | 1,022 | 1,485 | 4,434 | 1.098 → 0.830 | 1.52 → 1.35 | 400 → 146 |
| app/streaming | 499 | 481 | 503 | 1.953 → 1.954 | 64.35 → 64.42 | 416 → 140 |
| app/action | 1,260 | 2,587 | 4,756 | 0.949 → 0.634 | 4.72 → 1.39 | 426 → 145 |
| app/action-multipart | 1,387 | 2,585 | 6,009 | 0.809 → 0.564 | 1.27 → 1.06 | 430 → 147 |
| app/isr-hit | 2,753 | 4,841 | 10,916 | 0.379 → 0.293 | 0.68 → 0.79 | 432 → 140 |
| app/isr-regenerating | 2,999 | 5,782 | 12,631 | 0.350 → 0.253 | 0.64 → 0.73 | 432 → 144 |
| cache-components/use-cache-hit | 477 | 614 | 1,396 | 2.516 → 2.150 | 6.62 → 6.81 | 369 → 165 |
| proxy/proxy-matched-ssr | 509 | 666 | 1,476 | 2.327 → 2.028 | 3.56 → 3.37 | 373 → 153 |
| proxy/proxy-matched-static | 1,485 | 6,244 | 11,482 | 0.739 → 0.312 | 1.14 → 0.73 | 413 → 141 |
| proxy/proxy-unmatched | 2,789 | 124,465 ⚑ | 121,663 ⚑ | 0.354 → 0.028 | 0.67 → 0.32 | 415 → 49 |
| auth/jwt-valid | 456 | 598 | 1,428 | 2.707 → 2.239 | 4.10 → 3.25 | 581 → 155 |
| auth/jwt-rejected | 3,383 | 7,532 | 15,579 | 0.315 → 0.249 | 0.61 → 0.56 | 922 → 147 |
| pages/pages-ssr | 1,484 | 1,722 | 3,645 | 0.780 → 0.820 | 3.12 → 5.11 | 292 → 120 |
| pages/pages-ssr-proxied | 947 | 1,261 | 2,900 | 1.192 → 1.152 | 1.55 → 1.91 | 333 → 138 |
| pages/pages-api-get | 4,012 | 8,056 | 17,011 | 0.267 → 0.187 | 0.57 → 0.54 | 356 → 126 |
| pages/pages-api-post | 1,870 | 3,909 | 7,354 | 0.606 → 0.411 | 0.95 → 0.90 | 356 → 132 |
| pages/pages-data | 1,629 | 2,823 | 6,418 | 0.675 → 0.544 | 1.01 → 1.01 | 357 → 135 |
| image/image-hit | 7,700 | 76,303 ⚑ | 94,202 ⚑ | 0.141 → 0.036 | 2.15 → 0.19 | 273 → 21 |
| image/image-transform | 85 | 56 | 57 | 45.523 → 36.370 | 50.53 → 36.58 | 396 → 33 |
| mixed/mixed | 1,200 | 2,093 | 2,259 | 0.997 → 1.257 | 6.00 → 7.48 | 397 → 156 |

Against the `964995c` baseline, with 1 isolate:
- Pages SSR throughput: +21.5 %.
- App SSR throughput: +11.9 %.
- ISR throughput: +54–65 %.
- Instructions per request on JavaScript workloads: 10–53 % lower.

Significant regressions against the baseline (95 % interval excludes no
change):
- **Pages SSR p99, open loop.**
  - Behind the proxy: 4.9 → 6.5 ms (+34 %), in all three rounds. The p95
    did not get worse (2.04 → 1.91 ms). A later investigation attributed
    it to longer young-generation scavenges: the build makes less
    garbage, so V8 scavenges less often but for longer (mean 2.2 → 3.2
    ms), with total GC time unchanged. In a five-round reproduction (p99
    7.36 ms), `--max-semi-space-size=8` brought the open-loop p99 to
    5.4–5.7 ms and anonymous memory down about 35 %, for 4–10 % of peak
    throughput on render-heavy routes; it is not the default. Raw
    data: [`pages-p99*`](../benchmarks/results/phase3c/pages-p99/),
    [`semi-closed`](../benchmarks/results/phase3c/semi-closed/).
  - Without the proxy: +7.9 %.
- **Small throughput regressions, closed loop.**
  - Streaming: −1.3 %.
  - Image transformation: −2.4 %, with unchanged instructions per request.
    At an equal offered rate both are unchanged.
- **Memory.**
  - Peak RSS is 2–10 % higher on several workloads. End-of-run anonymous
    memory is within noise on most, and +1.5–3.4 % on Pages data and API
    POST.
  - The open-loop peak on proxy-unmatched is about 70 MiB higher, during
    the run only. End-of-run anonymous memory is unchanged (66–81 vs
    64–73 MiB).
- **Mixed closed-loop p99.** It doubles. See
  [the mixed workload](#where-nextrs-is-not-ahead) below.

All comparisons are in
[`compare-base-vs-current-i1-closed.md`](../benchmarks/results/phase3a/matrix-final-6c1101d/compare-base-vs-current-i1-closed.md)
and the `-open` variant.

### Where NextRS is not ahead

- **Image transformation (`image-transform`).** `next start` completes more
  transforms per second (85 vs 56). NextRS limits concurrent
  transformations to bound memory: anonymous RSS is 33 MiB against
  396 MiB. At an equal offered rate, NextRS has the lower p95 (36.6 vs
  50.5 ms).

  **The gap is the default worker count, not the transform:** with four
  workers NextRS transformed 108 images/s against `next start`'s 81–84.
  See [Image capacity](#image-capacity-2026-11-19).
- **Pages SSR latency at low load.** `/ssr/whoami` awaits
  `setTimeout(resolve, 0)` in `getServerSideProps`. At 708 req/s, NextRS's
  p50 is about 1 ms higher (3.5 vs 2.5 ms), and its p95 is 5.1 vs 3.1 ms,
  with equal CPU per request. The extra time comes before the first byte.
  A later measurement found the cause: every NextRS timer fires about
  1.0 ms later than Node's (`setTimeout(1)` at 2.11 ms against 1.10 ms),
  from Tokio's 1 ms timer granularity
  ([`benchmarks/results/phase3c/timers/`](../benchmarks/results/phase3c/timers/),
  `benchmarks/phase3c/timers.sh`). The Pages SSR page behind the proxy
  does not wait on a timer and is within 0.1 ms of `next start` at p50.
  Its p95 is higher (1.91 vs 1.55 ms).
- **Small p95 differences.** ISR hits, `use cache` hits and Pages SSR
  behind the proxy have a p95 0.1–0.4 ms higher than `next start` at equal
  load.
- **Mixed workload.**
  - CPU per request in the closed loop is higher: 1.26 vs 1.00 ms.
  - NextRS completes more of everything, including image work that
    `next start` serves more slowly.
  - Closed-loop p99 is dominated by image transforms waiting for the two
    transformation slots.
  - At an equal offered rate, image-miss p99 is unchanged from the
    baseline: 14.2 ms on `964995c`, 14.4–15.0 ms on `6c1101d`.
- **Streaming.** The page waits on timers for about 64 ms, so throughput is
  equal across servers.
- **Isolate scaling.**
  - 4 isolates reach 2.1–3.6× the 1-isolate throughput on rendering
    workloads, not 4×.
  - The isolates share 4 CPUs with the HTTP server threads and with V8's
    GC helpers.
  - Scavenge pauses roughly double at 4 isolates.

### Reproducing

The commands that reproduce this matrix, and the chart, are in
[benchmarks/methodology.md](../benchmarks/methodology.md#reproducing-the-full-matrix).

## Resource efficiency

NextRS has opt-in controls for small containers: a container-aware V8
heap budget (`--js-heap-limit auto`), idle and pressure-driven memory
reclamation, the `balanced` and `low-memory` profiles, memory admission,
an ArrayBuffer budget, a native buffer budget and file-backed prerender
storage ([configuration](configuration.md#memory)). Their effects so far
have been measured only locally, at the process level or in Docker
Desktop's VM, on one shared host. Those are working measurements, not
published results, and none of these controls is a default.

The validation that would support a published claim, constrained
containers (128 MiB to 1 GiB) with soaks on dedicated Linux hardware, has
not run yet. Its harness, workloads and preflight checks are public:
[`benchmarks/resource/`](../benchmarks/resource/README.md). Results will be
published here, with their raw data, when it has.

## Historical results (2026-11-03)

> [!NOTE]
> Kept for the record. These figures were measured at an early stage of
> the project (commits `b43a255` and `2aa011e`) and are superseded by the results above. Do
> not compare them with the current numbers: the load generator and the
> method differ.

### Summary

The README chart of that time showed one workload: dynamic server-side
rendering of `/books/42` (an App Router page with a route parameter) at 32 concurrent
keep-alive requests, median of 3 runs.

| Metric | `next start` | NextRS | Source field |
|---|---:|---:|---|
| Throughput | 453.4 req/s | 647.9 req/s | `median.requests_per_second` |
| p95 latency | 79.89 ms | 58.49 ms | `median.p95_ms` |
| Process-tree RSS after load | 268.8 MiB | 222.8 MiB | `median.rss_mib_after` |
| Server CPU per request | 2.38 ms | 1.88 ms | `median.server_cpu_ms_per_request` |

Source: [`benchmarks/results/dynamic-20261103T233743.json`](../benchmarks/results/dynamic-20261103T233743.json),
entries with `"path": "/books/42"` and `"concurrency": 32`. The charts drawn
from these values have since been replaced; the current README chart shows
the [2026-11-18 run](#readme-chart-nextrs-f5c480d-2026-11-18).

### Environment

| | |
|---|---|
| Date | 2026-11-03 |
| NextRS | commit `b43a255` (results committed with it); one V8 isolate (the isolate pool did not exist yet) |
| Next.js | 16.4.3, React 19.3.1 ([`fixtures/next-app`](../fixtures/next-app/)) |
| Node.js | v22.20.0 |
| Rust | rustc 1.98.0, release build |
| Load generator | ApacheBench 2.3 (`ab -k`), on the same host |
| CPU | Intel Core i5-9400F, 6 cores / 6 logical CPUs |
| Memory | 16 GB |
| OS | Fedora, Linux 7.2.14 |

Each result file records its own environment under `"environment"`.

### Method

Both servers serve **the same `.next` build** of `fixtures/next-app`, on the
same machine, one after another.

- **Equivalence gate:** before measuring, every path is fetched from every
  server. A path is measured only if each server answers `200` and the body
  is byte-identical to `next start`'s. `/dynamic` depends on timing even
  under `next start`, so it is checked for status and content markers
  instead. The script refuses to benchmark otherwise.
- **Requests:** `ab -k` with keep-alive, a fixed `Cookie` and a probe header,
  no compression. 4,000 requests per run (400 for `/dynamic` at concurrency
  1, which waits about 60 ms per request on timers).
- **Warmup:** one unmeasured `ab` run of 1/8 of the requests (at least 50)
  before each measurement.
- **Repetitions:** 3 measured runs per path, concurrency and server. Tables
  report the median, and the range of throughput across the runs.
- **Concurrency:** 1 and 32.
- **Latency:** percentiles from `ab -e`, which reports sub-millisecond
  values.
- **CPU per request:** `utime + stime` of the server's whole process tree
  (from `/proc/<pid>/stat`), sampled before and after the measured run,
  divided by the number of requests. The load generator's CPU is not
  included.
- **Memory:** resident set size of the server's whole process tree (from
  `/proc/<pid>/statm`, every descendant of the started process). Three
  points are reported:
  - **After first render (cold start):** a freshly started server, 1 second
    after its first dynamic response; median of 5 starts.
  - **Idle** (static benchmark only): a freshly started server, 1 second
    after it first answers `/`; median of 5 starts.
  - **After load:** after the last measured run of a path. Servers are not
    restarted between paths, so this includes everything allocated by
    earlier paths.

Reference hosts (a minimal Node.js host and the Deno CLI calling the same
compiled handlers) were measured in the same run and are in the JSON file.
They are omitted here because they are not deployable servers.

### Dynamic rendering results

NextRS with `--js-runtime embedded-v8` (one isolate), against `next start`.
Same build, same equivalence gate.

| Path | Conc. | Server | req/s (median) | req/s range | p50 ms | p95 ms | p99 ms | CPU ms/req | RSS after (MiB) |
|---|---:|---|---:|---:|---:|---:|---:|---:|---:|
| `/books/42` | 32 | `next start` | 453.4 | 435.7–459.2 | 69.74 | 79.89 | 88.27 | 2.38 | 268.8 |
| `/books/42` | 32 | NextRS | 647.9 | 569.6–656.5 | 48.26 | 58.49 | 69.20 | 1.88 | 222.8 |
| `/request-info` | 32 | `next start` | 458.3 | 448.0–459.1 | 68.40 | 79.08 | 90.92 | 2.34 | 269.1 |
| `/request-info` | 32 | NextRS | 681.2 | 635.1–710.9 | 45.92 | 52.77 | 64.42 | 1.76 | 214.6 |
| `/api/health` | 32 | `next start` | 1,497.2 | 1,383.5–1,531.2 | 21.37 | 22.45 | 24.66 | 0.70 | 312.1 |
| `/api/health` | 32 | NextRS | 3,705.9 | 2,885.1–3,933.8 | 8.29 | 13.22 | 14.98 | 0.42 | 205.8 |
| `/dynamic` | 32 | `next start` | 412.4 | 403.0–413.9 | 76.75 | 82.56 | 98.62 | 2.71 | 299.3 |
| `/dynamic` | 32 | NextRS | 466.5 | 465.2–467.8 | 66.60 | 77.89 | 96.28 | 2.45 | 208.7 |
| `/books/42` | 1 | `next start` | 418.8 | 365.4–440.4 | 2.24 | 3.52 | 4.03 | 2.56 | 267.4 |
| `/books/42` | 1 | NextRS | 438.9 | 437.7–453.2 | 2.09 | 3.02 | 3.98 | 2.43 | 172.7 |
| `/request-info` | 1 | `next start` | 426.3 | 392.2–441.7 | 2.13 | 3.44 | 5.31 | 2.67 | 198.2 |
| `/request-info` | 1 | NextRS | 395.5 | 391.1–429.8 | 2.35 | 3.22 | 4.96 | 2.66 | 181.8 |
| `/api/health` | 1 | `next start` | 1,320.2 | 1,126.6–1,377.0 | 0.68 | 0.91 | 1.78 | 0.77 | 305.1 |
| `/api/health` | 1 | NextRS | 1,876.0 | 1,752.2–1,961.1 | 0.48 | 0.61 | 0.77 | 0.54 | 184.8 |
| `/dynamic` | 1 | `next start` | 14.8 | 14.7–14.9 | 67.46 | 68.90 | 69.93 | 17.18 | 317.8 |
| `/dynamic` | 1 | NextRS | 14.6 | 14.6–14.7 | 68.32 | 69.64 | 70.29 | 12.92 | 177.0 |

`/books/42` and `/request-info` are server-rendered pages, `/api/health` is a
Route Handler, and `/dynamic` streams a Suspense boundary that resolves after
a timer (its throughput at concurrency 1 is bounded by that timer). At
concurrency 1, `/request-info` was slower under NextRS. All runs had 0
failed requests.

**Cold start** (median of 5 starts):

| Server | Ready (ms) | First `/books/42` response (ms) | RSS after first render (MiB) |
|---|---:|---:|---:|
| `next start` | 381 | 442 | 122.9 |
| NextRS | 113 | 219 | 61.7 |

### Static serving results

A separate workload: prerendered and hashed static responses, which NextRS
answers from Rust without JavaScript. Measured on 2026-11-03 at commit
`2aa011e`, when NextRS had no JavaScript runtime. 20,000 requests
per run at concurrency 32, 2,000 warmup requests, 3 runs, median. In this
benchmark `ab` reported whole-millisecond percentiles.

| Path | Server | req/s (median) | req/s range | p50 ms | p99 ms | CPU s per 1k req | RSS after (MiB) |
|---|---|---:|---:|---:|---:|---:|---:|
| `/` (prerendered HTML) | `next start` | 2,448 | 2,213–2,462 | 13 | 25 | 0.42 | 256.4 |
| `/` (prerendered HTML) | NextRS | 139,438 | 129,874–140,810 | 0 | 1 | 0.01 | 9.3 |
| `/_next/static/…js` | `next start` | 7,211 | 6,948–7,212 | 4 | 7 | 0.17 | 257.7 |
| `/_next/static/…js` | NextRS | 42,380 | 37,654–43,869 | 1 | 2 | 0.09 | 12.2 |

| Server | Startup to first 200 (ms) | Idle RSS (MiB) |
|---|---:|---:|
| `next start` | 383 | 120.8 |
| NextRS (no JavaScript runtime) | 6 | 7.2 |

Source: [`benchmarks/results/baseline-20261103T222608.json`](../benchmarks/results/baseline-20261103T222608.json).
At these rates the single-host load generator is a large share of the
measurement; treat the static figures as an upper bound on serving overhead,
not as a comparable throughput number. That binary did not include
V8 at all; a current NextRS with `--js-runtime embedded-v8` uses more memory.

### Limitations

- **Historical:** NextRS has gained an isolate pool, a shared cache, ISR,
  Server Actions, `proxy.ts` and image optimization since these runs. Their
  effect on these numbers has not been measured against `next start` with
  this benchmark.
- **One machine, one small fixture:** a developer desktop, and pages far
  simpler than a real application. Results do not transfer
  to other hardware, applications or traffic patterns.
- **Shared host:** `ab` and the server run on the same 6 CPUs, so the load
  generator competes with the server.
- **Single process each:** one `next start` process and one NextRS process
  with one isolate. Neither was tuned, and neither ran behind a reverse proxy
  or with compression.
- **Few repetitions:** 3 runs per point. The throughput ranges above show the
  spread; NextRS's `/books/42` runs varied by about 13%.
- **Not production performance:** no TLS, no real network, no database or
  upstream services, no long-running traffic.

### Other benchmark data

Raw results in [`benchmarks/results`](../benchmarks/results/), all from the
same machine:

| File | Date | Contents |
|---|---|---|
| [`baseline-20261103T222608.json`](../benchmarks/results/baseline-20261103T222608.json) | 2026-11-03 | Static serving, commit `2aa011e` (above) |
| [`dynamic-20261103T233743.json`](../benchmarks/results/dynamic-20261103T233743.json) | 2026-11-03 | Dynamic rendering, commit `b43a255` (above) |
| [`pool-20261104T094436.json`](../benchmarks/results/pool-20261104T094436.json), [`pool-20261104T095506.json`](../benchmarks/results/pool-20261104T095506.json) | 2026-11-04 | Isolate pool sizes (1–6 isolates) at concurrency 1–128 |
| [`actions-20261105T143955.json`](../benchmarks/results/actions-20261105T143955.json) | 2026-11-05 | Server Actions: small and multipart calls, uploads, no-JavaScript forms |
| [`phase2b-20261107T135425.json`](../benchmarks/results/phase2b-20261107T135425.json) | 2026-11-07 | Real-world proxies (`jose`, `next-intl`, external rewrites) |

Each file contains its configuration and every individual run.

The commands that reproduce these figures are in
[benchmarks/methodology.md](../benchmarks/methodology.md#reproducing-the-historical-results);
the drivers are listed in [benchmarks/README.md](../benchmarks/README.md#drivers).
