//! A client's `nxtP*`/`nxtI*` query keys never become a route's params.
//! Next's route modules read them as params unless the server that runs
//! them removes them first (next start does); otherwise a proxy that
//! authorized `/books/42` would let the page render another id. Needs the
//! fixture builds:
//!
//!   (cd fixtures/next-app && npm ci && npx next build)
//!   (cd fixtures/next-pages && npm ci && npx next build)
//!   cargo test -p nextrs-server --test internal_query -- --ignored

use std::path::{Path, PathBuf};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use nextrs_runtime::{Executor, ExecutorConfig};
use nextrs_server::ServerOptions;
use tower::ServiceExt;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(name)
}

async fn app(name: &str) -> Router {
    let info = nextrs_adapter::inspect(&fixture(name)).expect("fixture is built");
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
    .unwrap()
}

async fn get(app: &Router, uri: &str) -> (StatusCode, String) {
    let response = app
        .clone()
        .oneshot(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires fixtures/next-app to be built (npm ci && next build)"]
async fn app_router_params_come_from_the_path_only() {
    let app = app("next-app").await;
    for uri in [
        "/books/42?nxtPid=999",
        "/books/42?%6ExtPid=999",
        "/books/42?a=1&nxtPid=999&nxtIid=998",
        "/books/42?nxtPid=999&nxtPid=997",
    ] {
        let (status, body) = get(&app, uri).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert!(body.contains("id=<!-- -->42"), "{uri}: {body}");
        assert!(!body.contains("99"), "{uri}: {body}");
    }
    // Ordinary query keys still reach the page, and the bare prefix is an
    // ordinary key (Next's filterInternalQuery keeps it).
    let (status, body) = get(&app, "/books/42?nxtP=1&q=2").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("id=<!-- -->42"), "{body}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires fixtures/next-pages to be built (npm ci && next build)"]
async fn pages_router_params_come_from_the_path_only() {
    let app = app("next-pages").await;
    // getServerSideProps: params and query (next start removes the
    // internal keys from both).
    let (status, body) = get(&app, "/books/7?nxtPid=999&x=1").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains(r#"<p id="slug">7</p>"#), "{body}");
    assert!(!body.contains("999"), "{body}");
    assert!(body.contains("&quot;x&quot;:&quot;1&quot;"), "{body}");

    // A next.config rewrite: the route gets its params and query as request
    // meta (the rewrite query), which must not carry the keys either.
    let (status, body) = get(&app, "/rw-book/7?nxtPid=999&x=1").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains(r#"<p id="slug">7</p>"#), "{body}");
    assert!(!body.contains("999"), "{body}");

    // The data route of the same page.
    let build_id = std::fs::read_to_string(fixture("next-pages").join(".next/BUILD_ID")).unwrap();
    let (status, body) = get(
        &app,
        &format!("/_next/data/{}/books/7.json?nxtPid=999", build_id.trim()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["pageProps"]["id"], "7", "{json}");
    assert!(!body.contains("999"), "{body}");
}
