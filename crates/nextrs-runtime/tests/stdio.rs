//! fs.write/writeSync and fs.fsync/fsyncSync on file descriptors 1 and 2
//! (pino's default destination logs this way). Run in a child process so
//! the bytes that reach its real stdout and stderr can be checked.
mod common;

use common::*;
use serde_json::{Value, json};

/// Child: runs the fixture and prints its report.
#[tokio::test(flavor = "multi_thread")]
async fn child_writes_to_stdout_and_stderr() {
    if !is_child("stdio") {
        return;
    }
    let executor = executor(small_limits());
    let out = collect(&executor, request("stdio.js", &[])).await;
    println!("\nREPORT {}", out.text());
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn fs_writes_reach_stdout_and_stderr_and_no_other_descriptor() {
    let output = run_in_child("child_writes_to_stdout_and_stderr", "stdio", &[]);
    let stdout = &output.stdout;
    let stderr = &output.stderr;
    let text = String::from_utf8_lossy(stdout);
    assert!(
        output.status.success(),
        "child failed ({:?}):\n{text}\n{}",
        output.status,
        String::from_utf8_lossy(stderr)
    );
    let report = text
        .lines()
        .find_map(|l| l.split_once("REPORT ").map(|(_, r)| r))
        .unwrap_or_else(|| panic!("no report:\n{text}"));
    let out: Value = serde_json::from_str(report).unwrap();
    let expect = |key: &str, value: Value| assert_eq!(out[key], value, "{key}: {out}");

    // What reached the streams, byte for byte.
    for line in [
        "STDIO-1 h\u{e9}llo\n",
        "STDIO-1 options\n",
        "STDIO-1 hex\n",
        "STDIO-1 async\n",
        "STDIO-1 async utf8\n",
        "STDIO-1 order\n",
    ] {
        assert!(contains(stdout, line.as_bytes()), "stdout lacks {line:?}");
    }
    assert!(
        contains(stdout, &[0x5b, 0xff, 0x00, 0xfe, 0x5d, 0x0a]),
        "raw bytes"
    );
    for line in ["STDIO-2 slice\n", "STDIO-2 async\n"] {
        assert!(contains(stderr, line.as_bytes()), "stderr lacks {line:?}");
        assert!(!contains(stdout, line.as_bytes()), "{line:?} on stdout");
    }
    assert!(!contains(stdout, b"xxSTDIO") && !contains(stderr, b"xxSTDIO"));
    assert!(!contains(stderr, b"slice\nyy"));

    // Return values: the bytes written, as Node.
    expect("string", json!({ "value": 15 }));
    expect("bytes", json!({ "value": 6 }));
    expect("slice", json!({ "value": 14 }));
    expect("options", json!({ "value": 16 }));
    expect("hex", json!({ "value": 12 }));
    // Any other descriptor is not open for JavaScript (stdin included).
    for result in out["ebadf"].as_array().unwrap() {
        assert_eq!(result["code"], "EBADF", "{out}");
        assert_eq!(result["errno"], -9, "{out}");
        assert_eq!(result["syscall"], "write", "{out}");
        assert_eq!(
            result["message"], "EBADF: bad file descriptor, write",
            "{out}"
        );
    }
    assert_eq!(out["fdType"]["code"], "ERR_INVALID_ARG_TYPE", "{out}");
    assert_eq!(out["fdRange"]["code"], "ERR_OUT_OF_RANGE", "{out}");
    assert_eq!(out["data"]["code"], "ERR_INVALID_ARG_TYPE", "{out}");
    assert_eq!(out["length"]["code"], "ERR_OUT_OF_RANGE", "{out}");
    assert_eq!(out["positional"]["code"], "ERR_NEXTRS_UNSUPPORTED", "{out}");

    // fs.write: Node's callback arguments, on a later tick.
    expect(
        "async",
        json!({ "code": null, "message": null, "n": 14, "data": "STDIO-1 async\n" }),
    );
    expect(
        "asyncEncoding",
        json!({ "code": null, "message": null, "n": 19, "data": "STDIO-1 async utf8\n" }),
    );
    expect(
        "asyncBuffer",
        json!({ "code": null, "message": null, "n": 14, "data": "buffer" }),
    );
    expect("asyncIsAsync", json!(true));
    assert_eq!(out["asyncEbadf"]["code"], "EBADF", "{out}");
    assert_eq!(out["noCallback"]["code"], "ERR_INVALID_ARG_TYPE", "{out}");

    // The child's streams are pipes: fsync fails with EINVAL, as in Node.
    assert_eq!(out["fsync"]["code"], "EINVAL", "{out}");
    assert_eq!(
        out["fsync"]["message"], "EINVAL: invalid argument, fsync",
        "{out}"
    );
    assert_eq!(out["fsyncAsync"]["code"], "EINVAL", "{out}");
    assert_eq!(out["fsyncEbadf"]["code"], "EBADF", "{out}");
}
