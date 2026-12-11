//! REST API (Axum).
//!
//! | Method | Path                          | Description                                   |
//! |--------|-------------------------------|-----------------------------------------------|
//! | GET    | /api/v1/health                | Liveness and database reachability            |
//! | GET    | /api/v1/status                | Reader statistics (telegrams, CRC errors, …)  |
//! | GET    | /api/v1/readings/latest       | Most recent valid reading                     |
//! | GET    | /api/v1/readings              | Stored readings, `from`/`to`/`limit`/`order`  |
//! | GET    | /api/v1/readings/{id}         | One stored reading                            |
//! | GET    | /api/v1/readings/{id}/raw     | The raw telegram as received                  |
//! | GET    | /api/v1/mbus                  | M-Bus values (gas, water…), `channel` filter  |
//! | GET    | /api/v1/gas                   | Gas captures (one per 5 minutes)              |
//! | GET    | /api/v1/gas/latest            | Newest gas capture per meter, with flow       |
//! | GET    | /api/v1/gas/usage             | Gas used per hour/day/week/month/year         |
//! | GET    | /api/v1/energy/usage          | kWh used and returned per period              |

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, FixedOffset};
use serde::Deserialize;
use serde_json::json;
use tower_http::trace::TraceLayer;

use crate::db::{Bucket, Db, RangeQuery};
use crate::state::SharedState;

pub const DEFAULT_LIMIT: i64 = 100;
pub const MAX_LIMIT: i64 = 10_000;

#[derive(Clone)]
pub struct AppState {
    pub db: Db,
    pub shared: Arc<SharedState>,
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/v1/health", get(health))
        .route("/api/v1/status", get(status))
        .route("/api/v1/readings", get(list_readings))
        .route("/api/v1/readings/latest", get(latest))
        .route("/api/v1/readings/{id}", get(get_reading))
        .route("/api/v1/readings/{id}/raw", get(get_raw))
        .route("/api/v1/mbus", get(list_mbus))
        .route("/api/v1/gas", get(list_gas))
        .route("/api/v1/gas/latest", get(latest_gas))
        .route("/api/v1/gas/usage", get(gas_usage))
        .route("/api/v1/energy/usage", get(energy_usage))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

pub enum ApiError {
    NotFound,
    BadRequest(String),
    Db(sqlx::Error),
}

impl From<sqlx::Error> for ApiError {
    fn from(e: sqlx::Error) -> Self {
        ApiError::Db(e)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (code, msg) = match self {
            ApiError::NotFound => (StatusCode::NOT_FOUND, "not found".to_string()),
            ApiError::BadRequest(m) => (StatusCode::BAD_REQUEST, m),
            ApiError::Db(e) => {
                tracing::error!("database error: {e}");
                (StatusCode::SERVICE_UNAVAILABLE, "database unavailable".to_string())
            }
        };
        (code, Json(json!({ "error": msg }))).into_response()
    }
}

async fn health(State(s): State<AppState>) -> impl IntoResponse {
    let db = s.db.ping().await;
    let code = if db { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    (code, Json(json!({ "status": if db { "ok" } else { "degraded" }, "database": db })))
}

async fn status(State(s): State<AppState>) -> impl IntoResponse {
    Json(s.shared.status())
}

#[derive(Debug, Deserialize)]
pub struct ObjectsParam {
    /// Include every raw COSEM object in the response.
    #[serde(default)]
    pub objects: bool,
}

async fn latest(State(s): State<AppState>, Query(p): Query<ObjectsParam>) -> Result<Response, ApiError> {
    if let Some(mut l) = s.shared.latest() {
        if !p.objects {
            l.reading.objects.clear();
        }
        return Ok(Json(l).into_response());
    }
    // Nothing received since start: fall back to the newest stored reading.
    match s.db.latest().await? {
        Some(mut r) => {
            if !p.objects {
                r.reading.objects.clear();
            }
            Ok(Json(r).into_response())
        }
        None => Err(ApiError::NotFound),
    }
}

#[derive(Debug, Deserialize)]
pub struct ListParams {
    /// RFC 3339 timestamp, inclusive.
    pub from: Option<String>,
    /// RFC 3339 timestamp, exclusive.
    pub to: Option<String>,
    pub limit: Option<i64>,
    /// `asc` (default) or `desc`.
    pub order: Option<String>,
    pub channel: Option<i16>,
    #[serde(default)]
    pub objects: bool,
    /// Usage only: hour, day (default), week, month or year.
    pub bucket: Option<String>,
    /// Usage only: IANA time zone for period boundaries, default Europe/Amsterdam.
    pub tz: Option<String>,
}

impl ListParams {
    fn range(&self) -> Result<RangeQuery, ApiError> {
        let parse = |name: &str, v: &Option<String>| -> Result<Option<DateTime<FixedOffset>>, ApiError> {
            v.as_deref()
                .map(|s| {
                    DateTime::parse_from_rfc3339(s)
                        .map_err(|e| ApiError::BadRequest(format!("invalid `{name}` (expected RFC 3339): {e}")))
                })
                .transpose()
        };
        let limit = self.limit.unwrap_or(DEFAULT_LIMIT);
        if !(1..=MAX_LIMIT).contains(&limit) {
            return Err(ApiError::BadRequest(format!("`limit` must be between 1 and {MAX_LIMIT}")));
        }
        let descending = match self.order.as_deref() {
            None | Some("asc") => false,
            Some("desc") => true,
            Some(o) => return Err(ApiError::BadRequest(format!("invalid `order` {o:?}, use asc or desc"))),
        };
        Ok(RangeQuery { from: parse("from", &self.from)?, to: parse("to", &self.to)?, limit, descending })
    }
}

async fn list_readings(State(s): State<AppState>, Query(p): Query<ListParams>) -> Result<Response, ApiError> {
    let q = p.range()?;
    let mut rows = s.db.list(&q).await?;
    if !p.objects {
        rows.iter_mut().for_each(|r| r.reading.objects.clear());
    }
    Ok(Json(rows).into_response())
}

async fn get_reading(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Query(p): Query<ObjectsParam>,
) -> Result<Response, ApiError> {
    let mut r = s.db.get(id).await?.ok_or(ApiError::NotFound)?;
    if !p.objects {
        r.reading.objects.clear();
    }
    Ok(Json(r).into_response())
}

async fn get_raw(State(s): State<AppState>, Path(id): Path<i64>) -> Result<Response, ApiError> {
    let raw = s.db.raw(id).await?.ok_or(ApiError::NotFound)?;
    Ok(([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], raw).into_response())
}

async fn list_mbus(State(s): State<AppState>, Query(p): Query<ListParams>) -> Result<Response, ApiError> {
    let q = p.range()?;
    Ok(Json(s.db.list_mbus(p.channel, &q).await?).into_response())
}

async fn list_gas(State(s): State<AppState>, Query(p): Query<ListParams>) -> Result<Response, ApiError> {
    let q = p.range()?;
    Ok(Json(s.db.list_gas(p.channel, &q).await?).into_response())
}

async fn latest_gas(State(s): State<AppState>) -> Result<Response, ApiError> {
    let latest = s.db.latest_gas().await?;
    if latest.is_empty() {
        return Err(ApiError::NotFound);
    }
    Ok(Json(latest).into_response())
}

pub const DEFAULT_TIMEZONE: &str = "Europe/Amsterdam";

impl ListParams {
    /// Range, bucket and time zone for the usage endpoints.
    async fn usage(&self, db: &Db) -> Result<(RangeQuery, Bucket, &str), ApiError> {
        let q = self.range()?;
        let bucket: Bucket = self.bucket.as_deref().unwrap_or("day").parse().map_err(ApiError::BadRequest)?;
        let tz = self.tz.as_deref().unwrap_or(DEFAULT_TIMEZONE);
        if !db.is_valid_timezone(tz).await? {
            return Err(ApiError::BadRequest(format!("unknown time zone {tz:?}")));
        }
        Ok((q, bucket, tz))
    }
}

async fn gas_usage(State(s): State<AppState>, Query(p): Query<ListParams>) -> Result<Response, ApiError> {
    let (q, bucket, tz) = p.usage(&s.db).await?;
    Ok(Json(s.db.gas_usage(p.channel, bucket, tz, &q).await?).into_response())
}

async fn energy_usage(State(s): State<AppState>, Query(p): Query<ListParams>) -> Result<Response, ApiError> {
    let (q, bucket, tz) = p.usage(&s.db).await?;
    Ok(Json(s.db.energy_usage(bucket, tz, &q).await?).into_response())
}
