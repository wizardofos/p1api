//! The long-running service: reader task, processor task and HTTP server.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use chrono::Utc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::api::{self, AppState};
use crate::config::Config;
use crate::db::Db;
use crate::source;
use crate::state::{Latest, Metrics, SharedState};
use crate::telegram::{self, ParseError};

pub async fn run(cfg: Config) -> anyhow::Result<()> {
    let url = cfg.require_database_url()?;
    let db = Db::connect(url).await.context("cannot connect to Postgres")?;
    db.migrate().await.context("database migration failed")?;

    let src = cfg.source();
    let shared = Arc::new(SharedState::new(src.describe()));
    let cancel = CancellationToken::new();
    let (tx, rx) = mpsc::channel::<Vec<u8>>(64);

    let reader = tokio::spawn(source::run(src, tx, shared.clone(), cancel.clone()));
    let processor = tokio::spawn(process(rx, db.clone(), shared.clone(), cfg.store_interval()));

    let listener = tokio::net::TcpListener::bind(cfg.listen)
        .await
        .with_context(|| format!("cannot listen on {}", cfg.listen))?;
    tracing::info!(listen = %cfg.listen, source = %shared.source, "p1api started");

    let app = api::router(AppState { db, shared });
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal(cancel.clone()))
        .await?;

    cancel.cancel();
    let _ = reader.await;
    let _ = processor.await;
    tracing::info!("p1api stopped");
    Ok(())
}

async fn shutdown_signal(cancel: CancellationToken) {
    let ctrl_c = tokio::signal::ctrl_c();
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("install SIGTERM handler");
    tokio::select! {
        _ = ctrl_c => tracing::info!("received SIGINT"),
        _ = term.recv() => tracing::info!("received SIGTERM"),
        _ = cancel.cancelled() => {}
    }
    cancel.cancel();
}

/// Validate, parse and store each telegram.
pub async fn process(mut rx: mpsc::Receiver<Vec<u8>>, db: Db, state: Arc<SharedState>, store_interval: Duration) {
    let m = &state.metrics;
    let mut last_stored: Option<chrono::DateTime<Utc>> = None;
    while let Some(raw) = rx.recv().await {
        Metrics::inc(&m.telegrams_received);
        let reading = match telegram::parse(&raw) {
            Ok(r) => r,
            Err(e) => {
                if matches!(e, ParseError::CrcMismatch { .. }) {
                    Metrics::inc(&m.crc_errors);
                } else {
                    Metrics::inc(&m.parse_errors);
                }
                tracing::warn!("dropping telegram: {e}");
                state.set_error(e.to_string());
                continue;
            }
        };
        Metrics::inc(&m.telegrams_valid);
        let received_at = Utc::now();

        let due = match last_stored {
            None => true,
            Some(t) => (received_at - t).to_std().unwrap_or_default() >= store_interval,
        };
        let mut id = None;
        if due {
            let raw_text = String::from_utf8_lossy(&raw);
            match db.insert(&reading, &raw_text, received_at).await {
                Ok(new_id) => {
                    id = Some(new_id);
                    last_stored = Some(received_at);
                    Metrics::inc(&m.stored);
                }
                Err(e) => {
                    Metrics::inc(&m.store_errors);
                    tracing::error!("cannot store reading: {e}");
                    state.set_error(format!("store failed: {e}"));
                }
            }
        }
        state.set_latest(Latest { id, received_at, reading });
    }
}
