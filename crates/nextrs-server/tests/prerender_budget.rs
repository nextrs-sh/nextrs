//! RE-5.1A: with a native buffer budget, file-backed prerendered bodies
//! (`--prerender-cache`) larger than the budget's whole-read limit, and
//! larger than the whole budget, are hashed and streamed from their files
//! in reserved chunks, never read whole, and answer exactly as the default
//! server does: status, every header and the bytes (decoded, for gzip:
//! a streamed body is compressed frame by frame), for HTML, RSC payloads,
//! segment prefetches, Pages Router pages and the 404 page, for GET, HEAD,
//! conditional requests and gzip clients. Reservations are all given back
//! (completion, cancellation, failure), concurrent oversized responses
//! stay inside the budget, a full cache gives its room to other responses,
//! and a file changed after startup, or truncated while it streams, is
//! never served as other bytes.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use nextrs_server::{NativeBufferBudget, PrerenderStore, ServerOptions};
use tower::ServiceExt;

const MIB: u64 = 1024 * 1024;

fn snapshot(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/data")
        .join(name)
}

const SNAPSHOTS: &[&str] = &[
    "next-16.4.3-default",
    "next-16.4.3-adapter",
    "next-16.4.6-deployment-id",
    "next-16.4.6-pages-optimized-dynamic",
    "next-16.4.6-static-params",
];

fn tempdir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nextrs-re51a-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

/// Every prerendered body file of a build (HTML, RSC, segments, Pages
/// Router pages, the 404 page), once each.
fn prerender_files(dir: &Path) -> Vec<PathBuf> {
    let info = nextrs_adapter::inspect(dir).unwrap();
    let mut files = Vec::new();
    for p in &info.prerenders {
        files.extend(p.html.iter().map(|s| s.file.clone()));
        files.extend(p.rsc.iter().map(|s| s.file.clone()));
        files.extend(p.segments.iter().map(|(_, s)| s.file.clone()));
    }
    files.sort();
    files.dedup();
    files
}

/// Appends `extra` bytes of mixed one- to four-byte UTF-8 (so sequences
/// straddle chunk boundaries) to `file`.
fn enlarge(file: &Path, extra: usize) {
    use std::io::Write;
    let unit = "<!-- é € 𝄞 padding -->\n".as_bytes();
    let mut out = std::fs::OpenOptions::new().append(true).open(file).unwrap();
    let mut written = 0;
    while written < extra {
        out.write_all(unit).unwrap();
        written += unit.len();
    }
}

/// A copy of `name` whose prerendered bodies are all above a 1 MiB
/// budget's 256 KiB whole-read limit, a third of them above the whole
/// budget.
fn oversized(name: &str, tag: &str) -> PathBuf {
    let dir = tempdir(&format!("{tag}-{name}"));
    copy_dir(&snapshot(name), &dir);
    for (i, file) in prerender_files(&dir).iter().enumerate() {
        enlarge(file, if i % 3 == 0 { 3 << 20 } else { 300 << 10 });
    }
    dir
}

async fn app(
    dir: &Path,
    store: Option<Arc<PrerenderStore>>,
    budget: Option<Arc<NativeBufferBudget>>,
) -> Router {
    let info = nextrs_adapter::inspect(dir).unwrap();
    nextrs_server::app(
        &info,
        &ServerOptions {
            allow_unsupported: true,
            prerender_store: store,
            native_buffer_budget: budget,
            ..ServerOptions::default()
        },
    )
    .await
    .unwrap()
}

#[derive(PartialEq)]
struct Answer {
    status: StatusCode,
    headers: Vec<(String, Vec<u8>)>,
    /// Decoded, if the response is gzip.
    body: Vec<u8>,
}

/// Status, headers and the body's length and digest (not the body).
impl std::fmt::Debug for Answer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use sha2::Digest;
        let headers: Vec<_> = self
            .headers
            .iter()
            .map(|(n, v)| format!("{n}: {}", String::from_utf8_lossy(v)))
            .collect();
        let digest = sha2::Sha256::digest(&self.body);
        write!(
            f,
            "{} {headers:?} body {} bytes sha256 {:x}",
            self.status,
            self.body.len(),
            digest
        )
    }
}

fn gunzip(bytes: &[u8]) -> Vec<u8> {
    use std::io::Read;
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(bytes)
        .read_to_end(&mut out)
        .unwrap();
    out
}

async fn ask(app: &Router, method: &Method, uri: &str, headers: &[(String, String)]) -> Answer {
    let mut builder = Request::builder().method(method.clone()).uri(uri);
    for (name, value) in headers {
        builder = builder.header(name, value);
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let mut headers: Vec<_> = parts
        .headers
        .iter()
        .map(|(n, v)| (n.as_str().to_owned(), v.as_bytes().to_vec()))
        .collect();
    headers.sort();
    // Frame by frame, each copied and dropped as hyper drops what it has
    // written: a consumer that kept every chunk (as `to_bytes` does) would
    // hold a streamed body whole and run out of budget, by design.
    let mut body = body;
    let mut raw = Vec::new();
    while let Some(frame) =
        std::future::poll_fn(|cx| http_body::Body::poll_frame(std::pin::Pin::new(&mut body), cx))
            .await
    {
        if let Ok(data) = frame.unwrap().into_data() {
            raw.extend_from_slice(&data);
        }
    }
    let gzip = headers
        .iter()
        .any(|(n, v)| n == "content-encoding" && v == b"gzip");
    Answer {
        status: parts.status,
        headers,
        body: if gzip { gunzip(&raw) } else { raw },
    }
}

type Ask = (Method, String, Vec<(String, String)>);

fn requests(dir: &Path) -> Vec<Ask> {
    let info = nextrs_adapter::inspect(dir).unwrap();
    let h = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
            .collect()
    };
    let mut out = Vec::new();
    for prerender in &info.prerenders {
        let path = prerender.pathname.clone();
        for method in [Method::GET, Method::HEAD] {
            out.push((method, path.clone(), h(&[])));
        }
        out.push((Method::GET, path.clone(), h(&[("accept-encoding", "gzip")])));
        out.push((Method::GET, path.clone(), h(&[("rsc", "1")])));
        out.push((
            Method::GET,
            path.clone(),
            h(&[("rsc", "1"), ("accept-encoding", "gzip")]),
        ));
        for (segment, _) in &prerender.segments {
            out.push((
                Method::GET,
                path.clone(),
                h(&[
                    ("rsc", "1"),
                    ("next-router-prefetch", "1"),
                    ("next-router-segment-prefetch", segment),
                ]),
            ));
        }
    }
    out.push((Method::GET, "/no-such-page".into(), h(&[])));
    out.push((Method::HEAD, "/no-such-page".into(), h(&[])));
    out
}

/// Asks, following one redirect to the `_rsc` URL Next's router
/// validation sends RSC requests to.
async fn exchange(
    app: &Router,
    method: &Method,
    uri: &str,
    headers: &[(String, String)],
) -> Vec<Answer> {
    let first = ask(app, method, uri, headers).await;
    let location = first
        .headers
        .iter()
        .find(|(n, _)| n == "location")
        .map(|(_, v)| String::from_utf8_lossy(v).into_owned())
        .filter(|l| l.starts_with('/') && l.contains("_rsc"));
    let mut answers = vec![first];
    if let Some(location) = location {
        answers.push(ask(app, method, &location, headers).await);
    }
    answers
}

/// The answers without a gzip response's Content-Length.
fn unframed(answers: &[Answer]) -> Vec<Answer> {
    answers
        .iter()
        .map(|a| {
            let gzip = a
                .headers
                .iter()
                .any(|(n, v)| n == "content-encoding" && v == b"gzip");
            Answer {
                status: a.status,
                headers: a
                    .headers
                    .iter()
                    .filter(|(n, _)| !(gzip && n == "content-length"))
                    .cloned()
                    .collect(),
                body: a.body.clone(),
            }
        })
        .collect()
}

fn metric(text: &str, name: &str) -> u64 {
    text.lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix(' ')?.trim().parse().ok())
        .unwrap_or_else(|| panic!("{name} not in metrics"))
}

/// Reservations are given back as the last bytes are dropped; a chunk
/// read still in flight on the blocking pool gives its own back when it
/// finishes.
async fn settles(budget: &NativeBufferBudget) {
    for _ in 0..200 {
        if budget.reserved_bytes() == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{} bytes still reserved", budget.reserved_bytes());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oversized_file_backed_prerenders_answer_exactly_as_resident_ones() {
    let mut compared = 0;
    let mut streamed = 0;
    for name in SNAPSHOTS {
        let dir = oversized(name, "parity");
        let eager = app(&dir, None, None).await;
        // The default server with a budget: resident bodies, unchanged.
        let eager_budget = NativeBufferBudget::new(MIB, Duration::from_secs(5));
        let eager_budgeted = app(&dir, None, Some(eager_budget.clone())).await;
        let mut lazy = Vec::new();
        for capacity in [0, 64 * MIB] {
            let budget = NativeBufferBudget::new(MIB, Duration::from_secs(5));
            let store = PrerenderStore::new(capacity);
            lazy.push((
                app(&dir, Some(store.clone()), Some(budget.clone())).await,
                store,
                budget,
            ));
        }
        for (method, uri, headers) in requests(&dir) {
            let expected = exchange(&eager, &method, &uri, &headers).await;
            assert_eq!(
                exchange(&eager_budgeted, &method, &uri, &headers).await,
                expected,
                "{name} {method} {uri} {headers:?}: eager with a budget"
            );
            let etag = expected[expected.len() - 1]
                .headers
                .iter()
                .find(|(n, _)| n == "etag")
                .map(|(_, v)| String::from_utf8_lossy(v).into_owned());
            for (i, (app, _, budget)) in lazy.iter().enumerate() {
                for round in ["cold", "warm"] {
                    let actual = exchange(app, &method, &uri, &headers).await;
                    // Below a 16 MiB budget, a streamed body the compression
                    // cache could hold (up to 4 MiB) is gzip-compressed frame
                    // by frame, without Content-Length (chunked), where the
                    // default server sends its cached gzip copy with one. The
                    // decoded bytes and every other header are the same.
                    assert_eq!(
                        unframed(&actual),
                        unframed(&expected),
                        "{name} {method} {uri} {headers:?}: store {i} ({round})"
                    );
                    compared += 1;
                }
                if let Some(etag) = &etag {
                    let mut conditional = headers.clone();
                    conditional.push(("if-none-match".into(), etag.clone()));
                    let actual = exchange(app, &method, &uri, &conditional).await;
                    let expected = exchange(&eager, &method, &uri, &conditional).await;
                    assert_eq!(actual, expected, "{name} {method} {uri}: If-None-Match");
                    compared += 1;
                }
                settles(budget).await;
            }
        }
        for (_, store, budget) in &lazy {
            let text = store.to_prometheus();
            streamed += metric(&text, "nextrs_prerender_streams_total");
            assert_eq!(
                store.cached_entries(),
                0,
                "{name}: bodies above the whole-read limit are not kept"
            );
            assert_eq!(budget.reserved_bytes(), 0);
            let budget_text = budget.to_prometheus();
            assert!(
                metric(&budget_text, "nextrs_native_buffer_peak_bytes") <= MIB,
                "{name}: within the budget"
            );
        }
        settles(&eager_budget).await;
        let _ = std::fs::remove_dir_all(&dir);
    }
    println!("{compared} comparisons, {streamed} streamed bodies");
    assert!(streamed > 50, "the oversized copies stream their bodies");
}

/// Concurrent oversized HTML and RSC responses read slowly, some
/// abandoned part way: the budget is never exceeded, every completed body
/// is exact (or the response is a 503 at its start), and every
/// reservation is given back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_slow_and_cancelled_oversized_responses_stay_in_the_budget() {
    let dir = oversized("next-16.4.3-default", "concurrent");
    let eager = app(&dir, None, None).await;
    let budget = NativeBufferBudget::new(MIB, Duration::from_secs(10));
    let store = PrerenderStore::new(0);
    let lazy = app(&dir, Some(store.clone()), Some(budget.clone())).await;
    let html = ask(&eager, &Method::GET, "/", &[]).await;
    let rsc_headers = vec![("rsc".to_owned(), "1".to_owned())];
    let rsc_answers = exchange(&eager, &Method::GET, "/", &rsc_headers).await;
    let rsc_uri = rsc_answers[0]
        .headers
        .iter()
        .find(|(n, _)| n == "location")
        .map(|(_, v)| String::from_utf8_lossy(v).into_owned())
        .unwrap_or_else(|| "/".into());
    let rsc = rsc_answers.last().unwrap();
    assert!(html.body.len() as u64 > 256 * 1024);
    assert!(rsc.body.len() as u64 > 256 * 1024, "{rsc_answers:?}");
    let peak = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut tasks = Vec::new();
    for i in 0..24 {
        let (lazy, budget, peak) = (lazy.clone(), budget.clone(), peak.clone());
        let (uri, headers, expected) = if i % 2 == 0 {
            ("/".to_owned(), Vec::new(), html.body.clone())
        } else {
            (rsc_uri.clone(), rsc_headers.clone(), rsc.body.clone())
        };
        tasks.push(tokio::spawn(async move {
            let mut builder = Request::builder().uri(&uri);
            for (n, v) in &headers {
                builder = builder.header(n, v);
            }
            let response = lazy
                .oneshot(builder.body(Body::empty()).unwrap())
                .await
                .unwrap();
            if response.status() == StatusCode::SERVICE_UNAVAILABLE {
                return "refused";
            }
            assert_eq!(response.status(), StatusCode::OK);
            let mut body = response.into_body();
            let mut got = Vec::new();
            let mut frames = 0;
            while let Some(frame) = std::future::poll_fn(|cx| {
                http_body::Body::poll_frame(std::pin::Pin::new(&mut body), cx)
            })
            .await
            {
                got.extend_from_slice(&frame.unwrap().into_data().unwrap());
                frames += 1;
                peak.fetch_max(
                    budget.reserved_bytes(),
                    std::sync::atomic::Ordering::Relaxed,
                );
                // A slow reader.
                tokio::time::sleep(Duration::from_millis(2)).await;
                // Every third one hangs up part way.
                if i % 3 == 0 && frames == 3 {
                    return "cancelled";
                }
            }
            assert!(
                got == expected,
                "request {i}: {} bytes, expected {}",
                got.len(),
                expected.len()
            );
            "complete"
        }));
    }
    let mut outcomes = std::collections::BTreeMap::new();
    for task in tasks {
        *outcomes.entry(task.await.unwrap()).or_insert(0) += 1;
    }
    println!(
        "{outcomes:?}, peak {} bytes",
        peak.load(std::sync::atomic::Ordering::Relaxed)
    );
    assert!(
        outcomes.get("complete").copied().unwrap_or(0) >= 8,
        "{outcomes:?}"
    );
    assert!(peak.load(std::sync::atomic::Ordering::Relaxed) <= MIB);
    settles(&budget).await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// A cache holding the whole budget does not keep an uncached page from
/// its response: the budget takes the room back from the cache.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_prerender_cache_does_not_stall_uncached_pages() {
    let name = "next-16.4.6-static-params";
    let dir = tempdir("cache-full");
    copy_dir(&snapshot(name), &dir);
    // 200 KiB bodies: read whole (under 256 KiB) and kept.
    let files = prerender_files(&dir);
    for file in &files {
        let len = std::fs::metadata(file).unwrap().len() as usize;
        enlarge(file, (200 << 10) - len.min(200 << 10));
    }
    let budget = NativeBufferBudget::new(MIB, Duration::from_millis(200));
    let store = PrerenderStore::new(64 * MIB);
    let lazy = app(&dir, Some(store.clone()), Some(budget.clone())).await;
    let eager = app(&dir, None, None).await;
    let mut ok = 0;
    for _ in 0..2 {
        for (method, uri, headers) in requests(&dir) {
            let expected = exchange(&eager, &method, &uri, &headers).await;
            let actual = exchange(&lazy, &method, &uri, &headers).await;
            assert_eq!(actual, expected, "{method} {uri} {headers:?}");
            ok += 1;
        }
    }
    assert!(files.len() > 6, "more bodies than the budget holds");
    let text = budget.to_prometheus();
    assert!(metric(&text, "nextrs_native_buffer_reclaimed_bytes_total") > 0);
    assert!(metric(&store.to_prometheus(), "nextrs_prerender_cache_shed_total") > 0);
    assert!(store.cached_bytes() <= MIB);
    println!("{ok} answers, {} files", files.len());
    drop(lazy);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_streamed_prerender_changed_or_truncated_is_never_served_as_other_bytes() {
    let dir = oversized("next-16.4.3-default", "changed");
    let index = dir.join(".next/server/app/index.html");
    enlarge(&index, 2 << 20);
    let original = std::fs::read(&index).unwrap();
    assert!(
        original.len() as u64 > MIB,
        "streamed, above the whole budget"
    );

    // Replaced (same length) after startup: refused before any byte.
    let budget = NativeBufferBudget::new(MIB, Duration::from_secs(5));
    let lazy = app(&dir, Some(PrerenderStore::new(0)), Some(budget.clone())).await;
    let other = dir.join("replacement");
    std::fs::write(&other, vec![b'x'; original.len()]).unwrap();
    std::fs::rename(&other, &index).unwrap();
    let refused = ask(&lazy, &Method::GET, "/", &[]).await;
    assert_eq!(refused.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(!refused.body.windows(3).any(|w| w == b"xxx"));
    settles(&budget).await;

    // Truncated while it streams: the body fails, after the original
    // bytes only.
    std::fs::write(&index, &original).unwrap();
    let budget = NativeBufferBudget::new(MIB, Duration::from_secs(5));
    let lazy = app(&dir, Some(PrerenderStore::new(0)), Some(budget.clone())).await;
    let response = lazy
        .clone()
        .oneshot(Request::get("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let mut got = Vec::new();
    let first =
        std::future::poll_fn(|cx| http_body::Body::poll_frame(std::pin::Pin::new(&mut body), cx))
            .await
            .unwrap()
            .unwrap();
    got.extend_from_slice(&first.into_data().unwrap());
    std::fs::OpenOptions::new()
        .write(true)
        .open(&index)
        .unwrap()
        .set_len(200 * 1024)
        .unwrap();
    let mut failed = false;
    while let Some(frame) =
        std::future::poll_fn(|cx| http_body::Body::poll_frame(std::pin::Pin::new(&mut body), cx))
            .await
    {
        match frame {
            Ok(frame) => got.extend_from_slice(&frame.into_data().unwrap()),
            Err(_) => {
                failed = true;
                break;
            }
        }
    }
    assert!(failed, "a truncated stream fails its body");
    assert!(got.len() < original.len());
    assert!(got[..] == original[..got.len()], "only the original bytes");
    drop(body);
    settles(&budget).await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// At a 16 MiB budget and above, the whole-read limit is the compression
/// cache's 4 MiB entry limit: the bodies that stream are those the default
/// server compresses per request too, so gzip answers are the same with
/// their framing (no Content-Length on either).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn at_a_16_mib_budget_streamed_answers_match_with_their_framing() {
    let name = "next-16.4.3-default";
    let dir = tempdir(&format!("framing-{name}"));
    copy_dir(&snapshot(name), &dir);
    for (i, file) in prerender_files(&dir).iter().enumerate() {
        enlarge(file, if i % 2 == 0 { 5 << 20 } else { 64 << 10 });
    }
    let eager = app(&dir, None, None).await;
    let budget = NativeBufferBudget::new(16 * MIB, Duration::from_secs(5));
    let store = PrerenderStore::new(64 * MIB);
    let lazy = app(&dir, Some(store.clone()), Some(budget.clone())).await;
    let mut compared = 0;
    for (method, uri, headers) in requests(&dir) {
        let expected = exchange(&eager, &method, &uri, &headers).await;
        for _ in 0..2 {
            assert_eq!(
                exchange(&lazy, &method, &uri, &headers).await,
                expected,
                "{method} {uri} {headers:?}"
            );
            compared += 1;
        }
    }
    assert!(metric(&store.to_prometheus(), "nextrs_prerender_streams_total") > 0);
    assert!(store.cached_entries() > 0, "the 64 KiB bodies are kept");
    // The kept bodies hold their reservations until the cache goes.
    assert!(budget.reserved_bytes() >= store.cached_bytes());
    drop(lazy);
    drop(store);
    settles(&budget).await;
    println!("{compared} comparisons");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Over a real listener: a slow reader of a streamed page, eight fast
/// readers of other streamed pages and a client that hangs up mid-body.
/// Every completed body is exact, the budget is never exceeded, and every
/// reservation is given back (hyper's backpressure holds the slow one to
/// what its socket takes).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn over_a_real_listener_slow_fast_and_departing_clients() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = oversized("next-16.4.3-default", "listener");
    let eager = app(&dir, None, None).await;
    let budget = NativeBufferBudget::new(MIB, Duration::from_secs(10));
    let store = PrerenderStore::new(8 * MIB);
    let lazy = app(&dir, Some(store.clone()), Some(budget.clone())).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(nextrs_server::serve(
        listener,
        lazy,
        nextrs_server::ServeOptions::default(),
        async {
            let _ = stopped.await;
        },
    ));
    let pages = ["/", "/_global-error", "/_not-found"];
    let mut expected = Vec::new();
    for page in pages {
        expected.push(ask(&eager, &Method::GET, page, &[]).await);
    }
    assert!(expected.iter().all(|a| a.body.len() as u64 > 256 * 1024));
    async fn get(
        addr: std::net::SocketAddr,
        path: &str,
        delay: Option<Duration>,
        stop_after: Option<usize>,
    ) -> Option<(u16, Vec<u8>)> {
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(
                format!("GET {path} HTTP/1.1\r\nhost: x\r\nconnection: close\r\n\r\n").as_bytes(),
            )
            .await
            .unwrap();
        let mut raw = Vec::new();
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            let n = stream.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
            if stop_after.is_some_and(|limit| raw.len() >= limit) {
                return None;
            }
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            }
        }
        let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&raw[..split]).into_owned();
        Some((head[9..12].parse().unwrap(), raw[split + 4..].to_vec()))
    }
    let peak = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let watcher = {
        let (budget, peak) = (budget.clone(), peak.clone());
        tokio::spawn(async move {
            for _ in 0..400 {
                peak.fetch_max(
                    budget.reserved_bytes(),
                    std::sync::atomic::Ordering::Relaxed,
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
    };
    let slow = tokio::spawn(get(addr, "/", Some(Duration::from_millis(3)), None));
    let gone = tokio::spawn(get(addr, "/_global-error", None, Some(300 * 1024)));
    let fast: Vec<_> = (0..8)
        .map(|i| tokio::spawn(get(addr, pages[i % 3], None, None)))
        .collect();
    for (i, task) in fast.into_iter().enumerate() {
        let (status, body) = task.await.unwrap().unwrap();
        assert_eq!(status, expected[i % 3].status.as_u16());
        assert!(body == expected[i % 3].body, "fast reader {i}: exact bytes");
    }
    assert!(gone.await.unwrap().is_none());
    let (status, body) = slow.await.unwrap().unwrap();
    assert_eq!(status, 200);
    assert!(body == expected[0].body, "the slow reader: exact bytes");
    watcher.await.unwrap();
    let peak = peak.load(std::sync::atomic::Ordering::Relaxed);
    println!("peak reservation {peak} of {MIB}");
    assert!(peak <= MIB);
    settles(&budget).await;
    let _ = stop.send(());
    let _ = server.await;
    let _ = std::fs::remove_dir_all(&dir);
}
