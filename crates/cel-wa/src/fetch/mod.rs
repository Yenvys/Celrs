//! `.fetch` / `.get`: URL media fetcher with URL validation, SSRF-guarded HTTP client,
//! magic-signature media inspection, HLS/DASH stream resolution, platform extractors,
//! and native WhatsApp media/document delivery.

pub mod http_client;
pub mod inspector;
pub mod platforms;
pub mod stream;
pub mod validator;

use crate::ban::BanState;
use crate::downloader::media::{
    TempFile, deliver_download, ensure_mp4_faststart, extract_mp3_from_bytes, send_checked,
};
use crate::img_fx::ffprobe_bin;
use crate::img_tools::convert_special_format;
use crate::media_ops::{run_ffmpeg_convert, send_doc, send_media};
use crate::throttle::SendThrottle;
use base64::Engine as _;
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use cel_core::{format_bytes, unix_now_secs};
use cel_plugin_api::{BotError, BotResult};
use cel_router::sanitize_display_text;
use http_client::{HttpFetchResponse, HttpOptions, fetch_bytes, normalize_range_header};
use inspector::{InspectedKind, MediaInspection, inspect_media};
use platforms::{
    detect_platform, extract_html_media_candidate, looks_like_bot_block_html, resolve_platform,
};
use std::path::Path;
use std::process::Command;
use std::time::Duration;
use validator::{validate_referer, validate_url};
use whatsapp_rust::UploadOptions;
use whatsapp_rust::bot::MessageContext;
use whatsapp_rust::media::{AudioOptions, VideoOptions, audio_message, video_message};
use whatsapp_rust::wacore::download::MediaType;

const MAX_INLINE_IMAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_INLINE_VIDEO_BYTES: usize = 64 * 1024 * 1024;
const MAX_INLINE_AUDIO_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchRequest {
    pub url: String,
    pub referer: Option<String>,
    pub user_agent: Option<String>,
    pub range: Option<String>,
    pub timeout_secs: Option<u64>,
    pub force_doc: bool,
    pub raw_direct: bool,
}

fn split_shell_like_tokens(raw: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;

    for ch in raw.chars() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

pub fn parse_fetch_request(raw: &str) -> BotResult<FetchRequest> {
    let tokens = split_shell_like_tokens(raw.trim());
    if tokens.is_empty() {
        return Err(BotError::Download("URL belum diisi".to_owned()));
    }

    let mut url: Option<String> = None;
    let mut referer: Option<String> = None;
    let mut user_agent: Option<String> = None;
    let mut range: Option<String> = None;
    let mut timeout_secs: Option<u64> = None;
    let mut force_doc = false;
    let mut raw_direct = false;

    let is_flag = |w: &str| w.starts_with(['-', '\u{2013}', '\u{2014}']);
    let mut i = 0usize;
    while i < tokens.len() {
        let tok = &tokens[i];
        if !is_flag(tok) {
            if url.is_none() {
                url = Some(tok.clone());
            } else {
                return Err(BotError::Download(format!(
                    "argumen _{tok}_ tidak dikenal (gunakan opsi seperti _--referer <url>_)"
                )));
            }
            i += 1;
            continue;
        }

        let cleaned = tok
            .trim_start_matches(['-', '\u{2013}', '\u{2014}'])
            .to_ascii_lowercase();
        let (flag, inline_val) = match cleaned.split_once('=') {
            Some((k, v)) => (k.to_owned(), Some(v.to_owned())),
            None => (cleaned, None),
        };

        let mut take_val = |opt_name: &str| -> BotResult<String> {
            if let Some(v) = inline_val.clone() {
                return Ok(v);
            }
            if i + 1 < tokens.len() {
                i += 1;
                return Ok(tokens[i].clone());
            }
            Err(BotError::Download(format!(
                "opsi _{opt_name}_ membutuhkan nilai"
            )))
        };

        match flag.as_str() {
            "referer" | "ref" | "r" => {
                let val = take_val("--referer")?;
                referer = Some(validate_referer(&val)?);
            }
            "ua" | "user-agent" => {
                let val = take_val("--ua")?;
                if val.trim().is_empty() {
                    return Err(BotError::Download("nilai _--ua_ tidak boleh kosong".to_owned()));
                }
                user_agent = Some(val);
            }
            "range" => {
                let val = take_val("--range")?;
                range = Some(normalize_range_header(&val)?);
            }
            "timeout" | "t" => {
                let val = take_val("--timeout")?;
                let secs: u64 = val.parse().map_err(|_| {
                    BotError::Download("nilai _--timeout_ harus berupa angka detik".to_owned())
                })?;
                timeout_secs = Some(secs.clamp(5, 120));
            }
            "doc" | "document" => force_doc = true,
            "raw" | "direct" => raw_direct = true,
            _ => {
                return Err(BotError::Download(format!("opsi _{tok}_ tidak dikenal")));
            }
        }
        i += 1;
    }

    let raw_url = url.ok_or_else(|| BotError::Download("URL target belum diisi".to_owned()))?;
    let validated_url = validate_url(&raw_url, crate::ssweb::guard::is_public)?.to_string();

    Ok(FetchRequest {
        url: validated_url,
        referer,
        user_agent,
        range,
        timeout_secs,
        force_doc,
        raw_direct,
    })
}

fn format_fetch_caption(ins: &MediaInspection, byte_len: usize, note: Option<&str>) -> String {
    let mut lines = vec![
        "♯ *FETCH MEDIA*".to_owned(),
        format!("> *Tipe:* _{}_", sanitize_display_text(&ins.mime, 80)),
    ];
    if let Some(sig) = ins.signature {
        lines.push(format!("> *Signature:* {sig}"));
    }
    lines.push(format!("> *Ukuran:* {}", format_bytes(byte_len as u64)));
    lines.push(format!(
        "> *Berkas:* _{}_",
        sanitize_display_text(&ins.filename, 90)
    ));
    if let Some(extra) = note.filter(|s| !s.is_empty()) {
        lines.push(format!("> *Catatan:* {extra}"));
    }
    lines.join("\n")
}

fn probe_audio_duration_secs(bytes: &[u8], ext: &str) -> Option<u32> {
    let ffprobe = ffprobe_bin()?;
    let tmp = TempFile::new("fetch_aud", ext);
    std::fs::write(&tmp.0, bytes).ok()?;
    let out = crate::downloader::media::run_cli_timeout(
        Command::new(ffprobe).args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
            &tmp.0.to_string_lossy(),
        ]),
        Duration::from_secs(10),
        "ffprobe",
    )
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let secs: f64 = String::from_utf8_lossy(&out.stdout).trim().parse().ok()?;
    (secs >= 1.0 && secs.is_finite()).then_some(secs.round() as u32)
}

fn convert_gif_to_mp4(gif_bytes: &[u8]) -> BotResult<Vec<u8>> {
    run_ffmpeg_convert(
        gif_bytes,
        "gif",
        "mp4",
        &[
            "-vf",
            "scale=trunc(iw/2)*2:trunc(ih/2)*2",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "24",
            "-pix_fmt",
            "yuv420p",
            "-an",
            "-movflags",
            "+faststart",
        ],
    )
}

fn transcode_video_to_mp4(bytes: &[u8], in_ext: &str) -> BotResult<Vec<u8>> {
    // Fast remux first when container streams are already H.264/AAC (e.g. .mov/.mkv/.ts)
    if let Ok(remuxed) = run_ffmpeg_convert(
        bytes,
        in_ext,
        "mp4",
        &["-c", "copy", "-movflags", "+faststart"],
    ) && remuxed.len() > 1024
    {
        return Ok(remuxed);
    }

    run_ffmpeg_convert(
        bytes,
        in_ext,
        "mp4",
        &[
            "-vf",
            "scale=trunc(iw/2)*2:trunc(ih/2)*2",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "25",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
            "-movflags",
            "+faststart",
        ],
    )
}

enum FetchOutcome {
    Platform(crate::downloader::media::ResolvedDownload),
    Direct {
        response: HttpFetchResponse,
        inspection: MediaInspection,
    },
}

/// Checks JWT-like signed query tokens (`t=` / `token=`) for an expired `exp` claim without
/// ever logging or echoing the token itself.
pub(crate) fn check_signed_token_expiry(url: &str, now_secs: i64, skew_secs: i64) -> BotResult<()> {
    let Some(query) = url.split_once('?').map(|(_, q)| q.split('#').next().unwrap_or(q)) else {
        return Ok(());
    };
    for pair in query.split('&') {
        let Some((key, raw_val)) = pair.split_once('=') else {
            continue;
        };
        if !matches!(key.to_ascii_lowercase().as_str(), "t" | "token") {
            continue;
        }
        let Some((payload_b64, _sig)) = raw_val.split_once('.') else {
            continue;
        };
        let Ok(decoded) = URL_SAFE_NO_PAD
            .decode(payload_b64)
            .or_else(|_| URL_SAFE.decode(payload_b64))
        else {
            continue;
        };
        let Ok(json) = serde_json::from_slice::<serde_json::Value>(&decoded) else {
            continue;
        };
        let Some(raw_exp) = json.get("exp").and_then(serde_json::Value::as_i64) else {
            continue;
        };
        let exp_secs = if raw_exp > 1_000_000_000_000 {
            raw_exp / 1000
        } else if raw_exp >= 1_000_000_000 {
            raw_exp
        } else {
            continue;
        };
        if now_secs > exp_secs.saturating_add(skew_secs) {
            return Err(BotError::Download(
                "token pada URL sudah kedaluwarsa".to_owned(),
            ));
        }
    }
    Ok(())
}

fn resolve_fetch_blocking(req: &FetchRequest) -> BotResult<FetchOutcome> {
    check_signed_token_expiry(&req.url, unix_now_secs(), 60)?;

    let mut http_opts = HttpOptions::default();
    if let Some(ref rf) = req.referer {
        http_opts.referer = Some(rf.clone());
    }
    if let Some(ref ua) = req.user_agent {
        http_opts.user_agent = ua.clone();
    }
    if let Some(ref rng) = req.range {
        http_opts.range = Some(rng.clone());
    }
    if let Some(secs) = req.timeout_secs {
        http_opts.timeout = Duration::from_secs(secs);
    }

    if !req.force_doc
        && !req.raw_direct
        && req.range.is_none()
        && let Some(platform) = detect_platform(&req.url)
    {
        let resolved = resolve_platform(platform, &req.url, &http_opts)?;
        return Ok(FetchOutcome::Platform(resolved));
    }

    let resp = match fetch_bytes(&req.url, &http_opts) {
        Ok(r) => r,
        Err(err) => {
            let msg = err.to_string();
            if msg.contains("HTTP 401") || msg.contains("HTTP 403") || msg.contains("HTTP 410") {
                check_signed_token_expiry(&req.url, unix_now_secs(), 0)?;
            }
            return Err(err);
        }
    };
    if resp.body.is_empty() {
        return Err(BotError::Download("server mengembalikan berkas kosong (0 byte)".to_owned()));
    }
    let ins = inspect_media(
        &resp.body,
        &resp.final_url,
        resp.content_type.as_deref(),
        resp.content_disposition_filename.as_deref(),
    );

    if !req.force_doc && !req.raw_direct && ins.kind == InspectedKind::Html {
        // 1. Shortlink redirect might have landed on a supported platform page.
        if let Some(platform) = detect_platform(&resp.final_url) {
            let resolved = resolve_platform(platform, &resp.final_url, &http_opts)?;
            return Ok(FetchOutcome::Platform(resolved));
        }

        // 2. For non-.html URLs returning HTML, attempt generic OpenGraph / HTML5 media extraction.
        let url_ends_html = resp
            .final_url
            .split(['?', '#'])
            .next()
            .is_some_and(|p| {
                let low = p.to_ascii_lowercase();
                low.ends_with(".html") || low.ends_with(".htm")
            });
        let html_str = String::from_utf8_lossy(&resp.body);
        if !url_ends_html
            && let Some(media_url) =
                extract_html_media_candidate(&html_str, &resp.final_url, http_opts.allow_ip)
        {
            let mut sub_opts = http_opts.clone();
            sub_opts.referer = req.referer.clone().or_else(|| Some(resp.final_url.clone()));
            let sub_resp = fetch_bytes(&media_url, &sub_opts)?;
            if !sub_resp.body.is_empty() {
                let sub_ins = inspect_media(
                    &sub_resp.body,
                    &sub_resp.final_url,
                    sub_resp.content_type.as_deref(),
                    sub_resp.content_disposition_filename.as_deref(),
                );
                if sub_ins.kind != InspectedKind::Html {
                    return Ok(FetchOutcome::Direct {
                        response: sub_resp,
                        inspection: sub_ins,
                    });
                }
            }
        }

        if looks_like_bot_block_html(&html_str) {
            return Err(BotError::Download(
                "halaman tujuan memblokir akses bot / meminta verifikasi browser".to_owned(),
            ));
        }
    }

    Ok(FetchOutcome::Direct {
        response: resp,
        inspection: ins,
    })
}

async fn send_audio_bytes(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    bytes: Vec<u8>,
    mime: &str,
    duration_secs: Option<u32>,
) -> BotResult<()> {
    let up = msg_ctx
        .client
        .upload(bytes, MediaType::Audio, UploadOptions::default())
        .await
        .map_err(|e| BotError::WhatsApp(format!("unggah audio gagal: {e}")))?;
    let mut opts = AudioOptions::default()
        .with_mimetype(mime)
        .with_ptt(false)
        .with_context_info(Box::new(msg_ctx.build_quote_context()));
    if let Some(secs) = duration_secs {
        opts = opts.with_duration_seconds(secs);
    }
    send_checked(
        msg_ctx,
        throttle,
        ban,
        &msg_ctx.info.source.chat,
        audio_message(up, opts),
    )
    .await?;
    Ok(())
}

async fn handle_image_delivery(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    bytes: Vec<u8>,
    ins: MediaInspection,
) -> BotResult<()> {
    let orig_len = bytes.len();
    if ins.mime == "image/gif" {
        let cap = format_fetch_caption(&ins, orig_len, None);
        let res = tokio::task::spawn_blocking(move || {
            let mp4 = convert_gif_to_mp4(&bytes);
            (mp4, bytes)
        })
        .await
        .map_err(|e| BotError::Download(format!("worker GIF gagal: {e}")))?;

        return match res {
            (Ok(mp4), _) if mp4.len() <= MAX_INLINE_VIDEO_BYTES => {
                let up = msg_ctx
                    .client
                    .upload(mp4, MediaType::Video, UploadOptions::default())
                    .await
                    .map_err(|e| BotError::WhatsApp(format!("unggah GIF gagal: {e}")))?;
                let opts = VideoOptions::default()
                    .with_mimetype("video/mp4")
                    .with_gif_playback(true)
                    .with_caption(cap)
                    .with_context_info(Box::new(msg_ctx.build_quote_context()));
                send_checked(
                    msg_ctx,
                    throttle,
                    ban,
                    &msg_ctx.info.source.chat,
                    video_message(up, opts),
                )
                .await?;
                Ok(())
            }
            (_, orig_bytes) => {
                send_doc(
                    msg_ctx,
                    throttle,
                    ban,
                    orig_bytes,
                    &ins.filename,
                    &ins.mime,
                    Some(&cap),
                )
                .await
            }
        };
    }

    if orig_len > MAX_INLINE_IMAGE_BYTES {
        let cap = format_fetch_caption(
            &ins,
            orig_len,
            Some("dikirim sebagai dokumen karena melebihi 16 MB"),
        );
        return send_doc(
            msg_ctx,
            throttle,
            ban,
            bytes,
            &ins.filename,
            &ins.mime,
            Some(&cap),
        )
        .await;
    }

    if matches!(ins.mime.as_str(), "image/jpeg" | "image/png") {
        let cap = format_fetch_caption(&ins, orig_len, None);
        return send_media(msg_ctx, throttle, ban, bytes, &ins.mime, Some(&cap)).await;
    }

    // WebP, AVIF, HEIC, SVG, TIFF, BMP, PSD, ICO -> convert to PNG/JPEG for native WA preview, fallback to document.
    let ext = ins.ext.clone();
    let converted = tokio::task::spawn_blocking(move || {
        let out = match ext.as_str() {
            "heic" | "heif" | "svg" | "psd" => {
                convert_special_format(&bytes, &ext, "png").map(|(b, _, m)| (b, m.to_owned()))
            }
            _ => run_ffmpeg_convert(&bytes, &ext, "png", &["-frames:v", "1"])
                .map(|b| (b, "image/png".to_owned())),
        };
        (out, bytes)
    })
    .await
    .map_err(|e| BotError::Download(format!("worker konversi gambar gagal: {e}")))?;

    match converted {
        (Ok((out_bytes, out_mime)), _) if out_bytes.len() <= MAX_INLINE_IMAGE_BYTES => {
            let cap = format_fetch_caption(&ins, orig_len, None);
            send_media(msg_ctx, throttle, ban, out_bytes, &out_mime, Some(&cap)).await
        }
        (_, orig_bytes) => {
            let cap = format_fetch_caption(&ins, orig_len, None);
            send_doc(
                msg_ctx,
                throttle,
                ban,
                orig_bytes,
                &ins.filename,
                &ins.mime,
                Some(&cap),
            )
            .await
        }
    }
}

async fn handle_audio_delivery(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    bytes: Vec<u8>,
    ins: MediaInspection,
) -> BotResult<()> {
    let orig_len = bytes.len();
    if orig_len > MAX_INLINE_AUDIO_BYTES {
        let cap = format_fetch_caption(
            &ins,
            orig_len,
            Some("dikirim sebagai dokumen karena melebihi 64 MB"),
        );
        return send_doc(
            msg_ctx,
            throttle,
            ban,
            bytes,
            &ins.filename,
            &ins.mime,
            Some(&cap),
        )
        .await;
    }

    let is_native_wa = matches!(
        ins.mime.as_str(),
        "audio/mpeg" | "audio/mp4" | "audio/ogg" | "audio/aac"
    );
    if is_native_wa {
        let ext = ins.ext.clone();
        let dur = tokio::task::spawn_blocking({
            let sample = bytes.clone();
            move || probe_audio_duration_secs(&sample, &ext)
        })
        .await
        .ok()
        .flatten();
        let mime = if ins.mime == "audio/ogg" {
            "audio/ogg; codecs=opus"
        } else {
            ins.mime.as_str()
        };
        return send_audio_bytes(msg_ctx, throttle, ban, bytes, mime, dur).await;
    }

    // Non-native audio (WAV, FLAC, AIFF, AMR, WMA, WebM audio) -> convert to MP3, fallback document.
    let ext = ins.ext.clone();
    let res = tokio::task::spawn_blocking(move || {
        let mp3 = extract_mp3_from_bytes(&bytes, &ext);
        let dur = mp3
            .as_ref()
            .ok()
            .and_then(|b| probe_audio_duration_secs(b, "mp3"));
        (mp3, dur, bytes)
    })
    .await
    .map_err(|e| BotError::Download(format!("worker audio gagal: {e}")))?;

    match res {
        (Ok(mp3), dur, _) => {
            send_audio_bytes(msg_ctx, throttle, ban, mp3, "audio/mpeg", dur).await
        }
        (Err(_), _, orig_bytes) => {
            let cap = format_fetch_caption(&ins, orig_len, None);
            send_doc(
                msg_ctx,
                throttle,
                ban,
                orig_bytes,
                &ins.filename,
                &ins.mime,
                Some(&cap),
            )
            .await
        }
    }
}

async fn handle_video_delivery(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    bytes: Vec<u8>,
    ins: MediaInspection,
) -> BotResult<()> {
    let orig_len = bytes.len();
    if orig_len > MAX_INLINE_VIDEO_BYTES {
        let cap = format_fetch_caption(
            &ins,
            orig_len,
            Some("dikirim sebagai dokumen karena melebihi 64 MB"),
        );
        return send_doc(
            msg_ctx,
            throttle,
            ban,
            bytes,
            &ins.filename,
            &ins.mime,
            Some(&cap),
        )
        .await;
    }

    if ins.mime == "video/mp4" {
        let fast = tokio::task::spawn_blocking(move || ensure_mp4_faststart(&bytes))
            .await
            .map_err(|e| BotError::Download(format!("worker faststart gagal: {e}")))?;
        let cap = format_fetch_caption(&ins, fast.len(), None);
        return send_media(msg_ctx, throttle, ban, fast, "video/mp4", Some(&cap)).await;
    }

    // Non-MP4 container (webm, mkv, mov, avi, ts, flv, ogv) -> remux/transcode to MP4, fallback document.
    let ext = ins.ext.clone();
    let res = tokio::task::spawn_blocking(move || {
        let mp4 = transcode_video_to_mp4(&bytes, &ext);
        (mp4, bytes)
    })
    .await
    .map_err(|e| BotError::Download(format!("worker video gagal: {e}")))?;

    match res {
        (Ok(mp4), _) if mp4.len() <= MAX_INLINE_VIDEO_BYTES => {
            let cap = format_fetch_caption(&ins, mp4.len(), None);
            send_media(msg_ctx, throttle, ban, mp4, "video/mp4", Some(&cap)).await
        }
        (_, orig_bytes) => {
            let cap = format_fetch_caption(&ins, orig_len, None);
            send_doc(
                msg_ctx,
                throttle,
                ban,
                orig_bytes,
                &ins.filename,
                &ins.mime,
                Some(&cap),
            )
            .await
        }
    }
}

pub async fn fetch_and_send(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    raw_request: &str,
) -> BotResult<()> {
    let req = parse_fetch_request(raw_request)?;
    let outcome = tokio::task::spawn_blocking({
        let r = req.clone();
        move || resolve_fetch_blocking(&r)
    })
    .await
    .map_err(|e| BotError::Download(format!("worker fetch gagal: {e}")))??;

    match outcome {
        FetchOutcome::Platform(resolved) => {
            deliver_download(msg_ctx, throttle, ban, resolved).await
        }
        FetchOutcome::Direct {
            response,
            inspection,
        } => {
            if req.force_doc {
                let cap = format_fetch_caption(&inspection, response.body.len(), None);
                return send_doc(
                    msg_ctx,
                    throttle,
                    ban,
                    response.body,
                    &inspection.filename,
                    &inspection.mime,
                    Some(&cap),
                )
                .await;
            }

            match inspection.kind {
                InspectedKind::Hls | InspectedKind::Dash => {
                    let is_dash = inspection.kind == InspectedKind::Dash;
                    let stem = Path::new(&inspection.filename)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("stream")
                        .to_owned();
                    let manifest_text = String::from_utf8_lossy(&response.body).into_owned();
                    let final_url = response.final_url.clone();
                    let mut stream_opts = HttpOptions::default();
                    stream_opts.referer = req
                        .referer
                        .clone()
                        .or_else(|| Some(response.final_url.clone()));
                    stream_opts.initial_cookies = response.cookie_jar.clone();
                    if let Some(ua) = req.user_agent.clone() {
                        stream_opts.user_agent = ua;
                    }
                    if let Some(secs) = req.timeout_secs {
                        stream_opts.timeout = Duration::from_secs(secs);
                    }
                    let resolved_stream = tokio::task::spawn_blocking(move || {
                        if is_dash {
                            stream::resolve_dash(&final_url, &manifest_text, &stream_opts, &stem)
                        } else {
                            stream::resolve_hls(&final_url, &manifest_text, &stream_opts, &stem)
                        }
                    })
                    .await
                    .map_err(|e| BotError::Download(format!("worker stream gagal: {e}")))??;

                    let stream_ins = MediaInspection {
                        kind: if resolved_stream.is_audio_only {
                            InspectedKind::Audio
                        } else {
                            InspectedKind::Video
                        },
                        mime: resolved_stream.mime.clone(),
                        ext: if resolved_stream.is_audio_only {
                            if resolved_stream.mime == "audio/mpeg" {
                                "mp3".to_owned()
                            } else {
                                "m4a".to_owned()
                            }
                        } else {
                            "mp4".to_owned()
                        },
                        filename: resolved_stream.filename.clone(),
                        signature: Some(if is_dash { "DASH->MP4" } else { "HLS->MP4" }),
                        header_mime: inspection.header_mime,
                        url_ext: inspection.url_ext,
                        disposition_filename: inspection.disposition_filename,
                        trusted_header: false,
                    };

                    if resolved_stream.is_audio_only {
                        handle_audio_delivery(
                            msg_ctx,
                            throttle,
                            ban,
                            resolved_stream.bytes,
                            stream_ins,
                        )
                        .await
                    } else {
                        handle_video_delivery(
                            msg_ctx,
                            throttle,
                            ban,
                            resolved_stream.bytes,
                            stream_ins,
                        )
                        .await
                    }
                }
                InspectedKind::Image => {
                    handle_image_delivery(
                        msg_ctx,
                        throttle,
                        ban,
                        response.body,
                        inspection,
                    )
                    .await
                }
                InspectedKind::Audio => {
                    handle_audio_delivery(msg_ctx, throttle, ban, response.body, inspection).await
                }
                InspectedKind::Video => {
                    handle_video_delivery(msg_ctx, throttle, ban, response.body, inspection).await
                }
                InspectedKind::Html | InspectedKind::Document => {
                    let cap = format_fetch_caption(&inspection, response.body.len(), None);
                    send_doc(
                        msg_ctx,
                        throttle,
                        ban,
                        response.body,
                        &inspection.filename,
                        &inspection.mime,
                        Some(&cap),
                    )
                    .await
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fetch_flags_in_any_order_and_supports_long_dashes() {
        let r1 = parse_fetch_request("https://cdn.example.com/a.png --referer https://example.com/")
            .unwrap();
        assert_eq!(r1.url, "https://cdn.example.com/a.png");
        assert_eq!(r1.referer.as_deref(), Some("https://example.com/"));
        assert!(!r1.force_doc);

        let r2 = parse_fetch_request(
            "\u{2014}referer=https://pixiv.net/ —ua \"MyAgent/2.0\" --range 0-1023 --doc --raw example.com/img.webp",
        )
        .unwrap();
        assert_eq!(r2.url, "https://example.com/img.webp");
        assert_eq!(r2.referer.as_deref(), Some("https://pixiv.net/"));
        assert_eq!(r2.user_agent.as_deref(), Some("MyAgent/2.0"));
        assert_eq!(r2.range.as_deref(), Some("bytes=0-1023"));
        assert!(r2.force_doc);
        assert!(r2.raw_direct);
    }

    #[test]
    fn rejects_invalid_fetch_requests_and_ssrf_urls() {
        assert!(parse_fetch_request("").is_err());
        assert!(parse_fetch_request("https://example.com/a.png --referer").is_err());
        assert!(parse_fetch_request("http://127.0.0.1/secret.png").is_err());
        assert!(parse_fetch_request("file:///etc/passwd").is_err());
        assert!(parse_fetch_request("https://example.com/a.png --unknown").is_err());
    }

    #[test]
    fn checks_signed_token_expiry_without_leaking_token() {
        let future_payload = URL_SAFE_NO_PAD.encode(r#"{"id":"abc","exp":1893456000}"#);
        let past_payload = URL_SAFE_NO_PAD.encode(r#"{"id":"abc","exp":1700000000}"#);
        let past_ms_payload = URL_SAFE_NO_PAD.encode(r#"{"id":"abc","exp":1700000000000}"#);
        let now = 1_798_800_000;

        let ok_url = format!("https://example.com/stream.php?bucket=b&id=abc&t={future_payload}.sig");
        assert!(check_signed_token_expiry(&ok_url, now, 60).is_ok());

        let exp_url = format!("https://example.com/stream.php?bucket=b&id=abc&t={past_payload}.secret_sig");
        let err = check_signed_token_expiry(&exp_url, now, 60).unwrap_err().to_string();
        assert!(err.contains("kedaluwarsa"), "{err}");
        assert!(!err.contains("secret_sig"), "{err}");
        assert!(!err.contains(&past_payload), "{err}");

        let exp_ms_url = format!("https://example.com/stream.php?token={past_ms_payload}.sig");
        assert!(check_signed_token_expiry(&exp_ms_url, now, 60).is_err());

        // Non-JWT tokens are ignored cleanly
        assert!(check_signed_token_expiry("https://example.com/stream.php?t=plain123", now, 60).is_ok());
    }
}
