//! Routing fails closed when a rule or proxy matcher cannot be evaluated.
//!
//! `fancy-regex` stops a backtracking match after 1,000,000 steps with an
//! error. Such a request must answer 500 and reach neither the proxy nor the
//! route: treating the error as "no match" would skip the proxy, and with it
//! any access check it makes. The build's matchers are replaced with ones
//! whose condition regex a request can drive past that limit. Needs the
//! fixture build:
//!
//!   (cd fixtures/next-proxy && npm ci && npx next build)
//!   cargo test -p nextrs-server --test routing_errors -- --ignored

use std::path::{Path, PathBuf};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use nextrs_adapter::{HasSpec, ProxyMatcher, RuleSpec};
use nextrs_runtime::{Executor, ExecutorConfig};
use nextrs_server::ServerOptions;
use tower::ServiceExt;

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/next-proxy")
}

/// A JavaScript-compatible pattern that `fancy-regex` cannot finish on a
/// run of `a`s without a trailing `b`: it reports its backtracking limit.
const RUNAWAY: &str = "((?!x)(?:a|a)*b)";

/// A change to the inspected build before the app starts.
type Edit = Box<dyn Fn(&mut nextrs_adapter::BuildInfo)>;

fn variant(value: Option<&str>) -> HasSpec {
    HasSpec {
        kind: "header".into(),
        key: Some("x-variant".into()),
        value: value.map(str::to_owned),
    }
}

async fn app(edit: impl FnOnce(&mut nextrs_adapter::BuildInfo)) -> Router {
    let mut info = nextrs_adapter::inspect(&fixture()).expect("fixture is built");
    edit(&mut info);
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

async fn get(app: &Router, path: &str, variant: Option<String>) -> (u16, String, String) {
    let mut request = Request::get(path).header("host", "localhost");
    if let Some(value) = variant {
        request = request.header("x-variant", value);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let location = response
        .headers()
        .get("location")
        .map(|v| v.to_str().unwrap().to_owned())
        .unwrap_or_default();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        location,
        String::from_utf8_lossy(&body).into_owned(),
    )
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires fixtures/next-proxy to be built (npm ci && next build)"]
async fn a_proxy_matcher_that_cannot_be_evaluated_fails_the_request() {
    // The proxy guards /protected (no session cookie: a redirect to the
    // login page). Its only matcher covers /protected for requests that
    // carry a matching x-variant header.
    let app = app(|info| {
        let proxy = info.proxy.as_mut().expect("the fixture has a proxy");
        proxy.matchers = vec![ProxyMatcher {
            regexp: "^\\/protected$".into(),
            original_source: Some("/protected".into()),
            has: vec![variant(Some(RUNAWAY))],
            missing: vec![],
        }];
    })
    .await;

    // The condition holds: the proxy runs and redirects.
    let (status, location, _) = get(&app, "/protected", Some("aab".into())).await;
    assert_eq!(status, 307, "the proxy runs");
    assert!(location.contains("/login"), "{location}");

    // The condition does not hold (decided, no error): as in Next, the
    // proxy does not run and the page is served.
    let (status, _, body) = get(&app, "/protected", None).await;
    assert_eq!(status, 200);
    assert!(body.contains("synthetic protected content"));

    // The condition cannot be evaluated: neither the proxy nor the page.
    let (status, _, body) = get(&app, "/protected", Some("a".repeat(40))).await;
    assert_eq!(status, 500, "fails closed");
    assert!(!body.contains("synthetic protected content"), "{body}");

    // The same for a matcher's own path regex.
    let app = self::app(|info| {
        let proxy = info.proxy.as_mut().unwrap();
        proxy.matchers = vec![ProxyMatcher {
            regexp: format!("^\\/protected(?:\\/{RUNAWAY})?$"),
            original_source: None,
            has: vec![],
            missing: vec![],
        }];
    })
    .await;
    let (status, _, body) = get(&app, &format!("/protected/{}", "a".repeat(40)), None).await;
    assert_eq!(status, 500, "fails closed");
    assert!(!body.contains("synthetic protected content"), "{body}");
    let (status, location, _) = get(&app, "/protected", None).await;
    assert_eq!(status, 307, "the proxy still runs on a decidable match");
    assert!(location.contains("/login"), "{location}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires fixtures/next-proxy to be built (npm ci && next build)"]
async fn a_config_rule_that_cannot_be_evaluated_fails_the_request() {
    // A next.config redirect sending clients without a valid x-variant
    // away from /static: `missing` with a value regex.
    let app = app(|info| {
        info.routing.redirects.insert(
            0,
            RuleSpec {
                source: "/static".into(),
                regex: "^/static$".into(),
                destination: Some("/login".into()),
                status: Some(307),
                headers: vec![],
                has: vec![],
                missing: vec![variant(Some(RUNAWAY))],
                internal: false,
            },
        );
    })
    .await;
    let (status, _, _) = get(&app, "/static", Some("aab".into())).await;
    assert_eq!(status, 200, "x-variant matches: no redirect");
    let (status, location, _) = get(&app, "/static", None).await;
    assert_eq!(status, 307, "missing: redirected");
    assert!(location.contains("/login"), "{location}");
    let (status, _, _) = get(&app, "/static", Some("a".repeat(40))).await;
    assert_eq!(status, 500, "fails closed");
}

/// One rule per routing phase, each conditioned on x-variant: a decidable
/// request is routed as before, an undecidable one answers 500. Reverting
/// any phase's error handling to "no match" fails here.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires fixtures/next-proxy to be built (npm ci && next build)"]
async fn every_routing_phase_fails_closed() {
    let rule = |source: &str, destination: Option<&str>, headers: Vec<(String, String)>| RuleSpec {
        source: source.into(),
        regex: format!("^{}$", source.replace('/', "\\/")),
        destination: destination.map(str::to_owned),
        status: None,
        headers,
        has: vec![variant(Some(RUNAWAY))],
        missing: vec![],
        internal: false,
    };
    let header = || vec![("x-phase".to_owned(), "1".to_owned())];
    // (phase, path requested, rule added to that phase)
    let cases: Vec<(&str, &str, Edit)> = vec![
        (
            "headers",
            "/static",
            Box::new(move |info| info.routing.headers.push(rule("/static", None, header()))),
        ),
        (
            "onMatchHeaders",
            "/static",
            Box::new(move |info| {
                info.routing
                    .on_match_headers
                    .push(rule("/static", None, header()))
            }),
        ),
        (
            "beforeFiles",
            "/static",
            Box::new(move |info| {
                info.routing
                    .before_files
                    .insert(0, rule("/static", Some("/target"), vec![]))
            }),
        ),
        // No file or route answers these paths, so routing reaches them.
        (
            "afterFiles",
            "/no-such-page",
            Box::new(move |info| {
                info.routing
                    .after_files
                    .insert(0, rule("/no-such-page", Some("/target"), vec![]))
            }),
        ),
        (
            "fallback",
            "/no-such-page",
            Box::new(move |info| {
                info.routing
                    .fallback
                    .insert(0, rule("/no-such-page", Some("/target"), vec![]))
            }),
        ),
    ];
    for (phase, path, edit) in cases {
        let app = app(|info| edit(info)).await;
        let (decided, _, _) = get(&app, path, Some("aab".into())).await;
        assert_ne!(decided, 500, "{phase}: a decidable request");
        let (status, _, _) = get(&app, path, Some("a".repeat(40))).await;
        assert_eq!(status, 500, "{phase}: fails closed");
    }
}
