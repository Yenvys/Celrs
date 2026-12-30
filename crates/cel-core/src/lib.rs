pub mod config;
pub mod jid;
pub mod logger;
pub mod messages;
pub mod redact;
pub mod sysinfo;

pub use config::{BotConfig, LoginMethod, normalize_digits, normalize_phone_digits};
pub use jid::{is_lid_converted, is_lid_like_jid, parse_target_jid};
pub use logger::init_logging;
pub use redact::redact_log;
pub use sysinfo::{
    SystemStats, collect_stats, format_bytes, network_bytes, os_name, root_disk_is_ssd, rss_kb,
};

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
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

/// Puts the command in its own process group, so `kill_tree` reaches everything it starts.
pub fn own_group(command: &mut Command) -> &mut Command {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
    command
}

/// Kills a process started with `own_group` together with everything it started.
pub fn kill_tree(pid: u32) -> io::Result<()> {
    let out = if cfg!(windows) {
        Command::new("taskkill").args(["/T", "/F", "/PID", &pid.to_string()]).output()?
    } else {
        Command::new("sh").args(["-c", &format!("kill -9 -{pid}")]).output()?
    };
    if out.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(String::from_utf8_lossy(&out.stderr).trim().to_owned()))
    }
}

/// An already deleted temp file: one handle for the child to write to, one to read it back.
fn output_file() -> io::Result<(File, File)> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("cel_out_{}_{seq}", std::process::id()));
    let writer = OpenOptions::new().append(true).create_new(true).open(&path)?;
    let reader = File::open(&path)?;
    fs::remove_file(&path)?;
    Ok((writer, reader))
}

/// Output goes to files, not pipes: a pipe stays open as long as any background process of the
/// command lives, so reading it to the end could wait far past `timeout`.
pub fn run_command_with_timeout(
    command: &mut Command,
    timeout: Duration,
) -> io::Result<(Vec<u8>, Vec<u8>, Option<ExitStatus>, bool)> {
    let (out_writer, mut out_reader) = output_file()?;
    let (err_writer, mut err_reader) = output_file()?;
    let mut child = own_group(command)
        .stdin(Stdio::null())
        .stdout(out_writer)
        .stderr(err_writer)
        .spawn()?;
    let started = Instant::now();

    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if started.elapsed() >= timeout {
            let _ = kill_tree(child.id());
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(25));
    };

    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    out_reader.read_to_end(&mut stdout)?;
    err_reader.read_to_end(&mut stderr)?;
    Ok((stdout, stderr, status, status.is_none()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `unix` with `sh` or `windows` with `cmd`, limited to one second.
    fn run_for_a_second(unix: &str, windows: &str) -> (String, bool, Duration) {
        let mut command = if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.args(["/C", windows]);
            c
        } else {
            let mut c = Command::new("sh");
            c.args(["-c", unix]);
            c
        };
        let started = Instant::now();
        let (stdout, _, _, timed_out) =
            run_command_with_timeout(&mut command, Duration::from_secs(1)).unwrap();
        (String::from_utf8_lossy(&stdout).into_owned(), timed_out, started.elapsed())
    }

    #[test]
    fn returns_when_the_command_ends_even_if_it_left_a_background_process() {
        let (stdout, timed_out, took) =
            run_for_a_second("sleep 4 & echo hi", "start /b ping -n 5 127.0.0.1 >&2 & echo hi");
        assert!(stdout.contains("hi"));
        assert!(!timed_out);
        assert!(took < Duration::from_secs(3), "{took:?}");
    }

    #[test]
    fn timeout_also_stops_what_the_shell_started() {
        let (stdout, timed_out, took) =
            run_for_a_second("echo hi; sleep 4; echo done", "echo hi& ping -n 5 127.0.0.1 >&2 & echo done");
        assert!(timed_out);
        assert!(stdout.contains("hi") && !stdout.contains("done"));
        assert!(took < Duration::from_secs(3), "{took:?}");
    }
}
