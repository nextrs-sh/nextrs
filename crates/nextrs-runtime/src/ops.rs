//! The only capabilities JavaScript gets from the host. Everything a Next.js
//! handler can do outside the V8 heap goes through one of these ops.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Instant, UNIX_EPOCH};

use bytes::Bytes;
use deno_core::{OpState, ToJsBuffer, op2, v8};
use deno_error::JsErrorBox;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

use crate::cache::{CacheStore, EntryKind, Hit, LeaseOutcome, Lookup, SetOptions, TagSync};
use crate::metrics::{self, Counters};
use crate::net::{BodyItem, FetchError, FetchHead, FetchRequest, NetClient, OutBody, RedirectMode};
use crate::pool::{Job, Slot, WorkerShared};
use crate::response::{FlowHandle, ResponseEvent, ResponseSender, WriteStatus};
use crate::sandbox::{FsDenied, FsPolicy};
use crate::{BodyError, BodyStream, RequestBody};

/// Static configuration handed to bootstrap.js.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BootConfig {
    pub project_dir: String,
    pub dist_dir: String,
    pub env: BTreeMap<String, String>,
    pub bootstrap: Option<String>,
    pub trace_node_api: bool,
    pub node_version: &'static str,
    pub nextrs_version: &'static str,
    pub fault_injection: bool,
    /// Outbound fetch is configured (the policy itself stays in Rust).
    pub network: bool,
    /// Outbound TCP sockets are configured (a `tcp://` rule exists).
    pub sockets: bool,
    /// The shared data cache is offered to Next.js as its cache handler.
    pub cache: bool,
    /// Bytes of decoded response-cache entries one isolate keeps for reuse
    /// while the store's entry is unchanged (0: no reuse).
    pub cache_reuse_bytes: u64,
    /// See `ExecutorConfig::build_route_cache`.
    pub build_route_cache: Vec<String>,
    /// The build's custom cache handler files (`modules.rs`).
    pub cache_handlers: Vec<BootCacheHandler>,
}

/// A custom cache handler: its `cacheHandlers` kind, or `None` for the
/// legacy incremental `cacheHandler`, and its absolute path.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct BootCacheHandler {
    pub kind: Option<String>,
    pub path: String,
}

pub(crate) struct Inbox(pub Rc<tokio::sync::Mutex<mpsc::UnboundedReceiver<Box<Job>>>>);

/// A request JavaScript is working on. Dropping it (`op_nextrs_request_done`,
/// or the whole op state when the isolate goes away) releases the slot.
struct Open {
    /// Taken when the response ends.
    response: Option<ResponseSender>,
    flow: FlowHandle,
    /// Taken while a read is in progress, and at end of stream.
    body: Option<BodyStream>,
    /// Released when the request is done; told when its response ends.
    slot: Slot,
    delivered_at: Instant,
    /// The route's compiled entry: named in the log when the isolate ends
    /// with this request in flight (RES-05). No URL, so no query string.
    entry: std::path::PathBuf,
}

#[derive(Default)]
pub(crate) struct Requests {
    next_id: u32,
    open: HashMap<u32, Open>,
    /// Cancelled requests whose JavaScript may still run, until it settles
    /// (`op_nextrs_request_settled`) or the isolate goes away (RES-03).
    abandoned: HashMap<u32, crate::pool::Abandoned>,
}

impl Requests {
    /// The routes of the requests in flight, most frequent first, at most
    /// `max` of them with their counts: what an isolate failure affected.
    pub(crate) fn in_flight_routes(&self, max: usize) -> Vec<(String, usize)> {
        let mut counts: HashMap<&std::path::Path, usize> = HashMap::new();
        for open in self.open.values() {
            *counts.entry(open.entry.as_path()).or_default() += 1;
        }
        let mut routes: Vec<(String, usize)> = counts
            .into_iter()
            .map(|(entry, n)| (entry.to_string_lossy().into_owned(), n))
            .collect();
        routes.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        routes.truncate(max);
        routes
    }

    /// Requests in flight (delivered to JavaScript, not done).
    pub(crate) fn in_flight(&self) -> usize {
        self.open.len()
    }

    /// The next request id, never one still in use (open or abandoned): a
    /// counter that wrapped onto a live id would hand a new request another
    /// request's response, body and slot.
    fn allocate_id(&mut self) -> u32 {
        let (open, abandoned) = (&self.open, &self.abandoned);
        crate::ids::next_free(&mut self.next_id, |id| {
            open.contains_key(&id) || abandoned.contains_key(&id)
        })
    }
}

pub(crate) struct ReadySignal(pub Option<std::sync::mpsc::Sender<Result<(), String>>>);

/// Host services shared by every isolate of a pool.
#[derive(Clone)]
pub(crate) struct HostServices {
    pub counters: Arc<Counters>,
    pub net: Option<Arc<NetClient>>,
    /// Outbound TCP sockets, if any `tcp://` rule allows them.
    pub sockets: Option<Arc<crate::sockets::SocketHost>>,
    pub cache: Option<Arc<CacheStore>>,
    pub internal: crate::internal::InternalRoute,
    /// The read policy, computed once per pool (`PoolInner::fs_policy`).
    pub policy: FsPolicy,
}

/// The shared outbound HTTP client, if the network is configured.
pub(crate) struct NetCapability(pub Option<Arc<NetClient>>);

/// The data cache shared by all isolates, if enabled.
pub(crate) struct CacheCapability(pub Option<Arc<CacheStore>>);

/// Outbound fetches an isolate holds open. Dropping one (`op_nextrs_fetch_close`,
/// or the whole op state when the isolate goes away) aborts its network task.
#[derive(Default)]
pub(crate) struct Fetches {
    next_id: u32,
    open: HashMap<u32, OpenFetch>,
}

struct OpenFetch {
    head: Option<oneshot::Receiver<Result<FetchHead, FetchError>>>,
    body: Option<mpsc::Receiver<BodyItem>>,
    upload: Option<mpsc::Sender<Bytes>>,
    /// Set when JavaScript ends the streamed body (`crate::net::Upload`).
    upload_finished: Option<Arc<std::sync::atomic::AtomicBool>>,
    abort: tokio::task::AbortHandle,
    /// The response ended (body read to the end, or failed).
    settled: bool,
    counters: Arc<Counters>,
}

impl Drop for OpenFetch {
    fn drop(&mut self) {
        self.abort.abort();
        if !self.settled {
            self.counters.fetch_failed(metrics::FETCH_ABORTED);
        }
        self.counters
            .fetch_in_flight
            .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Ops no NextRS code calls whose only effect is to end the process:
/// deno_core's `op_panic` panics inside a V8 callback, which cannot unwind
/// and aborts every isolate and in-flight request. Application code cannot
/// reach the op table (the bootstrap object is removed at start, and the
/// permission tests walk everything it can reach); this keeps the op inert
/// should a future change expose the table again. Disabled ops throw
/// "op is disabled" instead.
pub(crate) const PROCESS_FATAL_OPS: [&str; 1] = ["op_panic"];

fn disable_process_fatal_ops(op: deno_core::OpDecl) -> deno_core::OpDecl {
    if PROCESS_FATAL_OPS.contains(&op.name) {
        op.disable()
    } else {
        op
    }
}

deno_core::extension!(
    nextrs_runtime,
    deps = [deno_webidl, deno_web],
    ops = [
        op_nextrs_boot_config,
        op_nextrs_ready,
        op_nextrs_diagnostic,
        op_nextrs_count,
        op_nextrs_next_request,
        op_nextrs_request_read,
        op_nextrs_request_done,
        op_nextrs_request_settled,
        op_nextrs_response_head,
        op_nextrs_response_write,
        op_nextrs_response_drain,
        op_nextrs_response_end,
        op_nextrs_response_error,
        op_nextrs_response_closed,
        op_nextrs_fault,
        op_nextrs_fs_read,
        op_nextrs_fs_stat,
        op_nextrs_fs_readdir,
        op_nextrs_fs_realpath,
        op_nextrs_esm_builtins,
        op_nextrs_resolve_require,
        op_nextrs_esm_lexer_source,
        op_nextrs_lazy_script_source,
        op_nextrs_esm_format,
        op_nextrs_esm_mark_module,
        op_nextrs_esm_can_import_sync,
        op_nextrs_hash,
        op_nextrs_zlib,
        op_nextrs_utf8_length,
        op_nextrs_cpu_usage,
        op_nextrs_time_origin,
        op_nextrs_random_fill,
        crate::os_info::op_nextrs_os_hostname,
        crate::os_info::op_nextrs_os_release,
        crate::os_info::op_nextrs_os_homedir,
        crate::os_info::op_nextrs_os_cpus,
        crate::stdio::op_nextrs_stdio_write,
        crate::stdio::op_nextrs_stdio_fsync,
        crate::stdio::op_nextrs_stdio_fsync_async,
        op_nextrs_vm_run_in_new_context,
        op_nextrs_fetch_start,
        op_nextrs_fetch_head,
        op_nextrs_fetch_read,
        op_nextrs_fetch_write,
        op_nextrs_fetch_write_end,
        op_nextrs_fetch_close,
        crate::sockets::op_nextrs_socket_open,
        crate::sockets::op_nextrs_socket_connect,
        crate::sockets::op_nextrs_socket_read,
        crate::sockets::op_nextrs_socket_write,
        crate::sockets::op_nextrs_socket_shutdown,
        crate::sockets::op_nextrs_socket_close,
        crate::sockets::op_nextrs_socket_set_keepalive,
        crate::sockets::op_nextrs_socket_set_nodelay,
        crate::sockets::op_nextrs_socket_count,
        crate::sockets::op_nextrs_dns_lookup,
        crate::tls::op_nextrs_socket_upgrade_tls,
        crate::tls::op_nextrs_tls_context,
        crate::tls::op_nextrs_tls_context_release,
        crate::tls::op_nextrs_tls_insecure_allowed,
        crate::tls::op_nextrs_tls_check_identity,
        crate::tls::op_nextrs_tls_root_certificates,
        crate::tls::op_nextrs_x509_parse,
        op_nextrs_cache_get,
        op_nextrs_cache_set,
        op_nextrs_cache_revalidate,
        op_nextrs_cache_tag_sync,
        op_nextrs_cache_lease,
        op_nextrs_cache_release,
        op_nextrs_revalidate,
        crate::webcrypto::op_nextrs_key_import,
        crate::webcrypto::op_nextrs_key_import_jwk,
        crate::webcrypto::op_nextrs_key_generate,
        crate::webcrypto::op_nextrs_key_export,
        crate::webcrypto::op_nextrs_key_export_jwk,
        crate::webcrypto::op_nextrs_key_release,
        crate::webcrypto::op_nextrs_sign,
        crate::webcrypto::op_nextrs_verify,
        crate::webcrypto::op_nextrs_aes_gcm,
        crate::webcrypto::op_nextrs_aes_cbc,
        crate::webcrypto::op_nextrs_hkdf,
        crate::webcrypto::op_nextrs_pbkdf2_bits,
        crate::webcrypto::op_nextrs_hkdf_bytes,
        crate::webcrypto::op_nextrs_pbkdf2,
        crate::webcrypto::op_nextrs_node_aes_gcm,
        crate::multipart::op_nextrs_multipart_parse,
    ],
    options = {
        boot: BootConfig,
        policy: FsPolicy,
        resolver: Rc<crate::esm::resolve::Resolver>,
        inbox: Inbox,
        ready: ReadySignal,
        worker: Arc<WorkerShared>,
        services: HostServices,
    },
    middleware = disable_process_fatal_ops,
    state = |state, options| {
        state.put(options.boot);
        state.put(options.policy);
        state.put(options.resolver);
        state.put(options.inbox);
        state.put(options.ready);
        state.put(options.worker);
        state.put(options.services.counters);
        state.put(Requests::default());
        state.put(NetCapability(options.services.net));
        state.put(Fetches::default());
        state.put(crate::sockets::SocketCapability(options.services.sockets));
        state.put(crate::sockets::Sockets::default());
        state.put(crate::tls::TlsContexts::default());
        // The clock `performance.timeOrigin` is taken from: the shared
        // cache's, so the isolate judges entries on the clock they were
        // stamped with (clock.rs).
        state.put(
            options
                .services
                .cache
                .as_ref()
                .map_or_else(crate::clock::CacheClock::process, |cache| cache.clock()),
        );
        state.put(CacheCapability(options.services.cache));
        state.put(crate::webcrypto::CryptoKeys::default());
        state.put(options.services.internal);
    }
);

#[op2]
#[serde]
fn op_nextrs_boot_config(state: &mut OpState) -> BootConfig {
    state.borrow::<BootConfig>().clone()
}

#[op2]
fn op_nextrs_ready(state: &mut OpState, #[string] error: Option<String>) {
    if let Some(sender) = state.borrow_mut::<ReadySignal>().0.take() {
        let _ = sender.send(error.map_or(Ok(()), Err));
    }
}

/// Unsupported APIs, missing built-in members and handler failures,
/// reported by the bootstrap scripts. Never request headers or bodies.
#[op2(fast)]
fn op_nextrs_diagnostic(#[string] kind: &str, #[string] detail: &str) {
    tracing::warn!(target: "nextrs::js", kind, "{detail}");
}

/// Request outcomes only JavaScript observes (`metrics::COUNT_*`).
#[op2(fast)]
fn op_nextrs_count(state: &mut OpState, #[smi] kind: u32) {
    state.borrow::<Arc<Counters>>().count(kind);
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JsRequest {
    id: u32,
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    /// A body that arrived complete.
    body: Option<ToJsBuffer>,
    /// The body is pulled with `op_nextrs_request_read`.
    body_stream: bool,
    entry: String,
    remote_address: Option<String>,
    initial_headers: Vec<(String, String)>,
    initial_status: Option<u16>,
    timeout_ms: Option<u64>,
    invocation: JsInvocation,
    init_url: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JsInvocation {
    /// `handler`, `routed` or `proxy`.
    kind: &'static str,
    url: Option<String>,
    middleware_cookies: Vec<String>,
    page: Option<String>,
    invoke_path: Option<String>,
    query: Option<String>,
    /// A dynamic route requested by its template path (`RouteMeta::template`).
    template_page: Option<String>,
    template_path: Option<String>,
    /// With i18n: request meta `locale`, `defaultLocale`, `isLocaleDomain`.
    locale: Option<String>,
    default_locale: Option<String>,
    locale_domain: bool,
}

impl From<crate::Invocation> for JsInvocation {
    fn from(invocation: crate::Invocation) -> Self {
        let mut js = Self {
            kind: "handler",
            url: None,
            middleware_cookies: Vec::new(),
            page: None,
            invoke_path: None,
            query: None,
            template_page: None,
            template_path: None,
            locale: None,
            default_locale: None,
            locale_domain: false,
        };
        match invocation {
            crate::Invocation::Handler => {}
            crate::Invocation::Proxy { url } => {
                js.kind = "proxy";
                js.url = Some(url);
            }
            crate::Invocation::Routed(meta) => {
                js.kind = "routed";
                js.middleware_cookies = meta.middleware_cookies;
                if let Some(rewrite) = meta.rewrite {
                    js.page = Some(rewrite.page);
                    js.invoke_path = Some(rewrite.pathname);
                    js.query = Some(rewrite.query_json);
                }
                if let Some(template) = meta.template {
                    js.template_page = Some(template.page);
                    js.template_path = Some(template.pathname);
                }
                if let Some(locale) = meta.locale {
                    js.locale = Some(locale.locale);
                    js.default_locale = Some(locale.default_locale);
                    js.locale_domain = locale.locale_domain;
                }
            }
        }
        js
    }
}

/// Resolves with the next request, or `null` once the executor shuts down.
#[op2]
#[serde]
async fn op_nextrs_next_request(state: Rc<RefCell<OpState>>) -> Option<JsRequest> {
    let inbox = state.borrow().borrow::<Inbox>().0.clone();
    let job = {
        let mut inbox = inbox.lock().await;
        loop {
            let job = inbox.recv().await?;
            // The client left while the job waited in the inbox (behind a
            // long turn, for example): dropping it gives its slot back
            // without rendering for nobody (RES-03).
            if job.response.is_closed() {
                let counters = state.borrow().borrow::<Arc<Counters>>().clone();
                metrics::add(&counters.requests_skipped_closed, 1);
                continue;
            }
            break job;
        }
    };
    job.response.mark_delivered();
    let mut state = state.borrow_mut();
    let worker_slot = state.borrow::<Arc<WorkerShared>>().slot;
    let requests = state.borrow_mut::<Requests>();
    let id = requests.allocate_id();
    let request = job.request;
    let (body, body_stream) = match request.body {
        RequestBody::Empty => (None, None),
        // Vec::from(Bytes) reuses the allocation when it is not shared.
        RequestBody::Full(bytes) => (Some(Vec::from(bytes).into()), None),
        RequestBody::Stream(stream) => (None, Some(stream)),
    };
    let has_stream = body_stream.is_some();
    let entry = request.entry.to_string_lossy().into_owned();
    requests.open.insert(
        id,
        Open {
            flow: job.response.flow(),
            response: Some(job.response),
            body: body_stream,
            slot: job.slot,
            delivered_at: Instant::now(),
            entry: request.entry,
        },
    );
    tracing::trace!(
        target: "nextrs::executor",
        slot = worker_slot,
        id,
        queued_us = job.queued_at.elapsed().as_micros() as u64,
        "request delivered"
    );
    Some(JsRequest {
        id,
        method: request.method,
        url: request.url,
        headers: request.headers,
        body,
        body_stream: has_stream,
        entry,
        remote_address: request.remote_address,
        initial_headers: request.initial_headers,
        initial_status: request.initial_status,
        timeout_ms: job.timeout_ms,
        invocation: request.invocation.into(),
        init_url: request.init_url,
    })
}

/// The next chunk of a streamed request body, or `null` at its end. Errors
/// carry a Node-style code as the message prefix.
#[op2]
#[serde]
async fn op_nextrs_request_read(
    state: Rc<RefCell<OpState>>,
    #[smi] id: u32,
) -> Result<Option<ToJsBuffer>, JsErrorBox> {
    let stream = state
        .borrow_mut()
        .borrow_mut::<Requests>()
        .open
        .get_mut(&id)
        .and_then(|open| open.body.take());
    let Some(mut stream) = stream else {
        return Ok(None);
    };
    match stream.next().await {
        Some(Ok(chunk)) => {
            if let Some(open) = state
                .borrow_mut()
                .borrow_mut::<Requests>()
                .open
                .get_mut(&id)
            {
                open.body = Some(stream);
            }
            Ok(Some(Vec::from(chunk).into()))
        }
        Some(Err(error)) => {
            state
                .borrow()
                .borrow::<Arc<Counters>>()
                .count(metrics::COUNT_REQUEST_BODY_ERROR);
            let code = match error {
                BodyError::TooLarge { .. } => "ERR_NEXTRS_BODY_TOO_LARGE",
                BodyError::Aborted(_) => "ECONNRESET",
            };
            Err(JsErrorBox::generic(format!("{code}: {error}")))
        }
        None => Ok(None),
    }
}

/// The handler and its `waitUntil` work are finished, or the request was
/// cancelled (`abandoned`: the client left or the deadline passed while
/// that work had not settled): releases the request's slot. An abandoned
/// request's work still counts against its isolate until JavaScript calls
/// `op_nextrs_request_settled` with the same id (RES-03).
#[op2(fast)]
fn op_nextrs_request_done(state: &mut OpState, #[smi] id: u32, abandoned: bool) {
    let Some(open) = state.borrow_mut::<Requests>().open.remove(&id) else {
        return;
    };
    let counters = state.borrow::<Arc<Counters>>().clone();
    metrics::add(&counters.requests_completed, 1);
    metrics::add(
        &counters.execution_micros,
        open.delivered_at.elapsed().as_micros() as u64,
    );
    if abandoned {
        let Open { slot, .. } = open;
        if let Some(token) = slot.abandon() {
            metrics::add(&counters.requests_abandoned, 1);
            state.borrow_mut::<Requests>().abandoned.insert(id, token);
        }
    }
}

/// An abandoned request's JavaScript settled (`expired`: or its grace
/// passed first): it no longer counts against the isolate.
#[op2(fast)]
fn op_nextrs_request_settled(state: &mut OpState, #[smi] id: u32, expired: bool) {
    if state
        .borrow_mut::<Requests>()
        .abandoned
        .remove(&id)
        .is_some()
        && expired
    {
        metrics::add(&state.borrow::<Arc<Counters>>().abandoned_expired, 1);
    }
}

fn response(state: &mut OpState, id: u32) -> Option<&ResponseSender> {
    state
        .borrow::<Requests>()
        .open
        .get(&id)
        .and_then(|open| open.response.as_ref())
}

/// Returns false if the client is gone.
#[op2]
fn op_nextrs_response_head(
    state: &mut OpState,
    #[smi] id: u32,
    #[smi] status: u16,
    #[serde] headers: Vec<(String, String)>,
) -> bool {
    response(state, id).is_some_and(|r| r.head(status, headers))
}

/// Offers one body chunk; returns a `WriteStatus`.
#[op2(fast)]
#[smi]
fn op_nextrs_response_write(state: &mut OpState, #[smi] id: u32, #[buffer] chunk: &[u8]) -> u32 {
    let status = response(state, id).map_or(WriteStatus::Closed, |r| r.write(chunk));
    status as u32
}

/// Resolves true once the response is back under its buffer budget, false
/// if the consumer went away (client disconnect or cancellation).
#[op2]
async fn op_nextrs_response_drain(state: Rc<RefCell<OpState>>, #[smi] id: u32) -> bool {
    let flow = {
        let state = state.borrow();
        let Some(open) = state.borrow::<Requests>().open.get(&id) else {
            return false;
        };
        let counters = state.borrow::<Arc<Counters>>();
        metrics::add(&counters.backpressure_waits, 1);
        open.flow.clone()
    };
    flow.drained().await
}

fn finish(state: &mut OpState, id: u32, event: ResponseEvent) {
    let sender = state
        .borrow_mut::<Requests>()
        .open
        .get_mut(&id)
        .and_then(|open| {
            let sender = open.response.take();
            if sender.is_some() {
                open.slot.response_ended();
            }
            sender
        });
    if let Some(sender) = sender {
        sender.finish(event);
    }
}

#[op2(fast)]
fn op_nextrs_response_end(state: &mut OpState, #[smi] id: u32) {
    finish(state, id, ResponseEvent::End);
}

#[op2(fast)]
fn op_nextrs_response_error(state: &mut OpState, #[smi] id: u32, #[string] message: &str) {
    finish(state, id, ResponseEvent::Error(message.to_owned()));
}

/// Resolves when the consumer of the response (the HTTP connection) has
/// dropped it: after the body was delivered, or when the client went away
/// or the request was cancelled. Resolves true when the whole declared body
/// (its Content-Length) had been passed on: the client got the response,
/// even if JavaScript has not ended it yet.
#[op2]
async fn op_nextrs_response_closed(state: Rc<RefCell<OpState>>, #[smi] id: u32) -> bool {
    let flow = state
        .borrow()
        .borrow::<Requests>()
        .open
        .get(&id)
        .map(|open| open.flow.clone());
    match flow {
        Some(flow) => {
            flow.closed().await;
            flow.is_complete()
        }
        None => false,
    }
}

/// Fault injection for the supervision tests. Without the
/// `fault-injection` feature it only throws.
#[op2(fast)]
fn op_nextrs_fault(state: &mut OpState, #[string] kind: &str) -> Result<(), JsErrorBox> {
    #[cfg(feature = "fault-injection")]
    {
        match kind {
            // A Rust panic on the isolate thread, outside any V8 frame.
            "panic" => state.borrow::<Arc<WorkerShared>>().fault_panic.notify_one(),
            // Every open response channel closes, as if the Rust side of
            // the executor had lost them.
            "drop-responses" => {
                for open in state.borrow_mut::<Requests>().open.values_mut() {
                    if open.response.take().is_some() {
                        open.slot.response_ended();
                    }
                }
            }
            // The isolate thread blocked in Rust for N ms, where
            // termination cannot reach it (a hung filesystem, a stalled
            // pipe): "block-native:N".
            other if other.starts_with("block-native:") => {
                let ms = other["block-native:".len()..]
                    .parse::<u64>()
                    .map_err(|_| JsErrorBox::generic("block-native:<ms>"))?;
                std::thread::sleep(std::time::Duration::from_millis(ms));
            }
            other => return Err(JsErrorBox::generic(format!("unknown fault '{other}'"))),
        }
        Ok(())
    }
    #[cfg(not(feature = "fault-injection"))]
    {
        let _ = state;
        Err(JsErrorBox::generic(format!(
            "ERR_NEXTRS_UNSUPPORTED: fault injection ('{kind}') is not built in"
        )))
    }
}

fn fs_error(policy: &FsPolicy, denied: FsDenied, syscall: &str, path: &str) -> JsErrorBox {
    let reason = match denied {
        FsDenied::OutsideRoots => "permission denied (outside NextRS read roots)",
        FsDenied::NotFound => "no such file or directory",
    };
    let hint = match (&denied, policy.refusal_hint(path)) {
        (FsDenied::OutsideRoots, Some(hint)) => format!(" ({hint})"),
        _ => String::new(),
    };
    JsErrorBox::generic(format!("{denied}: {reason}, {syscall} '{path}'{hint}"))
}

fn io_error(error: &std::io::Error, syscall: &str, path: &str) -> JsErrorBox {
    let code = match error.kind() {
        std::io::ErrorKind::NotFound => "ENOENT",
        std::io::ErrorKind::IsADirectory => "EISDIR",
        std::io::ErrorKind::NotADirectory => "ENOTDIR",
        std::io::ErrorKind::PermissionDenied => "EACCES",
        _ => "EIO",
    };
    JsErrorBox::generic(format!("{code}: {error}, {syscall} '{path}'"))
}

#[op2]
#[buffer]
fn op_nextrs_fs_read(state: &mut OpState, #[string] path: &str) -> Result<Vec<u8>, JsErrorBox> {
    let policy = state.borrow::<FsPolicy>();
    let resolved = policy
        .resolve_read(path)
        .map_err(|denied| fs_error(policy, denied, "open", path))?;
    std::fs::read(&resolved).map_err(|error| io_error(&error, "open", path))
}

/// The built-in modules the bootstrap registered (names without `node:`),
/// sent once when bootstrap ends: what `import "x"` / `"node:x"` resolve.
#[op2]
fn op_nextrs_esm_builtins(state: &mut OpState, #[serde] names: Vec<String>) {
    state
        .borrow::<Rc<crate::esm::resolve::Resolver>>()
        .set_builtins(names);
}

/// `require()`'s resolution (Node 22's `Module._resolveFilename` after the
/// built-in check): the real path, or "" when nothing matches (the caller
/// throws MODULE_NOT_FOUND). `parent` is the requiring module's
/// file ("" for none); `paths` and `extensions` are what the JavaScript
/// side's `Module._resolveLookupPaths` and `Module._extensions` give;
/// `find_only` is `Module._findPath` alone.
#[op2]
#[string]
fn op_nextrs_resolve_require(
    state: &mut OpState,
    #[string] request: String,
    #[string] parent: String,
    #[serde] paths: Vec<String>,
    #[serde] extensions: Vec<String>,
    find_only: bool,
) -> Result<String, JsErrorBox> {
    let resolver = state.borrow::<Rc<crate::esm::resolve::Resolver>>().clone();
    let paths: Vec<std::path::PathBuf> = paths.into_iter().map(Into::into).collect();
    let parent = (!parent.is_empty()).then(|| std::path::PathBuf::from(parent));
    resolver
        .resolve_require(&request, parent.as_deref(), &paths, &extensions, find_only)
        .map(|found| found.map_or_else(String::new, |path| path.to_string_lossy().into_owned()))
        .map_err(JsErrorBox::from_err)
}

/// The vendored cjs-module-lexer's source, for the bootstrap to compile on
/// the first import of a CommonJS module.
#[op2]
#[string]
fn op_nextrs_esm_lexer_source() -> &'static str {
    crate::esm::CJS_LEXER
}

/// The source of an optional built-in's bootstrap script
/// (`worker::LAZY_SCRIPTS`), for 02_node.js to compile on the first load of
/// one of its modules.
#[op2]
#[string]
fn op_nextrs_lazy_script_source(#[string] file: &str) -> Result<&'static str, JsErrorBox> {
    crate::worker::LAZY_SCRIPTS
        .iter()
        .find(|(name, _)| *name == file)
        .map(|(_, source)| *source)
        .ok_or_else(|| JsErrorBox::generic(format!("no lazy bootstrap script '{file}'")))
}

/// How the module loader loads a file (its real path): "module",
/// "commonjs", "ambiguous" (a `.js` file without a package `type`, not
/// yet detected: `require` compiles it as CommonJS and detects module
/// syntax from the error), "json", or "other". `require` loads "module"
/// files as ES modules (require(esm)).
#[op2]
#[string]
fn op_nextrs_esm_format(state: &mut OpState, #[string] path: &str) -> &'static str {
    use crate::esm::resolve::Format;
    match state
        .borrow::<Rc<crate::esm::resolve::Resolver>>()
        .format(std::path::Path::new(path))
    {
        Ok(Format::Module) => "module",
        Ok(Format::CommonJs) => "commonjs",
        Ok(Format::Ambiguous) => "ambiguous",
        Ok(Format::Json) => "json",
        _ => "other",
    }
}

/// Whether `require()` may load an ES module now: deno_core's
/// `op_import_sync` loads the graph inside `futures::executor::block_on`,
/// and JavaScript that runs there (the module loader's hook, a user
/// `Error.prepareStackTrace` formatting a load error) must not start a
/// second one, which panics inside a V8 callback and aborts the process.
#[op2(fast)]
fn op_nextrs_esm_can_import_sync() -> bool {
    futures_executor::enter().is_ok()
}

/// `require` found module syntax in an ambiguous file: the module loader
/// loads it as an ES module from now on (the same instance for `import`).
#[op2(fast)]
fn op_nextrs_esm_mark_module(state: &mut OpState, #[string] path: &str) {
    state
        .borrow::<Rc<crate::esm::resolve::Resolver>>()
        .set_detected(std::path::PathBuf::from(path), true);
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StatInfo {
    kind: &'static str,
    size: u64,
    mtime_ms: f64,
    mode: u32,
}

/// `null` when the path does not exist inside the roots; EACCES outside.
#[op2]
#[serde]
fn op_nextrs_fs_stat(
    state: &mut OpState,
    #[string] path: &str,
) -> Result<Option<StatInfo>, JsErrorBox> {
    let policy = state.borrow::<FsPolicy>();
    let resolved = match policy.resolve_read(path) {
        Ok(resolved) => resolved,
        Err(FsDenied::NotFound) => return Ok(None),
        Err(denied) => return Err(fs_error(policy, denied, "stat", path)),
    };
    let metadata = std::fs::metadata(&resolved).map_err(|error| io_error(&error, "stat", path))?;
    let mtime_ms = metadata
        .modified()
        .ok()
        .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0);
    use std::os::unix::fs::PermissionsExt;
    Ok(Some(StatInfo {
        kind: if metadata.is_dir() { "dir" } else { "file" },
        size: metadata.len(),
        mtime_ms,
        mode: metadata.permissions().mode(),
    }))
}

#[op2]
#[serde]
fn op_nextrs_fs_readdir(
    state: &mut OpState,
    #[string] path: &str,
) -> Result<Vec<(String, bool)>, JsErrorBox> {
    let policy = state.borrow::<FsPolicy>();
    let resolved = policy
        .resolve_read(path)
        .map_err(|denied| fs_error(policy, denied, "scandir", path))?;
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(&resolved).map_err(|e| io_error(&e, "scandir", path))? {
        let entry = entry.map_err(|e| io_error(&e, "scandir", path))?;
        let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
        entries.push((entry.file_name().to_string_lossy().into_owned(), is_dir));
    }
    entries.sort();
    Ok(entries)
}

#[op2]
#[string]
fn op_nextrs_fs_realpath(state: &mut OpState, #[string] path: &str) -> Result<String, JsErrorBox> {
    let policy = state.borrow::<FsPolicy>();
    policy
        .resolve_read(path)
        .map(|p| p.to_string_lossy().into_owned())
        .map_err(|denied| fs_error(policy, denied, "realpath", path))
}

#[op2]
#[buffer]
fn op_nextrs_hash(#[string] algorithm: &str, #[buffer] data: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    use sha2::Digest;
    Ok(match algorithm {
        "md5" => md5::Md5::digest(data).to_vec(),
        "sha1" => sha1::Sha1::digest(data).to_vec(),
        "sha256" => sha2::Sha256::digest(data).to_vec(),
        "sha384" => sha2::Sha384::digest(data).to_vec(),
        "sha512" => sha2::Sha512::digest(data).to_vec(),
        other => {
            return Err(JsErrorBox::generic(format!(
                "ERR_NEXTRS_UNSUPPORTED: digest algorithm '{other}' is not supported"
            )));
        }
    })
}

/// The UTF-8 length of a string, as Node's `Buffer.byteLength(string)`
/// computes it: V8's own count, which flattens a concatenated string once
/// and counts an unpaired surrogate as 3 bytes (the U+FFFD that
/// `TextEncoder`, and so `Buffer.from`, writes for it). Next.js calls it on
/// every whole-page response (Content-Length); in JavaScript it was a
/// per-character loop.
#[op2(fast)]
fn op_nextrs_utf8_length(
    scope: &mut v8::PinScope<'_, '_>,
    string: v8::Local<'_, v8::String>,
) -> f64 {
    string.utf8_length(scope) as f64
}

/// node:zlib's one-shot codecs: `deflate`/`inflate` (zlib format),
/// `deflateRaw`/`inflateRaw`, `gzip`/`gunzip`, and `unzip` (zlib or gzip,
/// detected from the header, as Node's Unzip does). Output beyond
/// `max_output` bytes fails, as Node's `maxOutputLength` does.
#[op2]
#[buffer]
fn op_nextrs_zlib(
    #[string] mode: &str,
    #[buffer] data: &[u8],
    level: i32,
    #[number] max_output: u64,
) -> Result<Vec<u8>, JsErrorBox> {
    use flate2::Compression;
    use flate2::read::{
        DeflateDecoder, DeflateEncoder, GzDecoder, GzEncoder, ZlibDecoder, ZlibEncoder,
    };
    use std::io::Read;
    let level = if (0..=9).contains(&level) {
        Compression::new(level as u32)
    } else {
        Compression::default()
    };
    let reader: Box<dyn Read + '_> = match mode {
        "deflate" => Box::new(ZlibEncoder::new(data, level)),
        "inflate" => Box::new(ZlibDecoder::new(data)),
        "deflateRaw" => Box::new(DeflateEncoder::new(data, level)),
        "inflateRaw" => Box::new(DeflateDecoder::new(data)),
        "gzip" => Box::new(GzEncoder::new(data, level)),
        "gunzip" => Box::new(GzDecoder::new(data)),
        "unzip" if data.starts_with(&[0x1f, 0x8b]) => Box::new(GzDecoder::new(data)),
        "unzip" => Box::new(ZlibDecoder::new(data)),
        other => {
            return Err(JsErrorBox::generic(format!(
                "ERR_NEXTRS_UNSUPPORTED: zlib mode '{other}' is not supported"
            )));
        }
    };
    let mut out = Vec::new();
    let read = reader
        .take(max_output.saturating_add(1))
        .read_to_end(&mut out)
        .map_err(|error| JsErrorBox::generic(format!("ERR_ZLIB: {error}")))?;
    if read as u64 > max_output {
        return Err(JsErrorBox::generic(format!(
            "ERR_BUFFER_TOO_LARGE: output exceeds maxOutputLength ({max_output} bytes)"
        )));
    }
    Ok(out)
}

/// `process.cpuUsage()`: user and system CPU time of the whole process, in
/// microseconds (getrusage, as Node's uv_getrusage). Written into `out`.
#[op2(fast)]
fn op_nextrs_cpu_usage(#[buffer] out: &mut [f64]) {
    // SAFETY: getrusage writes a plain struct; zeroed is a valid initial value.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: a valid pointer to a rusage struct.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) } != 0 || out.len() < 2 {
        return;
    }
    let micros = |t: libc::timeval| t.tv_sec as f64 * 1e6 + t.tv_usec as f64;
    out[0] = micros(usage.ru_utime);
    out[1] = micros(usage.ru_stime);
}

/// `performance.timeOrigin`, in place of deno_web's `op_time_origin` (see
/// web_patches.rs): the time on the pool's cache clock (clock.rs) at which
/// this isolate's monotonic clock (`deno_web::StartTime`, which
/// `performance.now()` counts from) read zero. Every isolate's
/// `performance.timeOrigin + performance.now()` is then that one clock,
/// which the shared cache stamps with, whenever the isolate started and
/// whatever the wall clock did since (#58). The buffer layout is
/// deno_web's: seconds and nanoseconds, u32 each.
#[op2(fast)]
fn op_nextrs_time_origin(state: &mut OpState, #[buffer] buf: &mut [u8]) {
    let start: Instant = **state.borrow::<deno_web::StartTime>();
    let origin = state.borrow::<crate::clock::CacheClock>().at(start);
    if buf.len() >= 8 {
        buf[0..4].copy_from_slice(&(origin.as_secs() as u32).to_ne_bytes());
        buf[4..8].copy_from_slice(&origin.subsec_nanos().to_ne_bytes());
    }
}

#[op2(fast)]
fn op_nextrs_random_fill(#[buffer] buf: &mut [u8]) -> Result<(), JsErrorBox> {
    getrandom::fill(buf).map_err(|e| JsErrorBox::generic(format!("getrandom failed: {e}")))
}

/// deno_core keeps its per-realm state (the context state and the module
/// map) in two embedder data slots of each context it creates, and its
/// isolate-wide callbacks read them from whichever context is current
/// without a check: a promise rejected in a context without them (even one
/// handled later) dereferences a null pointer, and a dynamic `import()`
/// there too. A vm context borrows the main context's: its rejections and
/// imports are the main realm's, as Node's vm contexts share the process's
/// rejection tracking. The pointers are borrowed, not owned: deno_core
/// releases them only through the main realm (`JsRealm::destroy`, never
/// called for a vm context), when the runtime is dropped, and disposes the
/// isolate right after without running JavaScript (deno_core 0.413's
/// teardown order, and no snapshot is ever taken of an isolate that runs
/// vm scripts; re-check both on a deno_core upgrade). The `v8` crate's
/// context annex, which setting the pointers creates, is removed again (see
/// below; `v8` 150.4 teardown order, re-check on an upgrade too).
fn share_realm_state(from: v8::Local<v8::Context>, to: v8::Local<v8::Context>) {
    for slot in [
        deno_core::CONTEXT_STATE_SLOT_INDEX,
        deno_core::MODULE_MAP_SLOT_INDEX,
    ] {
        // SAFETY: both contexts belong to this isolate and this thread; the
        // main context's slots were set by deno_core when it created its
        // realm and stay valid while the isolate runs scripts.
        unsafe {
            let pointer = from.get_aligned_pointer_from_embedder_data(slot);
            debug_assert!(!pointer.is_null(), "the main context has no realm state");
            to.set_aligned_pointer_in_embedder_data(slot, pointer);
        }
    }
    // Setting an embedder pointer makes the `v8` crate attach its context
    // annex (slot storage freed by a weak handle's guaranteed finalizer) to
    // the vm context. When the isolate is disposed while such a context is
    // still alive (held by an object or a pending promise), `OwnedIsolate`
    // runs the finalizer, and V8's teardown GC then fires the same weak
    // handle's callback again: the process aborts (`Weak::first_pass_callback`
    // unwrap, or V8's `node->IsInUse()` check). deno_core avoids it for its
    // own context by clearing the annex before disposal (`JsRealm::destroy`);
    // nothing uses slots of a vm context, so its annex is dropped at once.
    // The aligned pointers set above live in V8's embedder data, not in the
    // annex, and stay.
    to.clear_all_slots();
    // The annex is gone: nothing is left for isolate disposal to finalize.
    // (`v8` offsets embedder indexes by its two internal slots; its annex
    // is raw slot 1, index -1 here.) Checked in debug builds, so that a
    // change of the `v8` crate's annex handling fails the test suites
    // deterministically instead of as a timing-dependent crash.
    debug_assert!(
        to.get_aligned_pointer_from_embedder_data(-1).is_null(),
        "a vm context kept the v8 crate's annex"
    );
}

/// `vm.runInNewContext` for scripts that only assign data onto their global,
/// which is how Next.js evaluates `*_client-reference-manifest.js`.
///
/// Node contextifies the sandbox object itself (interceptors forward every
/// global access to it). This creates a real, separate V8 context, copies
/// the sandbox's own enumerable properties onto its global, runs the script,
/// and copies the global's own enumerable properties back. Scripts that
/// later read the sandbox through closures see a copy instead.
///
/// Returns `[result, exception]`; bootstrap.js rethrows the exception.
///
/// Reentrant: the script runs inside this op and may call functions of the
/// main context that call ops (timers, fetch, crypto), as deno_core's own
/// script-running ops do. The op holds no `OpState` borrow while the script
/// runs. Without the attribute, debug builds abort on the first such call
/// (deno_core's re-entrancy check exists only with debug assertions).
#[op2(reentrant)]
fn op_nextrs_vm_run_in_new_context<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    #[string] code: String,
    #[string] filename: String,
    sandbox: v8::Local<'s, v8::Object>,
) -> v8::Local<'s, v8::Value> {
    let out = v8::Array::new(scope, 2);
    let outer = scope.get_current_context();
    let token = outer.get_security_token(scope);
    let context = v8::Context::new(scope, Default::default());
    // Same token as the main context, as Node does for vm contexts, so
    // objects can cross between the two without access-check failures.
    context.set_security_token(token);
    share_realm_state(outer, context);
    let scope = &mut v8::ContextScope::new(scope, context);
    let global = context.global(scope);

    // Everything that can run JavaScript (sandbox getters and Proxy traps
    // during the copies, the script) runs under the TryCatch: V8 must not
    // be called with an exception pending, and the caller gets the
    // exception instead of a silently partial result.
    v8::tc_scope!(let tc, scope);
    macro_rules! failed {
        () => {{
            if let Some(exception) = tc.exception() {
                out.set_index(tc, 1, exception);
            }
            return out.into();
        }};
    }
    if !copy_own_properties(tc, sandbox, global) {
        failed!();
    }
    let (Some(source), Some(name)) = (v8::String::new(tc, &code), v8::String::new(tc, &filename))
    else {
        return out.into();
    };
    // Tagged as Node's vm tags a script compiled without an
    // importModuleDynamically callback: import() in it rejects with
    // ERR_VM_DYNAMIC_IMPORT_CALLBACK_MISSING instead of reaching the
    // runtime's module loader.
    let host_options = deno_core::create_host_defined_options_with_kind(
        tc,
        deno_core::host_defined_options_kind::VM_DYNAMIC_IMPORT_MISSING,
    );
    let origin = v8::ScriptOrigin::new(
        tc,
        name.into(),
        0,
        0,
        false,
        0,
        None,
        false,
        false,
        false,
        Some(host_options),
    );
    let result = v8::Script::compile(tc, source, Some(&origin)).and_then(|s| s.run(tc));
    match result {
        Some(value) if copy_own_properties(tc, global, sandbox) => {
            out.set_index(tc, 0, value);
        }
        _ => failed!(),
    }
    out.into()
}

/// Copies `from`'s own enumerable properties onto `to`. Stops at the first
/// V8 call that fails (a getter, setter or Proxy trap threw, or execution
/// was terminated) and returns false, leaving the exception to the caller's
/// TryCatch.
fn copy_own_properties(
    scope: &mut v8::PinScope<'_, '_>,
    from: v8::Local<'_, v8::Object>,
    to: v8::Local<'_, v8::Object>,
) -> bool {
    let Some(keys) = from.get_own_property_names(scope, Default::default()) else {
        return false;
    };
    for i in 0..keys.length() {
        let Some(key) = keys.get_index(scope, i) else {
            return false;
        };
        let Some(value) = from.get(scope, key) else {
            return false;
        };
        if to.set(scope, key, value).is_none() {
            return false;
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Outbound fetch. JavaScript errors carry `CODE: message`; 01_fetch.js turns
// them into Node-style `TypeError("fetch failed", { cause })`.
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FetchArgs {
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    /// The caller's `Content-Length` header, unparsed (null without one;
    /// never set for `internal`).
    #[serde(default)]
    content_length: Option<String>,
    /// "none", "bytes" (the buffer argument) or "stream" (written with
    /// `op_nextrs_fetch_write`).
    body_kind: String,
    redirect: String,
    /// Next's `next: { internal }` marker: a request to its own server.
    #[serde(default)]
    internal: bool,
}

fn aborted() -> JsErrorBox {
    JsErrorBox::generic("ABORT_ERR: the fetch was aborted")
}

/// Starts a fetch; returns its id. Refused at once (no network task) when
/// the network is not configured, the URL is not allowed, or the isolate
/// already holds its limit of open fetches.
#[op2]
#[smi]
fn op_nextrs_fetch_start(
    state: &mut OpState,
    #[serde] args: FetchArgs,
    #[buffer(copy)] body: Vec<u8>,
) -> Result<u32, JsErrorBox> {
    if args.internal
        && let Ok(url) = url::Url::parse(&args.url)
        && state
            .borrow::<crate::internal::InternalRoute>()
            .handles(&url)
    {
        return start_internal(state, args, url, body);
    }
    let Some(net) = state.borrow::<NetCapability>().0.clone() else {
        return Err(JsErrorBox::generic(
            "ERR_NEXTRS_NET_DENIED: outbound network access is not enabled (see --net-allow)",
        ));
    };
    let limit = net.limits().max_in_flight_per_isolate;
    if state.borrow::<Fetches>().open.len() >= limit {
        return Err(JsErrorBox::generic(format!(
            "ERR_NEXTRS_NET_LIMIT: this isolate already has {limit} outbound fetches open"
        )));
    }
    let invalid = |what: &str| JsErrorBox::generic(format!("ERR_INVALID_ARG_VALUE: {what}"));
    let method =
        reqwest::Method::from_bytes(args.method.as_bytes()).map_err(|_| invalid("method"))?;
    let url = url::Url::parse(&args.url).map_err(|_| invalid("URL"))?;
    let content_length = args
        .content_length
        .as_deref()
        .map(crate::net::parse_content_length)
        .transpose()
        .map_err(|error| JsErrorBox::generic(error.to_js()))?;
    let (body, upload) = match args.body_kind.as_str() {
        "none" => (OutBody::None, None),
        "bytes" => (OutBody::Bytes(Bytes::from(body)), None),
        "stream" => {
            let (tx, rx) = mpsc::channel(1);
            let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
            (
                OutBody::Stream(crate::net::Upload {
                    chunks: rx,
                    finished: finished.clone(),
                }),
                Some((tx, finished)),
            )
        }
        _ => return Err(invalid("body kind")),
    };
    let redirect = match args.redirect.as_str() {
        "manual" => RedirectMode::Manual,
        "error" => RedirectMode::Error,
        _ => RedirectMode::Follow,
    };
    let task = net
        .start(FetchRequest {
            method,
            url,
            headers: args.headers,
            body,
            redirect,
            content_length,
        })
        .map_err(|error| JsErrorBox::generic(error.to_js()))?;
    let counters = state.borrow::<Arc<Counters>>().clone();
    metrics::add(&counters.fetch_in_flight, 1);
    let fetches = state.borrow_mut::<Fetches>();
    let open = &fetches.open;
    let id = crate::ids::next_free(&mut fetches.next_id, |id| open.contains_key(&id));
    fetches.open.insert(
        id,
        OpenFetch {
            head: Some(task.head),
            body: Some(task.body),
            upload_finished: upload.as_ref().map(|(_, finished)| finished.clone()),
            upload: upload.map(|(tx, _)| tx),
            abort: task.abort,
            settled: false,
            counters,
        },
    );
    Ok(id)
}

/// Next.js fetching its own server (see internal.rs): served by the HTTP
/// layer in-process, with the same per-isolate fetch limit.
fn start_internal(
    state: &mut OpState,
    args: FetchArgs,
    url: url::Url,
    body: Vec<u8>,
) -> Result<u32, JsErrorBox> {
    let limit = state.borrow::<NetCapability>().0.as_ref().map_or(
        crate::net::NetworkLimits::default().max_in_flight_per_isolate,
        |net| net.limits().max_in_flight_per_isolate,
    );
    if state.borrow::<Fetches>().open.len() >= limit {
        return Err(JsErrorBox::generic(format!(
            "ERR_NEXTRS_NET_LIMIT: this isolate already has {limit} outbound fetches open"
        )));
    }
    let (body, upload) = match args.body_kind.as_str() {
        "none" => (OutBody::None, None),
        "bytes" => (OutBody::Bytes(Bytes::from(body)), None),
        "stream" => {
            let (tx, rx) = mpsc::channel(1);
            let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
            (
                OutBody::Stream(crate::net::Upload {
                    chunks: rx,
                    finished: finished.clone(),
                }),
                Some((tx, finished)),
            )
        }
        _ => {
            return Err(JsErrorBox::generic(
                "ERR_INVALID_ARG_VALUE: body kind".to_owned(),
            ));
        }
    };
    let route = state.borrow::<crate::internal::InternalRoute>().clone();
    let task = route
        .start(args.method, &url, args.headers, body)
        .map_err(|error| JsErrorBox::generic(error.to_js()))?;
    let counters = state.borrow::<Arc<Counters>>().clone();
    metrics::add(&counters.fetch_in_flight, 1);
    let fetches = state.borrow_mut::<Fetches>();
    let open = &fetches.open;
    let id = crate::ids::next_free(&mut fetches.next_id, |id| open.contains_key(&id));
    fetches.open.insert(
        id,
        OpenFetch {
            head: Some(task.head),
            body: Some(task.body),
            upload_finished: upload.as_ref().map(|(_, finished)| finished.clone()),
            upload: upload.map(|(tx, _)| tx),
            abort: task.abort,
            settled: false,
            counters,
        },
    );
    Ok(id)
}

/// The response head, once it arrives (after any redirects).
#[op2]
#[serde]
async fn op_nextrs_fetch_head(
    state: Rc<RefCell<OpState>>,
    #[smi] id: u32,
) -> Result<FetchHead, JsErrorBox> {
    let head = state
        .borrow_mut()
        .borrow_mut::<Fetches>()
        .open
        .get_mut(&id)
        .and_then(|fetch| fetch.head.take());
    let Some(head) = head else {
        return Err(aborted());
    };
    match head.await {
        Ok(Ok(head)) => Ok(head),
        Ok(Err(error)) => {
            if let Some(fetch) = state.borrow_mut().borrow_mut::<Fetches>().open.get_mut(&id) {
                fetch.settled = true;
            }
            Err(JsErrorBox::generic(error.to_js()))
        }
        Err(_) => Err(aborted()),
    }
}

/// The next chunk of the response body, or `null` at its end. The network
/// task reads from the socket only as JavaScript pulls.
#[op2]
#[serde]
async fn op_nextrs_fetch_read(
    state: Rc<RefCell<OpState>>,
    #[smi] id: u32,
) -> Result<Option<ToJsBuffer>, JsErrorBox> {
    let body = state
        .borrow_mut()
        .borrow_mut::<Fetches>()
        .open
        .get_mut(&id)
        .and_then(|fetch| fetch.body.take());
    let Some(mut body) = body else {
        return Err(aborted());
    };
    let item = body.recv().await;
    let mut state = state.borrow_mut();
    let fetch = state.borrow_mut::<Fetches>().open.get_mut(&id);
    match item {
        Some(BodyItem::Chunk(chunk)) => {
            if let Some(fetch) = fetch {
                fetch.body = Some(body);
            }
            Ok(Some(Vec::from(chunk).into()))
        }
        Some(BodyItem::End) => {
            if let Some(fetch) = fetch {
                fetch.settled = true;
            }
            Ok(None)
        }
        Some(BodyItem::Error(error)) => {
            if let Some(fetch) = fetch {
                fetch.settled = true;
            }
            Err(JsErrorBox::generic(error.to_js()))
        }
        // The task ended without End: it was aborted.
        None => Err(aborted()),
    }
}

/// Writes one chunk of a streamed request body. Resolves when the network
/// task has taken it (at most one chunk is buffered); false if the request
/// no longer reads its body.
#[op2]
async fn op_nextrs_fetch_write(
    state: Rc<RefCell<OpState>>,
    #[smi] id: u32,
    #[buffer(copy)] chunk: Vec<u8>,
) -> bool {
    let upload = state
        .borrow()
        .borrow::<Fetches>()
        .open
        .get(&id)
        .and_then(|fetch| fetch.upload.clone());
    match upload {
        Some(upload) => upload.send(Bytes::from(chunk)).await.is_ok(),
        None => false,
    }
}

/// Ends a streamed request body.
#[op2(fast)]
fn op_nextrs_fetch_write_end(state: &mut OpState, #[smi] id: u32) {
    if let Some(fetch) = state.borrow_mut::<Fetches>().open.get_mut(&id) {
        // Before the sender goes: the body ends complete only with this.
        if let Some(finished) = &fetch.upload_finished {
            finished.store(true, std::sync::atomic::Ordering::Release);
        }
        fetch.upload = None;
    }
}

/// Releases a fetch; aborts it if it is still running. Idempotent.
#[op2(fast)]
fn op_nextrs_fetch_close(state: &mut OpState, #[smi] id: u32) {
    state.borrow_mut::<Fetches>().open.remove(&id);
}

// ---------------------------------------------------------------------------
// Shared data cache (cache.rs). Keys, tags and values only: JavaScript never
// names a file. Disk access runs on Tokio's blocking threads.
// ---------------------------------------------------------------------------

fn cache_store(state: &Rc<RefCell<OpState>>) -> Result<Arc<CacheStore>, JsErrorBox> {
    state
        .borrow()
        .borrow::<CacheCapability>()
        .0
        .clone()
        .ok_or_else(|| JsErrorBox::generic("ERR_NEXTRS_UNSUPPORTED: the shared cache is disabled"))
}

fn blocking_failed(error: tokio::task::JoinError) -> JsErrorBox {
    JsErrorBox::generic(format!("cache operation failed: {error}"))
}

/// The entry stored for `key` as stored, or `null` on a miss. Tags are
/// judged in JavaScript by Next's own functions (after `tag_sync`).
#[op2]
#[serde]
async fn op_nextrs_cache_get(
    state: Rc<RefCell<OpState>>,
    #[string] key: String,
    known: f64,
) -> Result<Option<Hit>, JsErrorBox> {
    let store = cache_store(&state)?;
    // `known`: the generation whose decoded value this isolate still holds
    // (negative: none). Generations are counters below 2^53, so the f64
    // round trip is exact; anything else names no generation.
    let known = (known >= 0.0 && known.fract() == 0.0 && known < 9_007_199_254_740_992.0)
        .then_some(known as u64);
    match store.lookup(&key, known) {
        Lookup::Hit(hit) => Ok(Some(hit)),
        Lookup::Miss => Ok(None),
        Lookup::OnDisk { path, generation } => {
            tokio::task::spawn_blocking(move || store.load(&key, &path, generation))
                .await
                .map_err(blocking_failed)
        }
    }
}

/// Stores a value (`null` removes the entry). The value is in memory, and
/// visible to every isolate, as soon as this is called; the promise
/// resolves once it is persisted. `response` marks a response-cache entry
/// (ISR page or route handler output). `last_modified` (Unix ms, negative:
/// now) and `if_absent` serve build-time prerenders kept in the store.
#[op2]
fn op_nextrs_cache_set(
    state: Rc<RefCell<OpState>>,
    #[string] key: String,
    #[string] value: Option<String>,
    #[serde] tags: Vec<String>,
    response: bool,
    last_modified: f64,
    if_absent: bool,
) -> Result<impl std::future::Future<Output = Result<(), JsErrorBox>>, JsErrorBox> {
    let store = cache_store(&state)?;
    let kind = if response {
        EntryKind::Response
    } else {
        EntryKind::Fetch
    };
    let options = SetOptions {
        last_modified: (last_modified >= 0.0).then_some(last_modified as u64),
        if_absent,
    };
    let write = match value {
        None => {
            store.delete(&key);
            None
        }
        Some(value) => store.set_with(&key, Bytes::from(value), tags, kind, options),
    };
    Ok(async move {
        if let Some(write) = write {
            tokio::task::spawn_blocking(move || store.persist(write))
                .await
                .map_err(blocking_failed)?;
        }
        Ok(())
    })
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct LeaseResult {
    acquired: bool,
    id: f64,
    timed_out: bool,
}

#[derive(Serialize)]
struct RevalidateResult {
    status: u16,
    cache: Option<String>,
}

/// next-server's `revalidate()` for `res.revalidate(path)`: the page is
/// rendered once with Next's revalidation headers, in-process and without
/// routing (see internal.rs).
#[op2]
#[serde]
async fn op_nextrs_revalidate(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
    #[serde] headers: Vec<(String, String)>,
) -> Result<RevalidateResult, JsErrorBox> {
    if !path.starts_with('/') || path.starts_with("//") {
        return Err(JsErrorBox::type_error(
            "revalidate needs a path such as /blog/post-1",
        ));
    }
    let route = state
        .borrow()
        .borrow::<crate::internal::InternalRoute>()
        .clone();
    let (status, cache) = route
        .revalidate(path, headers)
        .await
        .map_err(JsErrorBox::generic)?;
    Ok(RevalidateResult { status, cache })
}

/// Single flight for a blocking regeneration across isolates: takes the
/// lease for `key` (`acquired`, with the `id` to release) or waits up to
/// `ttl_ms` for the isolate that holds it.
#[op2]
#[serde]
async fn op_nextrs_cache_lease(
    state: Rc<RefCell<OpState>>,
    #[string] key: String,
    ttl_ms: f64,
) -> Result<LeaseResult, JsErrorBox> {
    let store = cache_store(&state)?;
    let owner = {
        let state = state.borrow();
        let worker = state.borrow::<Arc<WorkerShared>>();
        (worker.slot, worker.generation)
    };
    let ttl = std::time::Duration::from_millis(ttl_ms.clamp(1.0, 600_000.0) as u64);
    Ok(match store.acquire_lease(&key, ttl, Some(owner)).await {
        LeaseOutcome::Acquired(id) => LeaseResult {
            acquired: true,
            id: id as f64,
            timed_out: false,
        },
        LeaseOutcome::Waited { timed_out } => LeaseResult {
            acquired: false,
            id: 0.0,
            timed_out,
        },
    })
}

#[op2(fast)]
fn op_nextrs_cache_release(state: &mut OpState, #[string] key: &str, id: f64) {
    if let Some(store) = state.borrow::<CacheCapability>().0.as_ref() {
        store.release_lease(key, id as u64);
    }
}

/// Tag changes since `since` for this isolate's mirror of Next's tags
/// manifest (synchronous: memory only).
#[op2]
#[serde]
fn op_nextrs_cache_tag_sync(state: &mut OpState, since: f64) -> Result<TagSync, JsErrorBox> {
    let store = state.borrow::<CacheCapability>().0.clone().ok_or_else(|| {
        JsErrorBox::generic("ERR_NEXTRS_UNSUPPORTED: the shared cache is disabled")
    })?;
    Ok(store.tag_sync(since.max(0.0) as u64))
}

/// Next's `revalidateTag(tags, durations)`: `expire` is `durations.expire`
/// in seconds (negative: not given), `with_durations` whether durations
/// were given at all.
#[op2]
async fn op_nextrs_cache_revalidate(
    state: Rc<RefCell<OpState>>,
    #[serde] tags: Vec<String>,
    expire: f64,
    with_durations: bool,
) -> Result<(), JsErrorBox> {
    let store = cache_store(&state)?;
    let expire = (expire >= 0.0).then_some(expire);
    if let Some(contents) = store.revalidate(&tags, expire, with_durations) {
        tokio::task::spawn_blocking(move || store.persist_tags(contents))
            .await
            .map_err(blocking_failed)?;
    }
    Ok(())
}
