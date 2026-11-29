# RE-5.1: independent review

An adversarial read of the RE-5.1 code commits (`f5fc0fd`, `c886f80`,
`b382537`) by a separate reviewer agent. It was given the code, the
intent of each commit and the risk areas, not the author's tests or
conclusions. It changed nothing.

**What it ran:** its `cargo test` attempts did not complete (the shared
target directory was locked by the author's workspace run), so its
findings come from reading the code. It did check the ETag hasher by
running it: 10.17 million bodies (every body up to 5 bytes over 25
boundary bytes, every 2- and 3-way split, byte-at-a-time with empty
updates, all byte pairs and 3-byte variants) against the whole-body
function: **0 mismatches.**

**Result: no critical or high findings.** One medium and five low
findings; the medium and four lows are fixed in `dce7f12`.

## 1. Fixed

| # | Severity | Finding | Fix | Test |
|---|---|---|---|---|
| M1 | Medium | `shed` counted bodies still being sent to slow clients as freed (their permits do not come back), and reclaim ran once, before waiting. A reservation could still wait out `--native-buffer-wait` and get a 503 while the cache held idle bodies it never offered; a shed body in flight was read and reserved again on its next request; `reclaimed_bytes_total` overstated the room returned. | Kept bodies are `Arc<Kept>` (data + permit); responses get `Bytes::from_owner` handles holding the `Arc`. `shed` drops only bodies with no handle out (`strong_count == 1`, checked under the LRU lock under which every handle is made) and counts only those. A waiting reservation keeps its queue position (the acquire future stays alive) and asks the cache again every 25 ms. | `shedding_skips_bodies_in_flight_and_a_waiter_gets_them_once_sent` (every body in flight: nothing shed, no room; two responses finish: the waiter gets room within a second, the two in flight stay cached); `a_full_cache_gives_its_room_to_other_buffers` updated |
| L1 | Low | Streamed-ETag hashing was not single-flight: N cold concurrent requests each hashed the whole file (one chunk each). | A per-entry async mutex; later requests reuse the first's result. | parity and concurrency tests |
| L2 | Low | The reclaimer was set once (`OnceLock`); a budget reused by a second app kept a dead store. | Replaceable (`RwLock<Option<Weak>>`). | — (library use only; the CLI builds once) |
| L3 | Low | `res.revalidate`'s internal request moved its only permit into the nested scope, which ends when the head arrives: its body drained without counting. | It keeps its own clone, as a fetch does. | `pages_on_demand_revalidation_with_one_slot` (resource_e2e) |
| L5 | Low (test) | The snapshot read permits, then overdraft under the pool lock: a request between the two reads could show overdraft > permits (the invariant test could flake). | Permits read under the pool lock: claims happen under it after the permit is taken, releases under it before the permit goes. | the invariant test, 6 consecutive passes after the fix |

**Cost of M1's fix:** a cache hit on a file-backed body now makes one
small allocation (the `Bytes` owner box) instead of a reference-count
increment. Opt-in mode only; the default (resident) path is unchanged.

## 2. Documented, not changed

| # | Severity | Finding | Why |
|---|---|---|---|
| L4 | Low / info | `install` of a new internal dispatcher creates a new permit semaphore; renders still holding the old one's permits are not in the new gauge, while their overdraft slots are counted. | Production installs once (at startup). |
| — | Info | Gzip framing also differs at any budget if an operator raises the compression cache's entry limit above 4 MiB (streamed bodies are compressed per frame without Content-Length; the default server would send the cached copy with one). | Added to RE-5.1-PRERENDER-BUDGET-CLOSURE §3. Decoded bytes and the weak ETag are the same. |
| — | Info | A file rewritten in place on the same inode (truncate then write) while a stream is in flight can serve a mix of old and new bytes; identity is checked at open. | Same as static `FileStream` and RE-5's whole reads; covered by the immutable-build deployment requirement. "Never served as other bytes" holds for replacement and truncation, not for in-place rewrites. |
| — | Info | With `generateEtags` off, HEAD of a file-backed body never reads the file, so it answers 200 for a file a GET would refuse (500). | Pre-existing (RE-5). |
| — | Info | A conditional or HEAD request for a streamed body whose ETag is not known yet can get a 503 (budget busy) where the default server answers 304/200. | The same semantics as RE-5's lazy whole reads; only before the first hash of each entry. |

## 3. Checked, nothing found

- **ETag hasher:** carry handling (a carried prefix is a valid partial
  sequence; the unreachable branch cannot be reached), overlong,
  surrogate and out-of-range sequences, a trailing incomplete sequence,
  4-byte characters as two UTF-16 units.
- **Budget accounting:** every store body reserved with a budget; nothing
  kept without a reservation; no body above the whole-read limit read
  whole (`Cached::streamed` gates both call sites); total reservations
  cannot exceed the budget; hashing holds one chunk; `open_stream`
  releases on failure; dropped futures and late `spawn_blocking` results
  release through ownership.
- **Locks:** `shed` takes only the LRU mutex and drops bodies outside it;
  no reservation is made under the LRU lock; semaphore releases never
  re-enter the budget; tokio's semaphore fairness keeps `try_acquire`
  after reclaim from overtaking waiters.
- **HTTP:** Content-Length equals the stream's exact size; short reads
  fail the body; growth is ignored; 304 is decided before any open; HEAD
  hashes but never opens; RSC (no ETag) never hashes; gzip of streams
  goes through `GzipBody`; Range is ignored for prerendered responses in
  both modes; Pages and 404 paths share the code.
- **Nested permit:** field drop order (slot and overdraft before the
  permit); retries keep the permit through the task-local; `disarm` sees
  only pool-internal slots; no await between the claim and the attach;
  isolate death, shutdown and the send-failure path; spawned tasks do not
  inherit the task-local and no server path spawns between dispatch and
  `render`; permits use `try_acquire` (no new waiting); Server Action
  redirects and forwarding unchanged except the longer hold; external
  clients cannot set the task-local or the internal extensions.
