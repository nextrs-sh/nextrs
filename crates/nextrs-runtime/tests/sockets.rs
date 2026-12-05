//! `node:net` through the socket capability, against TCP servers started by
//! each test (no public services). Covers the policy from JavaScript
//! (default deny, `tcp://` rules only, address checks, destinations never
//! contacted), Node's event order and error shapes, backpressure, timeouts,
//! caps, cancellation, async context, metrics, and cleanup when the isolate
//! is replaced or the executor stops.
mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::*;
use nextrs_runtime::{
    AddrRange, Executor, ExecutorConfig, Limits, NetworkConfig, NetworkPolicy, SocketLimits,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

// ---------------------------------------------------------------------------
// Servers
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Counts {
    accepted: AtomicUsize,
    /// Connections whose read side reached EOF or failed (the client closed).
    closed: AtomicUsize,
}

#[derive(Clone, Copy)]
enum Kind {
    /// Echoes bytes; half-closes after the client half-closes.
    Echo,
    /// Writes without end.
    Flood,
    /// Accepts and reads, never writes.
    Silent,
    /// Writes "hello" and closes.
    Greet,
    /// Reads once, then closes with a reset.
    Reset,
}

async fn serve(kind: Kind) -> (SocketAddr, Arc<Counts>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let counts = Arc::new(Counts::default());
    let shared = counts.clone();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            shared.accepted.fetch_add(1, Ordering::SeqCst);
            let counts = shared.clone();
            tokio::spawn(async move {
                handle(kind, stream).await;
                counts.closed.fetch_add(1, Ordering::SeqCst);
            });
        }
    });
    (addr, counts)
}

async fn handle(kind: Kind, mut stream: TcpStream) {
    let _ = stream.set_nodelay(true);
    match kind {
        Kind::Echo => {
            let (mut r, mut w) = stream.split();
            let _ = tokio::io::copy(&mut r, &mut w).await;
            let _ = w.shutdown().await;
        }
        Kind::Flood => {
            // Paced at ~64 MB/s: enough to fill the receive window while
            // the client is paused, without a GC storm when it is not.
            let chunk = vec![0x41u8; 64 * 1024];
            while stream.write_all(&chunk).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
        Kind::Silent => {
            let mut buf = [0u8; 1024];
            while matches!(stream.read(&mut buf).await, Ok(n) if n > 0) {}
        }
        Kind::Greet => {
            let _ = stream.write_all(b"hello").await;
            let _ = stream.shutdown().await;
            // Wait for the client's FIN so the close is orderly.
            let mut buf = [0u8; 64];
            while matches!(stream.read(&mut buf).await, Ok(n) if n > 0) {}
        }
        Kind::Reset => {
            let mut buf = [0u8; 64];
            let _ = stream.read(&mut buf).await;
            let _ = socket2::SockRef::from(&stream).set_linger(Some(Duration::ZERO));
            drop(stream);
        }
    }
}

struct Servers {
    echo: SocketAddr,
    flood: SocketAddr,
    silent: SocketAddr,
    greet: SocketAddr,
    reset: SocketAddr,
    /// Listening, but no rule names it.
    denied: SocketAddr,
    /// Listening, allowed for http only.
    http_only: SocketAddr,
    /// Nothing listens.
    closed: SocketAddr,
    counts: Vec<(&'static str, Arc<Counts>)>,
}

impl Servers {
    async fn start() -> Self {
        let (echo, c1) = serve(Kind::Echo).await;
        let (flood, c2) = serve(Kind::Flood).await;
        let (silent, c3) = serve(Kind::Silent).await;
        let (greet, c4) = serve(Kind::Greet).await;
        let (reset, c5) = serve(Kind::Reset).await;
        let (denied, c6) = serve(Kind::Silent).await;
        let (http_only, c7) = serve(Kind::Silent).await;
        let closed = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap()
        };
        Self {
            echo,
            flood,
            silent,
            greet,
            reset,
            denied,
            http_only,
            closed,
            counts: vec![
                ("echo", c1),
                ("flood", c2),
                ("silent", c3),
                ("greet", c4),
                ("reset", c5),
                ("denied", c6),
                ("http_only", c7),
            ],
        }
    }

    fn accepted(&self, name: &str) -> usize {
        self.counts
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, c)| c.accepted.load(Ordering::SeqCst))
            .unwrap()
    }

    fn closed(&self, name: &str) -> usize {
        self.counts
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, c)| c.closed.load(Ordering::SeqCst))
            .unwrap()
    }

    fn network(&self, max_sockets: usize) -> NetworkConfig {
        let tcp = |addr: SocketAddr| format!("tcp://127.0.0.1:{}", addr.port());
        NetworkConfig {
            policy: NetworkPolicy {
                allow: [
                    self.echo,
                    self.flood,
                    self.silent,
                    self.greet,
                    self.reset,
                    self.closed,
                ]
                .into_iter()
                .map(|addr| tcp(addr).parse().unwrap())
                .chain([
                    format!("http://127.0.0.1:{}", self.http_only.port())
                        .parse()
                        .unwrap(),
                    format!("tcp://nowhere.invalid:{}", self.echo.port())
                        .parse()
                        .unwrap(),
                ])
                .collect(),
                allow_addrs: vec!["127.0.0.1".parse::<AddrRange>().unwrap()],
            },
            sockets: SocketLimits {
                max_per_isolate: max_sockets,
                connect_timeout: Duration::from_secs(2),
                max_dns_in_flight: 4,
                dns_timeout: Duration::from_secs(2),
            },
            ..NetworkConfig::default()
        }
    }

    fn headers(&self) -> Vec<(String, String)> {
        [
            ("x-echo", self.echo),
            ("x-flood", self.flood),
            ("x-silent", self.silent),
            ("x-greet", self.greet),
            ("x-reset", self.reset),
            ("x-denied", self.denied),
            ("x-http-only", self.http_only),
            ("x-closed", self.closed),
        ]
        .into_iter()
        .map(|(name, addr)| (name.to_owned(), format!("127.0.0.1:{}", addr.port())))
        .collect()
    }
}

// ---------------------------------------------------------------------------
// Executor
// ---------------------------------------------------------------------------

fn start(network: Option<NetworkConfig>) -> Arc<Executor> {
    // Sixteen executors run in parallel in this file, some flooding
    // sockets: the 500 ms stall watchdog of `small_limits` would misfire
    // under that load, and nothing here tests it.
    let mut config: ExecutorConfig = config(Limits {
        isolates: 1,
        stall_timeout: Some(Duration::from_secs(5)),
        ..small_limits()
    });
    config.network = network;
    Executor::start(config).expect("executor starts")
}

async fn run(executor: &Executor, servers: &Servers, case: &str) -> Value {
    let mut request = request("sockets.js", &[]);
    request.url = format!("/sockets?case={case}");
    request.headers = servers.headers();
    let out = collect(executor, request).await;
    assert_eq!(out.status, 200, "{case}: {}", out.text());
    let value: Value =
        serde_json::from_slice(&out.body).unwrap_or_else(|_| panic!("{case}: {}", out.text()));
    assert!(
        value.get("error").is_none()
            || case == "refused"
            || case == "denied"
            || case == "deniedHttpRule"
            || case == "reset"
            || case == "dnsError",
        "{case}: {value}"
    );
    value
}

fn events(value: &Value) -> Vec<String> {
    value["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e.as_str().unwrap().to_owned())
        .collect()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// connect, ready, data, finish, end, close(false): the order Node emits
/// for a request, a reply and a client-initiated end; state fields follow.
#[tokio::test(flavor = "multi_thread")]
async fn echo_round_trip_follows_node_event_order() {
    let servers = Servers::start().await;
    let executor = start(Some(servers.network(8)));
    let out = run(&executor, &servers, "echo").await;
    assert_eq!(
        events(&out),
        ["connect", "ready", "data:4", "finish", "end", "close:false"],
        "{out}"
    );
    assert_eq!(out["received"], "ping");
    assert_eq!(out["wrote"], true);
    assert_eq!(out["bytesRead"], 4);
    assert_eq!(out["bytesWritten"], 4);
    assert_eq!(out["destroyed"], true);
    let states = &out["states"];
    assert_eq!(states["afterConnectCall"], "opening");
    assert_eq!(states["pending"], true);
    assert_eq!(states["connecting"], true);
    assert_eq!(states["connected"], "open");
    assert_eq!(states["connectingAfter"], false);
    assert_eq!(states["remoteFamily"], "IPv4");
    assert_eq!(states["remotePort"], servers.echo.port());
    assert_eq!(states["localAddressIsRemote"], true);
    assert_eq!(states["address"], json!(["address", "family", "port"]));
    assert_eq!(states["afterData"], "open");
    assert_eq!(states["closed"], "closed");
    assert!(
        eventually(Duration::from_secs(2), async || servers.accepted("echo")
            == 1)
        .await
    );
    let metrics = executor.metrics().sockets;
    assert_eq!(metrics.connects, 1);
    assert_eq!(metrics.open, 0);
    assert_eq!(metrics.bytes_read, 4);
    assert_eq!(metrics.bytes_written, 4);
    assert_eq!(metrics.connect_count, 1);
    // An orderly close is attributed to whichever side's FIN was seen
    // first (the peer's EOF arrives before JavaScript closes the id).
    assert_eq!(
        metrics.closed.iter().map(|(_, n)| *n).sum::<u64>(),
        1,
        "{metrics:?}"
    );
    assert!(
        metrics
            .closed
            .iter()
            .any(|(by, n)| matches!(*by, "local" | "remote") && *n == 1),
        "{metrics:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn writes_before_connect_are_queued() {
    let servers = Servers::start().await;
    let executor = start(Some(servers.network(8)));
    let out = run(&executor, &servers, "writeBeforeConnect").await;
    assert_eq!(out["received"], "abc", "{out}");
    assert_eq!(out["pendingBefore"], true);
    let ev = events(&out);
    assert_eq!(&ev[..2], ["connect", "ready"], "{ev:?}");
    assert_eq!(ev.last().unwrap(), "close:false");
}

/// The peer writes and closes: data, end, then the automatic end()
/// (allowHalfOpen false) finishes and the socket closes without error.
#[tokio::test(flavor = "multi_thread")]
async fn peer_close_ends_then_finishes() {
    let servers = Servers::start().await;
    let executor = start(Some(servers.network(8)));
    let out = run(&executor, &servers, "greet").await;
    assert_eq!(
        events(&out),
        ["connect", "ready", "data:5", "end", "finish", "close:false"],
        "{out}"
    );
    assert_eq!(out["received"], "hello");
    assert_eq!(out["allowHalfOpen"], false);
    assert_eq!(out["readyState"], "closed");

    let out = run(&executor, &servers, "halfOpen").await;
    assert_eq!(out["state"]["readyState"], "writeOnly", "{out}");
    assert_eq!(out["state"]["writable"], true);
    assert_eq!(out["state"]["readable"], false);
    assert_eq!(out["stillOpen"], true);
    let ev = events(&out);
    assert_eq!(
        ev,
        ["connect", "ready", "data:5", "end", "finish", "close:false"],
        "{ev:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn connection_refused_has_node_error_shape() {
    let servers = Servers::start().await;
    let executor = start(Some(servers.network(8)));
    let out = run(&executor, &servers, "refused").await;
    assert_eq!(events(&out), ["error:ECONNREFUSED", "close:true"], "{out}");
    let error = &out["error"];
    assert_eq!(error["code"], "ECONNREFUSED");
    assert_eq!(error["errno"], -111);
    assert_eq!(error["syscall"], "connect");
    assert_eq!(error["address"], "127.0.0.1");
    assert_eq!(error["port"], servers.closed.port());
    assert_eq!(
        error["message"],
        format!("connect ECONNREFUSED 127.0.0.1:{}", servers.closed.port())
    );
    assert_eq!(out["connecting"], false);
    assert_eq!(out["destroyed"], true);
    let metrics = executor.metrics().sockets;
    assert!(
        metrics
            .failures
            .iter()
            .any(|(r, n)| *r == "refused" && *n == 1),
        "{metrics:?}"
    );
    assert_eq!(metrics.open, 0);
}

/// Destinations no tcp rule allows are refused before anything is sent:
/// unlisted ports, http-only rules, loopback spellings, metadata and
/// private addresses. The listeners' accept counts stay at zero.
#[tokio::test(flavor = "multi_thread")]
async fn denied_destinations_are_never_contacted() {
    let servers = Servers::start().await;
    let executor = start(Some(servers.network(8)));
    let out = run(&executor, &servers, "denied").await;
    assert_eq!(
        events(&out),
        ["error:ERR_NEXTRS_NET_DENIED", "close:true"],
        "{out}"
    );
    assert_eq!(out["error"]["code"], "ERR_NEXTRS_NET_DENIED");
    assert_eq!(out["error"]["syscall"], "connect");
    assert_eq!(out["error"]["address"], "127.0.0.1");
    assert_eq!(out["error"]["port"], servers.denied.port());
    assert_eq!(
        out["error"]["message"],
        format!(
            "tcp://127.0.0.1:{} is not allowed by the NextRS network policy",
            servers.denied.port()
        )
    );

    // Refused at once, the connect still fails in a later turn, as Node's
    // do: a client that inspects the socket and adds its 'error' listener
    // when a promise settles (ioredis) sees it connecting, then the error.
    // (A connect failing in a microtask left ioredis with "Connection is
    // closed." and no cause.)
    let out = run(&executor, &servers, "connectStateAfterCreation").await;
    for name in ["refused", "denied"] {
        assert_eq!(out[name]["connecting"], true, "{name}: {out}");
        assert_eq!(out[name]["destroyed"], false, "{name}: {out}");
    }
    assert_eq!(out["refused"]["error"], "ECONNREFUSED", "{out}");
    assert_eq!(out["denied"]["error"], "ERR_NEXTRS_NET_DENIED", "{out}");

    let out = run(&executor, &servers, "deniedHttpRule").await;
    assert_eq!(out["error"]["code"], "ERR_NEXTRS_NET_DENIED", "{out}");

    let before = servers.accepted("echo");
    let out = run(&executor, &servers, "deniedLiteral").await;
    for (host, code) in out.as_object().unwrap() {
        assert_eq!(code, "ERR_NEXTRS_NET_DENIED", "{host}");
    }
    assert_eq!(out.as_object().unwrap().len(), 8);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        servers.accepted("denied"),
        0,
        "an unlisted port was contacted"
    );
    assert_eq!(
        servers.accepted("http_only"),
        0,
        "an http rule allowed a socket"
    );
    assert_eq!(
        servers.accepted("echo"),
        before,
        "another host reached a listed port"
    );
    let metrics = executor.metrics().sockets;
    assert!(
        metrics
            .failures
            .iter()
            // denied, connectStateAfterCreation, deniedHttpRule and the
            // eight spellings of deniedLiteral.
            .any(|(r, n)| *r == "denied" && *n == 11),
        "{metrics:?}"
    );
    assert_eq!(metrics.open, 0);

    // The same address in another spelling is the listed address.
    let out = run(&executor, &servers, "allowedLiteral").await;
    for (host, address) in out.as_object().unwrap() {
        assert_eq!(address, "127.0.0.1", "{host}: {out}");
    }
    assert!(
        eventually(Duration::from_secs(2), async || servers.accepted("echo")
            == before + 3)
        .await
    );
}

/// Without a network configuration, or without a tcp rule for the
/// destination, the module loads and connecting fails with
/// ERR_NEXTRS_NET_DENIED (naming the flag when nothing is configured).
#[tokio::test(flavor = "multi_thread")]
async fn without_tcp_rules_sockets_are_denied() {
    let servers = Servers::start().await;
    for (i, network) in [
        None,
        Some(NetworkConfig {
            policy: NetworkPolicy {
                allow: vec![
                    format!("http://127.0.0.1:{}", servers.echo.port())
                        .parse()
                        .unwrap(),
                ],
                allow_addrs: vec!["127.0.0.1".parse::<AddrRange>().unwrap()],
            },
            ..NetworkConfig::default()
        }),
    ]
    .into_iter()
    .enumerate()
    {
        let executor = start(network);
        let out = run(&executor, &servers, "denied").await;
        assert_eq!(out["error"]["code"], "ERR_NEXTRS_NET_DENIED", "{out}");
        let message = out["error"]["message"].as_str().unwrap();
        if i == 0 {
            assert!(message.contains("--net-allow"), "{out}");
        } else {
            assert!(
                message.contains("not allowed by the NextRS network policy"),
                "{out}"
            );
        }
        let out = run(&executor, &servers, "badArgs").await;
        assert_eq!(out["isIP"][0], 4, "{out}");
    }
    assert_eq!(servers.accepted("denied"), 0);
    assert_eq!(servers.accepted("echo"), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_per_isolate_cap_fails_extra_connects_at_once() {
    let servers = Servers::start().await;
    let executor = start(Some(servers.network(8)));
    let out = run(&executor, &servers, "limit").await;
    assert_eq!(out["connected"], 8, "{out}");
    assert_eq!(out["limited"], 4);
    assert_eq!(out["other"], json!([]));
    assert_eq!(out["afterClose"], "connected");
    assert!(
        eventually(Duration::from_secs(2), async || executor
            .metrics()
            .sockets
            .open
            == 0)
        .await,
        "{:?}",
        executor.metrics().sockets
    );
    let metrics = executor.metrics().sockets;
    assert!(
        metrics
            .failures
            .iter()
            .any(|(r, n)| *r == "limit" && *n == 4),
        "{metrics:?}"
    );
}

/// setTimeout emits 'timeout' only, after idle time; reads and writes
/// refresh it; the socket stays open until the application acts.
#[tokio::test(flavor = "multi_thread")]
async fn idle_timeout_is_an_event_only() {
    let servers = Servers::start().await;
    let executor = start(Some(servers.network(8)));
    let out = run(&executor, &servers, "timeout").await;
    let ev = events(&out);
    assert_eq!(ev.iter().filter(|e| *e == "timeout").count(), 2, "{ev:?}");
    assert_eq!(ev.last().unwrap(), "close:false");
    let elapsed = out["elapsed"].as_u64().unwrap();
    assert!((140..1000).contains(&elapsed), "{elapsed}");
    assert_eq!(out["open"], true);
    let second = out["second"].as_u64().unwrap();
    assert!(
        (850..1500).contains(&second),
        "the write did not refresh the timer: {second}"
    );
    assert_eq!(out["timeoutValue"], 0);
}

/// A paused socket reads nothing more from the kernel (bytesRead stops),
/// so the peer is flow-controlled; resume continues.
#[tokio::test(flavor = "multi_thread")]
async fn pause_stops_reading_and_resume_continues() {
    let servers = Servers::start().await;
    let executor = start(Some(servers.network(8)));
    let out = run(&executor, &servers, "pauseResume").await;
    assert_eq!(out["grewWhilePaused"], 0, "{out}");
    assert_eq!(out["resumedGrowth"], true);
    assert_eq!(out["bufferedAtMostOneChunk"], true);
    assert_eq!(out["destroyed"], true);
    assert!(
        eventually(Duration::from_secs(2), async || servers.closed("flood")
            == 1)
        .await,
        "the flood server did not see the close"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cork_and_large_transfers_keep_order_and_integrity() {
    let servers = Servers::start().await;
    let executor = start(Some(servers.network(8)));
    let out = run(&executor, &servers, "cork").await;
    assert_eq!(out["received"], "part0|part1|part2|part3|part4|", "{out}");
    assert_eq!(out["beforeUncork"], 30);
    let out = run(&executor, &servers, "large").await;
    assert_eq!(out["received"], 1024 * 1024, "{out}");
    assert_eq!(out["match"], true);
    assert_eq!(out["sawBackpressure"], true);
    assert_eq!(out["drains"], true);
    assert_eq!(out["bytesWritten"], 1024 * 1024);
    assert_eq!(out["bytesRead"], 1024 * 1024);
    let metrics = executor.metrics().sockets;
    assert_eq!(metrics.bytes_read, 1024 * 1024 + 30);
    assert_eq!(metrics.bytes_written, 1024 * 1024 + 30);
}

#[tokio::test(flavor = "multi_thread")]
async fn destroy_cancels_a_pending_connect_and_a_socket_may_reconnect() {
    let servers = Servers::start().await;
    let executor = start(Some(servers.network(8)));
    let out = run(&executor, &servers, "destroyWhileConnecting").await;
    assert_eq!(events(&out), ["close:false"], "{out}");
    assert_eq!(out["state"], "opening");
    assert_eq!(out["destroyed"], true);
    assert_eq!(out["connecting"], false);
    let out = run(&executor, &servers, "reconnect").await;
    assert_eq!(
        events(&out),
        [
            "connect",
            "ready",
            "close:false",
            "--",
            "connect",
            "ready",
            "data:5",
            "finish",
            "end",
            "close:false"
        ],
        "{out}"
    );
    assert_eq!(out["received"], "again");
    assert!(
        eventually(Duration::from_secs(2), async || executor
            .metrics()
            .sockets
            .open
            == 0)
        .await
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn socket_options_and_argument_validation_follow_node() {
    let servers = Servers::start().await;
    let executor = start(Some(servers.network(8)));
    let out = run(&executor, &servers, "options").await;
    assert_eq!(out["chain"], json!([true, true, true, true, true]), "{out}");
    assert_eq!(out["after"], json!([true, true, true]));
    assert_eq!(out["received"], "opts");
    let out = run(&executor, &servers, "badArgs").await;
    assert_eq!(out["badPort"], "RangeError:ERR_SOCKET_BAD_PORT", "{out}");
    assert_eq!(out["negativePort"], "RangeError:ERR_SOCKET_BAD_PORT");
    assert_eq!(out["noPort"], "TypeError:ERR_MISSING_ARGS");
    assert_eq!(out["badFamily"], "TypeError:ERR_INVALID_ARG_VALUE");
    assert_eq!(out["path"], "NextRSUnsupportedError:ERR_NEXTRS_UNSUPPORTED");
    assert_eq!(
        out["localAddress"],
        "NextRSUnsupportedError:ERR_NEXTRS_UNSUPPORTED"
    );
    assert_eq!(
        out["localPort"],
        "NextRSUnsupportedError:ERR_NEXTRS_UNSUPPORTED"
    );
    assert_eq!(out["localUnset"], "no error");
    assert_eq!(out["fd"], "NextRSUnsupportedError:ERR_NEXTRS_UNSUPPORTED");
    assert_eq!(
        out["server"],
        "NextRSUnsupportedError:ERR_NEXTRS_UNSUPPORTED"
    );
    assert_eq!(out["isIP"], json!([4, 6, 6, 6, 0, 0, 0, 0, 0, 6, 6, 0, 0]));
    assert_eq!(out["isIPv4"], json!([true, false, false]));
    assert_eq!(out["isIPv6"], json!([true, false, false]));
    assert_eq!(
        out["exports"],
        json!([
            "function", "function", "function", "function", "function", "function", "function",
            "function", "function", "function", "function"
        ])
    );
}

/// Code awaiting the socket keeps its AsyncLocalStorage store; the socket's
/// own callbacks run outside any request store (so a pooled connection
/// retains no request). Documented difference from Node.
#[tokio::test(flavor = "multi_thread")]
async fn socket_callbacks_do_not_retain_the_request_store() {
    let servers = Servers::start().await;
    let executor = start(Some(servers.network(8)));
    let out = run(&executor, &servers, "context").await;
    assert_eq!(out["inConnect"], Value::Null, "{out}");
    assert_eq!(out["inData"], Value::Null);
    assert_eq!(out["afterAwaitConnect"], "r1");
    assert_eq!(out["afterAwaitData"], "r1");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reset_by_the_peer_is_an_econnreset_error() {
    let servers = Servers::start().await;
    let executor = start(Some(servers.network(8)));
    let out = run(&executor, &servers, "reset").await;
    let ev = events(&out);
    assert_eq!(&ev[..2], ["connect", "ready"], "{ev:?}");
    assert!(
        ev.contains(&"error:ECONNRESET".to_owned()) || ev.contains(&"error:EPIPE".to_owned()),
        "{ev:?}"
    );
    assert_eq!(ev.last().unwrap(), "close:true");
    assert!(
        matches!(out["error"]["code"].as_str(), Some("ECONNRESET" | "EPIPE")),
        "{out}"
    );
    let out = run(&executor, &servers, "abort").await;
    assert_eq!(out["errorName"], "AbortError", "{out}");
    assert_eq!(events(&out).last().unwrap(), "close:true");
}

/// Sockets left open by JavaScript close when the isolate is replaced: the
/// gauge returns to zero, the peers see the close, nothing leaks into the
/// new isolate.
#[tokio::test(flavor = "multi_thread")]
async fn isolate_replacement_closes_open_sockets() {
    let servers = Servers::start().await;
    let executor = start(Some(servers.network(8)));
    let out = run(&executor, &servers, "leak").await;
    assert_eq!(out["open"], 4, "{out}");
    assert_eq!(executor.metrics().sockets.open, 4);
    assert!(
        eventually(Duration::from_secs(2), async || servers.accepted("silent")
            == 4)
        .await,
        "{}",
        servers.accepted("silent")
    );
    let before = whoami(&executor).await;
    let failing = collect(&executor, request("faults.js", &[("x-mode", "uncaught")])).await;
    assert!(!failing.ended || failing.status == 200, "{failing:?}");
    assert!(
        eventually(Duration::from_secs(5), async || executor
            .metrics()
            .ready_executors()
            == 1
            && executor.metrics().executors[0].generation == 2)
        .await,
        "isolate not restarted: {:?}",
        executor.metrics().executors
    );
    let after = whoami(&executor).await;
    assert_ne!(
        before.split_once(':').unwrap().0,
        after.split_once(':').unwrap().0
    );
    assert!(
        eventually(Duration::from_secs(5), async || executor
            .metrics()
            .sockets
            .open
            == 0)
        .await,
        "{:?}",
        executor.metrics().sockets
    );
    assert!(
        eventually(Duration::from_secs(5), async || servers.closed("silent")
            == 4)
        .await,
        "peers did not see the close: {}",
        servers.closed("silent")
    );
    let metrics = executor.metrics().sockets;
    assert!(
        metrics
            .closed
            .iter()
            .any(|(by, n)| *by == "isolate" && *n == 4),
        "{metrics:?}"
    );
    // The new isolate connects again as if nothing happened.
    let out = run(&executor, &servers, "echo").await;
    assert_eq!(out["received"], "ping");
}

/// Stopping the executor with pool connections open closes them promptly:
/// open sockets never hold up shutdown.
#[tokio::test(flavor = "multi_thread")]
async fn shutdown_closes_open_sockets() {
    let servers = Servers::start().await;
    let executor = start(Some(servers.network(8)));
    let out = run(&executor, &servers, "leak").await;
    assert_eq!(out["open"], 4, "{out}");
    let started = std::time::Instant::now();
    executor.shutdown();
    drop(executor);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert!(
        eventually(Duration::from_secs(3), async || servers.closed("silent")
            == 4)
        .await,
        "peers did not see the close: {}",
        servers.closed("silent")
    );
}

/// A reconnect after a failed connect, or right after destroy(), is a new
/// attempt: the old attempt's outcome never closes or errors the new one.
#[tokio::test(flavor = "multi_thread")]
async fn reconnecting_after_a_failure_starts_a_fresh_attempt() {
    let servers = Servers::start().await;
    let executor = start(Some(servers.network(8)));
    let out = run(&executor, &servers, "reconnectAfterFailure").await;
    assert_eq!(
        events(&out),
        [
            "error:ECONNREFUSED",
            "close:true",
            "--reconnect",
            "connect",
            "ready",
            "data:13",
            "finish",
            "end",
            "close:false"
        ],
        "{out}"
    );
    assert_eq!(out["received"], "after failure");
    assert_eq!(out["stillOpen"], true, "{out}");
    let quick: Vec<String> = out["quickEvents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        quick,
        [
            "close:false",
            "connect",
            "ready",
            "finish",
            "end",
            "close:false"
        ],
        "{quick:?}"
    );
    assert!(
        eventually(Duration::from_secs(2), async || executor
            .metrics()
            .sockets
            .open
            == 0)
        .await
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn end_before_connect_sends_the_fin_after_connecting() {
    let servers = Servers::start().await;
    let executor = start(Some(servers.network(8)));
    let out = run(&executor, &servers, "endBeforeConnect").await;
    assert_eq!(out["finishedBeforeConnect"], false, "{out}");
    assert_eq!(out["received"], "early");
    // 'finish' (our FIN) and the echoed 'data' race; the rest is ordered.
    let ev = events(&out);
    assert_eq!(&ev[..2], ["connect", "ready"], "{ev:?}");
    assert!(
        ev.contains(&"finish".to_owned()) && ev.contains(&"data:5".to_owned()),
        "{ev:?}"
    );
    assert_eq!(&ev[ev.len() - 2..], ["end", "close:false"], "{ev:?}");
    assert!(
        eventually(Duration::from_secs(2), async || servers.closed("echo") >= 1).await,
        "the server did not see the FIN"
    );
}

/// A name that does not resolve fails as getaddrinfo does in Node:
/// ENOTFOUND (or EAI_AGAIN without a resolver), syscall getaddrinfo, the
/// hostname, no address or port.
#[tokio::test(flavor = "multi_thread")]
async fn dns_failures_have_node_error_shape() {
    let servers = Servers::start().await;
    let executor = start(Some(servers.network(8)));
    let out = run(&executor, &servers, "dnsError").await;
    let error = &out["error"];
    assert!(
        matches!(error["code"].as_str(), Some("ENOTFOUND" | "EAI_AGAIN")),
        "{out}"
    );
    assert_eq!(error["syscall"], "getaddrinfo");
    assert_eq!(out["hostname"], "nowhere.invalid");
    assert_eq!(error["address"], Value::Null);
    assert_eq!(error["port"], Value::Null);
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .starts_with("getaddrinfo "),
        "{out}"
    );
    let metrics = executor.metrics().sockets;
    assert!(
        metrics.failures.iter().any(|(r, n)| *r == "dns" && *n == 1),
        "{metrics:?}"
    );
    assert_eq!(metrics.open, 0);
}

// ---------------------------------------------------------------------------
// Optional built-ins compiled on first use (lazy-builtins.js)
// ---------------------------------------------------------------------------

/// One case of lazy-builtins.js, on a fresh isolate: its loads are the
/// isolate's first loads of net, tls, dns and assert.
async fn run_lazy(servers: &Servers, case: &str) -> Value {
    let executor = start(Some(servers.network(8)));
    let mut request = request("lazy-builtins.js", &[]);
    request.url = format!("/lazy-builtins?case={case}");
    request.headers = servers.headers();
    let out = collect(&executor, request).await;
    assert_eq!(out.status, 200, "{case}: {}", out.text());
    let value: Value =
        serde_json::from_slice(&out.body).unwrap_or_else(|_| panic!("{case}: {}", out.text()));
    assert!(value.get("error").is_none(), "{case}: {value}");
    value
}

/// node:net compiled for the first time inside a request's
/// AsyncLocalStorage store: the socket's callbacks still run outside any
/// request store, as when net was compiled at bootstrap.
#[tokio::test(flavor = "multi_thread")]
async fn net_first_loaded_inside_a_request_does_not_capture_its_store() {
    let servers = Servers::start().await;
    let out = run_lazy(&servers, "contextFirstLoad").await;
    assert_eq!(out["insideStore"], "r1", "{out}");
    assert_eq!(out["inConnect"], Value::Null, "{out}");
    assert_eq!(out["inData"], Value::Null, "{out}");
    assert_eq!(out["afterAwaitData"], "r1", "{out}");
}

/// Listed as built-ins before their first load; one module object however
/// they are reached (require with and without `node:`, import); tls built
/// on net's Socket; builtinModules keeps its identity.
#[tokio::test(flavor = "multi_thread")]
async fn lazily_compiled_built_ins_keep_their_identity() {
    let servers = Servers::start().await;
    let out = run_lazy(&servers, "identity").await;
    for key in [
        "listedBefore",
        "sameList",
        "listUnchanged",
        "netSame",
        "importSame",
        "tlsOnNet",
        "dnsPromisesSame",
        "assertStrictSame",
    ] {
        assert_eq!(out[key], true, "{key}: {out}");
    }
    assert_eq!(out["isIP"], json!([4, 6, 0]), "{out}");
    assert_eq!(out["assertThrows"], "ERR_ASSERTION", "{out}");
}

/// An ES module import as the first load; dns brings net's helpers in.
#[tokio::test(flavor = "multi_thread")]
async fn a_lazily_compiled_built_in_can_be_imported_first() {
    let servers = Servers::start().await;
    let out = run_lazy(&servers, "importFirst").await;
    assert_eq!(out["lookup"], "function", "{out}");
    assert_eq!(out["promisesSame"], true, "{out}");
    assert_eq!(out["netIsIP"], 6, "{out}");
    assert_eq!(out["assertOk"], "function", "{out}");
    assert_eq!(out["tlsSame"], true, "{out}");
}

/// A first load compiles and evaluates the module's script in the request
/// that makes it: bounded well below a request's budget (debug builds
/// included); a second load is a cache hit.
#[tokio::test(flavor = "multi_thread")]
async fn a_first_load_of_a_lazy_built_in_is_cheap() {
    let servers = Servers::start().await;
    let out = run_lazy(&servers, "firstUse").await;
    println!("first-use ms: {out}");
    for key in ["net", "tls", "dns", "assert"] {
        let ms = out[key].as_f64().unwrap_or(f64::MAX);
        assert!(ms < 500.0, "{key}: {out}");
    }
    assert!(out["again"].as_f64().unwrap_or(f64::MAX) < 5.0, "{out}");
}

/// The first loads happen after user code has patched everything on the
/// loader's path (Function.prototype.call/apply, the array iterator with a
/// forged compile result, Object.prototype accessors, Set.prototype,
/// AsyncLocalStorage.snapshot, Symbol, FinalizationRegistry): no patch sees
/// the runtime internals, the scripts use the bootstrap's constructors, and
/// the socket pumps still run outside the request's store.
#[tokio::test(flavor = "multi_thread")]
async fn tampered_globals_do_not_reach_the_internals_of_a_lazy_built_in() {
    let servers = Servers::start().await;
    let out = run_lazy(&servers, "tamper").await;
    assert_eq!(out["seen"], json!([]), "{out}");
    assert_eq!(out["fakeRegistry"], false, "{out}");
    assert_eq!(out["internalGlobal"], "undefined", "{out}");
    assert_eq!(out["internalParam"], "undefined", "{out}");
    assert_eq!(out["tlsOnNet"], true, "{out}");
    assert_eq!(out["dnsLookup"], "function", "{out}");
    assert_eq!(out["assertCode"], "ERR_ASSERTION", "{out}");
    assert_eq!(out["inConnect"], Value::Null, "{out}");
    assert_eq!(out["inData"], Value::Null, "{out}");
}
