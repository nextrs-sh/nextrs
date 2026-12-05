//! Next.js fetching its own server. Two Server Action paths do it, with
//! `fetch(url, { next: { internal: 1 } })` to the request's own origin:
//!
//! * a fetch action that calls `redirect()` fetches the target's RSC
//!   payload, so the browser gets it in the action response;
//! * an action whose module is not in the requested page's worker is
//!   forwarded (re-POSTed) to a page that has it.
//!
//! next start answers these over loopback. NextRS hands them to the HTTP
//! layer in-process (`InternalDispatch`, installed by the server), so the
//! application gets no network access for it. A request goes the normal
//! way (routing, admission, limits, deadlines). Only URLs with Next's
//! internal marker take this path, and only for `http://localhost` (the
//! origin Next builds `initURL` from when it runs behind an adapter), the
//! server's own origin (`__NEXT_PRIVATE_ORIGIN`, set from the listening
//! address as next start sets it) or the request's `initURL` origin,
//! and a process-wide semaphore bounds how many run at once, so a
//! route that fetches itself recursively fails instead of growing.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, RwLock};

use bytes::Bytes;
use futures_util::stream::BoxStream;
use tokio::sync::{Semaphore, mpsc, oneshot};

use crate::net::{BodyItem, FetchError, FetchHead, FetchTask, OutBody};

/// Internal requests in flight across the process.
pub const MAX_INTERNAL_REQUESTS: usize = 64;

/// A request to the application itself, as Next.js sent it.
pub struct InternalRequest {
    pub method: String,
    /// Path and query of the target URL.
    pub path_and_query: String,
    pub headers: Vec<(String, String)>,
    pub body: InternalBody,
    /// next-server's `revalidate()` (on-demand revalidation by a Pages
    /// Router API route, `res.revalidate`): the request goes straight to
    /// the page, without routing (no proxy, no rewrites), as next start
    /// hands it to its page handler. Only the runtime sets it.
    pub revalidation: bool,
}

pub enum InternalBody {
    Empty,
    Bytes(Bytes),
    /// Chunks written by JavaScript as it reads the upload.
    Stream(InternalUpload),
}

/// A request body JavaScript streams to an in-process request (a forwarded
/// Server Action re-POSTs the client's body this way). As for an outbound
/// upload, a body JavaScript abandoned (the fetch aborted, or its source
/// failed: the client went away mid-upload) ends with an error, never as
/// if complete, so the handler that reads it fails instead of acting on a
/// truncated request.
pub struct InternalUpload {
    upload: crate::net::Upload,
    failed: bool,
}

impl InternalUpload {
    /// The next chunk; `None` once JavaScript ended the body; one error if
    /// it abandoned it (then `None`).
    pub async fn next(&mut self) -> Option<std::io::Result<Bytes>> {
        if self.failed {
            return None;
        }
        match self.upload.next().await {
            Ok(Some(chunk)) => Some(Ok(chunk)),
            Ok(None) => None,
            Err(abandoned) => {
                self.failed = true;
                Some(Err(std::io::Error::other(abandoned)))
            }
        }
    }
}

pub struct InternalResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: BoxStream<'static, Result<Bytes, String>>,
}

/// Serves internal requests; implemented by the HTTP layer.
pub trait InternalDispatch: Send + Sync + 'static {
    fn dispatch(
        &self,
        request: InternalRequest,
    ) -> Pin<Box<dyn Future<Output = InternalResponse> + Send + 'static>>;

    /// Whether `url` is the server's own origin (the origin of the
    /// `initURL` it gives requests), besides `http://localhost`.
    fn serves(&self, url: &url::Url) -> bool {
        let _ = url;
        false
    }
}

struct Installed {
    dispatch: Arc<dyn InternalDispatch>,
    runtime: tokio::runtime::Handle,
    permits: Arc<Semaphore>,
}

/// Shared by the pool and every isolate; empty until the server installs
/// a dispatcher. The second field is the server's own origin as
/// JavaScript sees it (`process.env.__NEXT_PRIVATE_ORIGIN`), if set.
#[derive(Clone, Default)]
pub(crate) struct InternalRoute(Arc<RwLock<Option<Arc<Installed>>>>, Option<url::Origin>);

impl InternalRoute {
    /// A route that also serves `private_origin` (the value of
    /// `__NEXT_PRIVATE_ORIGIN`; ignored unless it is an HTTP(S) origin).
    pub fn new(private_origin: Option<&str>) -> Self {
        let origin = private_origin
            .and_then(|value| url::Url::parse(value).ok())
            .filter(|url| matches!(url.scheme(), "http" | "https"))
            .map(|url| url.origin());
        Self(Arc::default(), origin)
    }

    /// Installs the dispatcher (replacing an earlier one); its futures run
    /// on the calling runtime.
    pub fn install(&self, dispatch: Arc<dyn InternalDispatch>) {
        let installed = Arc::new(Installed {
            dispatch,
            runtime: tokio::runtime::Handle::current(),
            permits: Arc::new(Semaphore::new(MAX_INTERNAL_REQUESTS)),
        });
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = Some(installed);
    }

    /// Internal-request permits held now.
    pub fn in_flight(&self) -> usize {
        let installed = self.0.read().unwrap_or_else(|e| e.into_inner()).clone();
        installed.map_or(0, |i| MAX_INTERNAL_REQUESTS - i.permits.available_permits())
    }

    /// Whether `url` is one Next.js addresses its own server with:
    /// `http://localhost`, `__NEXT_PRIVATE_ORIGIN`, or the server's own
    /// origin.
    pub fn handles(&self, url: &url::Url) -> bool {
        if url.scheme() == "http" && url.host_str() == Some("localhost") && url.port().is_none() {
            return true;
        }
        if self
            .1
            .as_ref()
            .is_some_and(|origin| *origin == url.origin())
        {
            return true;
        }
        let installed = self.0.read().unwrap_or_else(|e| e.into_inner()).clone();
        installed.is_some_and(|installed| installed.dispatch.serves(url))
    }

    pub fn start(
        &self,
        method: String,
        url: &url::Url,
        headers: Vec<(String, String)>,
        body: OutBody,
    ) -> Result<FetchTask, FetchError> {
        let installed = self.0.read().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(installed) = installed else {
            return Err(FetchError::Invalid(
                "internal requests are not available in this process".into(),
            ));
        };
        let Ok(permit) = installed.permits.clone().try_acquire_owned() else {
            return Err(FetchError::Network(format!(
                "more than {MAX_INTERNAL_REQUESTS} internal requests in flight"
            )));
        };
        let path_and_query = match url.query() {
            Some(query) => format!("{}?{query}", url.path()),
            None => url.path().to_owned(),
        };
        let request = InternalRequest {
            method,
            path_and_query,
            revalidation: false,
            headers,
            body: match body {
                OutBody::None => InternalBody::Empty,
                OutBody::Bytes(bytes) => InternalBody::Bytes(bytes),
                // Served in-process by the HTTP layer; an abandoned upload
                // still fails the request's body (`InternalUpload`).
                OutBody::Stream(upload) => InternalBody::Stream(InternalUpload {
                    upload,
                    failed: false,
                }),
            },
        };
        let (head_tx, head) = oneshot::channel();
        let (body_tx, body) = mpsc::channel(1);
        let href = url.to_string();
        let dispatch = installed.dispatch.clone();
        // Shared with the slots the nested render takes (RE-5.1B): an
        // abandoned fetch (this task aborted) gives the permit back only
        // once its render has released its slot too.
        let permit = Arc::new(permit);
        let task = installed.runtime.spawn(async move {
            let _permit = permit.clone();
            let response = crate::admission::nested(Some(permit), dispatch.dispatch(request)).await;
            let head = FetchHead {
                status: response.status,
                status_text: String::new(),
                headers: response.headers,
                url: href,
                redirected: false,
            };
            if head_tx.send(Ok(head)).is_err() {
                return;
            }
            let mut stream = response.body;
            use futures_util::StreamExt;
            while let Some(item) = stream.next().await {
                let item = match item {
                    Ok(chunk) => BodyItem::Chunk(chunk),
                    Err(error) => {
                        let _ = body_tx
                            .send(BodyItem::Error(FetchError::Network(error)))
                            .await;
                        return;
                    }
                };
                if body_tx.send(item).await.is_err() {
                    return;
                }
            }
            let _ = body_tx.send(BodyItem::End).await;
        });
        Ok(FetchTask {
            head,
            body,
            abort: task.abort_handle(),
        })
    }

    /// next-server's `revalidate({ urlPath, headers })`: a GET of `path`
    /// with `headers` (Next's `x-prerender-revalidate` among them) straight
    /// to its page. Returns the status and the `x-nextjs-cache` header,
    /// which the caller judges as next-server does.
    pub async fn revalidate(
        &self,
        path_and_query: String,
        headers: Vec<(String, String)>,
    ) -> Result<(u16, Option<String>), String> {
        let installed = self.0.read().unwrap_or_else(|e| e.into_inner()).clone();
        let installed = installed
            .ok_or_else(|| "internal requests are not available in this process".to_owned())?;
        let permit = installed.permits.clone().try_acquire_owned().map_err(|_| {
            format!("more than {MAX_INTERNAL_REQUESTS} internal requests in flight")
        })?;
        let request = InternalRequest {
            method: "GET".to_owned(),
            path_and_query,
            headers,
            body: InternalBody::Empty,
            revalidation: true,
        };
        let dispatch = installed.dispatch.clone();
        installed
            .runtime
            .spawn(async move {
                // Held while the body drains too, as a fetch's is (review L3).
                let permit = Arc::new(permit);
                let _permit = permit.clone();
                let response =
                    crate::admission::nested(Some(permit), dispatch.dispatch(request)).await;
                let cache = response
                    .headers
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case("x-nextjs-cache"))
                    .map(|(_, value)| value.clone());
                // The body is generated (and stored) as it is read.
                let mut body = response.body;
                use futures_util::StreamExt;
                while let Some(item) = body.next().await {
                    if item.is_err() {
                        break;
                    }
                }
                (response.status, cache)
            })
            .await
            .map_err(|error| error.to_string())
    }
}
