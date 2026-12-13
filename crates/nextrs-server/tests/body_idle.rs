//! The request-body idle deadline (RC6-05, HTTP-01c): a client that stops
//! sending its body while the application reads it no longer holds the
//! connection, and the handler sees a failed body rather than waiting.

use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::routing::post;
use nextrs_server::ServeOptions;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn start(idle: Option<Duration>) -> (std::net::SocketAddr, tokio::sync::oneshot::Sender<()>) {
    // Reads the whole body: 200 with its length, or 400 when it failed.
    let app = Router::new().route(
        "/upload",
        post(|body: Body| async move {
            match to_bytes(body, 1 << 20).await {
                Ok(bytes) => (axum::http::StatusCode::OK, format!("read {}", bytes.len())),
                Err(error) => (
                    axum::http::StatusCode::BAD_REQUEST,
                    format!("failed: {error}"),
                ),
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let options = ServeOptions {
        body_idle_timeout: idle,
        ..ServeOptions::default()
    };
    tokio::spawn(nextrs_server::serve(listener, app, options, async {
        let _ = stopped.await;
    }));
    (addr, stop)
}

/// Sends 10 of 100 declared bytes, then nothing; returns the response (or
/// what arrived before the connection closed) and how long it took.
async fn stall(addr: std::net::SocketAddr, wait: Duration) -> (String, Duration) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(b"POST /upload HTTP/1.1\r\nhost: x\r\ncontent-length: 100\r\n\r\n0123456789")
        .await
        .unwrap();
    let started = Instant::now();
    let mut out = Vec::new();
    let _ = tokio::time::timeout(wait, stream.read_to_end(&mut out)).await;
    (
        String::from_utf8_lossy(&out).into_owned(),
        started.elapsed(),
    )
}

#[tokio::test]
async fn a_stalled_body_fails_after_the_idle_deadline_and_closes() {
    let (addr, _stop) = start(Some(Duration::from_millis(300))).await;
    let (response, took) = stall(addr, Duration::from_secs(5)).await;
    assert!(response.starts_with("HTTP/1.1 400"), "{response}");
    assert!(response.contains("no request body data"), "{response}");
    // The connection closed (read_to_end returned), soon after the limit.
    assert!(
        took >= Duration::from_millis(250) && took < Duration::from_secs(3),
        "{took:?}"
    );
}

#[tokio::test]
async fn a_body_that_keeps_arriving_is_not_cut_off() {
    let (addr, _stop) = start(Some(Duration::from_millis(300))).await;
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(
            b"POST /upload HTTP/1.1\r\nhost: x\r\nconnection: close\r\ncontent-length: 10\r\n\r\n",
        )
        .await
        .unwrap();
    // Ten bytes, 150 ms apart: 1.5 s in all, never 300 ms without data.
    for byte in b"0123456789" {
        tokio::time::sleep(Duration::from_millis(150)).await;
        stream.write_all(&[*byte]).await.unwrap();
    }
    let mut out = Vec::new();
    stream.read_to_end(&mut out).await.unwrap();
    let response = String::from_utf8_lossy(&out);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.ends_with("read 10"), "{response}");
}

#[tokio::test]
async fn without_a_limit_a_stalled_body_still_waits() {
    let (addr, _stop) = start(None).await;
    let (response, _) = stall(addr, Duration::from_millis(800)).await;
    assert!(
        response.is_empty(),
        "no answer while the body is pending: {response}"
    );
}
