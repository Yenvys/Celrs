use super::{kill_tree, own_group, reply_chunked, run_command_with_timeout};
use cel_core::{collect_stats, format_bytes, format_duration as fmt_duration, messages, unix_now_secs};
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

const CMD_TIMEOUT: Duration = Duration::from_secs(20);
const CLEAN_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_BG_JOBS: usize = 30;

static JOB_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
struct BgJob {
    id: u64,
    pid: u32,
    cmd: String,
    log_path: PathBuf,
    started_at: Instant,
    status: String,
}

static BG_JOBS: LazyLock<Mutex<BTreeMap<u64, BgJob>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

fn run_quick(bin: &str, args: &[&str], timeout: Duration) -> Result<String, String> {
    let mut cmd = Command::new(bin);
    cmd.args(args);
    let (stdout, stderr, status, timed_out) = run_command_with_timeout(&mut cmd, timeout)
        .map_err(|e| format!("gagal menjalankan _{bin}_: {e}"))?;
    if timed_out {
        return Err(format!("_{bin}_ timeout ({}s)", timeout.as_secs()));
    }
    let out = String::from_utf8_lossy(&stdout).trim().to_owned();
    let err = String::from_utf8_lossy(&stderr).trim().to_owned();
    if status.is_some_and(|s| s.success()) {
        Ok(if out.is_empty() { err } else { out })
    } else {
        Err(if !err.is_empty() { err } else if !out.is_empty() { out } else { "gagal".to_owned() })
    }
}

fn run_shell_quick(script: &str, timeout: Duration) -> Result<String, String> {
    if cfg!(windows) {
        run_quick("cmd", &["/C", script], timeout)
    } else {
        run_quick("sh", &["-c", script], timeout)
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn sample_cpu_percent() -> Option<f64> {
    fn read_jiffies() -> Option<(u64, u64)> {
        let raw = fs::read_to_string("/proc/stat").ok()?;
        let line = raw.lines().next()?;
        let vals: Vec<u64> = line
            .split_whitespace()
            .skip(1)
            .filter_map(|s| s.parse::<u64>().ok())
            .collect();
        if vals.len() < 4 {
            return None;
        }
        let idle = vals[3].saturating_add(*vals.get(4).unwrap_or(&0));
        let total: u64 = vals.iter().sum();
        Some((idle, total))
    }
    let (i1, t1) = read_jiffies()?;
    std::thread::sleep(Duration::from_millis(120));
    let (i2, t2) = read_jiffies()?;
    let dt = t2.saturating_sub(t1);
    let di = i2.saturating_sub(i1);
    if dt == 0 {
        return None;
    }
    Some(((dt.saturating_sub(di)) as f64 / dt as f64) * 100.0)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn sample_cpu_percent() -> Option<f64> {
    None
}

#[cfg(target_os = "linux")]
pub(crate) fn linux_swap_and_uptime() -> (String, String, String, String) {
    let meminfo = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let mut swap_total = 0u64;
    let mut swap_free = 0u64;
    for l in meminfo.lines() {
        if let Some(rest) = l.strip_prefix("SwapTotal:") {
            swap_total = rest.split_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0);
        } else if let Some(rest) = l.strip_prefix("SwapFree:") {
            swap_free = rest.split_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0);
        }
    }
    let swap_str = if swap_total > 0 {
        let used = swap_total.saturating_sub(swap_free);
        format!("{} / {}", format_bytes(used * 1024), format_bytes(swap_total * 1024))
    } else {
        "Tidak aktif (0 B)".to_owned()
    };

    let uptime_secs = fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
        .map(|f| f as u64)
        .unwrap_or(0);

    let host = fs::read_to_string("/etc/hostname")
        .unwrap_or_default()
        .trim()
        .to_owned();
    let kernel = run_quick("uname", &["-sr"], CMD_TIMEOUT).unwrap_or_else(|_| "Linux".to_owned());
    (swap_str, fmt_duration(uptime_secs), host, kernel)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn linux_swap_and_uptime() -> (String, String, String, String) {
    let host = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "host".to_owned());
    ("-".to_owned(), "-".to_owned(), host, std::env::consts::OS.to_owned())
}

pub(crate) fn format_disk_root() -> String {
    if cfg!(unix)
        && let Ok(out) = run_quick("df", &["-h", "/"], CMD_TIMEOUT)
        && let Some(line) = out.lines().nth(1)
    {
        let c: Vec<&str> = line.split_whitespace().collect();
        if c.len() >= 5 {
            return format!("{} / {} ({}, sisa {})", c[2], c[1], c[4], c[3]);
        }
    }
    if cfg!(windows)
        && let Ok(out) = run_shell_quick(
            "powershell -NoProfile -Command \"$d=Get-PSDrive C; '{0:N1} GB / {1:N1} GB (sisa {2:N1} GB)' -f ($d.Used/1GB),(($d.Used+$d.Free)/1GB),($d.Free/1GB)\"",
            CMD_TIMEOUT,
        )
    {
        return out;
    }
    "-".to_owned()
}

fn handle_stat(ctx: &PluginContext) -> BotResult<()> {
    let stats = collect_stats();
    let cpu_pct = sample_cpu_percent()
        .map(|p| format!("{p:.1}%"))
        .unwrap_or_else(|| "-".to_owned());
    let (swap_str, vps_uptime, host, kernel) = linux_swap_and_uptime();
    let disk_str = format_disk_root();

    let ram_str = match (stats.mem_total_kb, stats.mem_avail_kb) {
        (Some(total), Some(avail)) if total > 0 => {
            let used = total.saturating_sub(avail);
            let pct = (used as f64 / total as f64) * 100.0;
            format!("{} / {} ({pct:.1}%)", format_bytes(used * 1024), format_bytes(total * 1024))
        }
        _ => "-".to_owned(),
    };
    let load_str = stats
        .load_avg
        .map(|[a, b, c]| format!("{a:.2}, {b:.2}, {c:.2}"))
        .unwrap_or_else(|| "-".to_owned());
    let bot_ram = stats
        .proc_rss_kb
        .map(|k| format_bytes(k * 1024))
        .unwrap_or_else(|| "-".to_owned());
    let svc_status = if cfg!(unix) {
        run_quick("systemctl", &["is-active", "cel-bot"], CMD_TIMEOUT)
            .unwrap_or_else(|_| "manual".to_owned())
    } else {
        "local".to_owned()
    };
    let ip_line = if cfg!(unix) {
        run_shell_quick("hostname -I | awk '{print $1}'", CMD_TIMEOUT).unwrap_or_else(|_| "-".into())
    } else {
        "localhost".to_owned()
    };
    let watch_str = if ctx.actions.vps_watch_enabled() { "ON" } else { "OFF" };

    ctx.reply(format!(
        "♯ *VPS MONITOR — {host}*\n\
         > *OS/Kernel:* {kernel} ({})\n\
         > *IP Lokal:* _{ip_line}_ | *Uptime VPS:* {vps_uptime}\n\
         > *CPU:* {cpu_pct} ({} core) | *Load:* _{load_str}_\n\
         > *RAM:* {ram_str}\n\
         > *Swap:* {swap_str}\n\
         > *Disk /:* {disk_str}\n\n\
         ♯ *STATUS BOT*\n\
         > *PID:* _{}_ | *RAM Bot:* {bot_ram}\n\
         > *Service:* _{svc_status}_ | *Uptime Bot:* {}\n\
         > *Watchdog Alert:* _{watch_str}_\n\
         > _Ketik ~ help untuk melihat semua perintah kontrol VPS._",
        stats.arch,
        stats.cpu_cores,
        std::process::id(),
        super::super::tools::format_uptime(ctx.actions.uptime_secs()),
    ))
}

fn handle_top(ctx: &PluginContext, args: &[&str]) -> BotResult<()> {
    let sort_ram = args
        .first()
        .is_some_and(|a| matches!(a.to_ascii_lowercase().as_str(), "ram" | "mem" | "-m"));
    let text = if cfg!(unix) {
        let sort_flag = if sort_ram { "--sort=-%mem" } else { "--sort=-%cpu" };
        let out = run_quick(
            "ps",
            &["-eo", "pid,pcpu,pmem,rss,comm", sort_flag, "--no-headers"],
            CMD_TIMEOUT,
        )
        .map_err(|e| cel_plugin_api::BotError::PluginExec(e))?;
        let mut lines = vec![format!(
            "♯ *TOP PROSES ({})*",
            if sort_ram { "RAM" } else { "CPU" }
        )];
        for raw in out.lines().take(12) {
            let c: Vec<&str> = raw.split_whitespace().collect();
            if c.len() >= 5 {
                let rss_kb = c[3].parse::<u64>().unwrap_or(0);
                lines.push(format!(
                    "> • _{}_ _{}_ — CPU _{}%_ | RAM _{}_",
                    c[0],
                    c[4],
                    c[1],
                    format_bytes(rss_kb * 1024)
                ));
            }
        }
        lines.join("\n")
    } else {
        let sort_col = if sort_ram { "WorkingSet64" } else { "CPU" };
        let script = format!(
            "powershell -NoProfile -Command \"Get-Process | Sort-Object {sort_col} -Descending | Select-Object -First 10 Id,ProcessName,@{{N='MB';E={{[math]::Round($_.WorkingSet64/1MB,1)}}}} | Format-Table -AutoSize | Out-String\""
        );
        let out = run_shell_quick(&script, CMD_TIMEOUT)
            .map_err(cel_plugin_api::BotError::PluginExec)?;
        format!("♯ *TOP PROSES*\n```\n{out}\n```")
    };
    ctx.reply(text)
}

fn handle_kill(ctx: &PluginContext, args: &[&str]) -> BotResult<()> {
    let force = args.iter().any(|a| *a == "-f" || *a == "-9" || *a == "--force");
    let target = args.iter().copied().find(|a| !a.starts_with('-'));
    let Some(target) = target else {
        return ctx.reply(messages::warn("Contoh: _~ kill <pid|nama>_ (tambah _-f_ untuk SIGKILL)"));
    };

    if let Ok(pid) = target.parse::<u32>() {
        if (pid == 1 || pid == std::process::id()) && !force {
            return ctx.reply(messages::warn(
                "Target adalah PID sistem/bot sendiri. Tambahkan _-f_ jika benar-benar yakin.",
            ));
        }
        let res = if cfg!(unix) {
            let sig = if force { "-9" } else { "-15" };
            run_quick("kill", &[sig, &pid.to_string()], CMD_TIMEOUT)
        } else {
            run_quick("taskkill", &["/PID", &pid.to_string(), "/F"], CMD_TIMEOUT)
        };
        match res {
            Ok(_) => ctx.reply(messages::ok(&format!("Proses PID _{pid}_ dihentikan."))),
            Err(e) => ctx.reply(messages::error(&format!("Gagal menghentikan PID _{pid}_: {e}"))),
        }
    } else {
        let res = if cfg!(unix) {
            let sig = if force { "-9" } else { "-15" };
            run_quick("pkill", &[sig, "--", target], CMD_TIMEOUT)
        } else {
            run_quick("taskkill", &["/IM", target, "/F"], CMD_TIMEOUT)
        };
        match res {
            Ok(_) => ctx.reply(messages::ok(&format!("Proses _{target}_ dihentikan."))),
            Err(e) => ctx.reply(messages::error(&format!("Gagal menghentikan _{target}_: {e}"))),
        }
    }
}

fn handle_svc(ctx: &PluginContext, args: &[&str]) -> BotResult<()> {
    if !cfg!(unix) {
        return ctx.reply(messages::warn("Manajemen _systemd_ hanya tersedia di VPS Linux."));
    }
    if args.is_empty() {
        let out = run_quick(
            "systemctl",
            &[
                "list-units",
                "--type=service",
                "--state=running,failed",
                "--no-pager",
                "--plain",
                "--no-legend",
            ],
            CMD_TIMEOUT,
        )
        .map_err(cel_plugin_api::BotError::PluginExec)?;
        let mut lines = vec!["♯ *SYSTEMD SERVICES (AKTIF / GAGAL)*".to_owned()];
        for row in out.lines().take(25) {
            let c: Vec<&str> = row.split_whitespace().collect();
            if c.len() >= 4 {
                let unit = c[0].trim_end_matches(".service");
                let icon = if c[2] == "failed" { "❌" } else { "🟢" };
                lines.push(format!("> {icon} _{unit}_ ({})", c[3]));
            }
        }
        lines.push("\n> _Pakai: ~ svc <start|stop|restart|status> <nama>_".to_owned());
        return ctx.reply(lines.join("\n"));
    }

    let action = args[0].to_ascii_lowercase();
    let unit = args.get(1).copied().unwrap_or("cel-bot");
    if !matches!(
        action.as_str(),
        "start" | "stop" | "restart" | "reload" | "status" | "enable" | "disable"
    ) {
        return ctx.reply(messages::warn(
            "Aksi tidak dikenal. Gunakan _start_, _stop_, _restart_, _status_, _enable_, atau _disable_.",
        ));
    }

    if action == "status" {
        let out = run_quick("systemctl", &["status", "--no-pager", "-n", "12", "--", unit], CMD_TIMEOUT)
            .unwrap_or_else(|e| e);
        return reply_chunked(ctx, &out, true);
    }

    match run_quick("systemctl", &[&action, "--", unit], CMD_TIMEOUT) {
        Ok(_) => {
            let state = run_quick("systemctl", &["is-active", unit], CMD_TIMEOUT)
                .unwrap_or_else(|e| e);
            ctx.reply(messages::ok(&format!(
                "Service _{unit}_ dijalankan (_{action}_). Status: _{state}_"
            )))
        }
        Err(e) => ctx.reply(messages::error(&format!("_systemctl {action} {unit}_ gagal: {e}"))),
    }
}

fn handle_logs(ctx: &PluginContext, args: &[&str]) -> BotResult<()> {
    if !cfg!(unix) {
        return ctx.reply(messages::warn("Log _journalctl_ hanya tersedia di VPS Linux."));
    }
    let mut unit = "cel-bot";
    let mut lines_n = 40usize;
    for &a in args {
        if let Ok(n) = a.parse::<usize>() {
            lines_n = n.clamp(5, 150);
        } else {
            unit = a;
        }
    }
    let n_str = lines_n.to_string();
    let out = run_quick(
        "journalctl",
        &["-u", unit, "-n", &n_str, "--no-pager", "-o", "short-iso", "--"],
        CMD_TIMEOUT,
    )
    .map_err(cel_plugin_api::BotError::PluginExec)?;
    reply_chunked(ctx, &out, true)
}

fn handle_net(ctx: &PluginContext) -> BotResult<()> {
    if !cfg!(unix) {
        return ctx.reply(messages::warn("Pemeriksaan socket & SSH guard disetel untuk VPS Linux."));
    }
    let pub_ip = run_quick("curl", &["-fsS", "--max-time", "4", "https://api.ipify.org"], CMD_TIMEOUT)
        .unwrap_or_else(|_| "-".to_owned());
    let ports = run_shell_quick(
        "ss -tulnp 2>/dev/null | tail -n +2 | head -n 15 | awk '{print $1, $5, $7}'",
        CMD_TIMEOUT,
    )
    .unwrap_or_else(|_| "(tidak ada)".to_owned());
    let logins = run_shell_quick("last -n 6 -i 2>/dev/null | head -n 6", CMD_TIMEOUT)
        .unwrap_or_else(|_| "-".to_owned());
    let ssh_fail = run_shell_quick(
        "journalctl -u ssh -n 30 --no-pager 2>/dev/null | grep -E 'Failed|Invalid user' | tail -n 5",
        CMD_TIMEOUT,
    )
    .unwrap_or_default();

    let mut sections = vec![
        format!("♯ *JARINGAN & KEAMANAN VPS*\n> *IP Publik Keluar:* _{pub_ip}_"),
        format!("♯ *Port Listening*\n```\n{ports}\n```"),
        format!("♯ *Login SSH Terakhir*\n```\n{logins}\n```"),
    ];
    if !ssh_fail.is_empty() {
        sections.push(format!("♯ *Percobaan SSH Gagal Terbaru*\n```\n{ssh_fail}\n```"));
    }
    reply_chunked(ctx, &sections.join("\n\n"), false)
}

fn handle_clean(ctx: &PluginContext, args: &[&str]) -> BotResult<()> {
    let deep = args.iter().any(|a| matches!(a.to_ascii_lowercase().as_str(), "all" | "deep"));
    let before = format_disk_root();
    let report = if cfg!(unix) {
        let script = if deep {
            "find /tmp -maxdepth 1 -name 'cel_*' -mmin +10 -delete 2>/dev/null; \
             apt-get clean -qq 2>/dev/null; \
             journalctl --vacuum-time=3d 2>&1 | tail -n 2; \
             if [ -f target/release/cel-bot ] && [ -d target/debug ]; then rm -rf target/debug && echo 'target/debug dihapus'; fi"
        } else {
            "find /tmp -maxdepth 1 -name 'cel_*' -mmin +10 -delete 2>/dev/null; \
             apt-get clean -qq 2>/dev/null; \
             journalctl --vacuum-time=3d 2>&1 | tail -n 2"
        };
        run_shell_quick(script, CLEAN_TIMEOUT).unwrap_or_else(|e| e)
    } else {
        "Pembersihan cache sistem otomatis hanya aktif di Linux (VPS).".to_owned()
    };
    let after = format_disk_root();
    ctx.reply(messages::ok(&format!(
        "*Disk sebelum:* {before}\n*Disk sesudah:* {after}\n*Detail:* {report}"
    )))
}

struct DirDropGuard(PathBuf);
impl Drop for DirDropGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn handle_backup(ctx: &PluginContext) -> BotResult<()> {
    // The archive holds every secret of the bot, and whoever has wa.db can take over the account.
    if !ctx.msg.caller.is_self_chat {
        return ctx.reply(messages::warn(
            "Backup berisi _.env_ dan sesi WhatsApp, jadi cuma dikirim di chat ke nomor sendiri.",
        ));
    }
    let _ = ctx.react("⏳");
    let ts = unix_now_secs();
    let stage = DirDropGuard(std::env::temp_dir().join(format!("cel_bak_{}_{}", std::process::id(), ts)));
    let archive = std::env::temp_dir().join(format!("cel_backup_{ts}.tar.gz"));
    fs::create_dir_all(&stage.0)?;

    if Path::new(".env").is_file() {
        let _ = fs::copy(".env", stage.0.join(".env"));
    }
    if Path::new("data/state.json").is_file() {
        let _ = fs::copy("data/state.json", stage.0.join("state.json"));
    }
    if Path::new("data/wa.db").is_file() {
        let dst_db = stage.0.join("wa.db");
        let escaped_dst = dst_db.to_string_lossy().replace('\'', "''");
        let sqlite_ok = !cfg!(windows)
            && run_quick(
                "sqlite3",
                &[
                    "data/wa.db",
                    &format!(".backup '{escaped_dst}'"),
                ],
                CMD_TIMEOUT,
            )
            .is_ok();
        if !sqlite_ok {
            let _ = fs::copy("data/wa.db", &dst_db);
            let _ = fs::copy("data/wa.db-wal", stage.0.join("wa.db-wal"));
        }
    }

    let archive_s = archive.to_string_lossy().into_owned();
    let stage_s = stage.0.to_string_lossy().into_owned();
    let tar_res = run_quick("tar", &["-czf", &archive_s, "-C", &stage_s, "."], CLEAN_TIMEOUT);
    drop(stage);

    match tar_res {
        Ok(_) if archive.is_file() => {
            let sz = fs::metadata(&archive).map(|m| format_bytes(m.len())).unwrap_or_default();
            let cap = format!("♯ *BACKUP VPS CELRUST*\n> *Ukuran:* {sz}\n> *Isi:* .env, state.json, wa.db");
            let send_res = ctx.actions.send_local_file(&archive_s, Some(&cap));
            let _ = fs::remove_file(&archive);
            match send_res {
                Ok(()) => {
                    let _ = ctx.react("✅");
                    Ok(())
                }
                Err(err) => {
                    let _ = ctx.react("❌");
                    ctx.reply(messages::error(&format!("Gagal mengirim backup: {err}")))
                }
            }
        }
        Ok(_) => {
            let _ = fs::remove_file(&archive);
            let _ = ctx.react("❌");
            ctx.reply(messages::error("Arsip backup tidak terbentuk."))
        }
        Err(err) => {
            let _ = fs::remove_file(&archive);
            let _ = ctx.react("❌");
            ctx.reply(messages::error(&format!("Gagal membuat arsip backup: {err}")))
        }
    }
}

fn tail_lines(text: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

fn handle_bg(ctx: &PluginContext, sub_args: &[&str], raw_after_bg: &str) -> BotResult<()> {
    let sub = sub_args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_default();
    match sub.as_str() {
        "" | "list" | "ls" => {
            let jobs: Vec<BgJob> = BG_JOBS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .values()
                .cloned()
                .collect();
            if jobs.is_empty() {
                return ctx.reply(messages::warn(
                    "Belum ada job background.\nPakai: _~ bg run <command>_",
                ));
            }
            let lines: Vec<String> = jobs
                .iter()
                .map(|j| {
                    let elapsed = fmt_duration(j.started_at.elapsed().as_secs());
                    let short_cmd: String = j.cmd.chars().take(48).collect();
                    format!(
                        "> • *#{}* (_PID {}_) [{}] ({elapsed})\n>   _{short_cmd}_",
                        j.id, j.pid, j.status
                    )
                })
                .collect();
            ctx.reply(messages::section("BACKGROUND JOBS", &lines))
        }
        "log" | "logs" => {
            let Some(id) = sub_args.get(1).and_then(|s| s.parse::<u64>().ok()) else {
                return ctx.reply(messages::warn("Contoh: _~ bg log 1_"));
            };
            let log_path = BG_JOBS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&id)
                .map(|j| j.log_path.clone());
            let Some(path) = log_path else {
                return ctx.reply(messages::warn(&format!("Job #{id} tidak ditemukan.")));
            };
            let raw = fs::read_to_string(&path).unwrap_or_else(|_| "(log belum ada)".to_owned());
            let tail = tail_lines(&raw, 45);
            reply_chunked(ctx, if tail.is_empty() { "(kosong)" } else { &tail }, true)
        }
        "stop" | "kill" => {
            let Some(id) = sub_args.get(1).and_then(|s| s.parse::<u64>().ok()) else {
                return ctx.reply(messages::warn("Contoh: _~ bg stop 1_"));
            };
            let set_status = |from: &str, to: &str| {
                let mut jobs = BG_JOBS.lock().unwrap_or_else(|e| e.into_inner());
                let job = jobs.get_mut(&id).filter(|j| j.status == from)?;
                job.status = to.to_owned();
                Some(job.pid)
            };
            // Marked first, so the thread waiting for the job reports STOPPED and not a failed exit.
            let Some(pid) = set_status("RUNNING", "STOPPED") else {
                return ctx.reply(messages::warn(&format!("Job #{id} tidak berjalan.")));
            };
            match kill_tree(pid) {
                Ok(()) => ctx.reply(messages::ok(&format!("Job #{id} (PID _{pid}_) dihentikan."))),
                Err(e) => {
                    set_status("STOPPED", "RUNNING");
                    ctx.reply(messages::error(&format!("Gagal stop job #{id}: {e}")))
                }
            }
        }
        _ => {
            let cmd_str = if sub == "run" {
                raw_after_bg
                    .trim_start()
                    .strip_prefix("run")
                    .or_else(|| raw_after_bg.trim_start().strip_prefix("RUN"))
                    .unwrap_or("")
                    .trim()
                    .to_owned()
            } else {
                raw_after_bg.trim().to_owned()
            };
            if cmd_str.is_empty() {
                return ctx.reply(messages::warn("Contoh: _~ bg run cargo build --release_"));
            }

            let id = JOB_SEQ.fetch_add(1, Ordering::Relaxed);
            let log_path = std::env::temp_dir().join(format!("cel_bg_{}_{id}.log", std::process::id()));
            let out_file = File::create(&log_path)?;
            let err_file = out_file.try_clone()?;

            let mut cmd = if cfg!(windows) {
                let mut c = Command::new("cmd");
                c.args(["/C", &cmd_str]);
                c
            } else {
                let mut c = Command::new("sh");
                c.args(["-c", &cmd_str]);
                c
            };
            cmd.stdout(Stdio::from(out_file)).stderr(Stdio::from(err_file));
            let mut child = own_group(&mut cmd).spawn()?;
            let pid = child.id();

            {
                let mut map = BG_JOBS.lock().unwrap_or_else(|e| e.into_inner());
                while map.len() >= MAX_BG_JOBS {
                    let victim = map
                        .iter()
                        .find(|(_, j)| j.status != "RUNNING")
                        .or_else(|| map.iter().next())
                        .map(|(&k, _)| k);
                    if let Some(k) = victim {
                        if let Some(removed) = map.remove(&k) {
                            let _ = fs::remove_file(&removed.log_path);
                        }
                    } else {
                        break;
                    }
                }
                map.insert(
                    id,
                    BgJob {
                        id,
                        pid,
                        cmd: cmd_str.clone(),
                        log_path: log_path.clone(),
                        started_at: Instant::now(),
                        status: "RUNNING".to_owned(),
                    },
                );
            }

            let actions = ctx.actions.clone();
            let chat = ctx.msg.caller.chat_jid.clone();
            let cmd_label = cmd_str.clone();
            // shortcut: uses spawn_background (spawn_blocking) because WaBotActions::send_text requires Handle::current().
            ctx.actions.spawn_background(Box::new(move || {
                let t0 = Instant::now();
                let code = child
                    .wait()
                    .ok()
                    .and_then(|s| s.code())
                    .unwrap_or(-1);
                let elapsed = fmt_duration(t0.elapsed().as_secs());
                let mut state_str = if code == 0 {
                    "DONE (0)".to_owned()
                } else {
                    format!("EXIT ({code})")
                };
                if let Some(j) = BG_JOBS.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&id) {
                    if j.status == "STOPPED" {
                        state_str = j.status.clone();
                    }
                    j.status = state_str.clone();
                }
                let raw = fs::read_to_string(&log_path).unwrap_or_default();
                let tail = tail_lines(raw.trim(), 20);
                let body = if tail.is_empty() {
                    "(tanpa output)".to_owned()
                } else {
                    format!("```\n{tail}\n```")
                };
                let _ = actions.send_text(
                    &chat,
                    &format!(
                        "♯ *BACKGROUND JOB #{id} SELESAI*\n\
                         > *Status:* _{state_str}_ ({elapsed})\n\
                         > *Cmd:* _{cmd_label}_\n\n{body}"
                    ),
                );
            }));

            ctx.reply(messages::ok(&format!(
                "Job *#{id}* berjalan di background (_PID {pid}_).\n> Cek log: _~ bg log {id}_\n> Stop: _~ bg stop {id}_"
            )))
        }
    }
}

pub fn parse_subcommand(raw: &str) -> (&str, Vec<&str>, &str) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ("stat", Vec::new(), "");
    }
    match trimmed.split_once(char::is_whitespace) {
        Some((head, tail)) => {
            let args: Vec<&str> = tail.split_whitespace().collect();
            (head, args, tail.trim())
        }
        None => (trimmed, Vec::new(), ""),
    }
}

#[cel_plugin(
    name = "~",
    aliases = ["~", "vps", "srv", "server"],
    category = "owner",
    usage = "[stat|top|kill|svc|logs|net|bg|clean|backup|watch|help]",
    description = "Monitor & kontrol penuh VPS (CPU/RAM/disk, proses, systemd, logs, SSH, bg job, backup)",
    owner_only = true
)]
fn handle_vps(ctx: &PluginContext) -> BotResult<()> {
    let (sub_raw, args, tail) = parse_subcommand(&ctx.query);
    let sub = sub_raw.to_ascii_lowercase();

    match sub.as_str() {
        "stat" | "status" | "info" => handle_stat(ctx),
        "top" | "ps" => handle_top(ctx, &args),
        "kill" | "pkill" => handle_kill(ctx, &args),
        "svc" | "service" | "systemctl" => handle_svc(ctx, &args),
        "logs" | "log" | "journal" => handle_logs(ctx, &args),
        "net" | "network" | "ssh" | "ports" => handle_net(ctx),
        "clean" | "cleanup" => handle_clean(ctx, &args),
        "backup" | "bak" => handle_backup(ctx),
        "bg" | "job" | "jobs" => handle_bg(ctx, &args, tail),
        "watch" | "watchdog" | "alert" => {
            let opt = args.first().map(|s| s.to_ascii_lowercase());
            match opt.as_deref() {
                Some("on" | "1" | "aktif") => {
                    ctx.actions.set_vps_watch(true)?;
                    ctx.reply(messages::ok(
                        "*VPS Watchdog* diaktifkan.\n> Notif otomatis dikirim ke Owner bila Disk >= 88%, RAM >= 92%, CPU tinggi, atau ada login SSH baru.",
                    ))
                }
                Some("off" | "0" | "mati") => {
                    ctx.actions.set_vps_watch(false)?;
                    ctx.reply(messages::ok("*VPS Watchdog* dinonaktifkan."))
                }
                _ => {
                    let cur = if ctx.actions.vps_watch_enabled() { "AKTIF" } else { "NONAKTIF" };
                    ctx.reply(messages::warn(&format!(
                        "Status Watchdog: *{cur}*\nPakai: _~ watch on_ atau _~ watch off_"
                    )))
                }
            }
        }
        "help" | "-h" | "--help" | "?" => ctx.reply(messages::format_usage(
            "",
            "~ [subcommand]",
            &[
                "~ (atau ~ stat) — CPU, RAM, Swap, Disk, IP & bot",
                "~ top [ram] — Proses paling berat + ~ kill <pid|nama>",
                "~ svc [start|stop|restart|status <nama>]",
                "~ logs [service|baris] — Cek journalctl live",
                "~ net — Port terbuka, IP publik & riwayat login SSH",
                "~ bg run <cmd> | list | log <id> | stop <id>",
                "~ clean [all] — Bersihkan cache & log tua",
                "~ backup — Unduh arsip .env, state.json & wa.db",
                "~ watch <on|off> — Auto alert resource & login SSH",
            ],
            &["Shorthand _~_ langsung aktif tanpa prefix (seperti _>_ & _$_), khusus Owner."],
            "Kontrol Penuh VPS",
        )),
        other => ctx.reply(messages::warn(&format!(
            "Subcommand _{other}_ tidak dikenal. Ketik _~ help_ untuk daftar kontrol VPS."
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::owner::testing::{Recorder, context};
    use cel_plugin_api::Caller;
    use std::sync::Arc;

    #[test]
    fn backup_is_only_sent_to_the_own_chat() {
        let actions = Arc::new(Recorder::default());
        let group = Caller { is_owner: true, is_group: true, ..Default::default() };
        handle_backup(&context(&actions, group)).unwrap();
        assert!(actions.files.lock().unwrap().is_empty());
        assert!(actions.replies.lock().unwrap()[0].contains("nomor sendiri"));

        let own_chat = Caller { is_owner: true, is_self_chat: true, ..Default::default() };
        handle_backup(&context(&actions, own_chat)).unwrap();
        assert_eq!(actions.files.lock().unwrap().len(), 1);
    }

    #[test]
    fn stopping_a_job_also_stops_what_its_shell_started() {
        let actions = Arc::new(Recorder::default());
        let ctx = context(&actions, Caller::default());
        let slow = if cfg!(windows) { "ping -n 20 127.0.0.1 & echo done" } else { "sleep 20; echo done" };
        handle_bg(&ctx, &["run"], &format!("run {slow}")).unwrap();
        let (id, log) = {
            let jobs = BG_JOBS.lock().unwrap();
            let job = jobs.values().next_back().unwrap();
            (job.id.to_string(), job.log_path.clone())
        };
        std::thread::sleep(Duration::from_millis(300));
        handle_bg(&ctx, &["stop", &id], "").unwrap();
        std::thread::sleep(Duration::from_millis(500));

        assert_eq!(BG_JOBS.lock().unwrap().values().next_back().unwrap().status, "STOPPED");
        // The log can only be deleted on Windows once no process has it open any more.
        assert!(!fs::read_to_string(&log).unwrap().contains("done"));
        fs::remove_file(&log).unwrap();
        // A finished job's PID may already belong to another process.
        handle_bg(&ctx, &["stop", &id], "").unwrap();
        assert!(actions.replies.lock().unwrap().last().unwrap().contains("tidak berjalan"));
    }

    #[test]
    fn parses_vps_subcommands_cleanly() {
        assert_eq!(parse_subcommand(""), ("stat", Vec::<&str>::new(), ""));
        assert_eq!(
            parse_subcommand("logs ssh 50"),
            ("logs", vec!["ssh", "50"], "ssh 50")
        );
        assert_eq!(
            parse_subcommand("bg run cargo build --release"),
            ("bg", vec!["run", "cargo", "build", "--release"], "run cargo build --release")
        );
    }

    #[test]
    fn tails_recent_lines_only() {
        let sample = "a\nb\nc\nd\ne";
        assert_eq!(tail_lines(sample, 2), "d\ne");
        assert_eq!(tail_lines(sample, 10), sample);
    }
}
