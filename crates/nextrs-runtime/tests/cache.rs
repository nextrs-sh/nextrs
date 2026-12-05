//! The shared data cache seen from JavaScript, through the cache handler
//! NextRS offers to Next.js: visibility across isolates, isolate and
//! process restarts, pool size and environment changes, corrupted files,
//! disk failures, and JavaScript's lack of file access to it.
mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use common::*;
use nextrs_runtime::{CacheClock, CacheConfig, Executor, Limits};
use serde_json::Value;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nextrs-cache-test-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn start(isolates: usize, dir: Option<&Path>, env: &[(&str, &str)]) -> Arc<Executor> {
    start_with(isolates, dir, env, None)
}

fn start_with(
    isolates: usize,
    dir: Option<&Path>,
    env: &[(&str, &str)],
    clock: Option<CacheClock>,
) -> Arc<Executor> {
    let mut config = config(Limits {
        isolates,
        ..small_limits()
    });
    config.cache = Some(CacheConfig {
        dir: dir.map(Path::to_path_buf),
        clock,
        ..CacheConfig::default()
    });
    for (name, value) in env {
        config.env.insert((*name).to_owned(), (*value).to_owned());
    }
    Executor::start(config).expect("executor starts")
}

fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~,".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

async fn op(executor: &Executor, params: &[(&str, &str)]) -> Value {
    let mut request = request("cache.js", &[]);
    request.url = format!(
        "/cache?{}",
        params
            .iter()
            .map(|(k, v)| format!("{k}={}", encode(v)))
            .collect::<Vec<_>>()
            .join("&")
    );
    let out = collect(executor, request).await;
    assert_eq!(out.status, 200, "{}", out.text());
    serde_json::from_slice(&out.body).unwrap()
}

async fn set(executor: &Executor, key: &str, value: &str, tags: &str) {
    let r = op(
        executor,
        &[
            ("op", "set"),
            ("key", key),
            ("value", value),
            ("tags", tags),
        ],
    )
    .await;
    assert!(r.get("error").is_none(), "{r}");
}

async fn get(executor: &Executor, key: &str) -> Option<String> {
    get_tagged(executor, key, "").await
}

/// A read as Next makes it: with the fetch's tags, which are what a tag
/// revalidation is judged against (FileSystemCache semantics).
async fn get_tagged(executor: &Executor, key: &str, tags: &str) -> Option<String> {
    let r = op(executor, &[("op", "get"), ("key", key), ("tags", tags)]).await;
    assert!(r.get("error").is_none(), "{r}");
    r["entry"]["body"].as_str().map(str::to_owned)
}

fn entry_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for ns in std::fs::read_dir(dir).unwrap().flatten() {
        if let Ok(entries) = std::fs::read_dir(ns.path().join("entries")) {
            files.extend(entries.flatten().map(|e| e.path()));
        }
    }
    files
}

#[tokio::test(flavor = "multi_thread")]
async fn the_handler_is_offered_only_when_the_cache_is_enabled() {
    let executor = start(1, None, &[]);
    assert_eq!(op(&executor, &[("op", "handler")]).await["installed"], true);
    let executor = executor_without_cache();
    assert_eq!(
        op(&executor, &[("op", "handler")]).await["installed"],
        false
    );
}

fn executor_without_cache() -> Arc<Executor> {
    let mut config = config(small_limits());
    config.cache = None;
    Executor::start(config).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn every_isolate_sees_one_cache() {
    let executor = start(4, None, &[]);
    set(&executor, "shared", "value-1", "t").await;
    // Concurrent readers spread over the pool.
    let readers: Vec<_> = (0..64)
        .map(|_| {
            let executor = executor.clone();
            tokio::spawn(async move { op(&executor, &[("op", "get"), ("key", "shared")]).await })
        })
        .collect();
    let mut isolates = std::collections::HashSet::new();
    for reader in readers {
        let r = reader.await.unwrap();
        assert_eq!(r["entry"]["body"], "value-1", "{r}");
        isolates.insert(r["isolate"].as_str().unwrap().to_owned());
    }
    assert!(
        isolates.len() > 1,
        "readers should have reached several isolates"
    );
    // A revalidation through one isolate applies to all.
    op(&executor, &[("op", "revalidate"), ("tags", "t")]).await;
    tokio::time::sleep(Duration::from_millis(2)).await;
    for _ in 0..16 {
        assert_eq!(get_tagged(&executor, "shared", "t").await, None);
    }
    let metrics = executor.metrics().cache.unwrap();
    // The store reports what it found; the 16 entries it returned after
    // the revalidation were then judged expired by the handler (Next's
    // rules), so they count as store hits.
    assert!(metrics.hits >= 80, "{metrics:?}");
}

/// For each isolate reached, how far (ms) its `performance.timeOrigin +
/// performance.now()` was behind `Date.now()` at most: `executors` pools of
/// four isolates, started at once.
async fn isolate_clock_lags(executors: usize) -> Vec<f64> {
    let pools: Vec<_> = (0..executors)
        .map(|_| {
            tokio::spawn(async move {
                let executor = start(4, None, &[]);
                let reads: Vec<_> = (0..32)
                    .map(|_| {
                        let executor = executor.clone();
                        tokio::spawn(async move { op(&executor, &[("op", "clock")]).await })
                    })
                    .collect();
                let mut lags = std::collections::HashMap::new();
                for read in reads {
                    let r = read.await.unwrap();
                    let lag = r["wall"].as_f64().unwrap() - r["performance"].as_f64().unwrap();
                    let max = lags
                        .entry(r["isolate"].as_str().unwrap().to_owned())
                        .or_insert(f64::MIN);
                    *max = lag.max(*max);
                }
                executor.shutdown();
                lags.into_values().collect::<Vec<_>>()
            })
        })
        .collect();
    let mut lags = Vec::new();
    for pool in pools {
        lags.extend(pool.await.unwrap());
    }
    lags
}

/// The store stamps entries and tag revalidations with its clock; each
/// isolate judges them (Next's areTagsExpired) on its performance clock,
/// which is the store's (clock.rs). Without a wall-clock step since the
/// process started, both read the wall clock. An isolate whose clock
/// lagged would serve a revalidated entry until the lag passed (RE-4.1: a
/// time origin taken while the isolate's thread was preempted). Without
/// contention the old origin was rarely off: this guards the invariant;
/// the stress test below and clock.rs's unit tests reproduce it.
#[tokio::test(flavor = "multi_thread")]
async fn every_isolate_judges_tags_on_the_wall_clock() {
    for lag in isolate_clock_lags(3).await {
        assert!(
            lag < 1.0,
            "an isolate's clock lags the wall clock by {lag} ms"
        );
    }
}

/// The RE-4.1 reproduction: isolates started under CPU contention. Before
/// the time-origin fix about one isolate in 300 lagged by 2 to 23 ms.
/// `NEXTRS_CLOCK_ROUNDS` (default 30) rounds of six pools.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "stress test (RE-4.1), run on demand"]
async fn isolate_clocks_agree_under_cpu_contention() {
    let rounds = std::env::var("NEXTRS_CLOCK_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let spinners: Vec<_> = (0..2 * cores)
        .map(|_| {
            let stop = stop.clone();
            std::thread::spawn(move || {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    std::hint::spin_loop();
                }
            })
        })
        .collect();
    let mut lags = Vec::new();
    for _ in 0..rounds {
        lags.extend(isolate_clock_lags(6).await);
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    for spinner in spinners {
        spinner.join().unwrap();
    }
    let lagging: Vec<_> = lags.iter().filter(|&&lag| lag >= 1.0).collect();
    eprintln!(
        "{} isolates, {} lagging by 1 ms or more: {lagging:?}",
        lags.len(),
        lagging.len()
    );
    assert!(lagging.is_empty());
}

/// Wall-clock steps after the process started (#58): an NTP step, `date
/// -s`, a VM restored from a snapshot. The store and every isolate keep
/// one clock, anchored once and advanced by the monotonic clock only; a
/// step moves only `Date.now()`. A pool started with its cache clock
/// shifted by `-step` against the wall clock is in exactly the state of a
/// running pool after a step of `step`.
const STEPS_MS: [i64; 2] = [3_600_000, -3_600_000];

fn start_after_step(isolates: usize, step_ms: i64) -> Arc<Executor> {
    start_with(
        isolates,
        None,
        &[],
        Some(CacheClock::process().shifted_ms(-step_ms)),
    )
}

/// After a step, every isolate's `performance.timeOrigin +
/// performance.now()` reads the store's clock (an entry stamped just now
/// is just now), while `Date.now()` follows the wall clock.
#[tokio::test(flavor = "multi_thread")]
async fn after_a_wall_clock_step_every_isolate_reads_the_stores_clock() {
    for step in STEPS_MS {
        let executor = start_after_step(4, step);
        let reads: Vec<_> = (0..32)
            .map(|i| {
                let executor = executor.clone();
                tokio::spawn(async move {
                    let key = format!("stamp-{i}");
                    set(&executor, &key, "v", "").await;
                    let entry = op(&executor, &[("op", "get"), ("key", &key)]).await;
                    let clock = op(&executor, &[("op", "clock")]).await;
                    (entry, clock)
                })
            })
            .collect();
        let mut isolates = std::collections::HashSet::new();
        for read in reads {
            let (entry, clock) = read.await.unwrap();
            let stamped = entry["entry"]["lastModified"].as_f64().unwrap();
            let performance = clock["performance"].as_f64().unwrap();
            let wall = clock["wall"].as_f64().unwrap();
            // Stamped before the clock was read, by at most a few requests.
            let age = performance - stamped;
            assert!((-1.0..2_000.0).contains(&age), "step {step}: age {age} ms");
            let apart = wall - performance - step as f64;
            assert!(
                apart.abs() < 50.0,
                "step {step}: Date.now() is {apart} ms off the step"
            );
            isolates.insert(clock["isolate"].as_str().unwrap().to_owned());
        }
        assert!(isolates.len() > 1, "reads should reach several isolates");
        executor.shutdown();
    }
}

/// revalidateTag without durations (immediate expiry), with durations
/// (stale now, expired 3 s later), and revalidatePath (its implicit tag), at 1
/// and 4 isolates, after a step either way. Before #58's fix, a step back
/// kept the revalidation from expiring entries written before it, and a
/// step forward let a lagging isolate serve the entry once more.
#[tokio::test(flavor = "multi_thread")]
async fn revalidation_expires_entries_on_every_isolate_after_a_wall_clock_step() {
    for isolates in [1, 4] {
        for step in STEPS_MS {
            let executor = start_after_step(isolates, step);
            let reads = 4 * isolates;
            set(&executor, "now", "v", "t-now").await;
            set(&executor, "later", "v", "t-later").await;
            op(
                &executor,
                &[
                    ("op", "set-page"),
                    ("key", "/blog"),
                    ("value", "<p>blog</p>"),
                    ("tags", "_N_T_/blog"),
                ],
            )
            .await;
            for _ in 0..reads {
                assert_eq!(
                    get_tagged(&executor, "now", "t-now").await.as_deref(),
                    Some("v")
                );
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
            op(&executor, &[("op", "revalidate"), ("tags", "t-now")]).await;
            op(
                &executor,
                &[("op", "revalidate"), ("tags", "t-later"), ("expire", "3")],
            )
            .await;
            op(&executor, &[("op", "revalidate"), ("tags", "_N_T_/blog")]).await;
            for _ in 0..reads {
                assert_eq!(
                    get_tagged(&executor, "now", "t-now").await,
                    None,
                    "{isolates} isolate(s), step {step}: revalidateTag"
                );
                assert!(
                    op(&executor, &[("op", "get-page"), ("key", "/blog")]).await["entry"].is_null(),
                    "{isolates} isolate(s), step {step}: revalidatePath"
                );
                // Stale, not yet expired: still served (Next revalidates it
                // in the background).
                assert_eq!(
                    get_tagged(&executor, "later", "t-later").await.as_deref(),
                    Some("v"),
                    "{isolates} isolate(s), step {step}: expiry 3 s ahead"
                );
            }
            tokio::time::sleep(Duration::from_millis(3_100)).await;
            for _ in 0..reads {
                assert_eq!(
                    get_tagged(&executor, "later", "t-later").await,
                    None,
                    "{isolates} isolate(s), step {step}: expired after 3 s"
                );
            }
            // A value written after the revalidation is fresh.
            tokio::time::sleep(Duration::from_millis(2)).await;
            set(&executor, "now", "v2", "t-now").await;
            for _ in 0..reads {
                assert_eq!(
                    get_tagged(&executor, "now", "t-now").await.as_deref(),
                    Some("v2")
                );
            }
            executor.shutdown();
        }
    }
}

/// "use cache" entries (Next stamps them on the performance clock) after a
/// step: time-based expiry (revalidate 3 s) and a tag revalidation, judged
/// by isolates other than the one that wrote them.
#[tokio::test(flavor = "multi_thread")]
async fn use_cache_entries_expire_on_time_after_a_wall_clock_step() {
    for isolates in [1, 4] {
        for step in STEPS_MS {
            let executor = start_after_step(isolates, step);
            let reads = 4 * isolates;
            let uc_set = |key: &'static str, revalidate: &'static str, tags: &'static str| {
                let executor = executor.clone();
                async move {
                    let r = op(
                        &executor,
                        &[
                            ("op", "uc-set"),
                            ("key", key),
                            ("value", "v"),
                            ("revalidate", revalidate),
                            ("tags", tags),
                        ],
                    )
                    .await;
                    assert!(r.get("error").is_none(), "{r}");
                }
            };
            let uc_get = |key: &'static str| {
                let executor = executor.clone();
                async move {
                    op(&executor, &[("op", "uc-get"), ("key", key)]).await["entry"]["body"]
                        .as_str()
                        .map(str::to_owned)
                }
            };
            uc_set("timed", "3", "").await;
            uc_set("tagged", "60", "uc-tag").await;
            for _ in 0..reads {
                assert_eq!(
                    uc_get("timed").await.as_deref(),
                    Some("v"),
                    "{isolates}, {step}"
                );
                assert_eq!(
                    uc_get("tagged").await.as_deref(),
                    Some("v"),
                    "{isolates}, {step}"
                );
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
            op(&executor, &[("op", "revalidate"), ("tags", "uc-tag")]).await;
            for _ in 0..reads {
                assert_eq!(
                    uc_get("tagged").await,
                    None,
                    "{isolates} isolate(s), step {step}: tag"
                );
            }
            tokio::time::sleep(Duration::from_millis(3_100)).await;
            for _ in 0..reads {
                assert_eq!(
                    uc_get("timed").await,
                    None,
                    "{isolates} isolate(s), step {step}: 3 s"
                );
            }
            executor.shutdown();
        }
    }
}

/// Concurrent writes and revalidations from every isolate after a step:
/// once the revalidations are done, no entry written before them is served,
/// and an entry written after them is.
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_revalidations_after_a_wall_clock_step_leave_no_stale_entry() {
    for step in STEPS_MS {
        let executor = start_after_step(4, step);
        let writes: Vec<_> = (0..32)
            .map(|i| {
                let executor = executor.clone();
                tokio::spawn(async move { set(&executor, &format!("c-{i}"), "v", "c").await })
            })
            .collect();
        for write in writes {
            write.await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
        let mixed: Vec<_> = (0..32)
            .map(|i| {
                let executor = executor.clone();
                tokio::spawn(async move {
                    if i % 4 == 0 {
                        op(&executor, &[("op", "revalidate"), ("tags", "c")]).await;
                    } else {
                        let _ = get_tagged(&executor, &format!("c-{i}"), "c").await;
                    }
                })
            })
            .collect();
        for task in mixed {
            task.await.unwrap();
        }
        let reads: Vec<_> = (0..32)
            .map(|i| {
                let executor = executor.clone();
                tokio::spawn(async move { get_tagged(&executor, &format!("c-{i}"), "c").await })
            })
            .collect();
        for read in reads {
            assert_eq!(read.await.unwrap(), None, "step {step}");
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
        set(&executor, "c-after", "fresh", "c").await;
        for _ in 0..16 {
            assert_eq!(
                get_tagged(&executor, "c-after", "c").await.as_deref(),
                Some("fresh"),
                "step {step}"
            );
        }
        executor.shutdown();
    }
}

/// A persisted cache (`--cache-dir`) after a wall-clock step back during
/// the life of the process that wrote it: that process's cache clock ran
/// ahead of the wall clock, so its stamps are in the future of a clock that
/// starts on the wall clock. The next process continues the store's
/// timeline instead (#58 review M1): a revalidation made before the restart
/// still applies, an entry written after it is newer than that
/// revalidation, and a later revalidation expires it.
#[tokio::test(flavor = "multi_thread")]
async fn a_persisted_cache_keeps_its_timeline_across_a_restart_after_a_step_back() {
    let dir = temp_dir("step-back-restart");
    {
        let executor = start_with(
            1,
            Some(&dir),
            &[],
            Some(CacheClock::process().shifted_ms(3_600_000)),
        );
        set(&executor, "before", "v", "t").await;
        tokio::time::sleep(Duration::from_millis(2)).await;
        op(&executor, &[("op", "revalidate"), ("tags", "t")]).await;
        assert_eq!(get_tagged(&executor, "before", "t").await, None);
        executor.shutdown();
    }
    let executor = start(4, Some(&dir), &[]);
    for _ in 0..16 {
        assert_eq!(
            get_tagged(&executor, "before", "t").await,
            None,
            "a revalidation from before the restart"
        );
    }
    set(&executor, "after", "v2", "t").await;
    for _ in 0..16 {
        assert_eq!(
            get_tagged(&executor, "after", "t").await.as_deref(),
            Some("v2"),
            "written after the revalidation"
        );
    }
    tokio::time::sleep(Duration::from_millis(2)).await;
    op(&executor, &[("op", "revalidate"), ("tags", "t")]).await;
    for _ in 0..16 {
        assert_eq!(
            get_tagged(&executor, "after", "t").await,
            None,
            "revalidated again"
        );
    }
    executor.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn entries_outlive_an_isolate_restart() {
    let executor = start(1, None, &[]);
    set(&executor, "k", "before-restart", "").await;
    let before = whoami(&executor).await;
    let spin = {
        let mut r = request("faults.js", &[("x-mode", "spin"), ("x-delay", "3000")]);
        r.url = "/spin".into();
        r
    };
    let _ = collect(&executor, spin).await;
    assert!(
        eventually(Duration::from_secs(5), async || whoami(&executor).await
            != before)
        .await,
        "the isolate should have been replaced"
    );
    assert_eq!(get(&executor, "k").await.as_deref(), Some("before-restart"));
}

#[tokio::test(flavor = "multi_thread")]
async fn entries_and_tags_persist_across_processes_and_pool_sizes() {
    let dir = temp_dir("persist");
    {
        let executor = start(1, Some(&dir), &[]);
        set(&executor, "kept", "persisted", "").await;
        set(&executor, "dropped", "stale", "gone").await;
        tokio::time::sleep(Duration::from_millis(2)).await;
        op(&executor, &[("op", "revalidate"), ("tags", "gone")]).await;
        executor.shutdown();
    }
    // A new executor with another pool size reads the same namespace.
    let executor = start(4, Some(&dir), &[]);
    assert_eq!(get(&executor, "kept").await.as_deref(), Some("persisted"));
    assert_eq!(get_tagged(&executor, "dropped", "gone").await, None);
    assert!(executor.metrics().cache.unwrap().persistent);
    executor.shutdown();
    // A different JavaScript environment is a different namespace.
    let executor = start(1, Some(&dir), &[("API_URL", "https://other.example")]);
    assert_eq!(get(&executor, "kept").await, None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_corrupted_entry_is_a_miss_and_is_removed() {
    let dir = temp_dir("corrupt");
    {
        let executor = start(1, Some(&dir), &[]);
        set(&executor, "k", "intact", "").await;
        executor.shutdown();
    }
    let files = entry_files(&dir);
    assert_eq!(files.len(), 1);
    let mut bytes = std::fs::read(&files[0]).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0x55;
    std::fs::write(&files[0], bytes).unwrap();
    let executor = start(1, Some(&dir), &[]);
    assert_eq!(get(&executor, "k").await, None);
    assert!(!files[0].exists());
    assert_eq!(executor.metrics().cache.unwrap().corrupt, 1);
    // The key works again.
    set(&executor, "k", "rewritten", "").await;
    assert_eq!(get(&executor, "k").await.as_deref(), Some("rewritten"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_disk_degrades_to_memory() {
    if unsafe_running_as_root() {
        eprintln!("skipped: permissions do not apply to root");
        return;
    }
    let dir = temp_dir("readonly");
    let executor = start(2, Some(&dir), &[]);
    set(&executor, "before", "on-disk", "").await;
    let ns = std::fs::read_dir(&dir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let tmp = ns.join("tmp");
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o500)).unwrap();
    set(&executor, "after", "memory-only", "").await;
    assert_eq!(
        get(&executor, "after").await.as_deref(),
        Some("memory-only")
    );
    assert_eq!(get(&executor, "before").await.as_deref(), Some("on-disk"));
    assert!(executor.metrics().cache.unwrap().io_errors >= 1);
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o700)).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

fn unsafe_running_as_root() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("Uid:"))
                .map(|l| l.split_whitespace().nth(1) == Some("0"))
        })
        .unwrap_or(false)
}

#[tokio::test(flavor = "multi_thread")]
async fn javascript_cannot_read_cache_files_or_store_page_entries() {
    let dir = temp_dir("access");
    let executor = start(1, Some(&dir), &[]);
    set(&executor, "secret", "private-data", "").await;
    let file = entry_files(&dir).pop().unwrap();
    let r = op(
        &executor,
        &[("op", "read-file"), ("path", file.to_str().unwrap())],
    )
    .await;
    assert_eq!(r["error"]["code"], "EACCES", "{r}");
    // Keys never become paths: traversal-looking keys are just keys.
    set(&executor, "../../../../etc/passwd", "x", "").await;
    assert_eq!(
        get(&executor, "../../../../etc/passwd").await.as_deref(),
        Some("x")
    );
    assert!(entry_files(&dir).iter().all(|f| f.starts_with(&dir)));
    // Pages Router entries are not stored.
    let r = op(
        &executor,
        &[
            ("op", "set"),
            ("key", "page"),
            ("value", "html"),
            ("kind", "PAGES"),
        ],
    )
    .await;
    assert!(r.get("error").is_none());
    let r = op(
        &executor,
        &[("op", "get"), ("key", "page"), ("kind", "PAGES")],
    )
    .await;
    assert!(r["entry"].is_null());
    assert_eq!(executor.metrics().cache.unwrap().entries, 2);
    let _ = std::fs::remove_dir_all(&dir);
}

/// ISR entries (APP_PAGE) round-trip with their binary parts, are seen by
/// every isolate, survive a restart, and disappear when one of their tags
/// expires (judged by the handler with Next's rules).
#[tokio::test(flavor = "multi_thread")]
async fn page_entries_are_shared_persisted_and_tag_expired() {
    let dir = temp_dir("pages");
    {
        let executor = start(4, Some(&dir), &[]);
        let r = op(
            &executor,
            &[
                ("op", "set-page"),
                ("key", "/route-cache/APP_PAGE/x/$/p"),
                ("value", "<p>one</p>"),
                ("tags", "page-tag"),
            ],
        )
        .await;
        assert!(r.get("error").is_none(), "{r}");
        let readers: Vec<_> = (0..24)
            .map(|_| {
                let executor = executor.clone();
                tokio::spawn(async move {
                    op(
                        &executor,
                        &[("op", "get-page"), ("key", "/route-cache/APP_PAGE/x/$/p")],
                    )
                    .await
                })
            })
            .collect();
        for reader in readers {
            let r = reader.await.unwrap();
            assert_eq!(r["entry"]["html"], "<p>one</p>", "{r}");
            assert_eq!(r["entry"]["rsc"], "rsc:<p>one</p>");
            assert_eq!(r["entry"]["segment"], serde_json::json!([0, 255, 1]));
            assert_eq!(r["entry"]["revalidate"], 60);
        }
        assert_eq!(executor.metrics().cache.unwrap().response_sets, 1);
        executor.shutdown();
    }
    let executor = start(1, Some(&dir), &[]);
    let r = op(
        &executor,
        &[("op", "get-page"), ("key", "/route-cache/APP_PAGE/x/$/p")],
    )
    .await;
    assert_eq!(r["entry"]["html"], "<p>one</p>", "{r}");
    tokio::time::sleep(Duration::from_millis(2)).await;
    op(&executor, &[("op", "revalidate"), ("tags", "page-tag")]).await;
    let r = op(
        &executor,
        &[("op", "get-page"), ("key", "/route-cache/APP_PAGE/x/$/p")],
    )
    .await;
    assert!(r["entry"].is_null(), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// An isolate serves its decoded copy of an unchanged page entry again
/// (no copy, no parse), never a stale one: a new value replaces it at
/// once, and tags are judged on a reused copy as on a fresh read.
#[tokio::test(flavor = "multi_thread")]
async fn unchanged_page_entries_are_reused_never_stale() {
    let executor = start(1, None, &[]);
    let key = "/route-cache/APP_PAGE/x/$/reuse";
    let set_page = |value: &'static str| {
        let executor = executor.clone();
        async move {
            let r = op(
                &executor,
                &[
                    ("op", "set-page"),
                    ("key", key),
                    ("value", value),
                    ("tags", "reuse-tag"),
                ],
            )
            .await;
            assert!(r.get("error").is_none(), "{r}");
        }
    };
    let get_page = || {
        let executor = executor.clone();
        async move { op(&executor, &[("op", "get-page"), ("key", key)]).await }
    };
    let stats = || executor.metrics().cache.unwrap();

    set_page("<p>one</p>").await;
    for _ in 0..3 {
        let r = get_page().await;
        assert_eq!(r["entry"]["html"], "<p>one</p>", "{r}");
        assert_eq!(r["entry"]["rsc"], "rsc:<p>one</p>");
        assert_eq!(r["entry"]["segment"], serde_json::json!([0, 255, 1]));
        assert_eq!(r["entry"]["revalidate"], 60);
    }
    // The first read decoded the entry; the next two reused it.
    assert_eq!(stats().reused, 2);
    let copied = stats().value_bytes;

    // A new value is served at once, then reused in its turn.
    set_page("<p>two</p>").await;
    let r = get_page().await;
    assert_eq!(r["entry"]["html"], "<p>two</p>", "{r}");
    assert_eq!(r["entry"]["rsc"], "rsc:<p>two</p>");
    assert!(stats().value_bytes > copied, "the new value was copied");
    assert_eq!(stats().reused, 2);
    assert_eq!(get_page().await["entry"]["html"], "<p>two</p>");
    assert_eq!(stats().reused, 3);

    // A revalidated tag expires a reused copy like a fresh one.
    tokio::time::sleep(Duration::from_millis(2)).await;
    op(&executor, &[("op", "revalidate"), ("tags", "reuse-tag")]).await;
    let r = get_page().await;
    assert!(r["entry"].is_null(), "{r}");
    executor.shutdown();
}

/// A value stored by one isolate replaces what another isolate decoded:
/// the store's generation, not the isolate, decides.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_written_elsewhere_replaces_a_reused_copy() {
    let executor = start(4, None, &[]);
    let key = "/route-cache/APP_PAGE/x/$/shared";
    for (round, value) in ["<p>a</p>", "<p>b</p>", "<p>c</p>"].into_iter().enumerate() {
        let r = op(
            &executor,
            &[
                ("op", "set-page"),
                ("key", key),
                ("value", value),
                ("tags", ""),
            ],
        )
        .await;
        assert!(r.get("error").is_none(), "{r}");
        // Many reads, spread over the isolates (each decodes once, then
        // reuses): every one sees this round's value.
        let readers: Vec<_> = (0..24)
            .map(|_| {
                let executor = executor.clone();
                tokio::spawn(
                    async move { op(&executor, &[("op", "get-page"), ("key", key)]).await },
                )
            })
            .collect();
        for reader in readers {
            let r = reader.await.unwrap();
            assert_eq!(r["entry"]["html"], value, "round {round}: {r}");
        }
    }
    assert!(executor.metrics().cache.unwrap().reused > 0);
    executor.shutdown();
}

/// A blocking regeneration in one isolate makes another isolate's miss wait
/// for its result instead of rendering again.
#[tokio::test(flavor = "multi_thread")]
async fn a_missing_page_is_regenerated_once_across_isolates() {
    let executor = start(4, None, &[]);
    // Every isolate ready first (as the visibility test below): with
    // isolates still booting on a busy host, the first request had not
    // taken its lease when the second arrived 100 ms later (seen in the
    // RE-5.1 workspace run: the second got no entry after 2 ms).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while executor
        .metrics()
        .executors
        .iter()
        .any(|e| e.state != "ready")
    {
        assert!(std::time::Instant::now() < deadline, "isolates ready");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let key = "/route-cache/APP_PAGE/y/$/q";
    let first = {
        let executor = executor.clone();
        tokio::spawn(async move {
            op(
                &executor,
                &[
                    ("op", "lease"),
                    ("key", key),
                    ("then-set", "<p>regenerated</p>"),
                    ("hold", "300"),
                ],
            )
            .await
        })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    // Held by the first request: this one waits, then reads its result.
    let second = op(&executor, &[("op", "lease"), ("key", key)]).await;
    let first = first.await.unwrap();
    assert!(first["entry"].is_null(), "{first}");
    assert_eq!(second["entry"]["html"], "<p>regenerated</p>", "{second}");
    assert_ne!(first["isolate"], second["isolate"], "two isolates");
    assert!(second["waitedMs"].as_u64().unwrap() >= 100, "{second}");
    assert_eq!(executor.metrics().cache.unwrap().regeneration_waits, 1);
}

/// Cache-write visibility, ordered by a barrier instead of timing: request A
/// calls set() and sends its first bytes before the write's promise
/// settles; while A is still in flight (holding its isolate), a read in
/// another isolate must already see the value. Then a restart: the value
/// was persisted before A ended.
#[tokio::test(flavor = "multi_thread")]
async fn a_write_is_visible_to_every_isolate_before_it_is_persisted() {
    let dir = temp_dir("visibility");
    {
        let executor = start(2, Some(&dir), &[]);
        // Both isolates ready first: requests only go to ready isolates,
        // so with the second still booting the read below would run in the
        // writer's isolate after its hold (RE-4.1-CACHE-CORRECTNESS).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while executor
            .metrics()
            .executors
            .iter()
            .any(|e| e.state != "ready")
        {
            assert!(std::time::Instant::now() < deadline, "isolates ready");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let mut writer = request("cache.js", &[]);
        writer.url = "/cache?op=set-then-answer&key=vis&value=written&hold=300".into();
        let mut events = executor.render(writer).await.expect("admitted");
        let mut writer_isolate = None;
        loop {
            match events.recv().await.expect("writer answers") {
                nextrs_runtime::ResponseEvent::Head { headers, .. } => {
                    writer_isolate = headers
                        .iter()
                        .find(|(name, _)| name == "x-isolate")
                        .map(|(_, v)| v.clone());
                }
                nextrs_runtime::ResponseEvent::Chunk(chunk) => {
                    assert_eq!(&chunk[..], b"set-called\n");
                    break;
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        // The writer still holds its isolate (300 ms hold): this read runs
        // in the other one.
        let r = op(&executor, &[("op", "get"), ("key", "vis")]).await;
        assert_eq!(r["entry"]["body"], "written", "{r}");
        assert_ne!(
            r["isolate"].as_str(),
            writer_isolate.as_deref(),
            "another isolate"
        );
        // Drain the writer: it ends after the disk write.
        while let Some(event) = events.recv().await {
            if matches!(event, nextrs_runtime::ResponseEvent::End) {
                break;
            }
        }
        executor.shutdown();
    }
    let executor = start(1, Some(&dir), &[]);
    assert_eq!(get(&executor, "vis").await.as_deref(), Some("written"));
    let _ = std::fs::remove_dir_all(&dir);
}
