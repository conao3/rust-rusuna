#![cfg(feature = "events")]

mod support;

use axum::{Json as Response, Router, http::HeaderMap, routing::post};
use rusuna_server::events::{Events, Retry, WorkerOptions};
use rusuna_server::graphql::RestSource;
use serde_json::{Value as Json, json};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

#[tokio::test]
async fn delivers_events_to_the_source_path_with_only_fixed_headers() {
    let delivery = Arc::new(Mutex::new(None));
    let router = Router::new().route(
        "/api/events",
        post({
            let delivery = delivery.clone();
            move |headers: HeaderMap, Response(body): Response<Json>| async move {
                *delivery.lock().unwrap() = Some((headers, body));
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let source = RestSource::new("api", &format!("http://{upstream}/api/"))
        .unwrap()
        .header("x-fixed", "café")
        .unwrap()
        .session_header("x-session", "session-value")
        .unwrap()
        .forward_header("x-client")
        .unwrap();
    assert!(source.webhook("/bad path").is_err());
    let events = Events::new().webhook(
        "example",
        Retry::default(),
        source.webhook("/events").unwrap(),
    );
    let pool = support::database("rest_source_webhook", &[]).await;
    events.migrate(&pool).await.unwrap();
    let id = rusuna_server::events::schedule(
        &pool,
        "example",
        "2000-01-01T00:00:00Z".parse().unwrap(),
        json!({"example": true}),
    )
    .await
    .unwrap();
    let worker = events.worker(pool, WorkerOptions::default()).unwrap();
    let monitor = worker.monitor();
    let (stop, shutdown) = tokio::sync::oneshot::channel();
    let run = tokio::spawn(worker.run(async move { shutdown.await.unwrap() }));
    loop {
        let stats = monitor.stats();
        assert_eq!(stats.errors + stats.failed, 0);
        if stats.delivered == 1 {
            break;
        }
        tokio::task::yield_now().await;
    }
    stop.send(()).unwrap();
    run.await.unwrap();
    let (headers, body) = delivery.lock().unwrap().take().unwrap();
    assert_eq!(headers["x-fixed"].as_bytes(), "café".as_bytes());
    assert!(!headers.contains_key("x-session"));
    assert!(!headers.contains_key("x-client"));
    assert_eq!(body["id"], id);
    assert_eq!(body["name"], "example");
    assert_eq!(body["payload"], json!({"example": true}));
}
