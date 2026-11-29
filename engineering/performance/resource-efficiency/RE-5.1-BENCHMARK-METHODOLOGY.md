# RE-5.1D: benchmark methodology closure

Commit `3bbed5f` (harness), plus this audit of the RE-5 raw data in
`results/re5/`. Every check below was run on the same host as RE-5
(Fedora 45, kernel 7.3.4, i5-9400F, inside the VS Code Flatpak sandbox)
on 2026-11-28.

## 1. The perf inconsistency

RE-5-BASELINE-AND-PROFILING §1 said `perf` "cannot open events"
(`perf_event_paranoid` 2), "so no sampling profiler was available";
§4 reported instructions and cycles per request "from `perf stat`".

Checked directly in the same sandbox:

| Capability | Command | Result |
|---|---|---|
| perf present | `perf --version` | 7.3.0 (`/usr/bin/perf`, Freedesktop SDK) |
| paranoid level | `/proc/sys/kernel/perf_event_paranoid` | 2 |
| user-space counting | `perf stat -e instructions:u,cycles:u -p PID` | **works** |
| unqualified counting | `perf stat -e instructions,cycles` | works, silently user space only (`:u`) |
| kernel counting | `perf stat -e instructions:k` | refused |
| threads started after attach | `perf stat -p` on a process that starts a busy thread later | **counted** (10.4 G instructions, the same as the work done in the main thread) |
| user-space sampling | `perf record -e cycles:u` | **works** |
| user-space call chains | `perf record -e cycles:u -g --user-callchains` | **works** (as `benchmarks/phase3a/profile.mjs` uses it) |
| call chains without `--user-callchains` | `-g`, `--call-graph fp/dwarf/lbr` | refused |

**So:**

- The §4 instruction and cycle counts **did come from perf**: all 72
  rows of `results/re5/cpu-ab/rows.jsonl` carry them (none null), and
  the harness (`benchmarks/phase3a/lib.mjs` `perfStat`) spawns
  `perf stat -x , -e instructions:u,cycles:u -p <server tree>`. They are
  **user-space only**; kernel time is not in them.
- **CPU ms per request** came from `/proc` (utime + stime of the server's
  process tree): user and kernel time. The two columns therefore measure
  different things; that is why instructions can fall while CPU time
  does not.
- **"No sampling profiler was available" was wrong.** User-space
  sampling with call chains worked (the repository's own
  `profile.mjs`). RE-5 did not use it; the CPU-attribution limitation in
  RE-5 §5 was a choice, not a constraint of the host. Kernel-side
  attribution (syscalls, page faults) is unavailable.
- **Allocation counts** came from the `LD_PRELOAD` counter
  (`alloc-count.c`), **allocation sites** from sampled backtraces
  (`alloc-trace.c`), **idle CPU** from `/proc` per thread and per
  process, **GC** from `--trace-gc` and `/metrics.json`.

## 2. What each environment record actually describes

`results/re5/*/environment.json` (cpu-ab, gc-268, gc-268-initial,
gc-536):

| Field | What it says | What it is |
|---|---|---|
| `rustc` | 1.100.0 | the rustc on PATH when the harness ran, not the binaries' toolchain. RE-5's builds were made with 1.98.0 (the report) — not verifiable from the record |
| `nextrs_commit`, `nextrs_dirty` | `8017043`, dirty | the harness checkout at run time, **not the binaries**. The baseline binary (`54daca71…`) was built from RE-4.1 (`8d83d03`) per the RE-5 notes; the binaries are identified only by sha256 |
| `swap_used_mib_at_start` | 8 159–8 192 of 8 192 MiB | **the host's swap was full** at the start of every series; memory pressure from the desktop during the runs |
| `loadavg_at_start` | 1.9–6.5 (1 min) | not quiet |

**Kept:** the RE-5 values are attributable to the binaries by sha256,
the counters are what they say they are, and A/B comparisons were
interleaved on the same host state, which is what made them usable.
**Qualified:** absolute values carry the host's swap and load; the
"instructions" columns are user-space only; the "rustc"/"commit" fields
do not identify the binaries. No value was found to be stale or derived
from another environment. RE-5's conclusions do not change (they were
already stated as process-level, with overlapping ranges).

The harness now records this in every `environment.json`: perf version,
paranoid level, counting and sampling scope, the CPU source, and notes
on the `rustc`/`nextrs_commit` fields.

## 3. The invalid image-transformation workload

RE-5 §2 reported `image/image-transform` as "invalid in both builds (the
load generator's checks failed)". Root cause, reproduced:

- `fixtures/next-image/.next` had last been built (2026-11-20) by the
  compat suite, with `NEXTRS_IMAGE_UPSTREAM_PORT=5575`. Remote patterns
  are compiled into the build, so the build allowed only
  `http://127.0.0.1:5575/img/**`.
- The benchmark's image upstream listens on 4317 (`IMAGE_PORT`).
- Every remote transformation therefore got
  `400 "url" parameter is not allowed` (reproduced with curl against a
  NextRS on that build). The load generator's status check (default 200)
  failed every request.

**Fixes:**

1. The image and mixed groups now read the build's
   `images-manifest.json` and refuse to start unless its remote patterns
   name the upstream's port (the error names the rebuild command).
2. **Validation of image answers.** Before, a 200 whose body contained
   "RIFF" and "WEBP" anywhere passed. The load generator now checks, per
   request spec, `expect_content_type`, `expect_prefix_hex`,
   `expect_bytes_at` and `expect_min_len`; every image workload requires
   status 200, `Content-Type: image/webp`, `RIFF` at 0, `WEBP` at 8, and
   at least 1 KiB.
3. `image_faults.mjs` (process-level image fault driver) now validates
   every 200 the same way (an invalid 200 fails the run).

## 4. New image workloads

| Workload | Where | What |
|---|---|---|
| `image-transform` (fixed) | phase3a `image` group | new remote 640 px WebP per request, 8 connections |
| `image-transform-concurrent` | phase3a | the same with 32 connections |
| `image-large-source` | phase3a | remote 24 MP, 4.7 MB JPEG per request (new upstream route `/img/large.jpg`) → 1080 px |
| `image-large-cached` | phase3a | cache hit of a large source's 1080 px result |
| budget exhaustion and recovery | `image_faults.mjs --exhaustion` | bursts of distinct large remote sources (source budget) and of 16 widths of the local 24 MP JPEG (work budget), against a server started with small budgets; only valid 200s or 503 + Retry-After accepted; every reservation back; then correct answers again |
| container image faults | `variants/re7-image-faults.json` | default and small image budgets for the RE-7 fault workloads |

Fault cases stay outside the throughput groups: the exhaustion section
runs only with `--exhaustion` against a server the operator starts with
small budgets, and the container cases have their own variants file.

## 5. Validation of the fixed workloads

Run 2026-11-29 on the same host (not quiet: these are validity checks,
**not measurements**; the numbers below only show that the workloads now
run and are checked).

1. **The guard.** Against the compat-built `fixtures/next-image`
   (this time built for port 5656), `run.mjs --groups image` refused to
   start: "fixtures/next-image was built for image upstream port(s)
   5656, not 4317: rebuild it with NEXTRS_IMAGE_UPSTREAM_PORT=4317".
2. **The workloads.** After `NEXTRS_IMAGE_UPSTREAM_PORT=4317 next build`,
   `run.mjs --groups image --no-next --rounds 1 --duration 5`: every
   workload **valid** (every response checked as WebP), in both runs of
   the round:

   | Workload | Valid | Throughput in this 5 s check |
   |---|---|---|
   | image-hit | yes | ≈ 85 000 req/s |
   | image-transform | yes (invalid in RE-5) | ≈ 55 req/s |
   | image-transform-concurrent | yes | ≈ 62 req/s |
   | image-large-source | yes | ≈ 16 req/s |
   | image-large-cached | yes | ≈ 87 000 req/s |

   Raw rows: `results/re51/image-workloads/`.
3. **The checks reject a wrong format.** The load generator with the
   WebP checks against a request that negotiates JPEG
   (`accept: image/jpeg`): 21 of 21 responses failed ("content-type
   image/jpeg, expected image/webp"); with `accept: image/webp`, 21 of 21
   passed.

4. **Budget exhaustion and recovery** (`image_faults.mjs --exhaustion`;
   NextRS with `--image-source-budget 16 --image-memory-budget 48
   --image-cache-max-memory 0`, the image upstream on 4317), two runs:

   | Run | Source burst (24 × distinct 4.7 MB remote) | Work burst (15 widths of the local 24 MP JPEG) | Recovery | Held afterwards |
   |---|---|---|---|---|
   | 1 | 3 × 200 WebP, 21 × 503 + Retry-After | 12 × 200 WebP, 2 × 503, 1 × source unchanged | 200, 200 | nothing |
   | 2 | 3 × 200 WebP, 21 × 503 + Retry-After | 12 × 200 WebP, 3 × source unchanged | 200, 200 | nothing |

   No invalid 200 in either. Raw: `results/re51/image-exhaustion/`.

   Found on the way (driver bugs, fixed): the work burst asked for width
   16, which this fixture does not allow (400); widths above the work
   budget are **served unchanged** (the source JPEG with its own type,
   as NextRS documents for `--image-memory-budget` and as next start does
   when sharp refuses), which the validator now counts separately
   (`200-unchanged`, JPEG magic and type checked) instead of as invalid;
   sections 1-4 assume the default budgets, so `--exhaustion` runs alone;
   `ss` is not available in the sandbox, so the server's pid can be given
   (`--pid`).

## 6. Rules for RE-7

- **perf:** `instructions:u`/`cycles:u` are user-space only; report CPU
  time from cgroup `cpu.stat` (container) or `/proc` (process), never
  infer one from the other.
- **Identity:** a measurement is attributable only with the binary's
  sha256, the image digest and the application build hash
  (`run.mjs verify-build`); the harness checkout's commit is not the
  binary's.
- **Host state:** preflight (`benchmarks/resource/preflight.sh`) must
  pass: no swap in use, PSI memory 0, load < 0.5. RE-5's runs would not
  have passed it.
- **Builds:** a fixture build must match the services it runs against
  (image upstream port; checked now).
- **No timing without a correctness gate** (RE-4.1 harness, unchanged).
