use crate::ban::BanState;
use crate::defender::DefenseRuntime;
use crate::downloader;
use crate::media_ops;
use crate::session_cleanup;
use crate::sticker;
use crate::throttle::SendThrottle;
use crate::view_once;
use cel_core::{BotConfig, normalize_digits};
use cel_plugin_api::{
    BotActions, BotError, BotMode, BotResult, DefenseConfig, DefenseStatus, DownloadTarget,
    RuntimeSnapshot, SpyRvoStatus,
};
use cel_store::RuntimeState;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tokio::runtime::Handle;
use tokio::sync::Notify;
use whatsapp_rust::prelude::*;
use whatsapp_rust::wacore::proto_helpers::MessageExt;
use whatsapp_rust::waproto::whatsapp as wa;

pub struct WaBotActions {
    cfg: Arc<BotConfig>,
    msg_ctx: MessageContext,
    state: Arc<RuntimeState>,
    defense: Arc<DefenseRuntime>,
    ban: Arc<BanState>,
    throttle: Arc<SendThrottle>,
    restart_signal: Arc<Notify>,
    claude_wake: Arc<Notify>,
}

impl WaBotActions {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        msg_ctx: MessageContext,
        cfg: Arc<BotConfig>,
        state: Arc<RuntimeState>,
        defense: Arc<DefenseRuntime>,
        ban: Arc<BanState>,
        throttle: Arc<SendThrottle>,
        restart_signal: Arc<Notify>,
        claude_wake: Arc<Notify>,
    ) -> Self {
        Self {
            cfg,
            msg_ctx,
            state,
            defense,
            ban,
            throttle,
            restart_signal,
            claude_wake,
        }
    }

    fn block_on<F: std::future::Future>(&self, fut: F) -> F::Output {
        tokio::task::block_in_place(|| Handle::current().block_on(fut))
    }

    fn format_target_label(&self, jid: &str) -> String {
        if jid.ends_with("@g.us")
            && let Some(name) =
                self.block_on(crate::roster::resolve_group_subject(&self.msg_ctx.client, jid))
        {
            return format!("{jid} | {name}");
        }
        jid.to_owned()
    }

    fn ensure_send_allowed(&self, chat: &str) -> BotResult<()> {
        if !self.ban.may_send(chat, Instant::now()) {
            return Err(BotError::WhatsApp(
                "pengiriman ditahan sementara oleh guard ban/timelock".to_owned(),
            ));
        }
        Ok(())
    }

    fn send_message_returning_id(
        &self,
        to_jid: &Jid,
        mut payload: wa::Message,
        apply_ephemeral: bool,
    ) -> BotResult<String> {
        let chat = to_jid.to_string();
        self.ensure_send_allowed(&chat)?;
        if apply_ephemeral && let Some(exp) = self.msg_ctx.message.get_ephemeral_expiration() {
            payload.set_ephemeral_expiration(exp);
        }
        let is_group = chat.ends_with("@g.us");

        self.block_on(async {
            self.throttle.wait(&chat).await;
            let first = self
                .msg_ctx
                .client
                .send(whatsapp_rust::SendRequest::new(to_jid, payload.clone()))
                .await;
            match first {
                Ok(res) => Ok(res.message_id.to_string()),
                Err(err) if is_group && err.to_string().contains("code=400") => {
                    let chat_label =
                        crate::roster::resolve_chat_label(&self.msg_ctx.client, to_jid).await;
                    tracing::warn!(chat = %chat_label, "kirim grup gagal 400, menyegarkan routing grup");
                    let _ = self.msg_ctx.client.groups().refresh_routing_info(to_jid).await;
                    self.msg_ctx
                        .client
                        .send(whatsapp_rust::SendRequest::new(to_jid, payload))
                        .await
                        .map(|res| res.message_id.to_string())
                        .map_err(|e| BotError::WhatsApp(e.to_string()))
                }
                Err(err) => Err(BotError::WhatsApp(err.to_string())),
            }
        })
    }

    fn send_message_with_repair(
        &self,
        to_jid: &Jid,
        payload: wa::Message,
        apply_ephemeral: bool,
    ) -> BotResult<()> {
        self.send_message_returning_id(to_jid, payload, apply_ephemeral)
            .map(|_| ())
    }
}

impl BotActions for WaBotActions {
    fn send_text(&self, chat_jid: &str, text: &str) -> BotResult<()> {
        let jid: Jid = chat_jid
            .parse()
            .map_err(|e| BotError::WhatsApp(format!("JID tidak valid '{chat_jid}': {e}")))?;
        self.send_message_with_repair(&jid, wa::Message::text(text), false)
    }

    fn reply_text(&self, text: &str) -> BotResult<()> {
        let quote_ctx = self.msg_ctx.build_quote_context();
        let payload = wa::Message::text_with_context(text, quote_ctx);
        self.send_message_with_repair(&self.msg_ctx.info.source.chat, payload, true)
    }

    fn react(&self, emoji: &str) -> BotResult<()> {
        let chat = self.msg_ctx.info.source.chat.to_string();
        self.ensure_send_allowed(&chat)?;
        self.block_on(async {
            self.throttle.wait(&chat).await;
            self.msg_ctx.react(emoji).await
        })
        .map_err(|e| BotError::WhatsApp(e.to_string()))?;
        Ok(())
    }

    fn bot_name(&self) -> &str {
        &self.cfg.bot_name
    }

    fn current_mode(&self) -> BotMode {
        self.state.mode()
    }

    fn set_mode(&self, mode: BotMode) -> BotResult<()> {
        self.state.set_mode(mode)
    }

    fn prefix_config(&self) -> (Vec<String>, bool) {
        self.state
            .effective_prefixes(&self.cfg.prefixes, self.cfg.no_prefix)
    }

    fn set_prefix_config(
        &self,
        prefixes: Option<Vec<String>>,
        no_prefix: Option<bool>,
    ) -> BotResult<()> {
        self.state.set_prefix_config(prefixes, no_prefix)
    }

    fn request_restart(&self) {
        self.restart_signal.notify_one();
    }

    fn uptime_secs(&self) -> u64 {
        self.state.uptime_secs()
    }

    fn rss_kb(&self) -> Option<u64> {
        cel_core::rss_kb()
    }

    fn ping_wa_ms(&self) -> BotResult<f64> {
        let t0 = Instant::now();
        let query = whatsapp_rust::request::InfoQuery::get(
            "w:p",
            whatsapp_rust::jid_utils::server_jid().clone(),
            None,
        );
        self.block_on(self.msg_ctx.client.send_iq(query))
            .map_err(|e| BotError::WhatsApp(format!("WA ping gagal: {e}")))?;
        Ok(t0.elapsed().as_secs_f64() * 1000.0)
    }

    fn runtime_snapshot(&self) -> RuntimeSnapshot {
        let wa_db_bytes = std::fs::metadata(&self.cfg.wa_db_path)
            .ok()
            .map(|m| m.len());
        let (_, spyrvo_global, spyrvo_list) = self.state.spyrvo_status("");
        let def = self.defense.snapshot(self.state.defense_config());
        let (_, no_prefix) = self
            .state
            .effective_prefixes(&self.cfg.prefixes, self.cfg.no_prefix);
        RuntimeSnapshot {
            wa_db_bytes,
            lang: self.cfg.lang.code(),
            no_prefix,
            typo_suggest: self.cfg.typo_suggest,
            anti_call: self.cfg.anti_call,
            auto_read: self.cfg.auto_read,
            spyrvo_global,
            spyrvo_chats: spyrvo_list.len(),
            defense_active: def.config.active,
            defense_blocked: def.blocked_count,
        }
    }

    fn clean_sessions(&self) -> BotResult<u64> {
        let db = self.cfg.wa_db_path.to_string_lossy().into_owned();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let report = self.block_on(session_cleanup::clean(&db, now))?;
        Ok(report.total())
    }

    fn extract_view_once(&self) -> BotResult<()> {
        self.block_on(view_once::extract_and_send_quoted(
            &self.msg_ctx,
            &self.throttle,
            &self.ban,
        ))
    }

    fn spyrvo_status(&self, chat_jid: &str) -> SpyRvoStatus {
        let (chat_enabled, global_enabled, active_chats) = self.state.spyrvo_status(chat_jid);
        SpyRvoStatus {
            chat_enabled,
            global_enabled,
            active_chats,
        }
    }

    fn set_spyrvo_chat(&self, chat_jid: &str, enabled: bool) -> BotResult<()> {
        self.state.set_spyrvo_chat(chat_jid, enabled)
    }

    fn set_spyrvo_global(&self, enabled: bool) -> BotResult<()> {
        self.state.set_spyrvo_global(enabled)
    }

    fn spyrvo_target(&self) -> String {
        match self.state.spyrvo_target() {
            Some(jid) => self.format_target_label(&jid),
            None => "PC Owner (default)".to_owned(),
        }
    }

    fn set_spyrvo_target(&self, target: Option<String>) -> BotResult<()> {
        self.state.set_spyrvo_target(target)
    }

    fn defense_status(&self) -> DefenseStatus {
        self.defense.snapshot(self.state.defense_config())
    }

    fn set_defense_config(&self, next: DefenseConfig) -> BotResult<()> {
        self.state.update_defense_config(next)
    }

    fn download_and_send(&self, target: DownloadTarget) -> BotResult<()> {
        self.block_on(downloader::download_and_send(
            &self.msg_ctx,
            &self.throttle,
            &self.ban,
            target,
        ))
    }

    fn yt_search_and_send(
        &self,
        query: &str,
        default_format: cel_plugin_api::YoutubeFormat,
    ) -> BotResult<()> {
        let q = query.to_owned();
        let started = Instant::now();
        let items = self.block_on(async move {
            tokio::task::spawn_blocking(move || downloader::yt::search_top(&q, 5))
                .await
                .map_err(|e| BotError::Download(format!("worker pencarian gagal: {e}")))?
        })?;
        let text = downloader::yt::format_search_list(query, &items, started.elapsed().as_secs_f64());
        let quote_ctx = self.msg_ctx.build_quote_context();
        let payload = wa::Message::text_with_context(&text, quote_ctx);
        let sent_id =
            self.send_message_returning_id(&self.msg_ctx.info.source.chat, payload, true)?;
        downloader::yt::save_search_session(
            sent_id,
            self.msg_ctx.info.source.chat.to_string(),
            items,
            default_format,
        );
        Ok(())
    }

    fn play_audio(&self, query: &str, with_info_card: bool) -> BotResult<()> {
        self.block_on(async {
            if with_info_card {
                downloader::music::spotify_and_send(
                    &self.msg_ctx,
                    &self.throttle,
                    &self.ban,
                    query,
                )
                .await
            } else {
                downloader::music::play_and_send(
                    &self.msg_ctx,
                    &self.throttle,
                    &self.ban,
                    query,
                )
                .await
            }
        })
    }

    fn tagall_group(&self, message: &str) -> BotResult<()> {
        if !self.msg_ctx.info.source.is_group {
            return Err(BotError::WhatsApp(
                "perintah ini hanya bisa digunakan di dalam grup".to_owned(),
            ));
        }
        let chat = &self.msg_ctx.info.source.chat;
        let meta = self
            .block_on(self.msg_ctx.client.groups().fetch_metadata(chat))
            .map_err(|e| BotError::WhatsApp(format!("gagal mengambil daftar member grup: {e}")))?;

        let mut mentions = Vec::with_capacity(meta.participants.len());
        let mut mention_lines = Vec::with_capacity(meta.participants.len());
        for p in &meta.participants {
            let target_jid = p
                .phone_number
                .as_ref()
                .map(|pn| pn.to_non_ad())
                .unwrap_or_else(|| p.jid.to_non_ad());
            let label = target_jid.user.as_str();
            mention_lines.push(format!("> ◦ @{label}"));
            mentions.push(target_jid.to_string());
        }

        let body = format!(
            "♯ *MENTION ALL*\n\
             > *Pesan:* {message}\n\
             > *Total:* {} Member\n\n\
             {}",
            mentions.len(),
            mention_lines.join("\n")
        );

        let mut ci = self.msg_ctx.build_quote_context();
        ci.mentioned_jid = mentions;
        let mut ext = wa::message::ExtendedTextMessage::default();
        ext.text = Some(body);
        ext.context_info = waproto::protobuf::MessageField::some(ci);
        let mut payload = wa::Message::default();
        payload.extended_text_message = waproto::protobuf::MessageField::some(ext);

        self.send_message_with_repair(chat, payload, true)
    }

    fn convert_media(&self, format: &str) -> BotResult<()> {
        self.block_on(media_ops::convert_and_send(
            &self.msg_ctx,
            &self.throttle,
            &self.ban,
            format,
        ))
    }

    fn upscale_image(&self, scale: u8) -> BotResult<()> {
        self.block_on(media_ops::upscale_and_send(
            &self.msg_ctx,
            &self.throttle,
            &self.ban,
            scale,
        ))
    }

    fn ocr_image(&self) -> BotResult<()> {
        self.block_on(crate::img_tools::ocr_and_send(
            &self.msg_ctx,
            &self.throttle,
            &self.ban,
        ))
    }

    fn make_sticker(&self, opts: &str) -> BotResult<()> {
        self.block_on(sticker::make_sticker_and_send(
            &self.msg_ctx,
            &self.throttle,
            &self.ban,
            opts,
            &self.cfg.bot_name,
        ))
    }

    fn crop_media(&self, opts: &str) -> BotResult<()> {
        self.block_on(sticker::crop_media_and_send(
            &self.msg_ctx,
            &self.throttle,
            &self.ban,
            opts,
            &self.cfg.bot_name,
        ))
    }

    fn make_sticker_audio(&self, args: &str) -> BotResult<Option<String>> {
        self.block_on(sticker::make_sticker_audio_and_send(
            &self.msg_ctx,
            &self.throttle,
            &self.ban,
            args,
            &self.cfg.bot_name,
        ))
    }

    fn make_quote_chat(&self, text: &str) -> BotResult<()> {
        self.block_on(sticker::make_quote_chat_and_send(
            &self.msg_ctx,
            &self.throttle,
            &self.ban,
            text,
            &self.cfg.bot_name,
        ))
    }

    fn make_sticker_meme(&self, text: &str) -> BotResult<()> {
        self.block_on(sticker::make_sticker_meme_and_send(
            &self.msg_ctx,
            &self.throttle,
            &self.ban,
            text,
            &self.cfg.bot_name,
        ))
    }

    fn send_local_file(&self, path: &str, caption: Option<&str>) -> BotResult<()> {
        let p = std::path::Path::new(path);
        let bytes = std::fs::read(p)?;
        let filename = p
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("file.bin");
        self.block_on(media_ops::send_doc(
            &self.msg_ctx,
            &self.throttle,
            &self.ban,
            bytes,
            filename,
            "application/octet-stream",
            caption,
        ))
    }

    fn save_quoted_media(&self, dest_path: &str) -> BotResult<(String, usize)> {
        let media = self.block_on(media_ops::download_target_media(&self.msg_ctx))?;
        let raw_dest = std::path::PathBuf::from(dest_path);
        let dir_hint = dest_path.ends_with('/') || dest_path.ends_with('\\');
        let target = if raw_dest.is_dir() || dir_hint {
            std::fs::create_dir_all(&raw_dest)?;
            raw_dest.join(&media.filename)
        } else {
            if let Some(parent) = raw_dest.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)?;
            }
            raw_dest
        };
        let len = media.bytes.len();
        std::fs::write(&target, &media.bytes)?;
        Ok((target.to_string_lossy().into_owned(), len))
    }

    fn vps_watch_enabled(&self) -> bool {
        self.state.vps_watch()
    }

    fn set_vps_watch(&self, enabled: bool) -> BotResult<()> {
        self.state.set_vps_watch(enabled)
    }

    fn claude_watch_enabled(&self) -> bool {
        self.state.claude_watch()
    }

    fn set_claude_watch(&self, enabled: bool) -> BotResult<()> {
        self.state.set_claude_watch(enabled)?;
        if enabled {
            self.claude_wake.notify_one();
        }
        Ok(())
    }

    fn claude_watch_target(&self) -> String {
        let custom = self.state.claude_watch_target();
        let jid = custom
            .as_deref()
            .unwrap_or(crate::runner::CLAUDE_WATCH_TARGET_JID);
        self.format_target_label(jid)
    }

    fn set_claude_watch_target(&self, target: Option<String>) -> BotResult<()> {
        self.state.set_claude_watch_target(target)
    }

    fn claude_watch_threads_status(&self) -> &'static str {
        crate::threads_watch::status_label()
    }

    fn claude_watch_x_status(&self) -> &'static str {
        crate::x_watch::status_label()
    }

    fn claude_watch_check(&self) -> String {
        let now = cel_core::unix_now_secs();
        let format_hits = |res: BotResult<Vec<crate::threads_watch::ClaudeReferralHit>>| match res {
            Ok(items) => {
                let total = items.len();
                let fresh = items
                    .iter()
                    .filter(|h| crate::runner::is_recent_referral(h.taken_at, now))
                    .count();
                let latest = items
                    .first()
                    .map(|h| crate::runner::format_age_short(h.taken_at))
                    .unwrap_or_else(|| "-".to_owned());
                format!("OK · {total} hit ({fresh} < 1 jam, terbaru: {latest})")
            }
            Err(err) => format!("GAGAL · {err}"),
        };

        let threads_mode = crate::threads_watch::status_label();
        let threads_line = format_hits(crate::threads_watch::fetch_recent_referrals());
        let x_line = if crate::x_watch::is_configured() {
            format_hits(crate::x_watch::fetch_recent_referrals(&self.cfg.data_dir))
        } else {
            crate::x_watch::status_label().to_owned()
        };
        let target = self.claude_watch_target();
        let seen = self.state.claude_watch_seen_count();
        let enabled = if self.state.claude_watch() {
            "AKTIF"
        } else {
            "NONAKTIF"
        };
        format!(
            "> • *Status:* _{enabled}_ · *Seen:* {seen}\n\
             > • *Target:* _{target}_\n\
             > • *Threads ({threads_mode}):* {threads_line}\n\
             > • *X:* {x_line}"
        )
    }

    fn spawn_background(&self, work: Box<dyn FnOnce() + Send>) {
        tokio::task::spawn_blocking(work);
    }
}

pub fn own_numbers(client: &Client) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(pn) = client.pn() {
        let n = normalize_digits(&pn.to_string());
        if !n.is_empty() {
            out.push(n);
        }
    }
    if let Some(lid) = client.lid() {
        let n = normalize_digits(&lid.to_string());
        if !n.is_empty() {
            out.push(n);
        }
    }
    out
}
