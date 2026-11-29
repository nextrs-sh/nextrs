# RE-5.1: milestone gate

**Engineering closure of the resource-efficiency implementation.**

- Branch `fix/re-5.1-engineering-closure`, from main `09f6c84`.
- RE-5 itself: PR #59 was merged by the owner on 2026-11-28 12:55 UTC
  (before this phase started; the brief assumed it was still open). The
  PR's own compatibility jobs were still running at merge; main's
  post-merge run 46147037323 passed every job (fmt, clippy, tests, audit,
  pinned at 1 and 4 isolates, 16.4.5).
- The nested-request overdraft (RE-5), accepted in principle by the
  owner, is kept, with F2 closed (RE-5.1B).
- **No default, profile, version, package or deployment changed.**
  `--prerender-cache` and every resource control stay opt-in. Nothing was
  merged, tagged or published. RE-6 was not started.

## Commits

| Commit | Change | Area |
|---|---|---|
| `f5fc0fd` | ETag hashed from a body in pieces | 5.1A |
| `c886f80` | Oversized file-backed prerenders streamed in reserved chunks; the cache's room reclaimable by the budget | 5.1A |
| `b382537` | A nested render's slot holds its internal-request permit | 5.1B |
| `0824db6` | CI job: resource controls on, 1 and 4 isolates | 5.1C |
| `3bbed5f` | Valid image workloads, strict WebP checks, measurement-source records | 5.1D |
| `f831b1f` | RE-7 variants | RE-7B |
| `dce7f12` | Fixes from the independent review (M1, L1, L2, L3, L5) | review |
| `9111868` | Image exhaustion driver fixes | 5.1D |
| `4c7c55e` | A pre-existing timing flake in a cache test (readiness wait) | tests |

## Acceptance gate

| Requirement | Result |
|---|---|
| Formatting | PASS (`cargo +1.98.0 fmt --check`) |
| Clippy on supported toolchains | PASS on 1.98.0 and 1.100.0 (`--workspace --all-targets -D warnings`) |
| Workspace tests | PASS: **581 passed, 0 failed** (37 ignored, run below). One earlier run failed `a_missing_page_is_regenerated_once_across_isolates` once under load (a readiness race in the test, 15 of 15 alone, untouched code); fixed in `4c7c55e`, then the full run passed |
| Ignored fixture tests | PASS: **37 of 37** with `--ignored` (dynamic, reliability, memory, proxy, **resource_e2e 10**, cache stress, timers, fetch), against fixtures built by the compat suite |
| Subprocess fault tests | PASS (in the workspace run: the `run_in_child` cases in heap_limits, supervision and external_memory) |
| Next.js compatibility CI | PASS: main run 46251200277 (`263f278`), pinned at 1 and 4 isolates and 16.4.5 |
| New resource-control CI | PASS: main run 46251200277, 1 and 4 isolates (the PR's first run failed at a fixture build, fixed in `263f278`: RE-5.1-RESOURCE-CONTROL-CI §4); locally all 36 comparison suites PASS with every control on |
| Independent review | DONE: no critical or high; M1 and four lows fixed, the rest documented (RE-5.1-INDEPENDENT-REVIEW) |
| No unresolved critical/high findings | PASS |
| No unreserved whole-body prerender allocation with the budget on | PASS: bodies above the whole-read limit stream; the RE-5 exception is gone; 1 434 parity comparisons, 852 streamed bodies, peak ≤ budget (RE-5.1-PRERENDER-BUDGET-CLOSURE) |
| Correct nested permit lifetime | PASS: permit held by every slot of the render, released after it; invariant sampled under churn; mutation check fails three tests without the fix (RE-5.1-NESTED-PERMIT-LIFETIME) |
| No new compatibility regressions | PASS (local and CI) |
| No resource reservation leaks | PASS: every new test ends with nothing reserved (budget, permits, overdraft, commitments) |
| Correct benchmark methodology | PASS: perf scope established and recorded; the invalid image workload's cause found and guarded; strict validation; new workloads valid; exhaustion and recovery checked (RE-5.1-BENCHMARK-METHODOLOGY) |
| No production default changes | PASS |

## Verdicts (RE-5.1 scope)

| Area | Verdict | Basis |
|---|---|---|
| Implementation readiness | **PASS** | all of the above; merged by the owner as PR #60 (`9193ab3`); CI green on main (`263f278`) |
| Correctness and compatibility | **PASS** | 581 + 37 tests, 36 comparison suites with controls on locally, every CI job on main including the new one at 1 and 4 isolates |
| Resource enforcement (native budget, nested permits) | **PASS** (process level) | the two documented gaps closed; review fixes tested |
| Benchmark methodology | **PASS** | attributable sources only; RE-5's conclusions unchanged, two statements corrected |
| Native Linux campaign | **BLOCKED** | RE-7-ENVIRONMENT-VALIDATION |

## What changed in RE-5's statements

- RE-5 §1 "no sampling profiler was available": **incorrect**; user-space
  sampling with call chains works at paranoid 2. The instruction counts
  in §4 are genuine perf counts, user space only.
- RE-5 review F2 "keeps its overdraft slot until it ends
  (`request_timeout`)": too pessimistic; an abandoned child is cancelled
  when its isolate processes the closed response, which a busy or stalled
  isolate delays. Fixed either way.
- RE-5 milestone question 6 "one documented exception": removed.

## Owner decisions

1. Done by the owner: PR #60 merged (`9193ab3`). `263f278` (CI fix) went to main without a PR (RE-5.1-RESOURCE-CONTROL-CI §4); revert or keep is the owner's call.
2. Whether the `resource controls on` job becomes a required check.
3. The RE-7 host session (RE-7-MILESTONE-GATE).
