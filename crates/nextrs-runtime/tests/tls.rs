//! `node:tls` against rustls servers started by each test with a test CA
//! generated at test time (tests/common/certs.rs): verification (roots from
//! `--net-ca-file`, the connection's `ca`, a secure context), the negative
//! cases (untrusted, self-signed, wrong name, expired, other CA, a server
//! that does not speak TLS, injected plaintext after a STARTTLS reply), the
//! operator-only `rejectUnauthorized: false`, STARTTLS upgrades, ALPN,
//! mutual TLS, `checkServerIdentity`, cancellation during a handshake, the
//! socket cap, and cleanup when the isolate is replaced.
mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::certs::{self, Ca, Issued, San, Validity};
use common::*;
use nextrs_runtime::{
    AddrRange, Executor, ExecutorConfig, Limits, NetworkConfig, NetworkPolicy, SocketLimits,
};
use rustls::ServerConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use serde_json::{Value, json};

// ---------------------------------------------------------------------------
// Servers (blocking rustls, one thread per connection)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Counts {
    accepted: AtomicUsize,
    /// Handshakes that completed.
    secured: AtomicUsize,
    closed: AtomicUsize,
}

#[derive(Clone, Copy)]
enum Mode {
    /// TLS from the first byte; echoes; close_notify at the end.
    Echo,
    /// TLS; after the first chunk, closes the TCP connection without
    /// close_notify (as MySQL and Redis servers do).
    NoCloseNotify,
    /// Plaintext "READY", expects "STARTTLS", answers "OK" (plus injected
    /// plaintext when asked), then TLS echo.
    StartTls { inject: bool },
    /// Accepts and never writes (plain).
    Silent,
    /// Plain echo.
    PlainEcho,
}

fn server_config(
    issued: &Issued,
    chain_ca: Option<&Ca>,
    alpn: &[&str],
    client_ca: Option<&Ca>,
) -> Arc<ServerConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .unwrap();
    let builder = match client_ca {
        Some(ca) => {
            let mut roots = rustls::RootCertStore::empty();
            roots.add(CertificateDer::from(ca.cert.clone())).unwrap();
            builder.with_client_cert_verifier(
                rustls::server::WebPkiClientVerifier::builder_with_provider(
                    Arc::new(roots),
                    provider,
                )
                .build()
                .unwrap(),
            )
        }
        None => builder.with_no_client_auth(),
    };
    // Servers send their chain: the leaf, then the issuing CA.
    let mut chain = vec![CertificateDer::from(issued.cert.clone())];
    if let Some(ca) = chain_ca {
        chain.push(CertificateDer::from(ca.cert.clone()));
    }
    let mut config = builder
        .with_single_cert(chain, PrivateKeyDer::try_from(issued.key.clone()).unwrap())
        .unwrap();
    config.alpn_protocols = alpn.iter().map(|p| p.as_bytes().to_vec()).collect();
    Arc::new(config)
}

fn serve(mode: Mode, config: Option<Arc<ServerConfig>>) -> (SocketAddr, Arc<Counts>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let counts = Arc::new(Counts::default());
    let shared = counts.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            shared.accepted.fetch_add(1, Ordering::SeqCst);
            let counts = shared.clone();
            let config = config.clone();
            std::thread::spawn(move || {
                let _ = handle(mode, stream, config, &counts);
                counts.closed.fetch_add(1, Ordering::SeqCst);
            });
        }
    });
    (addr, counts)
}

fn handle(
    mode: Mode,
    mut tcp: TcpStream,
    config: Option<Arc<ServerConfig>>,
    counts: &Counts,
) -> std::io::Result<()> {
    tcp.set_nodelay(true)?;
    match mode {
        Mode::Silent => {
            let mut buf = [0u8; 1024];
            while matches!(tcp.read(&mut buf), Ok(n) if n > 0) {}
            Ok(())
        }
        Mode::PlainEcho => {
            let mut buf = [0u8; 65536];
            loop {
                let n = tcp.read(&mut buf)?;
                if n == 0 {
                    return Ok(());
                }
                tcp.write_all(&buf[..n])?;
            }
        }
        Mode::StartTls { inject } => {
            tcp.write_all(b"READY\n")?;
            let mut line = String::new();
            BufReader::new(tcp.try_clone()?).read_line(&mut line)?;
            if line.trim() != "STARTTLS" {
                return Ok(());
            }
            tcp.write_all(b"OK\n")?;
            if inject {
                // A man in the middle who answers "OK" and then speaks
                // plaintext once the client has started TLS: the bytes
                // arrive after the upgrade and must be parsed as TLS.
                let mut peek = [0u8; 1];
                tcp.peek(&mut peek)?;
                tcp.write_all(b"this is not a TLS record\n")?;
            }
            tls_echo(tcp, config.unwrap(), counts, true)
        }
        Mode::Echo => tls_echo(tcp, config.unwrap(), counts, true),
        Mode::NoCloseNotify => tls_echo(tcp, config.unwrap(), counts, false),
    }
}

fn tls_echo(
    mut tcp: TcpStream,
    config: Arc<ServerConfig>,
    counts: &Counts,
    orderly: bool,
) -> std::io::Result<()> {
    let mut conn = rustls::ServerConnection::new(config).map_err(std::io::Error::other)?;
    while conn.is_handshaking() {
        conn.complete_io(&mut tcp)?;
    }
    counts.secured.fetch_add(1, Ordering::SeqCst);
    let mut tls = rustls::Stream::new(&mut conn, &mut tcp);
    let mut buf = [0u8; 65536];
    loop {
        let n = tls.read(&mut buf)?;
        if n == 0 {
            break;
        }
        tls.write_all(&buf[..n])?;
        if !orderly {
            // Drop the TCP connection with no close_notify.
            let _ = tcp.shutdown(std::net::Shutdown::Both);
            return Ok(());
        }
    }
    conn.send_close_notify();
    let _ = conn.complete_io(&mut tcp);
    Ok(())
}

struct Servers {
    ca: Ca,
    other_ca: Ca,
    client: Issued,
    tls: SocketAddr,
    alpn: SocketAddr,
    mtls: SocketAddr,
    expired: SocketAddr,
    wrong_name: SocketAddr,
    self_signed: SocketAddr,
    /// Presents the test CA's own certificate as its server certificate.
    ca_as_leaf: SocketAddr,
    no_close: SocketAddr,
    starttls: SocketAddr,
    starttls_inject: SocketAddr,
    plain: SocketAddr,
    silent: SocketAddr,
    denied: SocketAddr,
    counts: Vec<(&'static str, Arc<Counts>)>,
}

impl Servers {
    fn start() -> Self {
        let ca = Ca::new("NextRS Test CA");
        let other_ca = Ca::new("Other CA");
        let localhost = [
            San::Dns("localhost"),
            San::Ip(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        ];
        let leaf = ca.issue("localhost", &localhost, Validity::now_for(2));
        let expired = ca.issue("localhost", &localhost, Validity::expired());
        let other_name = ca.issue(
            "other.example",
            &[San::Dns("other.example")],
            Validity::now_for(2),
        );
        let self_signed = certs::self_signed("localhost", &localhost);
        let client = ca.issue_client("nextrs client");
        let mut counts = Vec::new();
        let mut up = |name: &'static str, mode: Mode, config: Option<Arc<ServerConfig>>| {
            let (addr, c) = serve(mode, config);
            counts.push((name, c));
            addr
        };
        let tls = up(
            "tls",
            Mode::Echo,
            Some(server_config(&leaf, Some(&ca), &[], None)),
        );
        let alpn = up(
            "alpn",
            Mode::Echo,
            Some(server_config(&leaf, Some(&ca), &["postgresql"], None)),
        );
        let mtls = up(
            "mtls",
            Mode::Echo,
            Some(server_config(&leaf, Some(&ca), &[], Some(&ca))),
        );
        let expired = up(
            "expired",
            Mode::Echo,
            Some(server_config(&expired, Some(&ca), &[], None)),
        );
        let wrong_name = up(
            "wrong_name",
            Mode::Echo,
            Some(server_config(&other_name, Some(&ca), &[], None)),
        );
        let self_signed = up(
            "self_signed",
            Mode::Echo,
            Some(server_config(&self_signed, None, &[], None)),
        );
        let ca_as_leaf = up(
            "ca_as_leaf",
            Mode::Echo,
            Some(server_config(
                &Issued {
                    cert: ca.cert.clone(),
                    key: ca.key.clone(),
                },
                None,
                &[],
                None,
            )),
        );
        let no_close = up(
            "no_close",
            Mode::NoCloseNotify,
            Some(server_config(&leaf, Some(&ca), &[], None)),
        );
        let starttls = up(
            "starttls",
            Mode::StartTls { inject: false },
            Some(server_config(&leaf, Some(&ca), &[], None)),
        );
        let starttls_inject = up(
            "starttls_inject",
            Mode::StartTls { inject: true },
            Some(server_config(&leaf, Some(&ca), &[], None)),
        );
        let plain = up("plain", Mode::PlainEcho, None);
        let silent = up("silent", Mode::Silent, None);
        let denied = up("denied", Mode::Silent, None);
        Self {
            ca,
            other_ca,
            client,
            tls,
            alpn,
            mtls,
            expired,
            wrong_name,
            self_signed,
            ca_as_leaf,
            no_close,
            starttls,
            starttls_inject,
            plain,
            silent,
            denied,
            counts,
        }
    }

    fn count(&self, name: &str) -> &Counts {
        &self.counts.iter().find(|(n, _)| *n == name).unwrap().1
    }

    fn all_tcp(&self) -> Vec<SocketAddr> {
        vec![
            self.tls,
            self.alpn,
            self.mtls,
            self.expired,
            self.wrong_name,
            self.self_signed,
            self.ca_as_leaf,
            self.no_close,
            self.starttls,
            self.starttls_inject,
            self.plain,
            self.silent,
        ]
    }

    /// `trust_ca`: the CA as `--net-ca-file` would add it. `insecure`: the
    /// TLS echo server listed in `--net-tls-insecure`.
    fn network(&self, trust_ca: bool, insecure: bool, max_sockets: usize) -> NetworkConfig {
        let mut config = NetworkConfig {
            policy: NetworkPolicy {
                allow: self
                    .all_tcp()
                    .into_iter()
                    .map(|addr| format!("tcp://127.0.0.1:{}", addr.port()).parse().unwrap())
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
        };
        if trust_ca {
            config.add_ca_pem(self.ca.cert_pem().as_bytes()).unwrap();
        }
        if insecure {
            config
                .add_tls_insecure(
                    format!("tcp://127.0.0.1:{}", self.tls.port())
                        .parse()
                        .unwrap(),
                )
                .unwrap();
        }
        config
    }

    fn headers(&self) -> Vec<(String, String)> {
        let addr = |a: SocketAddr| format!("127.0.0.1:{}", a.port());
        vec![
            ("x-tls".to_owned(), addr(self.tls)),
            ("x-tls-alpn".to_owned(), addr(self.alpn)),
            ("x-tls-mtls".to_owned(), addr(self.mtls)),
            ("x-tls-expired".to_owned(), addr(self.expired)),
            ("x-tls-wrongname".to_owned(), addr(self.wrong_name)),
            ("x-tls-selfsigned".to_owned(), addr(self.self_signed)),
            ("x-tls-noclose".to_owned(), addr(self.no_close)),
            ("x-tls-ca-as-leaf".to_owned(), addr(self.ca_as_leaf)),
            ("x-starttls".to_owned(), addr(self.starttls)),
            ("x-starttls-inject".to_owned(), addr(self.starttls_inject)),
            ("x-plain".to_owned(), addr(self.plain)),
            ("x-silent".to_owned(), addr(self.silent)),
            ("x-denied".to_owned(), addr(self.denied)),
            (
                "x-ca".to_owned(),
                certs::base64(self.ca.cert_pem().as_bytes()),
            ),
            (
                "x-other-ca".to_owned(),
                certs::base64(self.other_ca.cert_pem().as_bytes()),
            ),
            (
                "x-client-cert".to_owned(),
                certs::base64(self.client.cert_pem().as_bytes()),
            ),
            (
                "x-client-key".to_owned(),
                certs::base64(self.client.key_pem().as_bytes()),
            ),
        ]
    }
}

// ---------------------------------------------------------------------------
// Executor
// ---------------------------------------------------------------------------

fn start(network: NetworkConfig) -> Arc<Executor> {
    let mut config: ExecutorConfig = config(Limits {
        isolates: 1,
        stall_timeout: Some(Duration::from_secs(5)),
        ..small_limits()
    });
    config.network = Some(network);
    Executor::start(config).expect("executor starts")
}

async fn run(executor: &Executor, servers: &Servers, case: &str) -> Value {
    let mut request = request("tls.js", &[]);
    request.url = format!("/tls?case={case}");
    request.headers = servers.headers();
    let out = collect(executor, request).await;
    assert_eq!(out.status, 200, "{case}: {}", out.text());
    let value: Value =
        serde_json::from_slice(&out.body).unwrap_or_else(|_| panic!("{case}: {}", out.text()));
    assert!(
        value.get("error").is_none()
            || matches!(
                case,
                "untrusted"
                    | "selfSigned"
                    | "wrongName"
                    | "expired"
                    | "otherCa"
                    | "caAsLeaf"
                    | "insecureRefused"
                    | "starttlsInjection"
                    | "plaintextServer"
                    | "starttlsSpoof"
                    | "denied"
            ),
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

fn metric(executor: &Executor, list: &str, label: &str) -> u64 {
    let sockets = executor.metrics().sockets;
    let entries = match list {
        "failures" => sockets.failures,
        "closed" => sockets.closed,
        _ => unreachable!(),
    };
    entries
        .iter()
        .find(|(l, _)| *l == label)
        .map(|(_, n)| *n)
        .unwrap()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn direct_tls_verifies_and_echoes() {
    let servers = Servers::start();
    let executor = start(servers.network(false, false, 8));
    let out = run(&executor, &servers, "direct").await;
    assert_eq!(
        events(&out),
        [
            "connect",
            "ready",
            "secure",
            "secureConnect",
            "data:13",
            "finish",
            "end",
            "close:false"
        ],
        "{out}"
    );
    assert_eq!(out["received"], "ping over tls");
    assert_eq!(out["readyState"], "closed");
    let info = &out["info"];
    assert_eq!(info["encrypted"], true);
    assert_eq!(info["authorized"], true);
    assert_eq!(info["authorizationError"], Value::Null);
    assert_eq!(info["protocol"], "TLSv1.3");
    assert_eq!(info["cipher"]["version"], "TLSv1.3");
    assert!(
        info["cipher"]["name"].as_str().unwrap().starts_with("TLS_"),
        "{info}"
    );
    assert_eq!(info["alpnProtocol"], false);
    assert_eq!(info["servername"], "127.0.0.1");
    assert_eq!(info["sessionReused"], false);
    assert_eq!(info["subject"]["CN"], "localhost");
    assert_eq!(info["issuer"]["CN"], "NextRS Test CA");
    assert_eq!(
        info["subjectaltname"],
        "DNS:localhost, IP Address:127.0.0.1"
    );
    assert!(
        info["validFrom"].as_str().unwrap().ends_with(" GMT"),
        "{info}"
    );
    assert!(info["validTo"].as_str().unwrap().ends_with(" GMT"));
    assert_eq!(info["fingerprint256"].as_str().unwrap().len(), 32 * 3 - 1);
    assert!(info["rawLength"].as_u64().unwrap() > 200);
    assert!(info["serial"].as_str().unwrap().len() >= 2);
    // The chain: the leaf's issuer is the CA, which issues itself.
    assert_eq!(info["issuerIsCa"], true);
    assert_eq!(info["issuerSubject"]["CN"], "NextRS Test CA");
    assert_eq!(info["chainEndsAtRoot"], true);
    assert_eq!(servers.count("tls").secured.load(Ordering::SeqCst), 1);
    let metrics = executor.metrics().sockets;
    assert_eq!(metrics.open, 0);
    assert_eq!(metrics.open_tls, 0);
    assert_eq!(metrics.tls_insecure, 0);
    assert_eq!(metrics.bytes_read, 13);
    assert_eq!(metrics.bytes_written, 13);
}

#[tokio::test(flavor = "multi_thread")]
async fn roots_from_net_ca_file_verify_by_name() {
    let servers = Servers::start();
    let executor = start(servers.network(true, false, 8));
    let out = run(&executor, &servers, "configuredCa").await;
    assert_eq!(out["authorized"], true, "{out}");
    assert_eq!(out["servername"], "localhost");
    assert_eq!(out["received"], "configured");
    assert_eq!(events(&out).last().unwrap(), "close:false");
}

/// Every verification failure is Node's code, nothing is read, the socket
/// closes with an error, and the application cannot bypass it.
#[tokio::test(flavor = "multi_thread")]
async fn verification_failures_have_node_codes() {
    let servers = Servers::start();
    let executor = start(servers.network(false, false, 8));
    let out = run(&executor, &servers, "untrusted").await;
    assert_eq!(
        out["error"]["code"], "UNABLE_TO_GET_ISSUER_CERT_LOCALLY",
        "{out}"
    );
    assert_eq!(out["authorized"], false);
    let ev = events(&out);
    assert_eq!(&ev[..2], ["connect", "ready"]);
    assert!(!ev.contains(&"secureConnect".to_owned()));
    assert_eq!(ev.last().unwrap(), "close:true");

    let out = run(&executor, &servers, "selfSigned").await;
    assert_eq!(out["error"]["code"], "DEPTH_ZERO_SELF_SIGNED_CERT", "{out}");

    let out = run(&executor, &servers, "wrongName").await;
    assert_eq!(
        out["error"]["code"], "ERR_TLS_CERT_ALTNAME_INVALID",
        "{out}"
    );
    assert_eq!(out["otherNameAuthorized"], true);

    let out = run(&executor, &servers, "expired").await;
    assert_eq!(out["error"]["code"], "CERT_HAS_EXPIRED", "{out}");

    // A CA certificate presented as the server's own (a self-signed
    // certificate with CA:TRUE, trusted as its own CA): Node accepts it,
    // rustls/webpki does not. The error says what to change.
    let out = run(&executor, &servers, "caAsLeaf").await;
    assert_eq!(
        out["error"]["code"], "UNABLE_TO_VERIFY_LEAF_SIGNATURE",
        "{out}"
    );
    assert!(
        out["error"]["message"]
            .as_str()
            .unwrap()
            .contains("CA certificate as its own certificate"),
        "{out}"
    );

    let out = run(&executor, &servers, "otherCa").await;
    assert_eq!(
        out["error"]["code"], "UNABLE_TO_GET_ISSUER_CERT_LOCALLY",
        "{out}"
    );

    // An echo server returns the ClientHello: a TLS-level failure, never
    // data (the exact alert depends on how the bytes parse).
    let out = run(&executor, &servers, "plaintextServer").await;
    assert!(
        out["error"]["code"]
            .as_str()
            .unwrap()
            .starts_with("ERR_SSL_"),
        "{out}"
    );

    // No handshake completed anywhere except the wrong-name server with
    // its own name.
    assert_eq!(servers.count("tls").secured.load(Ordering::SeqCst), 0);
    assert_eq!(
        servers.count("wrong_name").secured.load(Ordering::SeqCst),
        1
    );
    assert_eq!(servers.count("expired").secured.load(Ordering::SeqCst), 0);
    assert_eq!(
        servers.count("self_signed").secured.load(Ordering::SeqCst),
        0
    );
    assert!(
        metric(&executor, "failures", "tls") >= 6,
        "{:?}",
        executor.metrics().sockets
    );
    assert_eq!(executor.metrics().sockets.open, 0);
    assert_eq!(executor.metrics().sockets.open_tls, 0);
}

/// `rejectUnauthorized: false` is the operator's decision: refused before
/// anything is contacted without `--net-tls-insecure`; with it, the socket
/// connects unauthorized, keeps the verifier's verdict, and is counted.
#[tokio::test(flavor = "multi_thread")]
async fn reject_unauthorized_false_needs_the_operator() {
    let servers = Servers::start();
    let executor = start(servers.network(false, false, 8));
    let before = servers.count("tls").accepted.load(Ordering::SeqCst);
    let out = run(&executor, &servers, "insecureRefused").await;
    assert_eq!(
        events(&out),
        ["error:ERR_NEXTRS_TLS_VERIFY_REQUIRED", "close:true"],
        "{out}"
    );
    assert!(
        out["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--net-tls-insecure"),
        "{out}"
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        servers.count("tls").accepted.load(Ordering::SeqCst),
        before,
        "the refusal contacted the server"
    );
    assert_eq!(executor.metrics().sockets.tls_insecure, 0);

    let allowed = start(servers.network(false, true, 8));
    let out = run(&allowed, &servers, "insecureAllowed").await;
    assert_eq!(out["received"], "insecure", "{out}");
    let info = &out["info"];
    assert_eq!(info["authorized"], false);
    assert_eq!(
        info["authorizationError"],
        "UNABLE_TO_GET_ISSUER_CERT_LOCALLY"
    );
    assert_eq!(info["protocol"], "TLSv1.3");
    assert_eq!(info["subject"]["CN"], "localhost");
    assert_eq!(allowed.metrics().sockets.tls_insecure, 1);
    assert_eq!(allowed.metrics().sockets.open_tls, 0);

    // STARTTLS: the opt-in is judged against the socket's checked
    // destination, not the host and port tls.connect names.
    let out = run(&allowed, &servers, "starttlsSpoof").await;
    assert_eq!(
        out["error"]["code"], "ERR_NEXTRS_TLS_VERIFY_REQUIRED",
        "{out}"
    );
    assert_eq!(out["plainDestroyed"], true);
    assert_eq!(allowed.metrics().sockets.tls_insecure, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn large_transfers_cross_record_and_buffer_limits() {
    let servers = Servers::start();
    let executor = start(servers.network(false, false, 8));
    let out = run(&executor, &servers, "large").await;
    assert_eq!(out["received"], 1024 * 1024, "{out}");
    assert_eq!(out["match"], true);
    assert_eq!(out["bytesWritten"], 1024 * 1024);
    assert_eq!(out["bytesRead"], 1024 * 1024);
    let out = run(&executor, &servers, "contextAlpn").await;
    assert_eq!(out["alpn"], "postgresql", "{out}");
    assert_eq!(out["stringPort"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn starttls_upgrades_in_place_and_injected_plaintext_fails() {
    let servers = Servers::start();
    let executor = start(servers.network(false, false, 8));
    let out = run(&executor, &servers, "starttls").await;
    assert_eq!(out["greeting"], "READY\n", "{out}");
    assert_eq!(out["reply"], "OK\n");
    assert_eq!(
        events(&out),
        [
            "secure",
            "secureConnect",
            "data:20",
            "finish",
            "end",
            "close:false"
        ],
        "{out}"
    );
    assert_eq!(out["received"], "secret over starttls");
    assert_eq!(out["info"]["authorized"], true);
    assert_eq!(out["info"]["servername"], "localhost");
    assert_eq!(out["plainDestroyed"], true);
    // The plain socket saw the preamble, then its 'close' once the TLS
    // socket was destroyed.
    let plain = out["plainEvents"].as_array().unwrap();
    assert_eq!(plain[0], "connect");
    assert_eq!(plain.last().unwrap(), "close:false");
    assert_eq!(servers.count("starttls").secured.load(Ordering::SeqCst), 1);

    let out = run(&executor, &servers, "starttlsInjection").await;
    assert_eq!(
        out["error"]["code"], "ERR_SSL_WRONG_VERSION_NUMBER",
        "{out}"
    );
    assert_eq!(out["plainDestroyed"], true);
    assert_eq!(
        servers
            .count("starttls_inject")
            .secured
            .load(Ordering::SeqCst),
        0
    );
    assert!(
        eventually(Duration::from_secs(2), async || executor
            .metrics()
            .sockets
            .open
            == 0
            && executor.metrics().sockets.open_tls == 0)
        .await,
        "{:?}",
        executor.metrics().sockets
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn alpn_mutual_tls_and_secure_contexts() {
    let servers = Servers::start();
    let executor = start(servers.network(false, false, 8));
    let out = run(&executor, &servers, "alpn").await;
    assert_eq!(out["alpn"], "postgresql", "{out}");
    assert_eq!(out["received"], "alpn");
    assert_eq!(out["noneAlpn"], false);

    let out = run(&executor, &servers, "mtls").await;
    assert_eq!(out["received"], "client cert", "{out}");
    let code = out["withoutCert"]["code"].as_str().unwrap();
    assert!(
        code.starts_with("ERR_SSL_TLSV1_ALERT_") || code == "ECONNRESET",
        "{out}"
    );

    let out = run(&executor, &servers, "secureContext").await;
    assert_eq!(out["results"], json!([true, true]), "{out}");
    assert_eq!(out["hasContext"], true);
    assert_eq!(out["badCa"], "Error:ERR_OSSL_PEM_NO_START_LINE");
    assert_eq!(out["badKey"], "Error:ERR_OSSL_PEM_NO_START_LINE");
    assert_eq!(out["certWithoutKey"], "Error:ERR_TLS_INVALID_CONTEXT");
    assert_eq!(out["oldMin"], "no error");
    assert_eq!(out["oldMax"], "Error:ERR_TLS_INVALID_PROTOCOL_VERSION");
    assert_eq!(out["pfx"], "NextRSUnsupportedError:ERR_NEXTRS_UNSUPPORTED");
}

#[tokio::test(flavor = "multi_thread")]
async fn check_server_identity_can_only_add_a_rejection() {
    let servers = Servers::start();
    let executor = start(servers.network(false, false, 8));
    let out = run(&executor, &servers, "checkServerIdentity").await;
    assert_eq!(out["calls"], json!([["localhost", "string"]]), "{out}");
    assert_eq!(out["authorized"], true);
    assert_eq!(out["rejected"]["code"], "ERR_TLS_CERT_ALTNAME_INVALID");
    assert_eq!(out["rejected"]["message"], "pinned certificate mismatch");
    assert_eq!(out["direct"], Value::Null);
    assert_eq!(out["directIp"], Value::Null);
    assert_eq!(out["mismatch"]["code"], "ERR_TLS_CERT_ALTNAME_INVALID");
    assert_eq!(out["mismatchHost"], "other.example");
}

#[tokio::test(flavor = "multi_thread")]
async fn peer_close_without_close_notify_ends_the_stream() {
    let servers = Servers::start();
    let executor = start(servers.network(false, false, 8));
    let out = run(&executor, &servers, "peerCloseWithoutNotify").await;
    assert_eq!(out["received"], "bye", "{out}");
    let ev = events(&out);
    assert!(ev.contains(&"end".to_owned()), "{ev:?}");
    assert_eq!(ev.last().unwrap(), "close:false");
    assert!(!ev.iter().any(|e| e.starts_with("error")), "{ev:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelled_handshakes_denied_destinations_and_caps() {
    let servers = Servers::start();
    let executor = start(servers.network(false, false, 4));
    let out = run(&executor, &servers, "cancelHandshake").await;
    assert_eq!(out["state"]["secure"], false, "{out}");
    assert_eq!(out["state"]["readyState"], "open");
    assert_eq!(events(&out).last().unwrap(), "close:false");
    assert!(
        eventually(Duration::from_secs(2), async || executor
            .metrics()
            .sockets
            .open
            == 0)
        .await
    );

    let out = run(&executor, &servers, "denied").await;
    assert_eq!(out["error"]["code"], "ERR_NEXTRS_NET_DENIED", "{out}");
    assert_eq!(servers.count("denied").accepted.load(Ordering::SeqCst), 0);

    let out = run(&executor, &servers, "limit").await;
    assert_eq!(out["secure"], 4, "{out}");
    assert_eq!(out["limited"], 2);
    assert_eq!(out["other"], json!([]));
    assert!(
        eventually(Duration::from_secs(2), async || executor
            .metrics()
            .sockets
            .open_tls
            == 0)
        .await,
        "{:?}",
        executor.metrics().sockets
    );

    let out = run(&executor, &servers, "module").await;
    assert_eq!(out["rootCertificates"], 0, "{out}");
    assert_eq!(out["defaults"], json!(["TLSv1.2", "TLSv1.3"]));
    assert_eq!(out["ciphers"], true);
    assert_eq!(
        out["exports"],
        json!([
            "function", "function", "function", "function", "function", "function"
        ])
    );
    assert_eq!(out["serverUnsupported"], "ERR_NEXTRS_UNSUPPORTED");
}

/// Handshakes still pending when the isolate is replaced go with it.
#[tokio::test(flavor = "multi_thread")]
async fn isolate_replacement_during_handshakes_cleans_up() {
    let servers = Servers::start();
    let executor = start(servers.network(false, false, 8));
    let out = run(&executor, &servers, "leakHandshakes").await;
    assert_eq!(out["pending"], 3, "{out}");
    assert_eq!(executor.metrics().sockets.open, 3);
    let failing = collect(&executor, request("faults.js", &[("x-mode", "uncaught")])).await;
    assert!(!failing.ended || failing.status == 200, "{failing:?}");
    assert!(
        eventually(Duration::from_secs(5), async || executor
            .metrics()
            .ready_executors()
            == 1
            && executor.metrics().executors[0].generation == 2)
        .await,
        "{:?}",
        executor.metrics().executors
    );
    assert!(
        eventually(Duration::from_secs(5), async || executor
            .metrics()
            .sockets
            .open
            == 0
            && executor.metrics().sockets.open_tls == 0)
        .await,
        "{:?}",
        executor.metrics().sockets
    );
    assert!(
        eventually(Duration::from_secs(5), async || servers
            .count("silent")
            .closed
            .load(Ordering::SeqCst)
            == 3)
        .await
    );
    assert_eq!(metric(&executor, "closed", "isolate"), 3);
    // The replacement isolate connects over TLS as before.
    let out = run(&executor, &servers, "direct").await;
    assert_eq!(out["received"], "ping over tls");
}
