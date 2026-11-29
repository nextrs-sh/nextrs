# Benchmark methodology

How NextRS is measured against `next start`, and how to reproduce the
published results. The results themselves, with their limitations, are in
[docs/performance.md](../docs/performance.md).

- [Principles](#principles)
- [Measurements](#measurements)
- [Configuration differences between the servers](#configuration-differences-between-the-servers)
- [Reporting](#reporting)
- [Reproducing the full matrix](#reproducing-the-full-matrix)
- [Reproducing the README chart](#reproducing-the-readme-chart)
- [Reproducing the historical results](#reproducing-the-historical-results)

## Principles

- **The same build.** Both servers serve the same `.next` output of the
  same `next build`. A difference is never a difference of builds.
- **Correctness before timing.** Every response is checked against an
  expected body; a run with any failed check, or a failed oracle
  preflight, is invalid and is not reported as a result.
- **Interleaved rounds.** Configurations run in a shuffled order in each
  round, each run on a new server process, so drift on the host affects
  every configuration alike. The published runs state their round count
  (three for the matrix and the README chart; `run.mjs` defaults to five).
- **Medians and intervals.** Medians are reported. A difference counts only
  when the 95 % bootstrap interval of the ratio excludes 1.
- **Placement.** The server and the load generator run on disjoint CPU
  sets (`taskset`) of one host, with the CPU governor at `performance`,
  on an otherwise idle machine. Where the load generator saturates first,
  the figure is marked as a lower bound.
- **Provenance.** Runs of the matrix harness (`phase3a/run.mjs`) record
  the measured binary's SHA-256, the commit it was built from and whether
  the tree was dirty, the Next.js, Node.js and Rust versions, and the host
  (`environment.json`). Other published results record less; their README,
  log or `meta.json` says what was measured, and the citing page names the
  build.

## Measurements

| Quantity | How |
|---|---|
| Throughput | Closed loop: a fixed number of keep-alive connections (32 unless stated), 5 s warm-up, 10 s measured |
| Latency | Open loop at a fixed arrival rate, the same for every configuration (half the slowest configuration's closed-loop throughput), coordinated-omission-aware; p50/p95/p99 |
| CPU per request | User plus system time of the server's whole process tree over the measured window, divided by the requests served; the load generator is excluded |
| Memory | Anonymous memory of the server's process tree after load (excludes file-backed pages of the binary and of `node_modules`), and peak RSS; in containers, the cgroup's `memory.current` and its anonymous part |
| Compression | Requests send no `Accept-Encoding` (or `identity`) unless a workload says otherwise, so both servers send the same uncompressed bytes. With gzip clients both servers compress and pay for it |

## Configuration differences between the servers

The comparison is between the two servers as they are deployed, not
between equal worker counts:

- `next start` is one Node.js process with one JavaScript thread.
  **NextRS with one isolate** also runs JavaScript on one thread; that is
  the like-for-like comparison, and the one headline figures use.
- **NextRS with more isolates** runs more JavaScript in parallel within
  the same CPU set. Those figures are labelled as such and are not an
  equal-worker comparison; they also use more memory.
- NextRS's image transformations run in a bounded pool
  (`--image-concurrency`, default half the CPUs); `next start` uses
  `sharp` with its own concurrency. Published image results state the
  worker count.
- Defaults are used on both sides unless a result states otherwise, and
  a result states every flag given to either server.

## Reporting

- The published run is the run the statement is drawn from, with every
  round. Runs are never selected for their outcome.
- Workloads where NextRS is slower are reported beside the ones where it
  is faster ([where NextRS is not ahead](../docs/performance.md#where-nextrs-is-not-ahead)).
- A result names its hardware, and holds for that hardware and those
  workloads only. Nothing here is a production or cloud measurement unless
  it says so.

## Reproducing the full matrix

Requires Linux, Rust, Node.js 24, `perf` and `taskset`. Run from the
repository root.

```sh
# 1. Build the NextRS binary under test and the load generator
cargo build --release -p nextrs-cli
cargo build --release --manifest-path benchmarks/loadgen/Cargo.toml

# 2. Build the benchmark fixtures (same .next output for both servers)
benchmarks/phase3a/build-fixtures.sh

# 3. Run the matrix
#    Optional: add a baseline build with --nextrs-b PATH --label-b NAME --isolates-b 1
node benchmarks/phase3a/run.mjs --out benchmarks/results/phase3a/my-run \
  --nextrs target/release/nextrs --label current --isolates 1,2,4 \
  --rounds 3 --seed 21

# 4. Tables and charts
node benchmarks/phase3a/summarize.mjs benchmarks/results/phase3a/my-run
node benchmarks/phase3a/compare.mjs benchmarks/results/phase3a/my-run --a next-start --b current-i1
node benchmarks/phase3a/chart.mjs benchmarks/results/phase3a/my-run \
  --workload app/ssr --configs next-start,current-i1,current-i4 --out /tmp
```

The full matrix takes about 3.5 hours. Use `--only ssr,pages-ssr` to run a
subset. Set the CPU governor to `performance` and keep the machine
otherwise idle.


## Reproducing the README chart

The chart's figures, labels and layout are generated from its run.
`chart.mjs` reads every figure, the date, versions, hardware and the
connection count from the result directory and computes the percentages;
the test checks the calculations, the labels and the SVG markup:

```sh
node benchmarks/phase3a/chart.mjs benchmarks/results/phase3c/final-bench-f5c480d/readme \
  --workload app/ssr --configs next-start,nextrs-i1,nextrs-i4
node --test benchmarks/phase3a/chart.test.mjs
```

> [!NOTE]
> **Colours edited by hand.** The 2026-11-28 rebrand restyled the four
> committed SVGs in cobalt blue and added their dark variants by hand;
> `chart.mjs` still draws its one earlier palette (dark, orange). With
> colours set aside, the generated desktop and narrow-screen charts are
> identical to the committed ones, but the test's check that the committed
> files are exactly the generator's output fails until the generator draws
> the new palette. CI does not run this test.

`benchmarks/phase3c/final-bench.sh` is the script that ran the
2026-11-18 measurement (the chart's `readme/` part, and the re-measured
matrix workloads). Re-running it measures your build on your machine; it
does not reproduce the published numbers on other hardware.

## Reproducing the historical results

The scripts are unchanged since these results were recorded. They need
`ab` (ApacheBench), Python 3, Node.js and a release build of NextRS.

```bash
cargo build --release -p nextrs-cli
(cd fixtures/next-app && npm ci && npx next build)

# Dynamic rendering (writes benchmarks/results/dynamic-<timestamp>.json)
python3 benchmarks/dynamic_bench.py --project fixtures/next-app --out benchmarks/results
```

`--deno PATH` adds the Deno reference host; `--repeats`, `--requests` and
`--concurrency` change the load. To reproduce the historical figures exactly,
check out `b43a255` (dynamic) or `2aa011e` (static) first.

`benchmarks/bench.py` starts NextRS without the JavaScript runtime. Since the
fixture gained Server Actions and ISR, current NextRS refuses to start it that
way, so the static benchmark only runs at its original commit.

Run benchmarks on an otherwise idle machine, and compare results only within
one run.

