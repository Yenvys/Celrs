//! On-demand local CLI wrappers for OCR, PDF images, and special image formats.

use crate::ban::BanState;
use crate::downloader::media::{MediaItem, ResolvedDownload, TempFile, deliver_download, ffmpeg_bin, find_binary, send_checked};
use crate::media_ops::{download_target_media, run_ffmpeg_convert};
use crate::throttle::SendThrottle;
use cel_core::run_command_with_timeout;
use cel_plugin_api::{BotError, BotResult};
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;
use whatsapp_rust::bot::MessageContext;
use whatsapp_rust::prelude::MessageBuilderExt;
use whatsapp_rust::waproto::whatsapp as wa;

fn missing_bin_err(tool: &str, apt_pkg: &str) -> BotError {
    BotError::PluginExec(format!(
        "tool _{tool}_ belum terpasang di host. Install dengan: _sudo apt install -y {apt_pkg}_"
    ))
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
    fn rejects_invalid_pdf_input() {
        assert!(pdf_to_images(b"not a pdf", false).is_err());
    }

    #[test]
    fn missing_bin_error_includes_apt_hint() {
        let err = missing_bin_err("tesseract", "tesseract-ocr tesseract-ocr-ind");
        assert!(err.to_string().contains("sudo apt install -y tesseract-ocr"));
    }
}
