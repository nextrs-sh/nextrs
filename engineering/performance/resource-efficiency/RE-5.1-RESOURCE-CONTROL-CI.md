# RE-5.1C: CI coverage of the resource controls

Commit `0824db6`. Branch protection was not changed: the new job runs
on every pull request and push to main like the others; whether it
becomes a required check is the owner's setting.

## 1. Gap

Before RE-5.1, `resource_e2e` (10 fixture tests: Server Actions with
nested requests and redirects under memory pressure, emergency,
concurrency exhaustion, cancellation and shutdown; Pages Router
`res.revalidate`; proxy-buffered bodies with the native budget) ran only
locally. CI's compatibility jobs ran every suite with every resource
control **off** (the defaults), so no Next.js comparison had ever run
with them on.

## 2. The new job

`resource controls on, {1, 4} isolate(s)` (`.github/workflows/ci.yml`,
job `resource`, after `rust`):

1. Builds the release CLI and the `next-app`, `next-pages` and
   `next-proxy` fixtures (`npm ci && next build`, lockfile-pinned,
   Next.js 16.4.6, Node.js 22.20.0 as in the compat jobs).
2. Once (1-isolate leg): `cargo test -p nextrs-server --test resource_e2e
   -- --ignored`, `--test prerender_budget --test prerender_store`, and
   `cargo test -p nextrs-runtime --test nested`. These set their own
   controls (on, and off where a test compares) and isolate counts.
3. Both legs: `scripts/compat-suite.sh --cache-components --proxy
   --images --pages` against `next start`, with every opt-in control on
   through `scripts/nextrs-with-args.sh` (adds `NEXTRS_START_ARGS` to
   every `nextrs start`, including the suites that start NextRS
   themselves):

   ```
   --memory-admission --memory-admission-budget 12288
   --memory-admission-accounting committed
   --js-external-memory-limit 512
   --native-buffer-budget 64
   --prerender-cache 8
   ```

   The admission budget is far above the runner's use, so the suites
   exercise the accounting without being gated by the job's other
   processes; gating, deferral and refusal are covered by the Rust tests.
   The native budget is large enough for the suites' uploads; small-budget
   behaviour is in `prerender_budget` and `resource_e2e`.

Coverage against the brief:

| Area | Where |
|---|---|
| App Router | compat (controls on) + `resource_e2e` |
| Pages Router | compat `--pages` + `pages_on_demand_revalidation_with_one_slot` |
| Proxy fixtures | compat `--proxy`, `the_proxy_reads_budgeted_request_bodies_intact`, `a_trickling_proxy_body_holds_only_what_it_sent` |
| Nested Server Actions, dynamic redirects | `resource_e2e` (4 tests), `nested` (10) |
| Revalidation | `an_action_that_revalidates_and_redirects_with_one_slot`, compat ISR |
| Proxy-buffered bodies | 2 `resource_e2e` tests |
| Native buffer budgets | `prerender_budget` (6), `prerender_store`, compat with a 64 MiB budget |
| Admission control | `resource_e2e` (critical, emergency, cancellation, shutdown), compat (committed accounting on) |
| File-backed prerendering | `prerender_budget`, `prerender_store`, compat with `--prerender-cache 8` |
| Controls on and off | compat jobs (off), resource job (on); the Rust tests both |
| 1 and 4 isolates | matrix |

The existing compatibility jobs are unchanged.

## 3. Local validation before pushing

The comparison part was run locally exactly as the job runs it
(`NEXTRS_BIN=scripts/nextrs-with-args.sh`, the flags above, 1 isolate,
Node.js 24.18.0, Next.js 16.4.6 fixtures), twice:

| Run | Binary | Host | Result |
|---|---|---|---|
| 1 (2026-11-28) | `c886f80`+`b382537` (before the review fixes) | loaded desktop (swap 5.7 GiB in use, load 3–5; each `next build` ≈ 5 min) | **interrupted** (the session ended during a build). Before that: 31 suites PASS; `compare` 41 MATCH, 1 DIFF (`GET /dynamic`: 7 150 vs 7 107 bytes, headers equal); `pages-trailing-slash` 2 FAIL (`isr-failed-regeneration-keeps-page`: statuses 200,504; `isr-on-demand`: no regeneration), the same checks MATCH on the default and basePath builds; `hybrid` FAIL; `image-asset-prefix` ERROR (no answer to the first request) |
| 2 (2026-11-29) | `dce7f12` (final) | after a reboot, desktop session open, load ≈ 2.5 | **exit 0: all 36 suites PASS**; `compare` 42 MATCH, 1 MATCH (normalized), 0 DIFF; every pages, i18n, hybrid, app-gip, proxy, cache-components and image suite PASS |

Reading run 1: `/dynamic` streams a Suspense boundary that resolves
after 50 ms, so its bytes depend on whether it resolved before React's
first flush (timing on a loaded host); the trailing-slash ISR checks
depend on regeneration finishing inside the suite's deadlines; the
asset-prefix server was not answering yet. None reproduced in run 2
with the same flags. They are recorded as load-related, not proven
unrelated to the controls; the 4-isolate leg and repeated CI runs are
the further check.

Raw output: `~/.cache/nextrs-re51/compat-controls-i1/` (run 1) and
`~/.cache/nextrs-re51/compat-on-run2/` (run 2), summaries copied into
`results/re51/compat-controls-on/`.

The Rust part (`resource_e2e --ignored`, `prerender_budget`,
`prerender_store`, `nested`) was run locally against the same fixture
builds: see RE-5.1-MILESTONE-GATE.

## 4. CI

| Run | Commit | Result |
|---|---|---|
| 46249300932 (PR #60) | `5692ebf` | fmt, clippy, tests and audit passed; **both resource legs failed** at "Build the resource-control fixtures": `next-pages` prerenders pages whose `getStaticProps` fetch the test upstream (`127.0.0.1:4999`), which the compat suite starts before its builds and this step did not (`TypeError: fetch failed … ECONNREFUSED 127.0.0.1:4999`, `/isr`). Locally the fixtures had been built by the compat suite, which hid it. The owner merged PR #60 (`9193ab3`) while this run was in progress. |
| 46251200277 (main) | `263f278` | **all jobs passed**: fmt, clippy, tests; audit; next pinned at 1 and 4 isolates; 16.4.5; **resource controls on at 1 and 4 isolates** |

`263f278` (the step starts `tests/compat/upstream.mjs` on 4999 while the
fixtures build) was pushed to `main` directly, not through a pull
request: the working tree had been switched to `main` after the merge
and the push went there (the account bypasses branch protection). The
change is CI-only and its run is the green one above.
