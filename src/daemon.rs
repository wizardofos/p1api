//! Process control for `p1api start | stop | status`.
//!
//! `start` forks into the background (double fork, new session), writes and
//! locks a PID file, redirects output to the log file and then starts the
//! Tokio runtime. The parent waits until the API answers so it can report
//! whether startup worked. `stop` sends SIGTERM and waits for exit.

use std::fs::{self, OpenOptions};
use std::net::SocketAddr;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{bail, Context};
use daemonize::{Daemonize, Outcome};
use nix::sys::signal::{kill, Signal};
use nix::unistd::Pid;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::config::Config;

/// Read the PID file; `Ok(None)` when it does not exist.
pub fn read_pid(path: &Path) -> anyhow::Result<Option<i32>> {
    match fs::read_to_string(path) {
        Ok(s) => {
            let pid = s.trim().parse().with_context(|| format!("invalid PID file {}", path.display()))?;
            Ok(Some(pid))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
    }
}

pub fn is_running(pid: i32) -> bool {
    // Signal 0 checks for existence without sending anything.
    matches!(kill(Pid::from_raw(pid), None), Ok(()) | Err(nix::errno::Errno::EPERM))
}

/// The PID of the running daemon, cleaning up a stale PID file.
pub fn running_pid(pid_file: &Path) -> anyhow::Result<Option<i32>> {
    match read_pid(pid_file)? {
        Some(pid) if is_running(pid) => Ok(Some(pid)),
        Some(_) => {
            let _ = fs::remove_file(pid_file);
            Ok(None)
        }
        None => Ok(None),
    }
}

/// Run the service in the foreground (used by `start --foreground`).
pub fn run_foreground(cfg: Config) -> anyhow::Result<()> {
    init_logging(true);
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(crate::service::run(cfg))
}

/// Start the service as a background daemon.
pub fn start_daemon(mut cfg: Config) -> anyhow::Result<()> {
    cfg.absolutize()?;
    cfg.require_database_url()?;
    if let Some(pid) = running_pid(&cfg.pid_file)? {
        bail!("p1api is already running (pid {pid})");
    }

    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&cfg.log_file)
        .with_context(|| format!("cannot open log file {}", cfg.log_file.display()))?;
    let log_err = log.try_clone()?;
    let cwd = std::env::current_dir()?;

    let daemon = Daemonize::new()
        .pid_file(&cfg.pid_file)
        .working_directory(cwd)
        .umask(0o027)
        .stdout(log)
        .stderr(log_err);

    match daemon.execute() {
        Outcome::Parent(Ok(_)) => wait_for_startup(&cfg),
        Outcome::Parent(Err(e)) => bail!("cannot start daemon: {e}"),
        Outcome::Child(Ok(_)) => {
            init_logging(false);
            let pid_file = cfg.pid_file.clone();
            let result = tokio::runtime::Runtime::new()
                .map_err(anyhow::Error::from)
                .and_then(|rt| rt.block_on(crate::service::run(cfg)));
            if let Err(e) = &result {
                // Leave the PID file: the waiting parent sees a dead PID and
                // reports the failure at once. It is cleaned up on next start.
                tracing::error!("p1api exited with error: {e:#}");
                std::process::exit(1);
            }
            let _ = fs::remove_file(&pid_file);
            std::process::exit(0);
        }
        Outcome::Child(Err(e)) => {
            // Output already goes to the log file at this point.
            eprintln!("daemonize failed: {e}");
            std::process::exit(1);
        }
    }
}

/// In the parent: poll until the daemon answers on its listen address, or
/// report failure with a pointer to the log.
fn wait_for_startup(cfg: &Config) -> anyhow::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(15);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let mut seen_pid = None;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(250));
        let pid = read_pid(&cfg.pid_file).ok().flatten();
        if let Some(p) = pid {
            seen_pid = Some(p);
            if !is_running(p) {
                break;
            }
        } else if seen_pid.is_some() {
            // The daemon removed its PID file: it exited.
            break;
        }
        if let Some(pid) = seen_pid.filter(|_| rt.block_on(http_get(cfg.listen, "/api/v1/health")).is_ok()) {
            println!(
                "p1api started (pid {pid}), API on http://{}, logs in {}",
                cfg.listen,
                cfg.log_file.display()
            );
            return Ok(());
        }
    }
    bail!("p1api did not start; see {} for details", cfg.log_file.display())
}

/// Send SIGTERM and wait for the daemon to exit.
pub fn stop(cfg: &Config, timeout: Duration) -> anyhow::Result<()> {
    let Some(pid) = running_pid(&cfg.pid_file)? else {
        println!("p1api is not running");
        return Ok(());
    };
    kill(Pid::from_raw(pid), Signal::SIGTERM).with_context(|| format!("cannot signal pid {pid}"))?;
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !is_running(pid) {
            let _ = fs::remove_file(&cfg.pid_file);
            println!("p1api stopped (pid {pid})");
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!("p1api (pid {pid}) did not stop within {timeout:?}; use `kill -9 {pid}` if needed")
}

/// Print whether the daemon runs and, if so, its live statistics.
pub fn status(cfg: &Config) -> anyhow::Result<bool> {
    let Some(pid) = running_pid(&cfg.pid_file)? else {
        println!("p1api is not running");
        return Ok(false);
    };
    println!("p1api is running (pid {pid})");
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    match rt.block_on(http_get(cfg.listen, "/api/v1/status")) {
        Ok(body) => match serde_json::from_str::<serde_json::Value>(&body) {
            Ok(v) => println!("{}", serde_json::to_string_pretty(&v)?),
            Err(_) => println!("{body}"),
        },
        Err(e) => println!("API on {} is not answering: {e}", cfg.listen),
    }
    Ok(true)
}

/// Minimal HTTP/1.1 GET, enough to talk to our own API without pulling in
/// an HTTP client. Returns the body of a 2xx response.
pub async fn http_get(addr: SocketAddr, path: &str) -> anyhow::Result<String> {
    let mut target = addr;
    if target.ip().is_unspecified() {
        target.set_ip(if addr.is_ipv4() { [127, 0, 0, 1].into() } else { std::net::Ipv6Addr::LOCALHOST.into() });
    }
    let fut = async {
        let mut s = tokio::net::TcpStream::connect(target).await?;
        let req = format!("GET {path} HTTP/1.1\r\nHost: {target}\r\nConnection: close\r\n\r\n");
        s.write_all(req.as_bytes()).await?;
        let mut resp = Vec::new();
        s.read_to_end(&mut resp).await?;
        anyhow::Ok(String::from_utf8_lossy(&resp).into_owned())
    };
    let resp = tokio::time::timeout(Duration::from_secs(3), fut).await.context("timed out")??;
    let (head, body) = resp.split_once("\r\n\r\n").context("malformed HTTP response")?;
    let status_line = head.lines().next().unwrap_or_default();
    let ok = status_line.split_whitespace().nth(1).is_some_and(|c| c.starts_with('2'));
    if !ok {
        bail!("{status_line}");
    }
    Ok(body.to_string())
}

pub fn init_logging(ansi: bool) {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,sqlx=warn"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).with_ansi(ansi).try_init();
}
