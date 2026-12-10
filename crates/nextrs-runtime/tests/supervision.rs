//! Isolate failure and recovery. Each failure kind must take the isolate
//! out of service, fail its in-flight requests predictably, and bring a
//! fresh isolate (new heap, reloaded modules) back without a restart loop.
//! Ordinary handler exceptions must not restart anything.

mod common;

use std::time::{Duration, Instant};

use common::*;
use nextrs_runtime::{Executor, ExecutorError, FailureReason, Limits, RenderError};

fn failures(executor: &Executor, reason: FailureReason) -> u64 {
    executor.metrics().executors[0]
        .failures
        .iter()
        .find(|(name, _)| *name == reason.as_str())
        .map_or(0, |(_, n)| *n)
}

/// Fails the isolate with `mode`, then checks that it comes back as a
/// fresh isolate.
async fn fails_and_recovers(mode: &str, reason: FailureReason, limits: Limits) {
    let executor = executor(limits);
    let before = whoami(&executor).await;
    let failing = collect(&executor, request("faults.js", &[("x-mode", mode)])).await;
    assert!(
        !failing.ended || failing.status == 200,
        "{mode}: unexpected {failing:?}"
    );
    assert!(
        eventually(Duration::from_secs(5), async || failures(&executor, reason)
            == 1)
        .await,
        "{mode}: failure not recorded: {:?}",
        executor.metrics().executors
    );
    assert!(
        eventually(Duration::from_secs(5), async || executor
            .metrics()
            .ready_executors()
            == 1)
        .await,
        "{mode}: isolate not restarted"
    );
    let after = whoami(&executor).await;
    let (old_id, _) = before.split_once(':').unwrap();
    let (new_id, served) = after.split_once(':').unwrap();
    assert_ne!(old_id, new_id, "{mode}: same isolate after restart");
    assert_eq!(served, "1", "{mode}: module state survived the restart");
    let metrics = executor.metrics();
    assert_eq!(metrics.executors[0].restarts, 1);
    assert_eq!(metrics.executors[0].generation, 2);
    assert!(
        metrics.executors[0]
            .last_failure
            .as_deref()
            .is_some_and(|f| f.starts_with(reason.as_str())),
        "{:?}",
        metrics.executors[0].last_failure
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_uncaught_exception_restarts_the_isolate() {
    fails_and_recovers("uncaught", FailureReason::Uncaught, small_limits()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unhandled_rejection_restarts_the_isolate() {
    fails_and_recovers("rejection", FailureReason::Uncaught, small_limits()).await;
}

/// An isolate torn down while promises and timers created in node:vm
/// contexts are still pending: the replacement is clean (no crash when the
/// old contexts' rejections would have fired), and the new isolate runs vm
/// code again. Repeated, so that several generations are recycled. Before
/// the fix, disposing an isolate with live vm contexts read freed memory
/// (the `v8` crate's context annex) and aborted the process. (Not with an
/// unhandled rejection: vm-lifecycle.js listens for them, as Next does, so
/// they no longer replace the isolate once it is loaded.)
async fn pending_vm_work_survives(entry: &str, mode: &str, reason: FailureReason, limits: Limits) {
    let executor = executor(limits);
    for generation in 1..=3u64 {
        let pending = collect(
            &executor,
            request("vm-lifecycle.js", &[("x-mode", "pending")]),
        )
        .await;
        assert_eq!(pending.status, 200, "{mode}: {pending:?}");
        let failing = collect(&executor, request(entry, &[("x-mode", mode)])).await;
        assert!(
            !failing.ended || failing.status == 200,
            "{mode}: {failing:?}"
        );
        assert!(
            eventually(Duration::from_secs(10), async || executor
                .metrics()
                .executors[0]
                .generation
                == generation + 1
                && executor.metrics().ready_executors() == 1)
            .await,
            "{mode}: not replaced: {:?}",
            executor.metrics().executors
        );
        // Past the moment the old contexts' timers would have fired.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let again = collect(&executor, request("vm-lifecycle.js", &[])).await;
        assert_eq!(again.status, 200, "{mode}: {again:?}");
    }
    let metrics = executor.metrics();
    assert_eq!(
        metrics.executors[0].restarts, 3,
        "{mode}: {:?}",
        metrics.executors
    );
    assert_eq!(failures(&executor, reason), 3, "{mode}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_isolate_with_pending_vm_work_is_replaced_cleanly_after_an_exception() {
    pending_vm_work_survives(
        "faults.js",
        "uncaught",
        FailureReason::Uncaught,
        small_limits(),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_isolate_with_pending_vm_work_is_replaced_cleanly_after_a_stall() {
    pending_vm_work_survives("faults.js", "loop", FailureReason::CpuStall, small_limits()).await;
}

/// Terminated while the vm op is running a script (the op is on the stack
/// when V8 stops executing).
#[tokio::test(flavor = "multi_thread")]
async fn an_isolate_stalled_inside_a_vm_script_is_replaced_cleanly() {
    pending_vm_work_survives(
        "vm-lifecycle.js",
        "spin-in-vm",
        FailureReason::CpuStall,
        small_limits(),
    )
    .await;
}

/// The heap limit reached inside a vm context, with other contexts holding
/// pending work.
#[tokio::test(flavor = "multi_thread")]
async fn an_isolate_at_its_heap_limit_inside_a_vm_context_is_replaced_cleanly() {
    let limits = Limits {
        heap_limit_bytes: Some(64 * 1024 * 1024),
        stall_timeout: None,
        ..small_limits()
    };
    pending_vm_work_survives(
        "vm-lifecycle.js",
        "oom-in-vm",
        FailureReason::HeapLimit,
        limits,
    )
    .await;
}

/// A rejection left unhandled inside a vm context, with no listener in the
/// isolate: it is formatted from the vm context, ends the isolate as in
/// Node, and the isolate is replaced cleanly, three times over.
#[tokio::test(flavor = "multi_thread")]
async fn an_unhandled_vm_rejection_without_a_listener_replaces_the_isolate() {
    let executor = executor(small_limits());
    for generation in 1..=3u64 {
        let failing = collect(&executor, request("vm-unhandled.js", &[])).await;
        assert!(!failing.ended || failing.status == 200, "{failing:?}");
        assert!(
            eventually(Duration::from_secs(5), async || executor
                .metrics()
                .executors[0]
                .generation
                == generation + 1
                && executor.metrics().ready_executors() == 1)
            .await,
            "not replaced: {:?}",
            executor.metrics().executors
        );
        let after = whoami(&executor).await;
        assert!(after.contains(':'), "{after}");
    }
    assert_eq!(failures(&executor, FailureReason::Uncaught), 3);
}

/// Shutdown disposes every isolate while vm contexts still hold pending
/// promises and timers: the process must survive it (the test process
/// would abort otherwise).
#[tokio::test(flavor = "multi_thread")]
async fn shutdown_with_live_vm_contexts_is_clean() {
    let executor = executor(Limits {
        isolates: 2,
        ..small_limits()
    });
    for _ in 0..4 {
        let pending = collect(
            &executor,
            request("vm-lifecycle.js", &[("x-mode", "pending")]),
        )
        .await;
        assert_eq!(pending.status, 200, "{pending:?}");
    }
    executor.shutdown();
    assert!(
        eventually(Duration::from_secs(10), async || executor
            .metrics()
            .ready_executors()
            == 0)
        .await,
        "{:?}",
        executor.metrics().executors
    );
    drop(executor);
    // Past the moment the contexts' timers would have fired.
    tokio::time::sleep(Duration::from_millis(400)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cpu_bound_loop_is_terminated_and_replaced() {
    fails_and_recovers("loop", FailureReason::CpuStall, small_limits()).await;
}

/// A turn that blocks without using the CPU (a slow disk, page faults,
/// CPU throttling) for longer than the stall limit is not a runaway: the
/// isolate is kept and the request completes. Measured in Phase 3C, where
/// wall-clock stall detection killed all four isolates of a process whose
/// threads were blocked on a saturated disk.
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_blocked_off_the_cpu_is_not_a_stall() {
    // Stall limit 500 ms; blocked for 1.5 s (below the 6x wall backstop).
    let executor = executor(small_limits());
    let response = collect(
        &executor,
        request("faults.js", &[("x-mode", "block"), ("x-delay", "1500")]),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.text());
    assert!(response.text().ends_with(":blocked"), "{}", response.text());
    let metrics = executor.metrics();
    assert_eq!(metrics.executors[0].restarts, 0, "{:?}", metrics.executors);
}

/// A turn blocked for good is still ended, at 6 times the stall limit in
/// wall time.
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_blocked_for_good_is_terminated_at_the_wall_backstop() {
    let executor = executor(small_limits());
    let started = Instant::now();
    let _ = collect(
        &executor,
        request("faults.js", &[("x-mode", "block"), ("x-delay", "30000")]),
    )
    .await;
    assert!(
        eventually(Duration::from_secs(10), async || failures(
            &executor,
            FailureReason::CpuStall
        ) == 1)
        .await,
        "not terminated: {:?}",
        executor.metrics().executors
    );
    let elapsed = started.elapsed();
    assert!(
        // Not at the 500 ms limit (the turn uses no CPU), but by the 3 s
        // backstop, counted from the last heartbeat, which can precede the
        // turn by a little under load.
        elapsed >= Duration::from_secs(2) && elapsed < Duration::from_secs(15),
        "{elapsed:?}"
    );
}

/// RE-5F: the isolate proves it is not stuck by its own events (park,
/// unpark, turn start) instead of a 25 ms timer. A loop that starts after
/// the isolate has been idle, parked, is still a stall.
#[tokio::test(flavor = "multi_thread")]
async fn a_stall_that_starts_after_an_idle_period_is_terminated() {
    let executor = executor(small_limits());
    let before = whoami(&executor).await;
    // Idle long enough for the isolate thread to park many times over.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let started = Instant::now();
    let _ = collect(&executor, request("faults.js", &[("x-mode", "loop")])).await;
    assert!(
        eventually(Duration::from_secs(10), async || failures(
            &executor,
            FailureReason::CpuStall
        ) == 1)
        .await,
        "not terminated: {:?}",
        executor.metrics().executors
    );
    // 500 ms of CPU, then the supervisor's next check (50 ms).
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    assert_ne!(whoami(&executor).await, before, "replaced");
}

/// Many short turns are not one long one: 2 s of work in 2 ms slices,
/// each yielding to the event loop, with a 500 ms stall limit, completes
/// and keeps the isolate.
#[tokio::test(flavor = "multi_thread")]
async fn many_short_turns_are_not_a_stall() {
    let executor = executor(small_limits());
    let response = collect(
        &executor,
        request("faults.js", &[("x-mode", "yielding"), ("x-delay", "2000")]),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.text());
    assert!(response.text().contains(":yielded:"), "{}", response.text());
    assert_eq!(failures(&executor, FailureReason::CpuStall), 0);
    assert_eq!(executor.metrics().executors[0].restarts, 0);
}

/// Times the thread named `name` of this process was scheduled (each is a
/// wakeup), from /proc/self/task/*/schedstat; `None` without it.
#[cfg(target_os = "linux")]
fn scheduled(name: &str) -> Option<u64> {
    for task in std::fs::read_dir("/proc/self/task").ok()? {
        let dir = task.ok()?.path();
        let comm = std::fs::read_to_string(dir.join("comm")).unwrap_or_default();
        if comm.trim() == name {
            let stat = std::fs::read_to_string(dir.join("schedstat")).ok()?;
            return stat.split_whitespace().nth(2)?.parse().ok();
        }
    }
    None
}

/// RE-5F: an idle isolate thread is not woken by a timer (the old 25 ms
/// heartbeat woke it 40 times a second). In a child process, so that no
/// other test's isolates share the thread name.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn child_idle_isolate_wakeups() {
    if !is_child("idle-wakeups") {
        return;
    }
    let executor = executor(small_limits());
    whoami(&executor).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let a = scheduled("nextrs-v8-0").expect("the isolate thread");
    tokio::time::sleep(Duration::from_secs(2)).await;
    let b = scheduled("nextrs-v8-0").expect("the isolate thread");
    println!("WAKEUPS {}", b - a);
    executor.shutdown();
}

#[cfg(target_os = "linux")]
#[test]
fn an_idle_isolate_is_not_woken_by_its_watchdog() {
    let output = run_in_child("child_idle_isolate_wakeups", "idle-wakeups", &[]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let wakeups: u64 = stdout
        .lines()
        // libtest may print its "test … ..." prefix on the same line.
        .find_map(|l| l.split_once("WAKEUPS ").map(|(_, n)| n))
        .unwrap_or_else(|| panic!("no count: {stdout}"))
        .trim()
        .parse()
        .unwrap();
    // 2 s idle: 80 with a 25 ms heartbeat; now only V8's own delayed tasks
    // and the once-a-second heap sample when something else polls.
    assert!(wakeups < 20, "{wakeups} wakeups in 2 s idle");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_endless_microtask_chain_is_terminated_and_replaced() {
    fails_and_recovers("microtask-loop", FailureReason::CpuStall, small_limits()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn reaching_the_heap_limit_replaces_the_isolate_instead_of_aborting() {
    // Allocating up to the limit is one long CPU-bound turn (with GC
    // churn); under load it outlasted the 500 ms stall limit, and the
    // isolate was then (correctly) failed as a stall, not at its heap
    // limit. Only the heap limit is under test here.
    let limits = Limits {
        heap_limit_bytes: Some(64 * 1024 * 1024),
        stall_timeout: None,
        ..small_limits()
    };
    fails_and_recovers("oom", FailureReason::HeapLimit, limits).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_large_allocation_at_the_heap_limit_replaces_the_isolate_instead_of_aborting() {
    // V8 calls the near-limit callback once on its last-resort path and
    // retries the allocation once: the grant must fit a large object, or
    // V8 aborts the whole process (this test binary) instead.
    let limits = Limits {
        heap_limit_bytes: Some(64 * 1024 * 1024),
        stall_timeout: None,
        ..small_limits()
    };
    fails_and_recovers("oom-large", FailureReason::HeapLimit, limits).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_executor_thread_panic_is_recovered() {
    fails_and_recovers("panic", FailureReason::Panic, small_limits()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn handler_exceptions_do_not_restart_the_isolate() {
    let executor = executor(small_limits());
    let before = whoami(&executor).await;
    for mode in ["before-head", "after-head", "unsupported", "fetch"] {
        collect(&executor, request("errors.js", &[("x-mode", mode)])).await;
    }
    let after = whoami(&executor).await;
    assert_eq!(before.split(':').next(), after.split(':').next());
    assert_eq!(executor.metrics().executors[0].restarts, 0);
    assert_eq!(executor.metrics().handler_errors, 2);
}

/// Requests in the failing isolate end without `End`, and say they were
/// delivered (so the HTTP layer answers 502, not a retryable 503).
#[tokio::test(flavor = "multi_thread")]
async fn in_flight_requests_fail_with_their_isolate() {
    let executor = executor(small_limits());
    let mut in_flight = Vec::new();
    for _ in 0..5 {
        in_flight.push(
            executor
                .render(request(
                    "faults.js",
                    &[("x-mode", "slow"), ("x-delay", "5000")],
                ))
                .await
                .unwrap(),
        );
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    collect(&executor, request("faults.js", &[("x-mode", "loop")])).await;
    for stream in in_flight {
        assert!(stream.was_delivered());
        let response = drain(stream).await;
        assert!(!response.ended && response.error.is_none(), "{response:?}");
    }
    assert!(
        eventually(Duration::from_secs(5), async || executor
            .metrics()
            .ready_executors()
            == 1)
        .await
    );
    assert_eq!(
        collect(&executor, request("faults.js", &[])).await.text(),
        "ok"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn closed_response_channels_end_streams_without_completion() {
    let executor = executor(small_limits());
    let response = collect(
        &executor,
        request("faults.js", &[("x-mode", "drop-responses")]),
    )
    .await;
    assert_eq!(response.text(), "before");
    assert!(!response.ended && response.error.is_none());
    // The isolate itself is healthy and keeps serving.
    assert_eq!(
        collect(&executor, request("faults.js", &[])).await.text(),
        "ok"
    );
    assert_eq!(executor.metrics().executors[0].restarts, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn bootstrap_failure_fails_startup() {
    let mut config = config(small_limits());
    config.bootstrap = Some(fixture().join("dist/throwing-bootstrap.js"));
    match Executor::start(config) {
        Err(ExecutorError::Bootstrap(error)) => {
            assert!(error.contains("bootstrap exploded"), "{error}")
        }
        other => panic!("expected a bootstrap error, got {other:?}"),
    }
}

/// A bootstrap that runs longer than the stall limit is not a stall: it
/// has its own deadline (the Phase 1E finding: healthy bootstraps under
/// contention were killed by the 2-3 s stall limit).
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_bootstrap_is_not_judged_by_the_stall_limit() {
    let mut config = config(Limits {
        stall_timeout: Some(Duration::from_millis(300)),
        bootstrap_timeout: Some(Duration::from_secs(20)),
        ..small_limits()
    });
    config.bootstrap = Some(fixture().join("dist/slow-bootstrap.js"));
    config
        .env
        .insert("NEXTRS_TEST_BOOT_MS".into(), "1200".into());
    let executor = Executor::start(config).expect("a slow bootstrap starts");
    assert_eq!(
        collect(&executor, request("faults.js", &[])).await.text(),
        "ok"
    );
    assert_eq!(executor.metrics().executors[0].restarts, 0);
}

/// A bootstrap that never finishes fails startup at its deadline instead
/// of leaving the executor unavailable.
#[tokio::test(flavor = "multi_thread")]
async fn a_bootstrap_that_never_finishes_fails_at_its_deadline() {
    let mut config = config(Limits {
        bootstrap_timeout: Some(Duration::from_millis(800)),
        ..small_limits()
    });
    config.bootstrap = Some(fixture().join("dist/slow-bootstrap.js"));
    config.env.insert("NEXTRS_TEST_BOOT_MS".into(), "-1".into());
    let started = Instant::now();
    match Executor::start(config) {
        Err(ExecutorError::Bootstrap(error)) => {
            assert!(error.contains("did not finish its bootstrap"), "{error}")
        }
        other => panic!("expected a bootstrap deadline error, got {other:?}"),
    }
    assert!(started.elapsed() < Duration::from_secs(10));
}

/// The deadline can expire before the isolate exists (creating it is slow
/// on a cold machine): the termination must still reach the bootstrap once
/// it runs, instead of being lost and leaving it spinning forever.
#[tokio::test(flavor = "multi_thread")]
async fn a_bootstrap_deadline_that_expires_before_the_isolate_exists_still_applies() {
    let mut config = config(Limits {
        bootstrap_timeout: Some(Duration::from_millis(1)),
        ..small_limits()
    });
    config.bootstrap = Some(fixture().join("dist/slow-bootstrap.js"));
    config.env.insert("NEXTRS_TEST_BOOT_MS".into(), "-1".into());
    // Isolate creation outlasts the deadline and a watch interval or two.
    config
        .env
        .insert("NEXTRS_FAULT_ISOLATE_CREATE_MS".into(), "300".into());
    let started = Instant::now();
    let outcome = tokio::task::spawn_blocking(move || Executor::start(config));
    match tokio::time::timeout(Duration::from_secs(20), outcome).await {
        Ok(Ok(Err(ExecutorError::Bootstrap(error)))) => {
            assert!(error.contains("did not finish its bootstrap"), "{error}")
        }
        Ok(other) => panic!("expected a bootstrap deadline error, got {other:?}"),
        Err(_) => panic!("the spinning bootstrap was never terminated"),
    }
    assert!(started.elapsed() < Duration::from_secs(10));
}

/// Repeated failures back off exponentially (20, 40, 80, 160, 200 ms
/// here) instead of restarting in a tight loop.
#[tokio::test(flavor = "multi_thread")]
async fn repeated_failures_back_off() {
    let executor = executor(small_limits());
    let started = Instant::now();
    for round in 1..=5u64 {
        assert!(
            eventually(Duration::from_secs(5), async || executor
                .metrics()
                .ready_executors()
                == 1)
            .await,
            "round {round}: not ready"
        );
        collect(&executor, request("faults.js", &[("x-mode", "uncaught")])).await;
        assert!(
            eventually(Duration::from_secs(5), async || failures(
                &executor,
                FailureReason::Uncaught
            ) == round)
            .await
        );
    }
    assert!(
        eventually(Duration::from_secs(5), async || executor
            .metrics()
            .ready_executors()
            == 1)
        .await
    );
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(20 + 40 + 80 + 160),
        "restarts too fast: {elapsed:?}"
    );
    assert_eq!(executor.metrics().executors[0].restarts, 5);
}

/// While the only isolate restarts, requests wait in the queue and are
/// served by the new isolate.
#[tokio::test(flavor = "multi_thread")]
async fn requests_during_a_restart_wait_for_the_new_isolate() {
    let executor = executor(Limits {
        restart_backoff_initial: Duration::from_millis(300),
        ..small_limits()
    });
    collect(&executor, request("faults.js", &[("x-mode", "uncaught")])).await;
    assert!(
        eventually(Duration::from_secs(2), async || executor
            .metrics()
            .ready_executors()
            == 0)
        .await
    );
    let response = collect(&executor, request("faults.js", &[])).await;
    assert_eq!(response.text(), "ok");
    assert!(executor.metrics().queue_waits >= 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn graceful_shutdown_finishes_in_flight_requests() {
    let executor = executor(small_limits());
    let slow = executor
        .render(request(
            "faults.js",
            &[("x-mode", "slow"), ("x-delay", "300")],
        ))
        .await
        .unwrap();
    let stopper = {
        let executor = executor.clone();
        tokio::task::spawn_blocking(move || executor.shutdown())
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        executor
            .render(request("faults.js", &[]))
            .await
            .unwrap_err(),
        RenderError::ShuttingDown
    );
    let response = drain(slow).await;
    assert!(response.ended);
    assert_eq!(response.text(), "slow done");
    stopper.await.unwrap();
    assert_eq!(executor.metrics().executors[0].state, "restarting");
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_terminates_requests_that_outlive_the_grace_period() {
    let executor = executor(Limits {
        shutdown_grace: Duration::from_millis(200),
        request_timeout: None,
        ..small_limits()
    });
    let stuck = executor
        .render(request("faults.js", &[("x-mode", "never")]))
        .await
        .unwrap();
    let started = Instant::now();
    let stopper = {
        let executor = executor.clone();
        tokio::task::spawn_blocking(move || executor.shutdown())
    };
    let response = drain(stuck).await;
    assert!(!response.ended);
    stopper.await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    // A deliberate shutdown is not a failure.
    assert!(
        executor.metrics().executors[0]
            .failures
            .iter()
            .all(|(_, n)| *n == 0)
    );
}

fn allocator_trims(executor: &Executor) -> u64 {
    executor.metrics().allocator_trims_after_replacement
}

/// Fails the only isolate with an uncaught exception and waits for its
/// replacement to serve.
async fn replace_once(executor: &Executor) {
    collect(executor, request("faults.js", &[("x-mode", "uncaught")])).await;
    assert!(
        eventually(Duration::from_secs(5), async || executor
            .metrics()
            .executors[0]
            .restarts
            == 1
            && executor.metrics().ready_executors() == 1)
        .await,
        "isolate not replaced: {:?}",
        executor.metrics().executors
    );
    assert_eq!(
        collect(executor, request("faults.js", &[])).await.text(),
        "ok"
    );
}

/// Without `trim_after_replacement` (the default) the supervisor does not
/// trim the allocator when it replaces an isolate.
#[tokio::test(flavor = "multi_thread")]
async fn a_replacement_does_not_trim_the_allocator_by_default() {
    let executor = executor(small_limits());
    assert!(!executor.limits().trim_after_replacement);
    replace_once(&executor).await;
    assert_eq!(allocator_trims(&executor), 0);
}

/// With `trim_after_replacement`, one trim per replacement, after the
/// failed isolate's thread was joined and before the replacement starts.
#[tokio::test(flavor = "multi_thread")]
async fn a_replacement_trims_the_allocator_when_configured() {
    let executor = executor(Limits {
        trim_after_replacement: true,
        ..small_limits()
    });
    replace_once(&executor).await;
    assert_eq!(allocator_trims(&executor), 1);
    assert_eq!(failures(&executor, FailureReason::Uncaught), 1);
}

/// A failed bootstrap is never followed by a trim, even when configured:
/// only the runtime failure that preceded the bootstrap failures trims.
///
/// The bootstrap starts failing when the test creates a marker file, after
/// the first isolate has served a request: the sequence does not depend on
/// how long the first bootstrap takes.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_bootstrap_does_not_trim_the_allocator() {
    /// Removes the marker however the test ends.
    struct Marker(std::path::PathBuf);
    impl Drop for Marker {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    // Inside dist/: the isolate's only read root in these tests.
    let marker = Marker(fixture().join(format!(
        "dist/boot-fail-marker-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    )));
    let _ = std::fs::remove_file(&marker.0);
    let mut config = config(Limits {
        trim_after_replacement: true,
        ..small_limits()
    });
    config.bootstrap = Some(fixture().join("dist/switchable-bootstrap.js"));
    config.env.insert(
        "NEXTRS_TEST_BOOT_FAIL_MARKER".into(),
        marker.0.to_string_lossy().into_owned(),
    );
    let executor = Executor::start(config).expect("the first bootstrap succeeds");
    assert_eq!(
        collect(&executor, request("faults.js", &[])).await.text(),
        "ok"
    );
    // From here on, every replacement's bootstrap throws.
    std::fs::write(&marker.0, b"").expect("marker created");
    collect(&executor, request("faults.js", &[("x-mode", "uncaught")])).await;
    assert!(
        eventually(Duration::from_secs(10), async || failures(
            &executor,
            FailureReason::Bootstrap
        ) >= 2)
        .await,
        "no repeated bootstrap failure: {:?}",
        executor.metrics().executors
    );
    assert_eq!(failures(&executor, FailureReason::Uncaught), 1);
    assert_eq!(
        allocator_trims(&executor),
        1,
        "trimmed after a failed bootstrap"
    );
}
