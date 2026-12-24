pub mod config;
pub mod i18n;
pub mod jid;
pub mod logger;
pub mod messages;
pub mod redact;
pub mod sysinfo;

pub use config::{BotConfig, LoginMethod, normalize_digits, normalize_phone_digits};
pub use i18n::Lang;
pub use jid::{is_lid_converted, is_lid_like_jid, parse_target_jid};
pub use logger::init_logging;
pub use redact::redact_log;
pub use sysinfo::{SystemStats, collect_stats, format_bytes, rss_kb};

use std::io::Read;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn format_duration(secs: u64) -> String {
    let d = secs / 86_400;
    let h = (secs % 86_400) / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    let mut parts = Vec::new();
    if d > 0 {
        parts.push(format!("{d}h"));
    }
    if h > 0 {
        parts.push(format!("{h}j"));
    }
    if m > 0 {
        parts.push(format!("{m}m"));
    }
    parts.push(format!("{s}d"));
    parts.join(" ")
}

pub fn find_binary(name: &str, env_key: &str) -> Option<String> {
    if !env_key.is_empty()
        && let Ok(p) = std::env::var(env_key)
        && !p.trim().is_empty()
        && std::path::Path::new(p.trim()).exists()
    {
        return Some(p.trim().to_owned());
    }
    let checker = if cfg!(windows) { "where" } else { "which" };
    if let Ok(out) = Command::new(checker).arg(name).output()
        && out.status.success()
    {
        let stdout = String::from_utf8_lossy(&out.stdout);
        if let Some(first) = stdout.lines().map(str::trim).find(|s| !s.is_empty()) {
            return Some(first.to_owned());
        }
    }
    None
}

pub fn run_command_with_timeout(
    mut command: Command,
    timeout: Duration,
) -> std::io::Result<(Vec<u8>, Vec<u8>, Option<ExitStatus>, bool)> {
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let mut stdout_handle = child.stdout.take();
    let mut stderr_handle = child.stderr.take();
    let started = Instant::now();
    let mut timed_out = false;

    let (stdout_buf, stderr_buf, status) = std::thread::scope(|scope| {
        let out_t = scope.spawn(move || {
            let mut buf = Vec::new();
            if let Some(ref mut out) = stdout_handle {
                let _ = out.read_to_end(&mut buf);
            }
            buf
        });
        let err_t = scope.spawn(move || {
            let mut buf = Vec::new();
            if let Some(ref mut err) = stderr_handle {
                let _ = err.read_to_end(&mut buf);
            }
            buf
        });

        let status = loop {
            if let Some(st) = child.try_wait()? {
                break Some(st);
            }
            if started.elapsed() >= timeout {
                timed_out = true;
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(25));
        };

        Ok::<_, std::io::Error>((
            out_t.join().unwrap_or_default(),
            err_t.join().unwrap_or_default(),
            status,
        ))
    })?;

    Ok((stdout_buf, stderr_buf, status, timed_out))
}
