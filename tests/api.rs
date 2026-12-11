//! API tests that do not need a database (the pool is lazy and never used).

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::Utc;
use http_body_util::BodyExt;
use tower::ServiceExt;

use p1api::api::{router, AppState};
use p1api::db::Db;
use p1api::state::{Latest, SharedState};
use p1api::telegram;

fn app() -> (axum::Router, Arc<SharedState>) {
    let shared = Arc::new(SharedState::new("test"));
    let db = Db::connect_lazy("postgres://nobody@127.0.0.1:1/none").unwrap();
    (router(AppState { db, shared: shared.clone() }), shared)
}

async fn get(app: axum::Router, uri: &str) -> (StatusCode, serde_json::Value) {
    let resp = app.oneshot(Request::get(uri).body(Body::empty()).unwrap()).await.unwrap();
    let status = resp.status();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null))
}

#[tokio::test]
async fn latest_serves_in_memory_reading() {
    let (app, shared) = app();
    let raw = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/telegrams/single_phase.txt")).unwrap();
    let reading = telegram::parse(&raw).unwrap();
    shared.set_latest(Latest { id: Some(7), received_at: Utc::now(), reading });

    let (status, body) = get(app.clone(), "/api/v1/readings/latest").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["id"], 7);
    assert_eq!(body["power_returned"], 2.315);
    assert_eq!(body["mbus"][0]["value"], 2345.678);
    assert_eq!(body["meter_timestamp"], "2023-06-15T14:30:12+02:00");
    assert!(body.get("objects").is_none(), "objects hidden by default");

    let (_, body) = get(app, "/api/v1/readings/latest?objects=true").await;
    assert!(body["objects"].as_array().unwrap().len() > 10);
}

#[tokio::test]
async fn status_reports_counters() {
    let (app, shared) = app();
    p1api::state::Metrics::inc(&shared.metrics.crc_errors);
    let (status, body) = get(app, "/api/v1/status").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["crc_errors"], 1);
    assert_eq!(body["source"], "test");
}

#[tokio::test]
async fn invalid_query_parameters_are_rejected() {
    let (app, _) = app();
    for uri in [
        "/api/v1/readings?from=yesterday",
        "/api/v1/readings?limit=0",
        "/api/v1/readings?limit=100000",
        "/api/v1/readings?order=sideways",
        "/api/v1/gas?limit=0",
        "/api/v1/gas/usage?bucket=fortnight",
        "/api/v1/gas/usage?from=today",
        "/api/v1/energy/usage?bucket=minute",
        "/api/v1/energy/usage?to=tomorrow",
    ] {
        let (status, body) = get(app.clone(), uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
        assert!(body["error"].is_string());
    }
}

#[tokio::test]
async fn health_reports_unreachable_database() {
    let (app, _) = app();
    let (status, body) = get(app, "/api/v1/health").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["database"], false);
}
