//! Electricity usage against a real Postgres. Skipped unless
//! TEST_DATABASE_URL is set (see tests/db.rs). Its own test binary, so it
//! never runs at the same time as the other database tests.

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

/// (period_start, delivered, returned, d1, d2, r1, r2, samples)
type Row = (String, f64, f64, f64, f64, f64, f64, i64);

fn rows(v: &serde_json::Value) -> Vec<Row> {
    v.as_array()
        .unwrap_or_else(|| panic!("not a list: {v}"))
        .iter()
        .map(|u| {
            let f = |k: &str| u[k].as_f64().unwrap();
            (
                u["period_start"].as_str().unwrap().to_string(),
                f("delivered_kwh"),
                f("returned_kwh"),
                f("delivered_tariff1_kwh"),
                f("delivered_tariff2_kwh"),
                f("returned_tariff1_kwh"),
                f("returned_tariff2_kwh"),
                u["samples"].as_i64().unwrap(),
            )
        })
        .collect()
}

#[tokio::test]
async fn energy_usage_from_meter_counters() {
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
    let (s, body) = get(&app, "/api/v1/energy/usage").await;
    assert_eq!((s, body), (StatusCode::OK, serde_json::json!([])), "no readings yet");

    // Five telegrams (Amsterdam winter time, UTC+1):
    //   09:59:58  start
    //   10:00:08  +0.5 delivered T1
    //   10:59:58  +0.5 delivered T1, +0.1 returned T1
    //   11:00:02  +0.5 delivered T2
    //   00:00:10 next day  +1.0 delivered T2, +1.0 returned T2
    let raw = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/telegrams/energy_capture.txt")).unwrap();
    let (tx, rx) = mpsc::channel(16);
    let worker = tokio::spawn(process(rx, db.clone(), shared.clone(), Duration::ZERO));
    for f in Framer::new().push(&raw) {
        tx.send(f).await.unwrap();
    }
    drop(tx);
    worker.await.unwrap();
    assert_eq!(shared.status().stored, 5);

    let h = |t: &str| t.to_string();
    // Hourly. The first hour has a single reading, so nothing to count yet.
    let (s, body) = get(&app, "/api/v1/energy/usage?bucket=hour").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(
        rows(&body),
        vec![
            (h("2023-12-01T08:00:00Z"), 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1),
            (h("2023-12-01T09:00:00Z"), 1.0, 0.1, 1.0, 0.0, 0.1, 0.0, 2),
            (h("2023-12-01T10:00:00Z"), 0.5, 0.0, 0.0, 0.5, 0.0, 0.0, 1),
            (h("2023-12-01T23:00:00Z"), 1.0, 1.0, 0.0, 1.0, 0.0, 1.0, 1),
        ]
    );
    assert_eq!(body[1]["period_end"], "2023-12-01T10:00:00Z");
    assert_eq!(body[1]["net_kwh"], 0.9);
    assert_eq!(body[3]["net_kwh"], 0.0);

    // Daily in Amsterdam: the first day counts from its own first reading.
    let (_, body) = get(&app, "/api/v1/energy/usage").await;
    assert_eq!(
        rows(&body),
        vec![
            (h("2023-11-30T23:00:00Z"), 1.5, 0.1, 1.0, 0.5, 0.1, 0.0, 4),
            (h("2023-12-01T23:00:00Z"), 1.0, 1.0, 0.0, 1.0, 0.0, 1.0, 1),
        ]
    );
    assert_eq!(body[0]["period_end"], "2023-12-01T23:00:00Z");

    // In UTC all five readings fall on 1 December.
    let (_, body) = get(&app, "/api/v1/energy/usage?tz=UTC&bucket=month").await;
    assert_eq!(rows(&body), vec![(h("2023-12-01T00:00:00Z"), 2.5, 1.1, 1.0, 1.5, 0.1, 1.0, 5)]);
    assert_eq!(body[0]["period_end"], "2024-01-01T00:00:00Z");

    // From 10:30 local, mid-hour: the 10:00:08 reading before `from` is the
    // starting point, so the 10:00 hour counts only what came after it.
    let (_, body) = get(&app, "/api/v1/energy/usage?bucket=hour&from=2023-12-01T09:30:00Z&order=desc").await;
    assert_eq!(
        rows(&body),
        vec![
            (h("2023-12-01T23:00:00Z"), 1.0, 1.0, 0.0, 1.0, 0.0, 1.0, 1),
            (h("2023-12-01T10:00:00Z"), 0.5, 0.0, 0.0, 0.5, 0.0, 0.0, 1),
            (h("2023-12-01T09:00:00Z"), 0.5, 0.1, 0.5, 0.0, 0.1, 0.0, 1),
        ]
    );

    // `to` is inclusive of a reading exactly at the bound; `limit` applies to periods.
    let (_, body) = get(&app, "/api/v1/energy/usage?bucket=hour&to=2023-12-01T10:00:02Z&limit=1&order=desc").await;
    assert_eq!(rows(&body), vec![(h("2023-12-01T10:00:00Z"), 0.5, 0.0, 0.0, 0.5, 0.0, 0.0, 1)]);

    let (s, _) = get(&app, "/api/v1/energy/usage?tz=Mars/Olympus").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}
