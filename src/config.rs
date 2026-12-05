//! Runtime configuration, shared by the CLI and the service.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use clap::Args;

use crate::source::Source;

#[derive(Debug, Clone, Args)]
pub struct Config {
    /// Postgres connection string.
    #[arg(long, env = "DATABASE_URL", global = true)]
    pub database_url: Option<String>,

    /// Serial device of the P1 port (usually a USB-to-P1 cable).
    #[arg(long, env = "P1API_SERIAL_PORT", default_value = "/dev/ttyUSB0", global = true)]
    pub serial_port: String,

    /// Baud rate. DSMR 5 meters use 115200 (8N1).
    #[arg(long, env = "P1API_BAUD", default_value_t = 115_200, global = true)]
    pub baud: u32,

    /// Replay telegrams from this file instead of reading the serial port.
    #[arg(long, env = "P1API_REPLAY", global = true)]
    pub replay: Option<PathBuf>,

    /// Milliseconds between replayed telegrams.
    #[arg(long, env = "P1API_REPLAY_INTERVAL_MS", default_value_t = 1000, global = true)]
    pub replay_interval_ms: u64,

    /// Address the REST API listens on.
    #[arg(long, env = "P1API_LISTEN", default_value = "127.0.0.1:8080", global = true)]
    pub listen: SocketAddr,

    /// Store at most one reading per this many seconds (0 stores every
    /// telegram; the meter sends one per second).
    #[arg(long, env = "P1API_STORE_INTERVAL_SECS", default_value_t = 0, global = true)]
    pub store_interval_secs: u64,

    /// PID file used by start, stop and status.
    #[arg(long, env = "P1API_PID_FILE", default_value = "/tmp/p1api.pid", global = true)]
    pub pid_file: PathBuf,

    /// Log file for the daemon.
    #[arg(long, env = "P1API_LOG_FILE", default_value = "/tmp/p1api.log", global = true)]
    pub log_file: PathBuf,
}

impl Config {
    pub fn source(&self) -> Source {
        match &self.replay {
            Some(path) => Source::Replay {
                path: path.clone(),
                interval: Duration::from_millis(self.replay_interval_ms.max(1)),
            },
            None => Source::Serial { path: self.serial_port.clone(), baud: self.baud },
        }
    }

    pub fn store_interval(&self) -> Duration {
        Duration::from_secs(self.store_interval_secs)
    }

    pub fn require_database_url(&self) -> anyhow::Result<&str> {
        self.database_url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("no database configured: pass --database-url or set DATABASE_URL"))
    }

    /// Make relative paths absolute so they still work after the daemon
    /// changes its working directory.
    pub fn absolutize(&mut self) -> anyhow::Result<()> {
        let cwd = std::env::current_dir()?;
        for p in [&mut self.pid_file, &mut self.log_file] {
            if p.is_relative() {
                *p = cwd.join(&*p);
            }
        }
        if let Some(p) = &mut self.replay {
            if p.is_relative() {
                *p = cwd.join(&*p);
            }
        }
        Ok(())
    }
}
