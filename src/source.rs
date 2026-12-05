//! Telegram sources: the P1 serial port, or a file replayed in a loop for
//! development without a meter.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;
use tokio_serial::{DataBits, FlowControl, Parity, SerialPortBuilderExt, StopBits};
use tokio_util::sync::CancellationToken;

use crate::framer::Framer;
use crate::state::SharedState;

#[derive(Debug, Clone)]
pub enum Source {
    /// DSMR 5: 115200 baud, 8N1 (section 6.1).
    Serial { path: String, baud: u32 },
    /// Replay the telegrams found in a file, one per `interval`.
    Replay { path: PathBuf, interval: Duration },
}

impl Source {
    pub fn describe(&self) -> String {
        match self {
            Source::Serial { path, baud } => format!("serial:{path}@{baud}"),
            Source::Replay { path, .. } => format!("replay:{}", path.display()),
        }
    }
}

/// Read telegrams until `cancel` fires, sending each complete frame on `tx`.
pub async fn run(source: Source, tx: mpsc::Sender<Vec<u8>>, state: Arc<SharedState>, cancel: CancellationToken) {
    match source {
        Source::Serial { path, baud } => run_serial(&path, baud, tx, state, cancel).await,
        Source::Replay { path, interval } => run_replay(path, interval, tx, state, cancel).await,
    }
}

async fn run_serial(path: &str, baud: u32, tx: mpsc::Sender<Vec<u8>>, state: Arc<SharedState>, cancel: CancellationToken) {
    let mut backoff = Duration::from_secs(1);
    loop {
        let port = tokio_serial::new(path, baud)
            .data_bits(DataBits::Eight)
            .parity(Parity::None)
            .stop_bits(StopBits::One)
            .flow_control(FlowControl::None)
            .open_native_async();
        let mut port = match port {
            Ok(p) => {
                tracing::info!(%path, baud, "serial port opened");
                state.source_connected.store(true, Ordering::Relaxed);
                backoff = Duration::from_secs(1);
                p
            }
            Err(e) => {
                let msg = format!("cannot open {path}: {e}");
                tracing::warn!("{msg}; retrying in {backoff:?}");
                state.set_error(msg);
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(backoff) => {}
                }
                backoff = (backoff * 2).min(Duration::from_secs(30));
                continue;
            }
        };

        let mut framer = Framer::new();
        let mut buf = [0u8; 1024];
        loop {
            let n = tokio::select! {
                _ = cancel.cancelled() => return,
                r = port.read(&mut buf) => r,
            };
            match n {
                Ok(0) => {
                    state.set_error(format!("{path}: end of stream"));
                    break;
                }
                Ok(n) => {
                    let before = framer.discarded;
                    for frame in framer.push(&buf[..n]) {
                        if tx.send(frame).await.is_err() {
                            return;
                        }
                    }
                    state
                        .metrics
                        .bytes_discarded
                        .fetch_add(framer.discarded - before, Ordering::Relaxed);
                }
                Err(e) => {
                    let msg = format!("read error on {path}: {e}");
                    tracing::warn!("{msg}");
                    state.set_error(msg);
                    break;
                }
            }
        }
        state.source_connected.store(false, Ordering::Relaxed);
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tokio::time::sleep(backoff) => {}
        }
    }
}

async fn run_replay(path: PathBuf, interval: Duration, tx: mpsc::Sender<Vec<u8>>, state: Arc<SharedState>, cancel: CancellationToken) {
    let data = match tokio::fs::read(&path).await {
        Ok(d) => d,
        Err(e) => {
            let msg = format!("cannot read replay file {}: {e}", path.display());
            tracing::error!("{msg}");
            state.set_error(msg);
            return;
        }
    };
    let frames = Framer::new().push(&data);
    if frames.is_empty() {
        let msg = format!("no telegrams found in {}", path.display());
        tracing::error!("{msg}");
        state.set_error(msg);
        return;
    }
    tracing::info!(count = frames.len(), file = %path.display(), "replaying telegrams");
    state.source_connected.store(true, Ordering::Relaxed);
    let mut ticker = tokio::time::interval(interval);
    for frame in frames.iter().cycle() {
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = ticker.tick() => {}
        }
        if tx.send(frame.clone()).await.is_err() {
            return;
        }
    }
}
