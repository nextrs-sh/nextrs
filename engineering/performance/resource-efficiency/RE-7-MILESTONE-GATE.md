# RE-7: milestone gate

**Resource-efficiency validation: BLOCKED by infrastructure (host
quiescence).** Stopped after engineering closure and benchmark readiness,
as the brief requires. No container benchmark, container fault test or
soak ran; no cloud resource was provisioned; no further optimization
milestone was started. RE-6 was not started.

| Report | Status |
|---|---|
| [RE-7-BENCHMARK-PLAN](RE-7-BENCHMARK-PLAN.md) | written: runtimes, configs, stages, SLOs, metrics, faults, cost method, owner commands |
| [RE-7-ENVIRONMENT-VALIDATION](RE-7-ENVIRONMENT-VALIDATION.md) | preflight run: engine PASS, host FAIL (swap, PSI, load) |
| [RE-7-READINESS](RE-7-READINESS.md) | consolidated blocked requirements, the corrected envelope, the cost model; replaces CONTAINER-RESOURCE-RESULTS, FAULT-VALIDATION, PROFILE-EVALUATION, INFRASTRUCTURE-COST-ANALYSIS and SOAK-RESULTS, which would need runs that did not happen |

## Verdicts

| Area | Verdict | Basis |
|---|---|---|
| Implementation readiness | **PASS WITH CONDITIONS** | RE-5.1 gate (RE-5.1-MILESTONE-GATE); conditions: owner review of the PR, CI on the PR |
| Correctness and compatibility | **PASS WITH CONDITIONS** | every workspace, fixture and comparison check passes locally, controls off and on; condition: the PR's CI (new resource job at 1 and 4 isolates) |
| RAM efficiency | **BLOCKED** | only process-level evidence (RE-5); no container measurement |
| CPU efficiency | **BLOCKED** | process level only; RE-5's per-request target was not met there |
| Throughput and latency | **BLOCKED** | process level only |
| Resource exhaustion resilience | **PASS WITH CONDITIONS** (process level) / **BLOCKED** (containers) | RE-5.1A/B and the image exhaustion runs show bounded, recovering behaviour in process; container OOM behaviour unmeasured; V8's fatal single-allocation abort remains (RE-23B) |
| Infrastructure cost efficiency | **BLOCKED** | needs validated configurations; no savings claimed |
| Production release readiness | **BLOCKED** | all of the above, the soaks, RE-23B's conditions and RE-8's 24-hour soak |

## The eleven questions

1. **Can NextRS reliably operate Velasia within 256 MiB?** Not known.
   No container run at 256 MiB exists for RE-4.1 or later builds. The
   RE-1/RE-23 Mac series are a different environment and earlier builds.
2. **What is the validated workload envelope?** None is validated. The
   envelope ladder (`envelope` workload, SLOs in RE-7-BENCHMARK-PLAN §4)
   is ready to run.
3. **Does NextRS require less RAM than equivalent Node.js deployments?**
   Not established in containers. RE-5's in-process gain (idle anonymous
   memory −92.5 % at 10 000 routes with `--prerender-cache`) is against
   NextRS's own eager mode, not against Node.js; RE-5 made no Node.js
   comparison. Earlier container series (RE-1/RE-23, Mac Docker VM, older
   builds) are a different environment.
4. **Less CPU per successful request?** Not established. In process,
   RE-5 found JavaScript routes 1–6 % lower than RE-4.1 with overlapping
   ranges, and no comparison with Node.js was made in RE-5.
5. **Cold-read trade-offs of file-backed prerendering?** In process
   (RE-5B): 7.5–9 ms added to a route's first read from a cold page
   cache on this host's disk; warm reads equal eager; idle memory −92.5 %
   at 10 000 routes. Page-cache charging and eviction inside a cgroup are
   **not measured**. RE-5.1A adds: above the native budget's whole-read
   limit, bodies stream (no hot caching of them) and the ETag is hashed
   once per entry.
6. **Which admission policy performs best?** Not decided. `committed` with
   a 2 s TTL stays the first candidate (RE-4.1 model and process tests);
   `re7-admission.json` compares none, sampled and committed.
7. **Is young-generation tuning justified?** Not by evidence. RE-5 found
   `--js-young-semi-space` a no-op with explicit heap caps outside a
   container; the 512 MiB and 1 GiB comparison is planned, never at
   256 MiB.
8. **Which resource profile should become the default?** None yet. No
   default changes. The RE-5I candidates are re-checked against the
   corrected envelope (RE-7-READINESS §2): at 256 MiB their configured
   non-heap ceilings are 61 % of the limit, so the image budgets are the
   first to lower if the campaign shows pressure.
9. **What infrastructure cost savings are supported by evidence?** None.
   The method and Railway's current rates are recorded; nothing is
   computed without validated configurations.
10. **What remains for RE-8?** Everything in RE-7-READINESS §1 (the whole
    campaign, faults, the 30 min / 2 h / 6 h soaks), then the 24-hour
    soak, the RE-23B conditions, a production profile decision, and
    release work.
11. **Is another JavaScript engine justified?** No. No measurement shows a
    problem that V8 causes and another engine would remove; on
    JavaScript routes RE-5 attributed most native allocation to V8's own
    work, which is a reason to measure, not to switch. RE-6 stays
    deferred.

## Owner decisions

1. **Host session for the campaign** (RE-7-ENVIRONMENT-VALIDATION §4):
   native engine via `DOCKER_CONTEXT=default`, desktop closed, swap
   cleared; about 60–65 h of exclusive machine time, screening first
   (≈ 6 h with builds and gate).
2. **Or** a dedicated Linux host / cloud VM series (separate, not pooled;
   paid resources need authorization).
3. **Railway deployment for metered cost** (RE-7F): paid; not done.
4. Whether the new CI job becomes a required check (branch protection;
   not changed).
