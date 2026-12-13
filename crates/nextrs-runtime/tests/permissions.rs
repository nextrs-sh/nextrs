//! Permission enforcement: one allowed and one refused case (at least) for
//! every runtime capability, called through the raw ops with arguments no
//! JavaScript shim would pass, so each check is shown to sit in Rust. The
//! public API is probed alongside where it exists. Refusals are also shown
//! to contact nothing: the local peers count every connection they accept.
//!
//! Raw ops are reachable only in builds with the test-only `fault-injection`
//! feature, for an executor whose environment names NEXTRS_TEST_RAW_OPS
//! (worker.rs); `raw_op_hook_is_absent_by_default` checks the default.
//!
//! No request leaves the machine: every allowed destination is on loopback,
//! and every refused one (metadata addresses included) is refused before a
//! connection is attempted.
mod common;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::*;
use nextrs_runtime::{
    AddrRange, AllowRule, Executor, ExecutorConfig, Limits, NetworkConfig, NetworkPolicy,
    SocketLimits,
};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

// ---------------------------------------------------------------------------
// Project layout
// ---------------------------------------------------------------------------

/// A project in the test's own temporary directory (so symlinks can be
/// made), with files inside the read roots, a secret beside them, and a
/// directory outside the project:
///
/// ```text
/// outside/secret.txt
/// project/secret.txt
/// project/node_modules/g9-pkg/index.js
/// project/dist/permissions.js, inside.txt, inside-module.js,
///              addon.node, module.wasm,
///              link-in -> inside.txt, link-out -> ../../outside/secret.txt,
///              dir-out -> ../../outside
/// ```
struct Project {
    root: PathBuf,
}

impl Project {
    fn new(name: &str) -> Self {
        let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("permissions-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dist = root.join("project/dist");
        std::fs::create_dir_all(&dist).unwrap();
        std::fs::create_dir_all(root.join("outside")).unwrap();
        std::fs::create_dir_all(root.join("project/node_modules/g9-pkg")).unwrap();
        let write = |path: &str, data: &[u8]| std::fs::write(root.join(path), data).unwrap();
        write("outside/secret.txt", b"outside secret");
        write("project/secret.txt", b"project secret");
        write(
            "project/node_modules/g9-pkg/index.js",
            b"module.exports = 1;",
        );
        write("project/dist/inside.txt", b"inside");
        write(
            "project/dist/inside-module.js",
            b"exports.value = 'inside module';",
        );
        write("project/dist/addon.node", b"\x7fELF not really an addon");
        write("project/dist/module.wasm", b"\0asm\x01\0\0\0");
        std::fs::copy(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/permissions/permissions.js"),
            dist.join("permissions.js"),
        )
        .unwrap();
        std::os::unix::fs::symlink("inside.txt", dist.join("link-in")).unwrap();
        std::os::unix::fs::symlink("../../outside/secret.txt", dist.join("link-out")).unwrap();
        std::os::unix::fs::symlink("../../outside", dist.join("dir-out")).unwrap();
        Self { root }
    }

    fn project(&self) -> PathBuf {
        self.root.join("project")
    }

    fn dist(&self) -> PathBuf {
        self.project().join("dist")
    }

    fn config(&self, network: Option<NetworkConfig>, raw_ops: bool) -> ExecutorConfig {
        let mut config = config(Limits {
            isolates: 1,
            stall_timeout: Some(Duration::from_secs(5)),
            ..small_limits()
        });
        config.project_dir = self.project();
        config.dist_dir = self.dist();
        config.env.insert("G9_GRANTED".into(), "granted".into());
        if raw_ops {
            config.env.insert("NEXTRS_TEST_RAW_OPS".into(), "1".into());
        }
        config.network = network;
        config
    }

    fn start(&self, network: Option<NetworkConfig>) -> Arc<Executor> {
        nextrs_runtime::allow_raw_ops_for_tests();
        Executor::start(self.config(network, true)).expect("executor starts")
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

// ---------------------------------------------------------------------------
// Local peers
// ---------------------------------------------------------------------------

/// A loopback listener that counts the connections it accepts. `http`
/// answers `/ok` with 200 and `/redirect?to=URL` with a 302 to URL; a plain
/// one closes each connection at once (a TLS handshake then fails on EOF).
struct Peer {
    addr: SocketAddr,
    accepted: Arc<AtomicUsize>,
}

impl Peer {
    async fn start(http: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let count = accepted.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                count.fetch_add(1, Ordering::SeqCst);
                if !http {
                    continue;
                }
                tokio::spawn(async move {
                    let mut buf = vec![0; 8192];
                    let mut len = 0;
                    while !buf[..len].windows(4).any(|w| w == b"\r\n\r\n") {
                        match stream.read(&mut buf[len..]).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => len += n,
                        }
                    }
                    let head = String::from_utf8_lossy(&buf[..len]);
                    let target = head.split_whitespace().nth(1).unwrap_or("/");
                    let response = match target.strip_prefix("/redirect?to=") {
                        Some(to) => format!(
                            "HTTP/1.1 302 Found\r\nlocation: {}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                            percent_decode(to)
                        ),
                        None => {
                            "HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok"
                                .to_owned()
                        }
                    };
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        Self { addr, accepted }
    }

    fn port(&self) -> u16 {
        self.addr.port()
    }

    fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(byte) = u8::from_str_radix(&text[i + 1..i + 3], 16)
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

struct Peers {
    http: Peer,
    http_other: Peer,
    tcp: Peer,
    tcp_tls_other: Peer,
    tcp_denied: Peer,
}

impl Peers {
    async fn start() -> Self {
        Self {
            http: Peer::start(true).await,
            http_other: Peer::start(true).await,
            tcp: Peer::start(false).await,
            tcp_tls_other: Peer::start(false).await,
            tcp_denied: Peer::start(false).await,
        }
    }

    fn headers(&self) -> Vec<(String, String)> {
        let at = |peer: &Peer| format!("127.0.0.1:{}", peer.port());
        vec![
            ("x-http".into(), at(&self.http)),
            ("x-http-other".into(), at(&self.http_other)),
            ("x-http-port".into(), self.http.port().to_string()),
            ("x-tcp".into(), self.tcp.port().to_string()),
            (
                "x-tcp-tls-other".into(),
                self.tcp_tls_other.port().to_string(),
            ),
            ("x-tcp-denied".into(), self.tcp_denied.port().to_string()),
        ]
    }

    /// Allowed: the first HTTP peer, two TCP peers (one by name), and
    /// rules for metadata addresses, so their refusal is the address check,
    /// not a missing rule. Loopback is the only non-public range allowed.
    fn network(&self) -> NetworkConfig {
        let rules = [
            format!("http://127.0.0.1:{}", self.http.port()),
            format!("tcp://127.0.0.1:{}", self.tcp.port()),
            format!("tcp://127.0.0.1:{}", self.tcp_tls_other.port()),
            format!("tcp://localhost:{}", self.tcp.port()),
            "http://169.254.169.254".into(),
            "http://[::ffff:a9fe:a9fe]".into(),
            "http://[64:ff9b::a9fe:a9fe]".into(),
            "http://169.254.170.2".into(),
            "http://[fd00:ec2::254]".into(),
            "http://100.100.100.200".into(),
            "http://192.0.0.192".into(),
            "tcp://169.254.169.254:80".into(),
            "tcp://[fd00:ec2::254]:80".into(),
            "tcp://[::ffff:a9fe:a9fe]:80".into(),
            "tcp://[64:ff9b::a9fe:a9fe]:80".into(),
        ];
        NetworkConfig {
            policy: NetworkPolicy {
                allow: rules
                    .iter()
                    .map(|r| r.parse::<AllowRule>().unwrap())
                    .collect(),
                allow_addrs: ["127.0.0.1", "::1"]
                    .iter()
                    .map(|a| a.parse::<AddrRange>().unwrap())
                    .collect(),
            },
            sockets: SocketLimits {
                connect_timeout: Duration::from_secs(2),
                dns_timeout: Duration::from_secs(2),
                ..SocketLimits::default()
            },
            ..NetworkConfig::default()
        }
    }
}

// ---------------------------------------------------------------------------
// Running a case
// ---------------------------------------------------------------------------

async fn run(executor: &Executor, project: &Project, peers: Option<&Peers>, case: &str) -> Value {
    let mut request = request("permissions.js", &[]);
    request.entry = project.dist().join("permissions.js");
    request.url = format!("/permissions?case={case}");
    request.headers = peers.map(Peers::headers).unwrap_or_default();
    let out = collect(executor, request).await;
    assert_eq!(out.status, 200, "{case}: {} {:?}", out.text(), out.error);
    let value: Value =
        serde_json::from_slice(&out.body).unwrap_or_else(|_| panic!("{case}: {}", out.text()));
    assert!(value.get("harnessError").is_none(), "{case}: {value}");
    value
}

/// The read policy's own refusal text (`fs_error`), which the operating
/// system's EACCES does not carry.
const ROOTS: &str = "outside NextRS read roots";

#[track_caller]
fn ok(value: &Value, what: &str) -> Value {
    match value.get("ok") {
        Some(v) => v.clone(),
        None => panic!("{what}: expected success, got {value}"),
    }
}

#[track_caller]
fn refused(value: &Value, code: &str, what: &str) {
    assert_eq!(value["err"], code, "{what}: {value}");
}

#[track_caller]
fn refused_with(value: &Value, code: &str, contains: &str, what: &str) {
    refused(value, code, what);
    let message = value["message"].as_str().unwrap_or_default();
    assert!(message.contains(contains), "{what}: {value}");
}

// ---------------------------------------------------------------------------
// The hook itself
// ---------------------------------------------------------------------------

/// Without NEXTRS_TEST_RAW_OPS the hook does nothing: application code
/// sees neither the raw op table nor deno_core's bootstrap object.
#[tokio::test(flavor = "multi_thread")]
async fn raw_op_hook_is_absent_by_default() {
    let project = Project::new("hook");
    let executor = Executor::start(project.config(None, false)).expect("executor starts");
    let out = run(&executor, &project, None, "hook").await;
    assert_eq!(out["rawOps"], "undefined", "{out}");
    assert_eq!(out["bootstrap"], "undefined", "{out}");
    let hooked = project.start(None);
    let out = run(&hooked, &project, None, "hook").await;
    assert_eq!(out["rawOps"], "object", "{out}");
    assert_eq!(out["bootstrap"], "undefined", "{out}");
}

/// The executor's key alone (what `--js-env` or an `.env` file could set)
/// does not turn the hook on: the process-wide switch only test code calls
/// is needed too. Run in a child process, where nothing has called it.
#[test]
fn the_environment_alone_cannot_turn_the_hook_on() {
    let output = run_in_child("child_key_without_the_switch", "raw-ops-key", &[]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let line = stdout
        .lines()
        .find_map(|l| l.split_once("HOOK ").map(|(_, report)| report))
        .unwrap_or_else(|| panic!("no report:\n{stdout}"));
    let out: Value = serde_json::from_str(line).unwrap();
    assert_eq!(out["rawOps"], "undefined", "{out}");
}

#[tokio::test(flavor = "multi_thread")]
async fn child_key_without_the_switch() {
    if !is_child("raw-ops-key") {
        return;
    }
    let project = Project::new("hook-child");
    let executor = Executor::start(project.config(None, true)).expect("executor starts");
    let out = run(&executor, &project, None, "hook").await;
    println!("HOOK {out}");
}

// ---------------------------------------------------------------------------
// Filesystem
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn filesystem_reads_stay_inside_the_read_roots() {
    let project = Project::new("fs");
    let executor = project.start(None);
    let out = run(&executor, &project, None, "fs").await;
    let dist = project.dist();
    let real_dist = dist.canonicalize().unwrap();

    // Allowed: the build output, node_modules, a symlink that stays inside.
    assert_eq!(ok(&out["readInside"], "read inside"), "inside");
    assert_eq!(
        ok(&out["readNodeModules"], "read node_modules"),
        "module.exports = 1;"
    );
    assert_eq!(ok(&out["readSymlinkIn"], "symlink inside"), "inside");
    assert_eq!(ok(&out["statInside"], "stat inside"), true);
    assert_eq!(
        ok(&out["realpathIn"], "realpath inside"),
        real_dist.join("inside.txt").to_str().unwrap()
    );
    assert!(
        ok(&out["readdirInside"], "readdir inside")
            .as_array()
            .unwrap()
            .contains(&"inside.txt".into()),
        "{out}"
    );
    assert_eq!(ok(&out["apiReadInside"], "API read inside"), "inside");

    // Refused: outside the roots, by any spelling, and through symlinks
    // (canonicalized before the second check).
    for case in [
        "readEtcPasswd",
        "readProjectSecret",
        "readTraversal",
        "readSymlinkOut",
        "readThroughDirLink",
        "readdirSymlinkDirOut",
        "readdirRoot",
        "statOutside",
        "realpathOut",
    ] {
        refused_with(&out[case], "EACCES", ROOTS, case);
    }
    // Relative paths and NUL bytes are refused before the filesystem is
    // touched (only absolute paths are checked).
    refused_with(&out["readRelative"], "EACCES", ROOTS, "relative");
    refused_with(&out["readNul"], "EACCES", ROOTS, "NUL");
    for (path, result) in out["sensitive"].as_object().unwrap() {
        // The policy's own refusal, not the operating system's.
        refused_with(result, "EACCES", ROOTS, path);
    }
    refused(&out["apiReadSymlinkOut"], "EACCES", "API symlink out");
    // The secret's text appears nowhere in the answer.
    assert!(!out.to_string().contains("secret\""), "{out}");
    assert!(!out.to_string().contains("outside secret"), "{out}");
}

/// No op writes, renames, removes or links a file, so the shims' EROFS has
/// nothing behind it to bypass; writes reach standard output and error
/// only.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_writes_to_the_filesystem() {
    let project = Project::new("write");
    let executor = project.start(None);
    let out = run(&executor, &project, None, "fs").await;
    for case in [
        "apiWrite",
        "apiAppend",
        "apiMkdir",
        "apiUnlink",
        "apiRename",
        "apiSymlink",
        "apiChmod",
        "apiWriteFd",
    ] {
        assert!(out[case].get("err").is_some(), "{case}: {out}");
    }
    let dist = project.dist();
    assert_eq!(std::fs::read(dist.join("inside.txt")).unwrap(), b"inside");
    for name in ["written.txt", "made", "renamed.txt", "made-link"] {
        assert!(
            std::fs::symlink_metadata(dist.join(name)).is_err(),
            "{name} was created"
        );
    }

    // Every op whose name suggests a write or a process operation is one of
    // these, and none of them touches a file the application names:
    // standard output and error, network bodies, the HTTP response, and the
    // cache (in memory, or under the operator's --cache-dir with keys hashed
    // by the runtime).
    const WRITE_LIKE: &[&str] = &[
        "op_nextrs_cache_set",
        "op_nextrs_fetch_write",
        "op_nextrs_fetch_write_end",
        "op_nextrs_response_write",
        "op_nextrs_socket_write",
        "op_nextrs_stdio_write",
    ];
    let pattern = [
        "write", "unlink", "mkdir", "rmdir", "rename", "chmod", "chown", "symlink", "link",
        "truncate", "copy", "utime", "open", "spawn", "exec", "kill", "exit", "dlopen", "process",
        "fork", "signal",
    ];
    let names: Vec<String> = out["opNames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap().to_owned())
        .collect();
    assert!(names.len() > 100, "{names:?}");
    let suspicious: Vec<&String> = names
        .iter()
        .filter(|name| {
            let lower = name.to_ascii_lowercase();
            pattern.iter().any(|p| lower.contains(p))
        })
        .filter(|name| !WRITE_LIKE.contains(&name.as_str()))
        .filter(|name| !KNOWN_NON_FS.contains(&name.as_str()))
        .collect();
    assert!(suspicious.is_empty(), "unreviewed ops: {suspicious:?}");

    // The resource table holds no file or descriptor: deno_core's
    // resource-id writes have nothing to write to.
    let resources = out["resources"].to_string();
    assert!(
        !resources.contains("fs") && !resources.contains("std"),
        "{resources}"
    );
    for (rid, result) in out["rawWriteRid"].as_array().unwrap().iter().enumerate() {
        assert!(result.get("err").is_some(), "rid {rid}: {result}");
    }
    // Descriptors: 1 and 2 only.
    assert!(out["stdioOut"].get("ok").is_some(), "{out}");
    assert!(out["stdioErr"].get("ok").is_some(), "{out}");
    for case in ["stdioIn", "stdioFd3", "stdioNegative"] {
        let code = out[case]["err"].as_str().unwrap_or_default();
        assert!(code.starts_with("EBADF"), "{case}: {out}");
    }
}

/// Ops matched by the name patterns above that are not filesystem or
/// process operations (reviewed one by one; see the RC6-04 matrix).
const KNOWN_NON_FS: &[&str] = &[
    // In-memory streams (CompressionStream, ReadableStream resources).
    "op_compression_write",
    "op_readable_stream_resource_write_buf",
    "op_readable_stream_resource_write_error",
    "op_readable_stream_resource_write_sync",
    // URLPattern matching ("process" in the name).
    "op_urlpattern_process_match_input",
    // A socket under the network policy ("open" in the name).
    "op_nextrs_socket_open",
    // deno_core's writes to a resource id; no resource is a file (the
    // test checks the resource table and that ids 0-3 are bad resources).
    "op_write",
    "op_write_all",
    "op_write_sync",
    "op_write_type_error",
];

// ---------------------------------------------------------------------------
// Environment
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn the_environment_is_only_what_was_granted() {
    let project = Project::new("env");
    let executor = project.start(None);
    let out = run(&executor, &project, None, "env").await;
    assert_eq!(out["granted"], "granted", "{out}");
    assert_eq!(out["hostPath"], Value::Null, "{out}");
    assert_eq!(out["hostHome"], Value::Null, "{out}");
    let expected = [
        "G9_GRANTED",
        "NEXTRS_TEST",
        "NEXTRS_TEST_RAW_OPS",
        "NODE_ENV",
    ];
    assert_eq!(out["keys"], serde_json::json!(expected), "{out}");
    // The op the bootstrap reads holds the same set: no host variable is
    // reachable below the shim either.
    assert_eq!(out["rawKeys"], serde_json::json!(expected), "{out}");
}

// ---------------------------------------------------------------------------
// Network
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn fetch_destinations_redirects_and_metadata_addresses() {
    let project = Project::new("fetch");
    let peers = Peers::start().await;
    let executor = project.start(Some(peers.network()));
    let out = run(&executor, &project, Some(&peers), "fetch").await;

    assert_eq!(ok(&out["allowed"], "allowed"), 200);
    assert_eq!(ok(&out["apiAllowed"], "API allowed"), 200);
    assert_eq!(ok(&out["redirectAllowed"], "redirect allowed"), 200);

    refused_with(
        &out["otherPort"],
        "ERR_NEXTRS_NET_DENIED",
        "not allowed",
        "port",
    );
    refused(&out["apiOtherPort"], "ERR_NEXTRS_NET_DENIED", "API port");
    for case in ["fileScheme", "ftpScheme", "dataScheme", "credentials"] {
        refused(&out[case], "ERR_NEXTRS_NET_DENIED", case);
    }
    // Next's internal flag reaches only the server's own routes.
    refused(
        &out["internalFlag"],
        "ERR_NEXTRS_NET_DENIED",
        "internal flag",
    );
    // A Host header cannot retarget an allowed connection.
    assert!(out["hostHeader"].get("err").is_some(), "{out}");
    // Every redirect hop is checked again.
    for case in ["redirectOtherPort", "redirectMetadata", "redirectFile"] {
        assert!(out[case].get("err").is_some(), "{case}: {out}");
    }
    refused(
        &out["redirectMetadata"],
        "ERR_NEXTRS_NET_DENIED",
        "redirect to metadata",
    );
    // Metadata addresses, in every spelling the URL parser accepts, are
    // refused by the address check although a rule lists them.
    for (url, result) in out["metadata"].as_object().unwrap() {
        refused_with(result, "ERR_NEXTRS_NET_DENIED", "address", url);
    }
    // The refused destinations were never contacted.
    assert_eq!(peers.http_other.accepted(), 0);
    assert!(peers.http.accepted() >= 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn sockets_dns_and_tls_exceptions() {
    let project = Project::new("sockets");
    let peers = Peers::start().await;
    let executor = project.start(Some(peers.network()));
    let out = run(&executor, &project, Some(&peers), "sockets").await;

    assert_eq!(ok(&out["allowed"], "allowed"), "connected");
    let answers = ok(&out["lookupListed"], "lookup listed");
    assert!(
        answers.as_array().unwrap().contains(&"127.0.0.1".into()),
        "{out}"
    );

    refused_with(
        &out["otherPort"],
        "ERR_NEXTRS_NET_DENIED",
        "not allowed",
        "port",
    );
    for case in ["metadata", "metadataV6", "metadataMapped", "metadataNat64"] {
        refused_with(&out[case], "ERR_NEXTRS_NET_DENIED", "address", case);
    }
    refused(
        &out["unlistedName"],
        "ERR_NEXTRS_NET_DENIED",
        "unlisted name",
    );
    // Names no rule lists are refused before any query is sent.
    refused(&out["lookupUnlisted"], "ERR_NEXTRS_NET_DENIED", "lookup");
    refused(
        &out["apiLookupUnlisted"],
        "ERR_NEXTRS_NET_DENIED",
        "API lookup",
    );

    // Certificate verification cannot be turned off from code: the raw
    // upgrade with `insecure` is refused in Rust without the operator's
    // per-destination opt-in.
    assert_eq!(out["insecureAllowedCheck"], false, "{out}");
    refused_with(
        &out["tlsInsecure"],
        "ERR_NEXTRS_TLS_VERIFY_REQUIRED",
        "--net-tls-insecure",
        "insecure",
    );
    // ALPN names outside 1-255 bytes are a configuration error (they
    // aborted debug builds inside the op).
    assert!(
        out["emptyAlpn"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("ALPN"),
        "{out}"
    );
    assert_eq!(peers.tcp_denied.accepted(), 0);

    // With the opt-in for one destination, the same upgrade passes the
    // check there (and then fails the handshake against a plain peer)
    // and is still refused for another destination.
    let mut network = peers.network();
    network
        .add_tls_insecure(
            format!("tcp://127.0.0.1:{}", peers.tcp.port())
                .parse()
                .unwrap(),
        )
        .unwrap();
    let opted_in = project.start(Some(network));
    let out = run(&opted_in, &project, Some(&peers), "sockets").await;
    assert_eq!(out["insecureAllowedCheck"], true, "{out}");
    let insecure = &out["tlsInsecure"];
    assert!(insecure.get("err").is_some(), "{out}");
    assert_ne!(insecure["err"], "ERR_NEXTRS_TLS_VERIFY_REQUIRED", "{out}");
    refused(
        &out["tlsInsecureOther"],
        "ERR_NEXTRS_TLS_VERIFY_REQUIRED",
        "other destination",
    );
}

/// Without --net-allow no capability exists: fetch, sockets and lookups
/// are refused in Rust whatever the arguments.
#[tokio::test(flavor = "multi_thread")]
async fn without_rules_nothing_reaches_the_network() {
    let project = Project::new("nonet");
    let executor = project.start(None);
    let out = run(&executor, &project, None, "unavailable").await;
    for case in ["fetch", "socketOpen", "lookup"] {
        refused(&out[case], "ERR_NEXTRS_NET_DENIED", case);
    }
}

/// Non-public addresses need --net-allow-addr even for an allowed name:
/// the whole DNS answer is checked, then only checked addresses are used.
#[tokio::test(flavor = "multi_thread")]
async fn private_addresses_need_the_operator() {
    let project = Project::new("private");
    let peers = Peers::start().await;
    let mut network = peers.network();
    network.policy.allow = [
        format!("http://localhost:{}", peers.http.port()),
        format!("http://127.0.0.1:{}", peers.http.port()),
        format!("tcp://localhost:{}", peers.tcp.port()),
    ]
    .iter()
    .map(|r| r.parse().unwrap())
    .collect();
    network.policy.allow_addrs.clear();
    let executor = project.start(Some(network));
    let out = run(&executor, &project, Some(&peers), "private").await;
    for case in [
        "fetchLocalhost",
        "fetchLoopbackLiteral",
        "connectLocalhost",
        "lookupLocalhost",
    ] {
        refused_with(&out[case], "ERR_NEXTRS_NET_DENIED", "address", case);
    }
    assert_eq!(peers.http.accepted(), 0);
    assert_eq!(peers.tcp.accepted(), 0);
}

// ---------------------------------------------------------------------------
// Processes, native code, runtime internals
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn no_subprocess_native_code_or_process_control() {
    let project = Project::new("process");
    let executor = project.start(None);
    let out = run(&executor, &project, None, "process").await;
    let dist = project.dist().canonicalize().unwrap();

    // Allowed: application modules inside the read roots.
    assert_eq!(ok(&out["requireModule"], "module"), "inside module");
    assert_eq!(
        ok(&out["rawResolveModule"], "raw resolve"),
        dist.join("inside-module.js").to_str().unwrap()
    );
    // Refused.
    for case in [
        "spawn",
        "execSync",
        "worker",
        "processExit",
        "processKill",
        "processAbort",
    ] {
        assert!(out[case].get("err").is_some(), "{case}: {out}");
    }
    refused(&out["spawn"], "ERR_NEXTRS_UNSUPPORTED", "spawn");
    assert!(out["requireAddon"].get("err").is_some(), "{out}");
    // Native code and WebAssembly modules are refused by the Rust loader.
    assert!(
        out["importAddon"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("native addons"),
        "{out}"
    );
    assert!(
        out["importWasm"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("WebAssembly"),
        "{out}"
    );
    // Outside the roots: an error or "not found", never a path.
    let outside = &out["rawResolveOutside"];
    assert!(outside.get("err").is_some() || outside["ok"] == "", "{out}");
    assert_ne!(out["dlopen"], "function", "{out}");
    assert_ne!(out["linkedBinding"], "function", "{out}");
    assert!(out["binding"].get("ok").is_none(), "{out}");
    // The isolate is still serving: nothing above ended it.
    let again = run(&executor, &project, None, "hook").await;
    assert_eq!(again["bootstrap"], "undefined");
}

/// deno_core's `op_panic` is disabled in the op table: even a direct call
/// throws instead of aborting the process (RT-02). Internals stay hidden
/// and deno_core's internal modules cannot be imported.
#[tokio::test(flavor = "multi_thread")]
async fn runtime_internals_stay_closed() {
    let project = Project::new("internals");
    let executor = project.start(None);
    let out = run(&executor, &project, None, "internals").await;
    for case in ["bootstrap", "deno", "internal"] {
        assert_eq!(out[case], "undefined", "{case}: {out}");
    }
    assert_eq!(out["opPanic"]["message"], "op is disabled", "{out}");
    assert!(out["lazyScriptUnknown"].get("err").is_some(), "{out}");
    for case in ["importExtCore", "importExtWeb", "importData"] {
        assert!(out[case].get("err").is_some(), "{case}: {out}");
    }
    assert_eq!(
        out["lazyBuiltins"],
        serde_json::json!(["function", "function", "function"]),
        "{out}"
    );
    // The process and the isolate survived the call.
    let again = run(&executor, &project, None, "internals").await;
    assert_eq!(again["opPanic"]["message"], "op is disabled");
}

// ---------------------------------------------------------------------------
// Policy objects (the checks every op above calls)
// ---------------------------------------------------------------------------

#[test]
fn metadata_addresses_covered_by_allowed_ranges_are_reported() {
    let policy = |ranges: &[&str]| NetworkPolicy {
        allow: Vec::new(),
        allow_addrs: ranges.iter().map(|r| r.parse().unwrap()).collect(),
    };
    let covered = |ranges: &[&str]| -> Vec<String> {
        policy(ranges)
            .allowed_metadata_addresses()
            .into_iter()
            .map(|(range, addr, _)| format!("{range} {addr}"))
            .collect()
    };
    assert!(covered(&["127.0.0.1", "10.0.0.0/8", "::1", "fc00::/8"]).is_empty());
    assert_eq!(
        covered(&["169.254.0.0/16"]),
        [
            "169.254.0.0/16 169.254.169.254",
            "169.254.0.0/16 169.254.170.2",
            "169.254.0.0/16 169.254.170.23"
        ]
    );
    assert_eq!(
        covered(&["fd00::/8"]),
        [
            "fd00::/8 fd00:ec2::254",
            "fd00::/8 fd00:ec2::23",
            "fd00::/8 fd20:ce::254"
        ]
    );
    assert_eq!(covered(&["fd20:ce::/32"]), ["fd20:ce::/32 fd20:ce::254"]);
    // NAT64: the address check judges 64:ff9b::/96 by the embedded IPv4.
    let nat64 = covered(&["64:ff9b::/96"]);
    assert!(
        nat64.contains(&"64:ff9b::/96 64:ff9b::a9fe:a9fe".to_owned()),
        "{nat64:?}"
    );
    assert_eq!(nat64.len(), 5, "{nat64:?}");
    assert_eq!(
        covered(&["100.64.0.0/10"]),
        ["100.64.0.0/10 100.100.100.200"]
    );
    assert_eq!(
        covered(&["169.254.169.254"]),
        ["169.254.169.254/32 169.254.169.254"]
    );
    assert_eq!(covered(&["192.0.0.0/24"]), ["192.0.0.0/24 192.0.0.192"]);
}
