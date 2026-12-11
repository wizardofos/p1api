//! Gas storage and usage against a real Postgres. Skipped unless
//! TEST_DATABASE_URL is set (see tests/db.rs). Lives in its own test binary
//! so it never runs at the same time as tests/db.rs, which truncates the
//! same tables.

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

async fn get(app: &axum::Router, uri: &str) -> (StatusCode, serde_json::Value) {
    let resp = app.clone().oneshot(Request::get(uri).body(Body::empty()).unwrap()).await.unwrap();
    let status = resp.status();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null))
}

#[tokio::test]
async fn gas_is_stored_once_per_capture_and_summed_per_period() {
    let Ok(url) = std::env::var("TEST_DATABASE_URL") else {
        eprintln!("TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Db::connect(&url).await.unwrap();
    db.migrate().await.unwrap();
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::query("TRUNCATE readings, gas_readings RESTART IDENTITY CASCADE").execute(&pool).await.unwrap();

    let shared = Arc::new(SharedState::new("test"));
    let app = router(AppState { db: db.clone(), shared: shared.clone() });
    let (s, _) = get(&app, "/api/v1/gas/latest").await;
    assert_eq!(s, StatusCode::NOT_FOUND, "no gas yet");

    // Six telegrams over an hour, five distinct gas captures. With a long
    // store interval only the first full reading is stored, but every gas
    // capture is, once.
    let raw = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/telegrams/gas_capture.txt")).unwrap();
    let (tx, rx) = mpsc::channel(16);
    let worker = tokio::spawn(process(rx, db.clone(), shared.clone(), Duration::from_secs(3600)));
    for f in Framer::new().push(&raw) {
        tx.send(f).await.unwrap();
    }
    drop(tx);
    worker.await.unwrap();
    let st = shared.status();
    assert_eq!((st.telegrams_valid, st.stored, st.gas_stored, st.store_errors), (6, 1, 5, 0));

    // Captures, oldest first; the water meter on channel 2 is not gas.
    let (s, gas) = get(&app, "/api/v1/gas").await;
    assert_eq!(s, StatusCode::OK);
    let gas = gas.as_array().unwrap().clone();
    assert_eq!(gas.len(), 5);
    assert!(gas.iter().all(|g| g["channel"] == 1));
    assert_eq!(gas[0]["captured_at"], "2023-12-01T08:55:00Z");
    assert_eq!(gas[0]["value_m3"], 1000.0);
    assert_eq!(gas[0]["reading_id"], 1, "first capture links to the stored reading");
    assert!(gas[1]["reading_id"].is_null());
    assert_eq!(gas[4]["value_m3"], 1001.0);

    let (_, gas) = get(&app, "/api/v1/gas?from=2023-12-01T09:05:00Z&order=desc&limit=1").await;
    assert_eq!(gas[0]["captured_at"], "2023-12-01T10:00:00Z");

    // Latest with flow: 0.6 m3 between 10:10 and 11:00 local = 0.72 m3/h.
    let (s, latest) = get(&app, "/api/v1/gas/latest").await;
    assert_eq!(s, StatusCode::OK);
    let l = &latest[0];
    assert_eq!(l["channel"], 1);
    assert_eq!(l["equipment_id"], "G0039001950217518");
    assert_eq!(l["value_m3"], 1001.0);
    assert_eq!(l["previous_captured_at"], "2023-12-01T09:10:00Z");
    assert_eq!(l["delta_m3"], 0.6);
    assert_eq!(l["flow_m3_per_hour"], 0.72);

    // Hourly usage in Amsterdam time. The 10:00 capture holds 09:55–10:00,
    // so it counts for the 09:00 hour.
    let (s, usage) = get(&app, "/api/v1/gas/usage?bucket=hour").await;
    assert_eq!(s, StatusCode::OK, "{usage}");
    let u = usage.as_array().unwrap();
    assert_eq!(u.len(), 2, "{usage}");
    assert_eq!(u[0]["period_start"], "2023-12-01T08:00:00Z");
    assert_eq!(u[0]["period_end"], "2023-12-01T09:00:00Z");
    assert_eq!(u[0]["consumption_m3"], 0.25);
    assert_eq!(u[0]["samples"], 1);
    assert_eq!(u[1]["period_start"], "2023-12-01T09:00:00Z");
    assert_eq!(u[1]["consumption_m3"], 0.75);
    assert_eq!(u[1]["meter_end_m3"], 1001.0);
    assert_eq!(u[1]["samples"], 3);

    // Daily: midnight Amsterdam is 23:00 UTC the day before.
    let (_, usage) = get(&app, "/api/v1/gas/usage").await;
    assert_eq!(usage.as_array().unwrap().len(), 1);
    assert_eq!(usage[0]["period_start"], "2023-11-30T23:00:00Z");
    assert_eq!(usage[0]["period_end"], "2023-12-01T23:00:00Z");
    assert_eq!(usage[0]["consumption_m3"], 1.0);

    // Same day in UTC, and a range that keeps only the 10:00 local hour.
    let (_, usage) = get(&app, "/api/v1/gas/usage?tz=UTC").await;
    assert_eq!(usage[0]["period_start"], "2023-12-01T00:00:00Z");
    let (_, usage) = get(&app, "/api/v1/gas/usage?bucket=hour&from=2023-12-01T09:00:00Z").await;
    assert_eq!(usage.as_array().unwrap().len(), 1);
    assert_eq!(usage[0]["consumption_m3"], 0.75);

    let (s, body) = get(&app, "/api/v1/gas/usage?tz=Mars/Olympus").await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");

    // Replaying the same telegrams stores no gas twice.
    let shared2 = Arc::new(SharedState::new("test"));
    let (tx, rx) = mpsc::channel(16);
    let worker = tokio::spawn(process(rx, db.clone(), shared2.clone(), Duration::ZERO));
    for f in Framer::new().push(&raw) {
        tx.send(f).await.unwrap();
    }
    drop(tx);
    worker.await.unwrap();
    assert_eq!(shared2.status().gas_stored, 0);
    let (_, gas) = get(&app, "/api/v1/gas").await;
    assert_eq!(gas.as_array().unwrap().len(), 5);
}
