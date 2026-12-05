//! Memory reclamation and heap sizing (RE-2/RE-3). A reclamation must reach
//! every ready isolate, must not restart one (module state survives), and
//! must leave the isolates serving; heap sizing from a memory amount must
//! change V8's limit the way Node.js's cgroup-based sizing does.

mod common;

use std::time::Duration;

use common::*;
use nextrs_runtime::{Limits, ReclaimLevel};

fn limits(isolates: usize) -> Limits {
    Limits {
        isolates,
        ..small_limits()
    }
}

async fn heap_limit(executor: &nextrs_runtime::Executor) -> usize {
    // Sampled by the isolate at most once a second, and on reclamation.
    assert!(
        eventually(Duration::from_secs(5), async || executor
            .metrics()
            .executors[0]
            .heap_limit_bytes
            > 0)
        .await
    );
    executor.metrics().executors[0].heap_limit_bytes
}

#[tokio::test(flavor = "multi_thread")]
async fn idle_reclamation_reaches_every_isolate_and_keeps_its_state() {
    let executor = executor(limits(2));
    // The slot is released when JavaScript reports the request done,
    // shortly after the response ended.
    assert!(eventually(Duration::from_secs(5), async || executor.is_idle()).await);
    let gcs_before: Vec<u64> = executor
        .metrics()
        .executors
        .iter()
        .map(|e| e.full_gcs)
        .collect();
    let report = executor.reclaim_memory(ReclaimLevel::Idle).await;
    assert_eq!(report.isolates, 2, "{report:?}");
    let metrics = executor.metrics();
    assert_eq!(metrics.memory_reclaims_idle, 1);
    assert_eq!(metrics.memory_reclaims_pressure, 0);
    assert!(metrics.memory_reclaim_seconds_total > 0.0);
    assert!(metrics.executors.iter().all(|e| e.restarts == 0));
    // Low-memory collections are full collections, in every isolate.
    for (e, before) in metrics.executors.iter().zip(&gcs_before) {
        assert!(
            e.full_gcs > *before,
            "slot {}: {} -> {}",
            e.slot,
            before,
            e.full_gcs
        );
    }
    let text = metrics.to_prometheus();
    assert!(text.contains("nextrs_executor_memory_reclaims_total{trigger=\"idle\"} 1"));
    assert!(text.contains("nextrs_executor_heap_limit_bytes{slot=\"0\"}"));
}

#[tokio::test(flavor = "multi_thread")]
async fn reclamation_keeps_module_state() {
    // One isolate, so both requests are served by the same one.
    let executor = executor(limits(1));
    let before = whoami(&executor).await;
    assert!(eventually(Duration::from_secs(5), async || executor.is_idle()).await);
    for level in [ReclaimLevel::Idle, ReclaimLevel::Pressure] {
        assert_eq!(executor.reclaim_memory(level).await.isolates, 1);
    }
    let after = whoami(&executor).await;
    let (old_id, _) = before.split_once(':').unwrap();
    let (new_id, served) = after.split_once(':').unwrap();
    assert_eq!(old_id, new_id, "{before} -> {after}");
    assert_eq!(served, "2", "module state lost: {before} -> {after}");
}

#[tokio::test(flavor = "multi_thread")]
async fn pressure_reclamation_works_and_repeats() {
    let executor = executor(limits(1));
    for _ in 0..3 {
        let report = executor.reclaim_memory(ReclaimLevel::Pressure).await;
        assert_eq!(report.isolates, 1);
    }
    assert_eq!(executor.metrics().memory_reclaims_pressure, 3);
    let response = collect(&executor, request("faults.js", &[("x-mode", "whoami")])).await;
    assert!(response.ended, "{response:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn reclamation_while_requests_wait_does_not_lose_them() {
    let executor = executor(limits(1));
    let mut pending = Vec::new();
    for _ in 0..20 {
        pending.push(executor.render(request("faults.js", &[("x-mode", "whoami")])));
    }
    let reclaim = executor.reclaim_memory(ReclaimLevel::Pressure);
    let (report, responses) = tokio::join!(reclaim, futures_util::future::join_all(pending));
    assert_eq!(report.isolates, 1);
    for response in responses {
        let collected = drain(response.expect("admitted")).await;
        assert!(collected.ended && collected.status == 200, "{collected:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn heap_sized_from_memory_follows_v8s_defaults_for_that_memory() {
    const MIB: usize = 1024 * 1024;
    let small = heap_limit(&executor(Limits {
        heap_memory_bytes: Some(256 * 1024 * 1024),
        ..limits(1)
    }))
    .await;
    let large = heap_limit(&executor(Limits {
        heap_memory_bytes: Some(4 * 1024 * 1024 * 1024),
        ..limits(1)
    }))
    .await;
    assert!(small < large, "256 MiB: {small}, 4 GiB: {large}");
    // V8 never sizes an old generation below 256 MiB from memory alone:
    // 256 MiB of memory gives a heap limit above the memory itself (Node.js
    // reports 259 MiB in a 256 MiB container). This is why `auto` caps it.
    assert!((256 * MIB + 1..=300 * MIB).contains(&small), "{small}");
    // A cap lowers the limit V8 derives from the memory...
    let budget = nextrs_runtime::heap_budget(256 * 1024 * 1024, 1, 32 * 1024 * 1024);
    let capped = heap_limit(&executor(Limits {
        heap_limit_bytes: Some(usize::try_from(budget.heap_limit).unwrap()),
        heap_memory_bytes: Some(budget.sizing_memory),
        ..limits(1)
    }))
    .await;
    assert!(
        (100 * MIB..=125 * MIB).contains(&capped),
        "budget {budget:?}: {capped}"
    );
    // ...and never raises it.
    let uncapped = heap_limit(&executor(Limits {
        heap_limit_bytes: Some(8 * 1024 * MIB),
        heap_memory_bytes: Some(256 * 1024 * 1024),
        ..limits(1)
    }))
    .await;
    assert_eq!(uncapped, small);
    // A cap below the young generation V8 would pick for the memory keeps
    // an old generation (the young one shrinks to a quarter of the cap).
    let tight = heap_limit(&executor(Limits {
        heap_limit_bytes: Some(96 * MIB),
        heap_memory_bytes: Some(4 * 1024 * 1024 * 1024),
        ..limits(1)
    }))
    .await;
    assert!(tight <= 110 * MIB, "{tight}");
    // An explicit limit alone keeps its meaning.
    let explicit = heap_limit(&executor(Limits {
        heap_limit_bytes: Some(96 * MIB),
        ..limits(1)
    }))
    .await;
    assert!(explicit <= 110 * MIB, "{explicit}");
}

/// RE-4G: a young-generation floor takes its room from the old generation;
/// the heap limit V8 enforces stays where the budget put it, and requests
/// still run.
#[tokio::test(flavor = "multi_thread")]
async fn a_young_generation_floor_keeps_the_heap_limit() {
    const MIB: usize = 1024 * 1024;
    let budget = nextrs_runtime::heap_budget(256 * 1024 * 1024, 1, 32 * 1024 * 1024);
    let sized = |floor: Option<usize>| Limits {
        heap_limit_bytes: Some(usize::try_from(budget.heap_limit).unwrap()),
        heap_memory_bytes: Some(budget.sizing_memory),
        young_semi_space_floor_bytes: floor,
        ..limits(1)
    };
    let base = heap_limit(&executor(sized(None))).await;
    for floor in [4 * MIB, 8 * MIB, 16 * MIB] {
        let executor = executor(sized(Some(floor)));
        let floored = heap_limit(&executor).await;
        assert!(
            floored.abs_diff(base) <= 2 * MIB,
            "semi-space floor {} MiB: limit {floored} vs {base}",
            floor / MIB
        );
        assert!(!whoami(&executor).await.is_empty());
    }
}

/// Child: a full GC at the end of a request, on an isolate that then runs
/// no further turns. The heap figures must be the ones after that GC, not
/// the last sample taken while the garbage was alive. Prints `CASE {json}`.
#[tokio::test(flavor = "multi_thread")]
async fn child_heap_figures_after_a_full_gc() {
    if !is_child("heap-after-gc") {
        return;
    }
    assert!(nextrs_runtime::set_v8_flags(&["--expose-gc".to_owned()]).is_empty());
    let executor = executor(limits(1));
    let mut baseline = request("heap-gc.js", &[]);
    baseline.url = "/heap-gc?baseline".to_owned();
    let out = collect(&executor, baseline).await;
    assert_eq!(out.status, 200, "{}", out.text());
    assert!(eventually(Duration::from_secs(5), async || executor.is_idle()).await);
    let baseline = executor.metrics().executors[0].heap_used_after_gc_bytes;
    let out = collect(&executor, request("heap-gc.js", &[])).await;
    assert_eq!(out.status, 200, "{}", out.text());
    assert!(eventually(Duration::from_secs(5), async || executor.is_idle()).await);
    let e = executor.metrics().executors[0].clone();
    println!(
        "CASE {}",
        serde_json::json!({
            "baseline": baseline,
            "used": e.heap_used_bytes,
            "after_gc": e.heap_used_after_gc_bytes,
            "total": e.heap_total_bytes,
            "full_gcs": e.full_gcs,
        })
    );
}

/// The full-GC epilogue records the heap figures, so an isolate that is
/// collected while idle (V8's memory reducer, a low-memory notification)
/// reports the heap it has after the collection.
#[test]
fn heap_figures_follow_a_full_gc_without_another_turn() {
    let out = run_in_child("child_heap_figures_after_a_full_gc", "heap-after-gc", &[]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let line = stdout
        .lines()
        .find_map(|l| l.split_once("CASE ").map(|(_, case)| case))
        .unwrap_or_else(|| panic!("no CASE line: {stdout}"));
    let case: serde_json::Value = serde_json::from_str(line).unwrap();
    let used = case["used"].as_u64().unwrap();
    let after_gc = case["after_gc"].as_u64().unwrap();
    let baseline = case["baseline"].as_u64().unwrap();
    assert!(case["full_gcs"].as_u64().unwrap() >= 2, "{case}");
    // 48 MiB of garbage were alive at the last event-loop sample; the
    // figures must be the post-GC ones (a later small allocation may add a
    // little). Only the comparison with the baseline tells the two apart:
    // without the epilogue's record, `used` is the sample with the garbage.
    assert!(used < after_gc + 8 * 1024 * 1024, "{case}");
    assert!(used < baseline + 16 * 1024 * 1024, "{case}");
}

/// Regression gate: what every isolate pays for the runtime's own
/// bootstrap, as V8's live heap after a full collection of an isolate that
/// has served nothing. The figure is exact for a given build (it repeats to
/// the KiB across runs), so a bound just above it catches a change that
/// makes every isolate compile or keep more at bootstrap (the networking
/// built-ins once added 0.4–0.8 MiB per isolate that way, unnoticed until
/// measured). Raise the bound only with a measured reason in the change
/// that needs it.
const BOOTSTRAP_LIVE_HEAP_BOUND: usize = BOOTSTRAP_BOUND_KIB * 1024;
// Measured on a92141f (V8 15.0, debug test build, which CI runs): 2991 KiB,
// the same in every run, alone and with the other tests of this file in
// parallel. With eager built-ins restored (the change before #108) the
// figure is 3253 KiB and this test fails. The bound leaves 81 KiB. Lower it
// when a change lowers the figure, to keep it tight.
const BOOTSTRAP_BOUND_KIB: usize = 3072;

#[tokio::test(flavor = "multi_thread")]
async fn an_idle_isolate_keeps_a_small_bootstrap_heap() {
    let executor = executor(limits(1));
    assert!(eventually(Duration::from_secs(5), async || executor.is_idle()).await);
    let report = executor.reclaim_memory(ReclaimLevel::Idle).await;
    assert_eq!(report.isolates, 1, "{report:?}");
    let live = executor.metrics().executors[0].heap_used_after_gc_bytes;
    println!("bootstrap live heap after a full GC: {} KiB", live / 1024);
    assert!(live > 0, "no full GC was recorded");
    assert!(
        live < BOOTSTRAP_LIVE_HEAP_BOUND,
        "the bootstrap keeps {} KiB per isolate, over the {} KiB bound",
        live / 1024,
        BOOTSTRAP_BOUND_KIB
    );
}
