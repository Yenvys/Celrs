//! Sticker makers (`s`, `sa`, `qc`, `sm`) running purely on local `ffmpeg` + WhatsApp protos.

use crate::ban::BanState;
use crate::downloader::http::get_bytes;
use crate::downloader::media::{TempFile, ffmpeg_bin, send_checked};
use crate::identity;
use crate::media_ops::{
    IncomingMedia, SourceKind, download_target_media, ext_from_mime, run_ffmpeg_convert,
    sticker_message_from_upload,
};
use crate::serializer::extract_text_body;
use crate::throttle::SendThrottle;
use cel_plugin_api::{BotError, BotResult};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::process::Command;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use whatsapp_rust::UploadOptions;
use whatsapp_rust::bot::MessageContext;
use whatsapp_rust::download::DownloadLimits;
use whatsapp_rust::features::{ProfilePictureLookup, ProfilePictureRequest, ProfilePictureTarget, ProfilePictureType};
use whatsapp_rust::media::{AudioOptions, audio_message};
use whatsapp_rust::prelude::*;
use whatsapp_rust::wacore::download::MediaType;
use whatsapp_rust::wacore::proto_helpers::MessageExt;
use whatsapp_rust::waproto::whatsapp as wa;

const SA_SESSION_TTL: Duration = Duration::from_secs(60);
const MAX_PUSH_NAME_CACHE: usize = 2048;
const MAX_AVATAR_BYTES: u64 = 5 * 1024 * 1024;
const MAX_AUDIO_STICKER_SECS: u32 = 36;

#[derive(Clone)]
struct AudioStickerSession {
    sticker_webp: Vec<u8>,
    is_animated: bool,
    expires_at: Instant,
}

static AUDIO_SESSIONS: LazyLock<Mutex<HashMap<String, AudioStickerSession>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

static PUSH_NAMES: LazyLock<Mutex<(HashMap<String, String>, VecDeque<String>)>> =
    LazyLock::new(|| Mutex::new((HashMap::new(), VecDeque::new())));

pub fn session_key(chat_jid: &str, sender_key: &str) -> String {
    format!("{chat_jid}:{sender_key}")
}

fn store_push_name(key: &str, name: &str) {
    let clean = name.trim();
    if key.is_empty() || clean.is_empty() {
        return;
    }
    let mut guard = PUSH_NAMES.lock().unwrap_or_else(|e| e.into_inner());
    let (map, order) = &mut *guard;
    if !map.contains_key(key) {
        order.push_back(key.to_owned());
        if order.len() > MAX_PUSH_NAME_CACHE
            && let Some(old) = order.pop_front()
        {
            map.remove(&old);
        }
    }
    map.insert(key.to_owned(), clean.to_owned());
}

fn lookup_push_name(jid: &str, num: &str) -> Option<String> {
    let guard = PUSH_NAMES.lock().unwrap_or_else(|e| e.into_inner());
    let map = &guard.0;
    if !num.is_empty()
        && let Some(n) = map.get(num)
    {
        return Some(n.clone());
    }
    if !jid.is_empty()
        && let Some(n) = map.get(jid)
    {
        return Some(n.clone());
    }
    None
}

pub async fn note_incoming_push_name(ctx: &MessageContext) {
    let name = ctx.info.push_name.trim();
    if name.is_empty() {
        return;
    }
    let raw_sender = ctx.info.source.sender.to_string();
    store_push_name(&raw_sender, name);
    let resolved = identity::resolve_sender(ctx).await;
    store_push_name(&resolved.jid, name);
    store_push_name(&resolved.num, name);
}

fn prune_expired_sessions(map: &mut HashMap<String, AudioStickerSession>, now: Instant) {
    map.retain(|_, s| s.expires_at > now);
}

fn set_audio_session(key: String, sticker_webp: Vec<u8>, is_animated: bool) {
    let now = Instant::now();
    let mut map = AUDIO_SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
    prune_expired_sessions(&mut map, now);
    map.insert(
        key,
        AudioStickerSession {
            sticker_webp,
            is_animated,
            expires_at: now + SA_SESSION_TTL,
        },
    );
}

fn take_audio_session(key: &str) -> Option<AudioStickerSession> {
    let now = Instant::now();
    let mut map = AUDIO_SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
    prune_expired_sessions(&mut map, now);
    map.remove(key)
}

fn peek_has_audio_session(key: &str) -> bool {
    let now = Instant::now();
    let mut map = AUDIO_SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
    prune_expired_sessions(&mut map, now);
    map.contains_key(key)
}

fn ffmpeg_filter_path(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    s.replace(':', "\\:").replace('\'', "\\'")
}

fn find_font(impact: bool, bold: bool) -> Option<&'static str> {
    let candidates: &[&str] = if impact {
        &[
            "C:\\Windows\\Fonts\\impact.ttf",
            "C:\\Windows\\Fonts\\segoeuib.ttf",
            "C:\\Windows\\Fonts\\arialbd.ttf",
            "/usr/share/fonts/truetype/msttcorefonts/Impact.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
            "/usr/share/fonts/opentype/noto/NotoSans-Bold.ttf",
        ]
    } else if bold {
        &[
            "C:\\Windows\\Fonts\\segoeuib.ttf",
            "C:\\Windows\\Fonts\\arialbd.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
            "/usr/share/fonts/opentype/noto/NotoSans-Bold.ttf",
        ]
    } else {
        &[
            "C:\\Windows\\Fonts\\segoeui.ttf",
            "C:\\Windows\\Fonts\\arial.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
            "/usr/share/fonts/opentype/noto/NotoSans-Regular.ttf",
        ]
    };
    candidates.iter().copied().find(|p| Path::new(p).exists())
}

fn font_option(impact: bool, bold: bool) -> String {
    match find_font(impact, bold) {
        Some(p) => format!("fontfile='{}':", ffmpeg_filter_path(Path::new(p))),
        None => String::new(),
    }
}

fn sanitize_drawtext(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c == '\r' || c == '\t' {
                ' '
            } else if c.is_control() && c != '\n' {
                ' '
            } else {
                c
            }
        })
        .collect()
}

pub fn wrap_lines(text: &str, max_chars: usize, max_lines: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for para in text.lines() {
        let words: Vec<&str> = para.split_whitespace().collect();
        if words.is_empty() {
            if !lines.is_empty() && lines.len() < max_lines {
                lines.push(String::new());
            }
            continue;
        }
        let mut current = String::new();
        for w in words {
            let w_len = w.chars().count();
            if current.is_empty() {
                if w_len > max_chars {
                    let mut rest = w;
                    while rest.chars().count() > max_chars {
                        let chunk: String = rest.chars().take(max_chars).collect();
                        lines.push(chunk);
                        if lines.len() >= max_lines {
                            return lines;
                        }
                        let byte_idx = rest
                            .char_indices()
                            .nth(max_chars)
                            .map(|(i, _)| i)
                            .unwrap_or(rest.len());
                        rest = &rest[byte_idx..];
                    }
                    current = rest.to_owned();
                } else {
                    current = w.to_owned();
                }
            } else if current.chars().count() + 1 + w_len <= max_chars {
                current.push(' ');
                current.push_str(w);
            } else {
                lines.push(current);
                if lines.len() >= max_lines {
                    return lines;
                }
                if w_len > max_chars {
                    let chunk: String = w.chars().take(max_chars.saturating_sub(1)).collect();
                    lines.push(format!("{chunk}..."));
                    current = String::new();
                    if lines.len() >= max_lines {
                        return lines;
                    }
                } else {
                    current = w.to_owned();
                }
            }
        }
        if !current.is_empty() {
            lines.push(current);
            if lines.len() >= max_lines {
                return lines;
            }
        }
    }
    lines
}

pub fn parse_meme_split(raw: &str) -> Option<(Option<String>, Option<String>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((top, bottom)) = trimmed.split_once('|') {
        let t = top.trim();
        let b = bottom.trim();
        let top_opt = (!t.is_empty()).then(|| t.to_owned());
        let bot_opt = (!b.is_empty()).then(|| b.to_owned());
        if top_opt.is_none() && bot_opt.is_none() {
            None
        } else {
            Some((top_opt, bot_opt))
        }
    } else {
        Some((None, Some(trimmed.to_owned())))
    }
}

fn ogg_opus_duration_secs(bytes: &[u8]) -> u32 {
    // Scan backwards for last OggS page capture pattern; granule_position at +6..+14 @ 48kHz
    let mut i = bytes.len().saturating_sub(14);
    while i > 0 {
        if bytes[i..].starts_with(b"OggS") {
            let granule = u64::from_le_bytes([
                bytes[i + 6],
                bytes[i + 7],
                bytes[i + 8],
                bytes[i + 9],
                bytes[i + 10],
                bytes[i + 11],
                bytes[i + 12],
                bytes[i + 13],
            ]);
            if granule > 0 && granule != u64::MAX {
                let secs = ((granule + 47_999) / 48_000) as u32;
                return secs.clamp(1, MAX_AUDIO_STICKER_SECS);
            }
        }
        i -= 1;
    }
    ((bytes.len() / 6000) as u32).clamp(1, MAX_AUDIO_STICKER_SECS)
}

pub(crate) fn encode_sticker_webp(media: &IncomingMedia, crop: bool) -> BotResult<(Vec<u8>, bool)> {
    if media.kind == SourceKind::Sticker && !crop {
        return Ok((media.bytes.clone(), media.is_animated));
    }

    let in_ext = ext_from_mime(&media.mime, "bin").to_owned();
    let vf = if crop {
        "scale=512:512:force_original_aspect_ratio=increase,crop=512:512"
    } else {
        "scale=512:512:force_original_aspect_ratio=decrease,pad=512:512:(ow-iw)/2:(oh-ih)/2:color=0x00000000"
    };

    match media.kind {
        SourceKind::Video => {
            let filter = format!("fps=15,{vf},format=rgba");
            let bytes = run_ffmpeg_convert(
                &media.bytes,
                &in_ext,
                "webp",
                &[
                    "-t",
                    "8",
                    "-vf",
                    &filter,
                    "-loop",
                    "0",
                    "-preset",
                    "default",
                    "-an",
                    "-vsync",
                    "0",
                    "-c:v",
                    "libwebp",
                ],
            )?;
            Ok((bytes, true))
        }
        SourceKind::Image | SourceKind::Sticker => {
            if media.is_animated {
                let filter = format!("fps=15,{vf},format=rgba");
                let bytes = run_ffmpeg_convert(
                    &media.bytes,
                    &in_ext,
                    "webp",
                    &[
                        "-t",
                        "8",
                        "-vf",
                        &filter,
                        "-loop",
                        "0",
                        "-preset",
                        "default",
                        "-an",
                        "-vsync",
                        "0",
                        "-c:v",
                        "libwebp",
                    ],
                )?;
                Ok((bytes, true))
            } else {
                let filter = format!("{vf},format=rgba");
                let bytes = run_ffmpeg_convert(
                    &media.bytes,
                    &in_ext,
                    "webp",
                    &["-vf", &filter, "-frames:v", "1", "-c:v", "libwebp"],
                )?;
                Ok((bytes, false))
            }
        }
        _ => Err(BotError::PluginExec(
            "media harus berupa gambar, video, atau stiker".to_owned(),
        )),
    }
}

fn encode_opus_audio(bytes: &[u8], in_ext: &str) -> BotResult<(Vec<u8>, u32)> {
    let ogg = run_ffmpeg_convert(
        bytes,
        in_ext,
        "ogg",
        &[
            "-vn",
            "-t",
            "36",
            "-c:a",
            "libopus",
            "-b:a",
            "48k",
            "-ac",
            "1",
            "-ar",
            "48000",
        ],
    )
    .map_err(|e| {
        let msg = e.to_string();
        if msg.contains("does not contain any stream") || msg.contains("matches no streams") {
            BotError::PluginExec("video ini tidak memiliki track audio".to_owned())
        } else {
            e
        }
    })?;
    let secs = ogg_opus_duration_secs(&ogg);
    Ok((ogg, secs))
}

async fn send_audio_sticker(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    sticker_webp: Vec<u8>,
    is_animated: bool,
    ogg_bytes: Vec<u8>,
    audio_secs: u32,
) -> BotResult<()> {
    let chat_jid = &msg_ctx.info.source.chat;
    let quote_ctx = Some(Box::new(msg_ctx.build_quote_context()));

    let stk_up = msg_ctx
        .client
        .upload(sticker_webp, MediaType::Sticker, UploadOptions::default())
        .await
        .map_err(|e| BotError::WhatsApp(format!("unggah stiker gagal: {e}")))?;

    let aud_up = msg_ctx
        .client
        .upload(ogg_bytes, MediaType::Audio, UploadOptions::default())
        .await
        .map_err(|e| BotError::WhatsApp(format!("unggah audio stiker gagal: {e}")))?;

    let mut aud_proto = audio_message(
        aud_up,
        AudioOptions::default()
            .with_mimetype("audio/ogg; codecs=opus")
            .with_ptt(false)
            .with_duration_seconds(audio_secs.clamp(1, MAX_AUDIO_STICKER_SECS)),
    );
    let inner_audio = aud_proto
        .audio_message
        .take()
        .ok_or_else(|| BotError::PluginExec("gagal menyusun payload AudioMessage".to_owned()))?;

    let mut inner_msg = sticker_message_from_upload(stk_up, is_animated, quote_ctx);
    if let Some(mut s) = inner_msg.sticker_message.take() {
        s.audio = Some(wa::message::sticker_message::Audio::AudioMessage(Box::new(
            inner_audio,
        )));
        inner_msg.sticker_message = waproto::protobuf::MessageField::some(s);
    }

    let mut fpm = wa::message::FutureProofMessage::default();
    fpm.message = waproto::protobuf::MessageField::some(inner_msg);

    let mut payload = wa::Message::default();
    payload.audio_sticker_message = waproto::protobuf::MessageField::some(fpm);

    send_checked(msg_ctx, throttle, ban, chat_jid, payload).await?;
    Ok(())
}

pub fn parse_watermark_split(raw: &str) -> Option<(String, String)> {
    let (pack, author) = raw.split_once('|')?;
    let p = pack.trim().to_owned();
    let a = author.trim().to_owned();
    if p.is_empty() && a.is_empty() {
        None
    } else {
        Some((p, a))
    }
}

fn build_exif_payload(packname: &str, author: &str) -> Vec<u8> {
    let uid = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let json = serde_json::json!({
        "sticker-pack-id": format!("cel-sticker-{uid}"),
        "sticker-pack-name": packname,
        "sticker-pack-publisher": author,
        "emojis": ["✨"]
    });
    let json_bytes = serde_json::to_vec(&json).unwrap_or_default();
    let mut header: [u8; 22] = [
        0x49, 0x49, 0x2a, 0x00, 0x08, 0x00, 0x00, 0x00, 0x01, 0x00, 0x41, 0x57, 0x07, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x16, 0x00, 0x00, 0x00,
    ];
    let len_le = (json_bytes.len() as u32).to_le_bytes();
    header[14..18].copy_from_slice(&len_le);

    let mut out = Vec::with_capacity(header.len() + json_bytes.len());
    out.extend_from_slice(&header);
    out.extend_from_slice(&json_bytes);
    out
}

pub fn inject_webp_exif(webp: &[u8], packname: &str, author: &str) -> Vec<u8> {
    if webp.len() < 16 || &webp[0..4] != b"RIFF" || &webp[8..12] != b"WEBP" {
        return webp.to_vec();
    }

    let mut chunks: Vec<([u8; 4], Vec<u8>)> = Vec::new();
    let mut offset = 12usize;
    let mut has_vp8x = false;
    let mut is_anim = false;
    let mut has_alpha = false;
    let mut canvas_w_minus1: u32 = 511;
    let mut canvas_h_minus1: u32 = 511;

    while offset + 8 <= webp.len() {
        let id: [u8; 4] = [
            webp[offset],
            webp[offset + 1],
            webp[offset + 2],
            webp[offset + 3],
        ];
        let size = u32::from_le_bytes([
            webp[offset + 4],
            webp[offset + 5],
            webp[offset + 6],
            webp[offset + 7],
        ]) as usize;
        let padded = size.saturating_add(size % 2);
        let end = (offset + 8 + padded).min(webp.len());
        let chunk = webp[offset..end].to_vec();

        if &id == b"VP8X" {
            has_vp8x = true;
        } else if &id == b"ANIM" || &id == b"ANMF" {
            is_anim = true;
        } else if &id == b"ALPH" {
            has_alpha = true;
        } else if &id == b"VP8 " && chunk.len() >= 18 && &chunk[11..14] == [0x9d, 0x01, 0x2a] {
            let w = (u16::from_le_bytes([chunk[14], chunk[15]]) & 0x3fff) as u32;
            let h = (u16::from_le_bytes([chunk[16], chunk[17]]) & 0x3fff) as u32;
            if w > 0 && h > 0 {
                canvas_w_minus1 = w - 1;
                canvas_h_minus1 = h - 1;
            }
        } else if &id == b"VP8L" && chunk.len() >= 13 && chunk[8] == 0x2f {
            has_alpha = true;
            let bits = u32::from_le_bytes([chunk[9], chunk[10], chunk[11], chunk[12]]);
            let w = (bits & 0x3fff) + 1;
            let h = ((bits >> 14) & 0x3fff) + 1;
            if w > 0 && h > 0 {
                canvas_w_minus1 = w - 1;
                canvas_h_minus1 = h - 1;
            }
        }

        if &id != b"EXIF" {
            chunks.push((id, chunk));
        }
        if end <= offset {
            break;
        }
        offset = end;
    }

    if !has_vp8x {
        let mut vp8x = vec![0u8; 18];
        vp8x[0..4].copy_from_slice(b"VP8X");
        vp8x[4..8].copy_from_slice(&10u32.to_le_bytes());
        vp8x[8] = 0x08 | if has_alpha { 0x10 } else { 0 } | if is_anim { 0x02 } else { 0 };
        let wb = canvas_w_minus1.to_le_bytes();
        let hb = canvas_h_minus1.to_le_bytes();
        vp8x[12..15].copy_from_slice(&wb[0..3]);
        vp8x[15..18].copy_from_slice(&hb[0..3]);
        chunks.insert(0, (*b"VP8X", vp8x));
    } else if let Some((_, vp8x)) = chunks.iter_mut().find(|(id, _)| id == b"VP8X")
        && vp8x.len() >= 18
    {
        vp8x[8] |= 0x08;
        if is_anim {
            vp8x[8] |= 0x02;
        }
    }

    let exif = build_exif_payload(packname, author);
    let mut exif_chunk = Vec::with_capacity(8 + exif.len() + 1);
    exif_chunk.extend_from_slice(b"EXIF");
    exif_chunk.extend_from_slice(&(exif.len() as u32).to_le_bytes());
    exif_chunk.extend_from_slice(&exif);
    if exif.len() % 2 == 1 {
        exif_chunk.push(0);
    }
    chunks.push((*b"EXIF", exif_chunk));

    let body_len: usize = chunks.iter().map(|(_, c)| c.len()).sum();
    let mut out = Vec::with_capacity(12 + body_len);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((body_len + 4) as u32).to_le_bytes());
    out.extend_from_slice(b"WEBP");
    for (_, c) in chunks {
        out.extend_from_slice(&c);
    }
    out
}

async fn try_rename_target_sticker(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    raw_text: &str,
) -> Option<BotResult<()>> {
    let (pack, author) = parse_watermark_split(raw_text)?;
    let candidate = msg_ctx
        .message
        .context_info()
        .and_then(|ci| ci.quoted_message.as_option())
        .unwrap_or(&msg_ctx.message);
    let stk = candidate.get_base_message().sticker_message.as_option()?;

    let raw_bytes = match msg_ctx
        .client
        .download(stk, DownloadLimits::default())
        .await
    {
        Ok(b) => b,
        Err(err) => {
            return Some(Err(BotError::WhatsApp(format!(
                "gagal mengunduh stiker untuk rename watermark: {err}"
            ))));
        }
    };

    let is_anim = stk.is_animated.unwrap_or(false);
    let existing_audio = stk.audio.clone();
    let webp = match tokio::task::spawn_blocking(move || inject_webp_exif(&raw_bytes, &pack, &author))
        .await
    {
        Ok(w) => w,
        Err(err) => {
            return Some(Err(BotError::PluginExec(format!(
                "worker exif watermark gagal: {err}"
            ))));
        }
    };

    let up = match msg_ctx
        .client
        .upload(webp, MediaType::Sticker, UploadOptions::default())
        .await
    {
        Ok(u) => u,
        Err(err) => {
            return Some(Err(BotError::WhatsApp(format!(
                "unggah stiker rename gagal: {err}"
            ))));
        }
    };

    let mut msg = sticker_message_from_upload(
        up,
        is_anim,
        Some(Box::new(msg_ctx.build_quote_context())),
    );

    let payload = if let Some(aud) = existing_audio {
        if let Some(mut s) = msg.sticker_message.take() {
            s.audio = Some(aud);
            msg.sticker_message = waproto::protobuf::MessageField::some(s);
        }
        let mut fpm = wa::message::FutureProofMessage::default();
        fpm.message = waproto::protobuf::MessageField::some(msg);
        let mut wrapped = wa::Message::default();
        wrapped.audio_sticker_message = waproto::protobuf::MessageField::some(fpm);
        wrapped
    } else {
        msg
    };

    Some(
        send_checked(msg_ctx, throttle, ban, &msg_ctx.info.source.chat, payload)
            .await
            .map(|_| ()),
    )
}

pub async fn make_sticker_and_send(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    opts: &str,
    default_pack: &str,
) -> BotResult<()> {
    if let Some(res) = try_rename_target_sticker(msg_ctx, throttle, ban, opts).await {
        return res;
    }
    if let Some(res) = crate::sticker_pack::try_make_sticker_pack_from_quoted_album(
        msg_ctx,
        throttle,
        ban,
        opts,
        default_pack,
    )
    .await
    {
        return res;
    }

    let media = download_target_media(msg_ctx).await?;
    let (pack, author) = parse_watermark_split(opts)
        .unwrap_or_else(|| (default_pack.to_owned(), String::new()));
    let crop = !opts.contains('|')
        && opts
            .split_whitespace()
            .any(|w| matches!(w.trim_start_matches('-').to_ascii_lowercase().as_str(), "crop" | "fill"));

    let (webp, is_anim) = tokio::task::spawn_blocking(move || {
        let (w, anim) = encode_sticker_webp(&media, crop)?;
        Ok::<_, BotError>((inject_webp_exif(&w, &pack, &author), anim))
    })
    .await
    .map_err(|e| BotError::PluginExec(format!("worker stiker gagal: {e}")))??;

    let up = msg_ctx
        .client
        .upload(webp, MediaType::Sticker, UploadOptions::default())
        .await
        .map_err(|e| BotError::WhatsApp(format!("unggah stiker gagal: {e}")))?;

    let msg = sticker_message_from_upload(
        up,
        is_anim,
        Some(Box::new(msg_ctx.build_quote_context())),
    );
    send_checked(msg_ctx, throttle, ban, &msg_ctx.info.source.chat, msg).await?;
    Ok(())
}

pub async fn make_sticker_audio_and_send(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    args: &str,
    default_pack: &str,
) -> BotResult<Option<String>> {
    if let Some(res) = try_rename_target_sticker(msg_ctx, throttle, ban, args).await {
        return res.map(|()| None);
    }

    let chat = msg_ctx.info.source.chat.to_string();
    let sender = identity::resolve_sender(msg_ctx).await;
    let sender_key = if sender.num.is_empty() {
        msg_ctx.info.source.sender.to_string()
    } else {
        sender.num
    };
    let key = session_key(&chat, &sender_key);

    if matches!(
        args.trim().to_ascii_lowercase().as_str(),
        "batal" | "cancel" | "stop"
    ) {
        if take_audio_session(&key).is_some() {
            return Ok(Some(cel_core::messages::ok(
                "Sesi Audio Sticker dibatalkan.",
            )));
        }
        return Ok(Some(cel_core::messages::warn(
            "Tidak ada sesi Audio Sticker yang aktif.",
        )));
    }

    let (pack, author) = parse_watermark_split(args)
        .unwrap_or_else(|| (default_pack.to_owned(), String::new()));
    let media = download_target_media(msg_ctx).await?;
    let in_ext = ext_from_mime(&media.mime, "bin").to_owned();

    match media.kind {
        SourceKind::Video => {
            let bytes = media.bytes.clone();
            let (webp, is_anim, ogg, secs) = tokio::task::spawn_blocking(move || {
                let (w, anim) = encode_sticker_webp(&media, false)?;
                let (o, s) = encode_opus_audio(&bytes, &in_ext)?;
                Ok::<_, BotError>((inject_webp_exif(&w, &pack, &author), anim, o, s))
            })
            .await
            .map_err(|e| BotError::PluginExec(format!("worker audio stiker gagal: {e}")))??;

            send_audio_sticker(msg_ctx, throttle, ban, webp, is_anim, ogg, secs).await?;
            Ok(None)
        }
        SourceKind::Image | SourceKind::Sticker => {
            let (webp, is_anim) = tokio::task::spawn_blocking(move || {
                let (w, anim) = encode_sticker_webp(&media, false)?;
                Ok::<_, BotError>((inject_webp_exif(&w, &pack, &author), anim))
            })
            .await
            .map_err(|e| BotError::PluginExec(format!("worker stiker gagal: {e}")))??;

            set_audio_session(key, webp, is_anim);
            Ok(Some(
                "♯ *SESI AUDIO STICKER*\n\
                 > Media visual siap digunakan.\n\
                 > Sekarang *reply/kirim audio atau voice note* dalam 60 detik (maks. 36 detik).\n\
                 > _Ketik .sa batal untuk membatalkan._"
                    .to_owned(),
            ))
        }
        SourceKind::Audio => {
            let Some(session) = take_audio_session(&key) else {
                return Err(BotError::PluginExec(
                    "sesi Audio Sticker tidak ditemukan; kirim/reply foto terlebih dahulu lalu kirim/reply audio"
                        .to_owned(),
                ));
            };
            let (ogg, secs) =
                tokio::task::spawn_blocking(move || encode_opus_audio(&media.bytes, &in_ext))
                    .await
                    .map_err(|e| BotError::PluginExec(format!("worker audio gagal: {e}")))??;

            send_audio_sticker(
                msg_ctx,
                throttle,
                ban,
                session.sticker_webp,
                session.is_animated,
                ogg,
                secs,
            )
            .await?;
            Ok(None)
        }
        _ => Err(BotError::PluginExec(
            "media harus berupa video, gambar, stiker, atau audio (saat sesi aktif)".to_owned(),
        )),
    }
}

/// Intercepts a bare incoming audio/PTT reply while an `sa` visual-sticker session is active.
pub async fn try_consume_audio_session(
    ctx: &MessageContext,
    ban: &BanState,
    throttle: &SendThrottle,
) -> bool {
    if extract_text_body(ctx).is_some() {
        return false;
    }
    let Some(aud) = ctx.message.get_base_message().audio_message.as_option() else {
        return false;
    };

    let chat = ctx.info.source.chat.to_string();
    let sender = identity::resolve_sender(ctx).await;
    let sender_key = if sender.num.is_empty() {
        ctx.info.source.sender.to_string()
    } else {
        sender.num
    };
    let key = session_key(&chat, &sender_key);
    if !peek_has_audio_session(&key) {
        return false;
    }

    let Some(session) = take_audio_session(&key) else {
        return false;
    };

    let mime = aud.mimetype.as_deref().unwrap_or("audio/ogg");
    let in_ext = ext_from_mime(mime, "ogg").to_owned();
    let bytes = match ctx.client.download(aud, DownloadLimits::default()).await {
        Ok(b) => b,
        Err(err) => {
            tracing::warn!(error = %err, "sa session gagal unduh audio");
            let _ = send_checked(
                ctx,
                throttle,
                ban,
                &ctx.info.source.chat,
                wa::Message::text_with_context(
                    &cel_core::messages::error(&format!("Gagal mengunduh audio: {err}")),
                    ctx.build_quote_context(),
                ),
            )
            .await;
            return true;
        }
    };

    let conv = tokio::task::spawn_blocking(move || encode_opus_audio(&bytes, &in_ext)).await;
    let (ogg, secs) = match conv {
        Ok(Ok(res)) => res,
        Ok(Err(err)) => {
            let _ = send_checked(
                ctx,
                throttle,
                ban,
                &ctx.info.source.chat,
                wa::Message::text_with_context(
                    &cel_core::messages::error(&err.to_string()),
                    ctx.build_quote_context(),
                ),
            )
            .await;
            return true;
        }
        Err(err) => {
            tracing::warn!(error = %err, "sa session worker panic");
            return true;
        }
    };

    if let Err(err) = send_audio_sticker(
        ctx,
        throttle,
        ban,
        session.sticker_webp,
        session.is_animated,
        ogg,
        secs,
    )
    .await
    {
        tracing::warn!(error = %err, "sa session gagal kirim audio sticker");
        let _ = send_checked(
            ctx,
            throttle,
            ban,
            &ctx.info.source.chat,
            wa::Message::text_with_context(
                &cel_core::messages::error(&format!("Gagal mengirim Audio Sticker: {err}")),
                ctx.build_quote_context(),
            ),
        )
        .await;
    }
    true
}

fn format_wib_hhmm(epoch_secs: u64) -> String {
    let wib = (epoch_secs + 7 * 3600) % 86_400;
    format!("{:02}:{:02}", wib / 3600, (wib % 3600) / 60)
}

async fn fetch_avatar_bytes(msg_ctx: &MessageContext, candidate_jids: &[String]) -> Option<Vec<u8>> {
    for raw in candidate_jids {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(jid) = trimmed.parse::<Jid>() else {
            continue;
        };
        if let Ok(ProfilePictureLookup::Found(pic)) = msg_ctx
            .client
            .pictures()
            .lookup(ProfilePictureRequest::new(
                ProfilePictureTarget::Contact(&jid),
                ProfilePictureType::Preview,
            ))
            .await
        {
            let url = pic.url;
            if let Ok(Ok(bytes)) =
                tokio::task::spawn_blocking(move || get_bytes(&url, &[], MAX_AVATAR_BYTES)).await
                && !bytes.is_empty()
            {
                return Some(bytes);
            }
        }
    }
    None
}

fn extract_quoted_text_and_label(q: &wa::Message) -> (Option<String>, Option<&'static str>) {
    if let Some(txt) = q.text_content() {
        let clean = txt.trim();
        if !clean.is_empty() {
            return (Some(clean.to_owned()), None);
        }
    }
    let base = q.get_base_message();
    if let Some(img) = base.image_message.as_option() {
        let cap = img
            .caption
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        return (cap, Some("[Gambar]"));
    }
    if let Some(vid) = base.video_message.as_option() {
        let cap = vid
            .caption
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        return (cap, Some("[Video]"));
    }
    if let Some(doc) = base.document_message.as_option() {
        let cap = doc
            .caption
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let name = doc
            .file_name
            .as_deref()
            .filter(|s| !s.is_empty());
        return (cap.or_else(|| name.map(|n| format!("[Dokumen: {n}]"))), Some("[Dokumen]"));
    }
    if base.sticker_message.is_set() {
        return (None, Some("[Stiker]"));
    }
    if let Some(aud) = base.audio_message.as_option() {
        let label = if aud.ptt == Some(true) {
            "[Voice Note]"
        } else {
            "[Audio]"
        };
        return (None, Some(label));
    }
    if base.location_message.is_set() || base.live_location_message.is_set() {
        return (None, Some("[Lokasi]"));
    }
    if let Some(c) = base.contact_message.as_option() {
        let name = c.display_name.as_deref().unwrap_or("Kontak");
        return (Some(format!("[Kontak: {name}]")), Some("[Kontak]"));
    }
    if base.contacts_array_message.is_set() {
        return (None, Some("[Daftar Kontak]"));
    }
    if base.poll_creation_message.is_set() || base.poll_creation_message_v3.is_set() {
        return (None, Some("[Polling]"));
    }
    (None, Some("[Pesan]"))
}

fn avatar_palette_color(name: &str) -> &'static str {
    const COLORS: &[&str] = &[
        "0x2a7b88", "0x5f6caf", "0x8a5a83", "0x2e856e", "0xb06c49", "0x4e7a51", "0x6d597a",
    ];
    let sum: usize = name.bytes().map(|b| b as usize).sum();
    COLORS[sum % COLORS.len()]
}

fn render_quote_bubble_webp(
    sender_name: &str,
    body_text: &str,
    time_label: &str,
    avatar_bytes: Option<&[u8]>,
    media_preview_bytes: Option<&[u8]>,
) -> BotResult<Vec<u8>> {
    let Some(ffmpeg) = ffmpeg_bin() else {
        return Err(BotError::PluginExec(
            "ffmpeg tidak terpasang di host untuk render quote".to_owned(),
        ));
    };

    let clean_name: String = sanitize_drawtext(sender_name)
        .chars()
        .take(26)
        .collect::<String>()
        .trim()
        .to_owned();
    let display_name = if clean_name.is_empty() {
        "Pengguna".to_owned()
    } else {
        clean_name
    };

    let has_img = media_preview_bytes.is_some();
    let max_lines = if has_img { 4 } else { 9 };
    let wrapped = wrap_lines(&sanitize_drawtext(body_text), 27, max_lines);
    let body_block = wrapped.join("\n");

    let img_h: u32 = if has_img { 172 } else { 0 };
    let name_h: u32 = 30;
    let body_y: u32 = if has_img { 46 + img_h + 10 } else { 46 };
    let line_h: u32 = 26;
    let text_h: u32 = if body_block.is_empty() {
        0
    } else {
        (wrapped.len() as u32) * line_h + 6
    };
    let bw: u32 = 396;
    let bh: u32 = (body_y + text_h + 28).clamp(84, 480);
    let top_y: u32 = (512 - bh) / 2;

    let name_file = TempFile::new("qc_name", "txt");
    let body_file = TempFile::new("qc_body", "txt");
    let out_webp = TempFile::new("qc_out", "webp");
    std::fs::write(&name_file.0, display_name.as_bytes())?;
    std::fs::write(&body_file.0, body_block.as_bytes())?;

    let mut av_tmp: Option<TempFile> = None;
    let mut img_tmp: Option<TempFile> = None;

    let font_bold = font_option(false, true);
    let font_reg = font_option(false, false);

    let mut inputs: Vec<String> = Vec::new();
    // 0: transparent canvas 512x512
    inputs.extend(["-f".into(), "lavfi".into(), "-i".into(), "color=c=black@0.0:s=512x512,format=rgba".into()]);
    // 1: dark rounded chat bubble base
    inputs.extend([
        "-f".into(),
        "lavfi".into(),
        "-i".into(),
        format!("color=c=0x202c33@1.0:s={bw}x{bh},format=rgba"),
    ]);

    // 2: avatar (downloaded photo or colored initial circle)
    let av_is_file = if let Some(av) = avatar_bytes {
        let tf = TempFile::new("qc_av", "img");
        std::fs::write(&tf.0, av)?;
        inputs.extend(["-i".into(), tf.0.to_string_lossy().into_owned()]);
        av_tmp = Some(tf);
        true
    } else {
        let bg = avatar_palette_color(&display_name);
        inputs.extend([
            "-f".into(),
            "lavfi".into(),
            "-i".into(),
            format!("color=c={bg}@1.0:s=64x64,format=rgba"),
        ]);
        false
    };

    // 3 (optional): embedded image thumbnail
    if let Some(m) = media_preview_bytes {
        let tf = TempFile::new("qc_img", "img");
        std::fs::write(&tf.0, m)?;
        inputs.extend(["-i".into(), tf.0.to_string_lossy().into_owned()]);
        img_tmp = Some(tf);
    }

    let name_path = ffmpeg_filter_path(&name_file.0);
    let body_path = ffmpeg_filter_path(&body_file.0);

    // Rounded bubble mask + sender name + optional image + body + timestamp
    let mut bubble_chain = format!(
        "[1:v]geq=r='r(X,Y)':g='g(X,Y)':b='b(X,Y)':a='if(gt(pow(max(max(18-X,0),max(X-(W-1-18),0)),2)+pow(max(max(18-Y,0),max(Y-(H-1-18),0)),2),324),0,255)'[b0];\
         [b0]drawtext={font_bold}textfile='{name_path}':fontcolor=0x53bdeb:fontsize=21:x=18:y=14[b1]"
    );
    let mut cur_bubble = "b1".to_owned();

    if has_img {
        bubble_chain.push_str(&format!(
            ";[3:v]scale=360:{img_h}:force_original_aspect_ratio=decrease,format=rgba,\
             pad=360:{img_h}:(ow-iw)/2:(oh-ih)/2:color=0x162026@1.0[thumb];\
             [{cur_bubble}][thumb]overlay=18:46:format=auto[b_img]"
        ));
        cur_bubble = "b_img".to_owned();
    }

    if !body_block.is_empty() {
        bubble_chain.push_str(&format!(
            ";[{cur_bubble}]drawtext={font_reg}textfile='{body_path}':fontcolor=0xe9edef:fontsize=20:line_spacing=6:x=18:y={body_y}[b_txt]"
        ));
        cur_bubble = "b_txt".to_owned();
    }

    let safe_time = time_label.replace(':', "\\:");
    let time_y = bh.saturating_sub(24);
    bubble_chain.push_str(&format!(
        ";[{cur_bubble}]drawtext={font_reg}text='{safe_time}':fontcolor=0x8696a0:fontsize=14:x=w-text_w-16:y={time_y}[bubble]"
    ));

    // Circular avatar
    let av_chain = if av_is_file {
        "[2:v]scale=64:64:force_original_aspect_ratio=increase,crop=64:64,format=rgba,\
         geq=r='r(X,Y)':g='g(X,Y)':b='b(X,Y)':a='if(lte(hypot(X-31.5,Y-31.5),30.5),255,0)'[av]"
            .to_owned()
    } else {
        let initial = display_name
            .chars()
            .find(|c| c.is_alphanumeric())
            .unwrap_or('U')
            .to_ascii_uppercase();
        format!(
            "[2:v]geq=r='r(X,Y)':g='g(X,Y)':b='b(X,Y)':a='if(lte(hypot(X-31.5,Y-31.5),30.5),255,0)',\
             drawtext={font_bold}text='{initial}':fontcolor=white:fontsize=28:x=(w-text_w)/2:y=(h-text_h)/2[av]"
        )
    };

    let filter_complex = format!(
        "{bubble_chain};{av_chain};[0:v][av]overlay=16:{top_y}:format=auto[c1];\
         [c1][bubble]overlay=92:{top_y}:format=auto,format=rgba"
    );

    let out_str = out_webp.0.to_string_lossy().into_owned();
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error"]);
    cmd.args(&inputs);
    cmd.args([
        "-filter_complex",
        &filter_complex,
        "-frames:v",
        "1",
        "-c:v",
        "libwebp",
        "-quality",
        "92",
        &out_str,
        "-y",
    ]);

    let out = cmd.output()?;
    drop(av_tmp);
    drop(img_tmp);
    let _ = name_h;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(BotError::PluginExec(format!(
            "render quote stiker gagal: {}",
            err.trim()
        )));
    }
    let bytes = std::fs::read(&out_webp.0)?;
    if bytes.is_empty() {
        return Err(BotError::PluginExec("hasil render quote kosong".to_owned()));
    }
    Ok(bytes)
}

pub async fn make_quote_chat_and_send(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    custom_text: &str,
    default_pack: &str,
) -> BotResult<()> {
    if let Some(res) = try_rename_target_sticker(msg_ctx, throttle, ban, custom_text).await {
        return res;
    }

    let custom = custom_text.trim();
    let quoted_ci = msg_ctx.message.context_info();
    let quoted_msg = quoted_ci.and_then(|ci| ci.quoted_message.as_option());

    let (target_name, target_jids, body_text, media_preview) = if let Some(q) = quoted_msg {
        let raw_p = quoted_ci
            .and_then(|ci| ci.participant.clone())
            .unwrap_or_default();
        let resolved = identity::resolve_jid_str(&msg_ctx.client, &raw_p).await;
        let caller_res = identity::resolve_sender(msg_ctx).await;

        let is_caller = !resolved.num.is_empty() && resolved.num == caller_res.num
            || (!raw_p.is_empty() && raw_p == msg_ctx.info.source.sender.to_string());

        let name = if is_caller && !msg_ctx.info.push_name.trim().is_empty() {
            msg_ctx.info.push_name.trim().to_owned()
        } else if let Some(cached) = lookup_push_name(&resolved.jid, &resolved.num) {
            cached
        } else if !resolved.num.is_empty() {
            format!("+{}", resolved.num)
        } else {
            "Pengguna".to_owned()
        };

        let (q_text, media_label) = extract_quoted_text_and_label(q);
        let text = if !custom.is_empty() {
            custom.to_owned()
        } else if let Some(t) = q_text {
            t
        } else {
            media_label.unwrap_or("[Pesan]").to_owned()
        };

        let q_base = q.get_base_message();
        let preview = if let Some(img) = q_base.image_message.as_option() {
            msg_ctx.client.download(img, DownloadLimits::default()).await.ok()
        } else if let Some(stk) = q_base.sticker_message.as_option()
            && stk.is_animated != Some(true)
        {
            msg_ctx.client.download(stk, DownloadLimits::default()).await.ok()
        } else {
            None
        };

        (name, vec![resolved.jid, raw_p], text, preview)
    } else {
        let caller_res = identity::resolve_sender(msg_ctx).await;
        let name = if !msg_ctx.info.push_name.trim().is_empty() {
            msg_ctx.info.push_name.trim().to_owned()
        } else if !caller_res.num.is_empty() {
            format!("+{}", caller_res.num)
        } else {
            "Saya".to_owned()
        };

        let own_base = msg_ctx.message.get_base_message();
        let preview = if let Some(img) = own_base.image_message.as_option() {
            msg_ctx.client.download(img, DownloadLimits::default()).await.ok()
        } else {
            None
        };

        if custom.is_empty() && preview.is_none() {
            return Err(BotError::PluginExec(
                "kirim _.qc <teks>_ atau reply pesan apa saja dengan _.qc_".to_owned(),
            ));
        }

        let jids = vec![caller_res.jid, msg_ctx.info.source.sender.to_string()];
        (name, jids, custom.to_owned(), preview)
    };

    let avatar = fetch_avatar_bytes(msg_ctx, &target_jids).await;
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_else(|_| msg_ctx.info.timestamp.as_secs().max(0) as u64);
    let hhmm = format_wib_hhmm(now_secs);

    let pack = default_pack.to_owned();
    let webp = tokio::task::spawn_blocking(move || {
        let raw = render_quote_bubble_webp(
            &target_name,
            &body_text,
            &hhmm,
            avatar.as_deref(),
            media_preview.as_deref(),
        )?;
        Ok::<_, BotError>(inject_webp_exif(&raw, &pack, ""))
    })
    .await
    .map_err(|e| BotError::PluginExec(format!("worker qc gagal: {e}")))??;

    let up = msg_ctx
        .client
        .upload(webp, MediaType::Sticker, UploadOptions::default())
        .await
        .map_err(|e| BotError::WhatsApp(format!("unggah stiker qc gagal: {e}")))?;

    let msg = sticker_message_from_upload(
        up,
        false,
        Some(Box::new(msg_ctx.build_quote_context())),
    );
    send_checked(msg_ctx, throttle, ban, &msg_ctx.info.source.chat, msg).await?;
    Ok(())
}

fn render_meme_webp(media: &IncomingMedia, top: Option<&str>, bottom: Option<&str>) -> BotResult<Vec<u8>> {
    if !matches!(media.kind, SourceKind::Image | SourceKind::Sticker) {
        return Err(BotError::PluginExec(
            "stiker meme hanya mendukung gambar atau stiker statis".to_owned(),
        ));
    }
    let in_ext = ext_from_mime(&media.mime, "png").to_owned();
    let impact_font = font_option(true, true);

    let top_wrapped = top
        .map(|s| wrap_lines(&sanitize_drawtext(&s.to_ascii_uppercase()), 17, 3).join("\n"))
        .unwrap_or_default();
    let bot_wrapped = bottom
        .map(|s| wrap_lines(&sanitize_drawtext(&s.to_ascii_uppercase()), 17, 3).join("\n"))
        .unwrap_or_default();

    let max_len = top_wrapped
        .lines()
        .chain(bot_wrapped.lines())
        .map(|l| l.chars().count())
        .max()
        .unwrap_or(10);
    let font_size: u32 = if max_len <= 10 {
        46
    } else if max_len <= 15 {
        38
    } else {
        30
    };

    let mut top_tmp: Option<TempFile> = None;
    let mut bot_tmp: Option<TempFile> = None;
    let mut vf_parts = vec![
        "scale=512:512:force_original_aspect_ratio=decrease".to_owned(),
        "format=rgba".to_owned(),
    ];

    if !top_wrapped.is_empty() {
        let tf = TempFile::new("sm_top", "txt");
        std::fs::write(&tf.0, top_wrapped.as_bytes())?;
        let path = ffmpeg_filter_path(&tf.0);
        vf_parts.push(format!(
            "drawtext={impact_font}textfile='{path}':fontcolor=white:fontsize={font_size}:\
             borderw=4:bordercolor=black:line_spacing=4:x=(w-text_w)/2:y=16"
        ));
        top_tmp = Some(tf);
    }

    if !bot_wrapped.is_empty() {
        let tf = TempFile::new("sm_bot", "txt");
        std::fs::write(&tf.0, bot_wrapped.as_bytes())?;
        let path = ffmpeg_filter_path(&tf.0);
        vf_parts.push(format!(
            "drawtext={impact_font}textfile='{path}':fontcolor=white:fontsize={font_size}:\
             borderw=4:bordercolor=black:line_spacing=4:x=(w-text_w)/2:y=h-text_h-16"
        ));
        bot_tmp = Some(tf);
    }

    vf_parts.push(
        "scale=512:512:force_original_aspect_ratio=decrease,pad=512:512:(ow-iw)/2:(oh-ih)/2:color=0x00000000"
            .to_owned(),
    );

    let vf = vf_parts.join(",");
    let bytes = run_ffmpeg_convert(
        &media.bytes,
        &in_ext,
        "webp",
        &["-vf", &vf, "-frames:v", "1", "-c:v", "libwebp", "-quality", "92"],
    );
    drop(top_tmp);
    drop(bot_tmp);
    bytes
}

pub async fn make_sticker_meme_and_send(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    raw_text: &str,
    default_pack: &str,
) -> BotResult<()> {
    if let Some(res) = try_rename_target_sticker(msg_ctx, throttle, ban, raw_text).await {
        return res;
    }

    let Some((top, bottom)) = parse_meme_split(raw_text) else {
        return Err(BotError::PluginExec(
            "masukkan teks meme, misal: _.sm atas | bawah_".to_owned(),
        ));
    };

    let media = download_target_media(msg_ctx).await?;
    let pack = default_pack.to_owned();
    let webp = tokio::task::spawn_blocking(move || {
        let raw = render_meme_webp(&media, top.as_deref(), bottom.as_deref())?;
        Ok::<_, BotError>(inject_webp_exif(&raw, &pack, ""))
    })
    .await
    .map_err(|e| BotError::PluginExec(format!("worker meme stiker gagal: {e}")))??;

    let up = msg_ctx
        .client
        .upload(webp, MediaType::Sticker, UploadOptions::default())
        .await
        .map_err(|e| BotError::WhatsApp(format!("unggah stiker meme gagal: {e}")))?;

    let msg = sticker_message_from_upload(
        up,
        false,
        Some(Box::new(msg_ctx.build_quote_context())),
    );
    send_checked(msg_ctx, throttle, ban, &msg_ctx.info.source.chat, msg).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_meme_split_handles_two_and_one_part() {
        assert_eq!(
            parse_meme_split("  atas  |  bawah  "),
            Some((Some("atas".to_owned()), Some("bawah".to_owned())))
        );
        assert_eq!(
            parse_meme_split("cuma bawah"),
            Some((None, Some("cuma bawah".to_owned())))
        );
        assert_eq!(
            parse_meme_split("hanya atas | "),
            Some((Some("hanya atas".to_owned()), None))
        );
        assert_eq!(parse_meme_split("   |   "), None);
        assert_eq!(parse_meme_split(""), None);
    }

    #[test]
    fn wrap_lines_respects_width_and_limit() {
        let lines = wrap_lines("satu dua tiga empat lima enam tujuh", 10, 3);
        assert!(lines.len() <= 3);
        assert!(lines.iter().all(|l| l.chars().count() <= 13));
    }

    #[test]
    fn audio_session_store_insert_take_and_cancel() {
        let key = session_key("123@g.us", "628111");
        assert!(!peek_has_audio_session(&key));
        set_audio_session(key.clone(), vec![1, 2, 3], false);
        assert!(peek_has_audio_session(&key));
        let got = take_audio_session(&key).expect("session must exist");
        assert_eq!(got.sticker_webp, vec![1, 2, 3]);
        assert!(!peek_has_audio_session(&key));
    }

    #[test]
    fn filter_path_escapes_windows_colons_and_slashes() {
        let escaped = ffmpeg_filter_path(Path::new(r"C:\Windows\Fonts\impact.ttf"));
        assert_eq!(escaped, "C\\:/Windows/Fonts/impact.ttf");
    }

    #[test]
    fn wib_clock_formats_midnight_and_afternoon() {
        assert_eq!(format_wib_hhmm(0), "07:00");
        assert_eq!(format_wib_hhmm(17 * 3600 + 35 * 60), "00:35");
    }

    #[test]
    fn watermark_split_and_exif_injection_preserve_riff_and_add_exif() {
        assert_eq!(
            parse_watermark_split("  tes | gw  "),
            Some(("tes".to_owned(), "gw".to_owned()))
        );
        assert_eq!(parse_watermark_split("tanpa pipe"), None);
        assert_eq!(parse_watermark_split(" | "), None);

        // Minimal valid RIFF WEBP VP8L frame
        let mut fake = Vec::new();
        fake.extend_from_slice(b"RIFF");
        fake.extend_from_slice(&20u32.to_le_bytes());
        fake.extend_from_slice(b"WEBP");
        fake.extend_from_slice(b"VP8L");
        fake.extend_from_slice(&8u32.to_le_bytes());
        fake.extend_from_slice(&[0x2f, 0xff, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00]);

        let out = inject_webp_exif(&fake, "PackKu", "AuthorKu");
        assert_eq!(&out[0..4], b"RIFF");
        assert_eq!(&out[8..12], b"WEBP");
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("VP8X"));
        assert!(text.contains("EXIF"));
        assert!(text.contains("PackKu"));
        assert!(text.contains("AuthorKu"));

        // Re-injecting replaces previous EXIF cleanly
        let out2 = inject_webp_exif(&out, "Baru", "Lain");
        let text2 = String::from_utf8_lossy(&out2);
        assert!(!text2.contains("PackKu"));
        assert!(text2.contains("Baru"));
        assert!(text2.contains("Lain"));
    }
}
