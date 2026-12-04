//! Executor behaviour that does not depend on Next.js: request isolation
//! through AsyncLocalStorage, streaming, cancellation, failures and the
//! capability boundary. Handlers live in tests/fixtures/handlers/dist.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use nextrs_runtime::{Executor, ExecutorConfig, Limits, RenderRequest, RequestBody, ResponseEvent};

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/handlers")
}

fn executor() -> Arc<Executor> {
    let project = fixture();
    let mut env = BTreeMap::new();
    env.insert("NODE_ENV".to_owned(), "production".to_owned());
    env.insert("NEXTRS_TEST".to_owned(), "1".to_owned());
    Executor::start(ExecutorConfig {
        dist_dir: project.join("dist"),
        project_dir: project,
        workspace_dir: None,
        env,
        bootstrap: None,
        trace_node_api: false,
        limits: Limits::default(),
        network: None,
        cache: None,
        build_route_cache: Vec::new(),
        traced_files: None,
    })
    .expect("executor starts")
}

fn request(entry: &str, headers: &[(&str, &str)]) -> RenderRequest {
    RenderRequest {
        method: "GET".into(),
        url: "/test".into(),
        headers: headers
            .iter()
            .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
            .collect(),
        body: RequestBody::Empty,
        entry: fixture().join("dist").join(entry),
        remote_address: None,
        initial_headers: Vec::new(),
        initial_status: None,
        init_url: None,
        invocation: nextrs_runtime::Invocation::Handler,
    }
}

struct Collected {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
    chunks: usize,
    error: Option<String>,
}

async fn collect(executor: &Executor, request: RenderRequest) -> Collected {
    let mut events = executor.render(request).await.expect("queued");
    let mut out = Collected {
        status: 0,
        headers: Vec::new(),
        body: String::new(),
        chunks: 0,
        error: None,
    };
    while let Some(event) = events.recv().await {
        match event {
            ResponseEvent::Head { status, headers } => {
                out.status = status;
                out.headers = headers;
            }
            ResponseEvent::Chunk(chunk) => {
                out.chunks += 1;
                out.body.push_str(&String::from_utf8_lossy(&chunk));
            }
            ResponseEvent::End => break,
            ResponseEvent::Error(error) => {
                out.error = Some(error);
                break;
            }
        }
    }
    out
}

const CONTEXT_CHECKS: &[&str] = &[
    "sync",
    "setTimeout",
    "setImmediate",
    "nextTick",
    "queueMicrotask",
    "timers/promises",
    "setInterval",
    "node-stream",
    "stream-event",
    "web-stream",
    "event-emitter",
    "after-rejection",
];

fn assert_own_context(body: &str, id: &str) {
    for check in CONTEXT_CHECKS {
        let expected = format!("{check}={id}");
        assert!(
            body.lines().any(|line| line == expected),
            "request {id}: missing `{expected}` in\n{body}"
        );
    }
    for line in body.lines() {
        if let Some((label, value)) = line.split_once('=') {
            match label {
                "outside-resource" | "exit" => assert_eq!(value, "undefined", "{id}: {line}"),
                "snapshot" => assert_eq!(value, id, "{id}: {line}"),
                _ => assert_eq!(value, id, "request {id} saw another context: {line}"),
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn async_local_storage_follows_a_single_request() {
    let executor = executor();
    let response = collect(&executor, request("context.js", &[("x-id", "solo")])).await;
    assert_eq!(response.status, 200, "{}", response.body);
    assert_own_context(&response.body, "solo");
}

/// Hundreds of overlapping requests in one isolate, each suspended at
/// different times. A leak shows up as another request's id.
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_requests_never_observe_each_others_context() {
    let executor = executor();
    for round in 0..3 {
        let mut tasks = Vec::new();
        for i in 0..300 {
            let executor = executor.clone();
            tasks.push(tokio::spawn(async move {
                let id = format!("r{round}-{i}");
                let delay = ((i * 7919) % 23).to_string();
                let response = collect(
                    &executor,
                    request("context.js", &[("x-id", &id), ("x-delay", &delay)]),
                )
                .await;
                (id, response)
            }));
        }
        for task in tasks {
            let (id, response) = task.await.unwrap();
            assert_eq!(response.status, 200, "{id}: {}", response.body);
            assert_own_context(&response.body, &id);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn responses_stream_chunks_with_status_and_repeated_headers() {
    let executor = executor();
    let response = collect(&executor, request("streaming.js", &[])).await;
    assert_eq!(response.status, 201);
    assert_eq!(response.body, "chunk-0\nchunk-1\nchunk-2\n");
    assert!(
        response.chunks >= 3,
        "chunks were coalesced: {}",
        response.chunks
    );
    let cookies: Vec<_> = response
        .headers
        .iter()
        .filter(|(n, _)| n.eq_ignore_ascii_case("set-cookie"))
        .map(|(_, v)| v.as_str())
        .collect();
    assert_eq!(cookies, ["a=1", "b=2"]);
}

/// Dropping the receiver is what the HTTP layer does when a client goes
/// away; the handler must observe `close` before it finished.
#[tokio::test(flavor = "multi_thread")]
async fn dropping_the_response_closes_it_in_javascript() {
    let executor = executor();
    let mut events = executor.render(request("streaming.js", &[])).await.unwrap();
    // Head, then the first chunk.
    assert!(matches!(
        events.recv().await,
        Some(ResponseEvent::Head { .. })
    ));
    assert!(matches!(events.recv().await, Some(ResponseEvent::Chunk(_))));
    drop(events);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let report = collect(&executor, request("report-closed.js", &[])).await;
    assert_eq!(report.body, "1");
}

#[tokio::test(flavor = "multi_thread")]
async fn handler_failures_are_reported_and_the_runtime_survives() {
    let executor = executor();
    let before = collect(
        &executor,
        request("errors.js", &[("x-mode", "before-head")]),
    )
    .await;
    assert_eq!(before.status, 500);
    assert!(
        before
            .headers
            .iter()
            .any(|(n, v)| n == "x-nextrs-error" && v == "handler-exception")
    );

    let after = collect(&executor, request("errors.js", &[("x-mode", "after-head")])).await;
    assert_eq!(after.status, 200);
    assert_eq!(after.body, "partial");
    assert_eq!(after.error.as_deref(), Some("boom after head"));

    let ok = collect(&executor, request("errors.js", &[])).await;
    assert_eq!(ok.body, "ok");
}

#[tokio::test(flavor = "multi_thread")]
async fn unsupported_apis_fail_explicitly() {
    let executor = executor();
    let child = collect(
        &executor,
        request("errors.js", &[("x-mode", "unsupported")]),
    )
    .await;
    assert!(
        child.body.starts_with(
            "ERR_NEXTRS_UNSUPPORTED|[NextRS] node:child_process.spawn is not supported"
        ),
        "{}",
        child.body
    );
    assert!(
        child.body.contains("errors.js"),
        "caller missing: {}",
        child.body
    );
    // Without a network configuration, fetch is denied by policy, as a
    // Node-style network error (TypeError with the reason as its cause).
    let fetch = collect(&executor, request("errors.js", &[("x-mode", "fetch")])).await;
    assert!(
        fetch
            .body
            .starts_with("ERR_NEXTRS_NET_DENIED|TypeError|fetch failed|"),
        "{}",
        fetch.body
    );
}

/// Promises settled inside a vm context (resolved, awaited, rejected with
/// and without a handler, an async function that throws): each behaves as
/// in Node, and the isolate keeps serving. Before, the first rejection in a
/// vm context crashed the process (segmentation fault in deno_core's
/// rejection callback, which read the context's missing realm state).
#[tokio::test(flavor = "multi_thread")]
async fn promises_settled_in_vm_contexts() {
    let executor = executor();
    for _ in 0..3 {
        let response = collect(&executor, request("vm-promises.js", &[])).await;
        assert_eq!(
            response.status, 200,
            "{} {:?}",
            response.body, response.error
        );
        let out: serde_json::Value = serde_json::from_str(&response.body).unwrap();
        assert_eq!(
            out,
            serde_json::json!({
                "resolved": 1, "awaited": 2, "caught": 3, "rejected": "rejected", "thrown": "thrown",
                "late": "late", "importCode": "ERR_VM_DYNAMIC_IMPORT_CALLBACK_MISSING",
                "unhandled": ["unhandled"]
            })
        );
    }
    let response = collect(&executor, request("echo.js", &[])).await;
    assert_eq!(response.status, 200, "{}", response.body);
}

/// node:vm beyond single promises: errors crossing back, callbacks into the
/// main context, import() reached through eval and new Function (refused,
/// nothing loaded), a promise rejected after its context is unreferenced,
/// and many short-lived contexts. The isolate keeps serving throughout.
#[tokio::test(flavor = "multi_thread")]
async fn vm_contexts_keep_their_lifecycle_contained() {
    let executor = executor();
    for _ in 0..3 {
        let response = collect(&executor, request("vm-lifecycle.js", &[])).await;
        assert_eq!(
            response.status, 200,
            "{} {:?}",
            response.body, response.error
        );
        let out: serde_json::Value = serde_json::from_str(&response.body).unwrap();
        assert_eq!(out["syncName"], "TypeError", "{out}");
        // The context's own TypeError, as in Node.
        assert_eq!(out["syncOuterInstance"], false, "{out}");
        assert_eq!(out["syncValue"], "plain", "{out}");
        assert_eq!(out["syntaxName"], "SyntaxError", "{out}");
        assert_eq!(out["callback"], 5, "{out}");
        // Refused as Node refuses import() in a script compiled without
        // an importModuleDynamically callback; no loader is reached.
        for key in ["evalImport", "functionImport", "dataImport"] {
            assert_eq!(
                out[key],
                serde_json::json!({ "error": "ERR_VM_DYNAMIC_IMPORT_CALLBACK_MISSING" }),
                "{key}: {out}"
            );
        }
        assert_eq!(out["orphan"], "orphan", "{out}");
        assert_eq!(out["getterThrows"], "getter", "{out}");
        assert_eq!(out["trapThrows"], "ownKeys", "{out}");
        assert_eq!(out["setterThrows"], "setter", "{out}");
        assert_eq!(out["stackHasScript"], true, "{out}");
        assert_eq!(out["many"], 200, "{out}");
        assert_eq!(out["unhandled"], serde_json::json!([]), "{out}");
    }
    let response = collect(&executor, request("echo.js", &[])).await;
    assert_eq!(response.status, 200, "{}", response.body);
}

#[tokio::test(flavor = "multi_thread")]
async fn application_code_only_reaches_granted_capabilities() {
    let executor = executor();
    let response = collect(&executor, request("capabilities.js", &[])).await;
    let results: BTreeMap<&str, &str> = response
        .body
        .lines()
        .filter_map(|line| line.split_once('='))
        .collect();
    let expect = |name: &str, value: &str| {
        assert_eq!(
            results.get(name).copied(),
            Some(value),
            "{name}\n{}",
            response.body
        );
    };
    expect("read-own", "ok:true");
    expect("read-traversal", "EACCES");
    expect("read-encoded-traversal", "ENOENT");
    expect("read-etc-passwd", "EACCES");
    expect("exists-outside", "ok:false");
    expect("stat-missing-outside", "EACCES");
    expect("require-outside", "MODULE_NOT_FOUND");
    expect("write", "EROFS");
    expect("env-keys", "ok:NEXTRS_TEST,NODE_ENV");
    expect("deno-global", "ok:undefined");
    expect("internal-global", "ok:undefined");
    expect("process-exit", "ERR_NEXTRS_UNSUPPORTED");
    expect("vm-context", "ok:42,undefined,undefined");
    // Reference values computed with Node 22 (first 40 characters).
    expect(
        "crypto-sha256",
        "ok:f5cab92ac3a33a5217dab3bf23991a3de3c5b607",
    );
    expect("crypto-hmac", "ok:InKOg_ANwCSyMVWw_TaA913nV49-eikir4WnCmri");
}

/// node:diagnostics_channel with Node's semantics (channels, stores,
/// tracing channels), node:constants and buffer.constants with this
/// platform's values, node:os host values (a path is not a permission),
/// and Node's shape for the modules NextRS does not implement: members
/// exist (feature detection), constants are real, calls throw
/// ERR_NEXTRS_UNSUPPORTED, unknown names read as undefined.
#[tokio::test(flavor = "multi_thread")]
async fn node_builtins_follow_node() {
    let executor = executor();
    let response = collect(&executor, request("node-builtins.js", &[])).await;
    assert_eq!(
        response.status, 200,
        "{} {:?}",
        response.body, response.error
    );
    let out: serde_json::Value = serde_json::from_str(&response.body).unwrap();
    let expect = |key: &str, value: serde_json::Value| assert_eq!(out[key], value, "{key}: {out}");
    use serde_json::json;
    expect("sameChannel", json!(true));
    expect("before", json!([false, false]));
    expect("after", json!([true, true]));
    expect("seen", json!([[{ "n": 1 }, "nextrs:test"]]));
    expect("unsubscribed", json!([true, false, false]));
    expect("badSubscriber", json!("ERR_INVALID_ARG_TYPE"));
    expect("badName", json!("ERR_INVALID_ARG_TYPE"));
    expect("afterThrow", json!(["x"]));
    expect("reported", json!("subscriber"));
    expect("inStore", json!({ "wrapped": "m" }));
    expect("outsideStore", json!(null));
    expect("unbound", json!([true, false]));
    expect(
        "traceNames",
        json!([
            "tracing:nextrs:trace:start",
            "tracing:nextrs:trace:end",
            "tracing:nextrs:trace:asyncStart",
            "tracing:nextrs:trace:asyncEnd",
            "tracing:nextrs:trace:error"
        ]),
    );
    expect("noSubscribersSync", json!(5));
    expect("sync", json!(5));
    expect("syncError", json!("E_SYNC"));
    expect("promise", json!(42));
    expect("promiseError", json!("async boom"));
    expect("callback", json!(10));
    // Node's publication order for each trace method.
    expect(
        "traceEvents",
        json!([
            ["start", null],
            ["end", 5],
            ["start", null],
            ["error", "sync boom"],
            ["end", "sync boom"],
            ["start", null],
            ["end", null],
            ["asyncStart", 42],
            ["asyncEnd", 42],
            ["start", null],
            ["end", null],
            ["error", "async boom"],
            ["asyncStart", "async boom"],
            ["asyncEnd", "async boom"],
            ["start", null],
            ["end", null],
            ["asyncStart", 10],
            ["asyncEnd", 10]
        ]),
    );
    expect("unsubscribedTrace", json!(true));
    expect("traceHasSubscribers", json!(false));
    expect("constants", json!([2, 15, 0, "number"]));
    expect("bufferConstants", json!(["number", 536870888]));
    expect(
        "os",
        json!({
            "hostname": true, "release": true, "homedir": true, "cpus": true,
            "signals": 9, "errno": 2, "totalmem": "ERR_NEXTRS_UNSUPPORTED", "unknown": null
        }),
    );
    expect("homedirRead", json!("EACCES"));
    expect(
        "shaped",
        json!({
            "httpRequestType": "function", "httpHasRequest": true, "httpStatus": "Not Found",
            "httpMethods": true, "httpUnknown": null, "httpUnknownIn": false,
            "httpRequestCall": "ERR_NEXTRS_UNSUPPORTED", "netConnect": "no error",
            "netSocket": "no error", "netServer": "ERR_NEXTRS_UNSUPPORTED", "dnsNodata": "ENODATA",
            "dnsPromisesLookup": "function", "tlsRootCertificates": "no error",
            "tlsRootCount": 0, "tlsServer": "ERR_NEXTRS_UNSUPPORTED",
            "keys": true
        }),
    );
    // node:assert is itself a function, as in Node, and implemented
    // (assert_follows_node covers it).
    expect(
        "assert",
        json!(["function", "no error", "function", "no error"]),
    );
    expect("sys", json!(true));
    expect("console", json!(true));
    expect(
        "uncloneable",
        json!({
            "clone": "DataCloneError:true",
            "nested": "DataCloneError:true",
            "post": "DataCloneError:true",
            "transfer": "DataCloneError:true",
            "unmarked": "cloned",
            "keys": ["a"],
            "json": "{\"a\":1}",
            "spread": "cloned",
            "primitives": [null, null, null],
            "twice": "DataCloneError:true",
            "prototypes": "cloned",
        }),
    );
}

/// node:assert: the assertions libraries use at run time, with Node's
/// AssertionError fields (code, actual, expected, operator,
/// generatedMessage); Node's first-line messages where they are
/// deterministic. Compared with Node 22 on the same fixture; the
/// source-aware "expression evaluated to a falsy value" text and the deep
/// diffs differ (documented).
#[tokio::test(flavor = "multi_thread")]
async fn assert_follows_node() {
    let executor = executor();
    let response = collect(&executor, request("assert.js", &[])).await;
    assert_eq!(
        response.status, 200,
        "{} {:?}",
        response.body, response.error
    );
    let out: serde_json::Value = serde_json::from_str(&response.body).unwrap();
    use serde_json::{Value, json};
    assert_eq!(out["callable"], true, "{out}");
    assert_eq!(out["okAlias"], true);
    assert_eq!(out["strictSame"], true);
    assert!(
        out["passes"].as_array().unwrap().iter().all(Value::is_null),
        "{}",
        out["passes"]
    );
    let f = &out["failures"];
    let check = |key: &str, operator: &str, actual: Value, expected: Value, generated: bool| {
        let e = &f[key];
        assert_eq!(e["name"], "AssertionError", "{key}: {e}");
        assert_eq!(e["code"], "ERR_ASSERTION", "{key}: {e}");
        assert_eq!(e["operator"], operator, "{key}: {e}");
        if !actual.is_null() {
            assert_eq!(e["actual"], actual, "{key}: {e}");
        }
        if !expected.is_null() {
            assert_eq!(e["expected"], expected, "{key}: {e}");
        }
        assert_eq!(e["generated"], generated, "{key}: {e}");
    };
    check("falsy", "==", json!(0), json!(true), true);
    check("falsyMessage", "==", json!(false), json!(true), false);
    assert_eq!(f["falsyMessage"]["message"], "custom");
    check("noArgs", "==", Value::Null, json!(true), true);
    assert_eq!(
        f["noArgs"]["message"],
        "No value argument passed to `assert.ok()`"
    );
    check("strictEqual", "strictEqual", json!(1), json!(2), true);
    assert_eq!(
        f["strictEqual"]["message"],
        "Expected values to be strictly equal:\n\n1 !== 2\n"
    );
    check(
        "strictEqualMessage",
        "strictEqual",
        json!(1),
        json!(2),
        false,
    );
    assert_eq!(f["strictEqualMessage"]["message"], "nope\n\n1 !== 2\n");
    check("notStrictEqual", "notStrictEqual", json!(1), json!(1), true);
    assert_eq!(
        f["notStrictEqual"]["message"],
        "Expected \"actual\" to be strictly unequal to: 1"
    );
    check(
        "deepStrict",
        "deepStrictEqual",
        json!({"a": 1}),
        json!({"a": "1"}),
        true,
    );
    check(
        "deepStrictProto",
        "deepStrictEqual",
        json!([1]),
        json!({"0": 1, "length": 1}),
        true,
    );
    check("looseEqual", "==", json!(1), json!(2), true);
    assert_eq!(f["looseEqual"]["message"], "1 == 2");
    check("throwsMissing", "throws", Value::Null, Value::Null, false);
    assert_eq!(f["throwsMissing"]["message"], "Missing expected exception.");
    check("throwsWrongType", "throws", Value::Null, Value::Null, true);
    check("throwsRegexMiss", "throws", Value::Null, Value::Null, true);
    check(
        "doesNotThrow",
        "doesNotThrow",
        Value::Null,
        Value::Null,
        false,
    );
    assert_eq!(
        f["doesNotThrow"]["message"],
        "Got unwanted exception.\nActual message: \"boom\""
    );
    check("ifError", "ifError", Value::Null, Value::Null, false);
    assert_eq!(
        f["ifError"]["message"],
        "ifError got unwanted exception: inner"
    );
    check("fail", "fail", Value::Null, Value::Null, true);
    assert_eq!(f["fail"]["message"], "Failed");
    check("failMessage", "fail", Value::Null, Value::Null, false);
    assert_eq!(f["failMessage"]["message"], "explicit");
    check("match", "match", json!("abc"), Value::Null, true);
    check("strictLoose", "strictEqual", json!(1), json!("1"), true);
    // A message that is an Error is thrown as is.
    assert_eq!(
        f["errorMessage"]["name"], "RangeError",
        "{}",
        f["errorMessage"]
    );
    assert_eq!(f["errorMessage"]["message"], "as error");
    assert_eq!(out["rejects"], "ok", "{out}");
    assert_eq!(out["rejectsMissing"], "ERR_ASSERTION");
    assert_eq!(out["doesNotReject"], "ok");
    assert_eq!(out["rejectsBadArg"], "ERR_INVALID_ARG_TYPE");
    assert_eq!(
        out["unsupported"],
        json!([
            "ERR_NEXTRS_UNSUPPORTED",
            "ERR_NEXTRS_UNSUPPORTED",
            "ERR_NEXTRS_UNSUPPORTED"
        ])
    );
    let keys: Vec<&str> = out["keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| k.as_str().unwrap())
        .collect();
    for key in [
        "deepEqual",
        "deepStrictEqual",
        "doesNotMatch",
        "doesNotReject",
        "doesNotThrow",
        "equal",
        "fail",
        "ifError",
        "match",
        "notDeepEqual",
        "notDeepStrictEqual",
        "notEqual",
        "notStrictEqual",
        "ok",
        "rejects",
        "strict",
        "strictEqual",
        "throws",
    ] {
        assert!(keys.contains(&key), "{key} missing: {keys:?}");
    }
}
