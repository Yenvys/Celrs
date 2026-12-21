use crate::actions::WaBotActions;
use crate::ban::BanState;
use crate::dedup::InboundDedup;
use crate::defender;
use crate::retry_quarantine;
use crate::roster::RosterCache;
use crate::serializer::build_incoming;
use crate::session_cleanup;
use crate::throttle::SendThrottle;
use crate::view_once;
use cel_core::{BotConfig, LoginMethod, redact_log};
use cel_store::RuntimeState;
use cel_types::{LogoutReason, ShutdownReason};
use std::fs;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use whatsapp_rust::pair_code::PairCodeOptions;
use whatsapp_rust::prelude::*;
use whatsapp_rust::wacore::store::traits::{Backend, DeviceStore, ProtocolStore};
use whatsapp_rust::wacore::types::events::{ConnectFailureReason, Event, UnavailableType};

const MAINTENANCE_INTERVAL_SECS: u64 = 600;
const TC_RETENTION_SECS: i64 = 7 * 86_400;

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn spawn_maintenance(store: Arc<SqliteStore>, db_path: String) -> JoinHandle<()> {
    tokio::spawn(async move {
        let period = Duration::from_secs(MAINTENANCE_INTERVAL_SECS);
        let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        loop {
            ticker.tick().await;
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
                        *ev_term.lock().unwrap() = Some(ShutdownReason::Fatal(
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
                                *ev_term.lock().unwrap() = Some(ShutdownReason::Fatal(
                                    "akun dikunci WhatsApp (403 AccountLocked)".to_owned(),
                                ));
                                ev_notify.notify_one();
                            }
                            ConnectFailureReason::ClientOutdated => {
                                *ev_term.lock().unwrap() = Some(ShutdownReason::Fatal(
                                    "versi WhatsApp Web kedaluwarsa (405 ClientOutdated)"
                                        .to_owned(),
                                ));
                                ev_notify.notify_one();
                            }
                            ConnectFailureReason::LoggedOut => {
                                *ev_term.lock().unwrap() =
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
                        *ev_term.lock().unwrap() = Some(ShutdownReason::LoggedOut(why));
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
                    let actions = Arc::new(WaBotActions::new(
                        ctx,
                        Arc::clone(&cfg),
                        Arc::clone(&state),
                        defense,
                        ban,
                        throttle,
                        restart,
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

    let handle = bot.spawn();
    let maint_task = spawn_maintenance(backend, db_str);

    let exit_reason = tokio::select! {
        reason = shutdown_signal() => reason,
        _ = restart_signal.notified() => ShutdownReason::RestartRequested,
        _ = shutdown_notify.notified() => {
            terminal_reason
                .lock()
                .unwrap()
                .take()
                .unwrap_or(ShutdownReason::LoggedOut(LogoutReason::DeviceUnpaired))
        }
    };

    tracing::info!("Mematikan bot ({exit_reason})...");
    maint_task.abort();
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
