# RE-7: readiness (blocked requirements, consolidated)

RE-7's measurement deliverables need the container campaign, which did
not run (RE-7-ENVIRONMENT-VALIDATION: native engine available, host not
quiet). As the brief asks, no measurement report was created for tests
that did not run. This report takes the place of:

- RE-7-CONTAINER-RESOURCE-RESULTS
- RE-7-FAULT-VALIDATION
- RE-7-PROFILE-EVALUATION
- RE-7-INFRASTRUCTURE-COST-ANALYSIS
- RE-7-SOAK-RESULTS

Each is listed with what is ready, what blocks it, and the design work
that could be done without measurements.

## 1. Blocked requirements

| Deliverable | Requirement | Ready | Blocked by |
|---|---|---|---|
| Container resource results | five runtimes × primary/secondary configs, screening then 3 valid rounds | variants, gate, plan, commands (RE-7-BENCHMARK-PLAN) | host quiescence; images and binaries (owner session) |
| Fault validation | RE-4.1's eight faults + large prerenders, image budgets, delayed allocations, slow gzip, external memory, multi-isolate growth | fault harness, new image variants, `image_faults.mjs --exhaustion` | same |
| Profile evaluation | admission, prerender cache, young generation, RE-5I profiles | variants files validated against each commit | same; plus the 10 000-route fixture needs a container image (not built by `build-images.sh`) |
| Infrastructure cost | minimum viable configs, sustainable rates, Railway and fixed-price costs | method and verified rates (§3) | validated configurations; a Railway deployment for metered usage needs paid resources and the owner's approval |
| Soaks | 30 min → 2 h → 6 h of the selected profile | soak harness (RE-4.1) | a selected profile (needs the above) |

Carried forward unchanged: every RE-23B condition (bare-metal container
measurements, soaks ×3, the CPU conditions) and the 24-hour soak (RE-8).

## 2. Resource envelope, corrected (design; no measurement)

RE-5I §2 summed categories that overlap and treated an observation as a
bound. Corrected, for a container limit `E`, `n` isolates:

```
E ≥ fixed(n) + metadata(build)
  + Σ heap_i                         each isolate's V8 heap: ceiling + its overshoot (unbounded, see below)
  + external                         ArrayBuffer budget (--js-external-memory-limit), shared by all isolates
  + native_budget                    --native-buffer-budget: static files, proxy bodies AND, with
                                     --prerender-cache, the prerender cache's contents and bodies in flight
  + image_sources + image_work       their own budgets (a local source's file bytes pass through the native
                                     budget while read: transient, one chunk, not the assembled copy)
  + caches                           compression + data/ISR + image cache   (NOT the prerender cache when a
                                     native budget is set: it is inside native_budget)
  + queue                            queued requests' headers (admission's byte cap, if set)
  + unenforced                       measured, not configured (RE-5H): encoded strings, small ArrayBuffers,
                                     zlib streams, hyper buffers, glibc retention, page cache of active files
  + headroom                         E × (1 − critical)
```

**Corrections:**

1. **The prerender cache is counted once.** With a native buffer budget
   its kept bodies are reserved in it (RE-5B F3) and, since RE-5.1A,
   reclaimable by it: it is part of `native_budget`, not an additional
   cache term. Without a budget it is a separate cache term. RE-5I's
   256 MiB candidate (native 16 MiB containing a 4 MiB prerender cache,
   and a separate 4 MiB in `caches`) over-reserved by 4 MiB.
2. **Heap overshoot is not bounded by `3 × 64 MiB`.** That is what V8
   was observed to request in RE-4's tests (up to three near-heap-limit
   callbacks per episode, +64 MiB each). V8 can call it more often
   (last-resort GC for any failed allocation), and a single allocation
   larger than what remains aborts the process (RE-23B). The term is an
   observed allowance for the campaign to measure (p99 and max of heap
   committed above the ceiling), not a guarantee.
3. **Reserved demand is not added to the working set.** Admission's
   per-request estimates (committed accounting) stand in for memory not
   yet allocated; once allocated it is in the working set. Adding both
   counts it twice (RE-4-RESOURCE-ACCOUNTING §3).
4. **The configured ceilings are not a process memory guarantee.** Their
   sum bounds only what each subsystem holds within its own scope;
   `unenforced`, overshoot and fixed costs are outside every budget.
5. **External memory is shared, not per isolate.** `--js-external-memory-limit`
   is one budget over all isolates.

**RE-5I candidates re-checked against the corrected formula** (fixed,
metadata and unenforced are what the campaign measures, so these are
ceilings only):

| Term | 256 MiB, 1 isolate | 512 MiB, 1 isolate |
|---|---|---|
| heap ceiling (`low-memory`) | profile | profile |
| external | 32 | 64 |
| native budget (incl. prerender cache 4 / 8) | 16 | 32 |
| image sources + work | 16 + 48 | 48 + 128 |
| caches (compression + data + image, no prerender) | 8 + 16 + 8 = 32 | 16 + 32 + 16 = 64 |
| headroom at critical 95 % | 12.8 | 25.6 |
| sum of configured terms besides the heap | 156.8 | 361.6 |

At 256 MiB the configured non-heap ceilings alone are 61 % of `E`, before
fixed costs, metadata, the heap and unenforced memory. They can only all
be reached at once by a workload that fills every cache and budget
together; but nothing coordinates them, so the image budgets (64 MiB)
are the first candidates to lower at 256 MiB. The campaign decides
(`re7-profiles.json` and `re7-image-faults.json`); no value here is a
recommendation.

No global memory manager was implemented (out of scope).

## 3. Cost model, ready (no estimate made)

Method in RE-7-BENCHMARK-PLAN §7. Railway's rates as published on
2026-11-28 (railway.com/pricing and
docs.railway.com/reference/pricing/plans; the pages carry no date and
state no regional pricing): memory $10 per GB-month ($0.00000386 per
GB-second), vCPU $20 per vCPU-month ($0.00000772 per vCPU-second),
egress $0.05 per GB, volumes $0.15 per GB-month; billed per second on
actual use, not on limits; Hobby $5/month including $5 of usage, Pro
$20/month including $20. These must be re-read on the analysis day.

Formula per runtime, at the same successful request rate `R`:

```
monthly(runtime) = avg_mem_GB × $10 + avg_vCPU × $20     (per replica, metered)
replicas(runtime) = ceil(R_target / R_sustainable(runtime)) + 1
cost per million successful = monthly × replicas / (R × 2.592)    (R rps for 30 days = R × 2.592 million requests)
common: Velasia API (Node.js), the same for every runtime, listed separately
```

**No savings are claimed.** RE-5's process-level memory figures are not
container usage and must not be converted into a bill.
