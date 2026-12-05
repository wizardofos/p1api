//! End-to-end tests against a real Postgres. Skipped unless
//! TEST_DATABASE_URL is set, e.g.
//! TEST_DATABASE_URL=postgres://p1api:p1api@localhost/p1api_test cargo test

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::mpsc;
use tower::ServiceExt;

use p1api::api::{router, AppState};
use p1api::db::Db;
use p1api::framer::Framer;
use p1api::service::process;
use p1api::state::SharedState;

async fn get(app: &axum::Router, uri: &str) -> (StatusCode, Vec<u8>) {
    let resp = app.clone().oneshot(Request::get(uri).body(Body::empty()).unwrap()).await.unwrap();
    let status = resp.status();
    (status, resp.into_body().collect().await.unwrap().to_bytes().to_vec())
}

fn json(b: &[u8]) -> serde_json::Value {
    serde_json::from_slice(b).unwrap()
}

#[tokio::test]
async fn telegrams_flow_from_stream_to_database_to_api() {
    let Ok(url) = std::env::var("TEST_DATABASE_URL") else {
        eprintln!("TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Db::connect(&url).await.unwrap();
    db.migrate().await.unwrap();
    // Start from an empty table.
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::query("TRUNCATE readings RESTART IDENTITY CASCADE").execute(&pool).await.unwrap();

    // Run the processor on a capture with three good telegrams and one bad one.
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/telegrams/");
    let mut frames = Framer::new().push(&std::fs::read(format!("{dir}capture.txt")).unwrap());
    frames.push(std::fs::read(format!("{dir}bad_crc.txt")).unwrap());
    frames.push(std::fs::read(format!("{dir}spec_example.txt")).unwrap());

    let shared = Arc::new(SharedState::new("test"));
    let (tx, rx) = mpsc::channel(16);
    let worker = tokio::spawn(process(rx, db.clone(), shared.clone(), Duration::ZERO));
    for f in frames {
        tx.send(f).await.unwrap();
    }
    drop(tx);
    worker.await.unwrap();

    let st = shared.status();
    assert_eq!((st.telegrams_received, st.telegrams_valid, st.crc_errors, st.stored), (5, 4, 1, 4));
    assert_eq!(db.count().await.unwrap(), 4);

    let app = router(AppState { db: db.clone(), shared });

    let (s, body) = get(&app, "/api/v1/health").await;
    assert_eq!(s, StatusCode::OK, "{}", String::from_utf8_lossy(&body));

    // All readings, oldest meter time first: spec example (2010) then the capture (2023).
    let (s, body) = get(&app, "/api/v1/readings").await;
    assert_eq!(s, StatusCode::OK);
    let list = json(&body);
    assert_eq!(list.as_array().unwrap().len(), 4);
    assert_eq!(list[0]["meter_timestamp"], "2010-12-09T11:30:20+01:00");
    assert_eq!(list[1]["power_returned"], 2.315);

    // Time range: only the 2023 telegrams at :13 and :14 (12:30:13Z onwards).
    let (_, body) = get(&app, "/api/v1/readings?from=2023-06-15T12:30:13Z&order=desc").await;
    let list = json(&body);
    assert_eq!(list.as_array().unwrap().len(), 2);
    assert_eq!(list[0]["power_returned"], 2.317);

    // Single reading and raw telegram.
    let id = list[0]["id"].as_i64().unwrap();
    let (s, body) = get(&app, &format!("/api/v1/readings/{id}")).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(json(&body)["id"], id);
    let (s, raw) = get(&app, &format!("/api/v1/readings/{id}/raw")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(p1api::telegram::parse(&raw).is_ok(), "raw telegram round-trips with valid CRC");
    let (s, _) = get(&app, "/api/v1/readings/999999").await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Gas values on channel 1.
    let (_, body) = get(&app, "/api/v1/mbus?channel=1").await;
    let gas = json(&body);
    assert_eq!(gas.as_array().unwrap().len(), 4);
    assert_eq!(gas[0]["value"], 12785.123);
    assert_eq!(gas[0]["unit"], "m3");

    // A long store interval keeps the in-memory latest current but stores
    // only the first telegram.
    let shared = Arc::new(SharedState::new("test"));
    let (tx, rx) = mpsc::channel(16);
    let worker = tokio::spawn(process(rx, db.clone(), shared.clone(), Duration::from_secs(3600)));
    let raw = std::fs::read(format!("{dir}single_phase.txt")).unwrap();
    for _ in 0..5 {
        tx.send(raw.clone()).await.unwrap();
    }
    drop(tx);
    worker.await.unwrap();
    let st = shared.status();
    assert_eq!((st.telegrams_valid, st.stored), (5, 1));
    assert!(shared.latest().is_some());
    assert_eq!(db.count().await.unwrap(), 5);
}
