//! Sticker makers (`s`, `sa`, `qc`, `sm`, `crop`) running purely on local `ffmpeg` + WhatsApp protos.

use crate::ban::BanState;
use crate::downloader::http::get_bytes;
use crate::downloader::media::{TOOL_TIMEOUT, TempFile, ffmpeg_bin, run_cli_timeout, send_checked};
use crate::identity;
use crate::img_fx::probe_dimensions;
use crate::media_ops::{
    IncomingMedia, SourceKind, download_target_media, ext_from_mime, run_ffmpeg_convert,
    run_ffmpeg_io, sticker_message_from_upload,
};
use crate::serializer::extract_text_body;
use crate::throttle::SendThrottle;
use cel_core::format_bytes;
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
use whatsapp_rust::media::{
    AudioOptions, ImageOptions, VideoOptions, audio_message, image_message, video_message,
};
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

#[derive(Debug, Clone, PartialEq, Default)]
pub struct CropArgs {
    pub as_sticker: bool,
    pub as_ptt: bool,
    pub start_secs: Option<f64>,
    pub end_secs: Option<f64>,
    pub duration_secs: Option<f64>,
    pub is_range: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StickerOpts {
    pub crop: bool,
    pub pack: String,
    pub author: String,
    pub start_secs: Option<f64>,
    pub duration_secs: Option<f64>,
    pub has_watermark: bool,
    pub cleaned_text: String,
}

fn is_explicit_crop_flag(tok: &str) -> bool {
    matches!(
        tok.to_ascii_lowercase().as_str(),
        "-crop"
            | "--crop"
            | "-fill"
            | "--fill"
            | "-kotak"
            | "--kotak"
            | "-square"
            | "--square"
            | "-1:1"
            | "--1:1"
    )
}

fn is_bare_crop_word(tok: &str) -> bool {
    matches!(
        tok.trim_start_matches('-').to_ascii_lowercase().as_str(),
        "crop" | "fill" | "kotak" | "square" | "1:1"
    )
}

pub fn extract_crop_flag(raw: &str) -> (bool, String) {
    let mut crop = false;
    let mut kept = Vec::new();
    for tok in raw.split_whitespace() {
        if is_explicit_crop_flag(tok) {
            crop = true;
        } else {
            kept.push(tok);
        }
    }
    (crop, kept.join(" "))
}

pub fn parse_time_token(token: &str) -> Option<f64> {
    let s = token
        .trim()
        .trim_end_matches(|c: char| matches!(c, 's' | 'S'));
    if s.is_empty() {
        return None;
    }
    if s.contains(':') {
        let parts: Vec<&str> = s.split(':').collect();
        if parts.len() != 2 && parts.len() != 3 {
            return None;
        }
        // Require at least 2 digits in the seconds field (e.g. 0:30) so `1:1` is never parsed as 61s.
        let sec_int = parts.last()?.split('.').next()?;
        if sec_int.len() < 2 {
            return None;
        }
        let nums: Option<Vec<f64>> = parts.iter().map(|p| p.parse::<f64>().ok()).collect();
        let nums = nums?;
        if nums.iter().any(|n| !n.is_finite() || *n < 0.0) {
            return None;
        }
        return match nums.as_slice() {
            [m, sec] => Some(m * 60.0 + sec),
            [h, m, sec] => Some(h * 3600.0 + m * 60.0 + sec),
            _ => None,
        };
    }
    let val: f64 = s.parse().ok()?;
    (val.is_finite() && val >= 0.0).then_some(val)
}

fn parse_range_or_duration_pair(raw: &str) -> Option<(Option<f64>, Option<f64>, Option<f64>, bool)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((lhs, rhs)) = trimmed.split_once('-').or_else(|| trimmed.split_once('~')) {
        let mut s = parse_time_token(lhs)?;
        let rhs_trim = rhs.trim();
        if rhs_trim.is_empty() {
            return Some((Some(s), None, None, true));
        }
        let mut e = parse_time_token(rhs_trim)?;
        if s > e {
            std::mem::swap(&mut s, &mut e);
        }
        let dur = (e - s).max(0.1);
        return Some((Some(s), Some(e), Some(dur), true));
    }
    let val = parse_time_token(trimmed)?;
    (val > 0.0).then_some((Some(0.0), Some(val), Some(val), false))
}

pub fn parse_crop_args(raw: &str) -> CropArgs {
    let mut out = CropArgs::default();
    let mut time_tokens: Vec<&str> = Vec::new();
    for tok in raw.split_whitespace() {
        let lower = tok.to_ascii_lowercase();
        if matches!(lower.as_str(), "-s" | "--sticker" | "stiker" | "sticker") {
            out.as_sticker = true;
        } else if matches!(lower.as_str(), "-vn" | "--vn" | "ptt") {
            out.as_ptt = true;
        } else {
            time_tokens.push(tok);
        }
    }

    let joined = time_tokens.join(" ");
    // Try spaced range like `0:30 - 1:00` first, then token-by-token.
    if let Some(parsed) = parse_range_or_duration_pair(&joined) {
        out.start_secs = parsed.0;
        out.end_secs = parsed.1;
        out.duration_secs = parsed.2;
        out.is_range = parsed.3;
        return out;
    }

    for tok in time_tokens {
        if let Some(parsed) = parse_range_or_duration_pair(tok) {
            out.start_secs = parsed.0;
            out.end_secs = parsed.1;
            out.duration_secs = parsed.2;
            out.is_range = parsed.3;
            break;
        }
    }
    out
}

pub fn parse_sticker_opts(raw: &str, default_pack: &str) -> StickerOpts {
    let tokens: Vec<&str> = raw.split_whitespace().collect();
    let has_pipe = raw.contains('|');
    let mut crop = false;
    let mut start_secs = None;
    let mut duration_secs = None;
    let mut kept: Vec<&str> = Vec::new();

    let mut i = 0usize;
    while i < tokens.len() {
        let tok = tokens[i];
        let lower = tok.to_ascii_lowercase();
        if is_explicit_crop_flag(tok) || (!has_pipe && is_bare_crop_word(tok)) {
            crop = true;
            i += 1;
            continue;
        }
        if matches!(lower.as_str(), "-t" | "-trim" | "--trim")
            && i + 1 < tokens.len()
            && let Some((s, _e, dur, _)) = parse_range_or_duration_pair(tokens[i + 1])
        {
            start_secs = s;
            duration_secs = dur;
            i += 2;
            continue;
        }
        if !has_pipe
            && start_secs.is_none()
            && duration_secs.is_none()
            && let Some((s, _e, dur, _)) = parse_range_or_duration_pair(tok)
        {
            start_secs = s;
            duration_secs = dur;
            i += 1;
            continue;
        }
        kept.push(tok);
        i += 1;
    }

    let cleaned_text = kept.join(" ");
    let (pack, author, has_watermark) = match parse_watermark_split(&cleaned_text) {
        Some((p, a)) => (p, a, true),
        None => (default_pack.to_owned(), String::new(), false),
    };

    StickerOpts {
        crop,
        pack,
        author,
        start_secs,
        duration_secs,
        has_watermark,
        cleaned_text,
    }
}

fn fmt_sec_short(sec: f64) -> String {
    let s = sec.max(0.0);
    let m = (s / 60.0).floor() as u64;
    let rem = s - (m as f64) * 60.0;
    if m > 0 {
        let rem_str = if (rem.fract()).abs() < 0.05 {
            format!("{:02}", rem.round() as u64)
        } else {
            let trimmed = format!("{rem:.2}")
                .trim_end_matches('0')
                .trim_end_matches('.')
                .to_owned();
            if rem < 10.0 {
                format!("0{trimmed}")
            } else {
                trimmed
            }
        };
        format!("{m}:{rem_str}")
    } else {
        let trimmed = format!("{s:.2}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned();
        format!("{trimmed}s")
    }
}

fn build_trim_io_args(
    start_secs: Option<f64>,
    duration_secs: Option<f64>,
    max_duration: Option<f64>,
) -> (Vec<String>, Vec<String>) {
    let mut in_args = Vec::new();
    let mut out_args = Vec::new();
    if let Some(s) = start_secs
        && s > 0.0
    {
        in_args.push("-ss".to_owned());
        in_args.push(format!("{s:.3}"));
    }
    let effective_dur = match (duration_secs, max_duration) {
        (Some(d), Some(m)) => Some(d.min(m)),
        (Some(d), None) => Some(d),
        (None, Some(m)) => Some(m),
        (None, None) => None,
    };
    if let Some(d) = effective_dur
        && d > 0.0
    {
        out_args.push("-t".to_owned());
        out_args.push(format!("{d:.3}"));
    }
    (in_args, out_args)
}

pub(crate) fn encode_sticker_webp_opts(
    media: &IncomingMedia,
    crop: bool,
    start_secs: Option<f64>,
    duration_secs: Option<f64>,
) -> BotResult<(Vec<u8>, bool)> {
    let has_trim = start_secs.is_some_and(|s| s > 0.0) || duration_secs.is_some();
    if media.kind == SourceKind::Sticker && !crop && !has_trim {
        return Ok((media.bytes.clone(), media.is_animated));
    }

    let in_ext = ext_from_mime(&media.mime, "bin").to_owned();
    let vf = if crop {
        "scale=512:512:force_original_aspect_ratio=increase,crop=512:512,setsar=1"
    } else {
        "scale=512:512:force_original_aspect_ratio=decrease,pad=512:512:(ow-iw)/2:(oh-ih)/2:color=0x00000000"
    };

    let is_anim_source =
        media.kind == SourceKind::Video || (matches!(media.kind, SourceKind::Image | SourceKind::Sticker) && media.is_animated);

    if is_anim_source {
        let filter = format!("fps=15,{vf},format=rgba");
        let (in_own, mut out_own) = build_trim_io_args(start_secs, duration_secs, Some(8.0));
        out_own.extend([
            "-vf".to_owned(),
            filter,
            "-loop".to_owned(),
            "0".to_owned(),
            "-preset".to_owned(),
            "default".to_owned(),
            "-an".to_owned(),
            "-vsync".to_owned(),
            "0".to_owned(),
            "-c:v".to_owned(),
            "libwebp".to_owned(),
        ]);
        let in_refs: Vec<&str> = in_own.iter().map(String::as_str).collect();
        let out_refs: Vec<&str> = out_own.iter().map(String::as_str).collect();
        let bytes = run_ffmpeg_io(&media.bytes, &in_ext, "webp", &in_refs, &out_refs)?;
        Ok((bytes, true))
    } else if matches!(media.kind, SourceKind::Image | SourceKind::Sticker) {
        let filter = format!("{vf},format=rgba");
        let bytes = run_ffmpeg_convert(
            &media.bytes,
            &in_ext,
            "webp",
            &["-vf", &filter, "-frames:v", "1", "-c:v", "libwebp"],
        )?;
        Ok((bytes, false))
    } else {
        Err(BotError::PluginExec(
            "media harus berupa gambar, video, atau stiker".to_owned(),
        ))
    }
}

fn encode_opus_audio_opts(
    bytes: &[u8],
    in_ext: &str,
    start_secs: Option<f64>,
    duration_secs: Option<f64>,
) -> BotResult<(Vec<u8>, u32)> {
    let (in_own, mut out_own) =
        build_trim_io_args(start_secs, duration_secs, Some(f64::from(MAX_AUDIO_STICKER_SECS)));
    out_own.extend([
        "-vn".to_owned(),
        "-c:a".to_owned(),
        "libopus".to_owned(),
        "-b:a".to_owned(),
        "48k".to_owned(),
        "-ac".to_owned(),
        "1".to_owned(),
        "-ar".to_owned(),
        "48000".to_owned(),
    ]);
    let in_refs: Vec<&str> = in_own.iter().map(String::as_str).collect();
    let out_refs: Vec<&str> = out_own.iter().map(String::as_str).collect();
    let ogg = run_ffmpeg_io(bytes, in_ext, "ogg", &in_refs, &out_refs).map_err(|e| {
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
    crop: bool,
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
    let mime = stk
        .mimetype
        .clone()
        .unwrap_or_else(|| "image/webp".to_owned());
    let existing_audio = stk.audio.clone();
    let webp_res = tokio::task::spawn_blocking(move || {
        let base_webp = if crop {
            let media = IncomingMedia {
                bytes: raw_bytes,
                kind: SourceKind::Sticker,
                mime,
                filename: "sticker.webp".to_owned(),
                is_animated: is_anim,
            };
            encode_sticker_webp_opts(&media, true, None, None)?.0
        } else {
            raw_bytes
        };
        Ok::<_, BotError>(inject_webp_exif(&base_webp, &pack, &author))
    })
    .await;

    let webp = match webp_res {
        Ok(Ok(w)) => w,
        Ok(Err(err)) => return Some(Err(err)),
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
    let parsed = parse_sticker_opts(opts, default_pack);
    let has_trim = parsed.start_secs.is_some() || parsed.duration_secs.is_some();
    if !has_trim
        && let Some(res) = try_rename_target_sticker(
            msg_ctx,
            throttle,
            ban,
            &parsed.cleaned_text,
            parsed.crop,
        )
        .await
    {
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
    let crop = parsed.crop;
    let pack = parsed.pack;
    let author = parsed.author;
    let start_secs = parsed.start_secs;
    let duration_secs = parsed.duration_secs;

    let (webp, is_anim) = tokio::task::spawn_blocking(move || {
        let (w, anim) = encode_sticker_webp_opts(&media, crop, start_secs, duration_secs)?;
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
    let parsed = parse_sticker_opts(args, default_pack);
    let has_trim = parsed.start_secs.is_some() || parsed.duration_secs.is_some();

    if matches!(
        parsed.cleaned_text.trim().to_ascii_lowercase().as_str(),
        "batal" | "cancel" | "stop"
    ) {
        let chat = msg_ctx.info.source.chat.to_string();
        let sender = identity::resolve_sender(msg_ctx).await;
        let sender_key = if sender.num.is_empty() {
            msg_ctx.info.source.sender.to_string()
        } else {
            sender.num
        };
        let key = session_key(&chat, &sender_key);
        if take_audio_session(&key).is_some() {
            return Ok(Some(cel_core::messages::ok(
                "Sesi Audio Sticker dibatalkan.",
            )));
        }
        return Ok(Some(cel_core::messages::warn(
            "Tidak ada sesi Audio Sticker yang aktif.",
        )));
    }

    if !has_trim
        && let Some(res) = try_rename_target_sticker(
            msg_ctx,
            throttle,
            ban,
            &parsed.cleaned_text,
            parsed.crop,
        )
        .await
    {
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

    let crop = parsed.crop;
    let pack = parsed.pack;
    let author = parsed.author;
    let start_secs = parsed.start_secs;
    let duration_secs = parsed.duration_secs;
    let media = download_target_media(msg_ctx).await?;
    let in_ext = ext_from_mime(&media.mime, "bin").to_owned();

    match media.kind {
        SourceKind::Video => {
            let bytes = media.bytes.clone();
            let (webp, is_anim, ogg, secs) = tokio::task::spawn_blocking(move || {
                let (w, anim) = encode_sticker_webp_opts(&media, crop, start_secs, duration_secs)?;
                let (o, s) = encode_opus_audio_opts(&bytes, &in_ext, start_secs, duration_secs)?;
                Ok::<_, BotError>((inject_webp_exif(&w, &pack, &author), anim, o, s))
            })
            .await
            .map_err(|e| BotError::PluginExec(format!("worker audio stiker gagal: {e}")))??;

            send_audio_sticker(msg_ctx, throttle, ban, webp, is_anim, ogg, secs).await?;
            Ok(None)
        }
        SourceKind::Image | SourceKind::Sticker => {
            let (webp, is_anim) = tokio::task::spawn_blocking(move || {
                let (w, anim) = encode_sticker_webp_opts(&media, crop, start_secs, duration_secs)?;
                Ok::<_, BotError>((inject_webp_exif(&w, &pack, &author), anim))
            })
            .await
            .map_err(|e| BotError::PluginExec(format!("worker stiker gagal: {e}")))??;

            set_audio_session(key, webp, is_anim);
            let crop_note = if crop { " (crop 1:1)" } else { "" };
            Ok(Some(format!(
                "♯ *SESI AUDIO STICKER*\n\
                 > Media visual{crop_note} siap digunakan.\n\
                 > Sekarang *reply/kirim audio atau voice note* dalam 60 detik (maks. 36 detik).\n\
                 > _Ketik .sa batal untuk membatalkan._"
            )))
        }
        SourceKind::Audio => {
            let Some(session) = take_audio_session(&key) else {
                return Err(BotError::PluginExec(
                    "sesi Audio Sticker tidak ditemukan; kirim/reply foto terlebih dahulu lalu kirim/reply audio"
                        .to_owned(),
                ));
            };
            let (ogg, secs) = tokio::task::spawn_blocking(move || {
                encode_opus_audio_opts(&media.bytes, &in_ext, start_secs, duration_secs)
            })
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

    let conv = tokio::task::spawn_blocking(move || encode_opus_audio_opts(&bytes, &in_ext, None, None)).await;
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
    crop_preview: bool,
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
         [b0]drawtext={font_bold}expansion=none:textfile='{name_path}':fontcolor=0x53bdeb:fontsize=21:x=18:y=14[b1]"
    );
    let mut cur_bubble = "b1".to_owned();

    if has_img {
        let thumb_filter = if crop_preview {
            format!(";[3:v]scale=360:{img_h}:force_original_aspect_ratio=increase,crop=360:{img_h},format=rgba[thumb];[{cur_bubble}][thumb]overlay=18:46:format=auto[b_img]")
        } else {
            format!(";[3:v]scale=360:{img_h}:force_original_aspect_ratio=decrease,format=rgba,pad=360:{img_h}:(ow-iw)/2:(oh-ih)/2:color=0x162026@1.0[thumb];[{cur_bubble}][thumb]overlay=18:46:format=auto[b_img]")
        };
        bubble_chain.push_str(&thumb_filter);
        cur_bubble = "b_img".to_owned();
    }

    if !body_block.is_empty() {
        bubble_chain.push_str(&format!(
            ";[{cur_bubble}]drawtext={font_reg}expansion=none:textfile='{body_path}':fontcolor=0xe9edef:fontsize=20:line_spacing=6:x=18:y={body_y}[b_txt]"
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

    let out = run_cli_timeout(&mut cmd, TOOL_TIMEOUT, "ffmpeg")?;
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
    let (crop, cleaned_custom) = extract_crop_flag(custom_text);
    if let Some(res) =
        try_rename_target_sticker(msg_ctx, throttle, ban, &cleaned_custom, crop).await
    {
        return res;
    }

    let custom = cleaned_custom.trim();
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
            crop,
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

fn render_meme_webp(
    media: &IncomingMedia,
    top: Option<&str>,
    bottom: Option<&str>,
    crop: bool,
) -> BotResult<Vec<u8>> {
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
        if crop {
            "scale=512:512:force_original_aspect_ratio=increase,crop=512:512,setsar=1".to_owned()
        } else {
            "scale=512:512:force_original_aspect_ratio=decrease".to_owned()
        },
        "format=rgba".to_owned(),
    ];

    if !top_wrapped.is_empty() {
        let tf = TempFile::new("sm_top", "txt");
        std::fs::write(&tf.0, top_wrapped.as_bytes())?;
        let path = ffmpeg_filter_path(&tf.0);
        vf_parts.push(format!(
            "drawtext={impact_font}expansion=none:textfile='{path}':fontcolor=white:fontsize={font_size}:\
             borderw=4:bordercolor=black:line_spacing=4:x=(w-text_w)/2:y=16"
        ));
        top_tmp = Some(tf);
    }

    if !bot_wrapped.is_empty() {
        let tf = TempFile::new("sm_bot", "txt");
        std::fs::write(&tf.0, bot_wrapped.as_bytes())?;
        let path = ffmpeg_filter_path(&tf.0);
        vf_parts.push(format!(
            "drawtext={impact_font}expansion=none:textfile='{path}':fontcolor=white:fontsize={font_size}:\
             borderw=4:bordercolor=black:line_spacing=4:x=(w-text_w)/2:y=h-text_h-16"
        ));
        bot_tmp = Some(tf);
    }

    if !crop {
        vf_parts.push(
            "scale=512:512:force_original_aspect_ratio=decrease,pad=512:512:(ow-iw)/2:(oh-ih)/2:color=0x00000000"
                .to_owned(),
        );
    }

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
    let (crop, cleaned_text) = extract_crop_flag(raw_text);
    if let Some(res) =
        try_rename_target_sticker(msg_ctx, throttle, ban, &cleaned_text, crop).await
    {
        return res;
    }

    let Some((top, bottom)) = parse_meme_split(&cleaned_text) else {
        return Err(BotError::PluginExec(
            "masukkan teks meme, misal: _.sm atas | bawah_ (tambah _-crop_ untuk crop 1:1)".to_owned(),
        ));
    };

    let media = download_target_media(msg_ctx).await?;
    let pack = default_pack.to_owned();
    let webp = tokio::task::spawn_blocking(move || {
        let raw = render_meme_webp(&media, top.as_deref(), bottom.as_deref(), crop)?;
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

fn target_is_ptt(msg_ctx: &MessageContext) -> bool {
    let candidate = msg_ctx
        .message
        .context_info()
        .and_then(|ci| ci.quoted_message.as_option())
        .unwrap_or(&msg_ctx.message);
    candidate
        .get_base_message()
        .audio_message
        .as_option()
        .and_then(|a| a.ptt)
        == Some(true)
}

pub async fn crop_media_and_send(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    raw_opts: &str,
    default_pack: &str,
) -> BotResult<()> {
    let args = parse_crop_args(raw_opts);
    let was_ptt = target_is_ptt(msg_ctx);
    let media = download_target_media(msg_ctx).await?;
    let in_ext = ext_from_mime(&media.mime, "bin").to_owned();
    let chat_jid = &msg_ctx.info.source.chat;

    if media.is_audio_like() {
        if args.start_secs.is_none() && args.duration_secs.is_none() {
            return Err(BotError::PluginExec(
                "masukkan durasi atau rentang waktu untuk memotong audio (contoh: _.crop 0:30-1:00_ atau _.crop 30_, tambah _-vn_ untuk voice note)".to_owned(),
            ));
        }
        let send_as_ptt = args.as_ptt || was_ptt;
        let (in_own, mut out_own) = build_trim_io_args(args.start_secs, args.duration_secs, None);
        if send_as_ptt {
            out_own.extend([
                "-vn".to_owned(),
                "-c:a".to_owned(),
                "libopus".to_owned(),
                "-b:a".to_owned(),
                "64k".to_owned(),
                "-ac".to_owned(),
                "1".to_owned(),
                "-ar".to_owned(),
                "48000".to_owned(),
            ]);
        } else {
            out_own.extend([
                "-vn".to_owned(),
                "-c:a".to_owned(),
                "libmp3lame".to_owned(),
                "-b:a".to_owned(),
                "128k".to_owned(),
                "-ar".to_owned(),
                "44100".to_owned(),
                "-ac".to_owned(),
                "2".to_owned(),
            ]);
        }
        let out_ext = if send_as_ptt { "ogg" } else { "mp3" };
        let cut_buf = tokio::task::spawn_blocking(move || {
            let in_refs: Vec<&str> = in_own.iter().map(String::as_str).collect();
            let out_refs: Vec<&str> = out_own.iter().map(String::as_str).collect();
            run_ffmpeg_io(&media.bytes, &in_ext, out_ext, &in_refs, &out_refs)
        })
        .await
        .map_err(|e| BotError::PluginExec(format!("worker crop audio gagal: {e}")))??;

        let up = msg_ctx
            .client
            .upload(cut_buf, MediaType::Audio, UploadOptions::default())
            .await
            .map_err(|e| BotError::WhatsApp(format!("unggah audio crop gagal: {e}")))?;
        let opts = AudioOptions::default()
            .with_mimetype(if send_as_ptt {
                "audio/ogg; codecs=opus"
            } else {
                "audio/mpeg"
            })
            .with_ptt(send_as_ptt)
            .with_context_info(Box::new(msg_ctx.build_quote_context()));
        send_checked(msg_ctx, throttle, ban, chat_jid, audio_message(up, opts)).await?;
        return Ok(());
    }

    if media.kind == SourceKind::Sticker || (media.is_image_like() && args.as_sticker) {
        let pack = default_pack.to_owned();
        let start = args.start_secs;
        let dur = args.duration_secs;
        let (webp, is_anim) = tokio::task::spawn_blocking(move || {
            let (w, anim) = encode_sticker_webp_opts(&media, true, start, dur)?;
            Ok::<_, BotError>((inject_webp_exif(&w, &pack, ""), anim))
        })
        .await
        .map_err(|e| BotError::PluginExec(format!("worker crop stiker gagal: {e}")))??;

        let up = msg_ctx
            .client
            .upload(webp, MediaType::Sticker, UploadOptions::default())
            .await
            .map_err(|e| BotError::WhatsApp(format!("unggah stiker crop gagal: {e}")))?;
        let msg = sticker_message_from_upload(
            up,
            is_anim,
            Some(Box::new(msg_ctx.build_quote_context())),
        );
        send_checked(msg_ctx, throttle, ban, chat_jid, msg).await?;
        return Ok(());
    }

    if media.is_image_like() && !media.is_video_like() {
        let is_png = in_ext == "png" || media.mime.eq_ignore_ascii_case("image/png");
        let out_ext = if is_png { "png" } else { "jpg" };
        let out_mime = if is_png { "image/png" } else { "image/jpeg" };
        let (cropped, orig_dims, new_dims) = tokio::task::spawn_blocking(move || {
            let orig = probe_dimensions(&media.bytes, &in_ext);
            let mut out_args = vec![
                "-vf",
                "crop='min(iw,ih)':'min(iw,ih)',setsar=1",
                "-frames:v",
                "1",
            ];
            if !is_png {
                out_args.extend(["-q:v", "2"]);
            }
            let out_bytes = run_ffmpeg_convert(&media.bytes, &in_ext, out_ext, &out_args)?;
            let next_d = probe_dimensions(&out_bytes, out_ext);
            Ok::<_, BotError>((out_bytes, orig, next_d))
        })
        .await
        .map_err(|e| BotError::PluginExec(format!("worker crop gambar gagal: {e}")))??;

        let dim_line = match (orig_dims, new_dims) {
            (Some((ow, oh)), Some((nw, nh))) => format!("\n> • *Dimensi:* {ow}x{oh} -> {nw}x{nh} (1:1)"),
            (_, Some((nw, nh))) => format!("\n> • *Dimensi:* {nw}x{nh} (1:1)"),
            _ => "\n> • *Rasio:* Kotak 1:1 (Tengah)".to_owned(),
        };
        let caption = format!(
            "*CROP MEDIA SELESAI*\n> • *Tipe:* Gambar{dim_line}\n> • *Ukuran:* {}",
            format_bytes(cropped.len() as u64)
        );
        let up = msg_ctx
            .client
            .upload(cropped, MediaType::Image, UploadOptions::default())
            .await
            .map_err(|e| BotError::WhatsApp(format!("unggah gambar crop gagal: {e}")))?;
        let opts = ImageOptions::default()
            .with_mimetype(out_mime)
            .with_caption(caption)
            .with_context_info(Box::new(msg_ctx.build_quote_context()));
        send_checked(msg_ctx, throttle, ban, chat_jid, image_message(up, opts)).await?;
        return Ok(());
    }

    if media.is_video_like() {
        if args.as_sticker {
            let pack = default_pack.to_owned();
            let start = args.start_secs;
            let dur = args.duration_secs;
            let (webp, is_anim) = tokio::task::spawn_blocking(move || {
                let (w, anim) = encode_sticker_webp_opts(&media, true, start, dur)?;
                Ok::<_, BotError>((inject_webp_exif(&w, &pack, ""), anim))
            })
            .await
            .map_err(|e| BotError::PluginExec(format!("worker crop stiker video gagal: {e}")))??;

            let up = msg_ctx
                .client
                .upload(webp, MediaType::Sticker, UploadOptions::default())
                .await
                .map_err(|e| BotError::WhatsApp(format!("unggah stiker crop gagal: {e}")))?;
            let msg = sticker_message_from_upload(
                up,
                is_anim,
                Some(Box::new(msg_ctx.build_quote_context())),
            );
            send_checked(msg_ctx, throttle, ban, chat_jid, msg).await?;
            return Ok(());
        }

        let as_gif = media.is_animated;
        let (in_own, mut out_own) = build_trim_io_args(args.start_secs, args.duration_secs, None);
        out_own.extend([
            "-vf".to_owned(),
            "crop='trunc(min(iw,ih)/2)*2':'trunc(min(iw,ih)/2)*2',setsar=1".to_owned(),
            "-c:v".to_owned(),
            "libx264".to_owned(),
            "-pix_fmt".to_owned(),
            "yuv420p".to_owned(),
            "-preset".to_owned(),
            "faster".to_owned(),
        ]);
        if as_gif {
            out_own.push("-an".to_owned());
        } else {
            out_own.extend(["-c:a".to_owned(), "aac".to_owned(), "-b:a".to_owned(), "128k".to_owned()]);
        }
        out_own.extend(["-movflags".to_owned(), "+faststart".to_owned()]);

        let cropped_vid = tokio::task::spawn_blocking(move || {
            let in_refs: Vec<&str> = in_own.iter().map(String::as_str).collect();
            let out_refs: Vec<&str> = out_own.iter().map(String::as_str).collect();
            run_ffmpeg_io(&media.bytes, &in_ext, "mp4", &in_refs, &out_refs)
        })
        .await
        .map_err(|e| BotError::PluginExec(format!("worker crop video gagal: {e}")))??;

        let mut caption = format!(
            "*CROP MEDIA SELESAI*\n> • *Tipe:* {}\n> • *Rasio:* Kotak 1:1 (Tengah)",
            if as_gif { "GIF Animasi" } else { "Video" }
        );
        if args.is_range && let Some(s) = args.start_secs {
            let end_label = args
                .end_secs
                .map(fmt_sec_short)
                .unwrap_or_else(|| "akhir".to_owned());
            caption.push_str(&format!("\n> • *Rentang:* {} - {}", fmt_sec_short(s), end_label));
        } else if let Some(d) = args.duration_secs {
            caption.push_str(&format!("\n> • *Durasi:* {}", fmt_sec_short(d)));
        }

        let up = msg_ctx
            .client
            .upload(cropped_vid, MediaType::Video, UploadOptions::default())
            .await
            .map_err(|e| BotError::WhatsApp(format!("unggah video crop gagal: {e}")))?;
        let opts = VideoOptions::default()
            .with_mimetype("video/mp4")
            .with_gif_playback(as_gif)
            .with_caption(caption)
            .with_context_info(Box::new(msg_ctx.build_quote_context()));
        send_checked(msg_ctx, throttle, ban, chat_jid, video_message(up, opts)).await?;
        return Ok(());
    }

    Err(BotError::PluginExec(
        "media harus berupa foto, stiker, video, atau audio".to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sticker_text_may_contain_a_percent_sign() {
        if ffmpeg_bin().is_none() {
            return;
        }
        let text = "diskon 50% besok %{pts}";
        let quote = render_quote_bubble_webp(text, text, "10:00", None, None, false).unwrap();
        let photo = IncomingMedia {
            bytes: quote,
            kind: SourceKind::Sticker,
            mime: "image/webp".to_owned(),
            filename: "sticker.webp".to_owned(),
            is_animated: false,
        };
        render_meme_webp(&photo, Some(text), Some(text), false).unwrap();
    }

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

    #[test]
    fn parses_crop_args_and_sticker_opts_across_variants() {
        let a1 = parse_crop_args("0:30-1:00 -s");
        assert!(a1.as_sticker);
        assert!(!a1.as_ptt);
        assert_eq!(a1.start_secs, Some(30.0));
        assert_eq!(a1.end_secs, Some(60.0));
        assert_eq!(a1.duration_secs, Some(30.0));
        assert!(a1.is_range);

        let a2 = parse_crop_args("1:05- -vn");
        assert!(a2.as_ptt);
        assert_eq!(a2.start_secs, Some(65.0));
        assert_eq!(a2.end_secs, None);
        assert!(a2.is_range);

        let a3 = parse_crop_args("15-5");
        assert_eq!(a3.start_secs, Some(5.0));
        assert_eq!(a3.end_secs, Some(15.0));
        assert_eq!(a3.duration_secs, Some(10.0));

        let s1 = parse_sticker_opts("-crop PackKu|AuthorKu", "Bot");
        assert!(s1.crop);
        assert!(s1.has_watermark);
        assert_eq!(s1.pack, "PackKu");
        assert_eq!(s1.author, "AuthorKu");

        let s2 = parse_sticker_opts("crop 5-12", "Bot");
        assert!(s2.crop);
        assert_eq!(s2.start_secs, Some(5.0));
        assert_eq!(s2.duration_secs, Some(7.0));
        assert_eq!(s2.pack, "Bot");

        let s3 = parse_sticker_opts("1:1", "Bot");
        assert!(s3.crop);
        assert_eq!(s3.start_secs, None);

        let (qc_crop, qc_text) = extract_crop_flag("-crop Halo | Dunia");
        assert!(qc_crop);
        assert_eq!(qc_text, "Halo | Dunia");
    }
}
