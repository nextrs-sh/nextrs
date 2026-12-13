//! A request body the proxy (middleware) needs is read before the proxy
//! runs, and before the executor's request deadline starts. It has a
//! deadline of its own: a client that never finishes its body gets 408 and
//! a closed connection instead of holding the connection open. Needs the
//! fixture build:
//!
//!   (cd fixtures/next-proxy && npm ci && npx next build)
//!   cargo test -p nextrs-server --test proxy_body -- --ignored

mod common;

use std::time::{Duration, Instant};

use common::{Server, Setup};
use nextrs_runtime::Limits;

fn setup(deadline: Duration) -> Setup {
    Setup {
        limits: Limits {
            request_timeout: Some(deadline),
            ..Limits::default()
        },
        fixture: "next-proxy",
        ..Setup::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires fixtures/next-proxy to be built (npm ci && next build)"]
async fn an_unfinished_body_on_a_proxied_route_ends_at_the_request_deadline() {
    let server = Server::start(setup(Duration::from_secs(2))).await;
    for (what, head, sent) in [
        (
            "declared length",
            "POST /api/echo HTTP/1.1\r\nhost: x\r\ncontent-type: text/plain\r\ncontent-length: 100\r\n\r\n",
            "only part",
        ),
        (
            "chunked",
            "POST /api/echo HTTP/1.1\r\nhost: x\r\ncontent-type: text/plain\r\ntransfer-encoding: chunked\r\n\r\n",
            "4\r\npart\r\n",
        ),
    ] {
        let mut client = server.connect().await;
        client.send(head.as_bytes()).await.unwrap();
        client.send(sent.as_bytes()).await.unwrap();
        let started = Instant::now();
        let response = tokio::time::timeout(Duration::from_secs(15), client.head())
            .await
            .unwrap_or_else(|_| panic!("{what}: no answer 15 s after the body stalled"))
            .unwrap();
        let waited = started.elapsed();
        assert_eq!(response.status, 408, "{what}: {response:?}");
        assert_eq!(
            response.header("x-nextrs-error"),
            Some("request-body-timeout"),
            "{what}"
        );
        assert_eq!(response.header("connection"), Some("close"), "{what}");
        assert!(
            waited >= Duration::from_millis(1500),
            "{what}: answered after {waited:?}"
        );
        assert!(
            client.closed_within(Duration::from_secs(5)).await,
            "{what}: connection stayed open"
        );
    }

    // A body that arrives in time still reaches the proxy and the route.
    let mut client = server.connect().await;
    let body = "hello";
    let request = format!(
        "POST /api/echo HTTP/1.1\r\nhost: x\r\ncontent-type: text/plain\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    );
    client.send(request.as_bytes()).await.unwrap();
    let (head, bytes) = tokio::time::timeout(Duration::from_secs(15), client.response())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(head.status, 200, "{head:?}");
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json["body"], "hello", "{json}");
    assert_eq!(json["proxyRequest"], "set-by-proxy", "{json}");
}
