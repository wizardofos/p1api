//! State shared between the reader, the processor and the HTTP API.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};

use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::telegram::Reading;

#[derive(Debug, Default)]
pub struct Metrics {
    pub telegrams_received: AtomicU64,
    pub telegrams_valid: AtomicU64,
    pub crc_errors: AtomicU64,
    pub parse_errors: AtomicU64,
    pub stored: AtomicU64,
    pub store_errors: AtomicU64,
    pub bytes_discarded: AtomicU64,
    /// Gas captures (one per 5 minutes) stored.
    pub gas_stored: AtomicU64,
}

impl Metrics {
    pub fn inc(counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

/// The most recent valid reading, kept in memory so `/readings/latest`
/// works even when storage is throttled or the database is down.
#[derive(Debug, Clone, Serialize)]
pub struct Latest {
    /// Database id, when this reading was stored.
    pub id: Option<i64>,
    pub received_at: DateTime<Utc>,
    #[serde(flatten)]
    pub reading: Reading,
}

#[derive(Debug)]
pub struct SharedState {
    pub started_at: DateTime<Utc>,
    pub source: String,
    pub source_connected: AtomicBool,
    pub metrics: Metrics,
    latest: RwLock<Option<Latest>>,
    last_error: Mutex<Option<(DateTime<Utc>, String)>>,
}

impl SharedState {
    pub fn new(source: impl Into<String>) -> Self {
        Self {
            started_at: Utc::now(),
            source: source.into(),
            source_connected: AtomicBool::new(false),
            metrics: Metrics::default(),
            latest: RwLock::new(None),
            last_error: Mutex::new(None),
        }
    }

    pub fn set_latest(&self, latest: Latest) {
        *self.latest.write().unwrap() = Some(latest);
    }

    pub fn latest(&self) -> Option<Latest> {
        self.latest.read().unwrap().clone()
    }

    pub fn set_error(&self, msg: impl Into<String>) {
        *self.last_error.lock().unwrap() = Some((Utc::now(), msg.into()));
    }

    pub fn status(&self) -> StatusReport {
        let m = &self.metrics;
        let get = |c: &AtomicU64| c.load(Ordering::Relaxed);
        let last_error = self.last_error.lock().unwrap().clone();
        StatusReport {
            version: env!("CARGO_PKG_VERSION"),
            pid: std::process::id(),
            started_at: self.started_at,
            uptime_seconds: (Utc::now() - self.started_at).num_seconds(),
            source: self.source.clone(),
            source_connected: self.source_connected.load(Ordering::Relaxed),
            last_telegram_at: self.latest.read().unwrap().as_ref().map(|l| l.received_at),
            telegrams_received: get(&m.telegrams_received),
            telegrams_valid: get(&m.telegrams_valid),
            crc_errors: get(&m.crc_errors),
            parse_errors: get(&m.parse_errors),
            stored: get(&m.stored),
            store_errors: get(&m.store_errors),
            gas_stored: get(&m.gas_stored),
            bytes_discarded: get(&m.bytes_discarded),
            last_error_at: last_error.as_ref().map(|e| e.0),
            last_error: last_error.map(|e| e.1),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct StatusReport {
    pub version: &'static str,
    pub pid: u32,
    pub started_at: DateTime<Utc>,
    pub uptime_seconds: i64,
    pub source: String,
    pub source_connected: bool,
    pub last_telegram_at: Option<DateTime<Utc>>,
    pub telegrams_received: u64,
    pub telegrams_valid: u64,
    pub crc_errors: u64,
    pub parse_errors: u64,
    pub stored: u64,
    pub store_errors: u64,
    pub gas_stored: u64,
    pub bytes_discarded: u64,
    pub last_error_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
}
