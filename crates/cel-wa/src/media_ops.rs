//! Media conversion (local ffmpeg, Gotenberg PDF, Convertio, photo effects, Live Photo, tourl/totxt) and HD upscaling.

use crate::ban::BanState;
use crate::convertio;
use crate::downloader::http::{
    MAX_MEDIA_BYTES, MultipartValue, extract_attr, extract_json_object_after, get_text,
    post_multipart,
};
use crate::downloader::media::{TempFile, extract_mp3_from_bytes, ffmpeg_bin, send_checked};
use crate::throttle::SendThrottle;
use cel_plugin_api::{BotError, BotResult};
use serde_json::Value;
use std::process::Command;
use whatsapp_rust::UploadOptions;
use whatsapp_rust::bot::MessageContext;
use whatsapp_rust::download::DownloadLimits;
use whatsapp_rust::media::{
    AudioOptions, DocumentOptions, ImageOptions, VideoOptions, audio_message, document_message,
    image_message, video_message,
};
use whatsapp_rust::prelude::*;
use whatsapp_rust::upload::UploadResponse;
use whatsapp_rust::wacore::download::MediaType;
use whatsapp_rust::wacore::proto_helpers::MessageExt;
use whatsapp_rust::waproto::whatsapp as wa;

const GOTENBERG_CONVERT_URL: &str = "https://demo.gotenberg.dev/forms/libreoffice/convert";
const GOTENBERG_URL_TO_PDF: &str = "https://demo.gotenberg.dev/forms/chromium/convert/url";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    Image,
    Video,
    Audio,
    Sticker,
    Document,
}

pub struct IncomingMedia {
    pub bytes: Vec<u8>,
    pub kind: SourceKind,
    pub mime: String,
    pub filename: String,
    pub is_animated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConvertRequest {
    pub target: String,
    pub level: Option<u32>,
    pub arg_text: String,
    pub tail_args: String,
    pub url: Option<String>,
    pub as_doc: bool,
}

pub fn parse_convert_spec(raw: &str) -> ConvertRequest {
    let tokens: Vec<&str> = raw.split_whitespace().collect();
    let first = tokens.first().copied().unwrap_or("");
    let target = normalize_target_format(first);

    let mut level = None;
    let mut as_doc = false;
    let mut url = None;
    let mut extra = Vec::new();
    let mut raw_tail = Vec::new();

    for &tok in tokens.iter().skip(1) {
        let lower = tok.to_ascii_lowercase();
        if matches!(lower.as_str(), "-doc" | "--doc" | "doc") {
            as_doc = true;
            continue;
        }
        raw_tail.push(tok);
        if (tok.starts_with("http://") || tok.starts_with("https://")) && url.is_none() {
            url = Some(tok.to_owned());
        } else if let Ok(n) = tok.parse::<u32>()
            && level.is_none()
        {
            level = Some(n);
        } else {
            extra.push(tok);
        }
    }

    ConvertRequest {
        target,
        level,
        arg_text: extra.join(" "),
        tail_args: raw_tail.join(" "),
        url,
        as_doc,
    }
}

pub fn normalize_target_format(raw: &str) -> String {
    let cleaned = raw.trim().trim_start_matches('-').to_ascii_lowercase();
    match cleaned.as_str() {
        "toimg" | "toimage" | "topng" | "img" | "png" => "png".to_owned(),
        "tojpg" | "tojpeg" | "jpg" | "jpeg" => "jpg".to_owned(),
        "towebp" | "tosticker" | "sticker" | "webp" => "webp".to_owned(),
        "tomp3" | "toaudio" | "audio" | "mp3" => "mp3".to_owned(),
        "towav" | "wav" => "wav".to_owned(),
        "toogg" | "ogg" | "opus" => "ogg".to_owned(),
        "tovn" | "vn" | "ptt" => "vn".to_owned(),
        "togif" | "gif" => "gif".to_owned(),
        "tovideo" | "tomp4" | "video" | "mp4" => "mp4".to_owned(),
        "topdf" | "pdf" => "pdf".to_owned(),
        "totxt" | "totext" | "txt" | "text" => "txt".to_owned(),
        "tourl" | "tolink" | "url" => "tourl".to_owned(),
        "quota" | "kuota" | "convertioquota" => "quota".to_owned(),
        "fotolive" | "livephoto" | "livepic" => "fotolive".to_owned(),
        "blur" => "blur".to_owned(),
        "pixel" | "pixelate" => "pixel".to_owned(),
        "8bit" | "8-bit" => "8bit".to_owned(),
        "sketsa" | "sketch" => "sketsa".to_owned(),
        "gray" | "grayscale" | "bw" => "gray".to_owned(),
        "invert" | "negate" => "invert".to_owned(),
        "mirror" | "flip" => "mirror".to_owned(),
        "rotate" | "rot" => "rotate".to_owned(),
        "compress" | "kompres" => "compress".to_owned(),
        "mute" | "noaudio" => "mute".to_owned(),
        "trim" | "cut" | "potong" => "trim".to_owned(),
        "bass" | "bassboost" => "bass".to_owned(),
        "slow" | "slowed" => "slow".to_owned(),
        "nightcore" | "fast" => "nightcore".to_owned(),
        "reverse" | "rev" => "reverse".to_owned(),
        "duotone" => "duotone".to_owned(),
        "vintage" | "sepia" => "vintage".to_owned(),
        "vignette" => "vignette".to_owned(),
        "noise" | "grain" => "noise".to_owned(),
        "glitch" => "glitch".to_owned(),
        "halftone" => "halftone".to_owned(),
        "cartoon" => "cartoon".to_owned(),
        "oilpaint" | "oilpainting" | "oil" => "oilpaint".to_owned(),
        "tiltshift" => "tiltshift".to_owned(),
        "colorsplash" | "splash" => "colorsplash".to_owned(),
        "coloring" | "coloringpage" => "coloring".to_owned(),
        "circle" | "circlecrop" => "circle".to_owned(),
        "rounded" | "round" => "rounded".to_owned(),
        "border" | "frame" => "border".to_owned(),
        "resize" | "preset" | "pasfoto" => "resize".to_owned(),
        "split" | "grid" | "iggrid" | "carousel" => "split".to_owned(),
        "collage" | "merge" | "gabung" => "collage".to_owned(),
        "ascii" | "toascii" => "ascii".to_owned(),
        "palette" | "colors" | "warna" => "palette".to_owned(),
        "stego" | "hide" | "unhide" => "stego".to_owned(),
        "pdfimg" | "pdftopng" => "pdfimg".to_owned(),
        "pdfextract" => "pdfextract".to_owned(),
        "avif" | "toavif" => "avif".to_owned(),
        "tiff" | "tif" | "totiff" => "tiff".to_owned(),
        "ico" | "toico" | "favicon" => "ico".to_owned(),
        other => other.trim_start_matches("to").to_owned(),
    }
}

impl IncomingMedia {
    fn ext(&self) -> String {
        self.filename
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default()
    }

    pub(crate) fn is_image_like(&self) -> bool {
        matches!(self.kind, SourceKind::Image | SourceKind::Sticker)
            || self.mime.starts_with("image/")
            || matches!(
                self.ext().as_str(),
                "png" | "jpg" | "jpeg" | "webp" | "bmp" | "heic" | "heif" | "avif" | "tiff" | "tif" | "svg" | "psd"
            )
    }

    pub(crate) fn is_video_like(&self) -> bool {
        self.kind == SourceKind::Video
            || self.mime.starts_with("video/")
            || matches!(self.ext().as_str(), "mp4" | "mkv" | "webm" | "mov" | "avi" | "gif")
    }

    pub(crate) fn is_audio_like(&self) -> bool {
        self.kind == SourceKind::Audio
            || self.mime.starts_with("audio/")
            || matches!(self.ext().as_str(), "mp3" | "wav" | "ogg" | "opus" | "m4a" | "flac" | "aac")
    }
}

pub(crate) fn ext_from_mime(mime: &str, default_ext: &str) -> &'static str {
    let m = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    match m.as_str() {
        "image/png" => "png",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/jpeg" | "image/jpg" => "jpg",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "audio/mpeg" => "mp3",
        "audio/wav" => "wav",
        "audio/ogg" => "ogg",
        "audio/mp4" | "audio/m4a" => "m4a",
        "application/pdf" => "pdf",
        "text/plain" => "txt",
        _ => match default_ext {
            "png" => "png",
            "webp" => "webp",
            "mp4" => "mp4",
            "mp3" => "mp3",
            "ogg" => "ogg",
            _ => "bin",
        },
    }
}

pub async fn download_target_media(msg_ctx: &MessageContext) -> BotResult<IncomingMedia> {
    let candidate = msg_ctx
        .message
        .context_info()
        .and_then(|ci| ci.quoted_message.as_option())
        .unwrap_or(&msg_ctx.message);
    let base = candidate.get_base_message();

    if let Some(img) = base.image_message.as_option() {
        let bytes = msg_ctx
            .client
            .download(img, DownloadLimits::default())
            .await
            .map_err(|e| BotError::WhatsApp(format!("gagal unduh gambar: {e}")))?;
        let mime = img.mimetype.clone().unwrap_or_else(|| "image/jpeg".to_owned());
        let ext = ext_from_mime(&mime, "jpg");
        return Ok(IncomingMedia {
            bytes,
            kind: SourceKind::Image,
            mime,
            filename: format!("image.{ext}"),
            is_animated: false,
        });
    }

    if let Some(stk) = base.sticker_message.as_option() {
        let bytes = msg_ctx
            .client
            .download(stk, DownloadLimits::default())
            .await
            .map_err(|e| BotError::WhatsApp(format!("gagal unduh stiker: {e}")))?;
        let mime = stk.mimetype.clone().unwrap_or_else(|| "image/webp".to_owned());
        return Ok(IncomingMedia {
            bytes,
            kind: SourceKind::Sticker,
            mime,
            filename: "sticker.webp".to_owned(),
            is_animated: stk.is_animated.unwrap_or(false),
        });
    }

    if let Some(vid) = base.video_message.as_option() {
        let bytes = msg_ctx
            .client
            .download(vid, DownloadLimits::default())
            .await
            .map_err(|e| BotError::WhatsApp(format!("gagal unduh video: {e}")))?;
        let mime = vid.mimetype.clone().unwrap_or_else(|| "video/mp4".to_owned());
        return Ok(IncomingMedia {
            bytes,
            kind: SourceKind::Video,
            mime,
            filename: "video.mp4".to_owned(),
            is_animated: vid.gif_playback.unwrap_or(false),
        });
    }

    if let Some(aud) = base.audio_message.as_option() {
        let bytes = msg_ctx
            .client
            .download(aud, DownloadLimits::default())
            .await
            .map_err(|e| BotError::WhatsApp(format!("gagal unduh audio: {e}")))?;
        let mime = aud.mimetype.clone().unwrap_or_else(|| "audio/ogg".to_owned());
        let ext = ext_from_mime(&mime, "ogg");
        return Ok(IncomingMedia {
            bytes,
            kind: SourceKind::Audio,
            mime,
            filename: format!("audio.{ext}"),
            is_animated: false,
        });
    }

    if let Some(doc) = base.document_message.as_option() {
        let bytes = msg_ctx
            .client
            .download(doc, DownloadLimits::default())
            .await
            .map_err(|e| BotError::WhatsApp(format!("gagal unduh dokumen: {e}")))?;
        let mime = doc
            .mimetype
            .clone()
            .unwrap_or_else(|| "application/octet-stream".to_owned());
        let ext = ext_from_mime(&mime, "bin");
        let filename = doc
            .file_name
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("document.{ext}"));
        return Ok(IncomingMedia {
            bytes,
            kind: SourceKind::Document,
            mime,
            filename,
            is_animated: false,
        });
    }

    Err(BotError::PluginExec(
        "kirim atau reply gambar, stiker, video, audio, atau dokumen terlebih dahulu".to_owned(),
    ))
}

pub(crate) fn run_ffmpeg_io(
    input_bytes: &[u8],
    in_ext: &str,
    out_ext: &str,
    input_args: &[&str],
    output_args: &[&str],
) -> BotResult<Vec<u8>> {
    let Some(ffmpeg) = ffmpeg_bin() else {
        return Err(BotError::PluginExec(
            "ffmpeg tidak terpasang di host untuk konversi lokal".to_owned(),
        ));
    };
    let in_tmp = TempFile::new("conv_in", in_ext);
    let out_tmp = TempFile::new("conv_out", out_ext);
    std::fs::write(&in_tmp.0, input_bytes)?;

    let in_str = in_tmp.0.to_string_lossy().into_owned();
    let out_str = out_tmp.0.to_string_lossy().into_owned();
    let mut args = vec!["-hide_banner", "-loglevel", "error"];
    args.extend_from_slice(input_args);
    args.extend(["-i", &in_str]);
    args.extend_from_slice(output_args);
    args.push(&out_str);
    args.push("-y");

    let out = Command::new(ffmpeg).args(&args).output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(BotError::PluginExec(format!("ffmpeg gagal: {}", err.trim())));
    }
    let result = std::fs::read(&out_tmp.0)?;
    if result.is_empty() {
        return Err(BotError::PluginExec("hasil konversi kosong".to_owned()));
    }
    Ok(result)
}

pub(crate) fn run_ffmpeg_convert(
    input_bytes: &[u8],
    in_ext: &str,
    out_ext: &str,
    extra_args: &[&str],
) -> BotResult<Vec<u8>> {
    run_ffmpeg_io(input_bytes, in_ext, out_ext, &[], extra_args)
}

pub(crate) fn sticker_message_from_upload(
    upload: UploadResponse,
    is_animated: bool,
    quote_ctx: Option<Box<wa::ContextInfo>>,
) -> wa::Message {
    let mut proto = wa::Message::default();
    proto.sticker_message = waproto::protobuf::MessageField::some({
        let mut s = wa::message::StickerMessage::default();
        s.url = Some(upload.url);
        s.direct_path = Some(upload.direct_path);
        s.media_key = Some(upload.media_key.to_vec());
        s.file_sha256 = Some(upload.file_sha256.to_vec());
        s.file_enc_sha256 = Some(upload.file_enc_sha256.to_vec());
        s.file_length = Some(upload.file_length);
        s.media_key_timestamp = Some(upload.media_key_timestamp);
        s.mimetype = Some("image/webp".to_owned());
        s.is_animated = Some(is_animated);
        s.context_info = quote_ctx
            .map(|ci| waproto::protobuf::MessageField::some(*ci))
            .unwrap_or_default();
        s
    });
    proto
}

pub(crate) async fn send_doc(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    bytes: Vec<u8>,
    filename: &str,
    mime: &str,
    caption: Option<&str>,
) -> BotResult<()> {
    let up = msg_ctx
        .client
        .upload(bytes, MediaType::Document, UploadOptions::default())
        .await
        .map_err(|e| BotError::WhatsApp(format!("unggah dokumen gagal: {e}")))?;
    let mut opts = DocumentOptions::default()
        .with_file_name(filename)
        .with_mimetype(mime)
        .with_context_info(Box::new(msg_ctx.build_quote_context()));
    if let Some(c) = caption {
        opts = opts.with_caption(c);
    }
    send_checked(
        msg_ctx,
        throttle,
        ban,
        &msg_ctx.info.source.chat,
        document_message(up, opts),
    )
    .await?;
    Ok(())
}

fn upload_to_public_host(bytes: &[u8], filename: &str) -> BotResult<String> {
    if let Ok((st, body)) = post_multipart(
        "https://catbox.moe/user/api.php",
        &[
            ("reqtype", MultipartValue::Text("fileupload")),
            (
                "fileToUpload",
                MultipartValue::File {
                    filename,
                    mime: "application/octet-stream",
                    bytes,
                },
            ),
        ],
        &[],
        1024 * 64,
    ) && st < 400
    {
        let u = String::from_utf8_lossy(&body).trim().to_owned();
        if u.starts_with("http") {
            return Ok(u);
        }
    }

    if let Ok((st, body)) = post_multipart(
        "https://tmpfiles.org/api/v1/upload",
        &[(
            "file",
            MultipartValue::File {
                filename,
                mime: "application/octet-stream",
                bytes,
            },
        )],
        &[],
        1024 * 128,
    ) && st < 400
        && let Ok(v) = serde_json::from_slice::<Value>(&body)
        && let Some(u) = v["data"]["url"].as_str()
    {
        return Ok(u.replace("tmpfiles.org/", "tmpfiles.org/dl/"));
    }

    if let Ok((st, body)) = post_multipart(
        "https://qu.ax/upload.php",
        &[(
            "files[]",
            MultipartValue::File {
                filename,
                mime: "application/octet-stream",
                bytes,
            },
        )],
        &[],
        1024 * 128,
    ) && st < 400
        && let Ok(v) = serde_json::from_slice::<Value>(&body)
        && let Some(u) = v["files"][0]["url"].as_str()
    {
        return Ok(u.to_owned());
    }

    Err(BotError::PluginExec(
        "semua file host sementara menolak unggahan".to_owned(),
    ))
}

fn gotenberg_url_to_pdf(url: &str) -> BotResult<Vec<u8>> {
    let (st, body) = post_multipart(
        GOTENBERG_URL_TO_PDF,
        &[("url", MultipartValue::Text(url))],
        &[],
        MAX_MEDIA_BYTES,
    )?;
    if st >= 400 || !body.starts_with(b"%PDF") {
        return Err(BotError::PluginExec(format!("Gotenberg Chromium HTTP {st}")));
    }
    Ok(body)
}

fn gotenberg_file_to_pdf(bytes: &[u8], filename: &str) -> BotResult<Vec<u8>> {
    let (st, body) = post_multipart(
        GOTENBERG_CONVERT_URL,
        &[(
            "files",
            MultipartValue::File {
                filename,
                mime: "application/octet-stream",
                bytes,
            },
        )],
        &[],
        MAX_MEDIA_BYTES,
    )?;
    if st >= 400 || !body.starts_with(b"%PDF") {
        return Err(BotError::PluginExec(format!(
            "Gotenberg LibreOffice HTTP {st}"
        )));
    }
    Ok(body)
}

fn build_photo_effect_filter(req: &ConvertRequest) -> Option<(String, String)> {
    match req.target.as_str() {
        "blur" => {
            let lvl = req.level.unwrap_or(15).clamp(1, 100);
            let sigma = (f64::from(lvl) * 0.6).max(0.5);
            Some((
                format!("gblur=sigma={sigma:.2}"),
                format!("♯ *EFEK BLUR*\n> *Level:* {lvl}/100"),
            ))
        }
        "pixel" | "8bit" => {
            let eight_bit = req.target == "8bit" || req.arg_text.to_ascii_lowercase().contains("8bit");
            let lvl = req.level.unwrap_or(18).clamp(2, 100);
            // Downscale then nearest-neighbor scale back up to original size cleanly via iw/ih expressions
            let factor = (f64::from(lvl) / 3.0).clamp(2.0, 32.0);
            let filter = if eight_bit {
                format!(
                    "scale=max(2\\,iw/{factor:.1}):max(2\\,ih/{factor:.1}):flags=neighbor,\
                     scale=iw*{factor:.1}:ih*{factor:.1}:flags=neighbor,\
                     eq=saturation=1.25:contrast=1.15"
                )
            } else {
                format!(
                    "scale=max(2\\,iw/{factor:.1}):max(2\\,ih/{factor:.1}):flags=neighbor,\
                     scale=iw*{factor:.1}:ih*{factor:.1}:flags=neighbor"
                )
            };
            let label = if eight_bit { "PIXEL 8-BIT" } else { "PIXELATE" };
            Some((filter, format!("♯ *EFEK {label}*\n> *Level:* {lvl}/100")))
        }
        "sketsa" => {
            let colored = req.arg_text.to_ascii_lowercase().contains("warna")
                || req.arg_text.to_ascii_lowercase().contains("color");
            let filter = if colored {
                "edgedetect=low=0.08:high=0.25:mode=colormix,eq=brightness=0.12:contrast=1.3"
                    .to_owned()
            } else {
                "format=gray,edgedetect=low=0.1:high=0.3:mode=wires,negate,eq=contrast=1.25"
                    .to_owned()
            };
            let mode = if colored { "Warna" } else { "Pensil" };
            Some((filter, format!("♯ *EFEK SKETSA*\n> *Mode:* {mode}")))
        }
        "gray" => Some((
            "format=gray".to_owned(),
            "♯ *EFEK GRAYSCALE*".to_owned(),
        )),
        "invert" => Some((
            "negate".to_owned(),
            "♯ *EFEK INVERT WARNA*".to_owned(),
        )),
        "mirror" => Some((
            "hflip".to_owned(),
            "♯ *EFEK MIRROR*".to_owned(),
        )),
        "rotate" => {
            let deg = req.level.unwrap_or(90);
            let vf = match deg {
                180 => "transpose=1,transpose=1",
                270 => "transpose=2",
                _ => "transpose=1",
            };
            Some((vf.to_owned(), format!("♯ *ROTATE {deg}°*")))
        }
        _ => None,
    }
}

pub async fn convert_and_send(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    raw_spec: &str,
) -> BotResult<()> {
    let req = parse_convert_spec(raw_spec);
    let chat_jid = &msg_ctx.info.source.chat;
    let quote_ctx = Some(Box::new(msg_ctx.build_quote_context()));

    if req.target == "quota" {
        let report = tokio::task::spawn_blocking(convertio::get_quota_summary)
            .await
            .map_err(|e| BotError::PluginExec(format!("worker quota gagal: {e}")))??;
        send_checked(
            msg_ctx,
            throttle,
            ban,
            chat_jid,
            wa::Message::text_with_context(&report, msg_ctx.build_quote_context()),
        )
        .await?;
        return Ok(());
    }

    // Collage / merge from a quoted album
    if req.target == "collage" {
        let parent_id = crate::sticker_pack::quoted_album_parent_id(msg_ctx).ok_or_else(|| {
            BotError::PluginExec("reply pesan album foto untuk menggabungkan collage".to_owned())
        })?;
        let chat_str = chat_jid.to_string();
        let children = crate::sticker_pack::lookup_album_children(&chat_str, &parent_id)
            .ok_or_else(|| {
                BotError::PluginExec(
                    "isi album tidak ada di cache bot (kirim ulang album lalu reply collage)".to_owned(),
                )
            })?;
        let mut images = Vec::new();
        for (idx, msg) in children.iter().take(16).enumerate() {
            if let Ok(m) = crate::sticker_pack::download_album_media(msg_ctx, msg, idx).await
                && m.kind == SourceKind::Image
            {
                let ext = m.ext();
                images.push((m.bytes, if ext.is_empty() { "jpg".to_owned() } else { ext }));
            }
        }
        let count = images.len();
        let out = tokio::task::spawn_blocking(move || crate::img_fx::collage_images(&images))
            .await
            .map_err(|e| BotError::PluginExec(format!("worker collage gagal: {e}")))??;
        let cap = format!("♯ *COLLAGE*\n> *Jumlah:* {count} foto");
        if req.as_doc {
            return send_doc(msg_ctx, throttle, ban, out, "collage.jpg", "image/jpeg", Some(&cap)).await;
        }
        let up = msg_ctx
            .client
            .upload(out, MediaType::Image, UploadOptions::default())
            .await
            .map_err(|e| BotError::WhatsApp(format!("unggah collage gagal: {e}")))?;
        let opts = ImageOptions::default()
            .with_mimetype("image/jpeg")
            .with_caption(cap)
            .with_context_info(Box::new(msg_ctx.build_quote_context()));
        send_checked(msg_ctx, throttle, ban, chat_jid, image_message(up, opts)).await?;
        return Ok(());
    }

    // URL -> PDF (.topdf https://example.com)
    if req.target == "pdf"
        && let Some(ref web_url) = req.url
    {
        let u = web_url.clone();
        let pdf = tokio::task::spawn_blocking(move || gotenberg_url_to_pdf(&u))
            .await
            .map_err(|e| BotError::PluginExec(format!("worker PDF URL gagal: {e}")))??;
        return send_doc(
            msg_ctx,
            throttle,
            ban,
            pdf,
            "webpage.pdf",
            "application/pdf",
            Some("_Konversi halaman web ke PDF berhasil (webpage.pdf)_"),
        )
        .await;
    }

    // Download quoted/attached media; if missing and URL was provided, convert URL via Convertio directly
    let media_res = download_target_media(msg_ctx).await;
    let media = match media_res {
        Ok(m) => m,
        Err(e) => {
            let Some(url_str) = req.url else {
                return Err(e);
            };
            let fmt = if req.target == "vn" {
                "ogg".to_owned()
            } else {
                req.target
            };
            let (out_bytes, out_name) = tokio::task::spawn_blocking(move || {
                convertio::convert_input(None, Some(&url_str), "remote_file", &fmt)
            })
            .await
            .map_err(|e| BotError::PluginExec(format!("worker Convertio URL gagal: {e}")))??;
            let kb = (out_bytes.len() as f64) / 1024.0;
            return send_doc(
                msg_ctx,
                throttle,
                ban,
                out_bytes,
                &out_name,
                "application/octet-stream",
                Some(&format!(
                    "♯ *KONVERSI BERHASIL*\n> *Berkas:* _{out_name}_\n> *Ukuran:* {kb:.1} KB\n> *Engine:* Convertio"
                )),
            )
            .await;
        }
    };

    let in_ext = media
        .filename
        .rsplit_once('.')
        .map_or("bin", |(_, e)| e)
        .to_owned();

    // Extended Photo Effects & Shapes (duotone, vintage, vignette, noise, glitch, halftone, cartoon, oilpaint, tiltshift, colorsplash, coloring, circle, rounded, border)
    if let Some((vf, caption, needs_png)) =
        crate::img_fx::extended_effect_filter(&req.target, req.level, &req.arg_text)
    {
        if !media.is_image_like() {
            return Err(BotError::PluginExec(
                "efek foto hanya mendukung gambar atau stiker statis".to_owned(),
            ));
        }
        let target_tag = req.target.clone();
        let out_ext = if needs_png { "png" } else { "jpg" };
        let mime = if needs_png { "image/png" } else { "image/jpeg" };
        let bytes = tokio::task::spawn_blocking(move || {
            let args: Vec<&str> = if needs_png {
                vec!["-frames:v", "1", "-vf", &vf]
            } else {
                vec!["-frames:v", "1", "-vf", &vf, "-q:v", "2"]
            };
            run_ffmpeg_convert(&media.bytes, &in_ext, out_ext, &args)
        })
        .await
        .map_err(|e| BotError::PluginExec(format!("worker efek gagal: {e}")))??;

        if req.as_doc || needs_png {
            return send_doc(
                msg_ctx,
                throttle,
                ban,
                bytes,
                &format!("{target_tag}.{out_ext}"),
                mime,
                Some(&caption),
            )
            .await;
        }
        let up = msg_ctx
            .client
            .upload(bytes, MediaType::Image, UploadOptions::default())
            .await
            .map_err(|e| BotError::WhatsApp(format!("unggah hasil efek gagal: {e}")))?;
        let opts = ImageOptions::default()
            .with_mimetype(mime)
            .with_caption(caption)
            .with_context_info(Box::new(msg_ctx.build_quote_context()));
        send_checked(msg_ctx, throttle, ban, chat_jid, image_message(up, opts)).await?;
        return Ok(());
    }

    // Photo Effects (-blur, -pixel, -8bit, -sketsa, -gray, -invert, -mirror, -rotate)
    if let Some((vf, caption)) = build_photo_effect_filter(&req) {
        if !media.is_image_like() {
            return Err(BotError::PluginExec(
                "efek foto hanya mendukung gambar atau stiker statis".to_owned(),
            ));
        }
        let target_tag = req.target.clone();
        let bytes = tokio::task::spawn_blocking(move || {
            run_ffmpeg_convert(&media.bytes, &in_ext, "jpg", &["-frames:v", "1", "-vf", &vf, "-q:v", "2"])
        })
        .await
        .map_err(|e| BotError::PluginExec(format!("worker efek foto gagal: {e}")))??;

        if req.as_doc {
            return send_doc(
                msg_ctx,
                throttle,
                ban,
                bytes,
                &format!("{target_tag}.jpg"),
                "image/jpeg",
                Some(&caption),
            )
            .await;
        }
        let up = msg_ctx
            .client
            .upload(bytes, MediaType::Image, UploadOptions::default())
            .await
            .map_err(|e| BotError::WhatsApp(format!("unggah hasil efek gagal: {e}")))?;
        let opts = ImageOptions::default()
            .with_mimetype("image/jpeg")
            .with_caption(caption)
            .with_context_info(Box::new(msg_ctx.build_quote_context()));
        send_checked(msg_ctx, throttle, ban, chat_jid, image_message(up, opts)).await?;
        return Ok(());
    }

    let is_img = media.is_image_like();
    let is_vid = media.is_video_like();
    let is_aud = media.is_audio_like();

    match req.target.as_str() {
        "compress" if is_img || is_vid => {
            let orig_kb = (media.bytes.len() as f64) / 1024.0;
            if is_vid {
                let bytes = tokio::task::spawn_blocking(move || {
                    run_ffmpeg_convert(
                        &media.bytes,
                        &in_ext,
                        "mp4",
                        &[
                            "-vf",
                            "scale=min(iw\\,720):trunc(ow/a/2)*2",
                            "-c:v",
                            "libx264",
                            "-crf",
                            "30",
                            "-preset",
                            "veryfast",
                            "-pix_fmt",
                            "yuv420p",
                            "-c:a",
                            "aac",
                            "-b:a",
                            "96k",
                            "-movflags",
                            "+faststart",
                        ],
                    )
                })
                .await
                .map_err(|e| BotError::PluginExec(format!("worker kompres video gagal: {e}")))??;
                let new_kb = (bytes.len() as f64) / 1024.0;
                let cap = format!("♯ *KOMPRES VIDEO*\n> *Ukuran:* {orig_kb:.1} KB ➔ {new_kb:.1} KB");
                let up = msg_ctx
                    .client
                    .upload(bytes, MediaType::Video, UploadOptions::default())
                    .await
                    .map_err(|e| BotError::WhatsApp(format!("unggah video gagal: {e}")))?;
                let opts = VideoOptions::default()
                    .with_mimetype("video/mp4")
                    .with_caption(cap)
                    .with_context_info(Box::new(msg_ctx.build_quote_context()));
                send_checked(msg_ctx, throttle, ban, chat_jid, video_message(up, opts)).await?;
                Ok(())
            } else {
                let target_opt = crate::img_fx::parse_target_bytes(&req.tail_args);
                let (bytes, cap) = if let Some(target_b) = target_opt {
                    let (out, q) = tokio::task::spawn_blocking(move || {
                        crate::img_fx::compress_to_target(&media.bytes, &in_ext, target_b)
                    })
                    .await
                    .map_err(|e| BotError::PluginExec(format!("worker kompres gagal: {e}")))??;
                    let new_kb = (out.len() as f64) / 1024.0;
                    let tgt_kb = (target_b as f64) / 1024.0;
                    let c = format!(
                        "♯ *KOMPRES TARGET*\n> *Ukuran:* {orig_kb:.1} KB ➔ {new_kb:.1} KB\n> *Target:* ≤ {tgt_kb:.0} KB (q={q})"
                    );
                    (out, c)
                } else {
                    let out = tokio::task::spawn_blocking(move || {
                        run_ffmpeg_convert(&media.bytes, &in_ext, "jpg", &["-frames:v", "1", "-q:v", "9"])
                    })
                    .await
                    .map_err(|e| BotError::PluginExec(format!("worker kompres gambar gagal: {e}")))??;
                    let new_kb = (out.len() as f64) / 1024.0;
                    let c = format!("♯ *KOMPRES FOTO*\n> *Ukuran:* {orig_kb:.1} KB ➔ {new_kb:.1} KB");
                    (out, c)
                };
                if req.as_doc {
                    return send_doc(msg_ctx, throttle, ban, bytes, "compressed.jpg", "image/jpeg", Some(&cap)).await;
                }
                let up = msg_ctx
                    .client
                    .upload(bytes, MediaType::Image, UploadOptions::default())
                    .await
                    .map_err(|e| BotError::WhatsApp(format!("unggah foto gagal: {e}")))?;
                let opts = ImageOptions::default()
                    .with_mimetype("image/jpeg")
                    .with_caption(cap)
                    .with_context_info(Box::new(msg_ctx.build_quote_context()));
                send_checked(msg_ctx, throttle, ban, chat_jid, image_message(up, opts)).await?;
                Ok(())
            }
        }
        "mute" if is_vid => {
            let bytes = tokio::task::spawn_blocking(move || {
                run_ffmpeg_convert(
                    &media.bytes,
                    &in_ext,
                    "mp4",
                    &["-an", "-c:v", "copy", "-movflags", "+faststart"],
                )
            })
            .await
            .map_err(|e| BotError::PluginExec(format!("worker mute gagal: {e}")))??;
            let up = msg_ctx
                .client
                .upload(bytes, MediaType::Video, UploadOptions::default())
                .await
                .map_err(|e| BotError::WhatsApp(format!("unggah video mute gagal: {e}")))?;
            let opts = VideoOptions::default()
                .with_mimetype("video/mp4")
                .with_caption("♯ *AUDIO DIHAPUS (MUTE)*")
                .with_context_info(Box::new(msg_ctx.build_quote_context()));
            send_checked(msg_ctx, throttle, ban, chat_jid, video_message(up, opts)).await?;
            Ok(())
        }
        "trim" if is_vid || is_aud => {
            let parts: Vec<String> = req
                .tail_args
                .split_whitespace()
                .map(str::to_owned)
                .collect();
            let valid_ts = |s: &str| {
                !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || matches!(b, b':' | b'.'))
            };
            let start = parts.first().filter(|s| valid_ts(s)).cloned().ok_or_else(|| {
                BotError::PluginExec(
                    "masukkan waktu awal/akhir, contoh: _.conv -trim 00:05 00:20_".to_owned(),
                )
            })?;
            let end = parts.get(1).filter(|s| valid_ts(s)).cloned();

            if is_vid {
                let bytes = tokio::task::spawn_blocking(move || {
                    let mut extra = vec!["-ss", start.as_str()];
                    if let Some(ref e) = end {
                        extra.extend(["-to", e.as_str()]);
                    }
                    extra.extend(["-c", "copy", "-movflags", "+faststart"]);
                    run_ffmpeg_convert(&media.bytes, &in_ext, "mp4", &extra)
                })
                .await
                .map_err(|e| BotError::PluginExec(format!("worker trim video gagal: {e}")))??;
                let up = msg_ctx
                    .client
                    .upload(bytes, MediaType::Video, UploadOptions::default())
                    .await
                    .map_err(|e| BotError::WhatsApp(format!("unggah video trim gagal: {e}")))?;
                let opts = VideoOptions::default()
                    .with_mimetype("video/mp4")
                    .with_context_info(Box::new(msg_ctx.build_quote_context()));
                send_checked(msg_ctx, throttle, ban, chat_jid, video_message(up, opts)).await?;
            } else {
                let bytes = tokio::task::spawn_blocking(move || {
                    let mut extra = vec!["-ss", start.as_str()];
                    if let Some(ref e) = end {
                        extra.extend(["-to", e.as_str()]);
                    }
                    extra.extend(["-vn", "-c:a", "libmp3lame", "-b:a", "192k"]);
                    run_ffmpeg_convert(&media.bytes, &in_ext, "mp3", &extra)
                })
                .await
                .map_err(|e| BotError::PluginExec(format!("worker trim audio gagal: {e}")))??;
                let up = msg_ctx
                    .client
                    .upload(bytes, MediaType::Audio, UploadOptions::default())
                    .await
                    .map_err(|e| BotError::WhatsApp(format!("unggah audio trim gagal: {e}")))?;
                let opts = AudioOptions::default()
                    .with_mimetype("audio/mpeg")
                    .with_ptt(false)
                    .with_context_info(Box::new(msg_ctx.build_quote_context()));
                send_checked(msg_ctx, throttle, ban, chat_jid, audio_message(up, opts)).await?;
            }
            Ok(())
        }
        "bass" | "slow" | "nightcore" | "reverse" if is_aud || is_vid => {
            let af = match req.target.as_str() {
                "bass" => {
                    let gain = req.level.unwrap_or(10).clamp(4, 18);
                    format!("equalizer=f=60:width_type=h:width=50:g={gain}")
                }
                "slow" => "asetrate=44100*0.84,aresample=44100,aecho=0.8:0.88:60:0.35".to_owned(),
                "nightcore" => "asetrate=44100*1.25,aresample=44100".to_owned(),
                _ => "areverse".to_owned(),
            };
            if is_vid && req.target == "reverse" {
                let bytes = tokio::task::spawn_blocking(move || {
                    run_ffmpeg_convert(
                        &media.bytes,
                        &in_ext,
                        "mp4",
                        &[
                            "-vf",
                            "reverse",
                            "-af",
                            "areverse",
                            "-c:v",
                            "libx264",
                            "-pix_fmt",
                            "yuv420p",
                            "-movflags",
                            "+faststart",
                        ],
                    )
                })
                .await
                .map_err(|e| BotError::PluginExec(format!("worker reverse gagal: {e}")))??;
                let up = msg_ctx
                    .client
                    .upload(bytes, MediaType::Video, UploadOptions::default())
                    .await
                    .map_err(|e| BotError::WhatsApp(format!("unggah video gagal: {e}")))?;
                let opts = VideoOptions::default()
                    .with_mimetype("video/mp4")
                    .with_context_info(Box::new(msg_ctx.build_quote_context()));
                send_checked(msg_ctx, throttle, ban, chat_jid, video_message(up, opts)).await?;
            } else {
                let bytes = tokio::task::spawn_blocking(move || {
                    run_ffmpeg_convert(
                        &media.bytes,
                        &in_ext,
                        "mp3",
                        &["-vn", "-af", &af, "-c:a", "libmp3lame", "-b:a", "192k"],
                    )
                })
                .await
                .map_err(|e| BotError::PluginExec(format!("worker efek audio gagal: {e}")))??;
                let up = msg_ctx
                    .client
                    .upload(bytes, MediaType::Audio, UploadOptions::default())
                    .await
                    .map_err(|e| BotError::WhatsApp(format!("unggah audio gagal: {e}")))?;
                let opts = AudioOptions::default()
                    .with_mimetype("audio/mpeg")
                    .with_ptt(false)
                    .with_context_info(Box::new(msg_ctx.build_quote_context()));
                send_checked(msg_ctx, throttle, ban, chat_jid, audio_message(up, opts)).await?;
            }
            Ok(())
        }
        "tourl" => {
            let fname = media.filename.clone();
            let link = tokio::task::spawn_blocking(move || upload_to_public_host(&media.bytes, &fname))
                .await
                .map_err(|e| BotError::PluginExec(format!("worker upload gagal: {e}")))??;
            send_checked(
                msg_ctx,
                throttle,
                ban,
                chat_jid,
                wa::Message::text_with_context(
                    &cel_core::messages::ok(&format!("Tautan media siap:\n{link}")),
                    msg_ctx.build_quote_context(),
                ),
            )
            .await?;
            Ok(())
        }
        "txt" => {
            let txt = String::from_utf8_lossy(&media.bytes);
            let out = format!("♯ *ISI DOKUMEN ({})*\n\n{}", media.filename, txt.trim());
            for chunk in out.chars().collect::<Vec<_>>().chunks(3900) {
                let s: String = chunk.iter().collect();
                send_checked(
                    msg_ctx,
                    throttle,
                    ban,
                    chat_jid,
                    wa::Message::text_with_context(&s, msg_ctx.build_quote_context()),
                )
                .await?;
            }
            Ok(())
        }
        "fotolive" => {
            if !is_vid {
                return Err(BotError::PluginExec(
                    "Live Photo membutuhkan video pendek sebagai input".to_owned(),
                ));
            }
            let vid_bytes = media.bytes;
            let thumb_bytes = tokio::task::spawn_blocking({
                let vb = vid_bytes.clone();
                move || run_ffmpeg_convert(&vb, &in_ext, "jpg", &["-vframes", "1", "-q:v", "2"])
            })
            .await
            .map_err(|e| BotError::PluginExec(format!("worker thumbnail fotolive gagal: {e}")))??;

            let up_img = msg_ctx
                .client
                .upload(thumb_bytes, MediaType::Image, UploadOptions::default())
                .await
                .map_err(|e| BotError::WhatsApp(format!("unggah foto Live Photo gagal: {e}")))?;
            let up_vid = msg_ctx
                .client
                .upload(vid_bytes, MediaType::Video, UploadOptions::default())
                .await
                .map_err(|e| BotError::WhatsApp(format!("unggah video Live Photo gagal: {e}")))?;

            let mut parent_ci = msg_ctx.build_quote_context();
            parent_ci.paired_media_type =
                Some(wa::context_info::PairedMediaType::MOTION_PHOTO_PARENT);
            parent_ci.status_source_type = Some(wa::context_info::StatusSourceType::IMAGE);
            let parent_msg = image_message(
                up_img,
                ImageOptions::default().with_context_info(Box::new(parent_ci)),
            );
            let parent_res = send_checked(msg_ctx, throttle, ban, chat_jid, parent_msg).await?;

            let mut parent_key = wa::MessageKey::default();
            parent_key.remote_jid = Some(chat_jid.to_string());
            parent_key.from_me = Some(true);
            parent_key.id = Some(parent_res.message_id.to_string());
            if msg_ctx.info.source.is_group
                && let Some(own) = msg_ctx.client.pn()
            {
                parent_key.participant = Some(own.to_string());
            }

            let mut child_ci = wa::ContextInfo::default();
            child_ci.paired_media_type =
                Some(wa::context_info::PairedMediaType::MOTION_PHOTO_CHILD);
            child_ci.status_source_type = Some(wa::context_info::StatusSourceType::IMAGE);

            let mut child_msg = video_message(
                up_vid,
                VideoOptions::default()
                    .with_mimetype("video/mp4")
                    .with_context_info(Box::new(child_ci)),
            );
            child_msg.message_context_info = waproto::protobuf::MessageField::some({
                let mut mci = wa::MessageContextInfo::default();
                let mut assoc = wa::MessageAssociation::default();
                assoc.association_type = Some(wa::message_association::AssociationType::MOTION_PHOTO);
                assoc.parent_message_key = waproto::protobuf::MessageField::some(parent_key);
                mci.message_association = waproto::protobuf::MessageField::some(assoc);
                mci
            });
            send_checked(msg_ctx, throttle, ban, chat_jid, child_msg).await?;
            Ok(())
        }
        "pdf" => {
            let fname = media.filename.clone();
            let (pdf_bytes, engine) = tokio::task::spawn_blocking(move || {
                if let Ok(pdf) = gotenberg_file_to_pdf(&media.bytes, &fname) {
                    Ok::<_, BotError>((pdf, "Gotenberg LibreOffice"))
                } else {
                    let (pdf, _) =
                        convertio::convert_input(Some(&media.bytes), None, &fname, "pdf")?;
                    Ok((pdf, "Convertio"))
                }
            })
            .await
            .map_err(|e| BotError::PluginExec(format!("worker PDF gagal: {e}")))??;

            let stem = media.filename.rsplit_once('.').map_or(media.filename.as_str(), |(s, _)| s);
            let out_name = format!("{stem}.pdf");
            send_doc(
                msg_ctx,
                throttle,
                ban,
                pdf_bytes,
                &out_name,
                "application/pdf",
                Some(&format!("_Konversi ke PDF berhasil ({out_name}) via {engine}_")),
            )
            .await
        }
        "resize" if is_img => {
            let (w, h, label) = crate::img_fx::parse_resize_spec(&req.tail_args).ok_or_else(|| {
                BotError::PluginExec(
                    "format/preset tidak dikenali. Contoh: _resize 1080x1080_, _resize pasfoto3x4_, _resize wadp_, _resize igstory_, _resize ytthumb_, _resize uspassport_, _resize schengen_"
                        .to_owned(),
                )
            })?;
            let bytes = tokio::task::spawn_blocking(move || {
                crate::img_fx::resize_with_crop(&media.bytes, &in_ext, w, h)
            })
            .await
            .map_err(|e| BotError::PluginExec(format!("worker resize gagal: {e}")))??;
            let cap = format!("♯ *RESIZE / PRESET*\n> *Preset:* {label}\n> *Dimensi:* _{w}x{h}_");
            if req.as_doc {
                return send_doc(msg_ctx, throttle, ban, bytes, "resized.jpg", "image/jpeg", Some(&cap)).await;
            }
            let up = msg_ctx
                .client
                .upload(bytes, MediaType::Image, UploadOptions::default())
                .await
                .map_err(|e| BotError::WhatsApp(format!("unggah resize gagal: {e}")))?;
            let opts = ImageOptions::default()
                .with_mimetype("image/jpeg")
                .with_caption(cap)
                .with_context_info(Box::new(msg_ctx.build_quote_context()));
            send_checked(msg_ctx, throttle, ban, chat_jid, image_message(up, opts)).await?;
            Ok(())
        }
        "split" if is_img => {
            let (cols, rows) = crate::img_fx::parse_grid_spec(&req.tail_args, (3, 3));
            let tiles = tokio::task::spawn_blocking(move || {
                crate::img_fx::split_image_grid(&media.bytes, &in_ext, cols, rows)
            })
            .await
            .map_err(|e| BotError::PluginExec(format!("worker split gagal: {e}")))??;
            crate::img_tools::send_image_list_as_album(
                msg_ctx,
                throttle,
                ban,
                "Image Split",
                format!("Grid {cols}x{rows} ({} potongan)", tiles.len()),
                tiles,
                "image/jpeg",
            )
            .await
        }
        "ascii" if is_img => {
            let width = req.level.unwrap_or(44);
            let art = tokio::task::spawn_blocking(move || {
                crate::img_fx::image_to_ascii(&media.bytes, &in_ext, width)
            })
            .await
            .map_err(|e| BotError::PluginExec(format!("worker ascii gagal: {e}")))??;
            let body = format!("```\n{art}```");
            send_checked(
                msg_ctx,
                throttle,
                ban,
                chat_jid,
                wa::Message::text_with_context(&body, msg_ctx.build_quote_context()),
            )
            .await?;
            Ok(())
        }
        "palette" if is_img => {
            let count = req.level.unwrap_or(5) as usize;
            let (colors, png) = tokio::task::spawn_blocking(move || {
                crate::img_fx::extract_color_palette(&media.bytes, &in_ext, count)
            })
            .await
            .map_err(|e| BotError::PluginExec(format!("worker palette gagal: {e}")))??;
            let hex_list: Vec<String> = colors
                .iter()
                .map(|c| format!("_#{:02X}{:02X}{:02X}_ (rgb {},{},{})", c[0], c[1], c[2], c[0], c[1], c[2]))
                .collect();
            let cap = format!("♯ *COLOR PALETTE*\n{}", hex_list.iter().map(|l| format!("> • {l}")).collect::<Vec<_>>().join("\n"));
            let up = msg_ctx
                .client
                .upload(png, MediaType::Image, UploadOptions::default())
                .await
                .map_err(|e| BotError::WhatsApp(format!("unggah palette gagal: {e}")))?;
            let opts = ImageOptions::default()
                .with_mimetype("image/png")
                .with_caption(cap)
                .with_context_info(Box::new(msg_ctx.build_quote_context()));
            send_checked(msg_ctx, throttle, ban, chat_jid, image_message(up, opts)).await?;
            Ok(())
        }
        "stego" if is_img => {
            let mut parts = req.tail_args.splitn(2, char::is_whitespace);
            let sub = parts.next().unwrap_or("").to_ascii_lowercase();
            let payload = parts.next().unwrap_or("").trim().to_owned();
            if sub == "decode" || sub == "read" || sub == "cek" || req.tail_args.is_empty() {
                let text = tokio::task::spawn_blocking(move || {
                    crate::img_fx::stego_decode_png(&media.bytes, &in_ext)
                })
                .await
                .map_err(|e| BotError::PluginExec(format!("worker stego gagal: {e}")))??;
                let body = format!("♯ *STEGANOGRAPHY DECODE*\n\n{text}");
                send_checked(
                    msg_ctx,
                    throttle,
                    ban,
                    chat_jid,
                    wa::Message::text_with_context(&body, msg_ctx.build_quote_context()),
                )
                .await?;
                Ok(())
            } else {
                let secret = if sub == "encode" || sub == "hide" {
                    payload
                } else {
                    req.tail_args.clone()
                };
                if secret.is_empty() {
                    return Err(BotError::PluginExec(
                        "tulis teks rahasia: _convert stego encode <teks>_".to_owned(),
                    ));
                }
                let png = tokio::task::spawn_blocking(move || {
                    crate::img_fx::stego_encode_png(&media.bytes, &in_ext, &secret)
                })
                .await
                .map_err(|e| BotError::PluginExec(format!("worker stego gagal: {e}")))??;
                send_doc(
                    msg_ctx,
                    throttle,
                    ban,
                    png,
                    "stego.png",
                    "image/png",
                    Some("♯ *STEGANOGRAPHY ENCODE*\n> Kirim sebagai *dokumen* PNG (jangan foto biasa) agar bit pesan tidak rusak kompresi WA."),
                )
                .await
            }
        }
        "pdfimg" | "pdfextract" => {
            let extract = req.target == "pdfextract";
            let pages = tokio::task::spawn_blocking(move || {
                crate::img_tools::pdf_to_images(&media.bytes, extract)
            })
            .await
            .map_err(|e| BotError::PluginExec(format!("worker PDF image gagal: {e}")))??;
            crate::img_tools::send_image_list_as_album(
                msg_ctx,
                throttle,
                ban,
                "PDF to Image",
                format!("{} gambar dari PDF", pages.len()),
                pages,
                "image/png",
            )
            .await
        }
        t if matches!(t, "avif" | "tiff" | "tif" | "ico")
            || (is_img && matches!(in_ext.as_str(), "heic" | "heif" | "svg" | "psd")) =>
        {
            let target = req.target.clone();
            let (out, name, mime) = tokio::task::spawn_blocking(move || {
                crate::img_tools::convert_special_format(&media.bytes, &in_ext, &target)
            })
            .await
            .map_err(|e| BotError::PluginExec(format!("worker format khusus gagal: {e}")))??;
            let kb = (out.len() as f64) / 1024.0;
            send_doc(
                msg_ctx,
                throttle,
                ban,
                out,
                name,
                mime,
                Some(&format!("♯ *KONVERSI BERHASIL*\n> *Berkas:* _{name}_ ({kb:.1} KB)")),
            )
            .await
        }
        "png" | "jpg" if is_img => {
            let ext = req.target.clone();
            let bytes = tokio::task::spawn_blocking(move || {
                let extra: &[&str] = if ext == "jpg" {
                    &["-frames:v", "1", "-q:v", "2"]
                } else {
                    &["-frames:v", "1"]
                };
                run_ffmpeg_convert(&media.bytes, &in_ext, &ext, extra)
            })
            .await
            .map_err(|e| BotError::PluginExec(format!("worker convert gagal: {e}")))??;

            let mime = if req.target == "png" { "image/png" } else { "image/jpeg" };
            if req.as_doc {
                return send_doc(
                    msg_ctx,
                    throttle,
                    ban,
                    bytes,
                    &format!("converted.{}", req.target),
                    mime,
                    None,
                )
                .await;
            }
            let up = msg_ctx
                .client
                .upload(bytes, MediaType::Image, UploadOptions::default())
                .await
                .map_err(|e| BotError::WhatsApp(format!("unggah gambar gagal: {e}")))?;
            let mut opts = ImageOptions::default().with_mimetype(mime);
            if let Some(ci) = quote_ctx {
                opts = opts.with_context_info(ci);
            }
            send_checked(msg_ctx, throttle, ban, chat_jid, image_message(up, opts)).await?;
            Ok(())
        }
        "webp" if is_img || is_vid => {
            let is_anim = is_vid || media.is_animated;
            let bytes = tokio::task::spawn_blocking(move || {
                if is_anim {
                    run_ffmpeg_convert(
                        &media.bytes,
                        &in_ext,
                        "webp",
                        &[
                            "-vf",
                            "scale=512:512:force_original_aspect_ratio=decrease,pad=512:512:(ow-iw)/2:(oh-ih)/2:color=0x00000000,fps=15",
                            "-loop",
                            "0",
                            "-c:v",
                            "libwebp",
                            "-t",
                            "8",
                        ],
                    )
                } else {
                    run_ffmpeg_convert(
                        &media.bytes,
                        &in_ext,
                        "webp",
                        &[
                            "-vf",
                            "scale=512:512:force_original_aspect_ratio=decrease,pad=512:512:(ow-iw)/2:(oh-ih)/2:color=0x00000000",
                            "-frames:v",
                            "1",
                            "-c:v",
                            "libwebp",
                        ],
                    )
                }
            })
            .await
            .map_err(|e| BotError::PluginExec(format!("worker stiker gagal: {e}")))??;

            let up = msg_ctx
                .client
                .upload(bytes, MediaType::Sticker, UploadOptions::default())
                .await
                .map_err(|e| BotError::WhatsApp(format!("unggah stiker gagal: {e}")))?;
            let msg = sticker_message_from_upload(up, is_anim, quote_ctx);
            send_checked(msg_ctx, throttle, ban, chat_jid, msg).await?;
            Ok(())
        }
        "mp3" if is_vid || is_aud => {
            let bytes = tokio::task::spawn_blocking(move || extract_mp3_from_bytes(&media.bytes, &in_ext))
                .await
                .map_err(|e| BotError::PluginExec(format!("worker MP3 gagal: {e}")))??;
            let up = msg_ctx
                .client
                .upload(bytes, MediaType::Audio, UploadOptions::default())
                .await
                .map_err(|e| BotError::WhatsApp(format!("unggah audio gagal: {e}")))?;
            let mut opts = AudioOptions::default().with_mimetype("audio/mpeg").with_ptt(false);
            if let Some(ci) = quote_ctx {
                opts = opts.with_context_info(ci);
            }
            send_checked(msg_ctx, throttle, ban, chat_jid, audio_message(up, opts)).await?;
            Ok(())
        }
        "wav" | "flac" | "aac" | "m4a" if is_vid || is_aud => {
            let fmt = req.target.clone();
            let bytes = tokio::task::spawn_blocking(move || {
                let extra: &[&str] = match fmt.as_str() {
                    "wav" => &["-vn", "-c:a", "pcm_s16le"],
                    "flac" => &["-vn", "-c:a", "flac"],
                    _ => &["-vn", "-c:a", "aac", "-b:a", "192k"],
                };
                run_ffmpeg_convert(&media.bytes, &in_ext, &fmt, extra)
            })
            .await
            .map_err(|e| BotError::PluginExec(format!("worker audio gagal: {e}")))??;
            let mime = match req.target.as_str() {
                "wav" => "audio/wav",
                "flac" => "audio/flac",
                _ => "audio/mp4",
            };
            send_doc(
                msg_ctx,
                throttle,
                ban,
                bytes,
                &format!("audio.{}", req.target),
                mime,
                None,
            )
            .await
        }
        "ogg" | "vn" if is_vid || is_aud => {
            let as_ptt = req.target == "vn";
            let bytes = tokio::task::spawn_blocking(move || {
                run_ffmpeg_convert(
                    &media.bytes,
                    &in_ext,
                    "ogg",
                    &["-vn", "-c:a", "libopus", "-b:a", "64k"],
                )
            })
            .await
            .map_err(|e| BotError::PluginExec(format!("worker OGG gagal: {e}")))??;
            let up = msg_ctx
                .client
                .upload(bytes, MediaType::Audio, UploadOptions::default())
                .await
                .map_err(|e| BotError::WhatsApp(format!("unggah OGG gagal: {e}")))?;
            let mut opts = AudioOptions::default()
                .with_mimetype("audio/ogg; codecs=opus")
                .with_ptt(as_ptt);
            if let Some(ci) = quote_ctx {
                opts = opts.with_context_info(ci);
            }
            send_checked(msg_ctx, throttle, ban, chat_jid, audio_message(up, opts)).await?;
            Ok(())
        }
        "mp4" | "gif" if is_vid || media.kind == SourceKind::Sticker => {
            let as_gif = req.target == "gif";
            let bytes = tokio::task::spawn_blocking(move || {
                let extra: &[&str] = if as_gif {
                    &[
                        "-vf",
                        "scale=480:trunc(ow/a/2)*2:flags=lanczos,fps=15",
                        "-c:v",
                        "libx264",
                        "-pix_fmt",
                        "yuv420p",
                        "-an",
                        "-movflags",
                        "+faststart",
                    ]
                } else {
                    &[
                        "-vf",
                        "scale=trunc(iw/2)*2:trunc(ih/2)*2",
                        "-c:v",
                        "libx264",
                        "-pix_fmt",
                        "yuv420p",
                        "-movflags",
                        "+faststart",
                    ]
                };
                run_ffmpeg_convert(&media.bytes, &in_ext, "mp4", extra)
            })
            .await
            .map_err(|e| BotError::PluginExec(format!("worker video gagal: {e}")))??;

            let up = msg_ctx
                .client
                .upload(bytes, MediaType::Video, UploadOptions::default())
                .await
                .map_err(|e| BotError::WhatsApp(format!("unggah video gagal: {e}")))?;
            let mut opts = VideoOptions::default()
                .with_mimetype("video/mp4")
                .with_gif_playback(as_gif);
            if let Some(ci) = quote_ctx {
                opts = opts.with_context_info(ci);
            }
            send_checked(msg_ctx, throttle, ban, chat_jid, video_message(up, opts)).await?;
            Ok(())
        }
        _ => {
            let fmt = req.target;
            let fname = media.filename.clone();
            let (out_bytes, out_name) = tokio::task::spawn_blocking(move || {
                convertio::convert_input(Some(&media.bytes), None, &fname, &fmt)
            })
            .await
            .map_err(|e| BotError::PluginExec(format!("worker Convertio gagal: {e}")))??;
            let kb = (out_bytes.len() as f64) / 1024.0;
            send_doc(
                msg_ctx,
                throttle,
                ban,
                out_bytes,
                &out_name,
                "application/octet-stream",
                Some(&format!(
                    "♯ *KONVERSI BERHASIL*\n> *Berkas:* _{out_name}_\n> *Ukuran:* {kb:.1} KB\n> *Engine:* Convertio"
                )),
            )
            .await
        }
    }
}

fn upscale_iloveimg(jpeg_or_img: &[u8], scale: u8) -> BotResult<Vec<u8>> {
    let html_res = get_text("https://www.iloveimg.com/upscale-image", &[])?;
    let cfg_json = extract_json_object_after(&html_res.body, "var ilovepdfConfig =")
        .ok_or_else(|| BotError::PluginExec("konfigurasi iLoveIMG tidak ditemukan".to_owned()))?;
    let cfg: Value = serde_json::from_str(cfg_json)?;
    let token = cfg["token"]
        .as_str()
        .ok_or_else(|| BotError::PluginExec("token iLoveIMG kosong".to_owned()))?;
    let task_id = cfg["taskId"]
        .as_str()
        .or_else(|| {
            let idx = html_res.body.find("ilovepdfConfig.taskId")?;
            let after = &html_res.body[idx..];
            let q1 = after.find('\'')?;
            let q2 = after[q1 + 1..].find('\'')?;
            Some(&after[q1 + 1..q1 + 1 + q2])
        })
        .ok_or_else(|| BotError::PluginExec("taskId iLoveIMG kosong".to_owned()))?;

    let mut csrf = String::new();
    if let Some(pos) = html_res.body.find("name=\"csrf-token\"") {
        let start = html_res.body[..pos].rfind('<').unwrap_or(pos);
        let end = html_res.body[start..]
            .find('>')
            .map_or(html_res.body.len(), |n| start + n);
        csrf = extract_attr(&html_res.body[start..=end], "content").unwrap_or_default();
    }
    let cookie = if csrf.is_empty() {
        String::new()
    } else {
        format!("_csrf={csrf}")
    };
    let auth = format!("Bearer {token}");

    let servers: Vec<&str> = cfg["servers"]
        .as_array()
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .filter(|v: &Vec<&str>| !v.is_empty())
        .unwrap_or_else(|| vec!["api1g", "api2g", "api8g", "api11g"]);

    let scale_str = scale.to_string();
    for server in servers.into_iter().take(3) {
        let mut hdrs = vec![
            ("Authorization", auth.as_str()),
            ("Origin", "https://www.iloveimg.com"),
        ];
        if !cookie.is_empty() {
            hdrs.push(("Cookie", cookie.as_str()));
        }

        let Ok((up_st, up_body)) = post_multipart(
            &format!("https://{server}.iloveimg.com/v1/upload"),
            &[
                ("name", MultipartValue::Text("hd.jpg")),
                ("chunk", MultipartValue::Text("0")),
                ("chunks", MultipartValue::Text("1")),
                ("task", MultipartValue::Text(task_id)),
                ("preview", MultipartValue::Text("1")),
                (
                    "file",
                    MultipartValue::File {
                        filename: "hd.jpg",
                        mime: "image/jpeg",
                        bytes: jpeg_or_img,
                    },
                ),
            ],
            &hdrs,
            1024 * 1024,
        ) else {
            continue;
        };
        if up_st >= 400 {
            continue;
        }
        let Ok(up_json) = serde_json::from_slice::<Value>(&up_body) else {
            continue;
        };
        let Some(srv_file) = up_json["server_filename"].as_str() else {
            continue;
        };

        let Ok((dl_st, out_bytes)) = post_multipart(
            &format!("https://{server}.iloveimg.com/v1/upscale"),
            &[
                ("task", MultipartValue::Text(task_id)),
                ("server_filename", MultipartValue::Text(srv_file)),
                ("scale", MultipartValue::Text(&scale_str)),
            ],
            &hdrs,
            MAX_MEDIA_BYTES,
        ) else {
            continue;
        };
        if dl_st < 400 && out_bytes.len() > 1024 {
            return Ok(out_bytes);
        }
    }

    Err(BotError::PluginExec("semua server iLoveIMG gagal".to_owned()))
}

fn upscale_lanczos_local(img_bytes: &[u8], in_ext: &str, scale: u8) -> BotResult<Vec<u8>> {
    let filter = format!("scale=iw*{scale}:ih*{scale}:flags=lanczos,unsharp=5:5:0.85:3:3:0.4");
    run_ffmpeg_convert(img_bytes, in_ext, "jpg", &["-vf", &filter, "-q:v", "2"])
}

pub async fn upscale_and_send(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    raw_scale: u8,
) -> BotResult<()> {
    let scale = if raw_scale >= 4 { 4 } else { 2 };
    let media = download_target_media(msg_ctx).await?;
    if !matches!(media.kind, SourceKind::Image | SourceKind::Sticker) {
        return Err(BotError::PluginExec(
            "target harus berupa gambar atau stiker statis".to_owned(),
        ));
    }

    let in_ext = media
        .filename
        .rsplit_once('.')
        .map_or("jpg", |(_, e)| e)
        .to_owned();
    let (out_bytes, engine_name) = tokio::task::spawn_blocking(move || {
        let normalized = if in_ext != "jpg" && in_ext != "jpeg" {
            run_ffmpeg_convert(&media.bytes, &in_ext, "jpg", &["-q:v", "2"])
                .unwrap_or_else(|_| media.bytes.clone())
        } else {
            media.bytes.clone()
        };

        if let Ok(hd) = upscale_iloveimg(&normalized, scale) {
            Ok::<_, BotError>((hd, "iLoveIMG AI Upscale"))
        } else {
            let local = upscale_lanczos_local(&media.bytes, &in_ext, scale)?;
            Ok((local, "Lanczos + Unsharp (Lokal)"))
        }
    })
    .await
    .map_err(|e| BotError::PluginExec(format!("worker upscale gagal: {e}")))??;

    let kb = (out_bytes.len() as f64) / 1024.0;
    let caption = format!(
        "♯ *IMAGE UPSCALED ({scale}x)*\n> *Engine:* {engine_name}\n> *Ukuran:* {kb:.1} KB"
    );
    let up = msg_ctx
        .client
        .upload(out_bytes, MediaType::Image, UploadOptions::default())
        .await
        .map_err(|e| BotError::WhatsApp(format!("unggah gambar HD gagal: {e}")))?;
    let opts = ImageOptions::default()
        .with_mimetype("image/jpeg")
        .with_caption(caption)
        .with_context_info(Box::new(msg_ctx.build_quote_context()));
    send_checked(
        msg_ctx,
        throttle,
        ban,
        &msg_ctx.info.source.chat,
        image_message(up, opts),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_parses_convert_specs() {
        assert_eq!(normalize_target_format("-toimg"), "png");
        assert_eq!(normalize_target_format("tomp3"), "mp3");
        assert_eq!(normalize_target_format("-tovn"), "vn");
        assert_eq!(normalize_target_format("-fotolive"), "fotolive");
        assert_eq!(normalize_target_format("-tourl"), "tourl");

        let p1 = parse_convert_spec("-blur 35 -doc");
        assert_eq!(p1.target, "blur");
        assert_eq!(p1.level, Some(35));
        assert!(p1.as_doc);

        let p2 = parse_convert_spec("topdf https://example.com");
        assert_eq!(p2.target, "pdf");
        assert_eq!(p2.url.as_deref(), Some("https://example.com"));
    }
}
