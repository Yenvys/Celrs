use crate::actions::WaBotActions;
use crate::ban::BanState;
use crate::dedup::InboundDedup;
use crate::defender;
use crate::retry_quarantine;
use crate::roster::RosterCache;
use crate::serializer::build_incoming;
use crate::session_cleanup;
use crate::threads_watch;
use crate::throttle::SendThrottle;
use crate::view_once;
use crate::x_watch;
use cel_core::{BotConfig, LoginMethod, collect_stats, normalize_phone_digits, redact_log, unix_now_secs as now_secs};
use cel_store::RuntimeState;
use cel_types::{LogoutReason, ShutdownReason};
use std::collections::HashMap;
use std::fs;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use whatsapp_rust::pair_code::PairCodeOptions;
use whatsapp_rust::prelude::*;
use whatsapp_rust::wacore::store::traits::{Backend, DeviceStore, ProtocolStore};
use whatsapp_rust::wacore::types::events::{ConnectFailureReason, Event, UnavailableType};

const MAINTENANCE_INTERVAL_SECS: u64 = 600;
const CACHE_TTL_SECS: u64 = 2 * 3600;
const WATCHDOG_INTERVAL_SECS: u64 = 300;
const WATCHDOG_COOLDOWN_SECS: u64 = 1800;
const CLAUDE_WATCH_DEFAULT_INTERVAL_SECS: u64 = 90;
const CLAUDE_WATCH_JITTER_MAX_SECS: u64 = 15;
const CLAUDE_WATCH_MAX_AGE_SECS: i64 = 3600;
pub const CLAUDE_WATCH_TARGET_JID: &str = "120363414081933691@g.us";
const TC_RETENTION_SECS: i64 = 7 * 86_400;

fn prune_stale_temp_files(max_age: Duration) -> usize {
    let Ok(entries) = fs::read_dir(std::env::temp_dir()) else {
        return 0;
    };
    let now = SystemTime::now();
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with("cel_") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if let Ok(age) = now.duration_since(modified)
            && age >= max_age
        {
            // Keep active/recent bg job logs for 24h so long commands don't lose stdout.
            if name_str.starts_with("cel_bg_") && age < Duration::from_secs(24 * 3600) {
                continue;
            }
            let removed_ok = if meta.is_file() {
                fs::remove_file(entry.path()).is_ok()
            } else if meta.is_dir() && name_str.starts_with("cel_pdfout_") {
                fs::remove_dir_all(entry.path()).is_ok()
            } else {
                false
            };
            if removed_ok {
                removed += 1;
            }
        }
    }
    removed
}

fn spawn_maintenance(store: Arc<SqliteStore>, db_path: String) -> JoinHandle<()> {
    tokio::spawn(async move {
        let period = Duration::from_secs(MAINTENANCE_INTERVAL_SECS);
        let cache_ttl = Duration::from_secs(CACHE_TTL_SECS);
        let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        loop {
            ticker.tick().await;
            let albums_pruned = crate::sticker_pack::prune_expired_albums(cache_ttl);
            let tmp_pruned = tokio::task::spawn_blocking(move || prune_stale_temp_files(cache_ttl))
                .await
                .unwrap_or(0);
            if albums_pruned > 0 || tmp_pruned > 0 {
                tracing::info!(
                    albums_pruned,
                    tmp_pruned,
                    "auto-clear cache (>2 jam) selesai."
                );
            }
            let cutoff = now_secs().saturating_sub(TC_RETENTION_SECS);
            if let Ok(n) = store.delete_expired_tc_tokens(cutoff, cutoff).await
                && n > 0
            {
                tracing::info!(deleted = n, "tc_tokens kedaluwarsa dibersihkan.");
            }
            match session_cleanup::clean(&db_path, now_secs()).await {
                Ok(report) if report.total() > 0 => {
                    tracing::info!(
                        cleaned = report.total(),
                        orphan_sessions = report.orphan_sessions,
                        bad_prekeys = report.bad_prekeys,
                        "maintenance SQLite sesi selesai."
                    );
                }
                Ok(_) => {}
                Err(err) => tracing::warn!(error = %err, "session_cleanup gagal"),
            }
            if let Err(err) = DeviceStore::maintenance(&*store).await {
                tracing::warn!(error = %err, "SQLite store maintenance gagal");
            }
        }
    })
}

fn check_root_disk_pct() -> Option<(u64, String)> {
    #[cfg(unix)]
    {
        let out = std::process::Command::new("df")
            .args(["-P", "-h", "/"])
            .output()
            .ok()?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        let line = stdout.lines().nth(1)?;
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() >= 5 {
            let pct = cols[4].trim_end_matches('%').parse::<u64>().ok()?;
            return Some((pct, format!("{}/{} ({})", cols[2], cols[1], cols[4])));
        }
    }
    None
}

fn recent_ssh_accepted() -> Vec<String> {
    #[cfg(target_os = "linux")]
    {
        let out = std::process::Command::new("journalctl")
            .args(["-u", "ssh", "-n", "15", "--since", "5 minutes ago", "--no-pager", "-o", "short-iso"])
            .output();
        if let Ok(o) = out
            && o.status.success()
        {
            return String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter(|l| l.contains("Accepted "))
                .map(str::to_owned)
                .collect();
        }
    }
    Vec::new()
}

fn spawn_vps_watchdog(
    client: Arc<Client>,
    cfg: Arc<BotConfig>,
    state: Arc<RuntimeState>,
    ban: Arc<BanState>,
    throttle: Arc<SendThrottle>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let period = Duration::from_secs(WATCHDOG_INTERVAL_SECS);
        let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        let mut cooldowns: HashMap<&'static str, Instant> = HashMap::new();
        let mut seen_ssh: Vec<String> = Vec::new();

        loop {
            ticker.tick().await;
            if !state.vps_watch() {
                continue;
            }

            let alerts = tokio::task::spawn_blocking(|| {
                let mut found: Vec<(&'static str, String)> = Vec::new();
                let stats = collect_stats();

                if let (Some(total), Some(avail)) = (stats.mem_total_kb, stats.mem_avail_kb)
                    && total > 0
                {
                    let used = total.saturating_sub(avail);
                    let pct = (used * 100) / total;
                    if pct >= 92 {
                        found.push((
                            "ram",
                            format!(
                                "RAM kritis: {pct}% ({} / {})",
                                cel_core::format_bytes(used * 1024),
                                cel_core::format_bytes(total * 1024)
                            ),
                        ));
                    }
                }
                if let Some([l1, _, _]) = stats.load_avg
                    && l1 >= (stats.cpu_cores as f64) * 1.8
                {
                    found.push((
                        "cpu",
                        format!("Load CPU tinggi: {l1:.2} ({} core)", stats.cpu_cores),
                    ));
                }
                if let Some((pct, desc)) = check_root_disk_pct()
                    && pct >= 88
                {
                    found.push(("disk", format!("Disk hampir penuh: {desc}")));
                }
                let ssh_hits = recent_ssh_accepted();
                (found, ssh_hits)
            })
            .await;

            let Ok((mut issues, ssh_hits)) = alerts else {
                continue;
            };

            let now = Instant::now();
            let mut lines: Vec<String> = Vec::new();
            for (kind, msg) in issues.drain(..) {
                if cooldowns
                    .get(kind)
                    .is_some_and(|t| now.saturating_duration_since(*t).as_secs() < WATCHDOG_COOLDOWN_SECS)
                {
                    continue;
                }
                cooldowns.insert(kind, now);
                lines.push(format!("> • {msg}"));
            }
            for hit in ssh_hits {
                if !seen_ssh.contains(&hit) {
                    if seen_ssh.len() > 64 {
                        seen_ssh.clear();
                    }
                    seen_ssh.push(hit.clone());
                    let short: String = hit.chars().take(140).collect();
                    lines.push(format!("> • SSH Login: _{short}_"));
                }
            }
            if lines.is_empty() {
                continue;
            }

            let mut owners: Vec<String> = cfg
                .owners
                .iter()
                .map(|n| normalize_phone_digits(n))
                .filter(|n| !n.is_empty())
                .collect();
            if owners.is_empty()
                && let Some(pn) = client.pn()
            {
                let n = normalize_phone_digits(&pn.to_string());
                if !n.is_empty() {
                    owners.push(n);
                }
            }
            if owners.is_empty() {
                continue;
            }

            let text = format!("⚠️ *VPS WATCHDOG ALERT*\n{}", lines.join("\n"));
            for num in owners {
                let owner_str = format!("{num}@s.whatsapp.net");
                if !ban.may_send(&owner_str, Instant::now()) {
                    continue;
                }
                if let Ok(jid) = owner_str.parse::<Jid>() {
                    throttle.wait(&owner_str).await;
                    let _ = client
                        .send(whatsapp_rust::SendRequest::new(&jid, wa::Message::text(&text)))
                        .await;
                }
            }
        }
    })
}

pub(crate) fn is_recent_referral(taken_at: i64, now: i64) -> bool {
    taken_at > 0 && now.saturating_sub(taken_at) < CLAUDE_WATCH_MAX_AGE_SECS
}

pub(crate) fn format_age_short(taken_at: i64) -> String {
    if taken_at <= 0 {
        return "baru".to_owned();
    }
    let diff = now_secs().saturating_sub(taken_at);
    if diff < 60 {
        format!("{diff} dtk lalu")
    } else if diff < 3600 {
        format!("{} mnt lalu", diff / 60)
    } else {
        format!("{} jam lalu", diff / 3600)
    }
}

pub(crate) fn claude_watch_interval_secs() -> u64 {
    std::env::var("RFR_INTERVAL_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|s| s.clamp(30, 3600))
        .unwrap_or(CLAUDE_WATCH_DEFAULT_INTERVAL_SECS)
}

#[derive(Default)]
struct SourceBackoff {
    consecutive_fails: u32,
    rate_limit_level: u32,
    cooldown_until: Option<Instant>,
}

impl SourceBackoff {
    fn is_cooling_down(&self, now: Instant) -> bool {
        self.cooldown_until.is_some_and(|until| now < until)
    }

    fn reset(&mut self) {
        self.consecutive_fails = 0;
        self.rate_limit_level = 0;
        self.cooldown_until = None;
    }

    fn record_failure(&mut self, err_msg: &str, now: Instant) -> Option<u64> {
        self.consecutive_fails += 1;
        let mins = if threads_watch::is_rate_limit_message(err_msg) {
            self.rate_limit_level = (self.rate_limit_level + 1).min(3);
            match self.rate_limit_level {
                1 => 15,
                2 => 30,
                _ => 60,
            }
        } else if self.consecutive_fails >= 3 {
            let lvl = (self.consecutive_fails - 2).min(3);
            match lvl {
                1 => 5,
                2 => 15,
                _ => 30,
            }
        } else {
            return None;
        };
        self.cooldown_until = Some(now + Duration::from_secs(mins * 60));
        Some(mins)
    }
}

fn spawn_claude_watcher(
    client: Arc<Client>,
    cfg: Arc<BotConfig>,
    state: Arc<RuntimeState>,
    ban: Arc<BanState>,
    throttle: Arc<SendThrottle>,
    wake: Arc<Notify>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut threads_backoff = SourceBackoff::default();
        let mut x_backoff = SourceBackoff::default();

        loop {
            let wait_secs = claude_watch_interval_secs()
                + u64::from(rand::random::<u8>()) % (CLAUDE_WATCH_JITTER_MAX_SECS + 1);
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(wait_secs)) => {}
                _ = wake.notified() => {
                    threads_backoff.reset();
                    x_backoff.reset();
                }
            }
            if !state.claude_watch() || client.pn().is_none() {
                continue;
            }

            let now_inst = Instant::now();
            let try_threads = !threads_backoff.is_cooling_down(now_inst);
            let try_x = x_watch::is_configured() && !x_backoff.is_cooling_down(now_inst);
            if !try_threads && !try_x {
                continue;
            }

            let data_dir = cfg.data_dir.clone();
            let res = tokio::task::spawn_blocking(move || {
                let mut combined: Vec<(&'static str, threads_watch::ClaudeReferralHit)> =
                    Vec::new();
                let mut threads_outcome: Option<Result<(), String>> = None;
                let mut x_outcome: Option<Result<(), String>> = None;
                if try_threads {
                    match threads_watch::fetch_recent_referrals() {
                        Ok(items) => {
                            threads_outcome = Some(Ok(()));
                            for h in items {
                                combined.push(("Threads", h));
                            }
                        }
                        Err(err) => {
                            let msg = err.to_string();
                            tracing::warn!(error = %msg, "rfr Threads scrape gagal");
                            threads_outcome = Some(Err(msg));
                        }
                    }
                }
                if try_x {
                    match x_watch::fetch_recent_referrals(&data_dir) {
                        Ok(items) => {
                            x_outcome = Some(Ok(()));
                            for h in items {
                                combined.push(("X", h));
                            }
                        }
                        Err(err) => {
                            let msg = err.to_string();
                            tracing::warn!(error = %msg, "rfr X (Lightpanda) scrape gagal");
                            x_outcome = Some(Err(msg));
                        }
                    }
                }
                let now = now_secs();
                combined.retain(|(_, h)| is_recent_referral(h.taken_at, now));
                combined.sort_by(|a, b| b.1.taken_at.cmp(&a.1.taken_at));
                let mut dedup_urls = std::collections::HashSet::new();
                combined.retain(|(_, h)| dedup_urls.insert(h.referral_url.clone()));
                (combined, threads_outcome, x_outcome)
            })
            .await;

            let (hits, threads_outcome, x_outcome) = match res {
                Ok(h) => h,
                Err(err) => {
                    tracing::warn!(error = %err, "claude_watch task gagal");
                    continue;
                }
            };
            let after_inst = Instant::now();
            match threads_outcome {
                Some(Ok(())) => threads_backoff.reset(),
                Some(Err(err_msg)) => {
                    if let Some(mins) = threads_backoff.record_failure(&err_msg, after_inst) {
                        tracing::warn!(
                            cooldown_mins = mins,
                            rate_limited = threads_watch::is_rate_limit_message(&err_msg),
                            "rfr Threads cooldown setelah gagal"
                        );
                    }
                }
                None => {}
            }
            match x_outcome {
                Some(Ok(())) => x_backoff.reset(),
                Some(Err(err_msg)) => {
                    if let Some(mins) = x_backoff.record_failure(&err_msg, after_inst) {
                        tracing::warn!(
                            cooldown_mins = mins,
                            rate_limited = threads_watch::is_rate_limit_message(&err_msg),
                            "rfr X cooldown setelah gagal"
                        );
                    }
                }
                None => {}
            }
            if hits.is_empty() {
                continue;
            }

            let urls: Vec<String> = hits.iter().map(|(_, h)| h.referral_url.clone()).collect();
            let new_idxs = state.unseen_claude_referral_indices(&urls);
            if new_idxs.is_empty() {
                continue;
            }

            let mut blocks = Vec::new();
            let mut sent_urls = Vec::new();
            for idx in new_idxs.into_iter().take(3) {
                let (source, h) = &hits[idx];
                sent_urls.push(h.referral_url.clone());
                blocks.push(format!(
                    "> • *Link:* {}\n> • *Sumber:* {} · @{} ({})\n> • *Post:* {}",
                    h.referral_url,
                    source,
                    h.username,
                    format_age_short(h.taken_at),
                    h.post_url
                ));
            }
            let text = format!("*CLAUDE REFERRAL UPDATE*\n{}", blocks.join("\n>\n"));

            let target_str = state
                .claude_watch_target()
                .unwrap_or_else(|| CLAUDE_WATCH_TARGET_JID.to_owned());

            if !ban.may_send(&target_str, Instant::now()) {
                tracing::warn!(target = %redact_log(&target_str), "claude_watch kirim ditahan guard ban/timelock");
                continue;
            }
            let Ok(jid) = target_str.parse::<Jid>() else {
                tracing::warn!(target = %redact_log(&target_str), "claude_watch JID target tidak valid");
                continue;
            };
            throttle.wait(&target_str).await;
            match client
                .send(whatsapp_rust::SendRequest::new(&jid, wa::Message::text(&text)))
                .await
            {
                Ok(_) => {
                    tracing::info!(
                        target = %redact_log(&target_str),
                        count = sent_urls.len(),
                        "claude_watch berhasil kirim notif referral"
                    );
                    if let Err(err) = state.mark_claude_referrals_seen(&sent_urls) {
                        tracing::warn!(error = %err, "gagal menyimpan state claude_watch");
                    }
                }
                Err(err) => {
                    tracing::warn!(target = %redact_log(&target_str), error = %err, "gagal kirim notif claude_watch");
                }
            }
        }
    })
}

pub async fn run_bot(cfg: Arc<BotConfig>, state: Arc<RuntimeState>) -> ShutdownReason {
    if let Some(parent) = cfg.wa_db_path.parent()
        && let Err(err) = fs::create_dir_all(parent)
    {
        return ShutdownReason::Fatal(format!("gagal membuat folder db: {err}"));
    }

    let db_str = cfg.wa_db_path.to_string_lossy().into_owned();
    let backend = match SqliteStore::open(&db_str).await {
        Ok(b) => Arc::new(b),
        Err(err) => return ShutdownReason::Fatal(format!("gagal membuka SQLite store: {err}")),
    };

    let defense = defender::new_runtime();
    let ban_state = Arc::new(BanState::new());
    let throttle = Arc::new(SendThrottle::new());
    let dedup = Arc::new(InboundDedup::new());
    let roster_cache = Arc::new(RosterCache::new());
    let restart_signal = Arc::new(Notify::new());
    let claude_wake = Arc::new(Notify::new());
    let terminal_reason: Arc<Mutex<Option<ShutdownReason>>> = Arc::new(Mutex::new(None));
    let shutdown_notify = Arc::new(Notify::new());

    let mut builder = Bot::builder()
        .with_backend_arc(Arc::clone(&backend) as Arc<dyn Backend>)
        .with_retry_admission_arc(retry_quarantine::policy())
        .with_decrypt_failure_admission_arc(retry_quarantine::decrypt_policy())
        .skip_history_sync();

    if let LoginMethod::Pairing {
        phone_number,
        custom_code,
    } = &cfg.login
    {
        builder = builder
            .with_pair_code(PairCodeOptions {
                phone_number: phone_number.clone(),
                custom_code: custom_code.clone(),
                ..Default::default()
            })
            .on_pair_code(|code, timeout| async move {
                tracing::info!(
                    "Pairing Code (berlaku {}s): {}",
                    timeout.as_secs(),
                    code
                );
            })
            .on_pair_code_error(|err, _client| async move {
                tracing::error!("Gagal membuat pairing code: {err:?}");
            });
    } else {
        builder = builder.on_qr_code(|code, timeout| async move {
            tracing::info!(
                "Scan QR code berikut (berlaku {}s):\n{}",
                timeout.as_secs(),
                code
            );
        });
    }

    let msg_cfg = Arc::clone(&cfg);
    let msg_state = Arc::clone(&state);
    let msg_defense = Arc::clone(&defense);
    let msg_ban = Arc::clone(&ban_state);
    let msg_throttle = Arc::clone(&throttle);
    let msg_dedup = Arc::clone(&dedup);
    let msg_roster = Arc::clone(&roster_cache);
    let msg_restart = Arc::clone(&restart_signal);
    let msg_claude_wake = Arc::clone(&claude_wake);

    let ev_term = Arc::clone(&terminal_reason);
    let ev_notify = Arc::clone(&shutdown_notify);
    let ev_ban = Arc::clone(&ban_state);
    let ev_roster = Arc::clone(&roster_cache);
    let ev_cfg = Arc::clone(&cfg);

    let bot = builder
        .on_event(move |event, client| {
            let ev_term = Arc::clone(&ev_term);
            let ev_notify = Arc::clone(&ev_notify);
            let ev_ban = Arc::clone(&ev_ban);
            let ev_roster = Arc::clone(&ev_roster);
            let ev_cfg = Arc::clone(&ev_cfg);
            async move {
                match &*event {
                    Event::Connected(_) => {
                        if client.pn().is_some() {
                            client
                                .set_client_profile(whatsapp_rust::ClientProfile::android("13"))
                                .await;
                        }
                        let self_num = client
                            .pn()
                            .map(|j| redact_log(&j.to_string()))
                            .unwrap_or_else(|| "unknown".to_owned());
                        tracing::info!(account = %self_num, "WhatsApp terhubung dan siap.");
                    }
                    Event::Disconnected(info) => {
                        tracing::warn!(reason = ?info.reason, "Koneksi terputus, mencoba reconnect...");
                    }
                    Event::ClientOutdated(_) => {
                        tracing::error!("Versi WhatsApp Web kedaluwarsa (405 ClientOutdated)");
                        *ev_term.lock().unwrap_or_else(|e| e.into_inner()) = Some(ShutdownReason::Fatal(
                            "versi WhatsApp Web kedaluwarsa (405 ClientOutdated)".to_owned(),
                        ));
                        ev_notify.notify_one();
                    }
                    Event::ConnectFailure(cf) => {
                        tracing::warn!(
                            reason = ?cf.reason,
                            message = ?cf.message,
                            "gagal terhubung ke server WhatsApp"
                        );
                        match cf.reason {
                            ConnectFailureReason::AccountLocked => {
                                *ev_term.lock().unwrap_or_else(|e| e.into_inner()) = Some(ShutdownReason::Fatal(
                                    "akun dikunci WhatsApp (403 AccountLocked)".to_owned(),
                                ));
                                ev_notify.notify_one();
                            }
                            ConnectFailureReason::ClientOutdated => {
                                *ev_term.lock().unwrap_or_else(|e| e.into_inner()) = Some(ShutdownReason::Fatal(
                                    "versi WhatsApp Web kedaluwarsa (405 ClientOutdated)"
                                        .to_owned(),
                                ));
                                ev_notify.notify_one();
                            }
                            ConnectFailureReason::LoggedOut => {
                                *ev_term.lock().unwrap_or_else(|e| e.into_inner()) =
                                    Some(ShutdownReason::LoggedOut(LogoutReason::DeviceUnpaired));
                                ev_notify.notify_one();
                            }
                            _ => {}
                        }
                    }
                    Event::StreamError(err) => {
                        tracing::warn!(code = %err.code, "WhatsApp stream error");
                    }
                    Event::TemporaryBan(ban) => {
                        tracing::warn!(
                            code = %ban.code,
                            secs = ban.expire.as_secs(),
                            "akun terkena temporary ban WhatsApp, pengiriman ditahan"
                        );
                        ev_ban.on_temporary_ban(ban.expire, Instant::now());
                    }
                    Event::ReachoutTimelockUpdate(update) => {
                        tracing::info!(
                            active = ?update.state.is_active,
                            "status reach-out timelock diperbarui"
                        );
                        ev_ban.on_reachout(update.state.is_active);
                    }
                    Event::GroupUpdate(update) => {
                        ev_roster.invalidate(&update.group_jid.to_string());
                    }
                    Event::IncomingCall(call) => {
                        if ev_cfg.anti_call {
                            tracing::info!(
                                from = %redact_log(&call.from.to_string()),
                                "menolak panggilan masuk (ANTICALL aktif)"
                            );
                            if let Err(err) = client.voip().reject(&call).await {
                                tracing::warn!(error = %err, "gagal menolak panggilan masuk");
                            }
                        }
                    }
                    Event::UndecryptableMessage(u) => {
                        if u.is_unavailable && matches!(u.unavailable_type, UnavailableType::ViewOnce)
                        {
                            view_once::record_unavailable_view_once(u.info.id.as_str());
                            let chat_label = crate::roster::format_chat_with_cached_subject(
                                &u.info.source.chat.to_string(),
                            );
                            tracing::warn!(
                                id = %u.info.id,
                                chat = %chat_label,
                                "server WA mengirim stub <unavailable type='view_once'> tanpa mediaKey"
                            );
                        }
                    }
                    Event::LoggedOut(info) => {
                        let why = match info.reason {
                            ConnectFailureReason::LoggedOut => LogoutReason::DeviceUnpaired,
                            _ => LogoutReason::StreamError(401),
                        };
                        tracing::error!("Sesi WhatsApp logout: {why}");
                        *ev_term.lock().unwrap_or_else(|e| e.into_inner()) = Some(ShutdownReason::LoggedOut(why));
                        ev_notify.notify_one();
                    }
                    _ => {}
                }
            }
        })
        .on_message(move |ctx| {
            let cfg = Arc::clone(&msg_cfg);
            let state = Arc::clone(&msg_state);
            let defense = Arc::clone(&msg_defense);
            let ban = Arc::clone(&msg_ban);
            let throttle = Arc::clone(&msg_throttle);
            let dedup = Arc::clone(&msg_dedup);
            let roster = Arc::clone(&msg_roster);
            let restart = Arc::clone(&msg_restart);
            let claude_wake = Arc::clone(&msg_claude_wake);
            async move {
                let received_at = Instant::now();
                let chat_str = ctx.info.source.chat.to_string();
                ban.note_inbound(&chat_str);

                let dedup_key = format!(
                    "{chat_str}:{}:{}",
                    ctx.info.source.sender, ctx.info.id
                );
                if dedup.check_and_record(&dedup_key) {
                    return;
                }

                // Isolate command execution so slow operations never block incoming message delivery.
                tokio::spawn(async move {
                    if defender::check_and_enforce(
                        &ctx, &cfg, &state, &defense, &ban, &throttle, &roster,
                    )
                    .await
                    {
                        return;
                    }

                    view_once::record_view_once_snapshot(&ctx);
                    crate::sticker_pack::record_incoming_album_child(&chat_str, &ctx.message);
                    view_once::capture_if_spyrvo(&ctx, &cfg, &state, &ban, &throttle).await;

                    if defender::is_backlog_message(
                        ctx.info.is_offline,
                        ctx.info.timestamp.as_secs(),
                        defender::unix_now_secs(),
                        90,
                    ) {
                        return;
                    }

                    crate::sticker::note_incoming_push_name(&ctx).await;
                    if crate::sticker::try_consume_audio_session(&ctx, &ban, &throttle).await {
                        return;
                    }

                    let Ok(incoming) = build_incoming(&ctx, &cfg, &roster, received_at).await else {
                        return;
                    };
                    if cfg.auto_read && !ctx.info.source.is_from_me {
                        let sender = ctx.info.source.is_group.then_some(&ctx.info.source.sender);
                        let _ = ctx
                            .client
                            .mark_as_read(&ctx.info.source.chat, sender, &[ctx.info.id.as_str()])
                            .await;
                    }
                    if crate::downloader::yt::try_consume_search_reply(
                        &ctx, &incoming, &state, &ban, &throttle,
                    )
                    .await
                    {
                        return;
                    }
                    let actions = Arc::new(WaBotActions::new(
                        ctx,
                        Arc::clone(&cfg),
                        Arc::clone(&state),
                        defense,
                        ban,
                        throttle,
                        restart,
                        claude_wake,
                    ));
                    let _ = tokio::task::spawn_blocking(move || {
                        cel_router::dispatch(incoming, &cfg, &state, actions)
                    })
                    .await;
                });
            }
        })
        .build()
        .await;

    let bot = match bot {
        Ok(b) => b,
        Err(err) => return ShutdownReason::Fatal(format!("gagal inisialisasi Bot: {err}")),
    };

    if bot.client().pn().is_some() {
        bot.client()
            .set_client_profile(whatsapp_rust::ClientProfile::android("13"))
            .await;
    }

    let watchdog_client = bot.client();
    let claude_client = bot.client();
    let handle = bot.spawn();
    let maint_task = spawn_maintenance(backend, db_str);
    let watchdog_task = spawn_vps_watchdog(
        watchdog_client,
        Arc::clone(&cfg),
        Arc::clone(&state),
        Arc::clone(&ban_state),
        Arc::clone(&throttle),
    );
    let claude_task = spawn_claude_watcher(
        claude_client,
        Arc::clone(&cfg),
        Arc::clone(&state),
        Arc::clone(&ban_state),
        Arc::clone(&throttle),
        Arc::clone(&claude_wake),
    );

    let exit_reason = tokio::select! {
        reason = shutdown_signal() => reason,
        _ = restart_signal.notified() => ShutdownReason::RestartRequested,
        _ = shutdown_notify.notified() => {
            terminal_reason
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .unwrap_or(ShutdownReason::LoggedOut(LogoutReason::DeviceUnpaired))
        }
    };

    tracing::info!("Mematikan bot ({exit_reason})...");
    maint_task.abort();
    watchdog_task.abort();
    claude_task.abort();
    let _report = handle.shutdown().await;
    exit_reason
}

async fn shutdown_signal() -> ShutdownReason {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut sigterm) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => ShutdownReason::CtrlC,
                    _ = sigterm.recv() => ShutdownReason::CtrlC,
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
                ShutdownReason::CtrlC
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
        ShutdownReason::CtrlC
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_claude_referrals_under_one_hour() {
        let now = 1_800_000_000;
        assert!(is_recent_referral(now, now));
        assert!(is_recent_referral(now + 5, now));
        assert!(is_recent_referral(now - 3599, now));
        assert!(!is_recent_referral(now - 3600, now));
        assert!(!is_recent_referral(now - 7200, now));
        assert!(!is_recent_referral(0, now));
    }
}
