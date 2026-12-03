//! The `_rsc` cache-busting redirect for an RSC request to a path the proxy
//! rewrites goes to the path the client requested, with its query, and
//! never to the rewrite's internal destination. This is a deliberate
//! divergence from `next start` 16.4.x, which redirects to the rewritten
//! path (its render worker records the rewritten URL as `initURL`, against
//! its own comment that the redirect "remains public-facing"), disclosing
//! the rewrite destination. See docs/compatibility.md. Needs the fixture
//! build:
//!
//!   (cd fixtures/next-proxy && npm ci && npx next build)
//!   cargo test -p nextrs-server --test rsc_public_redirect -- --ignored

use std::path::{Path, PathBuf};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use nextrs_runtime::{Executor, ExecutorConfig};
use nextrs_server::ServerOptions;
use tower::ServiceExt;

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/next-proxy")
}

async fn app() -> Router {
    let info = nextrs_adapter::inspect(&fixture()).expect("fixture is built");
    let executor = Executor::start(ExecutorConfig::new(
        info.project_dir.clone(),
        info.dist_dir.clone(),
    ))
    .expect("executor starts");
    nextrs_server::app(
        &info,
        &ServerOptions {
            executor: Some(executor),
            ..ServerOptions::default()
        },
    )
    .await
    .expect("app builds")
}

struct Reply {
    status: u16,
    location: String,
    content_type: String,
    body: String,
}

async fn rsc(app: &Router, uri: &str, tree: Option<&str>) -> Reply {
    let mut request = Request::get(uri)
        .header("host", "localhost")
        .header("rsc", "1");
    if let Some(tree) = tree {
        request = request.header("next-router-state-tree", tree);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .map(|v| v.to_str().unwrap().to_owned())
            .unwrap_or_default()
    };
    let (status, location, content_type) = (
        response.status().as_u16(),
        header("location"),
        header("content-type"),
    );
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    Reply {
        status,
        location,
        content_type,
        body: String::from_utf8_lossy(&body).into_owned(),
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires fixtures/next-proxy to be built (npm ci && next build)"]
async fn rsc_redirects_after_a_proxy_rewrite_keep_the_public_path() {
    let app = app().await;
    // The proxy rewrites /proxy/rewrite to /target.
    let tree = "%5B%22%22%5D";
    for (uri, header) in [
        ("/proxy/rewrite", None),
        ("/proxy/rewrite?_rsc=wrong", None),
        ("/proxy/rewrite", Some(tree)),
        ("/proxy/rewrite?_rsc=wrong", Some(tree)),
    ] {
        let first = rsc(&app, uri, header).await;
        assert_eq!(first.status, 307, "{uri}");
        // The requested, public path; never the internal destination.
        assert!(
            first.location.starts_with("/proxy/rewrite?_rsc"),
            "{uri}: {}",
            first.location
        );
        assert!(
            !first.location.contains("/target"),
            "{uri}: {}",
            first.location
        );
        // Following it once serves the payload: no further redirect.
        let followed = rsc(&app, &first.location, header).await;
        assert_eq!(followed.status, 200, "{uri} -> {}", first.location);
        assert_eq!(followed.content_type, "text/x-component", "{uri}");
        assert!(followed.body.contains("$Sreact.fragment"), "{uri}");
    }
    // Other query parameters are kept, the cache-busting value replaced.
    let with_query = rsc(&app, "/proxy/rewrite?a=1&_rsc=wrong", None).await;
    assert_eq!(with_query.status, 307);
    assert!(
        with_query.location.starts_with("/proxy/rewrite?a=1&_rsc"),
        "{}",
        with_query.location
    );
    let followed = rsc(&app, &with_query.location, None).await;
    assert_eq!(followed.status, 200, "{}", with_query.location);
    // A request without the RSC header is the HTML document, not redirected.
    let document = app
        .clone()
        .oneshot(
            Request::get("/proxy/rewrite")
                .header("host", "localhost")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(document.status().as_u16(), 200);
}
