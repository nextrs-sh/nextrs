//! The HTTP/1 accept loop. `axum::serve` exposes none of the limits a
//! streaming server needs, so connections are served with hyper directly:
//!
//! * at most `max_connections` at once: beyond that, new connections wait
//!   in the kernel's accept backlog;
//! * hyper's per-connection buffer is capped (`max_buf_size`; hyper's
//!   default is ~400 KiB), which also caps request header size;
//! * a connection whose client stops reading for `write_timeout` is closed.
//!   Its response is dropped, which cancels the request in JavaScript and
//!   releases the response budget. Response backpressure would otherwise
//!   let such a client hold a request open forever;
//! * a response that leaves the request body unread says
//!   `Connection: close`, since hyper may close such a connection after it;
//! * graceful shutdown: stop accepting, let in-flight requests finish for
//!   up to `shutdown_grace`, then close what remains.
//!
//! The peer address is attached to each request as [`ClientAddr`].

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinSet;
use tokio::time::Sleep;
use tower::Service;

use crate::http_metrics::HttpMetrics;

/// The connected peer, in each request's extensions.
#[derive(Debug, Clone, Copy)]
pub struct ClientAddr(pub SocketAddr);

#[derive(Debug, Clone)]
pub struct ServeOptions {
    pub max_connections: usize,
    /// Close a connection whose client has not accepted any response bytes
    /// for this long. `None` waits forever.
    pub write_timeout: Option<Duration>,
    /// Time allowed to receive a request's headers (also idle keep-alive).
    pub header_read_timeout: Duration,
    /// Longest wait for the next part of a request body while something is
    /// reading it: past it the body fails (the reader sees an aborted
    /// body) and the connection closes. Covers bodies streamed into
    /// JavaScript, which no other deadline does once the request's own has
    /// passed (HTTP-01c). `None`: no limit.
    pub body_idle_timeout: Option<Duration>,
    /// hyper's read and write buffer limit per connection.
    pub max_buf_size: usize,
    pub shutdown_grace: Duration,
    /// Request, response and connection counters (see `http_metrics`).
    pub metrics: Arc<HttpMetrics>,
}

impl Default for ServeOptions {
    fn default() -> Self {
        Self {
            max_connections: 1024,
            write_timeout: Some(Duration::from_secs(30)),
            header_read_timeout: Duration::from_secs(30),
            body_idle_timeout: Some(Duration::from_secs(30)),
            max_buf_size: 64 * 1024,
            shutdown_grace: Duration::from_secs(10),
            metrics: HttpMetrics::new(),
        }
    }
}

/// Serves `app` on `listener` until `shutdown` resolves, then drains.
pub async fn serve(
    listener: TcpListener,
    app: Router,
    options: ServeOptions,
    shutdown: impl Future<Output = ()>,
) -> io::Result<()> {
    let permits = Arc::new(Semaphore::new(options.max_connections.max(1)));
    let (closing, closed) = watch::channel(false);
    let mut connections = JoinSet::new();
    tokio::pin!(shutdown);
    loop {
        // Finished connections keep their slot in the set until joined.
        while connections.try_join_next().is_some() {}
        let permit = tokio::select! {
            () = &mut shutdown => break,
            permit = permits.clone().acquire_owned() => permit.expect("never closed"),
        };
        let (stream, peer) = tokio::select! {
            () = &mut shutdown => break,
            accepted = listener.accept() => match accepted {
                Ok(accepted) => accepted,
                Err(error) => {
                    // EMFILE and friends: back off instead of spinning.
                    tracing::warn!(%error, "accept failed");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            },
        };
        let _ = stream.set_nodelay(true);
        let app = app.clone();
        let options = options.clone();
        let closed = closed.clone();
        connections.spawn(async move {
            serve_connection(stream, peer, app, &options, closed).await;
            drop(permit);
        });
    }

    // Refuse new connections at once instead of leaving them in the
    // kernel backlog, unanswered, for the whole grace period. Readiness
    // reports false from here on.
    options
        .metrics
        .draining
        .store(true, std::sync::atomic::Ordering::Relaxed);
    tracing::info!(
        connections = connections.len(),
        grace_ms = options.shutdown_grace.as_millis() as u64,
        "shutting down: no new connections; draining"
    );
    drop(listener);
    let _ = closing.send(true);
    let drained = tokio::time::timeout(options.shutdown_grace, async {
        while connections.join_next().await.is_some() {}
    })
    .await;
    if drained.is_err() {
        tracing::warn!(
            remaining = connections.len(),
            "shutdown grace expired; closing remaining connections"
        );
        connections.shutdown().await;
    }
    Ok(())
}

async fn serve_connection(
    stream: TcpStream,
    peer: SocketAddr,
    app: Router,
    options: &ServeOptions,
    mut closing: watch::Receiver<bool>,
) {
    let io = TokioIo::new(WriteTimeout::new(stream, options.write_timeout));
    let metrics = options.metrics.clone();
    metrics.connection_opened();
    let _open = scopeguard(metrics.clone());
    let body_idle = options.body_idle_timeout;
    let service = hyper::service::service_fn(move |mut request: hyper::Request<Incoming>| {
        request.extensions_mut().insert(ClientAddr(peer));
        let mut app = app.clone();
        let timer = metrics.start();
        async move {
            let (request, read) = track_body(request, body_idle);
            let mut response = app.call(request).await?;
            close_if_unread(&read, &mut response);
            Ok::<_, std::convert::Infallible>(timer.respond(response))
        }
    });
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(options.header_read_timeout)
        .max_buf_size(options.max_buf_size.max(8192))
        .keep_alive(true)
        .serve_connection(io, service);
    tokio::pin!(connection);
    let result = tokio::select! {
        result = connection.as_mut() => result,
        () = async {
            // Drop the watch guard before awaiting the connection.
            let _ = closing.wait_for(|closing| *closing).await;
        } => {
            connection.as_mut().graceful_shutdown();
            connection.as_mut().await
        }
    };
    if let Err(error) = result {
        tracing::debug!(%peer, %error, "connection ended with an error");
    }
}

/// Whether a request's body has been read to its end (`None` for a request
/// without one), and whether the request was HTTP/1.0.
///
/// hyper reuses a connection only if it read the request body to its end
/// (by its own read-ahead, or a drain when the body is dropped), and it
/// decides what the response head says (`Connection: close` or not) when
/// it writes that head. A body still unread then (a handler that ignored
/// it, an isolate that failed while reading it, a response that started
/// before the body ended) makes hyper close the connection after a
/// response that may not have announced it. A keep-alive client that
/// reuses the connection in that moment loses its next request (EPIPE,
/// ECONNRESET). Saying `Connection: close` whenever the body is unread when
/// the response leaves makes the head match what happens to the
/// connection. It can also close a connection hyper would have kept (a
/// small body it had already read ahead): one extra reconnect, never a lost
/// request.
struct BodyRead {
    read: Option<Arc<AtomicBool>>,
    http10: bool,
}

fn track_body(
    request: hyper::Request<Incoming>,
    idle: Option<Duration>,
) -> (hyper::Request<axum::body::Body>, BodyRead) {
    let http10 = request.version() <= hyper::Version::HTTP_10;
    if http_body::Body::is_end_stream(request.body()) {
        let request = request.map(axum::body::Body::new);
        return (request, BodyRead { read: None, http10 });
    }
    let read = Arc::new(AtomicBool::new(false));
    let request = request.map(|inner| {
        axum::body::Body::new(ReadToEnd {
            inner,
            read: read.clone(),
            idle,
            stalled: None,
            armed: false,
        })
    });
    let read = BodyRead {
        read: Some(read),
        http10,
    };
    (request, read)
}

fn close_if_unread(body: &BodyRead, response: &mut axum::response::Response) {
    let unread = body
        .read
        .as_ref()
        .is_some_and(|read| !read.load(Ordering::Acquire));
    if !unread {
        return;
    }
    response.headers_mut().insert(
        hyper::header::CONNECTION,
        hyper::header::HeaderValue::from_static("close"),
    );
    // hyper appends `keep-alive` to an HTTP/1.1 response for an HTTP/1.0
    // keep-alive request; an HTTP/1.0 response makes it close instead (as
    // `dynamic::frame_for` does).
    if body.http10 {
        *response.version_mut() = hyper::Version::HTTP_10;
    }
}

/// A request body that records reaching its end: the last data frame of a
/// body whose length is known, its trailers, or the end of a chunked one.
/// With an idle limit, it fails once a reader has waited that long for the
/// next frame.
struct ReadToEnd {
    inner: Incoming,
    read: Arc<AtomicBool>,
    idle: Option<Duration>,
    /// The idle timer: created at the first read that found no frame
    /// ready, then reset (not reallocated) for each later wait.
    stalled: Option<Pin<Box<tokio::time::Sleep>>>,
    /// The timer runs for the current wait (cleared by each frame).
    armed: bool,
}

/// The client sent no part of the request body for the idle limit.
#[derive(Debug)]
pub(crate) struct BodyIdle(Duration);

/// Whether `error` (or an error it wraps) is a [`BodyIdle`]: the body
/// failed because the client stopped sending it, not because it was too
/// large or malformed.
pub(crate) fn is_body_idle(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut current = Some(error);
    while let Some(error) = current {
        if error.is::<BodyIdle>() {
            return true;
        }
        current = error.source();
    }
    false
}

impl std::fmt::Display for BodyIdle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "no request body data for {} s while it was being read",
            self.0.as_secs_f64()
        )
    }
}

impl std::error::Error for BodyIdle {}

impl http_body::Body for ReadToEnd {
    type Data = Bytes;
    type Error = Box<dyn std::error::Error + Send + Sync>;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        let polled = Pin::new(&mut self.inner).poll_frame(cx);
        if polled.is_pending() {
            if let Some(idle) = self.idle {
                let this = &mut *self;
                if !this.armed {
                    this.armed = true;
                    let deadline = tokio::time::Instant::now() + idle;
                    match this.stalled.as_mut() {
                        Some(timer) => timer.as_mut().reset(deadline),
                        None => this.stalled = Some(Box::pin(tokio::time::sleep_until(deadline))),
                    }
                }
                if let Some(timer) = this.stalled.as_mut()
                    && timer.as_mut().poll(cx).is_ready()
                {
                    this.armed = false;
                    return Poll::Ready(Some(Err(Box::new(BodyIdle(idle)))));
                }
            }
            return Poll::Pending;
        }
        self.armed = false;
        let polled = polled.map(|frame| frame.map(|r| r.map_err(Into::into)));
        let ended = match &polled {
            Poll::Ready(None) => true,
            Poll::Ready(Some(Ok(frame))) => frame.is_trailers() || self.inner.is_end_stream(),
            _ => false,
        };
        if ended {
            self.read.store(true, Ordering::Release);
        }
        polled
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}

/// Counts the connection closed when dropped (however the task ends).
struct ConnectionGuard(Arc<HttpMetrics>);

fn scopeguard(metrics: Arc<HttpMetrics>) -> ConnectionGuard {
    ConnectionGuard(metrics)
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.0.connection_closed();
    }
}

/// Fails writes that make no progress for `timeout`.
struct WriteTimeout<S> {
    inner: S,
    timeout: Option<Duration>,
    stalled: Option<Pin<Box<Sleep>>>,
}

impl<S> WriteTimeout<S> {
    fn new(inner: S, timeout: Option<Duration>) -> Self {
        Self {
            inner,
            timeout,
            stalled: None,
        }
    }

    fn on_pending<T>(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<T>> {
        let Some(timeout) = self.timeout else {
            return Poll::Pending;
        };
        let sleep = self
            .stalled
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(timeout)));
        match sleep.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the client stopped reading the response",
            ))),
            Poll::Pending => Poll::Pending,
        }
    }

    fn on_ready<T>(&mut self, result: io::Result<T>) -> Poll<io::Result<T>> {
        self.stalled = None;
        Poll::Ready(result)
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for WriteTimeout<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for WriteTimeout<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match Pin::new(&mut self.inner).poll_write(cx, buf) {
            Poll::Ready(result) => self.on_ready(result),
            Poll::Pending => self.on_pending(cx),
        }
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        match Pin::new(&mut self.inner).poll_write_vectored(cx, bufs) {
            Poll::Ready(result) => self.on_ready(result),
            Poll::Pending => self.on_pending(cx),
        }
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match Pin::new(&mut self.inner).poll_flush(cx) {
            Poll::Ready(result) => self.on_ready(result),
            Poll::Pending => self.on_pending(cx),
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}
