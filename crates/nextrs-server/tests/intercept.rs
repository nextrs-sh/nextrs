//! Interception routes without an executor: a Next.js 16.4.6 build of
//! fixtures/next-intercept (snapshot in tests/data/next-16.4.6-intercept).
//! Next writes one routes-manifest `beforeFiles` rewrite per intercepting
//! route, conditioned on the `Next-URL` header the client router sends on
//! a soft navigation, for example
//!
//! ```text
//! /photo/:nxtPid -> /(.)photo/:nxtPid   has next-url ~ /.*
//! /team/:nxtImember -> /team/(.):nxtImember   has next-url ~ /team(?:/.*)?
//! ```
//!
//! The destination's marker is an unnamed group (`(.)`) Next fills in
//! before compiling, and a marker before a parameter is compiled from its
//! normalized form. base-server then makes every App Router response for a
//! path one of those sources matches (or for an intercepting route itself)
//! vary on `Next-URL`. Expected values marked "next start" were recorded
//! from next start 16.4.6 serving the same build.

use std::path::{Path, PathBuf};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, Response, StatusCode, header};
use nextrs_server::ServerOptions;
use tower::ServiceExt;

const BASE_VARY: &str =
    "rsc, next-router-state-tree, next-router-prefetch, next-router-segment-prefetch";
const INTERCEPTED_VARY: &str =
    "rsc, next-router-state-tree, next-router-prefetch, next-router-segment-prefetch, next-url";

fn snapshot() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/data/next-16.4.6-intercept")
}

/// No executor: the fixture's dynamic routes and Server Action answer 501;
/// these tests read routing and the prerendered responses only.
async fn app() -> Router {
    let info = nextrs_adapter::inspect(&snapshot()).unwrap();
    let options = ServerOptions {
        allow_unsupported: true,
        ..ServerOptions::default()
    };
    nextrs_server::app(&info, &options).await.unwrap()
}

async fn get(app: &Router, uri: &str, headers: &[(&str, &str)]) -> (Response<Body>, String) {
    let mut builder = Request::builder().uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, usize::MAX).await.unwrap();
    (
        Response::from_parts(parts, Body::empty()),
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

/// An RSC request, first sent without its `_rsc` cache-busting parameter
/// and then to the URL the 307 names (the hash covers Next-URL).
async fn rsc(app: &Router, path: &str, headers: &[(&str, &str)]) -> (Response<Body>, String) {
    let mut all = vec![("rsc", "1")];
    all.extend_from_slice(headers);
    let (redirect, _) = get(app, path, &all).await;
    assert_eq!(redirect.status(), StatusCode::TEMPORARY_REDIRECT, "{path}");
    let location = redirect.headers()[header::LOCATION]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(location.contains("_rsc"), "{location}");
    get(app, &location, &all).await
}

/// `Vary` without the `Accept-Encoding` compression adds.
fn vary(response: &Response<Body>) -> String {
    response
        .headers()
        .get(header::VARY)
        .map(|v| v.to_str().unwrap())
        .unwrap_or_default()
        .split(", ")
        .filter(|token| !token.eq_ignore_ascii_case("accept-encoding"))
        .collect::<Vec<_>>()
        .join(", ")
}

#[tokio::test]
async fn soft_navigation_serves_the_intercepting_routes_prerender() {
    let app = app().await;
    // next start: the (.)photo/1 prerender, the modal, varying on Next-URL.
    let (response, body) = rsc(&app, "/photo/1", &[("next-url", "/")]).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(vary(&response), INTERCEPTED_VARY);
    assert!(body.contains("photo-modal"), "{body}");
    assert!(!body.contains("photo-page"));
    assert_eq!(response.headers()["x-nextjs-cache"], "HIT");
    // From another page: the root (.) rewrite is listed first and matches
    // every Next-URL (`/.*`), as in next start.
    let (response, body) = rsc(&app, "/photo/2", &[("next-url", "/shop/cat")]).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(body.contains("photo-modal"), "{body}");
}

#[tokio::test]
async fn hard_navigation_serves_the_page_and_varies_on_next_url() {
    let app = app().await;
    for (path, headers) in [
        ("/photo/1", &[][..]),
        // An RSC request whose Next-URL matches no intercepting route.
        ("/photo/1", &[("rsc", "1"), ("next-url", "not-a-path")][..]),
    ] {
        let (response, body) = if headers.is_empty() {
            get(&app, path, headers).await
        } else {
            rsc(&app, path, &headers[1..]).await
        };
        assert_eq!(response.status(), StatusCode::OK, "{path} {headers:?}");
        // next start: a path an interception rewrite's source matches
        // varies on Next-URL even when it was not intercepted.
        assert_eq!(vary(&response), INTERCEPTED_VARY, "{path} {headers:?}");
        assert!(body.contains("photo-page"), "{body}");
        assert!(!body.contains("photo-modal"), "{body}");
    }
}

#[tokio::test]
async fn paths_no_rewrite_matches_do_not_vary_on_next_url() {
    let app = app().await;
    let (response, _) = get(&app, "/shop/cat", &[]).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(vary(&response), BASE_VARY);
    let (response, _) = rsc(&app, "/deep/nested", &[("next-url", "/")]).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(vary(&response), BASE_VARY);
}

/// The destination `/team/(.):nxtImember` has a marker before a parameter.
/// Its route is dynamic, so without an executor it answers 501, naming the
/// intercepting route it was routed to (before the fix, compiling the
/// destination failed and the request ended in a 500).
#[tokio::test]
async fn a_marker_before_a_parameter_routes_to_the_intercepting_route() {
    let app = app().await;
    let (response, body) = get(&app, "/team/alice", &[("rsc", "1"), ("next-url", "/team")]).await;
    assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
    assert_eq!(
        response.headers()["x-nextrs-unsupported"],
        "javascript-required"
    );
    assert!(body.contains("/team/(.)[member]"), "{body}");
    // Without Next-URL: the member page itself.
    let (response, body) = get(&app, "/team/alice", &[("rsc", "1")]).await;
    assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
    assert!(
        body.contains("/team/[member]") && !body.contains("(.)"),
        "{body}"
    );
}

/// The intercepting route's own prerendered path, requested directly
/// (next start serves it, 200).
#[tokio::test]
async fn the_intercepting_routes_own_path() {
    let app = app().await;
    let (response, body) = get(&app, "/(.)photo/1", &[]).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(vary(&response), INTERCEPTED_VARY);
    assert!(body.contains("photo-modal"));
}
