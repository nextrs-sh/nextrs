//! Several isolates: dispatch, isolation across isolates, saturation, and
//! one isolate failing while the others keep serving.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use common::*;
use nextrs_runtime::{Executor, Limits, RenderError};

fn pool(isolates: usize) -> Arc<Executor> {
    executor(Limits {
        isolates,
        ..small_limits()
    })
}

fn isolate_of(whoami: &str) -> String {
    whoami.split(':').next().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_requests_spread_over_every_isolate() {
    let executor = pool(3);
    assert_eq!(executor.metrics().ready_executors(), 3);
    // Warm every isolate first (concurrent requests reach all three): a
    // cold isolate compiling its first handler counts as busy and is
    // skipped by dispatch, which on a loaded CI runner skewed the split.
    let warm: Vec<_> = (0..6)
        .map(|_| {
            let executor = executor.clone();
            tokio::spawn(async move {
                collect(
                    &executor,
                    request("faults.js", &[("x-mode", "whoami"), ("x-delay", "50")]),
                )
                .await
            })
        })
        .collect();
    for task in warm {
        task.await.unwrap();
    }
    // Then all 60 requests outstanding at once (each holds its slot for
    // 300 ms, far longer than dispatching them takes), so the split depends
    // on outstanding counts, not on how fast the runner completes them.
    let tasks: Vec<_> = (0..60)
        .map(|_| {
            let executor = executor.clone();
            tokio::spawn(async move {
                collect(
                    &executor,
                    request("faults.js", &[("x-mode", "whoami"), ("x-delay", "300")]),
                )
                .await
                .text()
            })
        })
        .collect();
    let mut per_isolate: BTreeMap<String, usize> = BTreeMap::new();
    for task in tasks {
        *per_isolate
            .entry(isolate_of(&task.await.unwrap()))
            .or_default() += 1;
    }
    assert_eq!(per_isolate.len(), 3, "{per_isolate:?}");
    // Least-outstanding dispatch keeps them close to even.
    assert!(per_isolate.values().all(|n| *n >= 15), "{per_isolate:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn async_context_stays_isolated_within_and_across_isolates() {
    let executor = pool(3);
    for round in 0..2 {
        let tasks: Vec<_> = (0..300)
            .map(|i| {
                let executor = executor.clone();
                tokio::spawn(async move {
                    let id = format!("p{round}-{i}");
                    let delay = ((i * 7919) % 23).to_string();
                    let response = collect(
                        &executor,
                        request("context.js", &[("x-id", &id), ("x-delay", &delay)]),
                    )
                    .await;
                    (id, response.text())
                })
            })
            .collect();
        for task in tasks {
            let (id, body) = task.await.unwrap();
            for line in body.lines() {
                if let Some((label, value)) = line.split_once('=') {
                    match label {
                        "outside-resource" | "exit" => assert_eq!(value, "undefined"),
                        _ => assert_eq!(value, id, "{id} saw another context: {line}"),
                    }
                }
            }
            assert!(body.contains(&format!("sync={id}")));
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn module_state_is_per_isolate() {
    let executor = pool(2);
    let mut isolates = BTreeSet::new();
    let tasks: Vec<_> = (0..20)
        .map(|_| {
            let executor = executor.clone();
            tokio::spawn(async move {
                collect(
                    &executor,
                    request("faults.js", &[("x-mode", "whoami"), ("x-delay", "20")]),
                )
                .await
                .text()
            })
        })
        .collect();
    for task in tasks {
        isolates.insert(isolate_of(&task.await.unwrap()));
    }
    assert_eq!(isolates.len(), 2, "each isolate has its own globalThis");
}

#[tokio::test(flavor = "multi_thread")]
async fn saturated_pools_queue_then_refuse() {
    let executor = executor(Limits {
        isolates: 2,
        max_active_per_isolate: 3,
        max_queued: 4,
        queue_timeout: Duration::from_millis(300),
        request_timeout: None,
        ..small_limits()
    });
    let mut held = Vec::new();
    for _ in 0..6 {
        held.push(
            executor
                .render(request("faults.js", &[("x-mode", "never")]))
                .await
                .unwrap(),
        );
    }
    let metrics = executor.metrics();
    assert_eq!(metrics.active(), 6);
    assert!(metrics.executors.iter().all(|e| e.active == 3));
    let queued: Vec<_> = (0..4)
        .map(|_| {
            let executor = executor.clone();
            // Each holds its slot longer than the queue timeout once served.
            tokio::spawn(async move {
                executor
                    .render(request(
                        "faults.js",
                        &[("x-mode", "slow"), ("x-delay", "600")],
                    ))
                    .await
                    .map(drain)
            })
        })
        .collect();
    assert!(
        eventually(Duration::from_secs(1), async || executor.metrics().queued
            == 4)
        .await
    );
    assert_eq!(
        executor
            .render(request("faults.js", &[]))
            .await
            .unwrap_err(),
        RenderError::Overloaded
    );
    // Freeing two slots serves the two oldest waiters.
    held.truncate(4);
    let mut served = 0;
    let mut timed_out = 0;
    for task in queued {
        match task.await.unwrap() {
            Ok(response) => {
                assert_eq!(response.await.text(), "slow done");
                served += 1;
            }
            Err(RenderError::QueueTimeout) => timed_out += 1,
            Err(other) => panic!("{other}"),
        }
    }
    assert_eq!((served, timed_out), (2, 2));
}

/// One isolate keeps failing; the other keeps answering. Requests to the
/// failing one fail or are re-queued, never hang, and the pool recovers.
#[tokio::test(flavor = "multi_thread")]
async fn a_failing_isolate_does_not_take_the_pool_down() {
    // An isolate holds at most `max_active_per_isolate` requests (dispatch
    // claims a slot before it sends; no nested requests here), so a failure
    // can fail at most that many. Small enough that the bound below means
    // something: with the default 128, one failure could legitimately take
    // most of the traffic, and the old `ok >= 100` threshold failed on a
    // loaded runner (77) without any defect (#76).
    const PER_ISOLATE: usize = 16;
    let executor = executor(Limits {
        isolates: 2,
        max_active_per_isolate: PER_ISOLATE,
        ..small_limits()
    });
    let traffic: Vec<_> = (0..200)
        .map(|i| {
            let executor = executor.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis((i % 50) * 4)).await;
                let id = format!("t{i}");
                let mode = if i % 40 == 0 { "uncaught" } else { "whoami" };
                match executor
                    .render(request("faults.js", &[("x-mode", mode), ("x-id", &id)]))
                    .await
                {
                    Ok(stream) => (mode, Some(drain(stream).await)),
                    // Every isolate the request was sent to had died before
                    // taking it (`render` tries each isolate once more after
                    // a failed hand-over): never delivered, a retry-safe 503
                    // (`executor-unavailable`) at the HTTP layer.
                    Err(RenderError::Unavailable) => (mode, None),
                    Err(error) => panic!("refused: {error}"),
                }
            })
        })
        .collect();
    // Every request completes one of four ways; none hangs (each task
    // is awaited). A request still in a failing isolate's inbox was never
    // delivered: the HTTP layer answers it with a retry-safe 503, and
    // with a 502 if JavaScript had received it. A request whose isolates
    // all died before taking it, more failures than there are isolates in
    // its short life (a replacement can take an `uncaught` request and die
    // within milliseconds), is refused as unavailable: also never
    // delivered, also a retry-safe 503. Seen under CPU contention (#76:
    // 4 runs in 80 with 12 busy loops on 6 cores).
    let (mut ok, mut failed_delivered, mut failed_undelivered, mut unavailable) = (0, 0, 0, 0);
    for task in traffic {
        let (mode, response) = task.await.unwrap();
        if mode != "whoami" {
            if response.is_none() {
                unavailable += 1;
            }
            continue;
        }
        match response.map(|r| (r.ended, r.delivered)) {
            Some((true, _)) => ok += 1,
            Some((false, true)) => failed_delivered += 1,
            Some((false, false)) => failed_undelivered += 1,
            None => unavailable += 1,
        }
    }
    assert!(
        eventually(Duration::from_secs(5), async || executor
            .metrics()
            .ready_executors()
            == 2)
        .await
    );
    // Which requests share a failing isolate depends on timing and machine
    // load; these hold on any schedule:
    let metrics = executor.metrics();
    let restarts: u64 = metrics.executors.iter().map(|e| e.restarts).sum();
    let uncaught: u64 = metrics
        .executors
        .iter()
        .flat_map(|e| e.failures.iter())
        .filter(|(name, _)| *name == "uncaught")
        .map(|(_, n)| n)
        .sum();
    // Every replacement is one of the injected failures (at most 5: one
    // whose request shared an isolate that was already failing never
    // throws), and nothing else failed.
    assert!((1..=5).contains(&restarts), "{metrics:?}");
    assert_eq!(
        restarts, uncaught,
        "an unexplained replacement: {metrics:?}"
    );
    // Refused as unavailable only after more isolate failures than
    // isolates, and exactly as the pool counted them.
    assert_eq!(
        metrics.rejected_unavailable, unavailable as u64,
        "{metrics:?}"
    );
    assert!(
        unavailable == 0 || restarts > 2,
        "{unavailable} unavailable with only {restarts} isolate failures"
    );
    // Each failure took down at most the requests its isolate held (or had
    // been chosen for: a refused request held a slot on each dead isolate).
    let whoami_unavailable = 195 - ok - failed_delivered - failed_undelivered;
    let failed = failed_delivered + failed_undelivered + whoami_unavailable;
    assert!(
        failed <= restarts as usize * PER_ISOLATE,
        "{failed} failed ({failed_delivered} in JavaScript, {failed_undelivered} \
         before delivery, {whoami_unavailable} unavailable) for {restarts} isolate \
         failures of at most {PER_ISOLATE} requests each; {ok} succeeded"
    );
    eprintln!(
        "{ok} ok, {failed_delivered} failed in JavaScript, {failed_undelivered} before \
         delivery, {unavailable} unavailable; {restarts} isolate failures"
    );
    // The pool serves again. Not "the next request succeeds": an
    // `uncaught` request throws from a timer after it answered, and under
    // load a ready isolate can accept a request before that timer runs and
    // then fail with it (the per-isolate blast radius).
    assert!(
        eventually(Duration::from_secs(5), async || whoami(&executor)
            .await
            .contains(':'))
        .await
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stalled_isolate_only_fails_its_own_requests() {
    let executor = pool(2);
    // One slow request per isolate, usually: dispatch prefers isolates
    // whose event loop answered recently, so under CPU contention (an idle
    // isolate's heartbeat lagging) two, or all three requests here, can
    // share one isolate. That is correct dispatch; this test used to assume
    // the placement and failed ([false, false]) when it differed. Each
    // response now names its isolate, and the invariant is checked as
    // stated: a request fails exactly when it shared the stalled isolate.
    let slow: Vec<_> = futures_util::future::join_all((0..2).map(|_| {
        executor.render(request(
            "faults.js",
            &[("x-mode", "slow-tagged"), ("x-delay", "1500")],
        ))
    }))
    .await
    .into_iter()
    .map(Result::unwrap)
    .collect();
    let looped = collect(
        &executor,
        request("faults.js", &[("x-mode", "loop-tagged")]),
    )
    .await;
    assert!(!looped.ended, "the loop cannot end: {looped:?}");
    let stalled = looped.text();
    let stalled = stalled.split(';').next().unwrap().to_owned();
    assert!(!stalled.is_empty(), "the loop named its isolate");
    let outcomes: Vec<(String, bool)> = futures_util::future::join_all(slow.into_iter().map(drain))
        .await
        .into_iter()
        .map(|r| (r.text().split(';').next().unwrap_or("").to_owned(), r.ended))
        .collect();
    for (isolate, ended) in &outcomes {
        assert_eq!(
            *ended,
            *isolate != stalled,
            "stalled isolate {stalled}: {outcomes:?}"
        );
    }
    assert!(
        eventually(Duration::from_secs(5), async || executor
            .metrics()
            .ready_executors()
            == 2)
        .await
    );
    let restarts: u64 = executor
        .metrics()
        .executors
        .iter()
        .map(|e| e.restarts)
        .sum();
    assert_eq!(restarts, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_stops_every_isolate() {
    let executor = pool(3);
    whoami(&executor).await;
    let stopper = {
        let executor = executor.clone();
        tokio::task::spawn_blocking(move || executor.shutdown())
    };
    stopper.await.unwrap();
    assert_eq!(executor.metrics().ready_executors(), 0);
    assert_eq!(
        executor
            .render(request("faults.js", &[]))
            .await
            .unwrap_err(),
        RenderError::ShuttingDown
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn metrics_report_heap_statistics_per_isolate() {
    let executor = pool(2);
    for i in 0..20 {
        collect(
            &executor,
            request("context.js", &[("x-id", &format!("h{i}"))]),
        )
        .await;
    }
    assert!(
        eventually(Duration::from_secs(3), async || executor
            .metrics()
            .executors
            .iter()
            .all(
                |e| e.heap_used_bytes > 0 && e.heap_total_bytes >= e.heap_used_bytes
            ))
        .await,
        "{:#?}",
        executor.metrics().executors
    );
    let text = executor.metrics().to_prometheus();
    assert!(text.contains("nextrs_executor_heap_used_bytes{slot=\"1\"}"));
    assert!(text.contains("# TYPE nextrs_executor_external_bytes gauge"));
}

/// While one isolate is busy on the CPU, new requests go to the others
/// instead of queueing behind it. Busy isolates are still used when no
/// other has capacity.
#[tokio::test(flavor = "multi_thread")]
async fn dispatch_avoids_an_isolate_busy_on_the_cpu() {
    let executor = executor(Limits {
        isolates: 2,
        stall_timeout: Some(Duration::from_secs(10)),
        ..small_limits()
    });
    let spinner = {
        let executor = executor.clone();
        tokio::spawn(async move {
            collect(
                &executor,
                request("faults.js", &[("x-mode", "spin"), ("x-delay", "1500")]),
            )
            .await
        })
    };
    // Let the spin start and the heartbeat go stale.
    tokio::time::sleep(Duration::from_millis(400)).await;
    let started = std::time::Instant::now();
    let responses = futures_util::future::join_all((0..40).map(|i| {
        let executor = executor.clone();
        async move {
            collect(
                &executor,
                request(
                    "faults.js",
                    &[("x-mode", "whoami"), ("x-id", &format!("d{i}"))],
                ),
            )
            .await
        }
    }))
    .await;
    assert!(
        started.elapsed() < Duration::from_millis(800),
        "requests waited behind the busy isolate ({:?})",
        started.elapsed()
    );
    let spun = spinner.await.unwrap();
    let busy_isolate = spun.text().split(':').next().unwrap().to_owned();
    for response in &responses {
        assert!(response.ended);
        assert_ne!(isolate_of(&response.text()), busy_isolate);
    }

    // A single busy isolate still gets work: deprioritized, not excluded.
    let single = executor_one_isolate();
    let spinner = {
        let single = single.clone();
        tokio::spawn(async move {
            collect(
                &single,
                request("faults.js", &[("x-mode", "spin"), ("x-delay", "600")]),
            )
            .await
        })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    let late = collect(&single, request("faults.js", &[("x-mode", "whoami")])).await;
    assert!(late.ended);
    assert!(spinner.await.unwrap().ended);
}

fn executor_one_isolate() -> Arc<Executor> {
    executor(Limits {
        stall_timeout: Some(Duration::from_secs(10)),
        ..small_limits()
    })
}
