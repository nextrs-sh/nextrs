//! External rewrites: a `next.config` rewrite or a `NextResponse.rewrite()`
//! whose destination is another origin. next start proxies these
//! (router-server's `proxyRequest`, Next's bundled httpxy); NextRS forwards
//! them through the runtime's network capability (`nextrs_runtime::Upstream`),
//! so the destination must pass the same policy as `fetch`: `--net-allow`
//! names the origins, `--net-allow-addr` the non-public addresses, and the
//! resolver checks every address a connection uses (DNS rebinding included).
//! Without a policy, or for a destination it refuses, the request gets a 502
//! and nothing is sent.
//!
//! What is forwarded, as httpxy does with next start's options
//! (`changeOrigin`, `ignorePath`, no `xfwd`, no redirect following):
//!
//! * the method, the destination URL (its query re-stringified by routing),
//!   and the request headers as routing left them (`Host` becomes the
//!   destination's; `X-Forwarded-Host` becomes the client's `Host`);
//! * the request body (the proxy's buffered copy, or the client's stream);
//! * back: the status, every response header (`Set-Cookie` included,
//!   unchanged) and the body, streamed with backpressure. A 3xx is returned,
//!   not followed.
//!
//! Deliberate differences from next start: hop-by-hop headers (RFC 9110
//! 7.6.1) and Next's internal routing headers are not sent upstream (next
//! start forwards `x-middleware-set-cookie` and the like); request bodies
//! above `--max-request-body` get a 413; WebSocket upgrades are refused.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::body::{Body, Bytes};
use axum::http::header::{self, HeaderName, HeaderValue};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use nextrs_runtime::{Upstream, UpstreamBody, UpstreamRequest};

use crate::dynamic;

/// Hop-by-hop headers (RFC 9110 7.6.1, plus the legacy `Keep-Alive` and
/// `Proxy-Connection`), never forwarded in either direction.
const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-connection",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// The request to forward, as routing left it.
pub(crate) struct Forward<'a> {
    pub url: &'a str,
    pub method: &'a Method,
    /// The request headers the route would see (after the proxy's changes).
    pub headers: &'a HeaderMap,
    /// The client's own `Host` header (before any routing change).
    pub client_host: Option<&'a HeaderValue>,
    pub body: Body,
    pub max_body: u64,
    /// `experimental.proxyTimeout`: how long the upstream may take to
    /// answer, and to send each further part of its body (httpxy sets it as
    /// the upstream socket's idle timeout). `None`: no limit.
    pub timeout: Option<std::time::Duration>,
    /// The request deadline (`--request-timeout`) for receiving the
    /// client's body. It runs from the start of forwarding, whatever
    /// `timeout` says: a client that never finishes its body must not hold
    /// the connection (next start bounds it with Node's `requestTimeout`).
    /// `None`: no limit.
    pub body_deadline: Option<std::time::Duration>,
}

pub(crate) fn denied(message: &str) -> Response {
    dynamic::error_response(StatusCode::BAD_GATEWAY, "external-rewrite-denied", message)
}

/// The client's text for a destination the network policy refused. Fixed:
/// the reason (the origin refused, or the class of the address a host
/// resolved to, with the address) is for the operator's log only. Sent to
/// the client it would reveal internal addresses, and where a request
/// parameter picks the host, answer DNS questions about them (HTTP-08).
const POLICY_DENIED: &str = "the external rewrite destination is not allowed by the network policy";

/// A destination as the operator's log shows it: its origin only. The path
/// and query come from the client's request and can carry tokens (RT-07);
/// fetch denials and image fetches log origins the same way.
fn logged_origin(url: &url::Url) -> String {
    url.origin().ascii_serialization()
}

/// next start's answer when the proxy fails before a response: 500 with a
/// plain body and no content type.
fn proxy_error() -> Response {
    let mut response = (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response();
    response.headers_mut().remove(header::CONTENT_TYPE);
    response
}

/// Removes hop-by-hop headers and the ones the `Connection` header names.
fn strip_hop_by_hop(headers: &mut HeaderMap) {
    let named: Vec<HeaderName> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|name| HeaderName::from_bytes(name.trim().as_bytes()).ok())
        .collect();
    for name in named {
        headers.remove(name);
    }
    for name in HOP_BY_HOP {
        headers.remove(*name);
    }
}

fn request_headers(forward: &Forward<'_>, streamed: bool) -> HeaderMap {
    let mut headers = forward.headers.clone();
    strip_hop_by_hop(&mut headers);
    headers.remove(header::HOST);
    headers.remove(header::EXPECT);
    for name in crate::resolve::NEXT_INTERNAL_HEADERS {
        headers.remove(*name);
    }
    let internal: Vec<HeaderName> = headers
        .keys()
        .filter(|name| name.as_str().starts_with("x-nextrs-"))
        .cloned()
        .collect();
    for name in internal {
        headers.remove(name);
    }
    // A buffered body's length is computed when it is sent; a streamed one
    // keeps the client's declared length (or goes chunked without one).
    if !streamed {
        headers.remove(header::CONTENT_LENGTH);
    }
    // httpxy: a DELETE or OPTIONS without a body gets `Content-Length: 0`.
    if matches!(*forward.method, Method::DELETE | Method::OPTIONS)
        && !forward.headers.contains_key(header::CONTENT_LENGTH)
        && !forward.headers.contains_key(header::TRANSFER_ENCODING)
    {
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
    }
    // httpxy's `headers` option: `'x-forwarded-host': req.headers.host || ''`.
    headers.insert(
        HeaderName::from_static("x-forwarded-host"),
        forward
            .client_host
            .cloned()
            .unwrap_or_else(|| HeaderValue::from_static("")),
    );
    headers
}

/// Why a forwarded request body did not reach the upstream whole.
#[derive(Default)]
struct BodyFailure {
    over_limit: AtomicBool,
    timed_out: AtomicBool,
}

/// Reads a small body of known size whole, within `deadline`.
async fn read_whole(
    body: Body,
    max_body: u64,
    deadline: Option<std::time::Duration>,
) -> Result<Bytes, Box<Response>> {
    let read = axum::body::to_bytes(body, usize::try_from(max_body).unwrap_or(usize::MAX));
    let read = match deadline {
        Some(deadline) => match tokio::time::timeout(deadline, read).await {
            Ok(read) => read,
            Err(_) => return Err(Box::new(crate::resolve::body_read_timeout())),
        },
        None => read.await,
    };
    read.map_err(|_| Box::new(dynamic::too_large(max_body)))
}

/// Copies the client's body into a channel the network task reads, chunk by
/// chunk. Past `limit`, past `deadline` (measured from the call), or on a
/// client error it sends an error, so the upstream request is aborted rather
/// than ended early as if complete. The task ends then too.
fn pump(
    body: Body,
    limit: u64,
    deadline: Option<std::time::Duration>,
    failure: Arc<BodyFailure>,
) -> UpstreamBody {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(1);
    let deadline = deadline.map(|d| tokio::time::Instant::now() + d);
    tokio::spawn(async move {
        let mut stream = body.into_data_stream();
        let mut total: u64 = 0;
        loop {
            // The upstream request ended (answered, failed, or dropped with
            // the client's response): stop reading the client's body now
            // rather than at the deadline (HTTP-01c).
            let read = async {
                tokio::select! {
                    next = stream.next() => Some(next),
                    () = tx.closed() => None,
                }
            };
            let next = match deadline {
                Some(at) => match tokio::time::timeout_at(at, read).await {
                    Ok(next) => next,
                    Err(_) => {
                        failure.timed_out.store(true, Ordering::Release);
                        let _ = tx
                            .send(Err(std::io::Error::other(
                                "the request body did not arrive before the request deadline",
                            )))
                            .await;
                        return;
                    }
                },
                None => read.await,
            };
            let Some(next) = next else { return };
            let Some(chunk) = next else { return };
            let item = match chunk {
                Ok(chunk) => {
                    total += chunk.len() as u64;
                    if total > limit {
                        failure.over_limit.store(true, Ordering::Release);
                        Err(std::io::Error::other("request body over the limit"))
                    } else {
                        Ok(chunk)
                    }
                }
                Err(error) => Err(std::io::Error::other(error.to_string())),
            };
            let last = item.is_err();
            if tx.send(item).await.is_err() || last {
                return;
            }
        }
    });
    UpstreamBody::Stream(rx)
}

pub(crate) async fn forward(upstream: Option<Upstream>, forward: Forward<'_>) -> Response {
    let Some(upstream) = upstream else {
        return denied(
            "this build rewrites to another origin, and NextRS forwards external rewrites only to destinations its network policy allows (--net-allow)",
        );
    };
    // next start's `new URL()` throws for it and router-server answers
    // with its error response.
    // The destination is not logged: it is not a URL, and it can carry
    // the client's path and query.
    let Ok(url) = url::Url::parse(forward.url) else {
        tracing::warn!("invalid external rewrite destination");
        return crate::proxy_failed();
    };
    if let Err(denied_by) = upstream.check(&url) {
        tracing::warn!(
            origin = %logged_origin(&url),
            reason = %denied_by,
            "external rewrite refused by the network policy"
        );
        return denied(POLICY_DENIED);
    }
    if forward.headers.contains_key(header::UPGRADE) {
        return crate::unsupported(
            "external-rewrite-upgrade",
            "WebSocket upgrades through external rewrites are not supported by NextRS",
        );
    }
    if let Some(length) = forward
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        && length > forward.max_body
    {
        return dynamic::too_large(forward.max_body);
    }
    use http_body::Body as _;
    let method = forward.method.clone();
    let failure = Arc::new(BodyFailure::default());
    let empty = forward.body.is_end_stream();
    // A small body of known size (the proxy's buffered copy, or a short
    // upload) is read whole and sent with its length; anything else streams.
    let small = forward
        .body
        .size_hint()
        .exact()
        .is_some_and(|n| n <= 64 * 1024);
    let streamed = !empty && !small;
    let headers = request_headers(&forward, streamed);
    let max_body = forward.max_body;
    let body = if empty {
        UpstreamBody::Empty
    } else if small {
        // A short upload is read before the upstream is contacted, so
        // `timeout` does not cover it: the request deadline does.
        match read_whole(forward.body, max_body, forward.body_deadline).await {
            Ok(bytes) => UpstreamBody::Bytes(bytes),
            Err(response) => return *response,
        }
    } else {
        pump(
            forward.body,
            max_body,
            forward.body_deadline,
            failure.clone(),
        )
    };
    let request = UpstreamRequest {
        method,
        url,
        headers,
        body,
        decompress: false,
    };
    let timeout = forward.timeout;
    let sent = match timeout {
        Some(limit) => match tokio::time::timeout(limit, upstream.send(request)).await {
            Ok(sent) => sent,
            Err(_) => {
                // next start's proxy error handler: 500 Internal Server Error.
                tracing::warn!(
                    timeout_ms = limit.as_millis() as u64,
                    "external rewrite timed out (experimental.proxyTimeout)"
                );
                return proxy_error();
            }
        },
        None => upstream.send(request).await,
    };
    let response = match sent {
        Ok(response) => response,
        Err(error) if error.is_denied() => {
            // Here the reason can name the address the host resolved to.
            tracing::warn!(reason = %error, "external rewrite refused by the network policy");
            return denied(POLICY_DENIED);
        }
        Err(error) => {
            if failure.over_limit.load(Ordering::Acquire) {
                return dynamic::too_large(max_body);
            }
            if failure.timed_out.load(Ordering::Acquire) {
                return crate::resolve::body_read_timeout();
            }
            tracing::warn!(code = error.code(), %error, "external rewrite failed");
            return proxy_error();
        }
    };
    let mut headers = response.headers;
    strip_hop_by_hop(&mut headers);
    let chunks = response
        .body
        .map(|chunk| chunk.map_err(|error| std::io::Error::other(error.to_string())));
    // After the head, the same limit applies between parts of the body: an
    // upstream that goes quiet for longer ends the response (next start
    // destroys the proxied response then).
    let body = match timeout {
        Some(limit) => Body::from_stream(futures_util::stream::unfold(
            (Box::pin(chunks), false),
            move |(mut chunks, done)| async move {
                if done {
                    return None;
                }
                match tokio::time::timeout(limit, chunks.next()).await {
                    Ok(Some(item)) => Some((item, (chunks, false))),
                    Ok(None) => None,
                    Err(_) => {
                        tracing::warn!(
                            timeout_ms = limit.as_millis() as u64,
                            "external rewrite body timed out (experimental.proxyTimeout)"
                        );
                        Some((
                            Err(std::io::Error::other(
                                "the upstream went quiet past proxyTimeout",
                            )),
                            (chunks, true),
                        ))
                    }
                }
            },
        )),
        None => Body::from_stream(chunks),
    };
    let mut out = Response::new(body);
    *out.status_mut() = StatusCode::from_u16(response.status).unwrap_or(StatusCode::BAD_GATEWAY);
    *out.headers_mut() = headers;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Log lines written while `f` runs on this thread (every level).
    pub(crate) fn captured_logs(f: impl FnOnce()) -> String {
        #[derive(Clone, Default)]
        struct Sink(Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Sink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let sink = Sink::default();
        let writer = sink.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, f);
        let bytes = sink.0.lock().unwrap().clone();
        String::from_utf8(bytes).unwrap()
    }

    /// A destination refused by the network policy: the client gets a
    /// fixed text that names neither the address nor its class (HTTP-08),
    /// and the operator's log names the origin and the reason, never the
    /// path or query the client sent (RT-07).
    #[test]
    fn a_refused_destination_reveals_no_address_and_logs_no_query() {
        let config = nextrs_runtime::NetworkConfig {
            policy: nextrs_runtime::NetworkPolicy {
                allow: vec!["http://10.1.2.3".parse().unwrap()],
                allow_addrs: Vec::new(),
            },
            ..nextrs_runtime::NetworkConfig::default()
        };
        let upstream = Upstream::standalone(&config).unwrap();
        let headers = HeaderMap::new();
        let mut response = None;
        let logs = captured_logs(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            response = Some(runtime.block_on(forward(
                Some(upstream.clone()),
                Forward {
                    url: "http://10.1.2.3/reset/s3cr3t-path?token=s3cr3t-query",
                    method: &Method::GET,
                    headers: &headers,
                    client_host: None,
                    body: Body::empty(),
                    max_body: 1024,
                    timeout: None,
                    body_deadline: None,
                },
            )));
        });
        let response = response.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(
            response.headers()["x-nextrs-error"],
            "external-rewrite-denied"
        );
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let body = runtime
            .block_on(axum::body::to_bytes(response.into_body(), 4096))
            .unwrap();
        let body = String::from_utf8_lossy(&body);
        assert!(body.contains(POLICY_DENIED), "{body}");
        for leaked in ["10.1.2.3", "private", "s3cr3t"] {
            assert!(!body.contains(leaked), "the client sees {leaked:?}: {body}");
        }
        assert!(logs.contains("origin=http://10.1.2.3"), "{logs}");
        assert!(logs.contains("private"), "the reason is logged: {logs}");
        assert!(!logs.contains("s3cr3t"), "path or query logged: {logs}");
        drop(upstream);
    }

    #[test]
    fn hop_by_hop_and_connection_named_headers_are_removed() {
        let mut headers = HeaderMap::new();
        for (name, value) in [
            ("connection", "keep-alive, x-secret-hop"),
            ("keep-alive", "timeout=5"),
            ("x-secret-hop", "1"),
            ("te", "trailers"),
            ("transfer-encoding", "chunked"),
            ("upgrade", "h2c"),
            ("proxy-authorization", "Basic eA=="),
            ("cookie", "a=1"),
            ("authorization", "Bearer t"),
        ] {
            headers.append(
                HeaderName::from_static(name),
                HeaderValue::from_static(value),
            );
        }
        strip_hop_by_hop(&mut headers);
        let left: Vec<&str> = headers.keys().map(HeaderName::as_str).collect();
        assert_eq!(left, ["cookie", "authorization"]);
    }

    #[test]
    fn internal_headers_never_go_upstream_and_forwarded_host_is_the_clients() {
        let mut headers = HeaderMap::new();
        for (name, value) in [
            ("host", "app.example"),
            ("x-middleware-set-cookie", "session=1"),
            ("x-matched-path", "/x"),
            ("x-nextrs-trace", "1"),
            ("x-forwarded-host", "spoofed.example"),
            ("content-length", "4"),
            ("expect", "100-continue"),
            ("accept", "*/*"),
        ] {
            headers.append(
                HeaderName::from_static(name),
                HeaderValue::from_static(value),
            );
        }
        let host = HeaderValue::from_static("app.example");
        let forward = Forward {
            url: "http://upstream.example/x",
            method: &Method::POST,
            headers: &headers,
            client_host: Some(&host),
            body: Body::empty(),
            max_body: 10,
            timeout: None,
            body_deadline: None,
        };
        let out = request_headers(&forward, false);
        let mut names: Vec<&str> = out.keys().map(HeaderName::as_str).collect();
        names.sort_unstable();
        assert_eq!(names, ["accept", "x-forwarded-host"]);
        assert_eq!(out["x-forwarded-host"], "app.example");
        let streamed = request_headers(&forward, true);
        assert_eq!(streamed["content-length"], "4");
    }

    /// A client body that sends one part and then nothing.
    fn stalled_body() -> Body {
        let first = futures_util::stream::once(async {
            Ok::<_, std::io::Error>(Bytes::from_static(b"part"))
        });
        Body::from_stream(first.chain(futures_util::stream::pending()))
    }

    // A short upload was read whole before proxyTimeout applied,
    // with no deadline at all.
    #[tokio::test(start_paused = true)]
    async fn a_stalled_small_body_ends_at_the_request_deadline() {
        let deadline = std::time::Duration::from_secs(60);
        let started = tokio::time::Instant::now();
        let response = read_whole(stalled_body(), 1024, Some(deadline))
            .await
            .expect_err("a stalled body must not be read whole");
        assert!(started.elapsed() >= deadline);
        assert_eq!(response.status(), StatusCode::REQUEST_TIMEOUT);
        assert_eq!(response.headers()["x-nextrs-error"], "request-body-timeout");
        assert_eq!(response.headers()[header::CONNECTION], "close");

        let whole = read_whole(Body::from("complete"), 1024, Some(deadline))
            .await
            .unwrap();
        assert_eq!(&whole[..], b"complete");
        let too_large = read_whole(Body::from("complete"), 4, Some(deadline))
            .await
            .expect_err("over the limit");
        assert_eq!(too_large.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    // A streamed upload had no deadline when proxyTimeout is null.
    #[tokio::test(start_paused = true)]
    async fn a_stalled_streamed_body_is_aborted_at_the_request_deadline() {
        let deadline = std::time::Duration::from_secs(60);
        let failure = Arc::new(BodyFailure::default());
        let UpstreamBody::Stream(mut rx) =
            pump(stalled_body(), 1024, Some(deadline), failure.clone())
        else {
            panic!("pump streams");
        };
        assert_eq!(&rx.recv().await.unwrap().unwrap()[..], b"part");
        let started = tokio::time::Instant::now();
        let error = rx.recv().await.unwrap().expect_err("aborted, not ended");
        assert!(started.elapsed() <= deadline);
        assert!(error.to_string().contains("request deadline"), "{error}");
        assert!(failure.timed_out.load(Ordering::Acquire));
        assert!(rx.recv().await.is_none(), "the pump task ends");

        // Without a deadline a complete stream still goes through whole.
        let failure = Arc::new(BodyFailure::default());
        let UpstreamBody::Stream(mut rx) = pump(Body::from("all"), 1024, None, failure.clone())
        else {
            panic!("pump streams");
        };
        assert_eq!(&rx.recv().await.unwrap().unwrap()[..], b"all");
        assert!(rx.recv().await.is_none());
        assert!(!failure.timed_out.load(Ordering::Acquire));
    }
}
