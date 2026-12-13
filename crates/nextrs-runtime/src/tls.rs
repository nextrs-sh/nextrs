//! TLS for outbound sockets (`node:tls`): a rustls `ClientConnection`
//! driven directly over the socket's `TcpStream`, with readiness I/O.
//!
//! One owner of the connection state, no split halves and no lock on every
//! poll; the TLS bytes rustls has not yet processed live inside the
//! `ClientConnection`, never in a pending future, so cancelling a read
//! loses nothing. An idle TLS socket holds rustls's own buffers and nothing
//! else: the transient buffers of a read exist only while bytes are taken
//! from the kernel.
//!
//! Verification is always on: chain to a trusted root (the built-in roots
//! plus `--net-ca-file`, or the connection's own `ca`), validity, and the
//! server name (DNS name or IP address). `rejectUnauthorized: false` is
//! honoured only for destinations the operator listed in
//! `--net-tls-insecure`; even then the handshake signatures are verified,
//! the connection is marked unauthorized with the verifier's error, logged
//! and counted. TLS 1.2 and 1.3 only; no renegotiation; no session
//! resumption (every connection is a full handshake).
//!
//! STARTTLS (`tls.connect({ socket })`): the plain socket's pending read is
//! cancelled (readiness-based, so it consumed nothing), and the handshake
//! starts on the same stream. Bytes JavaScript received before the upgrade
//! stay with the plain socket, as in Node; plaintext a peer injects after
//! its "go ahead" reply is parsed as TLS and fails the handshake.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use deno_core::{CancelHandle, OpState, op2};
use deno_error::JsErrorBox;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme};
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;

use crate::metrics;
use crate::net::NetworkConfig;
use crate::sockets::{
    SocketEntry, SocketError, SocketHost, Sockets, Transport, read_raw, write_plain,
};

/// Most TLS record bytes one read takes from the kernel. rustls refuses
/// more ciphertext once it holds over 16 KiB of undelivered plaintext, and
/// plaintext never exceeds the ciphertext fed, so with the plaintext drained
/// before every fill a 16 KiB fill can never overflow it.
const TLS_READ_CHUNK: usize = 16 * 1024;
/// Most plaintext bytes one read hands to JavaScript.
const PLAIN_READ_CHUNK: usize = 64 * 1024;
/// Keep the record output buffer when it is this small; shrink otherwise.
const OUT_KEEP: usize = 16 * 1024;

// ---------------------------------------------------------------------------
// Process-wide TLS defaults (built lazily: an application that never uses
// TLS sockets pays for nothing)
// ---------------------------------------------------------------------------

pub(crate) struct TlsDefaults {
    provider: Arc<rustls::crypto::CryptoProvider>,
    /// The built-in roots plus `--net-ca-file`.
    roots: Arc<rustls::RootCertStore>,
}

impl TlsDefaults {
    pub(crate) fn new(config: &NetworkConfig) -> Result<Self, String> {
        Ok(Self {
            provider: Arc::new(rustls::crypto::ring::default_provider()),
            roots: Arc::new(config.root_store()?),
        })
    }

    /// A client config for one connection. The verifier records the leaf
    /// certificate and its verdict for the connection (Node's error codes
    /// need the leaf; rustls drops it after a failed handshake); with
    /// `enforce` off (operator opt-in only) the verdict is recorded instead
    /// of failing the handshake. Configs are small (the roots are shared),
    /// so one per connection costs little.
    fn build(
        &self,
        options: &ContextOptions,
        recorder: Arc<Recorder>,
    ) -> Result<ClientConfig, SocketError> {
        let roots = match &options.ca {
            // A connection's own `ca` replaces the roots, as in Node. An
            // empty list (`ca: tls.rootCertificates`) keeps the built-in
            // roots, which is what that idiom asks for.
            Some(pems) if pems.is_empty() => self.roots.clone(),
            Some(pems) => {
                let mut store = rustls::RootCertStore::empty();
                for pem in pems {
                    let mut added = 0;
                    for cert in CertificateDer::pem_slice_iter(pem.as_bytes()) {
                        let cert = cert.map_err(|e| {
                            SocketError::TlsConfig(format!("ca: not a PEM certificate: {e}"))
                        })?;
                        store
                            .add(cert)
                            .map_err(|e| SocketError::TlsConfig(format!("ca: {e}")))?;
                        added += 1;
                    }
                    if added == 0 {
                        return Err(SocketError::TlsConfig(
                            "ca: no certificate in the value".into(),
                        ));
                    }
                }
                Arc::new(store)
            }
            None => self.roots.clone(),
        };
        let versions: Vec<&'static rustls::SupportedProtocolVersion> = [
            (&rustls::version::TLS12, 2u8),
            (&rustls::version::TLS13, 3u8),
        ]
        .into_iter()
        .filter(|(_, minor)| *minor >= options.min_version && *minor <= options.max_version)
        .map(|(version, _)| version)
        .collect();
        if versions.is_empty() {
            return Err(SocketError::TlsConfig(
                "no TLS version satisfies minVersion and maxVersion (TLS 1.2 and 1.3 are available)"
                    .into(),
            ));
        }
        let builder = ClientConfig::builder_with_provider(self.provider.clone())
            .with_protocol_versions(&versions)
            .map_err(|e| SocketError::TlsConfig(e.to_string()))?;
        let verifier = rustls::client::WebPkiServerVerifier::builder_with_provider(
            roots,
            self.provider.clone(),
        )
        .build()
        .map_err(|e| SocketError::TlsConfig(e.to_string()))?;
        let builder = builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(RecordingVerifier {
                inner: verifier,
                recorder,
            }));
        let mut config = match (&options.cert, &options.key) {
            (Some(cert), Some(key)) => {
                let certs = CertificateDer::pem_slice_iter(cert.as_bytes())
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| SocketError::TlsConfig(format!("cert: {e}")))?;
                if certs.is_empty() {
                    return Err(SocketError::TlsConfig(
                        "cert: no certificate in the value".into(),
                    ));
                }
                let key = PrivateKeyDer::from_pem_slice(key.as_bytes())
                    .map_err(|e| SocketError::TlsConfig(format!("key: {e}")))?;
                builder
                    .with_client_auth_cert(certs, key)
                    .map_err(|e| SocketError::TlsConfig(format!("client certificate: {e}")))?
            }
            (None, None) => builder.with_no_client_auth(),
            _ => {
                return Err(SocketError::TlsConfig(
                    "cert and key must be given together".into(),
                ));
            }
        };
        // A protocol name is 1 to 255 bytes on the wire (RFC 7301). rustls
        // asserts this only in debug builds (an abort inside the op) and
        // otherwise sends a malformed ClientHello.
        if let Some(bad) = options
            .alpn
            .iter()
            .find(|protocol| protocol.is_empty() || protocol.len() > 255)
        {
            return Err(SocketError::TlsConfig(format!(
                "ALPN protocol names must be 1 to 255 bytes (got {})",
                bad.len()
            )));
        }
        // The extension's list length is 16 bits.
        if options.alpn.iter().map(|p| p.len() + 1).sum::<usize>() > 65_533 {
            return Err(SocketError::TlsConfig(
                "ALPN protocol list longer than 65,533 bytes".into(),
            ));
        }
        config.alpn_protocols = options
            .alpn
            .iter()
            .map(|protocol| protocol.as_bytes().to_vec())
            .collect();
        // Full handshakes only, explicitly (configs are per connection
        // today; this keeps it true if they are ever shared).
        config.resumption = rustls::client::Resumption::disabled();
        Ok(config)
    }
}

/// What one connection's verifier saw: the leaf certificate and, if the
/// chain, validity or name check failed, the failure as Node names it.
#[derive(Debug)]
pub(crate) struct Recorder {
    /// Fail the handshake on a verification error (always, except for the
    /// operator's `--net-tls-insecure` destinations).
    enforce: bool,
    leaf: Mutex<Option<Vec<u8>>>,
    verdict: Mutex<Option<SocketError>>,
}

impl Recorder {
    fn new(enforce: bool) -> Arc<Self> {
        Arc::new(Self {
            enforce,
            leaf: Mutex::new(None),
            verdict: Mutex::new(None),
        })
    }

    fn verdict(&self) -> Option<SocketError> {
        self.verdict
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// The WebPKI verifier with a recorder in front: records the leaf, and the
/// verdict when verification is not enforced (`rejectUnauthorized: false`
/// on an operator-listed destination). Handshake signatures are always
/// verified, so the peer at least holds the key of the certificate it
/// presents.
#[derive(Debug)]
struct RecordingVerifier {
    inner: Arc<rustls::client::WebPkiServerVerifier>,
    recorder: Arc<Recorder>,
}

impl ServerCertVerifier for RecordingVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        *self.recorder.leaf.lock().unwrap_or_else(|e| e.into_inner()) = Some(end_entity.to_vec());
        match self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        ) {
            Ok(verified) => Ok(verified),
            Err(error) => {
                *self
                    .recorder
                    .verdict
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) =
                    Some(SocketError::tls_handshake(&error, end_entity));
                if self.recorder.enforce {
                    Err(error)
                } else {
                    Ok(ServerCertVerified::assertion())
                }
            }
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

// ---------------------------------------------------------------------------
// Secure contexts (`tls.createSecureContext`)
// ---------------------------------------------------------------------------

/// What a secure context or a connection may configure. PEM text only.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ContextOptions {
    pub ca: Option<Vec<String>>,
    pub cert: Option<String>,
    pub key: Option<String>,
    #[serde(default)]
    pub alpn: Vec<String>,
    /// TLS minor versions: 2 or 3.
    #[serde(default = "two")]
    pub min_version: u8,
    #[serde(default = "three")]
    pub max_version: u8,
}

impl Default for ContextOptions {
    fn default() -> Self {
        Self {
            ca: None,
            cert: None,
            key: None,
            alpn: Vec::new(),
            min_version: 2,
            max_version: 3,
        }
    }
}

fn two() -> u8 {
    2
}

fn three() -> u8 {
    3
}

/// Secure contexts an isolate created, by handle: options validated by
/// building a config once; each connection builds its own.
#[derive(Default)]
pub(crate) struct TlsContexts {
    next_id: u32,
    contexts: HashMap<u32, Arc<ContextOptions>>,
}

/// Validates PEM material and options; returns a handle.
#[op2]
#[smi]
pub(crate) fn op_nextrs_tls_context(
    state: &mut OpState,
    #[serde] options: ContextOptions,
) -> Result<u32, JsErrorBox> {
    let host = socket_host(state)?;
    host.tls()
        .build(&options, Recorder::new(true))
        .map_err(SocketError::into_js)?;
    let contexts = state.borrow_mut::<TlsContexts>();
    let live = &contexts.contexts;
    let id = crate::ids::next_free(&mut contexts.next_id, |id| live.contains_key(&id));
    contexts.contexts.insert(id, Arc::new(options));
    Ok(id)
}

#[op2(fast)]
pub(crate) fn op_nextrs_tls_context_release(state: &mut OpState, #[smi] id: u32) {
    state.borrow_mut::<TlsContexts>().contexts.remove(&id);
}

fn socket_host(state: &OpState) -> Result<Arc<SocketHost>, JsErrorBox> {
    state
        .borrow::<crate::sockets::SocketCapability>()
        .0
        .clone()
        .ok_or(SocketError::NoCapability)
        .map_err(SocketError::into_js)
}

// ---------------------------------------------------------------------------
// The connection
// ---------------------------------------------------------------------------

pub(crate) struct TlsConn {
    stream: Rc<TcpStream>,
    conn: RefCell<ClientConnection>,
    /// Plaintext rustls holds that JavaScript has not read yet, and whether
    /// the peer sent close_notify (from the last `process_new_packets`).
    pending_plaintext: Cell<usize>,
    peer_closed: Cell<bool>,
    /// Serialises writers of TLS records to the socket (a read that must
    /// flush an alert, and a write) so records never interleave.
    out: tokio::sync::Mutex<Vec<u8>>,
    recorder: Arc<Recorder>,
}

impl TlsConn {
    pub(crate) fn stream(&self) -> Rc<TcpStream> {
        self.stream.clone()
    }

    /// Writes every TLS record rustls has queued. Holds the output lock
    /// across the socket writes, so a concurrent flusher waits. The buffer
    /// is kept only while small.
    async fn flush(&self, cancel: &Rc<CancelHandle>) -> Result<(), SocketError> {
        use deno_core::CancelFuture;
        let mut out = self
            .out
            .lock()
            .or_cancel(cancel)
            .await
            .map_err(|_| SocketError::Cancelled)?;
        let result = loop {
            out.clear();
            {
                let mut conn = self.conn.borrow_mut();
                if !conn.wants_write() {
                    break Ok(());
                }
                if let Err(e) = conn.write_tls(&mut *out) {
                    break Err(SocketError::io(&e, "write", None));
                }
            }
            if let Err(error) = write_plain(&self.stream, &out, cancel).await {
                break Err(error);
            }
        };
        if out.capacity() > OUT_KEEP {
            *out = Vec::new();
        } else {
            out.clear();
        }
        result
    }

    /// Reads TLS records from the socket into rustls and processes them.
    /// `Ok(false)` at EOF (the peer closed without `close_notify`, which
    /// MySQL and Redis servers do; Node ignores it too).
    async fn fill(&self, cancel: &Rc<CancelHandle>) -> Result<bool, SocketError> {
        let Some(raw) = read_raw(&self.stream, cancel, TLS_READ_CHUNK).await? else {
            return Ok(false);
        };
        let mut conn = self.conn.borrow_mut();
        let mut slice: &[u8] = &raw;
        while !slice.is_empty() {
            conn.read_tls(&mut slice)
                .map_err(|e| SocketError::io(&e, "read", None))?;
            let state = conn.process_new_packets().map_err(|error| {
                let leaf = self
                    .recorder
                    .leaf
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                    .unwrap_or_default();
                SocketError::tls_handshake(&error, &CertificateDer::from(leaf))
            })?;
            self.pending_plaintext.set(state.plaintext_bytes_to_read());
            if state.peer_has_closed() {
                self.peer_closed.set(true);
            }
        }
        Ok(true)
    }

    pub(crate) async fn handshake(&self, cancel: &Rc<CancelHandle>) -> Result<(), SocketError> {
        loop {
            self.flush(cancel).await?;
            if !self.conn.borrow().is_handshaking() {
                return Ok(());
            }
            if !self.fill(cancel).await? {
                return Err(SocketError::Io {
                    code: "ECONNRESET",
                    detail: "read ECONNRESET (the peer closed during the TLS handshake)".into(),
                });
            }
        }
    }

    /// The next plaintext (at most 64 KiB), or `None` at the end: a clean
    /// close_notify, or the peer closing without one.
    pub(crate) async fn read(
        &self,
        cancel: &Rc<CancelHandle>,
    ) -> Result<Option<Vec<u8>>, SocketError> {
        loop {
            let pending = self.pending_plaintext.get();
            if pending > 0 {
                let mut buf = vec![0u8; pending.min(PLAIN_READ_CHUNK)];
                let n = self
                    .conn
                    .borrow_mut()
                    .reader()
                    .read(&mut buf)
                    .map_err(|e| SocketError::io(&e, "read", None))?;
                self.pending_plaintext.set(pending - n);
                if n > 0 {
                    buf.truncate(n);
                    return Ok(Some(buf));
                }
            }
            if self.peer_closed.get() {
                return Ok(None);
            }
            if self.conn.borrow().wants_write() {
                self.flush(cancel).await?;
            }
            if !self.fill(cancel).await? {
                return Ok(None);
            }
        }
    }

    /// Encrypts and sends `data`. rustls accepts at most 64 KiB of records
    /// before they are flushed, so the data is written and flushed in
    /// pieces; nothing queues beyond one piece.
    pub(crate) async fn write(
        &self,
        data: &[u8],
        cancel: &Rc<CancelHandle>,
    ) -> Result<(), SocketError> {
        let mut offset = 0;
        while offset < data.len() {
            let n = self
                .conn
                .borrow_mut()
                .writer()
                .write(&data[offset..])
                .map_err(|e| SocketError::io(&e, "write", None))?;
            offset += n;
            self.flush(cancel).await?;
            if n == 0 {
                return Err(SocketError::io(
                    &std::io::Error::from(std::io::ErrorKind::WriteZero),
                    "write",
                    None,
                ));
            }
        }
        Ok(())
    }

    /// `close_notify`, then FIN.
    pub(crate) async fn shutdown(&self, cancel: &Rc<CancelHandle>) -> Result<(), SocketError> {
        self.conn.borrow_mut().send_close_notify();
        self.flush(cancel).await?;
        crate::sockets::shutdown_write(&self.stream)
    }

    fn info(&self, server_name: &str) -> TlsInfo {
        let conn = self.conn.borrow();
        let authorization_error = self.recorder.verdict().map(|error| error.to_js());
        TlsInfo {
            authorized: authorization_error.is_none(),
            authorization_error,
            protocol: conn.protocol_version().map(|v| match v {
                rustls::ProtocolVersion::TLSv1_2 => "TLSv1.2",
                rustls::ProtocolVersion::TLSv1_3 => "TLSv1.3",
                _ => "unknown",
            }),
            cipher: conn.negotiated_cipher_suite().map(|suite| {
                let standard = format!("{:?}", suite.suite());
                CipherInfo {
                    name: openssl_cipher_name(&standard).to_owned(),
                    standard_name: standard,
                    version: match suite {
                        rustls::SupportedCipherSuite::Tls13(_) => "TLSv1.3",
                        rustls::SupportedCipherSuite::Tls12(_) => "TLSv1.2",
                    },
                }
            }),
            alpn_protocol: conn
                .alpn_protocol()
                .map(|p| String::from_utf8_lossy(p).into_owned()),
            server_name: server_name.to_owned(),
            peer_certificates: conn
                .peer_certificates()
                .map(|chain| chain.iter().map(|c| c.to_vec().into()).collect())
                .unwrap_or_default(),
        }
    }
}

/// OpenSSL's name for a cipher suite, as Node's `getCipher().name`.
fn openssl_cipher_name(standard: &str) -> &'static str {
    match standard {
        "TLS13_AES_256_GCM_SHA384" => "TLS_AES_256_GCM_SHA384",
        "TLS13_AES_128_GCM_SHA256" => "TLS_AES_128_GCM_SHA256",
        "TLS13_CHACHA20_POLY1305_SHA256" => "TLS_CHACHA20_POLY1305_SHA256",
        "TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384" => "ECDHE-ECDSA-AES256-GCM-SHA384",
        "TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256" => "ECDHE-ECDSA-AES128-GCM-SHA256",
        "TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256" => "ECDHE-ECDSA-CHACHA20-POLY1305",
        "TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384" => "ECDHE-RSA-AES256-GCM-SHA384",
        "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256" => "ECDHE-RSA-AES128-GCM-SHA256",
        "TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256" => "ECDHE-RSA-CHACHA20-POLY1305",
        _ => "unknown",
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CipherInfo {
    pub name: String,
    pub standard_name: String,
    pub version: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TlsInfo {
    pub authorized: bool,
    pub authorization_error: Option<String>,
    pub protocol: Option<&'static str>,
    pub cipher: Option<CipherInfo>,
    pub alpn_protocol: Option<String>,
    pub server_name: String,
    /// The peer's chain, DER, leaf first.
    pub peer_certificates: Vec<deno_core::ToJsBuffer>,
}

// ---------------------------------------------------------------------------
// Ops
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UpgradeArgs {
    /// The name verified against the certificate (SNI for a DNS name; an
    /// IP address is verified against IP SANs and sends no SNI).
    pub server_name: String,
    /// A `createSecureContext` handle, or per-connection options.
    pub context: Option<u32>,
    #[serde(default)]
    pub options: ContextOptions,
    /// `rejectUnauthorized: false`: only with the operator's opt-in.
    #[serde(default)]
    pub insecure: bool,
}

/// Whether `rejectUnauthorized: false` is allowed for this destination
/// (checked by JavaScript before connecting, so nothing is contacted).
#[op2(fast)]
pub(crate) fn op_nextrs_tls_insecure_allowed(
    state: &mut OpState,
    #[string] host: &str,
    #[smi] port: u32,
) -> bool {
    u16::try_from(port).is_ok_and(|port| {
        socket_host(state).is_ok_and(|socket_host| socket_host.tls_insecure_allowed(host, port))
    })
}

/// Starts TLS on a connected plain socket (direct TLS right after the TCP
/// connect, or STARTTLS after a protocol preamble). Same id; the plain
/// socket's pending read is cancelled first.
#[op2]
#[serde]
pub(crate) async fn op_nextrs_socket_upgrade_tls(
    state: Rc<RefCell<OpState>>,
    #[smi] id: u32,
    #[serde] args: UpgradeArgs,
) -> Result<TlsInfo, JsErrorBox> {
    let (entry, host, context) = {
        let state = state.borrow();
        let entry = state
            .borrow::<Sockets>()
            .get(id)
            .map_err(SocketError::into_js)?;
        let host = socket_host(&state)?;
        let context = match args.context {
            Some(handle) => Some(
                state
                    .borrow::<TlsContexts>()
                    .contexts
                    .get(&handle)
                    .cloned()
                    .ok_or_else(|| {
                        SocketError::TlsConfig("the secure context was released".into()).into_js()
                    })?,
            ),
            None => None,
        };
        (entry, host, context)
    };
    let started = std::time::Instant::now();
    match upgrade(&host, &entry, &args, context).await {
        Ok(info) => {
            host.counters().observe_socket_connect(started.elapsed());
            Ok(info)
        }
        Err(error) => {
            if !matches!(error, SocketError::Cancelled) {
                host.counters().socket_failed(error.reason());
                entry.note_closed(metrics::CLOSED_ERROR);
            }
            Err(error.into_js())
        }
    }
}

async fn upgrade(
    host: &Arc<SocketHost>,
    entry: &Rc<SocketEntry>,
    args: &UpgradeArgs,
    context: Option<Arc<ContextOptions>>,
) -> Result<TlsInfo, SocketError> {
    let _busy = entry.begin_upgrade()?;
    // The destination is the one the policy checked at connect, never one
    // JavaScript names at upgrade time.
    let (dest_host, dest_port) = entry.target().ok_or(SocketError::NotConnected)?;
    let destination = format!("tcp://{dest_host}:{dest_port}");
    if args.insecure && !host.tls_insecure_allowed(&dest_host, dest_port) {
        return Err(SocketError::VerifyRequired(destination));
    }
    let recorder = Recorder::new(!args.insecure);
    let options = match context {
        // The secure context's material, plus what the connection adds
        // (ALPN, versions).
        Some(context) => {
            let mut merged = context.clone_options();
            merge(&mut merged, &args.options);
            merged
        }
        None => args.options.clone_options(),
    };
    let config = Arc::new(host.tls().build(&options, recorder.clone())?);
    let server_name = ServerName::try_from(args.server_name.clone())
        .map_err(|e| SocketError::TlsConfig(format!("servername '{}': {e}", args.server_name)))?;
    let stream = entry.stream()?;
    // Cancel the plain read pump (it consumed nothing); install a fresh
    // handle for TLS reads.
    let read_cancel = entry.cancel_read();
    let conn = ClientConnection::new(config, server_name)
        .map_err(|e| SocketError::TlsConfig(e.to_string()))?;
    let tls = Rc::new(TlsConn {
        stream,
        conn: RefCell::new(conn),
        pending_plaintext: Cell::new(0),
        peer_closed: Cell::new(false),
        out: tokio::sync::Mutex::new(Vec::new()),
        recorder: recorder.clone(),
    });
    *entry.transport.borrow_mut() = Transport::Upgrading(tls.clone());
    if let Err(error) = tls.handshake(&read_cancel).await {
        if entry.close.is_canceled() {
            return Err(SocketError::Cancelled);
        }
        *entry.transport.borrow_mut() = Transport::Closed;
        return Err(error);
    }
    if entry.close.is_canceled() {
        return Err(SocketError::Cancelled);
    }
    *entry.transport.borrow_mut() = Transport::Tls(tls.clone());
    entry.set_tls();
    if args.insecure {
        metrics::add(&host.counters().socket_tls_insecure, 1);
        tracing::warn!(
            target: "nextrs::sockets",
            %destination,
            verdict = recorder.verdict().map(|e| e.to_js()).unwrap_or_else(|| "verified".into()),
            "TLS connection made with certificate verification disabled by the application (operator opt-in --net-tls-insecure)"
        );
    }
    Ok(tls.info(&args.server_name))
}

impl ContextOptions {
    fn clone_options(&self) -> Self {
        Self {
            ca: self.ca.clone(),
            cert: self.cert.clone(),
            key: self.key.clone(),
            alpn: self.alpn.clone(),
            min_version: self.min_version,
            max_version: self.max_version,
        }
    }
}

/// A connection's options on top of its secure context's: material only
/// when given, ALPN when offered, versions narrowed by both.
fn merge(into: &mut ContextOptions, from: &ContextOptions) {
    if from.ca.is_some() {
        into.ca = from.ca.clone();
    }
    if from.cert.is_some() {
        into.cert = from.cert.clone();
    }
    if from.key.is_some() {
        into.key = from.key.clone();
    }
    if !from.alpn.is_empty() {
        into.alpn = from.alpn.clone();
    }
    into.min_version = into.min_version.max(from.min_version);
    into.max_version = into.max_version.min(from.max_version);
}

/// `tls.checkServerIdentity(hostname, cert)`: the WebPKI name check on a
/// DER certificate; `None` when the name matches, else the reason.
#[op2]
#[string]
pub(crate) fn op_nextrs_tls_check_identity(
    #[string] host: &str,
    #[buffer] der: &[u8],
) -> Option<String> {
    let cert = CertificateDer::from(der.to_vec());
    let parsed = match rustls::server::ParsedCertificate::try_from(&cert) {
        Ok(parsed) => parsed,
        Err(error) => return Some(error.to_string()),
    };
    let name = match ServerName::try_from(host.to_owned()) {
        Ok(name) => name,
        Err(error) => return Some(error.to_string()),
    };
    rustls::client::verify_server_name(&parsed, &name)
        .err()
        .map(|error| error.to_string())
}

/// `tls.rootCertificates`: Node lists its bundled Mozilla roots as PEM.
/// NextRS compiles the same roots in as trust anchors (subject and public
/// key, no certificate bodies), so there is no PEM to return: the list is
/// empty, and an empty `ca` means the built-in roots. Reported once.
#[op2]
#[serde]
pub(crate) fn op_nextrs_tls_root_certificates() -> Vec<String> {
    Vec::new()
}

/// The fields of a DER certificate Node's `getPeerCertificate()` exposes.
#[op2]
#[serde]
pub(crate) fn op_nextrs_x509_parse(#[buffer] der: &[u8]) -> Result<x509::Certificate, JsErrorBox> {
    x509::parse(der).map_err(|e| JsErrorBox::generic(format!("ERR_TLS_CERT: {e}")))
}

impl SocketError {
    /// A handshake failure as Node names it (OpenSSL's verification codes
    /// for certificate problems; `ERR_TLS_CERT_ALTNAME_INVALID` for the
    /// name; `ERR_SSL_*` for protocol-level failures).
    pub(crate) fn tls_handshake(error: &rustls::Error, leaf: &CertificateDer<'_>) -> Self {
        use rustls::CertificateError as C;
        let (code, message): (&'static str, String) = match error {
            rustls::Error::InvalidCertificate(reason) => match reason {
                C::UnknownIssuer => {
                    if x509::is_self_signed(leaf) {
                        (
                            "DEPTH_ZERO_SELF_SIGNED_CERT",
                            "self-signed certificate".into(),
                        )
                    } else {
                        (
                            "UNABLE_TO_GET_ISSUER_CERT_LOCALLY",
                            "unable to get local issuer certificate".into(),
                        )
                    }
                }
                C::Expired | C::ExpiredContext { .. } => {
                    ("CERT_HAS_EXPIRED", "certificate has expired".into())
                }
                C::NotValidYet | C::NotValidYetContext { .. } => {
                    ("CERT_NOT_YET_VALID", "certificate is not yet valid".into())
                }
                C::NotValidForName | C::NotValidForNameContext { .. } => (
                    "ERR_TLS_CERT_ALTNAME_INVALID",
                    "Hostname/IP does not match certificate's altnames".into(),
                ),
                C::Revoked => ("CERT_REVOKED", "certificate revoked".into()),
                C::BadSignature => (
                    "CERT_SIGNATURE_FAILURE",
                    "certificate signature failure".into(),
                ),
                C::BadEncoding => ("ERR_TLS_CERT", "certificate is not valid DER".into()),
                C::Other(inner) if format!("{inner:?}").contains("CaUsedAsEndEntity") => (
                    "UNABLE_TO_VERIFY_LEAF_SIGNATURE",
                    "the server presented a CA certificate as its own certificate (a self-signed \
                     certificate trusted as its own CA); NextRS verifies a server certificate issued \
                     by a CA (CA:FALSE) and does not accept the CA certificate itself"
                        .into(),
                ),
                other => ("UNABLE_TO_VERIFY_LEAF_SIGNATURE", format!("{other:?}")),
            },
            rustls::Error::AlertReceived(alert) => {
                let name = format!("{alert:?}")
                    .chars()
                    .flat_map(|c| {
                        if c.is_ascii_uppercase() {
                            vec!['_', c]
                        } else {
                            vec![c.to_ascii_uppercase()]
                        }
                    })
                    .collect::<String>();
                let name: String = name
                    .trim_start_matches('_')
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                (
                    leak_code(format!("ERR_SSL_TLSV1_ALERT_{name}")),
                    format!("received a TLS alert from the peer: {alert:?}"),
                )
            }
            rustls::Error::InvalidMessage(_) => (
                "ERR_SSL_WRONG_VERSION_NUMBER",
                "the peer did not speak TLS (wrong version number)".into(),
            ),
            rustls::Error::InappropriateMessage { .. }
            | rustls::Error::InappropriateHandshakeMessage { .. } => (
                "ERR_SSL_UNEXPECTED_MESSAGE",
                "the peer sent an unexpected TLS message".into(),
            ),
            rustls::Error::PeerMisbehaved(reason) => (
                "ERR_SSL_UNEXPECTED_MESSAGE",
                format!("the peer misbehaved: {reason:?}"),
            ),
            rustls::Error::PeerIncompatible(reason) => (
                "ERR_SSL_SSLV3_ALERT_HANDSHAKE_FAILURE",
                format!("the peer is incompatible: {reason:?}"),
            ),
            other => ("ERR_SSL_HANDSHAKE", other.to_string()),
        };
        Self::TlsHandshake { code, message }
    }
}

/// Alert names are a small fixed set; interning them keeps `code()` a
/// `&'static str` like every other code.
fn leak_code(code: String) -> &'static str {
    static CODES: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let mut codes = CODES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = codes.iter().find(|c| **c == code) {
        return existing;
    }
    let leaked: &'static str = Box::leak(code.into_boxed_str());
    codes.push(leaked);
    leaked
}

// ---------------------------------------------------------------------------
// X.509 fields (for getPeerCertificate), over a minimal DER reader
// ---------------------------------------------------------------------------

pub(crate) mod x509 {
    use serde::Serialize;
    use sha2::Digest;
    use std::collections::BTreeMap;

    #[derive(Debug, Default, Serialize)]
    #[serde(rename_all = "camelCase")]
    pub struct Certificate {
        pub subject: BTreeMap<String, String>,
        pub issuer: BTreeMap<String, String>,
        /// `DNS:a, IP Address:1.2.3.4`, as Node formats it.
        pub subjectaltname: Option<String>,
        pub valid_from: String,
        pub valid_to: String,
        pub serial_number: String,
        pub fingerprint: String,
        pub fingerprint256: String,
        pub fingerprint512: String,
        pub is_ca: bool,
    }

    struct Reader<'a> {
        data: &'a [u8],
        pos: usize,
    }

    #[derive(Debug)]
    pub struct Tlv<'a> {
        pub tag: u8,
        pub value: &'a [u8],
    }

    impl<'a> Reader<'a> {
        fn new(data: &'a [u8]) -> Self {
            Self { data, pos: 0 }
        }

        fn done(&self) -> bool {
            self.pos >= self.data.len()
        }

        fn byte(&mut self) -> Result<u8, &'static str> {
            let b = *self.data.get(self.pos).ok_or("truncated")?;
            self.pos += 1;
            Ok(b)
        }

        fn tlv(&mut self) -> Result<Tlv<'a>, &'static str> {
            let tag = self.byte()?;
            if tag & 0x1f == 0x1f {
                return Err("multi-byte tags are not supported");
            }
            let first = self.byte()?;
            let len = if first < 0x80 {
                usize::from(first)
            } else {
                let n = usize::from(first & 0x7f);
                if n == 0 || n > 4 {
                    return Err("bad length");
                }
                let mut len = 0usize;
                for _ in 0..n {
                    len = (len << 8) | usize::from(self.byte()?);
                }
                len
            };
            let end = self.pos.checked_add(len).ok_or("bad length")?;
            let value = self.data.get(self.pos..end).ok_or("truncated")?;
            self.pos = end;
            Ok(Tlv { tag, value })
        }
    }

    fn expect<'a>(reader: &mut Reader<'a>, tag: u8) -> Result<Tlv<'a>, &'static str> {
        let tlv = reader.tlv()?;
        if tlv.tag != tag {
            return Err("unexpected tag");
        }
        Ok(tlv)
    }

    const SEQUENCE: u8 = 0x30;
    const SET: u8 = 0x31;
    const INTEGER: u8 = 0x02;
    const OID: u8 = 0x06;
    const UTC_TIME: u8 = 0x17;
    const GENERALIZED_TIME: u8 = 0x18;
    const BOOLEAN: u8 = 0x01;
    const OCTET_STRING: u8 = 0x04;

    fn oid_text(bytes: &[u8]) -> String {
        let mut parts: Vec<String> = Vec::new();
        let mut value: u64 = 0;
        for (i, b) in bytes.iter().enumerate() {
            value = (value << 7) | u64::from(b & 0x7f);
            if b & 0x80 == 0 {
                let _ = i;
                if parts.is_empty() {
                    // The first subidentifier encodes two arcs.
                    let (a, b) = if value < 40 {
                        (0, value)
                    } else if value < 80 {
                        (1, value - 40)
                    } else {
                        (2, value - 80)
                    };
                    parts.push(a.to_string());
                    parts.push(b.to_string());
                } else {
                    parts.push(value.to_string());
                }
                value = 0;
            }
        }
        parts.join(".")
    }

    fn attribute_name(oid: &str) -> String {
        match oid {
            "2.5.4.3" => "CN",
            "2.5.4.6" => "C",
            "2.5.4.7" => "L",
            "2.5.4.8" => "ST",
            "2.5.4.10" => "O",
            "2.5.4.11" => "OU",
            "2.5.4.5" => "serialNumber",
            "2.5.4.9" => "street",
            "2.5.4.17" => "postalCode",
            "1.2.840.113549.1.9.1" => "emailAddress",
            "0.9.2342.19200300.100.1.25" => "DC",
            other => other,
        }
        .to_owned()
    }

    fn name(value: &[u8]) -> Result<BTreeMap<String, String>, &'static str> {
        let mut out = BTreeMap::new();
        let mut reader = Reader::new(value);
        while !reader.done() {
            let set = expect(&mut reader, SET)?;
            let mut inner = Reader::new(set.value);
            while !inner.done() {
                let attribute = expect(&mut inner, SEQUENCE)?;
                let mut pair = Reader::new(attribute.value);
                let oid = expect(&mut pair, OID)?;
                let text = pair.tlv()?;
                let key = attribute_name(&oid_text(oid.value));
                let value = String::from_utf8_lossy(text.value).into_owned();
                out.entry(key)
                    .and_modify(|existing: &mut String| {
                        existing.push('\n');
                        existing.push_str(&value);
                    })
                    .or_insert(value);
            }
        }
        Ok(out)
    }

    /// `Dec  3 10:00:00 2026 GMT`, as OpenSSL prints validity.
    fn time(tlv: &Tlv<'_>) -> Result<String, &'static str> {
        let text = std::str::from_utf8(tlv.value).map_err(|_| "bad time")?;
        let (year, rest) = match tlv.tag {
            UTC_TIME => {
                let yy: u32 = text
                    .get(0..2)
                    .and_then(|s| s.parse().ok())
                    .ok_or("bad time")?;
                (if yy >= 50 { 1900 + yy } else { 2000 + yy }, &text[2..])
            }
            GENERALIZED_TIME => (
                text.get(0..4)
                    .and_then(|s| s.parse().ok())
                    .ok_or("bad time")?,
                &text[4..],
            ),
            _ => return Err("bad time tag"),
        };
        let field = |i: usize| rest.get(i..i + 2).and_then(|s| s.parse::<u32>().ok());
        let (month, day, hour, minute, second) = (
            field(0).ok_or("bad time")?,
            field(2).ok_or("bad time")?,
            field(4).ok_or("bad time")?,
            field(6).ok_or("bad time")?,
            field(8).unwrap_or(0),
        );
        const MONTHS: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        let month = MONTHS
            .get(month.wrapping_sub(1) as usize)
            .ok_or("bad month")?;
        Ok(format!(
            "{month} {day:>2} {hour:02}:{minute:02}:{second:02} {year} GMT"
        ))
    }

    fn hex_colon(bytes: &[u8]) -> String {
        bytes
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(":")
    }

    fn general_names(value: &[u8]) -> String {
        let mut names = Vec::new();
        let mut reader = Reader::new(value);
        while let Ok(tlv) = reader.tlv() {
            match tlv.tag {
                0x81 => names.push(format!("email:{}", String::from_utf8_lossy(tlv.value))),
                0x82 => names.push(format!("DNS:{}", String::from_utf8_lossy(tlv.value))),
                0x86 => names.push(format!("URI:{}", String::from_utf8_lossy(tlv.value))),
                0x87 => {
                    let ip = match tlv.value.len() {
                        4 => std::net::Ipv4Addr::from(<[u8; 4]>::try_from(tlv.value).unwrap())
                            .to_string(),
                        16 => std::net::Ipv6Addr::from(<[u8; 16]>::try_from(tlv.value).unwrap())
                            .to_string()
                            .to_uppercase(),
                        _ => continue,
                    };
                    names.push(format!("IP Address:{ip}"));
                }
                _ => {}
            }
        }
        names.join(", ")
    }

    /// The TBSCertificate's issuer and subject, for self-signed detection.
    pub fn is_self_signed(der: &[u8]) -> bool {
        parse(der).is_ok_and(|cert| cert.subject == cert.issuer && !cert.subject.is_empty())
    }

    pub fn parse(der: &[u8]) -> Result<Certificate, &'static str> {
        let mut reader = Reader::new(der);
        let certificate = expect(&mut reader, SEQUENCE)?;
        let mut cert = Reader::new(certificate.value);
        let tbs = expect(&mut cert, SEQUENCE)?;
        let mut tbs = Reader::new(tbs.value);
        let mut first = tbs.tlv()?;
        if first.tag == 0xa0 {
            // Explicit version; the serial follows.
            first = tbs.tlv()?;
        }
        if first.tag != INTEGER {
            return Err("no serial number");
        }
        let serial = first.value;
        let serial = serial.strip_prefix(&[0]).unwrap_or(serial);
        let _signature_algorithm = expect(&mut tbs, SEQUENCE)?;
        let issuer = expect(&mut tbs, SEQUENCE)?;
        let validity = expect(&mut tbs, SEQUENCE)?;
        let subject = expect(&mut tbs, SEQUENCE)?;
        let _spki = expect(&mut tbs, SEQUENCE)?;
        let mut validity_reader = Reader::new(validity.value);
        let not_before = validity_reader.tlv()?;
        let not_after = validity_reader.tlv()?;
        let mut out = Certificate {
            subject: name(subject.value)?,
            issuer: name(issuer.value)?,
            subjectaltname: None,
            valid_from: time(&not_before)?,
            valid_to: time(&not_after)?,
            serial_number: serial.iter().map(|b| format!("{b:02X}")).collect(),
            fingerprint: hex_colon(&sha1::Sha1::digest(der)),
            fingerprint256: hex_colon(&sha2::Sha256::digest(der)),
            fingerprint512: hex_colon(&sha2::Sha512::digest(der)),
            is_ca: false,
        };
        // Optional issuerUniqueID [1], subjectUniqueID [2], extensions [3].
        while !tbs.done() {
            let tlv = tbs.tlv()?;
            if tlv.tag != 0xa3 {
                continue;
            }
            let mut extensions = Reader::new(tlv.value);
            let list = expect(&mut extensions, SEQUENCE)?;
            let mut list = Reader::new(list.value);
            while !list.done() {
                let extension = expect(&mut list, SEQUENCE)?;
                let mut ext = Reader::new(extension.value);
                let oid = oid_text(expect(&mut ext, OID)?.value);
                let mut next = ext.tlv()?;
                if next.tag == BOOLEAN {
                    next = ext.tlv()?;
                }
                if next.tag != OCTET_STRING {
                    continue;
                }
                match oid.as_str() {
                    "2.5.29.17" => {
                        let mut inner = Reader::new(next.value);
                        if let Ok(seq) = expect(&mut inner, SEQUENCE) {
                            out.subjectaltname = Some(general_names(seq.value));
                        }
                    }
                    "2.5.29.19" => {
                        let mut inner = Reader::new(next.value);
                        if let Ok(seq) = expect(&mut inner, SEQUENCE) {
                            let mut basic = Reader::new(seq.value);
                            if let Ok(b) = basic.tlv() {
                                out.is_ca =
                                    b.tag == BOOLEAN && b.value.first().is_some_and(|v| *v != 0);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(out)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn oids_decode() {
            assert_eq!(oid_text(&[0x55, 0x04, 0x03]), "2.5.4.3");
            assert_eq!(
                oid_text(&[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x01]),
                "1.2.840.113549.1.9.1"
            );
            assert_eq!(oid_text(&[0x55, 0x1d, 0x11]), "2.5.29.17");
        }

        #[test]
        fn hostile_bytes_fail_without_panicking() {
            for bytes in [
                &[][..],
                &[0x30][..],
                &[0x30, 0x84, 0xff, 0xff, 0xff, 0xff][..],
                &[0x30, 0x80, 0x02, 0x01, 0x01][..],
                &[0x30, 0x03, 0x02, 0x01][..],
                &[0x30, 0x06, 0x30, 0x04, 0xa0, 0x02, 0x02, 0x01][..],
                &[0x1f, 0x81, 0x01, 0x00][..],
            ] {
                assert!(parse(bytes).is_err(), "{bytes:?}");
                assert!(!is_self_signed(bytes));
            }
            let mut long = vec![0x30, 0x82, 0x10, 0x00];
            long.extend(std::iter::repeat_n(0x02, 4096));
            assert!(parse(&long).is_err());
        }

        #[test]
        fn times_format_like_openssl() {
            let utc = Tlv {
                tag: UTC_TIME,
                value: b"261203100000Z",
            };
            assert_eq!(time(&utc).unwrap(), "Dec  3 10:00:00 2026 GMT");
            let generalized = Tlv {
                tag: GENERALIZED_TIME,
                value: b"20501231235959Z",
            };
            assert_eq!(time(&generalized).unwrap(), "Dec 31 23:59:59 2050 GMT");
        }
    }
}
