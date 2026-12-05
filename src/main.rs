use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Context;
use clap::{Parser, Subcommand};

use p1api::config::Config;
use p1api::{daemon, db, telegram};

/// Read DSMR 5.0.2 telegrams from a P1 port, store them in Postgres and
/// serve them over a REST API.
#[derive(Debug, Parser)]
#[command(name = "p1api", version, about)]
struct Cli {
    #[command(flatten)]
    config: Config,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Start the service (as a background daemon unless --foreground).
    Start {
        /// Stay in the foreground and log to the terminal (for systemd or Docker).
        #[arg(long, short)]
        foreground: bool,
    },
    /// Stop the running daemon.
    Stop {
        /// Seconds to wait for a clean shutdown.
        #[arg(long, default_value_t = 10)]
        timeout: u64,
    },
    /// Stop, then start the daemon.
    Restart {
        #[arg(long, default_value_t = 10)]
        timeout: u64,
    },
    /// Show whether the daemon is running, with live statistics.
    Status,
    /// Apply database migrations and exit.
    Migrate,
    /// Parse a telegram file and print it as JSON (for checking a capture).
    Parse {
        file: PathBuf,
        /// Do not reject telegrams with a bad CRC.
        #[arg(long)]
        no_crc: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    let cfg = cli.config;
    match cli.command {
        Command::Start { foreground: true } => daemon::run_foreground(cfg)?,
        Command::Start { foreground: false } => daemon::start_daemon(cfg)?,
        Command::Stop { timeout } => daemon::stop(&cfg, Duration::from_secs(timeout))?,
        Command::Restart { timeout } => {
            daemon::stop(&cfg, Duration::from_secs(timeout))?;
            daemon::start_daemon(cfg)?;
        }
        Command::Status => {
            if !daemon::status(&cfg)? {
                // Exit code 3 means "not running", as with LSB init scripts.
                return Ok(ExitCode::from(3));
            }
        }
        Command::Migrate => {
            let url = cfg.require_database_url()?.to_string();
            tokio::runtime::Runtime::new()?.block_on(async {
                let db = db::Db::connect(&url).await.context("cannot connect to Postgres")?;
                db.migrate().await.context("migration failed")?;
                println!("database is up to date");
                anyhow::Ok(())
            })?;
        }
        Command::Parse { file, no_crc } => {
            let data = std::fs::read(&file).with_context(|| format!("cannot read {}", file.display()))?;
            let mut frames = p1api::framer::Framer::new().push(&data);
            if frames.is_empty() {
                frames.push(data);
            }
            let mut failed = false;
            for frame in frames {
                let parsed = if no_crc { telegram::parse_unchecked(&frame) } else { telegram::parse(&frame) };
                match parsed {
                    Ok(r) => println!("{}", serde_json::to_string_pretty(&r)?),
                    Err(e) => {
                        eprintln!("invalid telegram: {e}");
                        failed = true;
                    }
                }
            }
            if failed {
                return Ok(ExitCode::FAILURE);
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}
