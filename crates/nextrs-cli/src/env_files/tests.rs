use super::*;

use std::os::unix::fs::symlink;

/// The environment `next start` starts with in the corpus.
fn explicit(extra: &[(&str, &str)]) -> BTreeMap<String, String> {
    let mut env = BTreeMap::from([("NODE_ENV".to_owned(), "production".to_owned())]);
    for (k, v) in extra {
        env.insert((*k).to_owned(), (*v).to_owned());
    }
    env
}

fn no_host(_: &str) -> Option<bool> {
    None
}

fn files(list: &[(&'static str, &str)]) -> Vec<(&'static str, String)> {
    // In precedence order, as read_files returns them.
    ENV_FILES
        .iter()
        .filter_map(|name| {
            list.iter()
                .find(|(n, _)| n == name)
                .map(|(n, c)| (*n, (*c).to_owned()))
        })
        .collect()
}

/// Every case of the corpus gives the `process.env` Next.js's own
/// `@next/env` gives (scripts/env-files-corpus.mjs, Node.js 22.20.0, Next
/// 16.4.6), and fails the same files.
#[test]
fn matches_next_env_on_the_corpus() {
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("../../tests/fixtures/env-files/cases.json")).unwrap();
    let expected: serde_json::Value =
        serde_json::from_str(include_str!("../../tests/fixtures/env-files/expected.json")).unwrap();
    let mut checked = 0;
    let mut mismatches = Vec::new();
    for case in cases["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let mut env = explicit(&[]);
        if let Some(extra) = case["explicit"].as_object() {
            for (k, v) in extra {
                env.insert(k.clone(), v.as_str().unwrap().to_owned());
            }
        }
        let contents: Vec<(&'static str, String)> = ENV_FILES
            .iter()
            .filter_map(|file| {
                case["files"][*file]
                    .as_str()
                    .map(|text| (*file, text.to_owned()))
            })
            .collect();
        let got = process(&contents, &env, &no_host);
        let want = &expected["cases"][name];
        let want_env: BTreeMap<String, String> =
            serde_json::from_value(want["env"].clone()).unwrap();
        let want_failed: Vec<String> = serde_json::from_value(want["failed"].clone()).unwrap();
        let got_failed: Vec<String> = got.failed.iter().map(|(f, _)| (*f).to_owned()).collect();
        if got.env != want_env || got_failed != want_failed {
            mismatches.push(format!(
                "{name}:\n  next:   {want_env:?} failed {want_failed:?}\n  nextrs: {:?} failed {got_failed:?}",
                got.env
            ));
        }
        checked += 1;
    }
    assert!(checked >= 50, "corpus has {checked} cases");
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[test]
fn earlier_files_win_and_explicit_values_win_over_files() {
    let got = process(
        &files(&[
            (".env.production.local", "A=plocal\n"),
            (".env", "A=env\nB=env\nNODE_ENV=development\n"),
        ]),
        &explicit(&[("B", "explicit")]),
        &no_host,
    );
    assert_eq!(got.env["A"], "plocal");
    assert_eq!(got.env["B"], "explicit");
    assert_eq!(got.env["NODE_ENV"], "production");
    assert_eq!(
        got.overridden,
        BTreeSet::from(["B".to_owned(), "NODE_ENV".to_owned()])
    );
    assert_eq!(got.loaded, BTreeSet::from(["A".to_owned()]));
    assert_eq!(got.files, vec![".env.production.local", ".env"]);
}

#[test]
fn host_variables_are_not_read_but_named() {
    // DATABASE_URL is set on the host (not passed with --js-env) and in a
    // file; HOME only on the host and referenced.
    let host = |name: &str| matches!(name, "DATABASE_URL" | "HOME").then_some(true);
    let got = process(
        &files(&[(".env", "DATABASE_URL=postgres://dev\nDIR=$HOME/x\n")]),
        &explicit(&[]),
        &host,
    );
    assert_eq!(got.env["DATABASE_URL"], "postgres://dev");
    assert_eq!(got.env["DIR"], "/x");
    assert_eq!(
        got.host_shadowed,
        BTreeSet::from(["DATABASE_URL".to_owned()])
    );
    assert_eq!(got.host_references, BTreeSet::from(["HOME".to_owned()]));
    // Passed explicitly: no warning, the explicit value.
    let got = process(
        &files(&[(".env", "DATABASE_URL=postgres://dev\n")]),
        &explicit(&[("DATABASE_URL", "postgres://prod")]),
        &host,
    );
    assert_eq!(got.env["DATABASE_URL"], "postgres://prod");
    assert!(got.host_shadowed.is_empty());
}

#[test]
fn a_self_referencing_value_skips_its_file_only() {
    let got = process(
        &files(&[(".env.local", "OK=1\n"), (".env", "A=$A$A\nB=2\n")]),
        &explicit(&[]),
        &no_host,
    );
    assert_eq!(got.env.get("OK").map(String::as_str), Some("1"));
    assert!(!got.env.contains_key("A") && !got.env.contains_key("B"));
    assert_eq!(got.failed.len(), 1);
    assert_eq!(got.failed[0].0, ".env");
}

#[test]
fn already_processed_loads_nothing() {
    let got = process(
        &files(&[(".env", "A=1\n")]),
        &explicit(&[("__NEXT_PROCESSED_ENV", "true")]),
        &no_host,
    );
    assert!(got.already_processed);
    assert!(!got.env.contains_key("A"));
}

fn project(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nextrs-env-files-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("project")).unwrap();
    dir
}

#[test]
fn reads_files_inside_the_project_and_skips_missing_ones_and_directories() {
    let base = project("read");
    let dir = base.join("project");
    std::fs::write(dir.join(".env"), "A=1\n").unwrap();
    std::fs::create_dir(dir.join(".env.local")).unwrap();
    std::fs::create_dir(dir.join("config")).unwrap();
    std::fs::write(dir.join("config/prod.env"), "B=2\n").unwrap();
    // A link that stays inside the project is fine.
    symlink(dir.join("config/prod.env"), dir.join(".env.production")).unwrap();
    // A link to nothing is a missing file.
    symlink(dir.join("nowhere"), dir.join(".env.production.local")).unwrap();
    let read = read_files(&dir).unwrap();
    assert_eq!(
        read,
        vec![
            (".env.production", "B=2\n".to_owned()),
            (".env", "A=1\n".to_owned())
        ]
    );
    let got = load(&dir, &explicit(&[]), &no_host).unwrap();
    assert_eq!(got.env["A"], "1");
    assert_eq!(got.env["B"], "2");
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn refuses_links_out_of_the_project_fifos_and_large_files() {
    let base = project("refuse");
    let dir = base.join("project");
    std::fs::write(base.join("secrets.env"), "SECRET=hunter2\n").unwrap();
    symlink(base.join("secrets.env"), dir.join(".env")).unwrap();
    let error = read_files(&dir).unwrap_err();
    assert!(error.reason.contains("outside the project"), "{error}");
    assert!(!error.to_string().contains("hunter2"), "{error}");
    std::fs::remove_file(dir.join(".env")).unwrap();

    // /proc/self/environ through a link: outside, refused before reading.
    symlink("/proc/self/environ", dir.join(".env.local")).unwrap();
    let error = read_files(&dir).unwrap_err();
    assert!(error.reason.contains("outside the project"), "{error}");
    std::fs::remove_file(dir.join(".env.local")).unwrap();

    // A device and a directory outside, through links: skipped unread, as
    // next start skips what is neither a file nor a FIFO.
    symlink("/dev/zero", dir.join(".env.local")).unwrap();
    symlink("/etc", dir.join(".env.production.local")).unwrap();
    assert_eq!(read_files(&dir).unwrap(), Vec::new());
    std::fs::remove_file(dir.join(".env.local")).unwrap();
    std::fs::remove_file(dir.join(".env.production.local")).unwrap();

    let fifo = dir.join(".env.production");
    let path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    let error = read_files(&dir).unwrap_err();
    assert!(error.reason.contains("FIFO"), "{error}");
    std::fs::remove_file(&fifo).unwrap();

    let big = vec![b'#'; (MAX_FILE_BYTES + 1) as usize];
    std::fs::write(dir.join(".env"), big).unwrap();
    let error = read_files(&dir).unwrap_err();
    assert!(error.reason.contains("larger than"), "{error}");
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn invalid_utf8_is_replaced_as_node_decodes_it() {
    let base = project("utf8");
    let dir = base.join("project");
    std::fs::write(dir.join(".env"), b"A=x\xffy\nB=2\n").unwrap();
    let got = load(&dir, &explicit(&[]), &no_host).unwrap();
    assert_eq!(got.env["A"], "x\u{FFFD}y");
    assert_eq!(got.env["B"], "2");
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn a_pathological_file_parses_in_bounded_time() {
    // One opening quote, then 4 MiB of escaped quotes and newlines: the
    // quoted alternatives scan to the end from every line start.
    let text = format!("A='{}\nB=1\n", "\\'\n".repeat(1 << 20));
    let started = std::time::Instant::now();
    let parsed = parse(&text);
    assert_eq!(parsed.get("B"), Some("1"));
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );
}

/// `` $` `` copies the value's prefix: a short replacement can ask for
/// gigabytes. Next.js skips such a file (`RangeError: Invalid string
/// length`); so does NextRS, without allocating it.
#[test]
fn a_replacement_that_multiplies_the_value_skips_the_file() {
    let b = "\\$`".repeat(3_000);
    let a = "p".repeat(100_000);
    let text = format!("B={b}\nA={a}${{B}}\n");
    let got = process(
        &files(&[(".env.local", "OK=1\n"), (".env", &text)]),
        &explicit(&[]),
        &no_host,
    );
    assert_eq!(got.failed.len(), 1, "{:?}", got.failed);
    assert_eq!(got.failed[0].0, ".env");
    assert_eq!(got.env["OK"], "1");
    assert!(!got.env.contains_key("A"));
}

/// A value that refers to itself grows with each step: the work per file
/// is bounded, and the file is skipped quickly.
#[test]
fn self_reference_work_is_bounded_per_file() {
    let lines: String = (0..50)
        .map(|i| format!("A{i}={}$A{i}\n", "x".repeat(1600)))
        .collect();
    let started = std::time::Instant::now();
    let got = process(&files(&[(".env", &lines)]), &explicit(&[]), &no_host);
    assert_eq!(got.failed.len(), 1);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_linked_project_directory_is_resolved_first() {
    let base = project("linked");
    std::fs::write(base.join("project/.env"), "A=1\n").unwrap();
    symlink(base.join("project"), base.join("alias")).unwrap();
    let got = load(&base.join("alias"), &explicit(&[]), &no_host).unwrap();
    assert_eq!(got.env["A"], "1");
    std::fs::remove_dir_all(&base).unwrap();
}
