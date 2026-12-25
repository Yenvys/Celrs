//! Local ffmpeg helpers + native WhatsApp single-media, album-canvas, and audio delivery.

use crate::ban::BanState;
use crate::throttle::SendThrottle;
use cel_core::{redact_log, run_command_with_timeout};
use cel_plugin_api::{BotError, BotResult};
use rand::Rng;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Duration;
use whatsapp_rust::bot::MessageContext;
use whatsapp_rust::media::{
    AudioOptions, ImageOptions, VideoOptions, audio_message, image_message, video_message,
};
use whatsapp_rust::prelude::*;
use whatsapp_rust::wacore::download::MediaType;
use whatsapp_rust::wacore::proto_helpers::{MessageExt, wrap_as_album_child};
use whatsapp_rust::waproto::whatsapp as wa;
use whatsapp_rust::{SendRequest, SendResult, UploadOptions};

static FFMPEG_BIN: OnceLock<Option<String>> = OnceLock::new();
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
pub struct MediaItem {
    pub bytes: Vec<u8>,
    pub is_video: bool,
    pub mime: Option<String>,
}

pub struct ResolvedDownload {
    pub platform: &'static str,
    pub author: Option<String>,
    pub title: Option<String>,
    pub items: Vec<MediaItem>,
    pub audio_bytes: Option<Vec<u8>>,
    pub audio_is_mp3: bool,
    pub require_audio: bool,
}

impl ResolvedDownload {
    pub fn format_caption(&self) -> String {
        let mut lines = vec![format!("♯ *{} DOWNLOADER*", self.platform.to_ascii_uppercase())];
        if let Some(a) = self.author.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            lines.push(format!("> *Author:* {a}"));
        }
        if let Some(t) = self.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let short: String = t.chars().take(280).collect();
            lines.push(format!("> *Konten:* {short}"));
        }
        lines.join("\n")
    }
}

pub fn ffmpeg_bin() -> Option<&'static str> {
    FFMPEG_BIN
        .get_or_init(|| find_binary("ffmpeg", "FFMPEG_PATH"))
        .as_deref()
}

pub use cel_core::find_binary;

pub(crate) struct TempFile(pub(crate) PathBuf);

impl TempFile {
    pub(crate) fn new(prefix: &str, ext: &str) -> Self {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("cel_{prefix}_{pid}_{seq}.{ext}"));
        Self(path)
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// shortcut: one limit for every media tool, split it when a real job needs more than 10 minutes.
pub(crate) const TOOL_TIMEOUT: Duration = Duration::from_secs(600);

/// `Command::output` with a time limit, so a stuck tool cannot hold a worker forever.
pub(crate) fn run_cli_timeout(
    cmd: &mut Command,
    timeout: Duration,
    label: &str,
) -> BotResult<std::process::Output> {
    let (stdout, stderr, status, timed_out) =
        run_command_with_timeout(cmd, timeout).map_err(|e| BotError::PluginExec(format!("{label} gagal: {e}")))?;
    if timed_out {
        return Err(BotError::PluginExec(format!("{label} timeout ({}s)", timeout.as_secs())));
    }
    let Some(st) = status else {
        return Err(BotError::PluginExec(format!("{label} berhenti tanpa status")));
    };
    Ok(std::process::Output {
        status: st,
        stdout,
        stderr,
    })
}

pub fn extract_mp3_from_bytes(input_bytes: &[u8], input_ext: &str) -> BotResult<Vec<u8>> {
    let Some(ffmpeg) = ffmpeg_bin() else {
        return Err(BotError::Download(
            "ffmpeg tidak ditemukan untuk ekstraksi audio MP3".to_owned(),
        ));
    };
    let in_tmp = TempFile::new("av_in", input_ext);
    let out_tmp = TempFile::new("av_out", "mp3");
    std::fs::write(&in_tmp.0, input_bytes)?;

    let out = run_cli_timeout(
        Command::new(ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-i",
                &in_tmp.0.to_string_lossy(),
                "-vn",
                "-c:a",
                "libmp3lame",
                "-b:a",
                "192k",
                "-f",
                "mp3",
                &out_tmp.0.to_string_lossy(),
                "-y",
            ]),
        TOOL_TIMEOUT,
        "ffmpeg",
    )?;

    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(BotError::Download(format!("ffmpeg MP3 gagal: {}", err.trim())));
    }
    let bytes = std::fs::read(&out_tmp.0)?;
    if bytes.is_empty() {
        return Err(BotError::Download("hasil konversi MP3 kosong".to_owned()));
    }
    Ok(bytes)
}

pub fn ensure_mp4_faststart(input_bytes: &[u8]) -> Vec<u8> {
    let is_html_or_json = input_bytes
        .iter()
        .take(32)
        .copied()
        .find(|b| !b.is_ascii_whitespace())
        .is_some_and(|b| b == b'<' || b == b'{');
    if is_html_or_json {
        return input_bytes.to_vec();
    }

    let Some(ffmpeg) = ffmpeg_bin() else {
        return input_bytes.to_vec();
    };
    let in_tmp = TempFile::new("vid_in", "mp4");
    let out_tmp = TempFile::new("vid_out", "mp4");
    if std::fs::write(&in_tmp.0, input_bytes).is_err() {
        return input_bytes.to_vec();
    }

    let ok = run_cli_timeout(
        Command::new(ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-i",
                &in_tmp.0.to_string_lossy(),
                "-c",
                "copy",
                "-movflags",
                "+faststart",
                &out_tmp.0.to_string_lossy(),
                "-y",
            ]),
        TOOL_TIMEOUT,
        "ffmpeg",
    )
    .is_ok_and(|o| o.status.success());

    if ok
        && let Ok(bytes) = std::fs::read(&out_tmp.0)
        && bytes.len() > 4096
    {
        return bytes;
    }
    input_bytes.to_vec()
}

pub fn mux_video_audio_mp4(video_bytes: &[u8], audio_bytes: &[u8]) -> BotResult<Vec<u8>> {
    let Some(ffmpeg) = ffmpeg_bin() else {
        return Err(BotError::Download(
            "ffmpeg tidak ditemukan untuk menggabungkan video+audio YouTube".to_owned(),
        ));
    };
    let v_tmp = TempFile::new("yt_v", "mp4");
    let a_tmp = TempFile::new("yt_a", "m4a");
    let out_tmp = TempFile::new("yt_mux", "mp4");
    std::fs::write(&v_tmp.0, video_bytes)?;
    std::fs::write(&a_tmp.0, audio_bytes)?;

    let out = run_cli_timeout(
        Command::new(ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-i",
                &v_tmp.0.to_string_lossy(),
                "-i",
                &a_tmp.0.to_string_lossy(),
                "-c:v",
                "copy",
                "-c:a",
                "aac",
                "-movflags",
                "+faststart",
                "-shortest",
                &out_tmp.0.to_string_lossy(),
                "-y",
            ]),
        TOOL_TIMEOUT,
        "ffmpeg",
    )?;

    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(BotError::Download(format!("ffmpeg mux gagal: {}", err.trim())));
    }
    let bytes = std::fs::read(&out_tmp.0)?;
    if bytes.is_empty() {
        return Err(BotError::Download("hasil mux MP4 kosong".to_owned()));
    }
    Ok(bytes)
}

pub(crate) async fn upload_and_build_media(
    client: &Client,
    item: MediaItem,
    caption: Option<&str>,
    quote_ctx: Option<Box<wa::ContextInfo>>,
) -> BotResult<wa::Message> {
    if item.is_video {
        let up = client
            .upload(item.bytes, MediaType::Video, UploadOptions::default())
            .await
            .map_err(|e| BotError::WhatsApp(format!("unggah video gagal: {e}")))?;
        let mut opts = VideoOptions::default()
            .with_mimetype(item.mime.unwrap_or_else(|| "video/mp4".to_owned()));
        if let Some(c) = caption.filter(|s| !s.is_empty()) {
            opts = opts.with_caption(c.to_owned());
        }
        if let Some(ci) = quote_ctx {
            opts = opts.with_context_info(ci);
        }
        Ok(video_message(up, opts))
    } else {
        let up = client
            .upload(item.bytes, MediaType::Image, UploadOptions::default())
            .await
            .map_err(|e| BotError::WhatsApp(format!("unggah gambar gagal: {e}")))?;
        let mut opts = ImageOptions::default()
            .with_mimetype(item.mime.unwrap_or_else(|| "image/jpeg".to_owned()));
        if let Some(c) = caption.filter(|s| !s.is_empty()) {
            opts = opts.with_caption(c.to_owned());
        }
        if let Some(ci) = quote_ctx {
            opts = opts.with_context_info(ci);
        }
        Ok(image_message(up, opts))
    }
}

/// Sends to the chat the command came from, so that chat's disappearing-message timer applies.
pub(crate) async fn send_checked(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    chat_jid: &Jid,
    mut payload: wa::Message,
) -> BotResult<SendResult> {
    if let Some(exp) = msg_ctx.message.get_ephemeral_expiration() {
        payload.set_ephemeral_expiration(exp);
    }
    send_guarded(&msg_ctx.client, throttle, ban, chat_jid, payload).await
}

pub(crate) async fn send_guarded(
    client: &Client,
    throttle: &SendThrottle,
    ban: &BanState,
    chat_jid: &Jid,
    payload: wa::Message,
) -> BotResult<SendResult> {
    let chat_str = chat_jid.to_string();
    ban.ensure_may_send(&chat_str)?;
    throttle.wait(&chat_str).await;
    let first = client.send(SendRequest::new(chat_jid, payload.clone())).await;
    match first {
        Err(err) if chat_str.ends_with("@g.us") && err.to_string().contains("code=400") => {
            let chat_label = crate::roster::resolve_chat_label(client, chat_jid).await;
            tracing::warn!(chat = %redact_log(&chat_label), "kirim grup gagal 400, menyegarkan routing grup");
            let _ = client.groups().refresh_routing_info(chat_jid).await;
            client.send(SendRequest::new(chat_jid, payload)).await
        }
        other => other,
    }
    .map_err(|e| BotError::WhatsApp(e.to_string()))
}

/// Sends `text` to every target and tells whether at least one of them got it.
pub(crate) async fn send_text_to_all(
    client: &Client,
    throttle: &SendThrottle,
    ban: &BanState,
    targets: &[Jid],
    text: &str,
) -> bool {
    let mut delivered = false;
    for jid in targets {
        match send_guarded(client, throttle, ban, jid, wa::Message::text(text)).await {
            Ok(_) => delivered = true,
            Err(err) => {
                let target = redact_log(&jid.to_string());
                tracing::warn!(target = %target, error = %err, "gagal kirim notifikasi");
            }
        }
    }
    delivered
}

pub async fn deliver_download(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    dl: ResolvedDownload,
) -> BotResult<()> {
    let chat_jid = &msg_ctx.info.source.chat;
    let quote_ctx = Some(Box::new(msg_ctx.build_quote_context()));
    let caption = dl.format_caption();

    // 1. Deliver media (single message OR native WhatsApp Album canvas when > 1)
    if dl.items.len() > 1 {
        // Send caption bubble first quoting trigger message, then album canvas.
        let cap_res = send_checked(
            msg_ctx,
            throttle,
            ban,
            chat_jid,
            wa::Message::text_with_context(&caption, msg_ctx.build_quote_context()),
        )
        .await
        .ok();

        let own_pn = msg_ctx.client.pn().map(|j| j.to_string());
        let album_quote = cap_res
            .as_ref()
            .map(|r| {
                let mut ci = wa::ContextInfo::default();
                ci.stanza_id = Some(r.message_id.to_string());
                ci.participant = own_pn.clone();
                ci.quoted_message = waproto::protobuf::MessageField::some((*r.message).clone());
                ci
            })
            .unwrap_or_else(|| msg_ctx.build_quote_context());

        let image_count = dl.items.iter().filter(|i| !i.is_video).count() as u32;
        let video_count = dl.items.iter().filter(|i| i.is_video).count() as u32;

        let mut album_parent = wa::Message::default();
        let mut secret = vec![0u8; 32];
        rand::rng().fill_bytes(&mut secret);
        album_parent.message_context_info = waproto::protobuf::MessageField::some({
            let mut mci = wa::MessageContextInfo::default();
            mci.message_secret = Some(secret);
            mci
        });
        album_parent.album_message = waproto::protobuf::MessageField::some({
            let mut am = wa::message::AlbumMessage::default();
            am.expected_image_count = Some(image_count);
            am.expected_video_count = Some(video_count);
            am.context_info = waproto::protobuf::MessageField::some(album_quote);
            am
        });

        let parent_sent = send_checked(msg_ctx, throttle, ban, chat_jid, album_parent).await;
        match parent_sent {
            Ok(parent_res) => {
                let mut parent_key = wa::MessageKey::default();
                parent_key.remote_jid = Some(chat_jid.to_string());
                parent_key.from_me = Some(true);
                parent_key.id = Some(parent_res.message_id.to_string());
                if msg_ctx.info.source.is_group
                    && let Some(own) = own_pn.as_ref()
                {
                    parent_key.participant = Some(own.clone());
                }

                let parent_id_str = parent_res.message_id.to_string();
                for item in &dl.items {
                    let inner = upload_and_build_media(&msg_ctx.client, item.clone(), None, None).await?;
                    crate::sticker_pack::record_album_child(&chat_jid.to_string(), &parent_id_str, &inner);
                    let child = wrap_as_album_child(inner, parent_key.clone());
                    send_checked(msg_ctx, throttle, ban, chat_jid, child).await?;
                }
            }
            Err(album_err) => {
                tracing::warn!(err = %album_err, "gagal kirim album native, fallback kirim berurutan");
                for (idx, item) in dl.items.iter().enumerate() {
                    let item_cap = (idx == 0 && cap_res.is_none()).then_some(caption.as_str());
                    let item_quote = (idx == 0).then(|| Box::new(msg_ctx.build_quote_context()));
                    let msg = upload_and_build_media(&msg_ctx.client, item.clone(), item_cap, item_quote).await?;
                    send_checked(msg_ctx, throttle, ban, chat_jid, msg).await?;
                }
            }
        }
    } else if let Some(item) = dl.items.first() {
        let msg = upload_and_build_media(&msg_ctx.client, item.clone(), Some(&caption), quote_ctx).await?;
        send_checked(msg_ctx, throttle, ban, chat_jid, msg).await?;
    }

    // 2. Deliver audio (either explicit MP3 download like YouTube -mp3 OR required post-media audio for TT/IG)
    let mut final_audio = dl.audio_bytes;
    let mut is_mp3 = dl.audio_is_mp3;

    if final_audio.is_none()
        && dl.require_audio
        && let Some(first_vid) = dl.items.iter().find(|i| i.is_video)
    {
        match extract_mp3_from_bytes(&first_vid.bytes, "mp4") {
            Ok(mp3) => {
                final_audio = Some(mp3);
                is_mp3 = true;
            }
            Err(e) => tracing::warn!(err = %e, "ekstraksi MP3 dari video gagal"),
        }
    }

    if let Some(raw_audio) = final_audio
        && !raw_audio.is_empty()
    {
        let (audio_bytes, mime) = if is_mp3 {
            (raw_audio, "audio/mpeg".to_owned())
        } else if let Ok(mp3) = extract_mp3_from_bytes(&raw_audio, "m4a") {
            (mp3, "audio/mpeg".to_owned())
        } else {
            (raw_audio, "audio/mp4".to_owned())
        };

        let up = msg_ctx
            .client
            .upload(audio_bytes, MediaType::Audio, UploadOptions::default())
            .await
            .map_err(|e| BotError::WhatsApp(format!("unggah audio gagal: {e}")))?;
        let opts = AudioOptions::default()
            .with_mimetype(mime)
            .with_ptt(false)
            .with_context_info(Box::new(msg_ctx.build_quote_context()));
        let audio_msg = audio_message(up, opts);
        send_checked(msg_ctx, throttle, ban, chat_jid, audio_msg).await?;
    }

    Ok(())
}
