//! Resource lifecycle and failure containment (RC6-05): cancelled requests
//! whose JavaScript keeps running, requests whose client left before an
//! isolate took them, isolates blocked in native code, and the PBKDF2 work
//! limit.

mod common;

use std::time::{Duration, Instant};

use common::*;
use nextrs_runtime::Limits;

fn abandoned(executor: &nextrs_runtime::Executor) -> usize {
    executor
        .metrics()
        .executors
        .iter()
        .map(|e| e.abandoned)
        .sum()
}

/// A cancelled request's handler that keeps running gives its slot back
/// but counts against its isolate until it settles: live and abandoned
/// requests together stay within twice `--max-concurrent` (RES-03).
#[tokio::test(flavor = "multi_thread")]
async fn abandoned_work_counts_against_its_isolate_until_it_settles() {
    let executor = executor(Limits {
        max_active_per_isolate: 1,
        request_timeout: None,
        queue_timeout: Duration::from_secs(5),
        ..small_limits()
    });
    // Two handlers that settle 600 ms after they start, whatever happens to
    // their responses; both clients leave at once.
    let started = Instant::now();
    for _ in 0..2 {
        let stream = executor
            .render(request(
                "faults.js",
                &[("x-mode", "slow"), ("x-delay", "600")],
            ))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        drop(stream);
        assert!(
            eventually(Duration::from_secs(1), async || executor.metrics().active()
                == 0)
            .await,
            "the slot itself comes back at once"
        );
    }
    assert_eq!(abandoned(&executor), 2);
    assert_eq!(executor.metrics().requests_abandoned, 2);
    // At twice the limit: the next request waits for the work to settle.
    let response = collect(&executor, request("faults.js", &[])).await;
    assert_eq!(response.text(), "ok");
    assert!(
        started.elapsed() >= Duration::from_millis(550),
        "admitted only once some work settled: {:?}",
        started.elapsed()
    );
    assert!(executor.metrics().abandoned_skips > 0);
    assert!(eventually(Duration::from_secs(1), async || abandoned(&executor) == 0).await);
    assert_eq!(executor.metrics().abandoned_expired, 0);
}

/// One abandoned request under the limit does not hold the isolate back.
#[tokio::test(flavor = "multi_thread")]
async fn abandoned_work_below_the_bound_does_not_block() {
    let executor = executor(Limits {
        max_active_per_isolate: 1,
        request_timeout: None,
        ..small_limits()
    });
    let stream = executor
        .render(request("faults.js", &[("x-mode", "never")]))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    drop(stream);
    assert!(eventually(Duration::from_secs(1), async || abandoned(&executor) == 1).await);
    let started = Instant::now();
    assert_eq!(
        collect(&executor, request("faults.js", &[])).await.text(),
        "ok"
    );
    assert!(started.elapsed() < Duration::from_millis(500));
    assert_eq!(executor.metrics().abandoned_skips, 0);
}

/// Work already settled when its request is cancelled takes no allowance:
/// the handler resolved at res.end() while its chunks were still queued,
/// then the client left.
#[tokio::test(flavor = "multi_thread")]
async fn settled_work_is_not_counted_when_cancelled_late() {
    let executor = executor(Limits {
        request_timeout: None,
        ..small_limits()
    });
    let mut stream = executor
        .render(request(
            "flood.js",
            &[
                ("x-id", "late"),
                ("x-total", "4194304"),
                ("x-chunk", "65536"),
                ("x-ignore-backpressure", "1"),
                ("x-resolve-on-end", "1"),
            ],
        ))
        .await
        .unwrap();
    let _head = stream.recv().await;
    let _first = stream.recv().await;
    drop(stream);
    assert!(
        eventually(Duration::from_secs(1), async || executor.metrics().active()
            == 0)
        .await
    );
    assert_eq!(executor.metrics().requests_abandoned, 0);
    assert_eq!(abandoned(&executor), 0);
}

/// Work that never settles counts until its grace (the request deadline
/// again) passes, then is counted as expired and no longer holds the
/// isolate: capacity is never lost for good.
#[tokio::test(flavor = "multi_thread")]
async fn abandoned_work_that_never_settles_expires() {
    let executor = executor(Limits {
        max_active_per_isolate: 1,
        request_timeout: Some(Duration::from_millis(200)),
        ..small_limits()
    });
    let response = collect(&executor, request("faults.js", &[("x-mode", "never")])).await;
    assert_eq!(response.status, 504);
    // The slot comes back just after the 504 is sent; the work stays counted.
    assert!(
        eventually(Duration::from_secs(1), async || executor.metrics().active()
            == 0
            && executor.metrics().requests_abandoned == 1)
        .await
    );
    assert!(eventually(Duration::from_secs(2), async || abandoned(&executor) == 0).await);
    assert_eq!(executor.metrics().requests_abandoned, 1);
    assert_eq!(executor.metrics().abandoned_expired, 1);
    // The isolate serves again.
    assert_eq!(
        collect(&executor, request("faults.js", &[])).await.text(),
        "ok"
    );
}

/// Completed requests are never counted as abandoned.
#[tokio::test(flavor = "multi_thread")]
async fn completed_requests_are_not_abandoned() {
    let executor = executor(small_limits());
    for _ in 0..5 {
        assert_eq!(
            collect(&executor, request("faults.js", &[])).await.text(),
            "ok"
        );
    }
    assert_eq!(executor.metrics().requests_abandoned, 0);
    assert_eq!(abandoned(&executor), 0);
}

/// A request queued in an isolate's inbox behind a long turn, whose client
/// then left, is dropped when the isolate gets to it: never rendered for
/// nobody, and its slot comes back.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_whose_client_left_before_the_isolate_took_it_never_runs() {
    let executor = executor(Limits {
        max_active_per_isolate: 4,
        request_timeout: None,
        ..small_limits()
    });
    // Busy on the CPU for 300 ms (below the 500 ms watchdog).
    let blocker = executor
        .render(request(
            "faults.js",
            &[("x-mode", "spin"), ("x-delay", "300")],
        ))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let queued = executor
        .render(request("flood.js", &[("x-id", "left-early")]))
        .await
        .unwrap();
    drop(queued);
    drain(blocker).await;
    assert!(
        eventually(Duration::from_secs(1), async || executor.metrics().active()
            == 0)
        .await
    );
    let report = collect(
        &executor,
        request("flood-progress.js", &[("x-id", "left-early")]),
    )
    .await;
    assert_eq!(report.text(), "null", "the handler never ran");
    assert_eq!(executor.metrics().requests_skipped_closed, 1);
}

/// An isolate blocked in native code (where termination cannot reach) is
/// replaced once the wedge timeout passes, and its thread is left to end
/// on its own; shutdown does not wait for it (RES-06).
#[tokio::test(flavor = "multi_thread")]
async fn an_isolate_blocked_in_native_code_is_replaced() {
    let executor = executor(Limits {
        stall_timeout: Some(Duration::from_millis(100)),
        wedge_timeout: Duration::from_millis(300),
        request_timeout: None,
        ..small_limits()
    });
    let before = collect(&executor, request("faults.js", &[("x-mode", "whoami")])).await;
    let started = Instant::now();
    // Blocked 4 s in Rust: the watchdog terminates it at 6 × 100 ms of wall
    // time, the termination cannot take effect, and 300 ms later the slot
    // is replaced.
    let blocked = executor
        .render(request(
            "faults.js",
            &[("x-mode", "block-native"), ("x-delay", "4000")],
        ))
        .await
        .unwrap();
    // Its response ends only when the blocked thread does: not awaited.
    let blocked = tokio::spawn(drain(blocked));
    assert!(
        eventually(Duration::from_secs(3), async || executor
            .metrics()
            .isolates_wedged
            == 1)
        .await,
        "reported as wedged"
    );
    let after = collect(&executor, request("faults.js", &[("x-mode", "whoami")])).await;
    let isolate = |text: String| text.split(':').next().unwrap_or_default().to_owned();
    assert_ne!(
        isolate(after.text()),
        isolate(before.text()),
        "a new isolate serves"
    );
    assert!(
        started.elapsed() < Duration::from_millis(3500),
        "replaced before the blocked thread ended: {:?}",
        started.elapsed()
    );
    // Shutdown does not wait for the thread still blocked.
    let stopping = Instant::now();
    executor.shutdown();
    assert!(
        stopping.elapsed() < Duration::from_secs(3),
        "{:?}",
        stopping.elapsed()
    );
    // The blocked request never completed normally.
    let response = blocked.await.unwrap();
    assert!(
        !response.text().contains("unblocked"),
        "{}",
        response.text()
    );
}

/// PBKDF2 runs on the isolate's thread, beyond the watchdog's reach: one
/// call's work is limited, and the refusal is immediate (RC6-05). Next.js's
/// own use (100 000 × 1 block of SHA-512) is far below the limit.
///
/// The stall watchdog is not under test here. In an unoptimized build on a
/// slow runner, Next.js's own 100 000 iterations can take longer than
/// `small_limits()`'s 500 ms stall timeout, and the watchdog then ends the
/// request; the default timeout (10 s) leaves this test to the limit.
#[tokio::test(flavor = "multi_thread")]
async fn pbkdf2_work_is_limited_per_call() {
    let executor = executor(Limits {
        stall_timeout: Limits::default().stall_timeout,
        ..small_limits()
    });
    let call = async |headers: &[(&str, &str)]| {
        let text = collect(&executor, request("crypto-limits.js", headers))
            .await
            .text();
        serde_json::from_str::<serde_json::Value>(&text).unwrap()
    };
    let next = call(&[
        ("x-iterations", "100000"),
        ("x-keylen", "64"),
        ("x-digest", "sha512"),
    ])
    .await;
    assert_eq!(next["ok"], 64, "{next}");
    let huge = call(&[("x-iterations", "2147483647")]).await;
    assert_eq!(huge["code"], "ERR_NEXTRS_CRYPTO_LIMIT", "{huge}");
    assert_eq!(huge["name"], "RangeError");
    assert!(huge["ms"].as_u64().unwrap() < 100, "{huge}");
    // The limit counts output blocks: 2^22 + 1 iterations of two blocks.
    let blocks = call(&[("x-iterations", "4194305"), ("x-keylen", "64")]).await;
    assert_eq!(blocks["code"], "ERR_NEXTRS_CRYPTO_LIMIT", "{blocks}");
    // Web Crypto's deriveBits is limited the same way.
    let subtle = call(&[("x-api", "subtle"), ("x-iterations", "2147483647")]).await;
    assert_eq!(subtle["name"], "OperationError", "{subtle}");
    assert!(
        subtle["message"].as_str().unwrap().contains("limit"),
        "{subtle}"
    );
}

/// A response chunk above 1 MiB reaches the host in pieces of at most
/// 1 MiB (views of the same bytes): one `res.write(hugeBody)` no longer
/// holds a native copy of all of it at once. The bytes are unchanged.
#[tokio::test(flavor = "multi_thread")]
async fn large_response_chunks_reach_the_host_in_bounded_pieces() {
    let executor = executor(small_limits());
    let total = 3 * 1024 * 1024 + 5;
    let response = collect(
        &executor,
        request(
            "flood.js",
            &[
                ("x-id", "large"),
                ("x-total", &total.to_string()),
                ("x-chunk", &total.to_string()),
            ],
        ),
    )
    .await;
    assert!(response.ended);
    assert_eq!(response.body.len(), total);
    // flood.js fills chunk 0 with 0 after its u32 index.
    assert_eq!(&response.body[..4], &[0, 0, 0, 0]);
    assert!(response.body[4..].iter().all(|b| *b == 0));
    assert_eq!(response.chunks, 4, "three 1 MiB pieces and the rest");
}
