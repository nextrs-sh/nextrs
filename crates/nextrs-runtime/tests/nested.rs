//! Nested requests (Next.js fetching its own server for an admitted
//! request) when their parents hold every isolate slot: they take an
//! overdraft slot from a separate, bounded allowance instead of queueing
//! behind other parents until `queue_timeout` (RE-4.1D §3, fixed in RE-5).
//! External requests never get one; recursion stays bounded by the
//! internal-request permits; memory admission still records nested
//! requests and never gates them; nothing leaks on cancellation or
//! shutdown.

mod common;

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use common::*;
use futures_util::StreamExt;
use nextrs_runtime::{
    Executor, InternalBody, InternalDispatch, InternalRequest, InternalResponse, Limits,
    MemoryAdmission, MemoryProbe, MemoryReading, RenderRequest, ResponseEvent,
};

const MIB: u64 = 1024 * 1024;

/// Serves internal requests with the same executor, as the HTTP layer
/// does for a dynamic page.
#[derive(Default)]
struct Dispatch(OnceLock<Weak<Executor>>);

impl InternalDispatch for Dispatch {
    fn dispatch(
        &self,
        internal: InternalRequest,
    ) -> Pin<Box<dyn Future<Output = InternalResponse> + Send + 'static>> {
        let executor = self.0.get().and_then(Weak::upgrade);
        Box::pin(async move {
            let failed = |status: u16| InternalResponse {
                status,
                headers: Vec::new(),
                body: futures_util::stream::empty().boxed(),
            };
            let Some(executor) = executor else {
                return failed(503);
            };
            let mut child = request("nested.js", &[]);
            child.url = internal.path_and_query;
            child.headers = internal.headers;
            let Ok(mut events) = executor.render(child).await else {
                return failed(503);
            };
            let (status, headers) = match events.recv().await {
                Some(ResponseEvent::Head { status, headers }) => (status, headers),
                _ => return failed(502),
            };
            let body = futures_util::stream::unfold(events, |mut events| async move {
                match events.recv().await? {
                    ResponseEvent::Chunk(chunk) => Some((Ok(chunk), events)),
                    ResponseEvent::Error(error) => Some((Err(error), events)),
                    ResponseEvent::End | ResponseEvent::Head { .. } => None,
                }
            })
            .boxed();
            InternalResponse {
                status,
                headers,
                body,
            }
        })
    }
}

fn start(limits: Limits) -> Arc<Executor> {
    start_with(Limits {
        request_timeout: None,
        ..limits
    })
}

/// As [`start`], keeping `limits.request_timeout`.
fn start_with(limits: Limits) -> Arc<Executor> {
    let executor = executor(limits);
    let dispatch = Arc::new(Dispatch::default());
    let _ = dispatch.0.set(Arc::downgrade(&executor));
    executor.set_internal_dispatch(dispatch);
    executor
}

fn limits(isolates: usize, slots: usize) -> Limits {
    Limits {
        isolates,
        max_active_per_isolate: slots,
        queue_timeout: Duration::from_secs(3),
        ..small_limits()
    }
}

fn get(url: &str, headers: &[(&str, &str)]) -> RenderRequest {
    let mut request = request("nested.js", headers);
    request.url = url.to_owned();
    request
}

async fn report(executor: &Executor) -> (u64, u64) {
    let text = collect(executor, get("/report", &[])).await.text();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    (
        value["maxParents"].as_u64().unwrap(),
        value["maxChildren"].as_u64().unwrap(),
    )
}

fn active(executor: &Executor) -> usize {
    executor.metrics().executors.iter().map(|e| e.active).sum()
}

async fn idle(executor: &Executor) -> bool {
    eventually(Duration::from_secs(5), async || executor.is_idle()).await
}

/// Internal-request permits and overdraft slots held now.
fn held(executor: &Executor) -> (usize, usize) {
    let m = executor.metrics();
    (m.internal_requests_in_flight, m.nested_overdraft_in_use)
}

/// Every permit and overdraft slot is given back (RE-5.1B).
async fn released(executor: &Executor) -> bool {
    eventually(Duration::from_secs(10), async || held(executor) == (0, 0)).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_nested_request_does_not_wait_for_its_parents_slot() {
    // One isolate, one slot, held by the parent: before the fix the child
    // waited out the 3 s queue timeout and failed.
    let executor = start(limits(1, 1));
    let started = Instant::now();
    let reply = collect(&executor, get("/parent?children=1", &[])).await;
    let elapsed = started.elapsed();
    assert_eq!(reply.status, 200);
    assert_eq!(reply.text(), "200:child");
    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
    let metrics = executor.metrics();
    assert_eq!(metrics.nested_overdraft, 1);
    assert_eq!(metrics.rejected_queue_timeout, 0);
    assert!(idle(&executor).await);
    assert!(released(&executor).await, "{:?}", held(&executor));
    assert_eq!(active(&executor), 0);
    executor.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn external_requests_never_use_the_allowance() {
    // Two slots, eight parents at once, each with two slow children: the
    // parents run at most two at a time (the rest queue as before), every
    // child gets a slot, and every parent completes with its payload.
    let executor = start(Limits {
        queue_timeout: Duration::from_secs(20),
        ..limits(1, 2)
    });
    let started = Instant::now();
    let parents: Vec<_> = (0..8)
        .map(|_| {
            let executor = executor.clone();
            tokio::spawn(async move {
                collect(&executor, get("/parent?children=2", &[("x-delay", "100")])).await
            })
        })
        .collect();
    for parent in parents {
        let reply = parent.await.unwrap();
        assert_eq!(reply.status, 200);
        assert_eq!(reply.text(), "200:child,200:child");
    }
    let elapsed = started.elapsed();
    let (max_parents, max_children) = report(&executor).await;
    println!(
        "8 parents × 2 children, 2 slots: {elapsed:?}, max parents {max_parents}, max children {max_children}"
    );
    assert!(
        max_parents <= 2,
        "parents above the slot limit: {max_parents}"
    );
    assert!(max_children >= 2);
    let metrics = executor.metrics();
    assert_eq!(metrics.rejected_queue_timeout, 0);
    assert!(metrics.nested_overdraft >= 2);
    assert!(idle(&executor).await);
    assert_eq!(active(&executor), 0);
    executor.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn overdraft_is_bounded_per_isolate_and_recursion_ends() {
    // One slot: the parent holds it and its child takes the isolate's one
    // overdraft slot (at most `max_active_per_isolate` more). A grandchild
    // queues for a slot, as before RE-5, and fails at the queue timeout:
    // a self-fetching route 100 deep ends instead of growing.
    let executor = start(limits(1, 1));
    let reply = collect(&executor, get("/recurse?depth=1", &[])).await;
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(reply.text(), "1>bottom");
    let started = Instant::now();
    let reply = collect(&executor, get("/recurse?depth=100", &[])).await;
    let elapsed = started.elapsed();
    assert_ne!(reply.status, 200, "{}", reply.text());
    assert!(elapsed < Duration::from_secs(10), "{elapsed:?}");
    assert!(executor.metrics().rejected_queue_timeout >= 1);
    // With room for two levels of overdraft (two slots), depth 2 is fine.
    let executor2 = start(limits(1, 2));
    let reply = collect(&executor2, get("/recurse?depth=3", &[])).await;
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert!(idle(&executor).await && idle(&executor2).await);
    assert!(released(&executor).await && released(&executor2).await);
    assert_eq!(active(&executor), 0);
    executor.shutdown();
    executor2.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelled_parents_and_shutdown_leave_no_slot_behind() {
    let executor = start(limits(1, 1));
    // Clients gone while children run in overdraft slots.
    for _ in 0..4 {
        let stream = executor
            .render(get("/parent?children=3", &[("x-delay", "200")]))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(stream);
    }
    assert!(idle(&executor).await, "cancelled parents finished");
    assert_eq!(active(&executor), 0);
    assert!(released(&executor).await, "{:?}", held(&executor));
    // The ordinary limit still holds afterwards: one slot, so a second
    // external request waits for the first (no leaked overdraft count lets
    // it in, no leaked active count blocks it).
    let first = executor
        .render(get("/parent?children=1", &[("x-delay", "300")]))
        .await
        .unwrap();
    let second = executor.render(get("/parent?children=1", &[]));
    let (first, second) = tokio::join!(drain(first), async { drain(second.await.unwrap()).await });
    assert_eq!(first.text(), "200:child");
    assert_eq!(second.text(), "200:child");
    // Shutdown with a parent in flight, its child in the isolate's one
    // overdraft slot: both finish. (A second concurrent child would queue
    // and, shutdown having begun, be refused: the allowance is one slot per
    // ordinary slot.)
    let running = executor
        .render(get("/parent?children=1", &[("x-delay", "200")]))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let shutdown = {
        let executor = executor.clone();
        tokio::task::spawn_blocking(move || executor.shutdown())
    };
    let reply = drain(running).await;
    shutdown.await.unwrap();
    assert!(reply.ended, "{reply:?}");
    assert_eq!(reply.text(), "200:child");
    assert_eq!(held(&executor), (0, 0), "nothing held after shutdown");
}

/// A memory probe fixed at `usage` of a 1000 MiB limit.
struct Probe(Mutex<u64>);

impl MemoryProbe for Probe {
    fn read(&self, _full: bool) -> Option<MemoryReading> {
        Some(MemoryReading {
            limit: Some(1000 * MIB),
            usage: *self.0.lock().unwrap() * MIB,
            inactive_file: Some(0),
        })
    }

    fn describe(&self) -> String {
        "test probe".into()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn at_critical_memory_children_are_recorded_and_never_gated() {
    // 99 % used: a parent is admitted only by the progress rule, its
    // children take overdraft slots without being refused, their estimates
    // are commitments while they run, and every commitment ends.
    let probe = Arc::new(Probe(Mutex::new(990)));
    let executor = start(Limits {
        memory_admission: Some(MemoryAdmission {
            sample_interval: Duration::ZERO,
            stat_interval: Duration::ZERO,
            cooldown: Duration::ZERO,
            probe: Some(probe.clone()),
            ..MemoryAdmission::default()
        }),
        ..limits(1, 1)
    });
    let reply = collect(&executor, get("/parent?children=3", &[("x-delay", "100")])).await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.text(), "200:child,200:child,200:child");
    let metrics = executor.metrics();
    assert_eq!(metrics.rejected_memory_pressure, 0);
    assert_eq!(metrics.nested_overdraft, 3);
    let settled = eventually(Duration::from_secs(5), async || {
        executor
            .metrics()
            .admission
            .is_some_and(|a| a.commitments == 0)
    })
    .await;
    assert!(
        settled,
        "{:?}",
        executor.metrics().admission.map(|a| a.commitments)
    );
    assert!(released(&executor).await, "{:?}", held(&executor));
    executor.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_abandoned_fetch_keeps_its_permit_until_its_render_ends() {
    // RE-5 review F2. Two isolates: the parent runs on one, its child on
    // the other, which holds its CPU for 300 ms (so it cannot process the
    // cancellation). The parent aborts the fetch after 50 ms and answers.
    // Before RE-5.1B the aborted fetch task gave the permit back at once
    // while the child still held its slot: the permits said there was room
    // the slots did not have. Now the permit is the slot's too.
    let executor = start(limits(2, 1));
    let reply = collect(
        &executor,
        get("/abandon?children=1&after=50", &[("x-busy", "300")]),
    )
    .await;
    assert_eq!(reply.text(), "abandon:ok=0,failed=1");
    let busy = executor.metrics().executors[1].active;
    assert_eq!(busy, 1, "the child still holds its slot");
    assert_eq!(
        held(&executor).0,
        1,
        "the running child keeps its internal-request permit"
    );
    // Released once the child ends: exactly once (the counts go to zero,
    // not below, and the limits still hold afterwards).
    assert!(released(&executor).await, "{:?}", held(&executor));
    assert!(idle(&executor).await);
    let reply = collect(&executor, get("/parent?children=1", &[])).await;
    assert_eq!(reply.text(), "200:child");
    assert!(released(&executor).await);
    assert!(idle(&executor).await);
    assert_eq!(active(&executor), 0);
    executor.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_permit_is_never_given_back_before_the_slot() {
    // The invariant behind F2, sampled while parents abandon children in
    // overdraft slots (one isolate, one slot) and in ordinary slots (two
    // isolates): nested slots in use never exceed permits in use.
    for (isolates, slots) in [(1, 1), (2, 1), (2, 2)] {
        let executor = start(limits(isolates, slots));
        let watcher = {
            let executor = executor.clone();
            tokio::spawn(async move {
                let mut samples = 0u64;
                let deadline = Instant::now() + Duration::from_millis(1500);
                while Instant::now() < deadline {
                    let (in_flight, overdraft) = held(&executor);
                    assert!(
                        overdraft <= in_flight,
                        "{overdraft} overdraft slots, {in_flight} permits"
                    );
                    samples += 1;
                    tokio::task::yield_now().await;
                }
                samples
            })
        };
        let parents: Vec<_> = (0..6)
            .map(|i| {
                let executor = executor.clone();
                tokio::spawn(async move {
                    let delay = if i % 2 == 0 { "200" } else { "0" };
                    collect(
                        &executor,
                        get(
                            &format!("/abandon?children=2&after={}", 20 + i * 10),
                            &[("x-delay", delay), ("x-busy", "40")],
                        ),
                    )
                    .await
                })
            })
            .collect();
        for parent in parents {
            let reply = parent.await.unwrap();
            assert!(reply.text().starts_with("abandon:"), "{}", reply.text());
        }
        let samples = watcher.await.unwrap();
        assert!(samples > 100, "{samples}");
        assert!(released(&executor).await, "{:?}", held(&executor));
        assert!(idle(&executor).await);
        executor.shutdown();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn beyond_the_internal_request_bound_fetches_fail_at_once() {
    // One isolate with 64 slots: a parent fetches 70 slow children. The
    // permits bound them at MAX_INTERNAL_REQUESTS (64): those run (63 in
    // ordinary slots, one in overdraft), the other 6 fail at once, not
    // after the queue timeout.
    let executor = start(Limits {
        queue_timeout: Duration::from_secs(20),
        ..limits(1, 64)
    });
    let started = Instant::now();
    let reply = collect(
        &executor,
        get("/settled?children=70", &[("x-delay", "300")]),
    )
    .await;
    let elapsed = started.elapsed();
    assert_eq!(reply.text(), "settled:ok=64,failed=6");
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    let metrics = executor.metrics();
    assert_eq!(metrics.rejected_queue_timeout, 0);
    assert!(metrics.nested_overdraft <= 1);
    assert!(released(&executor).await, "{:?}", held(&executor));
    // Abandoned children are cancelled and give everything back: the next
    // internal request runs.
    let reply = collect(
        &executor,
        get("/abandon?children=64&after=50", &[("x-delay", "1000")]),
    )
    .await;
    assert_eq!(reply.text(), "abandon:ok=0,failed=64");
    assert!(released(&executor).await, "{:?}", held(&executor));
    let reply = collect(&executor, get("/settled?children=1", &[])).await;
    assert_eq!(reply.text(), "settled:ok=1,failed=0");
    assert!(released(&executor).await);
    assert!(idle(&executor).await);
    executor.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_timed_out_child_gives_its_slot_and_permit_back() {
    // request_timeout 400 ms: parent and child both time out; the child's
    // slot and permit go with its timeout, not with its fetch.
    let executor = start_with(Limits {
        request_timeout: Some(Duration::from_millis(400)),
        ..limits(1, 1)
    });
    let reply = collect(&executor, get("/parent?children=1", &[("x-delay", "5000")])).await;
    assert_ne!(reply.text(), "200:child");
    let started = Instant::now();
    assert!(released(&executor).await, "{:?}", held(&executor));
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(executor.metrics().request_timeouts >= 1);
    assert!(idle(&executor).await);
    executor.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replaced_isolate_gives_its_childrens_permits_back() {
    // Two isolates: the parent runs on one, its (abandoned) child on the
    // other, where it stalls the event loop; the CPU watchdog (500 ms)
    // replaces that isolate, and with it go the child's slot and permit.
    let executor = start(limits(2, 1));
    let reply = collect(
        &executor,
        get("/abandon?children=1&after=50", &[("x-spin", "1")]),
    )
    .await;
    assert_eq!(reply.text(), "abandon:ok=0,failed=1");
    assert_eq!(held(&executor).0, 1, "the spinning child holds its permit");
    assert!(released(&executor).await, "{:?}", held(&executor));
    let restarted = eventually(Duration::from_secs(10), async || {
        executor.metrics().executors.iter().any(|e| e.restarts > 0)
    })
    .await;
    assert!(restarted);
    assert!(idle(&executor).await);
    executor.shutdown();
}

/// `process.env.__NEXT_PRIVATE_ORIGIN` (set from the listening address, as
/// next start sets it) is the server itself: Next fetches a redirecting
/// Server Action's target from it with its internal marker, and that fetch
/// is served in-process. Another origin is an ordinary (here denied)
/// fetch.
#[tokio::test]
async fn private_origin_is_served_in_process() {
    let mut config = config(Limits {
        request_timeout: None,
        ..limits(1, 4)
    });
    config.env.insert(
        "__NEXT_PRIVATE_ORIGIN".to_owned(),
        "http://127.0.0.1:5999".to_owned(),
    );
    let executor = Executor::start(config).expect("executor starts");
    let dispatch = Arc::new(Dispatch::default());
    let _ = dispatch.0.set(Arc::downgrade(&executor));
    executor.set_internal_dispatch(dispatch);

    let own = collect(
        &executor,
        get("/own-origin?origin=http://127.0.0.1:5999", &[]),
    )
    .await;
    assert_eq!(own.status, 200, "{}", own.text());
    assert_eq!(own.text(), "200:child");

    let other = collect(
        &executor,
        get("/own-origin?origin=http://127.0.0.1:6000", &[]),
    )
    .await;
    assert_eq!(other.status, 502, "{}", other.text());
    assert!(other.text().starts_with("failed:"), "{}", other.text());
}

/// Hands every internal request's body to its own reader task, as the HTTP
/// layer hands it to the request it starts (which keeps reading even if the
/// fetch that sent it is given up), and records how the body ended:
/// `complete:<bytes>` or `abandoned:<bytes>` (it failed).
#[derive(Default)]
struct Sink(Arc<Mutex<Vec<String>>>);

impl InternalDispatch for Sink {
    fn dispatch(
        &self,
        internal: InternalRequest,
    ) -> Pin<Box<dyn Future<Output = InternalResponse> + Send + 'static>> {
        let record = self.0.clone();
        let reader = tokio::spawn(async move {
            let mut seen = Vec::new();
            let mut outcome = "complete";
            if let InternalBody::Stream(mut upload) = internal.body {
                while let Some(chunk) = upload.next().await {
                    match chunk {
                        Ok(chunk) => seen.extend_from_slice(&chunk),
                        Err(_) => {
                            outcome = "abandoned";
                            break;
                        }
                    }
                }
            }
            record
                .lock()
                .unwrap()
                .push(format!("{outcome}:{}", String::from_utf8_lossy(&seen)));
        });
        Box::pin(async move {
            let _ = reader.await;
            InternalResponse {
                status: 200,
                headers: Vec::new(),
                body: futures_util::stream::once(async { Ok(bytes::Bytes::from_static(b"sunk")) })
                    .boxed(),
            }
        })
    }
}

/// A streamed body Next sends to its own server (a forwarded Server Action
/// re-POSTs the client's upload) reaches the in-process handler complete
/// only when JavaScript ended it. If its source fails mid-upload, the
/// handler sees a failed body, never a truncated one that looks whole (the
/// guarantee outbound uploads already had).
#[tokio::test(flavor = "multi_thread")]
async fn an_abandoned_internal_upload_never_arrives_complete() {
    let executor = executor(limits(1, 4));
    let sink = Arc::new(Sink::default());
    executor.set_internal_dispatch(sink.clone());
    for fail in ["0", "1", "0", "1"] {
        let reply = collect(&executor, get(&format!("/upload?fail={fail}"), &[])).await;
        assert_eq!(reply.status, 200, "{}", reply.text());
    }
    // The readers of abandoned bodies finish after their fetches failed.
    assert!(
        eventually(Duration::from_secs(5), async || sink
            .0
            .lock()
            .unwrap()
            .len()
            == 4)
        .await,
        "{:?}",
        sink.0.lock().unwrap()
    );
    // Each reader records when its body ends: the order across requests is
    // not part of the guarantee.
    let mut seen = sink.0.lock().unwrap().clone();
    seen.sort();
    assert_eq!(
        seen,
        [
            "abandoned:hello ",
            "abandoned:hello ",
            "complete:hello world",
            "complete:hello world"
        ],
        "{seen:?}"
    );
}
