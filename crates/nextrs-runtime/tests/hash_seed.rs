//! Each NextRS process hashes strings with its own random seed. V8's
//! embedded snapshot carries the fixed seed it was built with, and V8 keeps
//! it unless the snapshot is rehashed: then every NextRS process (built
//! from the same V8) hashes strings the same way, and colliding request
//! data can be computed in advance (the seeded array-index hash alone does
//! not help). The seed lives in V8's read-only heap, which the isolates of
//! one process share, so it is per process, as in Node.js.
//!
//! The test runs itself twice as a child process and compares the hashes
//! the two processes report. One test per file: V8's flags are
//! process-wide.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;

use nextrs_runtime::{Executor, ExecutorConfig, Limits};

const CHILD: &str = "NEXTRS_HASH_SEED_CHILD";
const STRINGS: [&str; 10] = [
    // Integer-like strings (array indexes: the seeded array-index hash).
    "123456789",
    "100012345",
    "4294967294",
    "12345",
    "7",
    // Ordinary strings.
    "hello",
    "content-type",
    "x",
    "nextrs",
    "__proto__",
];

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/handlers")
}

/// Starts an executor (it sets NextRS's V8 flags and initializes V8), then
/// prints the identity hash V8 gives each string in a fresh isolate.
fn report_hashes() {
    let project = fixture();
    let executor = Executor::start(ExecutorConfig {
        dist_dir: project.join("dist"),
        project_dir: project,
        workspace_dir: None,
        env: BTreeMap::new(),
        bootstrap: None,
        trace_node_api: false,
        limits: Limits::default(),
        network: None,
        cache: None,
        build_route_cache: Vec::new(),
        traced_files: None,
    })
    .expect("executor starts");
    let hashes = std::thread::spawn(|| {
        let isolate = &mut v8::Isolate::new(v8::CreateParams::default());
        v8::scope!(let scope, isolate);
        STRINGS
            .iter()
            .map(|s| {
                let name: v8::Local<v8::Name> = v8::String::new(scope, s).unwrap().into();
                name.get_identity_hash().get().to_string()
            })
            .collect::<Vec<_>>()
    })
    .join()
    .unwrap();
    println!("HASHES {}", hashes.join(","));
    drop(executor);
}

fn child_hashes() -> Vec<i64> {
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "processes_hash_strings_with_their_own_seed",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .output()
        .expect("child runs");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout
        .lines()
        .find_map(|line| line.strip_prefix("HASHES "))
        .unwrap_or_else(|| panic!("no hashes from the child: {stdout}"));
    line.split(',').map(|h| h.parse().unwrap()).collect()
}

#[test]
fn processes_hash_strings_with_their_own_seed() {
    if std::env::var_os(CHILD).is_some() {
        report_hashes();
        return;
    }
    let a = child_hashes();
    let b = child_hashes();
    assert_eq!(a.len(), STRINGS.len());
    // With the snapshot's fixed seed every pair is equal; with a random
    // seed per process a single equal pair has odds of about 2^-24.
    let (integer, ordinary) = (0..5, 5..10);
    for (what, range) in [("integer-like", integer), ("ordinary", ordinary)] {
        let equal = range.filter(|&i| a[i] == b[i]).count();
        assert!(
            equal <= 1,
            "{what} strings hash alike in two processes: {a:?} {b:?}"
        );
    }
}
