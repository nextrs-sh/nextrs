//! Serving-stage metrics (`nextrs_http_served_total`, routing and head
//! timings, streamed-compression counters) on real Next.js build output:
//! each request is counted once, by what answered it, and nothing in the
//! output carries a path or another unbounded value.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode};
use nextrs_server::{HttpMetrics, ServerOptions};
use tower::ServiceExt;

fn snapshot(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/data")
        .join(name)
}

async fn app_with(metrics: &Arc<HttpMetrics>) -> Router {
    let info = nextrs_adapter::inspect(&snapshot("next-16.4.6-deployment-id")).unwrap();
    let options = ServerOptions {
        allow_unsupported: true,
        metrics: metrics.clone(),
        ..ServerOptions::default()
    };
    nextrs_server::app(&info, &options).await.unwrap()
}

async fn get(app: &Router, uri: &str, headers: &[(&str, &str)]) -> StatusCode {
    let mut builder = Request::builder().method(Method::GET).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    to_bytes(response.into_body(), usize::MAX).await.unwrap();
    status
}

/// The value of one sample line (`name{labels} value`).
fn sample(text: &str, series: &str) -> f64 {
    text.lines()
        .find_map(|line| line.strip_prefix(series)?.strip_prefix(' ')?.parse().ok())
        .unwrap_or_else(|| panic!("no sample {series} in\n{text}"))
}

#[tokio::test]
async fn requests_are_counted_by_what_answered_them() {
    let metrics = HttpMetrics::new();
    let app = app_with(&metrics).await;
    let gzip = [("accept-encoding", "gzip")];
    assert_eq!(get(&app, "/", &gzip).await, StatusCode::OK);
    assert_eq!(get(&app, "/", &[]).await, StatusCode::OK);
    assert_eq!(
        get(&app, "/_next/static/chunks/310vm2bl3xxpt.js", &gzip).await,
        StatusCode::OK
    );
    assert_eq!(
        get(&app, "/no-such-page", &gzip).await,
        StatusCode::NOT_FOUND
    );

    let text = metrics.to_prometheus();
    assert_eq!(
        sample(&text, "nextrs_http_served_total{via=\"prerendered\"}"),
        2.0
    );
    assert_eq!(
        sample(&text, "nextrs_http_served_total{via=\"static\"}"),
        1.0
    );
    assert_eq!(
        sample(&text, "nextrs_http_served_total{via=\"not_found\"}"),
        1.0
    );
    // No executor in this app: nothing reached JavaScript.
    assert_eq!(
        sample(&text, "nextrs_http_served_total{via=\"executor\"}"),
        0.0
    );
    assert_eq!(sample(&text, "nextrs_http_proxy_runs_total"), 0.0);
    // Every request was routed once, and its head time recorded by source.
    assert_eq!(sample(&text, "nextrs_http_routing_seconds_count"), 4.0);
    assert_eq!(
        sample(
            &text,
            "nextrs_http_served_head_seconds_count{via=\"prerendered\"}"
        ),
        2.0
    );
    assert_eq!(
        sample(
            &text,
            "nextrs_http_served_head_seconds_bucket{via=\"static\",le=\"+Inf\"}"
        ),
        1.0
    );
    // Labels are the fixed source names: no path ever appears.
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        assert!(
            !line.contains("/_next") && !line.contains("no-such-page"),
            "{line}"
        );
    }
    let json = metrics.to_json();
    assert_eq!(json["stages"]["served"]["static"], 1);
    assert_eq!(json["stages"]["routing_seconds"]["count"], 4);
}

async fn scrape(sources: nextrs_server::MetricsSources) -> String {
    let response = nextrs_server::metrics_app(sources)
        .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    String::from_utf8(body.to_vec()).unwrap()
}

/// The process and container figures: the address space is always there,
/// and every metric family appears once, whether memory reclamation (which
/// exports the container's limit and working set itself) is on or off.
#[tokio::test]
async fn process_and_container_figures_appear_once() {
    for reclaim in [None, Some(Arc::new(nextrs_server::ReclaimStats::default()))] {
        let with_reclaim = reclaim.is_some();
        let text = scrape(nextrs_server::MetricsSources {
            executor: None,
            images: None,
            compression: None,
            http: HttpMetrics::new(),
            ready_min_isolates: 0,
            reclaim,
            native_buffers: None,
            prerender: None,
        })
        .await;
        let mut families: Vec<&str> = text
            .lines()
            .filter_map(|l| l.strip_prefix("# TYPE "))
            .map(|l| l.split(' ').next().unwrap())
            .collect();
        let count = families.len();
        families.sort_unstable();
        families.dedup();
        assert_eq!(families.len(), count, "reclaim {with_reclaim}:\n{text}");
        if cfg!(target_os = "linux") {
            assert!(sample(&text, "nextrs_process_virtual_memory_bytes") > 0.0);
        }
        // Where the process sees its memory cgroup, the working set is
        // exported exactly once, by one of the two.
        let working_set = text
            .lines()
            .filter(|l| l.starts_with("nextrs_cgroup_memory_working_set_bytes "))
            .count();
        if with_reclaim || text.contains("nextrs_cgroup_memory_usage_bytes ") {
            assert_eq!(working_set, 1, "reclaim {with_reclaim}:\n{text}");
        }
    }
}
