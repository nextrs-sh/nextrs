# RE-7: benchmark campaign plan

**Status: ready to run; not run.** The harness, variants and commands
below are complete and validated without Docker. The campaign itself is
**BLOCKED** on the host's quiescence (RE-7-ENVIRONMENT-VALIDATION): the
native Docker Engine passes every engine check now, but preflight fails
on swap in use, memory pressure and load, which only the owner can clear.
Nothing in this plan has produced a measurement.

This plan extends [RE-4-LINUX-BENCHMARK-RUNBOOK](RE-4-LINUX-BENCHMARK-RUNBOOK.md)
(the corrected RE-4.1 runbook). Only the differences are written here;
every step not mentioned runs as written there.

## 1. Runtimes

| Label | Runtime | Commit | Flags (one hardened set for every runtime that has them) |
|---|---|---|---|
| `node` | Next.js 16.4.6 standalone, Node.js 24.18.0 | Velasia `d04127a` | — |
| `rc3` | NextRS rc.3 baseline | `0e1ec49` | defaults |
| `re23` | RE-2/3 memory-optimized | `c65731b` | `--js-heap-limit auto --memory-reclaim-idle 10 --memory-pressure-reclaim 85` |
| `re41` | RE-4.1 resource-hardened | `8d83d03` | `re23` + `--memory-admission --memory-admission-accounting committed --memory-admission-commitment-ttl 2 --js-external-memory-limit 32 --native-buffer-budget 32` |
| `re51` | final RE-5.1 candidate | `$RE51_COMMIT` (this PR's merge commit, or its head) | as `re41` |
| `re51-prerender4` | the same | | as `re41` + `--prerender-cache 4` |

Same Next.js build for every runtime (`build-images.sh`, `run.mjs
verify-build`), same backend (`velasia-api:s1`), same Node.js 24.18.0,
same CPU placement, compression on, same workloads and limits. Binary
sha256, image digests and application build hashes are recorded by the
harness. Every flag above was validated against its runtime's commit
(`run.mjs validate`, 2026-11-28: all PASS).

Variants files (`benchmarks/resource/variants/`):

| File | Purpose |
|---|---|
| `re7-screening.json` | §3 screening and decisive comparison of the five runtimes |
| `re7-admission.json` | RE-7C: no admission, `sampled`, `committed` + 2 s TTL |
| `re7-prerender.json` | RE-7C: eager, `--prerender-cache` 0, 4, 8; 32 (with a 64 MiB budget) outside 256 MiB |
| `re7-young.json` | RE-7C: V8 default, `--js-young-semi-space` 8 and 16; **never at 256 MiB** (`excludeConfigs`) |
| `re7-profiles.json` | RE-5I candidate profiles, 256 MiB and 512 MiB only (`configs`), and RE-5.1 defaults |
| `re7-image-faults.json` | Node.js, default image budgets, small image budgets (16/48 MiB, no image cache) |

## 2. Configurations

| Priority | Configurations |
|---|---|
| Primary | `256m:1`, `512m:1`, `1g:2` |
| Secondary | `256m:0.5`, `512m:0.5` |
| Exploratory | `128m:1` (one round, never decisive) |

No full Cartesian product: each RE-7C series varies one control over
`re51` with the others fixed at the hardened set.

## 3. Stages

| Stage | What | Rounds | Estimate (harness dry run) |
|---|---|---|---|
| 0 | preflight (+ `--container-check`), host record, builds, images, `verify-build` | — | builds ≈ 1.5–2 h |
| 1 | correctness gate: every variant with its flags at 1 GiB and 256 MiB (`run.mjs gate`, reference `re23`) | 1 | < 1 h |
| 2 | screening: `re7-screening.json`, `full`, primary configs | 1 | 3.6 h |
| 3 | decisive comparison: `node`, `rc3`, `re51` (+ any runtime screening could not separate), `full` and `envelope`, primary + secondary | 3 independent valid rounds | ≈ 9 h (`full`, 3 of 6 variants) + ≈ 5.5 h (`envelope`) |
| 4 | RE-7C admission (`full`, delayed-backend and stream workloads included) | 3 | 5.5 h |
| 4 | RE-7C prerender cache (Velasia and `fixtures/next-prerender-scale`; cold and warm page cache) | 3 | 8.5 h |
| 4 | RE-7C young generation (512 MiB, 1 GiB) | 3 | 3.6 h |
| 4 | RE-5I profiles (256, 512 MiB) | 3 | 2.4 h |
| 5 | RE-7D faults: the eight RE-4.1 fault workloads + image faults, `re51` and `node` | 3 | ≈ 14 h + image faults |
| 6 | soaks of the selected profile: 30 min → 2 h → 6 h, each only after the previous passes | 1 each | 8.5 h |

About **60–65 h of exclusive machine time** for the whole campaign,
plus builds. Screening (stage 2) can be the first owner session (≈ 6 h
with stages 0–1).

A stage with an invalid run (correctness failure, any incorrect
response, host contention flagged by the sampler) is repeated, and the
invalid run is kept with its reason. No workload is removed to make a
result pass.

## 4. Workload SLOs (defined before any comparison)

For sustainable capacity (`envelope` ladder) a step passes when, over
the step: success rate ≥ 99.9 % (503s and incorrect responses are
failures), and p99 ≤ the workload's bound:

| Workload | p99 bound |
|---|---|
| static and prerendered | 50 ms |
| dynamic SSR, RSC | 500 ms |
| route handlers, Server Actions | 300 ms |
| image transformation | 1 500 ms |
| mixed Velasia traffic | 500 ms |

Fixed offered load (`full`) and maximum sustainable throughput
(`envelope`) are reported separately; two runtimes are compared on cost
only at the same successful request rate.

## 5. Metrics (RE-7E)

Kept by the harness per run (samples at 1 s, raw): container memory
(cgroup `memory.current`, `memory.stat` anon/file/active_file/
inactive_file, `memory.peak`), process RSS/PSS (`smaps_rollup`), V8 used
and committed heap, external memory, native buffer and prerender
counters, GC (`--trace-gc` series), CPU (`cpu.stat` usage and
throttling), success rate, p50/p95/p99/p99.9, admission deferrals and
refusals, incorrect responses, OOM events, isolate and process
restarts, startup time; recovery after load (memory 60 s after the
last request) and idle container CPU.

Derived: CPU seconds per successful request (container `cpu.stat` /
successful responses), GiB-hours per million successful requests,
successful requests per GiB and per vCPU.

## 6. Faults (RE-7D)

The RE-4.1 workloads (native memory, JavaScript allocation by size,
concurrent SSR, large uploads, slow streams, queue saturation, isolates,
pressure cycles) plus:

- large prerendered responses: `re51-prerender4` with a 2 MiB+ page,
  slow readers (RE-5.1A in a cgroup);
- concurrent image processing: `re7-image-faults.json`,
  `image_faults.mjs --exhaustion` against each container;
- delayed allocations: admission series (stage 4);
- slow compressed responses: slow-stream workload with gzip;
- external-memory pressure: native-memory workload with
  `--js-external-memory-limit`;
- multiple-isolate memory growth: `1g:2` isolates workload.

Classification: prevented / contained / process-fatal (harness rules,
RE-4.1). V8's fatal allocation behaviour (a single allocation past the
heap limit aborts the process; RE-23B) is recorded, not claimed away.

## 7. Infrastructure cost (RE-7F)

Computed only from validated configurations of stages 3–6. Method:

1. Minimum viable configuration per runtime: the smallest memory and CPU
   whose decisive runs pass the SLOs with no process-fatal fault.
2. Sustainable successful request rate at that configuration (stage 3).
3. **Resource-metered (Railway):** bill = measured average usage × time,
   at the provider's published rates on the day of the analysis.
   Railway, read 2026-11-28 (railway.com/pricing,
   docs.railway.com/reference/pricing/plans; no date on the pages, no
   regional pricing stated): memory $10 per GB-month
   ($0.00000386 per GB-second), vCPU $20 per vCPU-month
   ($0.00000772 per vCPU-second), egress $0.05/GB, volumes $0.15/GB-month;
   usage billed per second on actual use, not limits; Hobby $5/month
   with $5 usage included (per service ≤ 48 GB / 48 vCPU), Pro
   $20/month with $20 included. To be re-read on the analysis day.
4. **Fixed-price plans:** the smallest plan whose limits hold the minimum
   viable configuration.
5. **Horizontal scaling:** replicas for a target traffic and availability
   (N+1), per runtime, at each runtime's sustainable rate.
6. The shared Velasia API (Node.js, the same for every runtime) is a
   separate, common line item.

Local process or container memory is never turned directly into a bill:
the provider's own usage metrics for the same deployment are the bill's
input, and they need a deployment, which needs the owner's approval
(paid resources).

## 8. Owner commands

All from a text console or SSH session, with the desktop closed (§2 of
the runbook). Differences from the runbook only.

**Session variables** (`~/re7-linux.env`; as `~/re4-linux.env` with):

```bash
export DOCKER_CONTEXT=default          # the native engine; desktop-linux is Docker Desktop (not running)
export OUT="$HOME/Documents/OpenSource/re7-linux/linux-YYYYMMDD"
export RE51_COMMIT=<full SHA of the merged RE-5.1 PR>
export S1_SF_CPUSET=2-3 S1_TOOLS_CPUSET=4-5 S1_API_CPUSET=0-1
BINS=(--bin "rc3=$OUT/nextrs-rc3" --bin "re23=$OUT/nextrs-re23" --bin "re41=$OUT/nextrs-re41" --bin "re51=$OUT/nextrs-re51"
      --commit rc3=0e1ec49 --commit re23=c65731b --commit re41=8d83d03 --commit "re51=$RE51_COMMIT")
```

**Host** (each changes the host; record that you did):

```bash
sudo swapoff /dev/zram0 && sudo swapon /dev/zram0   # or swapoff -a for the series
# wait 5 min idle, then:
"$NEXTRS_SRC/benchmarks/resource/preflight.sh" && "$NEXTRS_SRC/benchmarks/resource/preflight.sh" --container-check
```

**Binaries:** the runbook's §3 loop over
`rc3=0e1ec49 re23=c65731b re41=8d83d03 "re51=$RE51_COMMIT"`.

**Images:** runbook §3–§4 unchanged (`build-images.sh all`, then
`run.mjs setup --bin …` and `setup-faults` with the four `--bin`s).

**Gate:**

```bash
V="$NEXTRS_SRC/benchmarks/resource/variants/re7-screening.json"
"$NODE" benchmarks/resource/run.mjs gate --variants "$V" --baseline node --reference re23 \
  --candidates re41,re51,re51-prerender4 --gate-configs 1g:2,256m:1 "${BINS[@]}" --out "$OUT/gate"
```

**Screening:**

```bash
"$NODE" benchmarks/resource/run.mjs profile --variants "$V" --workload full \
  --configs 256m:1,512m:1,1g:2 --rounds 1 "${BINS[@]}" --gate "$OUT/gate/gate.json" --out "$OUT/screening"
```

**RE-7C series:** the same command with `re7-admission.json`,
`re7-prerender.json`, `re7-young.json` (`--configs 512m:1,1g:2`),
`re7-profiles.json` (`--configs 256m:1,512m:1`), `--rounds 3`, a gate run
per file first, and one `--out` per series.

**Faults:** runbook §6 with `--variants re7-image-faults.json` added;
**soaks:** runbook §7 with the selected profile's label.

**Prerender scale:** `benchmarks/resource/prerender-scale.mjs` is
process level (RE-5B) and has **no container mode yet**. In a cgroup,
the page-cache questions (charging of file pages, eviction under
pressure, cold reads) are measured by `re7-prerender.json` on Velasia;
the 10 000-route fixture in a container needs an image for
`fixtures/next-prerender-scale` (not built by `build-images.sh`): an
open harness item, listed in RE-7-MILESTONE-GATE.
