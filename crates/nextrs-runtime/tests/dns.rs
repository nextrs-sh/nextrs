//! `node:dns` (`lookup` and `promises.lookup`): names the policy lists
//! resolve through the bounded resolver with the whole answer checked;
//! unlisted names are refused; literals answer without a query; Node's
//! result shapes, orders, error objects and module shape.
mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use nextrs_runtime::{
    AddrRange, Executor, ExecutorConfig, Limits, NetworkConfig, NetworkPolicy, SocketLimits,
};
use serde_json::{Value, json};

fn start() -> Arc<Executor> {
    let mut config: ExecutorConfig = config(Limits {
        isolates: 1,
        stall_timeout: Some(Duration::from_secs(5)),
        ..small_limits()
    });
    config.network = Some(NetworkConfig {
        policy: NetworkPolicy {
            allow: vec![
                "tcp://localhost:5432".parse().unwrap(),
                "tcp://nowhere.invalid:5432".parse().unwrap(),
            ],
            allow_addrs: vec![
                "127.0.0.0/8".parse::<AddrRange>().unwrap(),
                "::1".parse::<AddrRange>().unwrap(),
            ],
        },
        sockets: SocketLimits {
            max_per_isolate: 8,
            connect_timeout: Duration::from_secs(2),
            max_dns_in_flight: 4,
            dns_timeout: Duration::from_secs(5),
        },
        ..NetworkConfig::default()
    });
    Executor::start(config).expect("executor starts")
}

async fn run(executor: &Executor, case: &str) -> Value {
    let mut request = request("dns.js", &[]);
    request.url = format!("/dns?case={case}");
    let out = collect(executor, request).await;
    assert_eq!(out.status, 200, "{case}: {}", out.text());
    let value: Value =
        serde_json::from_slice(&out.body).unwrap_or_else(|_| panic!("{case}: {}", out.text()));
    assert!(value.get("error").is_none(), "{case}: {value}");
    value
}

fn is_loopback(value: &Value) -> bool {
    matches!(value.as_str(), Some("127.0.0.1" | "::1"))
}

#[tokio::test(flavor = "multi_thread")]
async fn listed_names_resolve_with_node_result_shapes() {
    let executor = start();
    let out = run(&executor, "localhost").await;
    let one = &out["one"];
    assert_eq!(one["error"], Value::Null, "{out}");
    assert!(is_loopback(&one["address"]), "{out}");
    assert!(matches!(one["family"].as_u64(), Some(4 | 6)));
    let all = out["all"]["address"].as_array().unwrap();
    assert!(
        !all.is_empty() && all.iter().all(|a| is_loopback(&a["address"])),
        "{out}"
    );
    assert_eq!(out["v4"]["address"], "127.0.0.1");
    assert_eq!(out["v4"]["family"], 4);
    // ::1 depends on the host's localhost entry.
    let v6 = &out["v6"];
    assert!(
        (v6["address"] == "::1" && v6["family"] == 6) || v6["error"]["code"] == "ENOTFOUND",
        "{out}"
    );
    assert_eq!(out["promise"].as_array().unwrap().len(), all.len());
    assert!(is_loopback(&out["promiseOne"]["address"]));
    assert_eq!(out["sameModule"], true);
    let metrics = executor.metrics().sockets;
    assert!(
        metrics
            .dns_lookups
            .iter()
            .any(|(r, n)| *r == "ok" && *n >= 5),
        "{metrics:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn literals_and_empty_names_answer_without_a_query() {
    let executor = start();
    let out = run(&executor, "literals").await;
    assert_eq!(out["v4"]["address"], "127.0.0.1", "{out}");
    assert_eq!(out["v4"]["family"], 4);
    assert_eq!(out["v6"]["address"], "::1");
    assert_eq!(out["v6"]["family"], 6);
    assert_eq!(
        out["mappedAll"]["address"],
        json!([{ "address": "::ffff:127.0.0.1", "family": 6 }])
    );
    assert_eq!(out["empty"]["address"], Value::Null);
    assert_eq!(out["empty"]["family"], 4);
    assert_eq!(out["emptyAll"]["address"], json!([]));
    assert_eq!(out["promiseEmpty"], json!({ "address": null, "family": 4 }));
    let metrics = executor.metrics().sockets;
    assert!(
        metrics.dns_lookups.iter().all(|(_, n)| *n == 0),
        "literals must not query: {metrics:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_names_fail_as_getaddrinfo_does() {
    let executor = start();
    let out = run(&executor, "notFound").await;
    for error in [&out["cb"]["error"], &out["promise"]] {
        // ETIMEDOUT when the host's resolver drops `.invalid` queries.
        assert!(
            matches!(
                error["code"].as_str(),
                Some("ENOTFOUND" | "EAI_AGAIN" | "ETIMEDOUT")
            ),
            "{out}"
        );
        assert_eq!(error["syscall"], "getaddrinfo");
        assert_eq!(error["hostname"], "nowhere.invalid");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .starts_with("getaddrinfo "),
            "{out}"
        );
        if error["code"] == "ENOTFOUND" {
            assert_eq!(error["errno"], -3008);
        }
    }
}

/// Only listed names may be looked up: a lookup is not a way to send data
/// to arbitrary domains.
#[tokio::test(flavor = "multi_thread")]
async fn unlisted_names_are_refused_before_any_query() {
    let executor = start();
    let out = run(&executor, "denied").await;
    assert_eq!(out["cb"]["error"]["code"], "ERR_NEXTRS_NET_DENIED", "{out}");
    assert_eq!(out["cb"]["error"]["syscall"], "getaddrinfo");
    assert_eq!(out["cb"]["error"]["hostname"], "unlisted.example");
    assert_eq!(out["promise"]["code"], "ERR_NEXTRS_NET_DENIED");
    assert_eq!(out["literalPrivate"]["address"], "10.0.0.1");
    let metrics = executor.metrics().sockets;
    assert!(
        metrics
            .dns_lookups
            .iter()
            .any(|(r, n)| *r == "denied" && *n == 2),
        "{metrics:?}"
    );
    assert!(
        metrics
            .dns_lookups
            .iter()
            .any(|(r, n)| *r == "ok" && *n == 0),
        "{metrics:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn result_order_follows_node_options() {
    let executor = start();
    let out = run(&executor, "order").await;
    assert_eq!(out["before"], "verbatim", "{out}");
    assert_eq!(out["changed"], "ipv6first");
    assert_eq!(out["badOrder"], "TypeError:ERR_INVALID_ARG_VALUE");
    let families = |key: &str| -> Vec<u64> {
        out[key]["address"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["family"].as_u64().unwrap())
            .collect()
    };
    let v4first = families("v4first");
    let v6first = families("v6first");
    assert!(v4first.windows(2).all(|w| w[0] <= w[1]), "{v4first:?}");
    assert!(v6first.windows(2).all(|w| w[0] >= w[1]), "{v6first:?}");
    assert_eq!(families("afterDefault"), v6first);
    assert_eq!(families("verbatim").len(), v4first.len());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_module_keeps_node_shape_for_what_is_unsupported() {
    let executor = start();
    let out = run(&executor, "shape").await;
    assert_eq!(
        out["constants"],
        json!(["ENOTFOUND", "ENODATA", "ETIMEOUT", 32, 8, 16]),
        "{out}"
    );
    assert!(
        out["types"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t == "function"),
        "{out}"
    );
    assert!(
        out["promisesTypes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t == "function"),
        "{out}"
    );
    for key in ["resolve", "resolveSrv", "resolver", "promisesResolve"] {
        assert_eq!(
            out[key], "NextRSUnsupportedError:ERR_NEXTRS_UNSUPPORTED",
            "{key}: {out}"
        );
    }
    assert_eq!(out["badFamily"], "TypeError:ERR_INVALID_ARG_VALUE");
    assert_eq!(out["lowerFamily"], "TypeError:ERR_INVALID_ARG_VALUE");
    assert_eq!(out["badAll"], "TypeError:ERR_INVALID_ARG_TYPE");
    assert_eq!(out["stringOptions"], "TypeError:ERR_INVALID_ARG_TYPE");
    assert_eq!(out["promiseSyncThrow"], "TypeError:ERR_INVALID_ARG_VALUE");
    assert_eq!(out["badHostname"], "TypeError:ERR_INVALID_ARG_TYPE");
    assert_eq!(out["noCallback"], "TypeError:ERR_INVALID_ARG_TYPE");
    assert_eq!(out["servers"], json!([]));
}

/// The callback runs in the caller's async context (Node creates its
/// request wrap at call time); the promise form keeps it as any promise.
#[tokio::test(flavor = "multi_thread")]
async fn callbacks_keep_the_callers_async_context() {
    let executor = start();
    let out = run(&executor, "context").await;
    assert_eq!(out["inCallback"], "r1", "{out}");
    assert_eq!(out["literal"], "r1");
    assert_eq!(out["afterPromise"], "r1");
}

/// Lookups need a network rule for the name, of any scheme: a fetch-only
/// policy resolves its listed names, and connects stay refused.
#[tokio::test(flavor = "multi_thread")]
async fn fetch_only_rules_allow_lookups_of_their_names() {
    let mut config: ExecutorConfig = config(Limits {
        isolates: 1,
        stall_timeout: Some(Duration::from_secs(5)),
        ..small_limits()
    });
    config.network = Some(NetworkConfig {
        policy: NetworkPolicy {
            allow: vec!["http://localhost:8080".parse().unwrap()],
            allow_addrs: vec![
                "127.0.0.0/8".parse::<AddrRange>().unwrap(),
                "::1".parse::<AddrRange>().unwrap(),
            ],
        },
        ..NetworkConfig::default()
    });
    let executor = Executor::start(config).expect("executor starts");
    let out = run(&executor, "fetchRule").await;
    assert_eq!(out["ok"]["error"], Value::Null, "{out}");
    assert!(!out["ok"]["address"].as_array().unwrap().is_empty());
    let out = run(&executor, "denied").await;
    assert_eq!(out["cb"]["error"]["code"], "ERR_NEXTRS_NET_DENIED", "{out}");
}
