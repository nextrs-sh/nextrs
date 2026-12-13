//! HTTP behaviour against snapshots of real Next.js 16.4.3 builds. Expected
//! values marked "next start" were recorded from `next start` serving the
//! same build (tests/compat/compare.mjs records the comparison).

use std::path::{Path, PathBuf};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, Response, StatusCode};
use nextrs_server::{ServerOptions, StartError};
use tower::ServiceExt;

fn snapshot(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/data")
        .join(name)
}

async fn app_for(name: &str) -> Router {
    let info = nextrs_adapter::inspect(&snapshot(name)).unwrap();
    nextrs_server::app(&info, &ServerOptions::default())
        .await
        .unwrap()
}

async fn send(app: &Router, request: Request<Body>) -> (Response<Body>, Vec<u8>) {
    let response = app.clone().oneshot(request).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, usize::MAX).await.unwrap().to_vec();
    (Response::from_parts(parts, Body::empty()), bytes)
}

async fn get(app: &Router, uri: &str) -> (Response<Body>, Vec<u8>) {
    send(app, Request::get(uri).body(Body::empty()).unwrap()).await
}

fn header<'a>(response: &'a Response<Body>, name: &str) -> Option<&'a str> {
    response.headers().get(name).and_then(|v| v.to_str().ok())
}

fn read(name: &str, rel: &str) -> Vec<u8> {
    std::fs::read(snapshot(name).join(".next").join(rel)).unwrap()
}

#[tokio::test]
async fn serves_prerendered_html_like_next_start() {
    let app = app_for("next-16.4.3-default").await;
    let (response, body) = get(&app, "/").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body, read("next-16.4.3-default", "server/app/index.html"));
    // next start, default build: ETag "i77w8p2mwj4lr", Content-Length 5967.
    assert_eq!(header(&response, "etag"), Some("\"i77w8p2mwj4lr\""));
    assert_eq!(header(&response, "content-length"), Some("5967"));
    assert_eq!(
        header(&response, "content-type"),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(
        header(&response, "cache-control"),
        Some("s-maxage=31536000")
    );
    assert_eq!(header(&response, "x-nextjs-cache"), Some("HIT"));
    assert_eq!(header(&response, "x-nextjs-stale-time"), Some("300"));
    assert_eq!(header(&response, "x-powered-by"), Some("Next.js"));
    assert_eq!(
        header(&response, "vary"),
        // next start's compression middleware adds Accept-Encoding to
        // every compressible response, compressed or not.
        Some(
            "rsc, next-router-state-tree, next-router-prefetch, next-router-segment-prefetch, \
             Accept-Encoding"
        )
    );
    assert_eq!(
        header(&response, "x-next-cache-tags"),
        None,
        "internal header leaked"
    );
}

#[tokio::test]
async fn adapter_layout_serves_the_same_way() {
    let app = app_for("next-16.4.3-adapter").await;
    let (response, body) = get(&app, "/").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body.len(), 5967);
    // next start, adapter build: ETag "y33y3w3rco4lr".
    assert_eq!(header(&response, "etag"), Some("\"y33y3w3rco4lr\""));
}

#[tokio::test]
async fn head_and_conditional_requests() {
    let app = app_for("next-16.4.3-default").await;
    let (response, body) = send(&app, Request::head("/").body(Body::empty()).unwrap()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(body.is_empty());
    assert_eq!(header(&response, "content-length"), Some("5967"));

    let request = Request::get("/")
        .header("if-none-match", "\"i77w8p2mwj4lr\"")
        .body(Body::empty())
        .unwrap();
    let (response, body) = send(&app, request).await;
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    assert!(body.is_empty());
    assert_eq!(header(&response, "content-type"), None);
}

#[tokio::test]
async fn serves_static_chunks_with_immutable_caching() {
    let app = app_for("next-16.4.3-default").await;
    let (response, body) = get(&app, "/_next/static/chunks/turbopack-3-ry682tkyiqk.js").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body,
        read(
            "next-16.4.3-default",
            "static/chunks/turbopack-3-ry682tkyiqk.js"
        )
    );
    assert_eq!(
        header(&response, "content-type"),
        Some("application/javascript; charset=UTF-8")
    );
    assert_eq!(
        header(&response, "cache-control"),
        Some("public, max-age=31536000, immutable")
    );
    let etag = header(&response, "etag").unwrap().to_owned();
    assert!(etag.starts_with("W/\"272e-"), "{etag}");

    let request = Request::get("/_next/static/chunks/turbopack-3-ry682tkyiqk.js")
        .header("if-none-match", etag)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        send(&app, request).await.0.status(),
        StatusCode::NOT_MODIFIED
    );

    let (response, _) = get(&app, "/_next/static/chunks/missing.js").await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn never_serves_files_outside_static() {
    let app = app_for("next-16.4.3-default").await;
    let secrets = [
        read("next-16.4.3-default", "prerender-manifest.json"),
        read("next-16.4.3-default", "BUILD_ID"),
        read("next-16.4.3-default", "required-server-files.json"),
    ];
    for uri in [
        "/_next/static/../../BUILD_ID",
        "/_next/static/%2e%2e/%2e%2e/prerender-manifest.json",
        "/_next/static/..%2f..%2fprerender-manifest.json",
        "/_next/static/chunks/..%5c..%5c..%5cBUILD_ID",
        "/_next/static/%2E%2E/required-server-files.json",
        "/_next/prerender-manifest.json",
        "/prerender-manifest.json",
        "/.next/BUILD_ID",
        "/_next/static/chunks/%00",
    ] {
        let (response, body) = get(&app, uri).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{uri}");
        assert!(!secrets.contains(&body), "{uri} leaked a build file");
    }
}

#[tokio::test]
async fn trailing_slash_redirect_matches_next_start() {
    let app = app_for("next-16.4.3-default").await;
    let (response, body) = get(&app, "/books/42/?x=1").await;
    assert_eq!(response.status(), StatusCode::PERMANENT_REDIRECT);
    assert_eq!(header(&response, "location"), Some("/books/42?x=1"));
    assert_eq!(header(&response, "refresh"), Some("0;url=/books/42?x=1"));
    assert_eq!(body, b"/books/42?x=1");
}

#[tokio::test]
async fn rsc_requests_use_cache_busting_redirects() {
    let app = app_for("next-16.4.3-default").await;
    let rsc = |uri: &str| {
        Request::get(uri)
            .header("rsc", "1")
            .body(Body::empty())
            .unwrap()
    };

    let (response, body) = send(&app, rsc("/")).await;
    assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(header(&response, "location"), Some("/?_rsc"));
    assert!(body.is_empty());

    let (response, body) = send(&app, rsc("/?_rsc")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header(&response, "content-type"), Some("text/x-component"));
    assert_eq!(body, read("next-16.4.3-default", "server/app/index.rsc"));
    assert_eq!(header(&response, "etag"), None);

    let segment = |uri: &str| {
        Request::get(uri)
            .header("rsc", "1")
            .header("next-router-prefetch", "1")
            .header("next-router-segment-prefetch", "/_tree")
            .body(Body::empty())
            .unwrap()
    };
    // next start redirected `/?a=1` to `/?a=1&_rsc=_i_aeImnuN6u1u1r`.
    let (response, _) = send(&app, segment("/?a=1")).await;
    assert_eq!(
        header(&response, "location"),
        Some("/?a=1&_rsc=_i_aeImnuN6u1u1r")
    );
    let (response, body) = send(&app, segment("/?a=1&_rsc=_i_aeImnuN6u1u1r")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body,
        read(
            "next-16.4.3-default",
            "server/app/index.segments/_tree.segment.rsc"
        )
    );
    assert_eq!(header(&response, "x-nextjs-postponed"), Some("2"));
    assert_eq!(header(&response, "x-nextjs-stale-time"), None);
}

/// next start (16.4.6) answers a segment prefetch for a segment the
/// prerender does not hold from its cache entry: `404`, an empty body,
/// `x-nextjs-postponed: 2`, the prerender's cache headers. It reads the
/// segment header only for a prefetch (`next-router-prefetch: 1`);
/// without one the full payload is served.
#[tokio::test]
async fn segment_prefetch_miss_and_header_without_prefetch() {
    let app = app_for("next-16.4.3-default").await;
    let rsc = |uri: &str, prefetch: Option<&str>, segment: &str| {
        let mut request = Request::get(uri)
            .header("rsc", "1")
            .header("next-router-segment-prefetch", segment);
        if let Some(prefetch) = prefetch {
            request = request.header("next-router-prefetch", prefetch);
        }
        request.body(Body::empty()).unwrap()
    };
    // `_rsc` values: SHA-256 of "<prefetch>,<segment>,0,0" (Next's
    // computeCacheBustingSearchParam), as next start accepted them.
    let (response, body) = send(
        &app,
        rsc("/?_rsc=GshxjgiPh2BpzSlU", Some("1"), "/nope/__PAGE__"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(body.is_empty());
    assert_eq!(header(&response, "x-nextjs-postponed"), Some("2"));
    assert_eq!(header(&response, "x-nextjs-cache"), Some("HIT"));
    assert_eq!(header(&response, "x-nextjs-prerender"), Some("1"));
    assert_eq!(header(&response, "x-nextjs-stale-time"), None);
    assert_eq!(
        header(&response, "cache-control"),
        Some("s-maxage=31536000")
    );
    assert_eq!(header(&response, "content-type"), None);
    assert_eq!(header(&response, "x-nextrs-unsupported"), None);
    assert!(header(&response, "vary").is_some_and(|v| v.contains("next-router-segment-prefetch")));

    // HEAD: the same answer.
    let mut head = rsc("/?_rsc=GshxjgiPh2BpzSlU", Some("1"), "/nope/__PAGE__");
    *head.method_mut() = axum::http::Method::HEAD;
    let (response, body) = send(&app, head).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(body.is_empty());

    // The segment header without the prefetch header, and with a runtime
    // prefetch (`2`): the full payload, as for any RSC request.
    for (query, prefetch) in [("iuNaqqh-PRzW4-pr", None), ("5ldwF3vHDDak2D00", Some("2"))] {
        let (response, body) =
            send(&app, rsc(&format!("/?_rsc={query}"), prefetch, "/_tree")).await;
        assert_eq!(response.status(), StatusCode::OK, "prefetch {prefetch:?}");
        assert_eq!(body, read("next-16.4.3-default", "server/app/index.rsc"));
        assert_eq!(header(&response, "x-nextjs-postponed"), None);
    }
}

#[tokio::test]
async fn dynamic_routes_are_refused_explicitly() {
    let app = app_for("next-16.4.3-default").await;
    for uri in [
        "/dynamic",
        "/books/42",
        "/api/health",
        "/request-info",
        "/dynamic/",
    ] {
        let (response, body) = get(&app, uri).await;
        if uri.ends_with('/') {
            assert_eq!(response.status(), StatusCode::PERMANENT_REDIRECT);
            continue;
        }
        assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED, "{uri}");
        assert_eq!(
            header(&response, "x-nextrs-unsupported"),
            Some("javascript-required")
        );
        assert_eq!(header(&response, "cache-control"), Some("no-store"));
        assert!(
            String::from_utf8(body)
                .unwrap()
                .contains("requires JavaScript")
        );
    }
    // A dynamic RSC request must not fall back to anything static either.
    let request = Request::get("/dynamic?_rsc")
        .header("rsc", "1")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        send(&app, request).await.0.status(),
        StatusCode::NOT_IMPLEMENTED
    );
}

#[tokio::test]
async fn unknown_paths_get_the_prerendered_not_found_page() {
    let app = app_for("next-16.4.3-default").await;
    let (response, body) = get(&app, "/does-not-exist").await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        body,
        read("next-16.4.3-default", "server/app/_not-found.html")
    );
    assert_eq!(
        header(&response, "cache-control"),
        Some("private, no-cache, no-store, max-age=0, must-revalidate")
    );
    // next start: ETag "ehms0u4scp5me" for this build's not-found page.
    assert_eq!(header(&response, "etag"), Some("\"ehms0u4scp5me\""));
    // The framework route itself is not directly routable as a page.
    let (response, _) = get(&app, "/_not-found").await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn non_get_methods() {
    let app = app_for("next-16.4.3-default").await;
    let (response, _) = send(&app, Request::post("/").body(Body::empty()).unwrap()).await;
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(header(&response, "allow"), Some("GET, HEAD"));

    let action = Request::post("/")
        .header("next-action", "abc")
        .body(Body::empty())
        .unwrap();
    let (response, _) = send(&app, action).await;
    assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
    assert_eq!(
        header(&response, "x-nextrs-unsupported"),
        Some("server-actions")
    );

    let (response, _) = send(
        &app,
        Request::post("/api/health").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
}

/// The snapshot has no images-manifest.json (it predates it being kept):
/// without an image config the endpoint renders the 404 page. The
/// optimizer itself is tested in tests/image.rs.
#[tokio::test]
async fn image_endpoint_without_config_is_not_found() {
    let app = app_for("next-16.4.3-default").await;
    let (response, _) = get(&app, "/_next/image?url=%2Fa.png&w=64&q=75").await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(header(&response, "x-nextrs-unsupported"), None);
}

#[tokio::test]
async fn refuses_to_start_on_unsupported_features() {
    let dir = std::env::temp_dir().join(format!("nextrs-server-mw-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    copy_dir(&snapshot("next-16.4.3-default"), &dir);
    let manifest = dir.join(".next/server/middleware-manifest.json");
    std::fs::write(
        &manifest,
        r#"{"version":3,"middleware":{"/":{"files":[],"name":"middleware","page":"/"}},"sortedMiddleware":["/"],"functions":{}}"#,
    )
    .unwrap();
    let info = nextrs_adapter::inspect(&dir).unwrap();
    match nextrs_server::app(&info, &ServerOptions::default()).await {
        Err(StartError::Unsupported(diagnostics)) => {
            assert!(diagnostics.iter().any(|d| d.code == "middleware"));
        }
        Err(other) => panic!("unexpected error {other}"),
        Ok(_) => panic!("server started although middleware cannot run"),
    }
    // RT-08: --allow-unsupported alone does not skip edge middleware (it
    // would serve every request without the middleware's checks).
    let allowed = ServerOptions {
        allow_unsupported: true,
        ..ServerOptions::default()
    };
    match nextrs_server::app(&info, &allowed).await {
        Err(StartError::MiddlewareSkipped(diagnostics)) => {
            assert!(diagnostics.iter().all(|d| d.code == "middleware"));
        }
        Err(other) => panic!("unexpected error {other}"),
        Ok(_) => panic!("middleware skipped without --skip-middleware"),
    }
    let acknowledged = ServerOptions {
        allow_unsupported: true,
        skip_middleware: true,
        ..ServerOptions::default()
    };
    assert!(nextrs_server::app(&info, &acknowledged).await.is_ok());
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// Phase 3B, vercel/next.js `examples/api-routes-rest` (v16.4.6): a dynamic
/// Pages Router page without data functions is optimized to one
/// `pages/user/[id].html`. next start serves it for every id (GET 200,
/// byte-identical; HEAD 200; POST/PUT 405); NextRS answered 501.
#[tokio::test]
async fn serves_an_optimized_dynamic_pages_page_for_every_path() {
    let app = app_for("next-16.4.6-pages-optimized-dynamic").await;
    let html = read(
        "next-16.4.6-pages-optimized-dynamic",
        "server/pages/user/[id].html",
    );
    for uri in ["/user/2", "/user/abc"] {
        let (response, body) = get(&app, uri).await;
        assert_eq!(response.status(), StatusCode::OK, "{uri}");
        assert_eq!(body, html, "{uri}");
        let (response, _) = send(&app, Request::head(uri).body(Body::empty()).unwrap()).await;
        assert_eq!(response.status(), StatusCode::OK, "HEAD {uri}");
        for method in ["POST", "PUT"] {
            let request = Request::builder()
                .method(method)
                .uri(uri)
                .body(Body::empty())
                .unwrap();
            let (response, _) = send(&app, request).await;
            assert_eq!(
                response.status(),
                StatusCode::METHOD_NOT_ALLOWED,
                "{method} {uri}"
            );
        }
    }
}

/// Phase 3B, vercel/next.js `examples/blog-starter` (v16.4.6): next start
/// serves a `generateStaticParams` prerender (`/posts/[slug]`) from its
/// cache for any method (200), and answers other methods on a static
/// route's prerender (`/`) with 405. NextRS answered 405 for both.
#[tokio::test]
async fn serves_a_static_params_prerender_for_any_method() {
    let app = app_for("next-16.4.6-static-params").await;
    let html = read(
        "next-16.4.6-static-params",
        "server/app/posts/hello-world.html",
    );
    for method in ["GET", "POST", "PUT", "DELETE"] {
        let request = Request::builder()
            .method(method)
            .uri("/posts/hello-world")
            .body(Body::empty())
            .unwrap();
        let (response, body) = send(&app, request).await;
        assert_eq!(response.status(), StatusCode::OK, "{method}");
        assert_eq!(body, html, "{method}");
    }
    for method in ["POST", "PUT", "DELETE"] {
        let request = Request::builder()
            .method(method)
            .uri("/")
            .body(Body::empty())
            .unwrap();
        let (response, _) = send(&app, request).await;
        assert_eq!(
            response.status(),
            StatusCode::METHOD_NOT_ALLOWED,
            "{method} /"
        );
    }
}

/// An edge-runtime route answers 501 naming the edge runtime, not the
/// "--js-runtime embedded-v8" advice (it does not help: NextRS does not run
/// the edge runtime). Status and x-nextrs-unsupported are unchanged.
#[tokio::test]
async fn an_edge_route_501_names_the_edge_runtime() {
    let mut info = nextrs_adapter::inspect(&snapshot("next-16.4.3-default")).unwrap();
    let route = info
        .routes
        .iter_mut()
        .find(|r| r.page == "/api/health")
        .expect("the snapshot has /api/health");
    route.runtime = nextrs_adapter::Runtime::Edge;
    let app = nextrs_server::app(
        &info,
        &ServerOptions {
            allow_unsupported: true,
            ..ServerOptions::default()
        },
    )
    .await
    .unwrap();
    let (response, body) = get(&app, "/api/health").await;
    assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
    assert_eq!(
        header(&response, "x-nextrs-unsupported"),
        Some("javascript-required")
    );
    let body = String::from_utf8(body).unwrap();
    assert!(body.contains("edge runtime"), "{body}");
    assert!(!body.contains("--js-runtime"), "{body}");
    assert!(body.contains("export const runtime = 'edge'"), "{body}");
    // Other routes keep the executor advice.
    let (response, body) = get(&app, "/dynamic").await;
    assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
    assert!(
        String::from_utf8(body)
            .unwrap()
            .contains("--js-runtime embedded-v8")
    );
}

/// Files from `public/` get the Content-Type `send` (next start) gives
/// them, and next.config `headers()` override the headers send sets only
/// when absent (Content-Type, Cache-Control, ETag, Last-Modified,
/// Accept-Ranges), conditional requests included; other configured headers
/// are added as before.
#[tokio::test]
async fn public_files_follow_send_types_and_configured_overrides() {
    let dir = std::env::temp_dir().join(format!("nextrs-server-public-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    copy_dir(&snapshot("next-16.4.3-default"), &dir);
    std::fs::create_dir_all(dir.join("public/.well-known")).unwrap();
    for name in [
        "doc.pdf",
        "site.webmanifest",
        "clip.mp4",
        "data.csv",
        "font.woff2",
    ] {
        std::fs::write(dir.join("public").join(name), b"0123456789").unwrap();
    }
    std::fs::write(
        dir.join("public/.well-known/apple-app-site-association"),
        br#"{"applinks":{}}"#,
    )
    .unwrap();
    let mut info = nextrs_adapter::inspect(&dir).unwrap();
    let rule = |source: &str, headers: &[(&str, &str)]| nextrs_adapter::RuleSpec {
        source: source.into(),
        regex: format!("^{}(?:/)?$", source.replace('/', "\\/").replace('.', "\\.")),
        destination: None,
        status: None,
        headers: headers
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect(),
        has: vec![],
        missing: vec![],
        internal: false,
    };
    info.routing.headers.extend([
        // The documented apple-app-site-association recipe.
        rule(
            "/.well-known/apple-app-site-association",
            &[("Content-Type", "application/json"), ("x-extra", "kept")],
        ),
        rule(
            "/font.woff2",
            &[("Cache-Control", "public, max-age=31536000, immutable")],
        ),
        rule(
            "/site.webmanifest",
            &[("ETag", "\"custom\""), ("Accept-Ranges", "none")],
        ),
    ]);
    let app = nextrs_server::app(&info, &ServerOptions::default())
        .await
        .unwrap();
    for (path, expected) in [
        ("/doc.pdf", "application/pdf"),
        ("/clip.mp4", "video/mp4"),
        ("/data.csv", "text/csv; charset=UTF-8"),
        ("/site.webmanifest", "application/manifest+json"),
    ] {
        let (response, _) = get(&app, path).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(header(&response, "content-type"), Some(expected), "{path}");
    }
    let (response, body) = get(&app, "/.well-known/apple-app-site-association").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header(&response, "content-type"), Some("application/json"));
    assert_eq!(header(&response, "x-extra"), Some("kept"));
    assert_eq!(body, br#"{"applinks":{}}"#);
    let (response, _) = get(&app, "/font.woff2").await;
    assert_eq!(
        header(&response, "cache-control"),
        Some("public, max-age=31536000, immutable")
    );
    assert_eq!(header(&response, "content-type"), Some("font/woff2"));
    // An overridden ETag is the one conditional requests are checked
    // against, as send checks res.getHeader("ETag").
    let (response, _) = get(&app, "/site.webmanifest").await;
    assert_eq!(header(&response, "etag"), Some("\"custom\""));
    assert_eq!(header(&response, "accept-ranges"), Some("none"));
    let (response, _) = send(
        &app,
        Request::get("/site.webmanifest")
            .header("if-none-match", "\"custom\"")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    // Without a rule, the defaults stay.
    let (response, _) = get(&app, "/doc.pdf").await;
    assert_eq!(
        header(&response, "cache-control"),
        Some("public, max-age=0")
    );
    assert!(header(&response, "etag").is_some_and(|e| e.starts_with("W/\"")));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A Pages Router API route with `export const config = { runtime: "edge" }`
/// is an edge function in middleware-manifest.json, keyed by its page, and
/// its pages-manifest entry is an edge chunk. It was taken for a Node.js
/// route: with embedded V8 the chunk was loaded as a handler and the route
/// answered 500, and doctor did not list it among the edge routes. It now
/// answers the edge 501 like an App Router edge route (#80).
#[tokio::test]
async fn a_pages_edge_api_route_is_an_edge_route() {
    let dir = std::env::temp_dir().join(format!("nextrs-pages-edge-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    copy_dir(&snapshot("next-16.4.6-pages-optimized-dynamic"), &dir);
    let manifest = dir.join(".next/server/middleware-manifest.json");
    let mut json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    // As next build 16.4.6 writes it for pages/api/users.ts with
    // `config = { runtime: "edge" }` (files and env shortened).
    json["functions"]["/api/users"] = serde_json::json!({
        "files": [],
        "name": "pages/api/users",
        "page": "/api/users",
        "matchers": [{ "regexp": "^/api/users(?:/)?$", "originalSource": "/api/users" }],
        "wasm": [],
        "assets": [],
        "env": {}
    });
    // An App Router edge function spelled like a Pages page is the App
    // route's, not the page's (Next keys both routers in one map).
    json["functions"]["/api/user/[id]"] = serde_json::json!({
        "files": [],
        "name": "app/api/user/[id]",
        "page": "/api/user/[id]",
        "matchers": [],
        "wasm": [],
        "assets": [],
        "env": {}
    });
    std::fs::write(&manifest, serde_json::to_vec(&json).unwrap()).unwrap();

    let info = nextrs_adapter::inspect(&dir).unwrap();
    let runtime = |page: &str| {
        info.routes
            .iter()
            .find(|r| r.page == page)
            .unwrap_or_else(|| panic!("{page} is a route"))
            .runtime
    };
    assert_eq!(runtime("/api/users"), nextrs_adapter::Runtime::Edge);
    assert_eq!(runtime("/api/user/[id]"), nextrs_adapter::Runtime::Nodejs);
    assert!(
        info.diagnostics.iter().any(|d| d.code == "edge-runtime"),
        "{:?}",
        info.diagnostics
    );

    let app = nextrs_server::app(
        &info,
        &ServerOptions {
            allow_unsupported: true,
            ..ServerOptions::default()
        },
    )
    .await
    .unwrap();
    let (response, body) = get(&app, "/api/users").await;
    assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
    assert_eq!(
        header(&response, "x-nextrs-unsupported"),
        Some("javascript-required")
    );
    let body = String::from_utf8(body).unwrap();
    assert!(body.contains("edge runtime"), "{body}");
    assert!(!body.contains("--js-runtime"), "{body}");
    // The Pages Router's declaration, not the App Router's (#80).
    assert!(body.contains("export const config"), "{body}");
    assert!(!body.contains("export const runtime"), "{body}");
    // The Node.js API route keeps the executor advice.
    let (response, body) = get(&app, "/api/user/1").await;
    assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
    assert!(
        String::from_utf8(body)
            .unwrap()
            .contains("--js-runtime embedded-v8")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// next start (Node's parser) answers 400 to a request target with raw
// non-ASCII bytes; NextRS routed it. Percent-encoded, the same path is
// routed as before.
#[tokio::test]
async fn raw_non_ascii_request_targets_are_refused_as_node_does() {
    let app = app_for("next-16.4.3-default").await;
    for target in ["/\u{663}", "/s\u{17f}cret", "/?q=\u{e9}"] {
        let uri = axum::http::Uri::try_from(target.as_bytes()).expect("http accepts UTF-8 targets");
        let (response, _) = send(&app, Request::get(uri).body(Body::empty()).unwrap()).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{target}");
        assert_eq!(
            header(&response, "x-nextrs-error"),
            Some("invalid-request-target")
        );
        assert_eq!(header(&response, "connection"), Some("close"));
    }
    let (response, _) = get(&app, "/%D9%A3").await;
    assert_ne!(response.status(), StatusCode::BAD_REQUEST);
    let (response, _) = get(&app, "/").await;
    assert_eq!(response.status(), StatusCode::OK);
}
