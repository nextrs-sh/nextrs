//! Outbound TCP client sockets for `node:net` and `node:tls`, as an
//! explicit capability under the network policy of `net.rs`.
//!
//! A socket exists only where a `tcp://host:port` rule allows it. Connecting
//! follows the rules `fetch` follows: the destination is matched against the
//! rules before any lookup, every address the name resolves to is checked,
//! and the socket connects only to those addresses. HTTP(S) rules never
//! allow a socket.
//!
//! Sockets belong to the isolate that opened them: they live in its
//! `OpState`, are driven by the isolate thread's own Tokio runtime (no
//! cross-thread hop per read or write), are capped per isolate and per
//! process, and all close when the isolate is replaced or shut down. They
//! are not request-scoped: a library's connection pool outlives the request
//! that created it, as under Node. Nothing exists for an isolate that never
//! connects: no task, buffer or thread, only an empty map.
//!
//! Reads are readiness-based (`readable()` then `try_read`), so a read that
//! is cancelled (socket destroyed, or upgraded to TLS) consumed nothing, and
//! a read buffer exists only while data is being taken from the kernel:
//! at most one read per socket, at most 64 KiB, handed to JavaScript with
//! exactly the bytes read. When JavaScript does not read, no read is
//! pending and the kernel's flow control stops the peer.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use deno_core::{CancelFuture, CancelHandle, JsBuffer, OpState, ToJsBuffer, op2};
use deno_error::JsErrorBox;
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;
use tokio::sync::OwnedSemaphorePermit;
use url::Host;

use crate::metrics::{self, Counters};
use crate::net::{AllowRule, Denied, NetworkConfig, NetworkPolicy, SocketLimits};
use crate::tls::{TlsConn, TlsDefaults};

/// Most bytes one read takes from the kernel (and the size of the only
/// buffer that exists while it does).
const READ_CHUNK: usize = 64 * 1024;

// ---------------------------------------------------------------------------
// Process-wide host
// ---------------------------------------------------------------------------

/// Name resolution for sockets: the system resolver on a blocking thread,
/// or a scripted one in tests. The permit bounds concurrent lookups; the
/// resolver holds it until `getaddrinfo` has returned, even if the caller
/// gave up waiting, so the blocking threads are bounded too.
pub(crate) type SocketLookup = Arc<
    dyn Fn(
            String,
            OwnedSemaphorePermit,
        ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<SocketAddr>>> + Send>>
        + Send
        + Sync,
>;

fn system_lookup() -> SocketLookup {
    Arc::new(|host, permit| {
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let _held_until_done = permit;
                (host.as_str(), 0)
                    .to_socket_addrs()
                    .map(|addrs| addrs.collect())
            })
            .await
            .map_err(std::io::Error::other)?
        })
    })
}

/// What every isolate's sockets share: the policy, the resolver, the
/// limits and the process-wide count. Immutable apart from atomics, so it
/// is safely shared across isolate threads.
pub(crate) struct SocketHost {
    policy: Arc<NetworkPolicy>,
    lookup: SocketLookup,
    /// Bounds concurrent `getaddrinfo` calls (each holds a blocking thread).
    dns_permits: Arc<tokio::sync::Semaphore>,
    limits: SocketLimits,
    /// `isolates × max_per_isolate`: a ceiling no isolate count can exceed.
    max_total: usize,
    open_total: AtomicUsize,
    counters: Arc<Counters>,
    /// Roots and provider for TLS; client configs are built on first use.
    tls: TlsDefaults,
    /// Destinations the operator allowed `rejectUnauthorized: false` for.
    tls_insecure: Vec<AllowRule>,
}

impl SocketHost {
    /// `None` without any network rule: the capability then does not exist
    /// and the modules report that at connect or lookup time. With rules
    /// the host exists even when none is a `tcp` rule (`dns.lookup` works
    /// for the listed names; connects are refused by the policy).
    pub fn new(
        config: &NetworkConfig,
        isolates: usize,
        counters: Arc<Counters>,
    ) -> Result<Option<Arc<Self>>, String> {
        Self::with_lookup(config, isolates, counters, system_lookup())
    }

    pub(crate) fn with_lookup(
        config: &NetworkConfig,
        isolates: usize,
        counters: Arc<Counters>,
        lookup: SocketLookup,
    ) -> Result<Option<Arc<Self>>, String> {
        if config.policy.allow.is_empty() {
            return Ok(None);
        }
        let limits = config.sockets.clone();
        Ok(Some(Arc::new(Self {
            policy: Arc::new(config.policy.clone()),
            lookup,
            dns_permits: Arc::new(tokio::sync::Semaphore::new(limits.max_dns_in_flight.max(1))),
            max_total: limits.max_per_isolate.saturating_mul(isolates.max(1)),
            limits,
            open_total: AtomicUsize::new(0),
            counters,
            tls: TlsDefaults::new(config)?,
            tls_insecure: config.tls_insecure.clone(),
        })))
    }

    pub(crate) fn counters(&self) -> &Arc<Counters> {
        &self.counters
    }

    pub(crate) fn tls(&self) -> &TlsDefaults {
        &self.tls
    }

    /// Whether the operator allowed `rejectUnauthorized: false` for this
    /// destination (`--net-tls-insecure`, exact or wildcard rule).
    pub(crate) fn tls_insecure_allowed(&self, host: &str, port: u16) -> bool {
        let policy = NetworkPolicy {
            allow: self.tls_insecure.clone(),
            allow_addrs: Vec::new(),
        };
        matches!(
            policy.check_tcp(host, port),
            Ok(_) | Err(Denied::Address { .. })
        )
    }

    /// Takes one of the process-wide slots, or fails at once.
    fn take_total(self: &Arc<Self>) -> Option<TotalSlot> {
        let mut current = self.open_total.load(Ordering::Relaxed);
        loop {
            if current >= self.max_total {
                return None;
            }
            match self.open_total.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Some(TotalSlot(self.clone())),
                Err(actual) => current = actual,
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn open_total(&self) -> usize {
        self.open_total.load(Ordering::Relaxed)
    }

    /// Resolves a checked host to the addresses a socket may connect to:
    /// the literal itself, or the whole answer of one lookup, refused whole
    /// if any address is not allowed. Bounded in concurrency and time.
    pub(crate) async fn resolve(&self, host: &Host<String>) -> Result<Vec<IpAddr>, SocketError> {
        let name = match host {
            Host::Ipv4(ip) => return Ok(vec![IpAddr::V4(*ip)]),
            Host::Ipv6(ip) => return Ok(vec![IpAddr::V6(*ip)]),
            Host::Domain(name) => name.clone(),
        };
        let deadline = Instant::now() + self.limits.dns_timeout;
        let permit =
            tokio::time::timeout_at(deadline.into(), self.dns_permits.clone().acquire_owned())
                .await
                .map_err(|_| SocketError::DnsTimeout(name.clone()))?
                .map_err(|_| SocketError::Internal("resolver closed".into()))?;
        let answer = tokio::time::timeout_at(deadline.into(), (self.lookup)(name.clone(), permit))
            .await
            .map_err(|_| SocketError::DnsTimeout(name.clone()))?;
        let addrs = answer.map_err(|error| SocketError::dns(&name, &error))?;
        if addrs.is_empty() {
            return Err(SocketError::NotFound(name));
        }
        let mut out: Vec<IpAddr> = Vec::with_capacity(addrs.len());
        for addr in addrs {
            let ip = addr.ip();
            self.policy.check_addr(ip).map_err(SocketError::Denied)?;
            if !out.contains(&ip) {
                out.push(ip);
            }
        }
        Ok(out)
    }
}

/// One of the process-wide socket slots; given back when dropped.
struct TotalSlot(Arc<SocketHost>);

impl Drop for TotalSlot {
    fn drop(&mut self) {
        self.0.open_total.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The shared socket host, if any `tcp` rule exists.
pub(crate) struct SocketCapability(pub Option<Arc<SocketHost>>);

// ---------------------------------------------------------------------------
// Per-isolate state
// ---------------------------------------------------------------------------

/// The sockets an isolate holds, connecting ones included. Dropped with the
/// isolate's `OpState`: every socket then closes (FIN, or RST if unread data
/// is pending), on the isolate thread, before its runtime goes away.
#[derive(Default)]
pub(crate) struct Sockets {
    next_id: u32,
    open: HashMap<u32, Rc<SocketEntry>>,
    /// `dns.lookup` calls in flight, capped like sockets so one isolate
    /// cannot fill the process-wide resolver queue.
    lookups: Rc<Cell<usize>>,
}

impl Sockets {
    pub fn open_count(&self) -> usize {
        self.open.len()
    }

    pub(crate) fn get(&self, id: u32) -> Result<Rc<SocketEntry>, SocketError> {
        self.open.get(&id).cloned().ok_or(SocketError::Closed)
    }
}

/// Allocates a socket id (the body of `op_nextrs_socket_open`). Refused at
/// once when the isolate or the process is at its cap. The slot is held
/// until the socket is closed, so a connect in progress counts.
pub(crate) fn open_socket(
    sockets: &mut Sockets,
    host: &Arc<SocketHost>,
) -> Result<u32, SocketError> {
    metrics::add(&host.counters.socket_connects, 1);
    let limit = host.limits.max_per_isolate;
    let result = (|| {
        if sockets.open.len() >= limit {
            return Err(SocketError::Limit(format!(
                "this isolate already has {limit} outbound sockets open (--net-max-sockets)"
            )));
        }
        host.take_total().ok_or_else(|| {
            SocketError::Limit(format!(
                "the process already has {} outbound sockets open ({} isolates × --net-max-sockets {limit})",
                host.max_total,
                host.max_total / limit.max(1)
            ))
        })
    })();
    let slot = match result {
        Ok(slot) => slot,
        Err(error) => {
            host.counters.socket_failed(error.reason());
            return Err(error);
        }
    };
    let mut id = sockets.next_id.wrapping_add(1);
    while id == 0 || sockets.open.contains_key(&id) {
        id = id.wrapping_add(1);
    }
    sockets.next_id = id;
    sockets.open.insert(
        id,
        Rc::new(SocketEntry {
            transport: RefCell::new(Transport::Connecting),
            read_cancel: RefCell::new(CancelHandle::new_rc()),
            close: CancelHandle::new_rc(),
            connecting: Cell::new(false),
            reading: Cell::new(false),
            writing: Cell::new(false),
            bytes_read: Cell::new(0),
            bytes_written: Cell::new(0),
            counted: Cell::new(false),
            tls: Cell::new(false),
            closed_by: Cell::new(metrics::CLOSED_ISOLATE),
            host: host.clone(),
            slot: RefCell::new(Some(slot)),
            target: RefCell::new(None),
        }),
    );
    Ok(id)
}

/// Closes a socket (the body of `op_nextrs_socket_close`): removes it,
/// cancels every pending op, releases its slots and gauges at once, and
/// drops the stream when the last pending op has let go of it (the kernel
/// then sends FIN, or RST if unread data is pending). Idempotent.
pub(crate) fn close_socket(sockets: &mut Sockets, id: u32, had_error: bool) {
    let Some(entry) = sockets.open.remove(&id) else {
        return;
    };
    entry.note_closed(if had_error {
        metrics::CLOSED_ERROR
    } else {
        metrics::CLOSED_LOCAL
    });
    entry.close.cancel();
    entry.read_cancel.borrow().cancel();
    *entry.transport.borrow_mut() = Transport::Closed;
    entry.release();
}

/// The transport under a socket id.
pub(crate) enum Transport {
    /// Allocated, not yet connected (connect in progress or not started).
    Connecting,
    Plain(Rc<TcpStream>),
    /// TLS handshake in progress (reads and writes wait for it).
    Upgrading(Rc<TlsConn>),
    Tls(Rc<TlsConn>),
    Closed,
}

pub(crate) struct SocketEntry {
    pub(crate) transport: RefCell<Transport>,
    /// Cancels the pending read only (a TLS upgrade replaces it).
    pub(crate) read_cancel: RefCell<Rc<CancelHandle>>,
    /// Cancels every pending op of this socket: close.
    pub(crate) close: Rc<CancelHandle>,
    connecting: Cell<bool>,
    reading: Cell<bool>,
    writing: Cell<bool>,
    pub(crate) bytes_read: Cell<u64>,
    pub(crate) bytes_written: Cell<u64>,
    /// Set once the socket counts as open (connected); the gauge is then
    /// decremented at release.
    counted: Cell<bool>,
    pub(crate) tls: Cell<bool>,
    /// How the socket ended, for the metric (`CLOSED_*`); `isolate` until a
    /// path says otherwise.
    pub(crate) closed_by: Cell<usize>,
    host: Arc<SocketHost>,
    /// The process-wide slot; `None` once released.
    slot: RefCell<Option<TotalSlot>>,
    /// The destination the policy checked at connect (host as given, port),
    /// for decisions after the connect (the TLS opt-in).
    target: RefCell<Option<(String, u16)>>,
}

impl Drop for SocketEntry {
    fn drop(&mut self) {
        // Closed sockets released at close time; the rest go with the
        // isolate.
        self.release();
    }
}

impl SocketEntry {
    /// Gives back the slot and the gauge, once.
    fn release(&self) {
        let Some(slot) = self.slot.borrow_mut().take() else {
            return;
        };
        if self.counted.replace(false) {
            let counters = &self.host.counters;
            let gauge = if self.tls.get() {
                &counters.sockets_open_tls
            } else {
                &counters.sockets_open
            };
            gauge.fetch_sub(1, Ordering::Relaxed);
            counters.socket_closed(self.closed_by.get());
        }
        drop(slot);
    }

    pub(crate) fn stream(&self) -> Result<Rc<TcpStream>, SocketError> {
        match &*self.transport.borrow() {
            Transport::Plain(stream) => Ok(stream.clone()),
            Transport::Upgrading(conn) | Transport::Tls(conn) => Ok(conn.stream()),
            Transport::Connecting => Err(SocketError::NotConnected),
            Transport::Closed => Err(SocketError::Closed),
        }
    }

    /// The transport for a read, write or shutdown: plain or TLS; never
    /// one that is still connecting or upgrading.
    fn io_transport(&self) -> Result<IoTransport, SocketError> {
        match &*self.transport.borrow() {
            Transport::Plain(stream) => Ok(IoTransport::Plain(stream.clone())),
            Transport::Tls(conn) => Ok(IoTransport::Tls(conn.clone())),
            Transport::Connecting => Err(SocketError::NotConnected),
            Transport::Upgrading(_) => {
                Err(SocketError::Internal("TLS handshake in progress".into()))
            }
            Transport::Closed => Err(SocketError::Closed),
        }
    }

    /// Guards a TLS upgrade: connected, plain, no write in flight (the
    /// stream layer sequences writes before `tls.connect({ socket })`).
    pub(crate) fn begin_upgrade(self: &Rc<Self>) -> Result<Busy, SocketError> {
        if !matches!(&*self.transport.borrow(), Transport::Plain(_)) {
            return Err(SocketError::Internal(
                "the socket is not a connected plain socket".into(),
            ));
        }
        if self.writing.get() {
            return Err(SocketError::Internal("a write is pending".into()));
        }
        if self.connecting.replace(true) {
            return Err(SocketError::Internal(
                "an upgrade is already pending".into(),
            ));
        }
        Ok(Busy {
            entry: self.clone(),
            flag: BusyFlag::Connect,
        })
    }

    /// Cancels the pending plain read (readiness-based: it consumed
    /// nothing) and installs a fresh handle for the TLS reads.
    pub(crate) fn cancel_read(&self) -> Rc<CancelHandle> {
        let fresh = CancelHandle::new_rc();
        let old = std::mem::replace(&mut *self.read_cancel.borrow_mut(), fresh.clone());
        old.cancel();
        fresh
    }

    /// Moves the socket from the plain gauge to the TLS gauge.
    pub(crate) fn set_tls(&self) {
        if !self.tls.replace(true) && self.counted.get() {
            self.host
                .counters
                .sockets_open
                .fetch_sub(1, Ordering::Relaxed);
            metrics::add(&self.host.counters.sockets_open_tls, 1);
        }
    }

    /// The checked destination, once connected.
    pub(crate) fn target(&self) -> Option<(String, u16)> {
        self.target.borrow().clone()
    }

    pub(crate) fn note_closed(&self, by: usize) {
        // The first cause wins: a local destroy after an error keeps "error".
        if self.closed_by.get() == metrics::CLOSED_ISOLATE {
            self.closed_by.set(by);
        }
    }

    pub(crate) fn add_read(&self, n: usize) {
        self.bytes_read.set(self.bytes_read.get() + n as u64);
        metrics::add(&self.host.counters.socket_bytes_read, n as u64);
    }

    pub(crate) fn add_written(&self, n: usize) {
        self.bytes_written.set(self.bytes_written.get() + n as u64);
        metrics::add(&self.host.counters.socket_bytes_written, n as u64);
    }

    /// Marks one read in flight; the guard clears it.
    pub(crate) fn begin_read(self: &Rc<Self>) -> Result<Busy, SocketError> {
        if self.reading.replace(true) {
            return Err(SocketError::Internal("a read is already pending".into()));
        }
        Ok(Busy {
            entry: self.clone(),
            flag: BusyFlag::Read,
        })
    }

    pub(crate) fn begin_write(self: &Rc<Self>) -> Result<Busy, SocketError> {
        if self.writing.replace(true) {
            return Err(SocketError::Internal("a write is already pending".into()));
        }
        Ok(Busy {
            entry: self.clone(),
            flag: BusyFlag::Write,
        })
    }

    fn begin_connect(self: &Rc<Self>) -> Result<Busy, SocketError> {
        if !matches!(&*self.transport.borrow(), Transport::Connecting) {
            return Err(SocketError::Internal("socket already connected".into()));
        }
        if self.connecting.replace(true) {
            return Err(SocketError::Internal("a connect is already pending".into()));
        }
        Ok(Busy {
            entry: self.clone(),
            flag: BusyFlag::Connect,
        })
    }
}

pub(crate) enum BusyFlag {
    Connect,
    Read,
    Write,
}

enum IoTransport {
    Plain(Rc<TcpStream>),
    Tls(Rc<TlsConn>),
}

/// Clears a socket's connect, read or write flag when the op ends, however
/// it ends.
pub(crate) struct Busy {
    entry: Rc<SocketEntry>,
    flag: BusyFlag,
}

impl Drop for Busy {
    fn drop(&mut self) {
        match self.flag {
            BusyFlag::Connect => self.entry.connecting.set(false),
            BusyFlag::Read => self.entry.reading.set(false),
            BusyFlag::Write => self.entry.writing.set(false),
        }
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Why a socket operation failed. `code()` is Node's error code where one
/// applies; `to_js()` is the `CODE: message` form the JavaScript side parses
/// (message as Node phrases it: `connect ECONNREFUSED 127.0.0.1:5432`).
#[derive(Debug, Clone)]
pub(crate) enum SocketError {
    Denied(Denied),
    /// Sockets are not enabled at all (no `tcp` rule).
    NoCapability,
    Limit(String),
    /// The resolver failed temporarily (`EAI_AGAIN`).
    DnsTemporary {
        host: String,
        message: String,
    },
    /// The name does not exist or has no address (`ENOTFOUND`).
    NotFound(String),
    DnsTimeout(String),
    /// A system error from a socket call: Node's code and its message
    /// (`connect ECONNREFUSED 127.0.0.1:5432`).
    Io {
        code: &'static str,
        detail: String,
    },
    ConnectTimeout(SocketAddr),
    Cancelled,
    Closed,
    NotConnected,
    /// Bad TLS material or options (`ca`, `cert`, `key`, versions).
    TlsConfig(String),
    /// The handshake failed; `code` is Node's name for the cause.
    TlsHandshake {
        code: &'static str,
        message: String,
    },
    /// `rejectUnauthorized: false` without the operator's opt-in.
    VerifyRequired(String),
    Internal(String),
}

impl SocketError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Denied(_) | Self::NoCapability => "ERR_NEXTRS_NET_DENIED",
            Self::Limit(_) => "ERR_NEXTRS_NET_LIMIT",
            Self::DnsTemporary { .. } => "EAI_AGAIN",
            Self::NotFound(_) => "ENOTFOUND",
            Self::DnsTimeout(_) | Self::ConnectTimeout(_) => "ETIMEDOUT",
            Self::Io { code, .. } => code,
            Self::Cancelled => "ECANCELED",
            Self::Closed => "ERR_SOCKET_CLOSED",
            Self::NotConnected => "ENOTCONN",
            Self::TlsConfig(_) => "ERR_TLS_INVALID_CONTEXT",
            Self::TlsHandshake { code, .. } => code,
            Self::VerifyRequired(_) => "ERR_NEXTRS_TLS_VERIFY_REQUIRED",
            Self::Internal(_) => "ERR_NEXTRS_INTERNAL",
        }
    }

    pub fn reason(&self) -> usize {
        match self {
            Self::Denied(_) | Self::NoCapability => metrics::SOCKET_DENIED,
            Self::Limit(_) => metrics::SOCKET_LIMIT,
            Self::DnsTemporary { .. } | Self::NotFound(_) | Self::DnsTimeout(_) => {
                metrics::SOCKET_DNS
            }
            Self::ConnectTimeout(_) => metrics::SOCKET_TIMEOUT,
            Self::Io { code, .. } => match *code {
                "ECONNREFUSED" => metrics::SOCKET_REFUSED,
                "ETIMEDOUT" => metrics::SOCKET_TIMEOUT,
                "EHOSTUNREACH" | "ENETUNREACH" | "EHOSTDOWN" | "ENETDOWN" => {
                    metrics::SOCKET_UNREACHABLE
                }
                _ => metrics::SOCKET_ERROR,
            },
            Self::Cancelled | Self::Closed | Self::NotConnected => metrics::SOCKET_CANCELLED,
            Self::TlsConfig(_) | Self::TlsHandshake { .. } | Self::VerifyRequired(_) => {
                metrics::SOCKET_TLS
            }
            Self::Internal(_) => metrics::SOCKET_ERROR,
        }
    }

    pub fn to_js(&self) -> String {
        format!("{}: {self}", self.code())
    }

    pub fn into_js(self) -> JsErrorBox {
        JsErrorBox::generic(self.to_js())
    }

    pub(crate) fn io(
        error: &std::io::Error,
        syscall: &'static str,
        addr: Option<SocketAddr>,
    ) -> Self {
        let code = errno_name(error);
        let detail = match addr {
            Some(addr) => format!("{syscall} {code} {}:{}", addr.ip(), addr.port()),
            None => format!("{syscall} {code}"),
        };
        Self::Io { code, detail }
    }

    /// A resolver error as Node reports it: `ENOTFOUND` for a name that
    /// does not exist or has no address (getaddrinfo's `EAI_NONAME`,
    /// `EAI_NODATA`, by far the common case), `EAI_AGAIN` for a failure
    /// the resolver itself calls temporary. std does not carry the
    /// `EAI_*` code, so the message decides.
    pub(crate) fn dns(host: &str, error: &std::io::Error) -> Self {
        let message = error.to_string();
        let lower = message.to_ascii_lowercase();
        if lower.contains("temporary") || lower.contains("try again") {
            Self::DnsTemporary {
                host: host.to_owned(),
                message,
            }
        } else {
            Self::NotFound(host.to_owned())
        }
    }
}

impl fmt::Display for SocketError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Denied(denied) => write!(f, "{denied}"),
            Self::NoCapability => f.write_str(
                "outbound network access is not enabled: no --net-allow destination (sockets need a tcp://host:port rule)",
            ),
            Self::Limit(message) | Self::Internal(message) => f.write_str(message),
            Self::DnsTemporary { host, message } => {
                write!(f, "getaddrinfo EAI_AGAIN {host}: {message}")
            }
            Self::NotFound(host) => write!(f, "getaddrinfo ENOTFOUND {host}"),
            Self::DnsTimeout(host) => write!(f, "getaddrinfo ETIMEDOUT {host}"),
            Self::Io { detail, .. } => f.write_str(detail),
            Self::ConnectTimeout(addr) => {
                write!(f, "connect ETIMEDOUT {}:{}", addr.ip(), addr.port())
            }
            Self::Cancelled => f.write_str("operation cancelled"),
            Self::Closed => f.write_str("Socket is closed"),
            Self::NotConnected => f.write_str("Socket is not connected"),
            Self::TlsConfig(message) | Self::TlsHandshake { message, .. } => f.write_str(message),
            Self::VerifyRequired(destination) => write!(
                f,
                "certificate verification cannot be disabled by the application (rejectUnauthorized: false for {destination}); \
                 trust the server's CA with --net-ca-file or the ca option, or have the operator list the destination in --net-tls-insecure"
            ),
        }
    }
}

/// Node's name for a system error, from the errno (`raw_os_error`), or
/// from the error kind when there is none.
pub(crate) fn errno_name(error: &std::io::Error) -> &'static str {
    if let Some(errno) = error.raw_os_error() {
        let name = match errno {
            libc::ECONNREFUSED => "ECONNREFUSED",
            libc::ECONNRESET => "ECONNRESET",
            libc::ECONNABORTED => "ECONNABORTED",
            libc::ETIMEDOUT => "ETIMEDOUT",
            libc::EPIPE => "EPIPE",
            libc::EHOSTUNREACH => "EHOSTUNREACH",
            libc::ENETUNREACH => "ENETUNREACH",
            libc::EHOSTDOWN => "EHOSTDOWN",
            libc::ENETDOWN => "ENETDOWN",
            libc::EADDRNOTAVAIL => "EADDRNOTAVAIL",
            libc::EADDRINUSE => "EADDRINUSE",
            libc::ENOTCONN => "ENOTCONN",
            libc::EISCONN => "EISCONN",
            libc::EACCES => "EACCES",
            libc::EPERM => "EPERM",
            libc::EINVAL => "EINVAL",
            libc::EMFILE => "EMFILE",
            libc::ENFILE => "ENFILE",
            libc::ENOBUFS => "ENOBUFS",
            libc::ENOMEM => "ENOMEM",
            libc::EBADF => "EBADF",
            libc::ECANCELED => "ECANCELED",
            libc::EAGAIN => "EAGAIN",
            libc::EAFNOSUPPORT => "EAFNOSUPPORT",
            libc::EPROTO => "EPROTO",
            libc::EIO => "EIO",
            _ => "",
        };
        if !name.is_empty() {
            return name;
        }
    }
    use std::io::ErrorKind as K;
    match error.kind() {
        K::ConnectionRefused => "ECONNREFUSED",
        K::ConnectionReset => "ECONNRESET",
        K::ConnectionAborted => "ECONNABORTED",
        K::NotConnected => "ENOTCONN",
        K::BrokenPipe => "EPIPE",
        K::TimedOut => "ETIMEDOUT",
        K::AddrNotAvailable => "EADDRNOTAVAIL",
        K::AddrInUse => "EADDRINUSE",
        K::PermissionDenied => "EACCES",
        K::UnexpectedEof => "ECONNRESET",
        K::Interrupted => "EINTR",
        K::InvalidInput => "EINVAL",
        _ => "EIO",
    }
}

// ---------------------------------------------------------------------------
// Ops
// ---------------------------------------------------------------------------

/// `net.connect` options the Rust side needs. Everything else (`timeout`,
/// `keepAlive`, `allowHalfOpen`, `signal`) is JavaScript's.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ConnectArgs {
    pub host: String,
    pub port: u16,
    /// 0 (any), 4 or 6: the address family to connect over, as Node's
    /// `family` option; other families in the answer are skipped after the
    /// whole answer was checked.
    #[serde(default)]
    pub family: u8,
    #[serde(default)]
    pub no_delay: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ConnectInfo {
    pub local_address: String,
    pub local_port: u16,
    pub remote_address: String,
    pub remote_port: u16,
    pub remote_family: &'static str,
}

fn family(addr: &SocketAddr) -> &'static str {
    if addr.is_ipv4() { "IPv4" } else { "IPv6" }
}

/// Allocates a socket id. Refused at once when sockets are not enabled or
/// the isolate (or process) is at its cap.
#[op2(fast)]
#[smi]
pub(crate) fn op_nextrs_socket_open(state: &mut OpState) -> Result<u32, JsErrorBox> {
    let host = state
        .borrow::<SocketCapability>()
        .0
        .clone()
        .ok_or(SocketError::NoCapability)
        .map_err(SocketError::into_js)?;
    open_socket(state.borrow_mut::<Sockets>(), &host).map_err(SocketError::into_js)
}

/// Connects an allocated socket: policy before DNS, every address checked,
/// addresses tried in order, each bounded by the connect timeout, the whole
/// cancelled by `op_nextrs_socket_close`.
#[op2]
#[serde]
pub(crate) async fn op_nextrs_socket_connect(
    state: Rc<RefCell<OpState>>,
    #[smi] id: u32,
    #[serde] args: ConnectArgs,
) -> Result<ConnectInfo, JsErrorBox> {
    let entry = state
        .borrow()
        .borrow::<Sockets>()
        .get(id)
        .map_err(SocketError::into_js)?;
    let host = entry.host.clone();
    let started = Instant::now();
    match connect(&host, &entry, &args).await {
        Ok(info) => {
            host.counters.observe_socket_connect(started.elapsed());
            Ok(info)
        }
        Err(error) => {
            if !matches!(error, SocketError::Cancelled) {
                host.counters.socket_failed(error.reason());
            }
            Err(error.into_js())
        }
    }
}

async fn connect(
    host: &Arc<SocketHost>,
    entry: &Rc<SocketEntry>,
    args: &ConnectArgs,
) -> Result<ConnectInfo, SocketError> {
    let _busy = entry.begin_connect()?;
    // 1. Rule match (and address check for a literal) before any lookup.
    let target = host
        .policy
        .check_tcp(&args.host, args.port)
        .map_err(SocketError::Denied)?;
    // 2. One lookup; the whole answer checked; connect only to its addresses.
    let cancel = entry.close.clone();
    let addrs = host
        .resolve(&target)
        .or_cancel(&cancel)
        .await
        .map_err(|_| SocketError::Cancelled)??;
    let addrs: Vec<SocketAddr> = addrs
        .into_iter()
        .filter(|ip| match args.family {
            4 => ip.is_ipv4(),
            6 => ip.is_ipv6(),
            _ => true,
        })
        .map(|ip| SocketAddr::new(ip, args.port))
        .collect();
    if addrs.is_empty() {
        return Err(SocketError::NotFound(args.host.clone()));
    }
    // 3. Addresses in order, each bounded by the connect timeout.
    let mut last = None;
    for addr in addrs {
        let attempt = tokio::time::timeout(host.limits.connect_timeout, TcpStream::connect(addr));
        let outcome = attempt
            .or_cancel(&cancel)
            .await
            .map_err(|_| SocketError::Cancelled)?;
        match outcome {
            Ok(Ok(stream)) => {
                if args.no_delay {
                    let _ = stream.set_nodelay(true);
                }
                let local = stream
                    .local_addr()
                    .map_err(|e| SocketError::io(&e, "getsockname", None))?;
                let remote = stream.peer_addr().unwrap_or(addr);
                if entry.close.is_canceled()
                    || !matches!(&*entry.transport.borrow(), Transport::Connecting)
                {
                    return Err(SocketError::Cancelled);
                }
                *entry.transport.borrow_mut() = Transport::Plain(Rc::new(stream));
                *entry.target.borrow_mut() = Some((args.host.clone(), args.port));
                entry.counted.set(true);
                metrics::add(&host.counters.sockets_open, 1);
                return Ok(ConnectInfo {
                    local_address: local.ip().to_string(),
                    local_port: local.port(),
                    remote_address: remote.ip().to_string(),
                    remote_port: remote.port(),
                    remote_family: family(&remote),
                });
            }
            Ok(Err(error)) => last = Some(SocketError::io(&error, "connect", Some(addr))),
            Err(_elapsed) => last = Some(SocketError::ConnectTimeout(addr)),
        }
    }
    Err(last.unwrap_or_else(|| SocketError::Internal("no address to connect to".into())))
}

/// The next bytes from the socket (at most 64 KiB), or `null` at EOF. Waits
/// for readiness before allocating; cancelled by close or a TLS upgrade.
#[op2]
#[serde]
pub(crate) async fn op_nextrs_socket_read(
    state: Rc<RefCell<OpState>>,
    #[smi] id: u32,
) -> Result<Option<ToJsBuffer>, JsErrorBox> {
    let entry = state
        .borrow()
        .borrow::<Sockets>()
        .get(id)
        .map_err(SocketError::into_js)?;
    let _busy = entry.begin_read().map_err(SocketError::into_js)?;
    let transport = entry.io_transport().map_err(SocketError::into_js)?;
    let cancel = entry.read_cancel.borrow().clone();
    let result = match transport {
        IoTransport::Plain(stream) => read_plain(&stream, &cancel).await,
        IoTransport::Tls(conn) => conn.read(&cancel).await,
    };
    match result {
        Ok(Some(bytes)) => {
            entry.add_read(bytes.len());
            Ok(Some(bytes.into()))
        }
        Ok(None) => {
            entry.note_closed(metrics::CLOSED_REMOTE);
            Ok(None)
        }
        Err(error) => {
            if !matches!(error, SocketError::Cancelled) {
                entry.note_closed(metrics::CLOSED_ERROR);
                entry.host.counters.socket_failed(error.reason());
            }
            Err(error.into_js())
        }
    }
}

pub(crate) async fn read_plain(
    stream: &TcpStream,
    cancel: &Rc<CancelHandle>,
) -> Result<Option<Vec<u8>>, SocketError> {
    read_raw(stream, cancel, READ_CHUNK).await
}

/// One readiness-based read of at most `max` bytes; `None` at EOF. The
/// buffer exists only between readiness and the return.
pub(crate) async fn read_raw(
    stream: &TcpStream,
    cancel: &Rc<CancelHandle>,
    max: usize,
) -> Result<Option<Vec<u8>>, SocketError> {
    loop {
        stream
            .readable()
            .or_cancel(cancel)
            .await
            .map_err(|_| SocketError::Cancelled)?
            .map_err(|e| SocketError::io(&e, "read", None))?;
        let mut buf = vec![0u8; max];
        match stream.try_read(&mut buf) {
            Ok(0) => return Ok(None),
            Ok(n) => {
                buf.truncate(n);
                return Ok(Some(buf));
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(error) => return Err(SocketError::io(&error, "read", None)),
        }
    }
}

/// Writes the whole chunk (the JavaScript buffer itself, no copy). Resolves
/// when the kernel has taken it all.
#[op2]
pub(crate) async fn op_nextrs_socket_write(
    state: Rc<RefCell<OpState>>,
    #[smi] id: u32,
    #[buffer] data: JsBuffer,
) -> Result<(), JsErrorBox> {
    let entry = state
        .borrow()
        .borrow::<Sockets>()
        .get(id)
        .map_err(SocketError::into_js)?;
    let _busy = entry.begin_write().map_err(SocketError::into_js)?;
    let transport = entry.io_transport().map_err(SocketError::into_js)?;
    let cancel = entry.close.clone();
    let result = match transport {
        IoTransport::Plain(stream) => write_plain(&stream, &data, &cancel).await,
        IoTransport::Tls(conn) => conn.write(&data, &cancel).await,
    };
    match result {
        Ok(()) => {
            entry.add_written(data.len());
            Ok(())
        }
        Err(error) => {
            if !matches!(error, SocketError::Cancelled) {
                entry.note_closed(metrics::CLOSED_ERROR);
                entry.host.counters.socket_failed(error.reason());
            }
            Err(error.into_js())
        }
    }
}

pub(crate) async fn write_plain(
    stream: &TcpStream,
    data: &[u8],
    cancel: &Rc<CancelHandle>,
) -> Result<(), SocketError> {
    let mut offset = 0;
    while offset < data.len() {
        stream
            .writable()
            .or_cancel(cancel)
            .await
            .map_err(|_| SocketError::Cancelled)?
            .map_err(|e| SocketError::io(&e, "write", None))?;
        match stream.try_write(&data[offset..]) {
            Ok(0) => {
                return Err(SocketError::io(
                    &std::io::Error::from(std::io::ErrorKind::WriteZero),
                    "write",
                    None,
                ));
            }
            Ok(n) => offset += n,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(error) => return Err(SocketError::io(&error, "write", None)),
        }
    }
    Ok(())
}

/// Half-closes the socket for writing (`socket.end()`): FIN after the bytes
/// the kernel already holds. The stream layer calls it only once every
/// write has completed.
#[op2]
pub(crate) async fn op_nextrs_socket_shutdown(
    state: Rc<RefCell<OpState>>,
    #[smi] id: u32,
) -> Result<(), JsErrorBox> {
    let entry = state
        .borrow()
        .borrow::<Sockets>()
        .get(id)
        .map_err(SocketError::into_js)?;
    if entry.writing.get() {
        return Err(SocketError::Internal("a write is pending".into()).into_js());
    }
    let transport = entry.io_transport().map_err(SocketError::into_js)?;
    let result = match transport {
        IoTransport::Plain(stream) => shutdown_write(&stream),
        IoTransport::Tls(conn) => conn.shutdown(&entry.close).await,
    };
    result.map_err(SocketError::into_js)
}

pub(crate) fn shutdown_write(stream: &TcpStream) -> Result<(), SocketError> {
    socket2::SockRef::from(stream)
        .shutdown(std::net::Shutdown::Write)
        .or_else(|error| {
            // Already closed by the peer: nothing to half-close.
            if error.kind() == std::io::ErrorKind::NotConnected {
                Ok(())
            } else {
                Err(SocketError::io(&error, "shutdown", None))
            }
        })
}

/// Closes the socket; see `close_socket`.
#[op2(fast)]
pub(crate) fn op_nextrs_socket_close(state: &mut OpState, #[smi] id: u32, had_error: bool) {
    close_socket(state.borrow_mut::<Sockets>(), id, had_error);
}

/// TCP keep-alive (`socket.setKeepAlive(enable, initialDelay)`).
#[op2(fast)]
pub(crate) fn op_nextrs_socket_set_keepalive(
    state: &mut OpState,
    #[smi] id: u32,
    enable: bool,
    #[smi] delay_ms: u32,
) -> Result<(), JsErrorBox> {
    let entry = state
        .borrow::<Sockets>()
        .get(id)
        .map_err(SocketError::into_js)?;
    let stream = entry.stream().map_err(SocketError::into_js)?;
    let sock = socket2::SockRef::from(&*stream);
    let result = if enable {
        let mut params = socket2::TcpKeepalive::new();
        if delay_ms > 0 {
            params = params.with_time(Duration::from_millis(u64::from(delay_ms)));
        }
        sock.set_tcp_keepalive(&params)
    } else {
        sock.set_keepalive(false)
    };
    result.map_err(|e| SocketError::io(&e, "setsockopt", None).into_js())
}

/// `socket.setNoDelay(enable)`.
#[op2(fast)]
pub(crate) fn op_nextrs_socket_set_nodelay(
    state: &mut OpState,
    #[smi] id: u32,
    enable: bool,
) -> Result<(), JsErrorBox> {
    let entry = state
        .borrow::<Sockets>()
        .get(id)
        .map_err(SocketError::into_js)?;
    let stream = entry.stream().map_err(SocketError::into_js)?;
    stream
        .set_nodelay(enable)
        .map_err(|e| SocketError::io(&e, "setsockopt", None).into_js())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LookupAnswer {
    pub address: String,
    pub family: u8,
}

/// `dns.lookup`: one resolution of a name the policy lists, through the
/// bounded socket resolver; the whole answer is checked as for a connect
/// (one disallowed address refuses it all). `family` 4 or 6 keeps that
/// family only; 0 keeps the resolver's order.
#[op2]
#[serde]
pub(crate) async fn op_nextrs_dns_lookup(
    state: Rc<RefCell<OpState>>,
    #[string] host: String,
    #[smi] family: u32,
) -> Result<Vec<LookupAnswer>, JsErrorBox> {
    let (socket_host, guard) = {
        let mut state = state.borrow_mut();
        let Some(socket_host) = state.borrow::<SocketCapability>().0.clone() else {
            return Err(SocketError::NoCapability.into_js());
        };
        let limit = socket_host.limits.max_per_isolate;
        let lookups = state.borrow_mut::<Sockets>().lookups.clone();
        if lookups.get() >= limit {
            let error = SocketError::Limit(format!(
                "this isolate already has {limit} name lookups in flight (--net-max-sockets)"
            ));
            socket_host.counters.dns_lookup(metrics::DNS_ERROR);
            return Err(error.into_js());
        }
        lookups.set(lookups.get() + 1);
        (socket_host, LookupGuard(lookups))
    };
    let counters = socket_host.counters.clone();
    let result = lookup(&socket_host, &host, family).await;
    drop(guard);
    match &result {
        Ok(_) => counters.dns_lookup(metrics::DNS_OK),
        Err(SocketError::Denied(_)) => counters.dns_lookup(metrics::DNS_DENIED),
        Err(SocketError::NotFound(_)) => counters.dns_lookup(metrics::DNS_NOT_FOUND),
        Err(_) => counters.dns_lookup(metrics::DNS_ERROR),
    }
    result.map_err(SocketError::into_js)
}

/// Releases one of the isolate's lookup slots.
struct LookupGuard(Rc<Cell<usize>>);

impl Drop for LookupGuard {
    fn drop(&mut self) {
        self.0.set(self.0.get().saturating_sub(1));
    }
}

async fn lookup(
    host: &Arc<SocketHost>,
    name: &str,
    family: u32,
) -> Result<Vec<LookupAnswer>, SocketError> {
    let target = host
        .policy
        .check_lookup(name)
        .map_err(|denied| match denied {
            // Not a host at all: getaddrinfo would say ENOTFOUND.
            Denied::NoHost => SocketError::NotFound(name.to_owned()),
            other => SocketError::Denied(other),
        })?;
    let addrs: Vec<IpAddr> = host
        .resolve(&target)
        .await?
        .into_iter()
        .filter(|ip| match family {
            4 => ip.is_ipv4(),
            6 => ip.is_ipv6(),
            _ => true,
        })
        .collect();
    if addrs.is_empty() {
        return Err(SocketError::NotFound(name.to_owned()));
    }
    Ok(addrs
        .into_iter()
        .map(|ip| LookupAnswer {
            address: ip.to_string(),
            family: if ip.is_ipv4() { 4 } else { 6 },
        })
        .collect())
}

/// Sockets this isolate holds (open and connecting), for diagnostics and
/// tests.
#[op2(fast)]
#[smi]
pub(crate) fn op_nextrs_socket_count(state: &mut OpState) -> u32 {
    state.borrow::<Sockets>().open_count() as u32
}

// ---------------------------------------------------------------------------
// Tests: the transport without JavaScript (policy, caps, lifecycle)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::{AddrRange, NetworkLimits};
    use std::sync::atomic::AtomicUsize;

    fn net_config(allow: &[&str], addrs: &[&str], max: usize) -> NetworkConfig {
        NetworkConfig {
            policy: NetworkPolicy {
                allow: allow.iter().map(|r| r.parse().unwrap()).collect(),
                allow_addrs: addrs
                    .iter()
                    .map(|a| a.parse::<AddrRange>().unwrap())
                    .collect(),
            },
            limits: NetworkLimits::default(),
            sockets: SocketLimits {
                max_per_isolate: max,
                connect_timeout: Duration::from_millis(500),
                max_dns_in_flight: 2,
                dns_timeout: Duration::from_millis(500),
            },
            ..NetworkConfig::default()
        }
    }

    fn scripted(answers: Vec<Vec<&'static str>>) -> SocketLookup {
        let calls = Arc::new(AtomicUsize::new(0));
        Arc::new(move |_host, _permit| {
            let n = calls.fetch_add(1, Ordering::SeqCst);
            let answer = answers[n.min(answers.len() - 1)]
                .iter()
                .map(|ip| SocketAddr::new(ip.parse().unwrap(), 0))
                .collect();
            Box::pin(async move { Ok(answer) })
        })
    }

    /// An isolate's worth of state: a host and a `Sockets` map, driven
    /// through the same functions the ops call.
    struct Isolate {
        host: Arc<SocketHost>,
        sockets: Sockets,
    }

    impl Isolate {
        fn new(config: &NetworkConfig, isolates: usize, lookup: SocketLookup) -> Self {
            let host =
                SocketHost::with_lookup(config, isolates, Arc::new(Counters::default()), lookup)
                    .expect("valid config")
                    .expect("tcp rule present");
            Self {
                host,
                sockets: Sockets::default(),
            }
        }

        fn with_host(host: &Arc<SocketHost>) -> Self {
            Self {
                host: host.clone(),
                sockets: Sockets::default(),
            }
        }

        fn open(&mut self) -> Result<u32, SocketError> {
            open_socket(&mut self.sockets, &self.host)
        }

        /// What the JavaScript side does: open, connect, and close the id
        /// when the connect fails.
        async fn connect(
            &mut self,
            host: &str,
            port: u16,
        ) -> Result<(u32, ConnectInfo), SocketError> {
            let id = self.open()?;
            let entry = self.sockets.get(id).unwrap();
            let args = ConnectArgs {
                host: host.into(),
                port,
                family: 0,
                no_delay: true,
            };
            match connect(&self.host, &entry, &args).await {
                Ok(info) => Ok((id, info)),
                Err(error) => {
                    drop(entry);
                    close_socket(&mut self.sockets, id, true);
                    Err(error)
                }
            }
        }

        fn close(&mut self, id: u32) {
            close_socket(&mut self.sockets, id, false);
        }
    }

    /// A listener that counts accepted connections and echoes bytes.
    async fn echo_server() -> (SocketAddr, Arc<AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let count = accepted.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                count.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let (mut r, mut w) = stream.split();
                    let _ = tokio::io::copy(&mut r, &mut w).await;
                });
            }
        });
        (addr, accepted)
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    #[test]
    fn the_host_exists_with_any_rule_but_connects_need_a_tcp_rule() {
        rt().block_on(async {
            let (addr, accepted) = echo_server().await;
            let port = addr.port();
            let config = net_config(&[&format!("http://127.0.0.1:{port}")], &["127.0.0.1"], 4);
            let mut isolate = Isolate::new(&config, 1, scripted(vec![vec!["127.0.0.1"]]));
            let error = isolate.connect("127.0.0.1", port).await.err().unwrap();
            assert!(
                matches!(error, SocketError::Denied(Denied::NotAllowed(_))),
                "{error:?}"
            );
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert_eq!(accepted.load(Ordering::SeqCst), 0);
            let none = NetworkConfig::default();
            assert!(
                SocketHost::with_lookup(
                    &none,
                    1,
                    Arc::new(Counters::default()),
                    scripted(vec![vec![]])
                )
                .unwrap()
                .is_none()
            );
        });
    }

    #[test]
    fn denied_destinations_are_never_contacted() {
        rt().block_on(async {
            let (addr, accepted) = echo_server().await;
            let port = addr.port();
            // Rules name the server's port under other hosts, another port
            // under the right host, and loopback by name without an
            // address allowance.
            let config = net_config(
                &[
                    &format!("tcp://db.internal:{port}"),
                    &format!("tcp://127.0.0.1:{}", port.wrapping_add(1)),
                    &format!("http://127.0.0.1:{port}"),
                    &format!("https://127.0.0.1:{port}"),
                    &format!("tcp://loop.test:{port}"),
                ],
                &[],
                8,
            );
            // Every name resolves to the server.
            let lookup = scripted(vec![vec!["127.0.0.1"]]);
            let mut isolate = Isolate::new(&config, 1, lookup);
            let cases: [(&str, u16, &str); 8] = [
                ("127.0.0.1", port, "literal: port listed only for http(s)"),
                (
                    "127.0.0.1",
                    port.wrapping_add(1),
                    "literal loopback without --net-allow-addr",
                ),
                ("2130706433", port.wrapping_add(1), "decimal loopback"),
                ("0x7f.0.0.1", port.wrapping_add(1), "hex loopback"),
                ("::ffff:127.0.0.1", port.wrapping_add(1), "mapped loopback"),
                ("db.internal", port, "name allowed, answer is loopback"),
                ("loop.test", port, "name allowed, answer is loopback"),
                ("other.internal", port, "name not listed"),
            ];
            for (host, p, why) in cases {
                let error = isolate
                    .connect(host, p)
                    .await
                    .err()
                    .unwrap_or_else(|| panic!("{why}"));
                assert!(matches!(error, SocketError::Denied(_)), "{why}: {error:?}");
                assert_eq!(error.code(), "ERR_NEXTRS_NET_DENIED");
            }
            // Mixed answers are refused whole, even if the first address
            // would have been fine.
            let config = net_config(&[&format!("tcp://mixed.test:{port}")], &["127.0.0.1"], 8);
            let lookup = scripted(vec![vec!["127.0.0.1", "169.254.169.254"]]);
            let mut isolate = Isolate::new(&config, 1, lookup);
            let error = isolate.connect("mixed.test", port).await.err().unwrap();
            assert!(
                matches!(
                    error,
                    SocketError::Denied(Denied::Address {
                        class: "link-local",
                        ..
                    })
                ),
                "{error:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(
                accepted.load(Ordering::SeqCst),
                0,
                "a refused destination was contacted"
            );
            assert_eq!(isolate.host.open_total(), 0);
            assert_eq!(isolate.sockets.open_count(), 0);
            let c = &isolate.host.counters;
            // Every attempt is counted as a connect (failures are counted
            // by the op layer, covered by the integration tests).
            assert_eq!(c.socket_connects.load(Ordering::Relaxed), 1);
            assert_eq!(c.sockets_open.load(Ordering::Relaxed), 0);
            // A socket that never connected is not a "closed" socket.
            assert!(
                c.socket_closed
                    .iter()
                    .all(|n| n.load(Ordering::Relaxed) == 0)
            );
        });
    }

    #[test]
    fn allowed_destinations_connect_echo_and_close() {
        rt().block_on(async {
            let (addr, accepted) = echo_server().await;
            let port = addr.port();
            let config = net_config(
                &[
                    &format!("tcp://127.0.0.1:{port}"),
                    &format!("tcp://echo.test:{port}"),
                ],
                &["127.0.0.0/8"],
                8,
            );
            let lookup = scripted(vec![vec!["127.0.0.1"]]);
            let mut isolate = Isolate::new(&config, 2, lookup);
            for host in ["127.0.0.1", "echo.test", "2130706433"] {
                let (id, info) = isolate
                    .connect(host, port)
                    .await
                    .unwrap_or_else(|e| panic!("{host}: {e}"));
                assert_eq!(info.remote_port, port);
                assert_eq!(info.remote_family, "IPv4");
                let entry = isolate.sockets.get(id).unwrap();
                let stream = entry.stream().unwrap();
                let cancel = entry.read_cancel.borrow().clone();
                write_plain(&stream, b"hello sockets", &entry.close)
                    .await
                    .unwrap();
                entry.add_written(13);
                let echoed = read_plain(&stream, &cancel).await.unwrap().unwrap();
                assert_eq!(echoed, b"hello sockets");
                entry.add_read(echoed.len());
                shutdown_write(&stream).unwrap();
                // The echo server half-closes in turn: EOF.
                assert_eq!(read_plain(&stream, &cancel).await.unwrap(), None);
                // Two reads at once are refused; a finished read is not.
                {
                    let _busy = entry.begin_read().unwrap();
                    assert!(entry.begin_read().is_err());
                }
                assert!(entry.begin_read().is_ok());
                drop(stream);
                // Closing releases the slot and the gauge at once, while the
                // test still holds the entry (as a pending op would).
                isolate.close(id);
                assert_eq!(isolate.host.open_total(), 0, "slot not released at close");
                assert_eq!(
                    isolate.host.counters.sockets_open.load(Ordering::Relaxed),
                    0
                );
                drop(entry);
                // Closing twice is harmless.
                isolate.close(id);
            }
            assert_eq!(accepted.load(Ordering::SeqCst), 3);
            assert_eq!(isolate.sockets.open_count(), 0);
            assert_eq!(isolate.host.open_total(), 0);
            let c = &isolate.host.counters;
            assert_eq!(c.socket_connects.load(Ordering::Relaxed), 3);
            assert_eq!(c.socket_bytes_read.load(Ordering::Relaxed), 13 * 3);
            assert_eq!(c.socket_bytes_written.load(Ordering::Relaxed), 13 * 3);
            assert_eq!(
                c.socket_closed[metrics::CLOSED_LOCAL].load(Ordering::Relaxed),
                3
            );
        });
    }

    #[test]
    fn caps_bound_the_isolate_and_the_process() {
        rt().block_on(async {
            let (addr, _) = echo_server().await;
            let port = addr.port();
            let config = net_config(&[&format!("tcp://127.0.0.1:{port}")], &["127.0.0.1"], 2);
            // Two isolates of cap 2 share one host: a ceiling of 4.
            let host = SocketHost::with_lookup(
                &config,
                2,
                Arc::new(Counters::default()),
                scripted(vec![vec!["127.0.0.1"]]),
            )
            .unwrap()
            .unwrap();
            let mut a = Isolate::with_host(&host);
            let mut b = Isolate::with_host(&host);
            let a1 = a.connect("127.0.0.1", port).await.unwrap().0;
            let _a2 = a.connect("127.0.0.1", port).await.unwrap().0;
            let error = a.connect("127.0.0.1", port).await.err().unwrap();
            assert!(matches!(error, SocketError::Limit(_)), "{error:?}");
            assert_eq!(error.code(), "ERR_NEXTRS_NET_LIMIT");
            let _b1 = b.connect("127.0.0.1", port).await.unwrap().0;
            let _b2 = b.connect("127.0.0.1", port).await.unwrap().0;
            assert_eq!(host.open_total(), 4);
            // A third isolate finds the process full although its own count is 0.
            let mut c = Isolate::with_host(&host);
            assert!(matches!(
                c.connect("127.0.0.1", port).await,
                Err(SocketError::Limit(_))
            ));
            assert_eq!(
                host.counters.socket_failures[metrics::SOCKET_LIMIT].load(Ordering::Relaxed),
                2
            );
            // An allocated id that never connects holds its slot too.
            a.close(a1);
            assert_eq!(host.open_total(), 3);
            let held = c.open().unwrap();
            assert_eq!(host.open_total(), 4);
            assert!(matches!(c.open(), Err(SocketError::Limit(_))));
            c.close(held);
            assert_eq!(host.open_total(), 3);
            assert!(c.connect("127.0.0.1", port).await.is_ok());
            assert_eq!(host.open_total(), 4);
        });
    }

    #[test]
    fn connect_failures_are_classified() {
        rt().block_on(async {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let closed_port = listener.local_addr().unwrap().port();
            drop(listener);
            let config = net_config(
                &[
                    &format!("tcp://127.0.0.1:{closed_port}"),
                    "tcp://nowhere.test:5432",
                    "tcp://[2001:db8::1]:5432",
                ],
                &["127.0.0.1"],
                4,
            );
            let lookup: SocketLookup = Arc::new(|_host, _permit| {
                Box::pin(async {
                    Err(std::io::Error::other(
                        "failed to lookup address information: Name or service not known",
                    ))
                })
            });
            let mut isolate = Isolate::new(&config, 1, lookup);
            let error = isolate
                .connect("127.0.0.1", closed_port)
                .await
                .err()
                .unwrap();
            assert_eq!(error.code(), "ECONNREFUSED", "{error}");
            assert_eq!(
                error.to_js(),
                format!("ECONNREFUSED: connect ECONNREFUSED 127.0.0.1:{closed_port}")
            );
            assert_eq!(error.reason(), metrics::SOCKET_REFUSED);
            // An unknown name is ENOTFOUND, as Node reports getaddrinfo's
            // EAI_NONAME; only a failure the resolver calls temporary is
            // EAI_AGAIN.
            let error = isolate.connect("nowhere.test", 5432).await.err().unwrap();
            assert_eq!(
                error.to_js(),
                "ENOTFOUND: getaddrinfo ENOTFOUND nowhere.test"
            );
            let temporary: SocketLookup = Arc::new(|_host, _permit| {
                Box::pin(async {
                    Err(std::io::Error::other(
                        "failed to lookup address information: Temporary failure in name resolution",
                    ))
                })
            });
            let mut isolate = Isolate::new(&config, 1, temporary);
            let error = isolate.connect("nowhere.test", 5432).await.err().unwrap();
            assert_eq!(error.code(), "EAI_AGAIN", "{error}");
            assert!(
                error
                    .to_js()
                    .starts_with("EAI_AGAIN: getaddrinfo EAI_AGAIN nowhere.test")
            );
            // An empty answer is ENOTFOUND too.
            let mut isolate = Isolate::new(&config, 1, scripted(vec![vec![]]));
            let error = isolate.connect("nowhere.test", 5432).await.err().unwrap();
            assert_eq!(
                error.to_js(),
                "ENOTFOUND: getaddrinfo ENOTFOUND nowhere.test"
            );
            // The family filter: a v4-only answer for a v6-only request.
            let mut isolate = Isolate::new(&config, 1, scripted(vec![vec!["127.0.0.1"]]));
            let id = isolate.open().unwrap();
            let entry = isolate.sockets.get(id).unwrap();
            let args = ConnectArgs {
                host: "nowhere.test".into(),
                port: 5432,
                family: 6,
                no_delay: false,
            };
            let error = connect(&isolate.host, &entry, &args).await.err().unwrap();
            assert_eq!(error.code(), "ENOTFOUND");
            drop(entry);
            isolate.close(id);
            // Nothing is left behind by failures.
            assert_eq!(isolate.sockets.open_count(), 0);
            assert_eq!(isolate.host.open_total(), 0);
        });
    }

    #[test]
    fn connect_timeout_is_reported_as_etimedout() {
        rt().block_on(async {
            // A listener whose accept queue is full drops further SYNs
            // (Linux, tcp_abort_on_overflow = 0): the connect neither
            // completes nor fails until the timeout.
            let listener =
                socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
            listener
                .bind(&"127.0.0.1:0".parse::<SocketAddr>().unwrap().into())
                .unwrap();
            listener.listen(1).unwrap();
            let addr: SocketAddr = listener.local_addr().unwrap().as_socket().unwrap();
            let port = addr.port();
            // Fill the queue: connects that complete within 200 ms are
            // queued; the first that does not marks the queue as full.
            let mut queued = Vec::new();
            for _ in 0..16 {
                match tokio::time::timeout(Duration::from_millis(200), TcpStream::connect(addr))
                    .await
                {
                    Ok(Ok(stream)) => queued.push(stream),
                    _ => break,
                }
            }
            let mut config = net_config(&[&format!("tcp://127.0.0.1:{port}")], &["127.0.0.1"], 4);
            config.sockets.connect_timeout = Duration::from_millis(300);
            let mut isolate = Isolate::new(&config, 1, scripted(vec![vec!["127.0.0.1"]]));
            let started = Instant::now();
            let error = isolate.connect("127.0.0.1", port).await.err().unwrap();
            assert!(matches!(error, SocketError::ConnectTimeout(_)), "{error:?}");
            assert_eq!(
                error.to_js(),
                format!("ETIMEDOUT: connect ETIMEDOUT 127.0.0.1:{port}")
            );
            assert_eq!(error.reason(), metrics::SOCKET_TIMEOUT);
            assert!(started.elapsed() >= Duration::from_millis(250));
            assert!(started.elapsed() < Duration::from_secs(2));
            assert_eq!(isolate.host.open_total(), 0);
            drop(queued);
        });
    }

    #[test]
    fn dns_lookups_are_bounded_in_concurrency_and_time() {
        rt().block_on(async {
            let config = net_config(&["tcp://slow.test:5432"], &["127.0.0.1"], 8);
            let in_flight = Arc::new(AtomicUsize::new(0));
            let peak = Arc::new(AtomicUsize::new(0));
            let lookup: SocketLookup = {
                let (in_flight, peak) = (in_flight.clone(), peak.clone());
                Arc::new(move |_host, permit| {
                    let (in_flight, peak) = (in_flight.clone(), peak.clone());
                    Box::pin(async move {
                        let _permit = permit;
                        let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(now, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        in_flight.fetch_sub(1, Ordering::SeqCst);
                        Ok(vec![SocketAddr::new("127.0.0.1".parse().unwrap(), 0)])
                    })
                })
            };
            let host = SocketHost::with_lookup(&config, 1, Arc::new(Counters::default()), lookup)
                .unwrap()
                .unwrap();
            let target = Host::Domain("slow.test".to_owned());
            let r = tokio::join!(
                host.resolve(&target),
                host.resolve(&target),
                host.resolve(&target),
                host.resolve(&target),
                host.resolve(&target),
                host.resolve(&target)
            );
            assert!(
                r.0.is_ok()
                    && r.1.is_ok()
                    && r.2.is_ok()
                    && r.3.is_ok()
                    && r.4.is_ok()
                    && r.5.is_ok()
            );
            assert_eq!(peak.load(Ordering::SeqCst), 2, "max_dns_in_flight");

            // A lookup that never answers times out (queue time included):
            // two stuck lookups hold the permits, the third waits in the
            // queue and times out all the same.
            let stuck: SocketLookup = Arc::new(|_host, permit| {
                Box::pin(async move {
                    let _permit = permit;
                    std::future::pending().await
                })
            });
            let host = SocketHost::with_lookup(&config, 1, Arc::new(Counters::default()), stuck)
                .unwrap()
                .unwrap();
            let started = Instant::now();
            let (a, b, c) = tokio::join!(
                host.resolve(&target),
                host.resolve(&target),
                host.resolve(&target)
            );
            for error in [a, b, c] {
                let error = error.err().unwrap();
                assert_eq!(error.code(), "ETIMEDOUT");
                assert_eq!(error.to_js(), "ETIMEDOUT: getaddrinfo ETIMEDOUT slow.test");
            }
            assert!(started.elapsed() < Duration::from_secs(2));
        });
    }

    #[test]
    fn cancellation_while_connecting_releases_everything() {
        rt().block_on(async {
            let (addr, _) = echo_server().await;
            let port = addr.port();
            let config = net_config(&[&format!("tcp://slow.test:{port}")], &["127.0.0.1"], 4);
            let gate = Arc::new(tokio::sync::Notify::new());
            let lookup: SocketLookup = {
                let gate = gate.clone();
                Arc::new(move |_host, _permit| {
                    let gate = gate.clone();
                    Box::pin(async move {
                        gate.notified().await;
                        Ok(vec![SocketAddr::new("127.0.0.1".parse().unwrap(), 0)])
                    })
                })
            };
            let mut isolate = Isolate::new(&config, 1, lookup);
            let id = isolate.open().unwrap();
            let entry = isolate.sockets.get(id).unwrap();
            let host = isolate.host.clone();
            let args = ConnectArgs {
                host: "slow.test".into(),
                port,
                family: 0,
                no_delay: false,
            };
            let pending = {
                let entry = entry.clone();
                async move { connect(&host, &entry, &args).await }
            };
            // A second connect on the same id while one is pending is refused.
            let second = {
                let (host, entry) = (isolate.host.clone(), entry.clone());
                async move {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    let args = ConnectArgs {
                        host: "slow.test".into(),
                        port,
                        family: 0,
                        no_delay: false,
                    };
                    connect(&host, &entry, &args).await
                }
            };
            // Destroy while the lookup is pending: the connect op ends as
            // cancelled, the slot is released, nothing was connected.
            let closer = async {
                tokio::time::sleep(Duration::from_millis(20)).await;
                isolate.close(id);
            };
            let (result, second, ()) = tokio::join!(pending, second, closer);
            let error = result.err().unwrap();
            assert!(matches!(error, SocketError::Cancelled), "{error:?}");
            let second = second.err().unwrap();
            assert!(matches!(second, SocketError::Internal(_)), "{second:?}");
            assert_eq!(
                isolate.host.open_total(),
                0,
                "released at close, not at drop"
            );
            assert_eq!(isolate.sockets.open_count(), 0);
            drop(entry);
            assert_eq!(
                isolate.host.counters.sockets_open.load(Ordering::Relaxed),
                0
            );
        });
    }

    #[test]
    fn dropping_the_isolate_state_closes_every_socket() {
        rt().block_on(async {
            let (addr, accepted) = echo_server().await;
            let port = addr.port();
            let config = net_config(&[&format!("tcp://127.0.0.1:{port}")], &["127.0.0.1"], 16);
            let mut isolate = Isolate::new(&config, 1, scripted(vec![vec!["127.0.0.1"]]));
            let mut streams = Vec::new();
            for _ in 0..8 {
                let (id, _) = isolate.connect("127.0.0.1", port).await.unwrap();
                let entry = isolate.sockets.get(id).unwrap();
                streams.push(std::rc::Rc::downgrade(&entry.stream().unwrap()));
            }
            assert_eq!(accepted.load(Ordering::SeqCst), 8);
            assert_eq!(isolate.host.open_total(), 8);
            let host = isolate.host.clone();
            // The isolate goes away with its sockets open (replacement or
            // shutdown): the map drops, every stream with it.
            drop(isolate);
            assert!(
                streams.iter().all(|s| s.upgrade().is_none()),
                "a stream outlived the isolate"
            );
            assert_eq!(host.open_total(), 0);
            assert_eq!(host.counters.sockets_open.load(Ordering::Relaxed), 0);
            assert_eq!(
                host.counters.socket_closed[metrics::CLOSED_ISOLATE].load(Ordering::Relaxed),
                8
            );
        });
    }

    #[test]
    fn tls_insecure_opt_in_is_per_destination() {
        let mut config = net_config(
            &[
                "tcp://db.internal:5432",
                "tcp://*.cache.test:6379",
                "tcp://[::1]:6379",
            ],
            &["::1"],
            4,
        );
        for rule in [
            "tcp://db.internal:5432",
            "tcp://*.cache.test:6379",
            "tcp://[::1]:6379",
        ] {
            config.add_tls_insecure(rule.parse().unwrap()).unwrap();
        }
        let host = SocketHost::with_lookup(
            &config,
            1,
            Arc::new(Counters::default()),
            scripted(vec![vec!["127.0.0.1"]]),
        )
        .unwrap()
        .unwrap();
        assert!(host.tls_insecure_allowed("db.internal", 5432));
        assert!(host.tls_insecure_allowed("DB.INTERNAL.", 5432));
        assert!(!host.tls_insecure_allowed("db.internal", 5433));
        assert!(!host.tls_insecure_allowed("other.internal", 5432));
        assert!(host.tls_insecure_allowed("a.cache.test", 6379));
        assert!(!host.tls_insecure_allowed("cache.test", 6379));
        assert!(host.tls_insecure_allowed("::1", 6379));
        assert!(host.tls_insecure_allowed("[::1]", 6379));
        assert!(!host.tls_insecure_allowed("127.0.0.1", 6379));
        assert!(!host.tls_insecure_allowed("", 6379));
    }
}
