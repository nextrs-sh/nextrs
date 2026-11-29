# RE-5.1B: nested request ownership (RE-5 review F2)

Commits `b382537` and, from the independent review, `dce7f12`
(`res.revalidate` keeps its permit while its body drains; the snapshot
reads permits under the pool lock). Applies to every build (nested requests are Next.js's
in-process self-fetches; no flag). The RE-5 overdraft behaviour, which
the owner accepted in principle, is otherwise unchanged.

## 1. The finding, re-examined

RE-5 review F2: the internal-request permit (`MAX_INTERNAL_REQUESTS`,
64) was held by the task that dispatches the nested request
(`InternalRoute::start`), not by the executor slot its render takes. An
abandoned fetch (JavaScript aborts it, or the parent render ends) drops
the fetch resource, which aborts that task and frees the permit.

What happens to the child render was checked against the code
(`js/03_server.js` `serve`): dropping the task drops the child's
response stream; the isolate sees `op_nextrs_response_closed` resolve,
stops awaiting the handler and calls `op_nextrs_request_done`, which
releases the slot. RE-5's note that the render "keeps its overdraft slot
until it ends (`request_timeout`)" was too pessimistic: the slot goes as
soon as the child's isolate processes the cancellation. That is
immediate for an idle isolate, but **not while the isolate is busy**
(synchronous work, a long GC, a stalled event loop until the watchdog
replaces it). During that window, before the fix:

- the permit was free while the slot (ordinary or overdraft) was still
  held: permits in use < nested slots in use;
- a new internal request got a permit, then found no overdraft or
  ordinary slot and waited in the queue, up to `queue_timeout`.

The window was bounded (by the isolate's responsiveness, the stall
watchdog and `request_timeout`), so the effect was a stall, not
unbounded growth. It was still a real accounting error, and the tests in
§3 reproduce it.

## 2. Fix

- The permit is an `Arc<OwnedSemaphorePermit>`, shared by the fetch task
  and the nested request's task-local scope (`admission::nested`, which
  already marks nested requests for admission).
- `PoolInner::acquire` runs in the requesting task. It attaches the
  task-local permit to the `Slot` it returns, whether the slot was free
  at once, came through the queue, or replaces a dead isolate's slot
  (retry).
- `Slot` drops its fields after `Drop::drop` has released the slot (and
  any overdraft) to the pool, so the permit is always given back after
  the slot, never before.
- The permit is released when the last holder goes: the fetch task (head
  and body streamed; for `res.revalidate`, the drain of its body too) and
  every slot of the render. Because slots release
  exactly once (`Option::take` on the pool handle) and the `Arc` frees the
  semaphore permit exactly once, both are released exactly once.

**Invariant now:** overdraft slots in use ≤ nested slots in use ≤
internal permits in use ≤ 64. A nested request beyond 64 live ones fails
at once at the permit ("more than 64 internal requests in flight"),
which Next.js reports as a failed fetch. It no longer queues for a slot
that abandoned renders hold.

**Unchanged:** per-isolate overdraft bound (`max_active_per_isolate`),
pool bound (64), never memory-gated (but recorded as commitments),
internal-request authentication (the internal marker and the task-local
cannot be set by a client: `an_external_request_cannot_claim_to_be_nested`),
cancellation and timeout behaviour, recursion protection, single
delivery of Server Actions (nothing is retried after delivery to
JavaScript).

**New gauges:** `nextrs_executor_internal_requests_in_flight`,
`nextrs_executor_nested_overdraft_in_use` (also in `/metrics.json`).

## 3. Validation

`crates/nextrs-runtime/tests/nested.rs`, now 10 tests (fixture
`tests/fixtures/handlers/dist/nested.js` gained `/abandon`, `/settled`,
`x-busy`, `x-spin`):

| Scenario | Test | Result |
|---|---|---|
| Nested completion | `a_nested_request_does_not_wait_for_its_parents_slot` | pass; permits and overdraft back to 0 |
| Parent cancellation | `cancelled_parents_and_shutdown_leave_no_slot_behind` | pass; 0/0 afterwards |
| Child cancellation (abandoned fetch, busy isolate) | `an_abandoned_fetch_keeps_its_permit_until_its_render_ends` | pass: while the child holds its slot, its permit is held |
| Invariant under churn (1×1, 2×1, 2×2 isolates × slots) | `the_permit_is_never_given_back_before_the_slot` | pass: > 100 samples each, overdraft ≤ permits always |
| Request timeout | `a_timed_out_child_gives_its_slot_and_permit_back` | pass: released within 3 s of a 400 ms deadline |
| Isolate replacement (child stalls its isolate, watchdog) | `a_replaced_isolate_gives_its_childrens_permits_back` | pass: held until the isolate is replaced, then 0 |
| Recursive requests | `overdraft_is_bounded_per_isolate_and_recursion_ends` | pass; 0/0 afterwards |
| Pool exhaustion (70 children, 64 slots) | `beyond_the_internal_request_bound_fetches_fail_at_once` | pass: 64 ran, 6 failed at once (< 5 s, no queue timeout); then 64 abandoned children all given back |
| Emergency memory pressure | `at_critical_memory_children_are_recorded_and_never_gated` | pass; commitments and permits back to 0 |
| Graceful shutdown | `cancelled_parents_and_shutdown_leave_no_slot_behind` | pass: nothing held after shutdown |
| External requests | `external_requests_never_use_the_allowance` | pass |

**Mutation check:** with the permit not attached to the slot, three
tests fail (abandoned fetch, invariant, isolate replacement); with it,
all ten pass.

**Next.js compatibility** (redirecting Server Actions, forwarded
actions, `revalidatePath` + redirect, Pages `res.revalidate`): the
`resource_e2e` fixture tests and the comparison suites, run with every
control on (RE-5.1-RESOURCE-CONTROL-CI).

## 4. Remaining

- An abandoned child still runs its handler to completion in the
  background after it released its slot (its fetches are detached with
  a 30 s grace). This is the existing design for any cancelled request
  and not specific to nested requests; its CPU is real but unaccounted
  by the slot limit (as for every cancelled request since Phase 1B).
- A permit is held for as long as a fetch task streams a nested body
  that JavaScript reads slowly: bounded by the response's own limits.
