# Benchmarks

Drivers, harnesses and published evidence for measuring NextRS against
`next start`. The published results, with their conditions and
limitations, are in [docs/performance.md](../docs/performance.md); how the
measurements are made, and how to reproduce them, is in
[methodology.md](methodology.md).

Everything here runs without access to anything private: the drivers, the
fixtures they build (`fixtures/`), the load generator and the published raw
data are all in this repository.

- [Layout](#layout)
- [Published results](#published-results)
- [Supported harnesses](#supported-harnesses)
- [Drivers](#drivers)
- [Adding a result](#adding-a-result)

## Layout

| Path | Contents |
|---|---|
| [`loadgen/`](loadgen/) | `nextrs-loadgen`: Rust, HTTP/1.1 keep-alive, closed and open loop (coordinated-omission-aware), checks every response body. Built on its own: `cargo build --release --manifest-path benchmarks/loadgen/Cargo.toml` |
| [`phase3a/`](phase3a/) | The workload matrix harness: 24 workloads, `next start` against NextRS builds, interleaved rounds, summaries with bootstrap intervals, the README chart generator, and profiling helpers (allocation counting, GC traces, CPU profiles). The directory name is kept for the provenance of the results it produced. |
| [`resource/`](resource/README.md) | Container-limit measurements of one real application (memory, CPU, faults, soaks) under Docker with cgroup v2 |
| [`series1/`](series1/README.md) | Static-asset and RSC workloads of a real application, `next start` against NextRS, in Docker |
| [`certification/`](certification/) | Real applications compared with `next start` (HTTP and browser), and their results |
| `*.py`, `*.mjs`, `*.sh` (top level) | Earlier single-purpose drivers: image, soak, recovery, pool and cache measurements ([drivers](#drivers)) |
| [`micro-compare.sh`](micro-compare.sh) | Criterion microbenchmarks on a pull request's base and head (CI, report only) |
| `results/` | Published raw results only ([below](#published-results)); new local output there is ignored by git |

## Published results

Every directory here backs a public statement. Nothing in it is removed
while the statement stands, and unfavourable results are published with
the favourable ones.

| Results | Backs |
|---|---|
| [`results/phase3c/final-bench-f5c480d/`](results/phase3c/final-bench-f5c480d/) | The README chart (dynamic App Router SSR, 2026-11-18) and its provenance |
| [`results/phase3a/matrix-final-6c1101d/`](results/phase3a/matrix-final-6c1101d/) | The 24-workload matrix (2026-11-16), including where NextRS is not ahead |
| [`results/phase3d/image-capacity/`](results/phase3d/image-capacity/) | Image throughput against the number of image workers |
| [`results/phase3c/pages-p99*`](results/phase3c/pages-p99/), [`results/phase3c/semi-closed/`](results/phase3c/semi-closed/) | The Pages SSR p99 cause and the `--max-semi-space-size=8` trade-off |
| [`results/phase3c/timers/`](results/phase3c/timers/) | Timer latency against Node's |
| [`results/phase3c/soak-i1/`](results/phase3c/soak-i1/), [`results/phase3c/soak-i4/`](results/phase3c/soak-i4/) | Steady memory in six-hour mixed soaks at 1 and 4 isolates (the release guide's sizing table) |
| [`results/phase3c/security/`](results/phase3c/security/) | The forwarded-host Server Action check in five configurations ([security](../docs/security.md)) |
| [`results/phase3a/ab-webpatch/`](results/phase3a/ab-webpatch/) | The A/B behind a dropped `TextEncoder` patch (`crates/nextrs-runtime/src/web_patches.rs`) |
| [`results/phase3a/ab-variant-*`](results/phase3a/ab-variant-fat-lto-cgu1/), `build-variants.tsv` | The `dist` build profile's CPU, size and build time (`Cargo.toml`) |
| [`results/series1/`](results/series1/) | Static assets and RSC payloads of a real application (2026-11-26) |
| [`results/rc2/`](results/rc2/) | The v0.1.0-rc.2 release notes: compression throughput, the 30-minute soak, compatibility counts |
| [`results/rc3/`](results/rc3/) | The undersized compression cache (v0.1.0-rc.3 notes, [configuration](../docs/configuration.md#response-compression)) |
| `results/*-2026110*.json` | The historical results of 2026-11-03 to 2026-11-07 |
| [`certification/results/`](certification/results/) | Real-application certification (the README's Velasia Airways figures, the independent sample applications) |

Matrix-harness results record their environment in `environment.json`
(commit, binary SHA-256, versions, CPU, kernel, placement) and every round,
not only the medians; other results record what their driver writes (a
README, a log, `meta.json`), and the page that cites them names the build.

## Supported harnesses

| To reproduce | Use |
|---|---|
| The README chart and the full matrix | `phase3a/` ([methodology](methodology.md#reproducing-the-full-matrix)); `phase3c/final-bench.sh` is the script of the 2026-11-18 run |
| Container-limit memory and CPU, faults and soaks | `resource/` ([README](resource/README.md)) |
| A real application's static and RSC paths | `series1/` ([README](series1/README.md)) |
| Real-application compatibility | `certification/scripts/` |
| The undersized compression cache | `rc3/churn-soak.mjs` with `rc3/make-churn-project.mjs` |
| Timer latency | `phase3c/timers.sh` |
| The forwarded-header matrix | `phase3c/forwarded-matrix.mjs` |
| Sustained mixed traffic | `phase2g-soak.sh` and `phase2g_soak.mjs` on `fixtures/next-soak-mixed` (HTTP client: `phase3d/soak-http.mjs`) |

## Drivers

Drivers in [`benchmarks/`](./) run `next start`, NextRS and
reference hosts against the same build. Each path's responses must be
equivalent before it is measured.

| Driver | Measures |
|---|---|
| [`bench.py`](bench.py) | Static and prerendered serving |
| [`dynamic_bench.py`](dynamic_bench.py) | Dynamic rendering |
| [`pool_bench.py`](pool_bench.py) | Isolate pool sizes |
| [`phase1c_bench.py`](phase1c_bench.py) | Outbound fetch and the data cache, warm and cold |
| [`actions_bench.py`](actions_bench.py) | Server Actions |
| [`phase1e_bench.py`](phase1e_bench.py) | Cache hits, ISR regeneration under load, revalidation, `"use cache"` |
| [`phase2a_bench.py`](phase2a_bench.py), [`phase2b_bench.py`](phase2b_bench.py), [`phase2c_bench.py`](phase2c_bench.py) | Proxy, routing rules and real-world proxy applications |
| [`image_bench.mjs`](image_bench.mjs), [`image_faults.mjs`](image_faults.mjs), [`image-bench.sh`](image-bench.sh) | `/_next/image` throughput, latency, fault handling and memory-admission accounting, against `next start` or NextRS from an empty cache |
| [`image_memory.mjs`](image_memory.mjs), [`image-memory.sh`](image-memory.sh) | Peak and retained memory (RSS, malloc statistics, reservations) during bursts of large and mixed image work |
| [`image-corpus.mjs`](image-corpus.mjs), [`estimate-calibration.sh`](estimate-calibration.sh) | A codec corpus, and the memory estimate checked against measured peaks |
| [`image_soak.mjs`](image_soak.mjs), [`image-soak.sh`](image-soak.sh), [`image_soak_summary.py`](image_soak_summary.py) | Sustained image traffic beside SSR, Server Actions, ISR and `proxy.ts`, with injected restarts and a failing cache disk |
| [`cold_bench.mjs`](cold_bench.mjs) | The cold data-cache path: every request misses, fetches upstream and stores |
| [`young_gen_bench.py`](young_gen_bench.py) | V8 young-generation sizing under sustained SSR |
| [`slow_clients.py`](slow_clients.py) | Memory with paused clients |
| [`soak.mjs`](soak.mjs), [`soak-matrix.sh`](soak-matrix.sh), [`proxy-soak.sh`](proxy-soak.sh), [`soak_summary.py`](soak_summary.py) | Sustained mixed traffic with injected isolate stalls and restarts; RSS, swap and V8 heap after full GC |
| [`recovery.mjs`](recovery.mjs) | Recovery time after an isolate failure |
| [`replacement_retention.mjs`](replacement_retention.mjs) | Native memory across isolate replacements (#82): RSS, PSS and (with `--scope`) cgroup memory per replacement, whether it levels off, allocator and reclamation variants side by side, thread/fd/socket counts, and probe latency right after each replacement |


## Adding a result

1. Run on an otherwise idle machine, with the CPU governor at
   `performance`, and keep the whole result directory, not a summary.
2. Record the environment: the harnesses write it; for anything else,
   note the commit, the binary's SHA-256, the Next.js, Node.js and Rust
   versions, the CPU, the memory and the kernel.
3. Publish the run the statement is drawn from, all of its rounds, and the
   comparisons where NextRS is slower. Never select favourable runs.
4. Cite it from [docs/performance.md](../docs/performance.md) (or the
   release notes) and add it with `git add -f`: everything new under
   `results/` is ignored, so publishing is always deliberate. See the
   [repository policy](../docs/contributing/repository-policy.md).

Exploratory runs, intermediate campaigns and profiling dumps stay out of
the repository.
