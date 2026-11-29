# RE-5.1A: strict prerender native buffer budgeting

Branch `fix/re-5.1-engineering-closure`, from main `09f6c84` (RE-5,
PR #59, merged by the owner on 2026-11-28; main's post-merge CI run
46147037323 passed every job, including the three compatibility jobs).

Commits: `f5fc0fd` (streaming ETag), `c886f80` (streamed bodies, cache
reclaim), `dce7f12` (independent review fixes: shedding only bodies no
response holds, reclaim while waiting, single-flight hashing).

Everything here is opt-in, as before: it changes behaviour only with
both `--prerender-cache` and `--native-buffer-budget`. No default or
profile changed.

## 1. What was open

RE-5 left one documented exception (review F6): with a native buffer
budget, a file-backed prerendered body **larger than the whole budget**
was read into memory whole and unreserved. Two further problems were
found while closing it:

| # | Problem | Effect before |
|---|---|---|
| 1 | A body larger than the whole budget was read whole without a reservation | One request for a large page allocated its full size outside every limit |
| 2 | A body between the whole-read limit (¼ of the budget, at most 4 MiB) and the whole budget was reserved whole | One response could hold up to the entire budget; static files above that limit already streamed (RE-4.1), prerendered bodies did not |
| 3 | Kept cache entries hold reservations that only an insert evicts | A cache holding the whole budget made every uncached page, static file and proxy body wait `--native-buffer-wait` and get a 503, indefinitely (reproduced: §4, mutation check) |

## 2. Design

**Streamed bodies.** With a budget, a file-backed body above the
budget's whole-read limit is streamed, never read whole:

- **ETag.** Next's `generateETag` hashes the body as a JavaScript string
  (UTF-16 code units of the lossy UTF-8 decoding). `EtagHasher` computes
  it over chunks, decoding as `from_utf8_lossy` does; a sequence split
  between chunks is completed by the next chunk. The file is hashed one
  reserved chunk (`stream_chunk`, ≤ 64 KiB) at a time into one buffer.
  The result is kept, as before, so this happens once per entry (two
  concurrent first requests may both hash; each holds one chunk).
- **Body.** `FileStream` (RE-4.1's bounded file streaming) with a new
  buffer kind, `prerender_stream`: each chunk is reserved before it is
  read and owned by its `Bytes`; hyper polls for the next chunk only
  when it can write (backpressure). The first chunk is reserved before
  the response starts (a 503 with `Retry-After` if no room in
  `--native-buffer-wait`), later chunks wait up to 30 s, as for static
  files.
- **Identity.** The file is opened and its length, modification time,
  inode and ctime compared with startup, as for whole reads. A replaced
  file is refused (500) before any byte; a file truncated while it
  streams fails the body after the original bytes only (the client sees
  a short body against Content-Length, never other bytes). Growth is
  never sent (exactly the declared length is read).
- **Not kept** in the prerender cache, and no compression cache entry
  (gzip streams, see §3).

**Reclaimable cache.** `NativeBufferBudget` gained an optional
`Reclaim` hook, set by the server to the prerender store. When any
reservation (static file, streamed chunk, proxy body growth, prerender
read) finds no room, the budget asks the store to drop at least that
many bytes, least recently used first, and tries again before it waits;
while it waits (keeping its place in the queue) it asks again every
25 ms. The store drops only bodies **no response is sending**: kept
bodies are `Arc`'d and responses hold handles, so a body still being
sent is skipped (dropping it would free nothing, and its next request
would read and reserve it a second time; review M1). Shedding takes the
LRU lock; the dropped bodies are released outside it. A cache insert's own reservation uses the same
path, so a full cache now replaces its least recently used bodies
instead of refusing new ones.

**What is now true with a budget and `--prerender-cache`:** no
prerendered body is held whole above the whole-read limit, and every
byte of a file-backed prerendered body that the server holds (cached,
in flight, being hashed) is reserved. There is no exception any more.

**Not in the budget, by definition:** resident prerendered bodies of
the default mode (read once at startup; fixed memory, not per-request
buffers), the per-route index, gzip encoder state, hyper's own write
buffers, and JavaScript-side copies. The budget does not cover
allocations outside its scope (RE-4-NATIVE-BUFFER-BUDGETS).

**Kept:** the immutable-build deployment requirement (deploy a new
build to a new directory; a file changed in place is refused or fails,
never served as other bytes).

## 3. Behaviour preserved, and one framing difference

Byte-identical to the default server for HTML, RSC payloads, segment
prefetches, Pages Router static pages and the 404 page: status, every
header, ETag, Content-Length, 304 for `If-None-Match`, HEAD, RSC
redirects and segment selection.

**Gzip framing.** A streamed body is compressed frame by frame
(`GzipBody`), so its gzip response has no Content-Length (chunked). The
default server sends the compression cache's gzip copy, with a
Content-Length, for bodies up to the cache's 4 MiB entry limit. So:

- **Budget ≥ 16 MiB:** the whole-read limit is 4 MiB, so the bodies
  that stream are exactly those the default server also compresses per
  request: identical framing (tested).
- **Budget < 16 MiB:** gzip responses for bodies between a quarter of
  the budget and 4 MiB are chunked where the default server's had a
  Content-Length. The decoded bytes and every other header are the same.
  Next.js `next start` itself sends compressed responses chunked.
- **Compression cache entry limit raised above 4 MiB** (library option;
  not a CLI flag): the same difference at any budget, for streamed bodies
  below that limit (review, info).

## 4. Tests

New: `crates/nextrs-server/tests/prerender_budget.rs` (6 tests, normal
workspace tests, no fixture build), unit tests in `etag.rs` and
`prerender_store.rs`.

| Test | What it shows |
|---|---|
| `the_streaming_hasher_equals_the_whole_body_etag` | 2 000 random bodies mixing 1–4-byte characters, invalid, truncated, overlong and surrogate sequences; every single split point and random multi-way splits equal `generate_etag(from_utf8_lossy(body))` |
| `oversized_file_backed_prerenders_answer_exactly_as_resident_ones` | Every snapshot build (5) copied with every prerendered body enlarged above a 1 MiB budget's 256 KiB limit, a third above the whole budget: **1 434 comparisons** against the default server (GET, HEAD, gzip, RSC, segment prefetches, 404, If-None-Match; cold and warm; cache 0 and 64 MiB), 852 streamed bodies, peak reservation ≤ 1 MiB, nothing reserved afterwards, nothing kept |
| `at_a_16_mib_budget_streamed_answers_match_with_their_framing` | 5 MiB bodies at a 16 MiB budget: answers equal including Content-Length framing; 64 KiB bodies kept, holding their reservations until the cache goes |
| `concurrent_slow_and_cancelled_oversized_responses_stay_in_the_budget` | 24 concurrent HTML and RSC responses read slowly, 8 abandoned part way: 16 complete with exact bytes, peak reservation exactly the 1 MiB budget, all given back |
| `over_a_real_listener_slow_fast_and_departing_clients` | A real `serve` listener: a slow reader, 8 fast readers and one that hangs up after 300 KiB; exact bytes, within the budget, all given back |
| `a_full_prerender_cache_does_not_stall_uncached_pages` | 200 KiB bodies (kept) over a 1 MiB budget: 100 answers equal to the default server, `nextrs_native_buffer_reclaimed_bytes_total` > 0. **Mutation check:** with the reclaimer not installed, the first uncached page is a 503 `native-buffer-budget` |
| `a_streamed_prerender_changed_or_truncated_is_never_served_as_other_bytes` | Same-length replacement → 500 before any byte; truncation mid-stream → the body fails after the original bytes only |
| `a_body_larger_than_the_whole_budget_is_hashed_and_streamed_in_chunks` (unit) | A 3 MiB body ending inside a UTF-8 sequence: ETag equal to the whole-body one, the hashing buffer given back, at most two chunks reserved while streaming |
| `a_streamed_body_whose_file_changed_is_refused` (unit) | Hash and open both refuse a replaced file; nothing stays reserved |
| `a_full_cache_gives_its_room_to_other_buffers` (unit) | A static-file reservation is granted from the cache's LRU bodies; a body a response still sends is not shed, stays reserved, and can be shed once sent |
| `shedding_skips_bodies_in_flight_and_a_waiter_gets_them_once_sent` (unit, review M1) | Every kept body in flight: nothing shed, no room; a waiting reservation gets room within a second of two responses finishing; the bodies still in flight stay cached |

The RE-5 parity suite (`prerender_store.rs`, 2 391 comparisons) and
every native budget test still pass.

**Not covered by a test here:** bodies larger than 4 GiB (`usize`
conversion is checked; not exercised); a slow disk (F4, stripe locks)
— unchanged.

## 5. New metrics

- `nextrs_native_buffer_reserved_bytes_total{kind="prerender_stream"}`
  (and waits, refusals);
- `nextrs_native_buffer_reclaimed_bytes_total`;
- `nextrs_prerender_streams_total`, `nextrs_prerender_cache_shed_total`.

## 6. Cache occupancy, reservations and progress

| Situation | Before | Now |
|---|---|---|
| Cache holds the whole budget, uncached page requested | waits `--native-buffer-wait`, 503, every time | cache drops LRU bodies; served |
| Cache full, new body to keep | not kept (cache frozen with old bodies) | LRU replacement |
| All room held by responses in flight | waits, then 503 | unchanged: responses drain (backpressure, write timeout 30 s) |
| Streamed response, room held by others | — | first chunk: 503 after the wait; later chunks: wait ≤ 30 s, then the body fails (as RE-4.1 static streams) |
| Shedding while waiters queue | — | tokio's semaphore is fair: freed room goes to queued waiters first; a cache insert never overtakes them |

## 7. Remaining

- F4 (a slow read holds its stripe lock) and F7 (gzip clients of a
  whole-read body read the identity bytes before the compression cache
  is consulted): unchanged, low.
- In-place rewrites of a file (same inode) while it streams are not
  detected (identity is checked at open); the immutable-build
  requirement covers it (review, info).
- A cache hit in this opt-in mode allocates one small owner box (M1's
  fix); the default mode is unchanged.
- Under sustained budget pressure the cache gives up its contents first,
  by design: under pressure, caching yields to serving. The campaign
  measures how often (`nextrs_prerender_cache_shed_total`).
- Page-cache behaviour of cold reads in a cgroup: RE-7 (blocked).
