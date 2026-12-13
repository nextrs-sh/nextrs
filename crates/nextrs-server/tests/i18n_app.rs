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
use nextrs_server::{ServerOptions, StartError};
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

/// next.config `assetPrefix: "/cdn"` with `i18n`: next build adds the
/// `/cdn/_next/:path+` rewrite, and resolve-routes strips the prefix
/// before locale normalisation (as it strips basePath), so an asset
/// requested under it is not given the default locale (`/en/cdn/_next/...`
/// would match nothing). next start 16.4.6 on fixtures/next-pages-i18n
/// built with it: the chunk under `/cdn` is 200, under `/cdn/fr` 404, and
/// a page path under the prefix renders the page without it.
#[tokio::test]
async fn path_asset_prefix_is_kept_out_of_locale_routing() {
    let dir = without_proxy("asset-prefix");
    let required = dir.join(".next/required-server-files.json");
    let mut config: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&required).unwrap()).unwrap();
    config["config"]["assetPrefix"] = "/cdn".into();
    std::fs::write(&required, serde_json::to_vec(&config).unwrap()).unwrap();
    let routes = dir.join(".next/routes-manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&routes).unwrap()).unwrap();
    // As next build writes it for assetPrefix "/cdn" (fixtures/next-pages-i18n).
    manifest["rewrites"]["beforeFiles"] = serde_json::json!([{
        "source": "/cdn/_next/:path+",
        "destination": "/_next/:path+",
        "regex": "^/cdn/_next(?:/((?:[^/]+?)(?:/(?:[^/]+?))*))(?:/)?$"
    }]);
    std::fs::write(&routes, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let info = nextrs_adapter::inspect(&dir).unwrap();
    assert_eq!(info.config.asset_prefix, "/cdn");
    let options = ServerOptions {
        allow_unsupported: true,
        ..ServerOptions::default()
    };
    let app = nextrs_server::app(&info, &options).await.unwrap();
    let chunk = std::fs::read_dir(dir.join(".next/static/chunks"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .find(|name| name.ends_with(".js"))
        .unwrap();
    let file = std::fs::read_to_string(dir.join(".next/static/chunks").join(&chunk)).unwrap();
    let (status, body) = get(&app, &format!("/cdn/_next/static/chunks/{chunk}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, file);
    let (status, _) = get(&app, &format!("/_next/static/chunks/{chunk}")).await;
    assert_eq!(status, StatusCode::OK);
    // Not an asset: router-server's plain-text 404 for /_next/static
    // paths, after removing the prefix and the locale.
    let (status, body) = get(&app, &format!("/cdn/fr/_next/static/chunks/{chunk}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, "Not Found");
    // `/cdn/about` loses the prefix and gets the default locale.
    let (status, body) = get(&app, "/cdn/about").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(title(&body), Some("app-about"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// router-server removes the request's locale (and basePath, and a path
/// assetPrefix) before it answers a missing `/_next/static` path with a
/// plain-text 404 instead of the 404 page: `/fr/_next/static/...` too.
#[tokio::test]
async fn missing_static_asset_under_a_locale_is_plain_text() {
    let app = app("static-locale").await;
    for uri in [
        "/_next/static/chunks/missing.js",
        "/fr/_next/static/chunks/missing.js",
        "/en/_next/static/chunks/missing.js",
    ] {
        let (status, body) = get(&app, uri).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
        assert_eq!(body, "Not Found", "{uri}");
    }
    // removePathPrefix compares with case: `/FR` is not the locale `fr`.
    let (status, body) = get(&app, "/FR/_next/static/chunks/missing.js").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_ne!(body, "Not Found");
}

/// A build that sets `skipProxyUrlNormalize` with a proxy: NextRS would
/// give the proxy normalized URLs, so `--allow-unsupported` alone does not
/// start it; `--ignore-skip-proxy-url-normalize` (named after the setting)
/// must acknowledge it, as `--skip-middleware` does for edge middleware.
#[tokio::test]
async fn skip_proxy_url_normalize_needs_its_own_acknowledgment() {
    let dir = std::env::temp_dir().join(format!(
        "nextrs-server-i18n-app-skip-normalize-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    copy_dir(&snapshot(), &dir);
    let path = dir.join(".next/required-server-files.json");
    let mut required: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    required["config"]["skipProxyUrlNormalize"] = serde_json::Value::Bool(true);
    std::fs::write(&path, serde_json::to_vec(&required).unwrap()).unwrap();
    let info = nextrs_adapter::inspect(&dir).unwrap();
    assert!(info.config.skip_proxy_url_normalize);

    match nextrs_server::app(&info, &ServerOptions::default()).await {
        Err(StartError::Unsupported(diagnostics)) => {
            assert!(
                diagnostics
                    .iter()
                    .any(|d| d.code == "skip-proxy-url-normalize")
            );
        }
        Err(other) => panic!("unexpected error {other}"),
        Ok(_) => panic!("started without --allow-unsupported"),
    }
    let allowed = ServerOptions {
        allow_unsupported: true,
        ..ServerOptions::default()
    };
    match nextrs_server::app(&info, &allowed).await {
        Err(error @ StartError::ProxyUrlNormalizeIgnored(_)) => {
            let message = error.to_string();
            assert!(message.contains("skipProxyUrlNormalize"), "{message}");
            assert!(
                message.contains("--ignore-skip-proxy-url-normalize"),
                "{message}"
            );
        }
        Err(other) => panic!("unexpected error {other}"),
        Ok(_) => panic!("normalized proxy URLs served without the acknowledgment"),
    }
    // --skip-middleware is about edge middleware, not this.
    let other_ack = ServerOptions {
        allow_unsupported: true,
        skip_middleware: true,
        ..ServerOptions::default()
    };
    assert!(matches!(
        nextrs_server::app(&info, &other_ack).await,
        Err(StartError::ProxyUrlNormalizeIgnored(_))
    ));
    let acknowledged = ServerOptions {
        allow_unsupported: true,
        ignore_skip_proxy_url_normalize: true,
        ..ServerOptions::default()
    };
    assert!(nextrs_server::app(&info, &acknowledged).await.is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}
