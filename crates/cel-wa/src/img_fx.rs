//! Pure-Rust & local-ffmpeg image effects, presets, target-size compression, grid/collage, ASCII, palette, and LSB steganography.

use crate::downloader::media::{TOOL_TIMEOUT, TempFile, ffmpeg_bin, find_binary, run_cli_timeout};
use crate::media_ops::run_ffmpeg_convert;
use cel_plugin_api::{BotError, BotResult};
use std::process::Command;
use std::sync::OnceLock;

static FFPROBE_BIN: OnceLock<Option<String>> = OnceLock::new();

pub fn ffprobe_bin() -> Option<&'static str> {
    FFPROBE_BIN
        .get_or_init(|| find_binary("ffprobe", "FFPROBE_PATH"))
        .as_deref()
}

/// Returns `(ffmpeg_vf, caption, needs_png)` for extended photo effects and geometry tools.
pub fn extended_effect_filter(
    target: &str,
    level: Option<u32>,
    arg_text: &str,
) -> Option<(String, String, bool)> {
    match target {
        "duotone" => Some((
            "format=gray,curves=r='0/0.12 1/1':g='0/0.08 1/0.78':b='0/0.38 1/0.22'".to_owned(),
            "♯ *EFEK DUOTONE*".to_owned(),
            false,
        )),
        "vintage" | "sepia" => Some((
            "colorchannelmixer=.393:.769:.189:0:.349:.686:.168:0:.272:.534:.131,eq=contrast=1.08:brightness=-0.03,vignette=angle=PI/5"
                .to_owned(),
            "♯ *EFEK VINTAGE*".to_owned(),
            false,
        )),
        "vignette" => {
            let lvl = level.unwrap_or(4).clamp(2, 8);
            Some((
                format!("vignette=angle=PI/{lvl}"),
                format!("♯ *EFEK VIGNETTE*\n> *Level:* {lvl}"),
                false,
            ))
        }
        "noise" | "grain" => {
            let lvl = level.unwrap_or(28).clamp(5, 80);
            Some((
                format!("noise=alls={lvl}:allf=t+u"),
                format!("♯ *EFEK NOISE / GRAIN*\n> *Level:* {lvl}"),
                false,
            ))
        }
        "glitch" => {
            let shift = level.unwrap_or(10).clamp(2, 40) as i32;
            Some((
                format!(
                    "rgbashift=rh={shift}:bh=-{shift}:rv=2:bv=-2,\
                     eq=contrast=1.18:saturation=1.3"
                ),
                format!("♯ *EFEK GLITCH*\n> *Shift:* {shift}px"),
                false,
            ))
        }
        "halftone" => {
            let step = level.unwrap_or(6).clamp(3, 16);
            Some((
                format!(
                    "format=gray,geq=lum='if(gt(lum(X,Y),128+90*sin(X*6.2831/{step})*sin(Y*6.2831/{step})),255,0)'"
                ),
                format!("♯ *EFEK HALFTONE*\n> *Dot:* {step}px"),
                false,
            ))
        }
        "cartoon" => Some((
            "hqdn3d=4:3:6:4,eq=saturation=1.45:contrast=1.2,edgedetect=low=0.12:high=0.35:mode=colormix"
                .to_owned(),
            "♯ *EFEK CARTOON*".to_owned(),
            false,
        )),
        "oilpaint" => Some((
            "median=radius=5,median=radius=3,eq=saturation=1.28:contrast=1.1".to_owned(),
            "♯ *EFEK OIL PAINTING*".to_owned(),
            false,
        )),
        "tiltshift" => Some((
            "split[bg][fg];[bg]gblur=sigma=14[blur];[fg]crop=iw:ih*0.42:0:ih*0.29[mid];[blur][mid]overlay=0:H*0.29"
                .to_owned(),
            "♯ *EFEK TILT-SHIFT*".to_owned(),
            false,
        )),
        "colorsplash" => {
            let color = match arg_text.trim().to_ascii_lowercase().as_str() {
                "biru" | "blue" => "0x2563EB",
                "hijau" | "green" => "0x16A34A",
                "kuning" | "yellow" => "0xEAB308",
                "ungu" | "purple" => "0x9333EA",
                _ => "0xDC2626",
            };
            Some((
                format!("colorhold=color={color}:similarity=0.22:blend=0.1"),
                format!("♯ *COLOR SPLASH*\n> *Warna:* _{color}_"),
                false,
            ))
        }
        "coloring" => Some((
            "format=gray,gblur=sigma=0.8,edgedetect=low=0.06:high=0.18:mode=wires,negate,lut=y='if(lt(val,200),0,255)'"
                .to_owned(),
            "♯ *COLORING PAGE*".to_owned(),
            true,
        )),
        "circle" => Some((
            "crop='min(iw,ih)':'min(iw,ih)',format=rgba,\
             geq=r='r(X,Y)':g='g(X,Y)':b='b(X,Y)':a='if(lte(hypot(X-W/2,Y-H/2),min(W,H)/2-1),alpha(X,Y),0)'"
                .to_owned(),
            "♯ *CIRCLE CROP*".to_owned(),
            true,
        )),
        "rounded" => {
            let pct = level.unwrap_or(14).clamp(4, 45);
            let r = format!("min(W,H)*{pct}/100");
            Some((
                format!(
                    "format=rgba,geq=r='r(X,Y)':g='g(X,Y)':b='b(X,Y)':\
                     a='if(and(gt(abs(X-W/2),W/2-{r}),gt(abs(Y-H/2),H/2-{r})),\
                     if(lte(hypot(abs(X-W/2)-(W/2-{r}),abs(Y-H/2)-(H/2-{r})),{r}),alpha(X,Y),0),alpha(X,Y))'"
                ),
                format!("♯ *ROUNDED CORNERS*\n> *Radius:* {pct}%"),
                true,
            ))
        }
        "border" => {
            let px = level.unwrap_or(24).clamp(2, 200);
            let color = arg_text
                .split_whitespace()
                .find(|w| w.chars().all(|c| c.is_ascii_alphanumeric() || c == '#'))
                .unwrap_or("white");
            Some((
                format!("pad=iw+{}:ih+{}:{px}:{px}:color={color}", px * 2, px * 2),
                format!("♯ *ADD BORDER*\n> *Tebal:* {px}px · *Warna:* _{color}_"),
                false,
            ))
        }
        _ => None,
    }
}

/// Parses target byte limits like `50kb`, `200k`, `1mb`, `1.5mb`, or bare number (treated as KB).
pub fn parse_target_bytes(raw: &str) -> Option<usize> {
    let s = raw.trim().to_ascii_lowercase().replace(' ', "");
    if s.is_empty() {
        return None;
    }
    if let Some(num) = s.strip_suffix("mb").or_else(|| s.strip_suffix('m')) {
        let v: f64 = num.parse().ok()?;
        return (v > 0.0).then_some((v * 1024.0 * 1024.0) as usize);
    }
    if let Some(num) = s.strip_suffix("kb").or_else(|| s.strip_suffix('k')) {
        let v: f64 = num.parse().ok()?;
        return (v > 0.0).then_some((v * 1024.0) as usize);
    }
    if let Some(num) = s.strip_suffix('b') {
        let v: usize = num.parse().ok()?;
        return (v > 0).then_some(v);
    }
    let kb: f64 = s.parse().ok()?;
    (kb > 0.0).then_some((kb * 1024.0) as usize)
}

/// Compresses an image iteratively until output JPEG size is `<= target_bytes` (or minimum practical quality/scale).
pub fn compress_to_target(
    input_bytes: &[u8],
    in_ext: &str,
    target_bytes: usize,
) -> BotResult<(Vec<u8>, u32)> {
    let min_target = target_bytes.max(5 * 1024);
    let q_steps: &[u32] = &[3, 5, 8, 12, 16, 22, 28, 31];
    let scales: &[Option<u32>] = &[None, Some(1280), Some(960), Some(720), Some(512), Some(360)];

    let mut best = Vec::new();
    let mut best_q = 31;

    for &max_w in scales {
        for &q in q_steps {
            let q_s = q.to_string();
            let vf = max_w.map(|w| format!("scale='min({w},iw)':-2"));
            let mut args = vec!["-frames:v", "1", "-q:v", q_s.as_str()];
            if let Some(ref f) = vf {
                args.push("-vf");
                args.push(f.as_str());
            }
            let Ok(out) = run_ffmpeg_convert(input_bytes, in_ext, "jpg", &args) else {
                continue;
            };
            let len = out.len();
            if best.is_empty() || len < best.len() {
                best = out;
                best_q = q;
            }
            if len <= min_target {
                return Ok((best, q));
            }
        }
    }

    if best.is_empty() {
        return Err(BotError::PluginExec("kompresi target ukuran gagal".to_owned()));
    }
    Ok((best, best_q))
}

/// Resolves `WxH` or named passport/visa/social presets to `(width, height, label)`.
pub fn parse_resize_spec(raw: &str) -> Option<(u32, u32, &'static str)> {
    let key = raw
        .trim()
        .to_ascii_lowercase()
        .replace(['-', '_', ' '], "");
    let preset = match key.as_str() {
        "pasfoto2x3" | "2x3" => (236, 354, "Pasfoto 2x3 (300 DPI)"),
        "pasfoto3x4" | "3x4" => (354, 472, "Pasfoto 3x4 (300 DPI)"),
        "pasfoto4x6" | "4x6" => (472, 709, "Pasfoto 4x6 (300 DPI)"),
        "uspassport" | "usvisa" => (600, 600, "US Passport (2x2 in)"),
        "ukpassport" | "ukvisa" => (413, 531, "UK Passport (35x45 mm)"),
        "schengen" | "germany" | "ireland" | "australia" => (413, 531, "Visa 35x45 mm"),
        "chinavisa" => (390, 567, "China Visa (33x48 mm)"),
        "india" | "indiapassport" => (600, 600, "India Passport (2x2 in)"),
        "canada" | "canadapassport" => (591, 827, "Canada Passport (50x70 mm)"),
        "romania" => (413, 531, "Romania Passport (35x45 mm)"),
        "wadp" | "ppwa" | "whatsappdp" => (640, 640, "WhatsApp DP"),
        "igpost" | "instagrampost" => (1080, 1350, "Instagram Post (4:5)"),
        "igsquare" => (1080, 1080, "Instagram Square (1:1)"),
        "igstory" | "tiktok" | "reels" => (1080, 1920, "Story / TikTok (9:16)"),
        "igprofile" => (320, 320, "Instagram Profile"),
        "ytthumb" | "thumbnail" => (1280, 720, "YouTube Thumbnail"),
        "ytbanner" => (2560, 1440, "YouTube Banner"),
        "twtheader" | "xheader" => (1500, 500, "Twitter / X Header"),
        "fbcover" => (851, 315, "Facebook Cover"),
        "fbpost" => (1200, 630, "Facebook Post / OG Image"),
        "libanner" | "linkedinbanner" => (1584, 396, "LinkedIn Banner"),
        "pin" | "pinterest" => (1000, 1500, "Pinterest Pin"),
        _ => {
            let (w_s, h_s) = key.split_once('x')?;
            let w: u32 = w_s.parse().ok()?;
            let h: u32 = h_s.parse().ok()?;
            if (16..=4096).contains(&w) && (16..=4096).contains(&h) {
                return Some((w, h, "Custom WxH"));
            }
            return None;
        }
    };
    Some(preset)
}

pub fn resize_with_crop(input_bytes: &[u8], in_ext: &str, w: u32, h: u32) -> BotResult<Vec<u8>> {
    let vf = format!("scale={w}:{h}:force_original_aspect_ratio=increase,crop={w}:{h}");
    run_ffmpeg_convert(input_bytes, in_ext, "jpg", &["-frames:v", "1", "-vf", &vf, "-q:v", "2"])
}

pub fn probe_dimensions(input_bytes: &[u8], in_ext: &str) -> Option<(u32, u32)> {
    let ffprobe = ffprobe_bin()?;
    let tmp = TempFile::new("probe", in_ext);
    std::fs::write(&tmp.0, input_bytes).ok()?;
    let out = run_cli_timeout(
        Command::new(ffprobe)
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=width,height",
                "-of",
                "csv=s=x:p=0",
            ])
            .arg(&tmp.0),
        TOOL_TIMEOUT,
        "ffprobe",
    )
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout);
    let (w_s, h_s) = s.trim().split_once('x')?;
    Some((w_s.parse().ok()?, h_s.parse().ok()?))
}

/// Parses `CxR` (e.g. `3x3`, `3x1`, `2x2`), clamping to `1..=4` per axis (max 16 tiles).
pub fn parse_grid_spec(raw: &str, default: (u32, u32)) -> (u32, u32) {
    let clean = raw.trim().to_ascii_lowercase();
    if let Some((c_s, r_s)) = clean.split_once('x')
        && let (Ok(c), Ok(r)) = (c_s.parse::<u32>(), r_s.parse::<u32>())
    {
        return (c.clamp(1, 4), r.clamp(1, 4));
    }
    if let Ok(n) = clean.parse::<u32>() {
        return (n.clamp(2, 4), 1);
    }
    default
}

pub fn split_image_grid(
    input_bytes: &[u8],
    in_ext: &str,
    cols: u32,
    rows: u32,
) -> BotResult<Vec<Vec<u8>>> {
    let (w, h) = probe_dimensions(input_bytes, in_ext)
        .ok_or_else(|| BotError::PluginExec("gagal membaca dimensi gambar (ffprobe)".to_owned()))?;
    let tw = (w / cols).max(16);
    let th = (h / rows).max(16);

    let mut tiles = Vec::with_capacity((cols * rows) as usize);
    for r in 0..rows {
        for c in 0..cols {
            let x = c * tw;
            let y = r * th;
            let vf = format!("crop={tw}:{th}:{x}:{y}");
            let tile = run_ffmpeg_convert(
                input_bytes,
                in_ext,
                "jpg",
                &["-frames:v", "1", "-vf", &vf, "-q:v", "2"],
            )?;
            tiles.push(tile);
        }
    }
    Ok(tiles)
}

/// Combines 2..=16 images into one neat grid collage via ffmpeg `xstack`.
pub fn collage_images(images: &[(Vec<u8>, String)]) -> BotResult<Vec<u8>> {
    let Some(ffmpeg) = ffmpeg_bin() else {
        return Err(BotError::PluginExec("ffmpeg tidak ditemukan".to_owned()));
    };
    let n = images.len().min(16);
    if n < 2 {
        return Err(BotError::PluginExec(
            "collage membutuhkan minimal 2 gambar".to_owned(),
        ));
    }
    let cols = (n as f64).sqrt().ceil() as usize;
    let cell = if cols >= 4 { 420 } else { 540 };

    let mut tmps = Vec::with_capacity(n);
    let out_tmp = TempFile::new("collage_out", "jpg");
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-y"]);

    let mut filter = String::new();
    let mut layout = Vec::with_capacity(n);
    for (i, (bytes, ext)) in images.iter().take(n).enumerate() {
        let t = TempFile::new(&format!("col_{i}"), ext);
        std::fs::write(&t.0, bytes)?;
        cmd.arg("-i").arg(&t.0);
        tmps.push(t);
        filter.push_str(&format!(
            "[{i}:v]scale={cell}:{cell}:force_original_aspect_ratio=increase,crop={cell}:{cell}[v{i}];"
        ));
        let col = i % cols;
        let row = i / cols;
        layout.push(format!("{}_{}", col * cell, row * cell));
    }
    for i in 0..n {
        filter.push_str(&format!("[v{i}]"));
    }
    filter.push_str(&format!(
        "xstack=inputs={n}:layout={}:fill=black[out]",
        layout.join("|")
    ));

    cmd.args(["-filter_complex", &filter, "-map", "[out]", "-frames:v", "1", "-q:v", "2"])
        .arg(&out_tmp.0);
    let out = run_cli_timeout(&mut cmd, TOOL_TIMEOUT, "ffmpeg")?;
    if !out.status.success() {
        return Err(BotError::PluginExec(format!(
            "ffmpeg collage gagal: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(std::fs::read(&out_tmp.0)?)
}

fn decode_raw_video(input_bytes: &[u8], in_ext: &str, vf: &str, pix_fmt: &str) -> BotResult<Vec<u8>> {
    let Some(ffmpeg) = ffmpeg_bin() else {
        return Err(BotError::PluginExec("ffmpeg tidak ditemukan".to_owned()));
    };
    let in_tmp = TempFile::new("raw_in", in_ext);
    std::fs::write(&in_tmp.0, input_bytes)?;
    let out = run_cli_timeout(
        Command::new(ffmpeg)
            .args(["-hide_banner", "-loglevel", "error", "-i"])
            .arg(&in_tmp.0)
            .args(["-frames:v", "1", "-vf", vf, "-f", "rawvideo", "-pix_fmt", pix_fmt, "pipe:1"]),
        TOOL_TIMEOUT,
        "ffmpeg",
    )?;
    if !out.status.success() || out.stdout.is_empty() {
        return Err(BotError::PluginExec(format!(
            "decode raw piksel gagal: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(out.stdout)
}

pub fn ascii_from_luma(luma: &[u8], width: usize) -> String {
    const RAMP: &[u8] = b" .:-=+*#%@";
    let mut out = String::new();
    for row in luma.chunks(width) {
        for &px in row {
            let idx = (px as usize * (RAMP.len() - 1)) / 255;
            out.push(RAMP[idx] as char);
        }
        out.push('\n');
    }
    out
}

pub fn image_to_ascii(input_bytes: &[u8], in_ext: &str, width: u32) -> BotResult<String> {
    let w = width.clamp(24, 68);
    let (src_w, src_h) = probe_dimensions(input_bytes, in_ext).unwrap_or((1, 1));
    // Character cells are ~2x taller than wide.
    let h = ((f64::from(src_h) / f64::from(src_w.max(1))) * f64::from(w) * 0.5)
        .round()
        .clamp(8.0, 48.0) as u32;
    let luma = decode_raw_video(input_bytes, in_ext, &format!("scale={w}:{h}"), "gray")?;
    Ok(ascii_from_luma(&luma, w as usize))
}

pub fn dominant_colors_from_rgb(rgb: &[u8], count: usize) -> Vec<[u8; 3]> {
    let mut buckets: std::collections::HashMap<(u8, u8, u8), (u64, u64, u64, u64)> =
        std::collections::HashMap::new();
    for px in rgb.chunks_exact(3) {
        let key = (px[0] & 0xE0, px[1] & 0xE0, px[2] & 0xE0);
        let e = buckets.entry(key).or_default();
        e.0 += px[0] as u64;
        e.1 += px[1] as u64;
        e.2 += px[2] as u64;
        e.3 += 1;
    }
    let mut sorted: Vec<_> = buckets.into_values().collect();
    sorted.sort_by(|a, b| b.3.cmp(&a.3));
    sorted
        .into_iter()
        .take(count)
        .map(|(r, g, b, n)| [(r / n) as u8, (g / n) as u8, (b / n) as u8])
        .collect()
}

pub fn extract_color_palette(
    input_bytes: &[u8],
    in_ext: &str,
    count: usize,
) -> BotResult<(Vec<[u8; 3]>, Vec<u8>)> {
    let rgb = decode_raw_video(input_bytes, in_ext, "scale=64:64", "rgb24")?;
    let colors = dominant_colors_from_rgb(&rgb, count.clamp(3, 8));
    if colors.is_empty() {
        return Err(BotError::PluginExec("tidak ada warna terdeteksi".to_owned()));
    }

    let swatch_w = 120usize;
    let total_w = swatch_w * colors.len();
    let h = 160usize;
    let mut canvas = Vec::with_capacity(total_w * h * 3);
    for _ in 0..h {
        for c in &colors {
            for _ in 0..swatch_w {
                canvas.extend_from_slice(c);
            }
        }
    }
    let png = encode_raw_rgb_png(&canvas, total_w as u32, h as u32)?;
    Ok((colors, png))
}

fn encode_raw_rgb_png(rgb: &[u8], width: u32, height: u32) -> BotResult<Vec<u8>> {
    let Some(ffmpeg) = ffmpeg_bin() else {
        return Err(BotError::PluginExec("ffmpeg tidak ditemukan".to_owned()));
    };
    let in_tmp = TempFile::new("rgb_in", "rgb");
    let out_tmp = TempFile::new("rgb_out", "png");
    std::fs::write(&in_tmp.0, rgb)?;
    let size = format!("{width}x{height}");
    let out = run_cli_timeout(
        Command::new(ffmpeg)
            .args(["-hide_banner", "-loglevel", "error", "-f", "rawvideo", "-pix_fmt", "rgb24", "-s", &size, "-i"])
            .arg(&in_tmp.0)
            .args(["-frames:v", "1", "-c:v", "png"])
            .arg(&out_tmp.0)
            .arg("-y"),
        TOOL_TIMEOUT,
        "ffmpeg",
    )?;
    if !out.status.success() {
        return Err(BotError::PluginExec(format!(
            "encode PNG gagal: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(std::fs::read(&out_tmp.0)?)
}

const STEGO_MAGIC: &[u8; 4] = b"CEL!";
const MAX_STEGO_PIXELS: u64 = 16_000_000;

fn check_stego_dims(w: u32, h: u32) -> BotResult<()> {
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_STEGO_PIXELS {
        return Err(BotError::PluginExec(
            "dimensi gambar terlalu besar untuk steganography (maks. 16 MP)".to_owned(),
        ));
    }
    Ok(())
}

pub fn lsb_embed(rgb: &mut [u8], message: &[u8]) -> BotResult<()> {
    let mut payload = Vec::with_capacity(8 + message.len());
    payload.extend_from_slice(STEGO_MAGIC);
    payload.extend_from_slice(&(message.len() as u32).to_be_bytes());
    payload.extend_from_slice(message);

    let needed_bits = payload.len() * 8;
    if needed_bits > rgb.len() {
        return Err(BotError::PluginExec(
            "gambar terlalu kecil untuk menyembunyikan teks sepanjang itu".to_owned(),
        ));
    }
    let mut bit_idx = 0usize;
    for byte in payload {
        for shift in (0..8).rev() {
            let bit = (byte >> shift) & 1;
            rgb[bit_idx] = (rgb[bit_idx] & 0xFE) | bit;
            bit_idx += 1;
        }
    }
    Ok(())
}

pub fn lsb_extract(rgb: &[u8]) -> BotResult<Vec<u8>> {
    if rgb.len() < 64 {
        return Err(BotError::PluginExec("tidak ada pesan steganography".to_owned()));
    }
    let read_byte = |offset_bits: usize| -> u8 {
        let mut b = 0u8;
        for i in 0..8 {
            b = (b << 1) | (rgb[offset_bits + i] & 1);
        }
        b
    };
    let magic: [u8; 4] = [read_byte(0), read_byte(8), read_byte(16), read_byte(24)];
    if &magic != STEGO_MAGIC {
        return Err(BotError::PluginExec(
            "tidak ditemukan pesan tersembunyi CelRust pada gambar ini".to_owned(),
        ));
    }
    let len = u32::from_be_bytes([read_byte(32), read_byte(40), read_byte(48), read_byte(56)]) as usize;
    if len == 0 || (8 + len) * 8 > rgb.len() || len > 65_536 {
        return Err(BotError::PluginExec("header steganography rusak".to_owned()));
    }
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        out.push(read_byte((8 + i) * 8));
    }
    Ok(out)
}

pub fn stego_encode_png(input_bytes: &[u8], in_ext: &str, secret: &str) -> BotResult<Vec<u8>> {
    let (w, h) = probe_dimensions(input_bytes, in_ext)
        .ok_or_else(|| BotError::PluginExec("gagal membaca dimensi gambar".to_owned()))?;
    check_stego_dims(w, h)?;
    let mut rgb = decode_raw_video(input_bytes, in_ext, &format!("scale={w}:{h}"), "rgb24")?;
    lsb_embed(&mut rgb, secret.as_bytes())?;
    encode_raw_rgb_png(&rgb, w, h)
}

pub fn stego_decode_png(input_bytes: &[u8], in_ext: &str) -> BotResult<String> {
    let (w, h) = probe_dimensions(input_bytes, in_ext)
        .ok_or_else(|| BotError::PluginExec("gagal membaca dimensi gambar".to_owned()))?;
    check_stego_dims(w, h)?;
    let rgb = decode_raw_video(input_bytes, in_ext, &format!("scale={w}:{h}"), "rgb24")?;
    let raw = lsb_extract(&rgb)?;
    String::from_utf8(raw)
        .map_err(|_| BotError::PluginExec("pesan tersembunyi bukan teks UTF-8 valid".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_target_sizes_and_presets() {
        assert_eq!(parse_target_bytes("100kb"), Some(102_400));
        assert_eq!(parse_target_bytes("1.5mb"), Some(1_572_864));
        assert_eq!(parse_target_bytes("50"), Some(51_200));
        assert_eq!(parse_resize_spec("pasfoto3x4").map(|p| (p.0, p.1)), Some((354, 472)));
        assert_eq!(parse_resize_spec("1280x720").map(|p| (p.0, p.1)), Some((1280, 720)));
        assert_eq!(parse_grid_spec("3x2", (3, 3)), (3, 2));
    }

    #[test]
    fn lsb_stego_roundtrip_and_palette_and_ascii() {
        let mut rgb = vec![128u8; 3 * 128];
        lsb_embed(&mut rgb, b"rahasia CelRust!").unwrap();
        assert_eq!(lsb_extract(&rgb).unwrap(), b"rahasia CelRust!");

        let colors = dominant_colors_from_rgb(&[250, 10, 10, 245, 12, 12, 10, 20, 240], 2);
        assert_eq!(colors.len(), 2);
        assert!(colors[0][0] > 200);

        let art = ascii_from_luma(&[0, 128, 255], 3);
        assert_eq!(art.trim_end(), " =@");
        assert!(check_stego_dims(1920, 1080).is_ok());
        assert!(check_stego_dims(12000, 12000).is_err());
    }
}
