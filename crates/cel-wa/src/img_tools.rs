//! On-demand local CLI wrappers for OCR, EXIF, QR/barcode, PDF images, special formats, and background removal.

use crate::ban::BanState;
use crate::downloader::media::{MediaItem, ResolvedDownload, TempFile, deliver_download, ffmpeg_bin, find_binary, send_checked};
use crate::img_fx::ffprobe_bin;
use crate::media_ops::{download_target_media, run_ffmpeg_convert, send_doc};
use crate::throttle::SendThrottle;
use cel_core::run_command_with_timeout;
use cel_plugin_api::{BotError, BotResult};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use whatsapp_rust::UploadOptions;
use whatsapp_rust::bot::MessageContext;
use whatsapp_rust::media::{ImageOptions, image_message};
use whatsapp_rust::prelude::MessageBuilderExt;
use whatsapp_rust::wacore::download::MediaType;
use whatsapp_rust::waproto::whatsapp as wa;

fn missing_bin_err(tool: &str, apt_pkg: &str) -> BotError {
    BotError::PluginExec(format!(
        "tool _{tool}_ belum terpasang di host. Install dengan: _sudo apt install -y {apt_pkg}_"
    ))
}

fn find_rembg() -> Option<String> {
    if let Some(p) = find_binary("rembg", "REMBG_PATH") {
        return Some(p);
    }
    let candidates = [
        "/opt/rembg/bin/rembg",
        "/root/.local/bin/rembg",
        "/usr/local/bin/rembg",
    ];
    for c in candidates {
        if Path::new(c).exists() {
            return Some(c.to_owned());
        }
    }
    None
}

fn find_magick() -> Option<String> {
    find_binary("magick", "MAGICK_PATH").or_else(|| find_binary("convert", "MAGICK_PATH"))
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run_cli_timeout(cmd: Command, timeout: Duration, label: &str) -> BotResult<std::process::Output> {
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

pub fn run_ocr(input_bytes: &[u8], in_ext: &str) -> BotResult<String> {
    let Some(tesseract) = find_binary("tesseract", "TESSERACT_PATH") else {
        return Err(missing_bin_err("tesseract", "tesseract-ocr tesseract-ocr-ind"));
    };
    let in_tmp = TempFile::new("ocr_in", in_ext);
    std::fs::write(&in_tmp.0, input_bytes)?;

    for langs in ["ind+eng", "eng"] {
        let mut cmd = Command::new(&tesseract);
        cmd.arg(&in_tmp.0).args(["stdout", "-l", langs, "--oem", "1"]);
        let out = run_cli_timeout(cmd, Duration::from_secs(45), "tesseract")?;
        if out.status.success() {
            let txt = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if !txt.is_empty() {
                return Ok(txt);
            }
        }
    }
    Err(BotError::PluginExec("tidak ada teks terbaca pada gambar".to_owned()))
}

pub fn format_exif_json(raw_json: &str, file_size: usize, filename: &str) -> String {
    let kb = (file_size as f64) / 1024.0;
    let Ok(v) = serde_json::from_str::<Value>(raw_json) else {
        return format!("♯ *METADATA / EXIF*\n> *Berkas:* _{filename}_\n> *Ukuran:* {kb:.1} KB");
    };
    let mut lines = vec![
        "♯ *METADATA / EXIF*".to_owned(),
        format!("> *Berkas:* _{filename}_ ({kb:.1} KB)"),
    ];
    if let Some(fmt) = v["format"]["format_name"].as_str() {
        lines.push(format!("> *Format:* _{fmt}_"));
    }
    if let Some(dur) = v["format"]["duration"].as_str()
        && let Ok(secs) = dur.parse::<f64>()
    {
        lines.push(format!("> *Durasi:* _{secs:.2}s_"));
    }
    if let Some(s) = v["streams"].as_array().and_then(|arr| arr.first()) {
        if let (Some(w), Some(h)) = (s["width"].as_u64(), s["height"].as_u64()) {
            lines.push(format!("> *Dimensi:* _{w}x{h}_"));
        }
        if let Some(codec) = s["codec_name"].as_str() {
            lines.push(format!("> *Codec:* _{codec}_"));
        }
        if let Some(pix) = s["pix_fmt"].as_str() {
            lines.push(format!("> *Pixel:* _{pix}_"));
        }
    }
    if let Some(tags) = v["format"]["tags"].as_object() {
        for (k, val) in tags.iter().take(18) {
            if let Some(sv) = val.as_str() {
                let short: String = sv.chars().take(120).collect();
                lines.push(format!("> • _{k}_: {short}"));
            }
        }
    }
    lines.join("\n")
}

pub fn read_exif_summary(input_bytes: &[u8], in_ext: &str, filename: &str) -> BotResult<String> {
    let Some(ffprobe) = ffprobe_bin() else {
        return Err(missing_bin_err("ffprobe", "ffmpeg"));
    };
    let tmp = TempFile::new("exif_in", in_ext);
    std::fs::write(&tmp.0, input_bytes)?;
    let out = Command::new(ffprobe)
        .args(["-v", "quiet", "-print_format", "json", "-show_format", "-show_streams"])
        .arg(&tmp.0)
        .output()?;
    if !out.status.success() {
        return Err(BotError::PluginExec("gagal membaca metadata berkas".to_owned()));
    }
    let json = String::from_utf8_lossy(&out.stdout);
    Ok(format_exif_json(&json, input_bytes.len(), filename))
}

pub fn strip_exif(input_bytes: &[u8], in_ext: &str, is_video: bool) -> BotResult<(Vec<u8>, &'static str, &'static str)> {
    if is_video {
        let out = run_ffmpeg_convert(
            input_bytes,
            in_ext,
            "mp4",
            &["-map_metadata", "-1", "-c", "copy", "-movflags", "+faststart"],
        )?;
        return Ok((out, "clean.mp4", "video/mp4"));
    }
    let ext = if in_ext == "png" { "png" } else { "jpg" };
    let args: &[&str] = if ext == "png" {
        &["-frames:v", "1", "-map_metadata", "-1"]
    } else {
        &["-frames:v", "1", "-map_metadata", "-1", "-q:v", "2"]
    };
    let out = run_ffmpeg_convert(input_bytes, in_ext, ext, args)?;
    let (name, mime) = if ext == "png" {
        ("clean.png", "image/png")
    } else {
        ("clean.jpg", "image/jpeg")
    };
    Ok((out, name, mime))
}

pub fn generate_qr_png(text: &str) -> BotResult<Vec<u8>> {
    let Some(qrencode) = find_binary("qrencode", "QRENCODE_PATH") else {
        return Err(missing_bin_err("qrencode", "qrencode"));
    };
    let out_tmp = TempFile::new("qr_out", "png");
    let out = Command::new(qrencode)
        .args(["-s", "10", "-m", "2", "-o"])
        .arg(&out_tmp.0)
        .arg("--")
        .arg(text)
        .output()?;
    if !out.status.success() {
        return Err(BotError::PluginExec(format!(
            "qrencode gagal: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(std::fs::read(&out_tmp.0)?)
}

pub fn generate_barcode_png(text: &str) -> BotResult<Vec<u8>> {
    let clean = text.trim();
    if clean.is_empty() || clean.len() > 200 {
        return Err(BotError::PluginExec(
            "teks barcode harus 1–200 karakter".to_owned(),
        ));
    }
    let Some(zint) = find_binary("zint", "ZINT_PATH") else {
        return Err(missing_bin_err("zint", "zint"));
    };
    let out_tmp = TempFile::new("bc_out", "png");
    let mut cmd = Command::new(zint);
    cmd.args(["-b", "20", "--scale=3", "-o"])
        .arg(&out_tmp.0)
        .args(["-d", clean]);
    let out = run_cli_timeout(cmd, Duration::from_secs(15), "zint")?;
    if !out.status.success() {
        return Err(BotError::PluginExec(format!(
            "zint gagal: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(std::fs::read(&out_tmp.0)?)
}

pub fn scan_qr_image(input_bytes: &[u8], in_ext: &str) -> BotResult<String> {
    let Some(zbar) = find_binary("zbarimg", "ZBARIMG_PATH") else {
        return Err(missing_bin_err("zbarimg", "zbar-tools"));
    };
    let png_bytes = if in_ext == "png" {
        input_bytes.to_vec()
    } else {
        run_ffmpeg_convert(input_bytes, in_ext, "png", &["-frames:v", "1"])?
    };
    let in_tmp = TempFile::new("qr_scan", "png");
    std::fs::write(&in_tmp.0, &png_bytes)?;
    let mut cmd = Command::new(zbar);
    cmd.args(["-q", "--raw"]).arg(&in_tmp.0);
    let out = run_cli_timeout(cmd, Duration::from_secs(30), "zbarimg")?;
    let txt = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if txt.is_empty() {
        return Err(BotError::PluginExec(
            "tidak ada QR code / barcode terdeteksi pada gambar".to_owned(),
        ));
    }
    Ok(txt)
}

pub fn pdf_to_images(input_bytes: &[u8], extract_embedded: bool) -> BotResult<Vec<Vec<u8>>> {
    if !input_bytes.starts_with(b"%PDF") {
        return Err(BotError::PluginExec(
            "berkas bukan PDF valid (header %PDF tidak ditemukan)".to_owned(),
        ));
    }
    let tool = if extract_embedded { "pdfimages" } else { "pdftoppm" };
    let Some(bin) = find_binary(tool, if extract_embedded { "PDFIMAGES_PATH" } else { "PDFTOPPM_PATH" }) else {
        return Err(missing_bin_err(tool, "poppler-utils"));
    };
    let in_tmp = TempFile::new("pdf_in", "pdf");
    std::fs::write(&in_tmp.0, input_bytes)?;
    let out_dir = TempDirGuard(std::env::temp_dir().join(format!(
        "cel_pdfout_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    )));
    std::fs::create_dir_all(&out_dir.0)?;
    let prefix = out_dir.0.join("page");

    let mut cmd = Command::new(&bin);
    if extract_embedded {
        cmd.arg("-png").arg(&in_tmp.0).arg(&prefix);
    } else {
        cmd.args(["-png", "-r", "150", "-f", "1", "-l", "12"])
            .arg(&in_tmp.0)
            .arg(&prefix);
    }
    let status = run_cli_timeout(cmd, Duration::from_secs(60), tool);

    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&out_dir.0)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("png"))
        .collect();
    files.sort();

    let mut pages = Vec::new();
    for p in files.into_iter().take(12) {
        if let Ok(b) = std::fs::read(&p)
            && !b.is_empty()
        {
            pages.push(b);
        }
    }

    if status.is_err() || pages.is_empty() {
        return Err(BotError::PluginExec(
            "gagal mengekstrak halaman/gambar dari PDF".to_owned(),
        ));
    }
    Ok(pages)
}

pub fn convert_special_format(
    input_bytes: &[u8],
    in_ext: &str,
    target: &str,
) -> BotResult<(Vec<u8>, &'static str, &'static str)> {
    match target {
        "avif" => {
            if let Ok(out) = run_ffmpeg_convert(
                input_bytes,
                in_ext,
                "avif",
                &["-frames:v", "1", "-c:v", "libaom-av1", "-still-picture", "1", "-crf", "32"],
            ) {
                return Ok((out, "converted.avif", "image/avif"));
            }
            if let Some(magick) = find_magick() {
                return run_magick_convert(&magick, input_bytes, in_ext, "avif", "image/avif");
            }
            Err(missing_bin_err("ffmpeg (libaom-av1) / magick", "imagemagick"))
        }
        "tiff" | "tif" => {
            let out = run_ffmpeg_convert(input_bytes, in_ext, "tiff", &["-frames:v", "1"])?;
            Ok((out, "converted.tiff", "image/tiff"))
        }
        "ico" => {
            if let Ok(out) = run_ffmpeg_convert(
                input_bytes,
                in_ext,
                "ico",
                &[
                    "-frames:v",
                    "1",
                    "-vf",
                    "scale=256:256:force_original_aspect_ratio=decrease,pad=256:256:(ow-iw)/2:(oh-ih)/2:color=0x00000000",
                ],
            ) {
                return Ok((out, "favicon.ico", "image/x-icon"));
            }
            if let Some(magick) = find_magick() {
                return run_magick_convert(&magick, input_bytes, in_ext, "ico", "image/x-icon");
            }
            Err(missing_bin_err("ffmpeg ico / magick", "imagemagick"))
        }
        _ if in_ext == "heic" || in_ext == "heif" => {
            let out_ext = if target == "png" { "png" } else { "jpg" };
            let mime = if out_ext == "png" { "image/png" } else { "image/jpeg" };
            if let Some(hc) = find_binary("heif-convert", "HEIF_CONVERT_PATH") {
                let in_tmp = TempFile::new("heic_in", in_ext);
                let out_tmp = TempFile::new("heic_out", out_ext);
                std::fs::write(&in_tmp.0, input_bytes)?;
                if Command::new(hc)
                    .arg(&in_tmp.0)
                    .arg(&out_tmp.0)
                    .output()
                    .is_ok_and(|o| o.status.success())
                    && let Ok(b) = std::fs::read(&out_tmp.0)
                    && !b.is_empty()
                {
                    let name = if out_ext == "png" { "converted.png" } else { "converted.jpg" };
                    return Ok((b, name, mime));
                }
            }
            if let Some(magick) = find_magick() {
                return run_magick_convert(&magick, input_bytes, in_ext, out_ext, mime);
            }
            if let Ok(b) = run_ffmpeg_convert(input_bytes, in_ext, out_ext, &["-frames:v", "1"]) {
                let name = if out_ext == "png" { "converted.png" } else { "converted.jpg" };
                return Ok((b, name, mime));
            }
            Err(missing_bin_err("heif-convert", "libheif-examples"))
        }
        _ if in_ext == "svg" => {
            let in_tmp = TempFile::new("svg_in", "svg");
            let out_tmp = TempFile::new("svg_out", "png");
            std::fs::write(&in_tmp.0, input_bytes)?;
            if let Some(rsvg) = find_binary("rsvg-convert", "RSVG_CONVERT_PATH")
                && Command::new(rsvg)
                    .args(["-w", "1024", "-o"])
                    .arg(&out_tmp.0)
                    .arg(&in_tmp.0)
                    .output()
                    .is_ok_and(|o| o.status.success())
                && let Ok(b) = std::fs::read(&out_tmp.0)
                && !b.is_empty()
            {
                return Ok((b, "converted.png", "image/png"));
            }
            if let Some(magick) = find_magick() {
                return run_magick_convert(&magick, input_bytes, "svg", "png", "image/png");
            }
            Err(missing_bin_err("rsvg-convert", "librsvg2-bin"))
        }
        _ if in_ext == "psd" => {
            let Some(magick) = find_magick() else {
                return Err(missing_bin_err("magick / convert", "imagemagick"));
            };
            run_magick_convert(&magick, input_bytes, "psd", "png", "image/png")
        }
        _ => Err(BotError::PluginExec("format khusus tidak didukung".to_owned())),
    }
}

fn run_magick_convert(
    magick: &str,
    input_bytes: &[u8],
    in_ext: &str,
    out_ext: &'static str,
    mime: &'static str,
) -> BotResult<(Vec<u8>, &'static str, &'static str)> {
    let in_tmp = TempFile::new("mgk_in", in_ext);
    let out_tmp = TempFile::new("mgk_out", out_ext);
    std::fs::write(&in_tmp.0, input_bytes)?;
    let in_arg = if in_ext == "psd" {
        format!("{}[0]", in_tmp.0.to_string_lossy())
    } else {
        in_tmp.0.to_string_lossy().into_owned()
    };
    let out = Command::new(magick)
        .arg(&in_arg)
        .arg(&out_tmp.0)
        .output()?;
    if !out.status.success() {
        return Err(BotError::PluginExec(format!(
            "imagemagick gagal: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let bytes = std::fs::read(&out_tmp.0)?;
    if bytes.is_empty() {
        return Err(BotError::PluginExec("output imagemagick kosong".to_owned()));
    }
    let name = match out_ext {
        "avif" => "converted.avif",
        "ico" => "favicon.ico",
        "jpg" => "converted.jpg",
        _ => "converted.png",
    };
    Ok((bytes, name, mime))
}

pub fn remove_background_local(input_bytes: &[u8], in_ext: &str) -> BotResult<Vec<u8>> {
    let Some(rembg) = find_rembg() else {
        return Err(BotError::PluginExec(
            "_rembg_ belum terpasang. Install di venv VPS: _pip install \"rembg[cpu,cli]\"_".to_owned(),
        ));
    };
    let in_tmp = TempFile::new("rmbg_in", in_ext);
    let out_tmp = TempFile::new("rmbg_out", "png");
    std::fs::write(&in_tmp.0, input_bytes)?;
    let mut cmd = Command::new(rembg);
    cmd.args(["i", "-m", "u2netp"])
        .arg(&in_tmp.0)
        .arg(&out_tmp.0);
    let out = run_cli_timeout(cmd, Duration::from_secs(90), "rembg")?;
    if !out.status.success() {
        return Err(BotError::PluginExec(format!(
            "rembg gagal: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let bytes = std::fs::read(&out_tmp.0)?;
    if bytes.is_empty() {
        return Err(BotError::PluginExec("hasil hapus background kosong".to_owned()));
    }
    Ok(bytes)
}

pub async fn ocr_and_send(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
) -> BotResult<()> {
    let media = download_target_media(msg_ctx).await?;
    let in_ext = media.filename.rsplit_once('.').map_or("jpg", |(_, e)| e).to_owned();
    let text = tokio::task::spawn_blocking(move || run_ocr(&media.bytes, &in_ext))
        .await
        .map_err(|e| BotError::PluginExec(format!("worker OCR gagal: {e}")))??;
    let body = format!("♯ *OCR IMAGE TO TEXT*\n\n{text}");
    send_checked(
        msg_ctx,
        throttle,
        ban,
        &msg_ctx.info.source.chat,
        wa::Message::text_with_context(&body, msg_ctx.build_quote_context()),
    )
    .await?;
    Ok(())
}

pub async fn nobg_and_send(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
) -> BotResult<()> {
    let media = download_target_media(msg_ctx).await?;
    let in_ext = media.filename.rsplit_once('.').map_or("jpg", |(_, e)| e).to_owned();
    let png = tokio::task::spawn_blocking(move || remove_background_local(&media.bytes, &in_ext))
        .await
        .map_err(|e| BotError::PluginExec(format!("worker nobg gagal: {e}")))??;
    send_doc(
        msg_ctx,
        throttle,
        ban,
        png,
        "nobg.png",
        "image/png",
        Some("♯ *REMOVE BACKGROUND*\n> *Format:* PNG Transparan (_rembg u2netp_)"),
    )
    .await
}

pub async fn qr_and_send(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    text_arg: &str,
    as_barcode: bool,
) -> BotResult<()> {
    let trimmed = text_arg.trim();
    if trimmed.is_empty() {
        let media = download_target_media(msg_ctx).await?;
        let in_ext = media.filename.rsplit_once('.').map_or("jpg", |(_, e)| e).to_owned();
        let scanned = tokio::task::spawn_blocking(move || scan_qr_image(&media.bytes, &in_ext))
            .await
            .map_err(|e| BotError::PluginExec(format!("worker scan QR gagal: {e}")))??;
        let reply = format!("♯ *QR / BARCODE SCANNER*\n\n{scanned}");
        send_checked(
            msg_ctx,
            throttle,
            ban,
            &msg_ctx.info.source.chat,
            wa::Message::text_with_context(&reply, msg_ctx.build_quote_context()),
        )
        .await?;
        return Ok(());
    }

    let content = trimmed.to_owned();
    let png = tokio::task::spawn_blocking(move || {
        if as_barcode {
            generate_barcode_png(&content)
        } else {
            generate_qr_png(&content)
        }
    })
    .await
    .map_err(|e| BotError::PluginExec(format!("worker QR gagal: {e}")))??;

    let up = msg_ctx
        .client
        .upload(png, MediaType::Image, UploadOptions::default())
        .await
        .map_err(|e| BotError::WhatsApp(format!("unggah QR gagal: {e}")))?;
    let label = if as_barcode { "BARCODE" } else { "QR CODE" };
    let opts = ImageOptions::default()
        .with_mimetype("image/png")
        .with_caption(format!("♯ *{label}*\n> *Isi:* {trimmed}"))
        .with_context_info(Box::new(msg_ctx.build_quote_context()));
    send_checked(msg_ctx, throttle, ban, &msg_ctx.info.source.chat, image_message(up, opts)).await?;
    Ok(())
}

pub async fn exif_and_send(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    strip: bool,
) -> BotResult<()> {
    let media = download_target_media(msg_ctx).await?;
    let in_ext = media.filename.rsplit_once('.').map_or("bin", |(_, e)| e).to_owned();
    if strip {
        let is_vid = media.mime.starts_with("video/");
        let (clean, name, mime) = tokio::task::spawn_blocking(move || strip_exif(&media.bytes, &in_ext, is_vid))
            .await
            .map_err(|e| BotError::PluginExec(format!("worker strip EXIF gagal: {e}")))??;
        return send_doc(
            msg_ctx,
            throttle,
            ban,
            clean,
            name,
            mime,
            Some("♯ *EXIF REMOVED*\n> Seluruh metadata berkas telah dibersihkan."),
        )
        .await;
    }

    let fname = media.filename.clone();
    let report = tokio::task::spawn_blocking(move || read_exif_summary(&media.bytes, &in_ext, &fname))
        .await
        .map_err(|e| BotError::PluginExec(format!("worker EXIF gagal: {e}")))??;
    send_checked(
        msg_ctx,
        throttle,
        ban,
        &msg_ctx.info.source.chat,
        wa::Message::text_with_context(&report, msg_ctx.build_quote_context()),
    )
    .await?;
    Ok(())
}

pub async fn send_image_list_as_album(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    platform: &'static str,
    title: String,
    images: Vec<Vec<u8>>,
    mime: &str,
) -> BotResult<()> {
    if images.is_empty() {
        return Err(BotError::PluginExec("tidak ada gambar untuk dikirim".to_owned()));
    }
    let items: Vec<MediaItem> = images
        .into_iter()
        .map(|bytes| MediaItem {
            bytes,
            is_video: false,
            mime: Some(mime.to_owned()),
        })
        .collect();
    let resolved = ResolvedDownload {
        platform,
        author: None,
        title: Some(title),
        items,
        audio_bytes: None,
        audio_is_mp3: false,
        require_audio: false,
    };
    let _ = ffmpeg_bin();
    deliver_download(msg_ctx, throttle, ban, resolved).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_exif_json_fields() {
        let raw = r#"{
            "format": { "format_name": "image2", "tags": { "Make": "Canon", "Model": "EOS R6" } },
            "streams": [{ "codec_name": "mjpeg", "width": 1920, "height": 1080, "pix_fmt": "yuvj420p" }]
        }"#;
        let out = format_exif_json(raw, 204_800, "foto.jpg");
        assert!(out.contains("1920x1080"));
        assert!(out.contains("Canon"));
        assert!(out.contains("200.0 KB"));
    }

    #[test]
    fn rejects_invalid_pdf_and_barcode_inputs() {
        assert!(pdf_to_images(b"not a pdf", false).is_err());
        assert!(generate_barcode_png("").is_err());
        assert!(generate_barcode_png(&"x".repeat(201)).is_err());
    }

    #[test]
    fn missing_bin_error_includes_apt_hint() {
        let err = missing_bin_err("tesseract", "tesseract-ocr tesseract-ocr-ind");
        assert!(err.to_string().contains("sudo apt install -y tesseract-ocr"));
    }
}
