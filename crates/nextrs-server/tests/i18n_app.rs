//! Next's i18n config beside App Router routes, without an executor: a
//! Next.js 16.4.6 build of fixtures/next-i18n-app (locales en, fr, de;
//! default en; snapshot in tests/data/next-16.4.6-i18n-app).
//!
//! Next builds it with a warning and does not localize App Router routes.
//! resolve-routes adds the default locale to every path without one, and
//! then ("i18n locales aren't matched for app dir"):
//!
//! - fsChecker.getItem skips an App Router file found under a locale other
//!   than the config's default (`/fr/about` is not found, `/en/about` is);
//! - the dynamic-route scan skips App Router routes whenever the URL named
//!   a locale, even the default (`/en/blog/x` is not found, `/blog/x` is).
//!
//! Expected values marked "next start" were recorded from next start
//! 16.4.6 serving the same build. The fixture's proxy only adds headers on
//! these paths; without an executor it would answer every request, so
//! these tests route a copy of the snapshot without it, and dynamic
//! routes answer 501 naming the route they matched. The comparison suites
//! (tests/compat/i18n-app.mjs) run the same paths with the proxy.

use std::path::{Path, PathBuf};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use nextrs_adapter::Severity;
use nextrs_server::ServerOptions;
use tower::ServiceExt;

fn snapshot() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/data/next-16.4.6-i18n-app")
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

/// A copy of the snapshot without the proxy (its functions-config entry).
fn without_proxy(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nextrs-server-i18n-app-{label}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    copy_dir(&snapshot(), &dir);
    let path = dir.join(".next/server/functions-config-manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    manifest["functions"]
        .as_object_mut()
        .unwrap()
        .remove("/_middleware");
    std::fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    dir
}

async fn app(label: &str) -> Router {
    let info = nextrs_adapter::inspect(&without_proxy(label)).unwrap();
    let options = ServerOptions {
        allow_unsupported: true,
        ..ServerOptions::default()
    };
    nextrs_server::app(&info, &options).await.unwrap()
}

async fn get(app: &Router, uri: &str) -> (StatusCode, String) {
    let response = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn title(body: &str) -> Option<&str> {
    let start = body.find(r#"id="title">"#)? + r#"id="title">"#.len();
    Some(&body[start..start + body[start..].find('<')?])
}

/// The build is no longer refused: Next's own warning, as a warning.
#[test]
fn the_combination_is_a_warning_not_a_refusal() {
    let info = nextrs_adapter::inspect(&snapshot()).unwrap();
    let d = info
        .diagnostics
        .iter()
        .find(|d| d.code == "i18n-app-router")
        .expect("diagnostic");
    assert_eq!(d.severity, Severity::Warning);
    assert!(
        !info
            .diagnostics
            .iter()
            .any(|d| d.severity == Severity::Unsupported && d.code.starts_with("i18n")),
        "{:?}",
        info.diagnostics
    );
}

#[tokio::test]
async fn static_app_routes_only_under_the_default_locale() {
    let app = app("static").await;
    // next start: 200, 200, 404 (the App Router not-found page).
    for (uri, status, expected) in [
        ("/about", StatusCode::OK, "app-about"),
        ("/en/about", StatusCode::OK, "app-about"),
        ("/fr/about", StatusCode::NOT_FOUND, "app-not-found"),
        ("/de/about", StatusCode::NOT_FOUND, "app-not-found"),
        ("/", StatusCode::OK, "app-home"),
        ("/en", StatusCode::OK, "app-home"),
        ("/fr", StatusCode::NOT_FOUND, "app-not-found"),
        // An App Router segment named like a locale: only under the
        // default locale's prefix.
        ("/en/fr", StatusCode::OK, "app-fr-segment"),
    ] {
        let (got, body) = get(&app, uri).await;
        assert_eq!(got, status, "{uri}");
        assert_eq!(title(&body), Some(expected), "{uri}");
    }
}

#[tokio::test]
async fn dynamic_app_routes_only_without_a_locale_in_the_url() {
    let app = app("dynamic").await;
    // Matched (it needs JavaScript here, so 501 naming the route).
    let (status, body) = get(&app, "/blog/x").await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert!(body.contains("/blog/[slug]"), "{body}");
    // next start: under any locale, the default included, the App Router
    // route is skipped and the scan goes on to the Pages Router's
    // /[section]/[slug].
    for uri in ["/en/blog/x", "/fr/blog/x"] {
        let (status, body) = get(&app, uri).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{uri}");
        assert!(body.contains("/[section]/[slug]"), "{uri}: {body}");
    }
    // Not found: route handlers under another locale; an App Router
    // dynamic route under a locale-named segment (next start's getItem
    // finds no page for it and stops the scan); an encoded App Router path
    // under another locale.
    for uri in [
        "/fr/app-api",
        "/de/static-handler",
        "/de/x",
        "/en/de/x",
        "/fr/%61bout",
    ] {
        let (status, body) = get(&app, uri).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
        assert_eq!(title(&body), Some("app-not-found"), "{uri}");
    }
    // A route handler under the default locale's prefix is a static App
    // Router route (getItem): matched.
    let (status, body) = get(&app, "/en/app-api").await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{body}");
}

#[tokio::test]
async fn pages_router_routes_under_every_locale() {
    let app = app("pages").await;
    // Matched under every locale (they need JavaScript here).
    for uri in [
        "/pages-ssr",
        "/fr/pages-ssr",
        "/de/pages-ssr",
        "/en/pages-ssr",
    ] {
        let (status, body) = get(&app, uri).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{uri}: {body}");
        assert!(body.contains("/pages-ssr"), "{uri}: {body}");
    }
}
