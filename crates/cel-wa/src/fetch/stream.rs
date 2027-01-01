//! HLS (.m3u8) and DASH (.mpd) manifest parsers + SSRF-safe segment downloader + local ffmpeg remuxer.

use super::http_client::{
    FetchErr, HttpOptions, fetch_bytes_checked, fetch_text, merge_cookie_jar,
};
use super::validator::resolve_redirect_uri;
use crate::downloader::http::MAX_MEDIA_BYTES;
use crate::downloader::media::{TOOL_TIMEOUT, ffmpeg_bin, mux_video_audio_mp4, run_cli_timeout};
use cel_core::format_bytes;
use cel_plugin_api::{BotError, BotResult};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use ureq::http::Uri;

const MAX_PLAYLIST_DEPTH: usize = 4;
const MAX_SEGMENTS: usize = 500;
const MAX_STREAM_TOTAL_BYTES: u64 = MAX_MEDIA_BYTES;

static STREAM_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> BotResult<Self> {
        let seq = STREAM_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("cel_{prefix}_{}_{seq}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedStream {
    pub bytes: Vec<u8>,
    pub is_audio_only: bool,
    pub mime: String,
    pub filename: String,
}

// ---------------------------------------------------------------------------
// HLS (.m3u8) parser & downloader
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HlsVariant {
    pub uri: String,
    pub bandwidth: u64,
    pub height: u32,
    pub audio_group: Option<String>,
    pub is_audio_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HlsMaster {
    pub variants: Vec<HlsVariant>,
    pub audio_tracks: HashMap<String, String>,
}

fn parse_attr_list(line: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i] == b',' || bytes[i].is_ascii_whitespace()) {
            i += 1;
        }
        let key_start = i;
        while i < bytes.len() && bytes[i] != b'=' {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let key = line[key_start..i].trim().to_ascii_uppercase();
        i += 1; // skip '='
        let val = if i < bytes.len() && bytes[i] == b'"' {
            i += 1;
            let val_start = i;
            while i < bytes.len() && bytes[i] != b'"' {
                i += 1;
            }
            let v = line[val_start..i].to_owned();
            if i < bytes.len() {
                i += 1;
            }
            v
        } else {
            let val_start = i;
            while i < bytes.len() && bytes[i] != b',' {
                i += 1;
            }
            line[val_start..i].trim().to_owned()
        };
        map.insert(key, val);
    }
    map
}

pub(crate) fn parse_hls_master(playlist: &str) -> Option<HlsMaster> {
    if !playlist.contains("#EXT-X-STREAM-INF:") {
        return None;
    }
    let mut audio_tracks = HashMap::new();
    let mut variants = Vec::new();
    let mut lines = playlist.lines().map(str::trim).peekable();

    while let Some(line) = lines.next() {
        if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA:") {
            let attrs = parse_attr_list(rest);
            if attrs.get("TYPE").map(String::as_str) == Some("AUDIO")
                && let (Some(group), Some(uri)) = (attrs.get("GROUP-ID"), attrs.get("URI"))
                && !uri.is_empty()
            {
                audio_tracks
                    .entry(group.clone())
                    .or_insert_with(|| uri.clone());
            }
        } else if let Some(rest) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            let attrs = parse_attr_list(rest);
            let bandwidth = attrs
                .get("BANDWIDTH")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let height = attrs
                .get("RESOLUTION")
                .and_then(|r| r.split('x').nth(1))
                .and_then(|h| h.parse::<u32>().ok())
                .unwrap_or(0);
            let audio_group = attrs.get("AUDIO").cloned();
            let codecs = attrs.get("CODECS").map(String::as_str).unwrap_or("");
            let is_audio_only = height == 0
                && !codecs.is_empty()
                && !codecs.contains("avc")
                && !codecs.contains("hev")
                && !codecs.contains("hvc")
                && !codecs.contains("vp")
                && !codecs.contains("av01");

            // Next non-empty, non-comment line is the variant URI.
            while let Some(next_line) = lines.next() {
                if next_line.is_empty() || next_line.starts_with('#') {
                    continue;
                }
                variants.push(HlsVariant {
                    uri: next_line.to_owned(),
                    bandwidth,
                    height,
                    audio_group,
                    is_audio_only,
                });
                break;
            }
        }
    }

    (!variants.is_empty()).then_some(HlsMaster {
        variants,
        audio_tracks,
    })
}

fn rank_hls_variants(master: &HlsMaster) -> Vec<&HlsVariant> {
    let mut preferred: Vec<&HlsVariant> = master
        .variants
        .iter()
        .filter(|v| v.height > 0 && v.height <= 720)
        .collect();
    preferred.sort_by_key(|v| std::cmp::Reverse((v.height, v.bandwidth)));

    let mut unknown_res: Vec<&HlsVariant> = master
        .variants
        .iter()
        .filter(|v| v.height == 0)
        .collect();
    unknown_res.sort_by_key(|v| std::cmp::Reverse(v.bandwidth));

    let mut high_res: Vec<&HlsVariant> = master
        .variants
        .iter()
        .filter(|v| v.height > 720)
        .collect();
    high_res.sort_by_key(|v| (v.height, v.bandwidth));

    preferred.extend(unknown_res);
    preferred.extend(high_res);
    preferred
}

#[cfg(test)]
fn select_best_variant(master: &HlsMaster) -> Option<&HlsVariant> {
    rank_hls_variants(master).into_iter().next()
}

enum TrackError {
    BudgetExceeded {
        label: &'static str,
        downloaded: u64,
        next_size: Option<u64>,
        limit: u64,
        segments: usize,
    },
    Other(BotError),
}

impl From<BotError> for TrackError {
    fn from(err: BotError) -> Self {
        Self::Other(err)
    }
}

impl From<TrackError> for BotError {
    fn from(err: TrackError) -> Self {
        match err {
            TrackError::BudgetExceeded {
                label,
                downloaded,
                next_size: Some(next_sz),
                limit,
                segments,
            } => BotError::Download(format!(
                "total ukuran segmen {label} melebihi batas maksimum ({}) setelah mengunduh {} ({segments} segmen, segmen berikutnya {})",
                format_bytes(limit),
                format_bytes(downloaded),
                format_bytes(next_sz)
            )),
            TrackError::BudgetExceeded {
                label,
                downloaded,
                next_size: None,
                limit,
                segments,
            } => BotError::Download(format!(
                "total ukuran segmen {label} melebihi batas maksimum ({}) setelah mengunduh {} ({segments} segmen)",
                format_bytes(limit),
                format_bytes(downloaded)
            )),
            TrackError::Other(e) => e,
        }
    }
}

/// Picks a safe local extension for an HLS segment or key without copying wrapper extensions
/// like `.php` or disguised extensions like `.png`/`.jpg` that confuse `ffmpeg`.
fn choose_local_segment_ext(resolved_url: &str, bytes: &[u8], fallback_ext: &str) -> String {
    if fallback_ext == "key" {
        return "key".to_owned();
    }
    if bytes.len() >= 377 && bytes[0] == 0x47 && bytes[188] == 0x47 && bytes[376] == 0x47 {
        return "ts".to_owned();
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        return "mp4".to_owned();
    }
    if bytes.len() >= 12 && (&bytes[4..8] == b"styp" || &bytes[4..8] == b"moof") {
        return "m4s".to_owned();
    }
    if bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return "webm".to_owned();
    }
    if bytes.starts_with(b"ID3") {
        return "mp3".to_owned();
    }
    if bytes.len() >= 7 && bytes[0] == 0xFF && (bytes[1] & 0xF6) == 0xF0 {
        return "aac".to_owned();
    }
    let url_ext = resolved_url
        .split(['?', '#'])
        .next()
        .and_then(|p| p.rsplit_once('.'))
        .map(|(_, e)| e.to_ascii_lowercase());
    if let Some(ref ext) = url_ext
        && matches!(
            ext.as_str(),
            "ts" | "m2ts" | "m4s" | "mp4" | "m4a" | "m4v" | "aac" | "mp3" | "webm" | "fmp4"
        )
    {
        return ext.clone();
    }
    fallback_ext.to_owned()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct HlsSegment {
    extinf: String,
    uri: String,
    map_uri: Option<String>,
    key: Option<(String, String, Option<String>)>, // (method, uri, iv)
    discontinuity: bool,
}

#[derive(Debug, Clone)]
struct HlsMediaPlaylist {
    target_duration: String,
    segments: Vec<HlsSegment>,
}

fn parse_hls_media_playlist(playlist: &str) -> BotResult<HlsMediaPlaylist> {
    let mut target_duration = "10".to_owned();
    let mut current_map: Option<String> = None;
    let mut current_key: Option<(String, String, Option<String>)> = None;
    let mut pending_extinf = String::from("#EXTINF:5.0,");
    let mut discontinuity = false;
    let mut segments = Vec::new();

    for raw in playlist.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
            target_duration = rest.trim().to_owned();
        } else if let Some(rest) = line.strip_prefix("#EXT-X-MAP:") {
            let attrs = parse_attr_list(rest);
            if let Some(u) = attrs.get("URI") {
                current_map = Some(u.clone());
            }
        } else if let Some(rest) = line.strip_prefix("#EXT-X-KEY:") {
            let attrs = parse_attr_list(rest);
            let method = attrs.get("METHOD").map(String::as_str).unwrap_or("NONE");
            if method == "NONE" {
                current_key = None;
            } else if method == "AES-128" {
                let uri = attrs.get("URI").cloned().ok_or_else(|| {
                    BotError::Download("playlist HLS AES-128 tanpa URI kunci".to_owned())
                })?;
                current_key = Some((method.to_owned(), uri, attrs.get("IV").cloned()));
            } else {
                return Err(BotError::Download(format!(
                    "stream HLS terenkripsi ({method}) tidak dapat diunduh"
                )));
            }
        } else if line == "#EXT-X-DISCONTINUITY" {
            discontinuity = true;
        } else if line.starts_with("#EXTINF:") {
            pending_extinf = line.to_owned();
        } else if line.starts_with('#') {
            continue;
        } else {
            segments.push(HlsSegment {
                extinf: std::mem::replace(&mut pending_extinf, "#EXTINF:5.0,".to_owned()),
                uri: line.to_owned(),
                map_uri: current_map.clone(),
                key: current_key.clone(),
                discontinuity,
            });
            discontinuity = false;
            if segments.len() >= MAX_SEGMENTS {
                break;
            }
        }
    }

    if segments.is_empty() {
        return Err(BotError::Download(
            "playlist HLS tidak memiliki segmen media".to_owned(),
        ));
    }

    Ok(HlsMediaPlaylist {
        target_duration,
        segments,
    })
}

fn fetch_hls_track_to_local_m3u8(
    playlist_url: &str,
    playlist_text: &str,
    opts: &HttpOptions,
    dir: &PathBuf,
    tag: &str,
    total_limit: u64,
    budget_remaining: &mut u64,
) -> Result<PathBuf, TrackError> {
    let parsed = parse_hls_media_playlist(playlist_text)?;
    let base_uri: Uri = playlist_url
        .parse()
        .map_err(|_| BotError::Download("URL playlist HLS tidak valid".to_owned()))?;

    let mut seg_opts = opts.clone();
    seg_opts.referer = opts.referer.clone().or_else(|| Some(playlist_url.to_owned()));

    let mut downloaded_files: HashMap<String, String> = HashMap::new();
    let mut local_m3u8 = String::new();
    local_m3u8.push_str("#EXTM3U\n#EXT-X-VERSION:7\n");
    local_m3u8.push_str(&format!("#EXT-X-TARGETDURATION:{}\n", parsed.target_duration));
    local_m3u8.push_str("#EXT-X-MEDIA-SEQUENCE:0\n");

    let mut last_map: Option<String> = None;
    let mut last_key: Option<(String, String, Option<String>)> = None;
    let mut file_seq = 0usize;

    let mut download_local = |remote_raw: &str, fallback_ext: &str, rem: &mut u64| -> Result<String, TrackError> {
        let resolved = resolve_redirect_uri(&base_uri, remote_raw, opts.allow_ip)?.to_string();
        if let Some(existing) = downloaded_files.get(&resolved) {
            return Ok(existing.clone());
        }
        let mut fetch_o = seg_opts.clone();
        fetch_o.max_bytes = (*rem).min(total_limit);
        let res = match fetch_bytes_checked(&resolved, &fetch_o) {
            Ok(r) => r,
            Err(FetchErr::SizeLimit { actual, .. }) => {
                return Err(TrackError::BudgetExceeded {
                    label: "HLS",
                    downloaded: total_limit.saturating_sub(*rem),
                    next_size: actual,
                    limit: total_limit,
                    segments: file_seq,
                });
            }
            Err(FetchErr::Other(e)) => return Err(TrackError::Other(e)),
        };
        if res.body.is_empty() {
            return Err(TrackError::Other(BotError::Download("segmen HLS kosong".to_owned())));
        }
        merge_cookie_jar(&mut seg_opts.initial_cookies, &res.cookie_jar);
        *rem = rem.saturating_sub(res.body.len() as u64);
        let ext = choose_local_segment_ext(&res.final_url, &res.body, fallback_ext);
        file_seq += 1;
        let local_name = format!("{tag}_{file_seq:04}.{ext}");
        std::fs::write(dir.join(&local_name), &res.body)
            .map_err(|e| TrackError::Other(e.into()))?;
        downloaded_files.insert(resolved, local_name.clone());
        Ok(local_name)
    };

    for seg in &parsed.segments {
        if *budget_remaining < 1024 {
            return Err(TrackError::BudgetExceeded {
                label: "HLS",
                downloaded: total_limit.saturating_sub(*budget_remaining),
                next_size: None,
                limit: total_limit,
                segments: file_seq,
            });
        }
        if seg.discontinuity {
            local_m3u8.push_str("#EXT-X-DISCONTINUITY\n");
        }
        if seg.key != last_key {
            if let Some((ref method, ref key_uri, ref iv)) = seg.key {
                let local_key = download_local(key_uri, "key", budget_remaining)?;
                match iv {
                    Some(iv_val) => local_m3u8.push_str(&format!(
                        "#EXT-X-KEY:METHOD={method},URI=\"{local_key}\",IV={iv_val}\n"
                    )),
                    None => local_m3u8.push_str(&format!(
                        "#EXT-X-KEY:METHOD={method},URI=\"{local_key}\"\n"
                    )),
                }
            } else {
                local_m3u8.push_str("#EXT-X-KEY:METHOD=NONE\n");
            }
            last_key = seg.key.clone();
        }
        if seg.map_uri != last_map {
            if let Some(ref map_u) = seg.map_uri {
                let local_map = download_local(map_u, "mp4", budget_remaining)?;
                local_m3u8.push_str(&format!("#EXT-X-MAP:URI=\"{local_map}\"\n"));
            }
            last_map = seg.map_uri.clone();
        }
        let local_seg = download_local(&seg.uri, "ts", budget_remaining)?;
        local_m3u8.push_str(&seg.extinf);
        local_m3u8.push('\n');
        local_m3u8.push_str(&local_seg);
        local_m3u8.push('\n');
    }
    local_m3u8.push_str("#EXT-X-ENDLIST\n");

    let m3u8_path = dir.join(format!("{tag}.m3u8"));
    std::fs::write(&m3u8_path, local_m3u8).map_err(|e| TrackError::Other(e.into()))?;
    Ok(m3u8_path)
}

fn resolve_hls_media_attempt(
    ffmpeg: &str,
    media_url: &str,
    media_text: &str,
    audio_url: Option<&str>,
    audio_only_hint: bool,
    opts: &HttpOptions,
    stem: &str,
    total_limit: u64,
) -> Result<ResolvedStream, TrackError> {
    let tmp_dir = TempDirGuard::new("hls").map_err(TrackError::Other)?;
    let mut budget = total_limit;
    let video_m3u8 = fetch_hls_track_to_local_m3u8(
        media_url,
        media_text,
        opts,
        &tmp_dir.0,
        "v",
        total_limit,
        &mut budget,
    )?;

    let audio_m3u8 = if let Some(a_url) = audio_url {
        let mut a_opts = opts.clone();
        a_opts.referer = opts.referer.clone().or_else(|| Some(media_url.to_owned()));
        if let Ok((a_resp, a_txt)) = fetch_text(a_url, &a_opts) {
            merge_cookie_jar(&mut a_opts.initial_cookies, &a_resp.cookie_jar);
            match fetch_hls_track_to_local_m3u8(
                &a_resp.final_url,
                &a_txt,
                &a_opts,
                &tmp_dir.0,
                "a",
                total_limit,
                &mut budget,
            ) {
                Ok(p) => Some(p),
                Err(budget_err @ TrackError::BudgetExceeded { .. }) => return Err(budget_err),
                Err(TrackError::Other(_)) => None,
            }
        } else {
            None
        }
    } else {
        None
    };

    if audio_only_hint && audio_m3u8.is_none() {
        let out_mp3 = tmp_dir.0.join("out.mp3");
        let mut cmd = Command::new(ffmpeg);
        cmd.current_dir(&tmp_dir.0).args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-protocol_whitelist",
            "file,crypto",
            "-allowed_extensions",
            "ALL",
            "-i",
            &video_m3u8.file_name().unwrap().to_string_lossy(),
            "-vn",
            "-c:a",
            "libmp3lame",
            "-b:a",
            "192k",
            &out_mp3.to_string_lossy(),
            "-y",
        ]);
        let res = run_cli_timeout(&mut cmd, TOOL_TIMEOUT, "ffmpeg hls audio")?;
        if res.status.success()
            && let Ok(bytes) = std::fs::read(&out_mp3)
            && !bytes.is_empty()
        {
            return Ok(ResolvedStream {
                bytes,
                is_audio_only: true,
                mime: "audio/mpeg".to_owned(),
                filename: format!("{stem}.mp3"),
            });
        }
    }

    let out_mp4 = tmp_dir.0.join("out.mp4");
    let v_name = video_m3u8.file_name().unwrap().to_string_lossy().into_owned();
    let out_str = out_mp4.to_string_lossy().into_owned();

    let mut copy_args = vec![
        "-hide_banner",
        "-loglevel",
        "error",
        "-protocol_whitelist",
        "file,crypto",
        "-allowed_extensions",
        "ALL",
        "-i",
        &v_name,
    ];
    let a_name_owned;
    if let Some(ref am) = audio_m3u8 {
        a_name_owned = am.file_name().unwrap().to_string_lossy().into_owned();
        copy_args.extend(["-protocol_whitelist", "file,crypto", "-allowed_extensions", "ALL", "-i", &a_name_owned]);
    }
    copy_args.extend(["-c", "copy", "-movflags", "+faststart", &out_str, "-y"]);

    let copy_ok = run_cli_timeout(
        Command::new(ffmpeg).current_dir(&tmp_dir.0).args(&copy_args),
        TOOL_TIMEOUT,
        "ffmpeg hls",
    )
    .is_ok_and(|o| o.status.success());

    if !copy_ok || std::fs::metadata(&out_mp4).map_or(true, |m| m.len() < 1024) {
        let mut trans_args = vec![
            "-hide_banner",
            "-loglevel",
            "error",
            "-protocol_whitelist",
            "file,crypto",
            "-allowed_extensions",
            "ALL",
            "-i",
            &v_name,
        ];
        let a_name2;
        if let Some(ref am) = audio_m3u8 {
            a_name2 = am.file_name().unwrap().to_string_lossy().into_owned();
            trans_args.extend(["-protocol_whitelist", "file,crypto", "-allowed_extensions", "ALL", "-i", &a_name2]);
        }
        trans_args.extend([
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
            "-c:a",
            "aac",
            "-b:a",
            "128k",
            "-movflags",
            "+faststart",
            &out_str,
            "-y",
        ]);
        let out = run_cli_timeout(
            Command::new(ffmpeg).current_dir(&tmp_dir.0).args(&trans_args),
            TOOL_TIMEOUT,
            "ffmpeg hls encode",
        )?;
        if !out.status.success() {
            return Err(TrackError::Other(BotError::Download(format!(
                "ffmpeg HLS gagal: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ))));
        }
    }

    let bytes = std::fs::read(&out_mp4).map_err(|e| TrackError::Other(e.into()))?;
    if bytes.is_empty() {
        return Err(TrackError::Other(BotError::Download(
            "hasil konversi HLS kosong".to_owned(),
        )));
    }
    Ok(ResolvedStream {
        bytes,
        is_audio_only: false,
        mime: "video/mp4".to_owned(),
        filename: format!("{stem}.mp4"),
    })
}

fn resolve_hls_inner(
    ffmpeg: &str,
    playlist_url: &str,
    initial_body: &str,
    opts: &HttpOptions,
    stem: &str,
    total_limit: u64,
    depth: usize,
) -> Result<ResolvedStream, TrackError> {
    if depth >= MAX_PLAYLIST_DEPTH {
        return Err(TrackError::Other(BotError::Download(
            "kedalaman nested playlist HLS melebihi batas".to_owned(),
        )));
    }

    let Some(master) = parse_hls_master(initial_body) else {
        return resolve_hls_media_attempt(
            ffmpeg,
            playlist_url,
            initial_body,
            None,
            false,
            opts,
            stem,
            total_limit,
        );
    };

    let base_uri: Uri = playlist_url
        .parse()
        .map_err(|_| BotError::Download("URL master HLS tidak valid".to_owned()))?;
    let variants = rank_hls_variants(&master);
    let mut last_err: Option<TrackError> = None;
    let mut skipped_over_budget_height: Option<u32> = None;

    for variant in variants {
        if let Some(failed_h) = skipped_over_budget_height
            && variant.height >= failed_h
            && failed_h > 0
        {
            continue;
        }
        let audio_url = variant
            .audio_group
            .as_ref()
            .and_then(|g| master.audio_tracks.get(g))
            .and_then(|raw_aud| resolve_redirect_uri(&base_uri, raw_aud, opts.allow_ip).ok())
            .map(|u| u.to_string());

        let next_url = resolve_redirect_uri(&base_uri, &variant.uri, opts.allow_ip)?.to_string();
        let mut pl_opts = opts.clone();
        pl_opts.referer = opts.referer.clone().or_else(|| Some(playlist_url.to_owned()));
        let (resp, txt) = match fetch_text(&next_url, &pl_opts) {
            Ok(pair) => pair,
            Err(e) => {
                last_err = Some(TrackError::Other(e));
                continue;
            }
        };
        merge_cookie_jar(&mut pl_opts.initial_cookies, &resp.cookie_jar);

        let attempt = if parse_hls_master(&txt).is_some() {
            resolve_hls_inner(
                ffmpeg,
                &resp.final_url,
                &txt,
                &pl_opts,
                stem,
                total_limit,
                depth + 1,
            )
        } else {
            resolve_hls_media_attempt(
                ffmpeg,
                &resp.final_url,
                &txt,
                audio_url.as_deref(),
                variant.is_audio_only,
                &pl_opts,
                stem,
                total_limit,
            )
        };

        match attempt {
            Ok(stream) => return Ok(stream),
            Err(err @ TrackError::BudgetExceeded { .. }) => {
                if variant.height > 0 {
                    skipped_over_budget_height = Some(
                        skipped_over_budget_height.map_or(variant.height, |h| h.min(variant.height)),
                    );
                }
                last_err = Some(err);
            }
            Err(err) => {
                last_err = Some(err);
            }
        }
    }

    Err(last_err.unwrap_or_else(|| {
        TrackError::Other(BotError::Download(
            "tidak ada varian stream yang cocok pada master HLS".to_owned(),
        ))
    }))
}

pub fn resolve_hls(
    playlist_url: &str,
    initial_body: &str,
    opts: &HttpOptions,
    stem: &str,
) -> BotResult<ResolvedStream> {
    let Some(ffmpeg) = ffmpeg_bin() else {
        return Err(BotError::Download(
            "ffmpeg tidak ditemukan di server untuk memproses stream HLS (.m3u8)".to_owned(),
        ));
    };
    let total_limit = opts.max_bytes.min(MAX_STREAM_TOTAL_BYTES);
    resolve_hls_inner(ffmpeg, playlist_url, initial_body, opts, stem, total_limit, 0)
        .map_err(Into::into)
}

// ---------------------------------------------------------------------------
// DASH (.mpd) parser & downloader
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DashTrackSource {
    SingleUrl(String),
    SegmentUrls {
        init_url: Option<String>,
        segment_urls: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DashTrack {
    pub is_video: bool,
    pub mime: String,
    pub bandwidth: u64,
    pub height: u32,
    pub source: DashTrackSource,
}

fn xml_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

fn xml_attr(tag: &str, name: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let pat = format!("{name}={quote}");
        if let Some(pos) = tag.find(&pat) {
            let start = pos + pat.len();
            if let Some(end) = tag[start..].find(quote) {
                return Some(xml_unescape(&tag[start..start + end]));
            }
        }
    }
    None
}

fn extract_tag_blocks<'a>(xml: &'a str, tag: &str) -> Vec<(&'a str, &'a str)> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut out = Vec::new();
    let mut pos = 0usize;

    while let Some(rel) = xml[pos..].find(&open) {
        let abs = pos + rel;
        let after_name = abs + open.len();
        let next_ch = xml.as_bytes().get(after_name).copied();
        if !matches!(next_ch, Some(b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'/')) {
            pos = after_name;
            continue;
        }
        let Some(gt_rel) = xml[abs..].find('>') else {
            break;
        };
        let tag_end = abs + gt_rel;
        let open_tag = &xml[abs..=tag_end];
        if open_tag.ends_with("/>") {
            out.push((open_tag, ""));
            pos = tag_end + 1;
            continue;
        }
        if let Some(close_rel) = xml[tag_end + 1..].find(&close) {
            let body_end = tag_end + 1 + close_rel;
            out.push((open_tag, &xml[tag_end + 1..body_end]));
            pos = body_end + close.len();
        } else {
            pos = tag_end + 1;
        }
    }
    out
}

fn first_base_url(xml: &str) -> Option<String> {
    let (_, body) = extract_tag_blocks(xml, "BaseURL").into_iter().next()?;
    let trimmed = xml_unescape(body.trim());
    (!trimmed.is_empty()).then_some(trimmed)
}

fn parse_iso8601_duration_secs(raw: &str) -> Option<f64> {
    let s = raw.trim().strip_prefix("PT").or_else(|| raw.trim().strip_prefix('P'))?;
    let body = s.split('T').next_back().unwrap_or(s);
    let mut total = 0.0f64;
    let mut num = String::new();
    for ch in body.chars() {
        if ch.is_ascii_digit() || ch == '.' {
            num.push(ch);
        } else {
            let v: f64 = num.parse().ok()?;
            num.clear();
            match ch {
                'H' => total += v * 3600.0,
                'M' => total += v * 60.0,
                'S' => total += v,
                _ => {}
            }
        }
    }
    (total > 0.0).then_some(total)
}

fn expand_dash_template(
    template: &str,
    rep_id: &str,
    bandwidth: u64,
    number: u64,
    time: u64,
) -> String {
    let mut out = template
        .replace("$RepresentationID$", rep_id)
        .replace("$Bandwidth$", &bandwidth.to_string())
        .replace("$Number$", &number.to_string())
        .replace("$Time$", &time.to_string());

    // Handle padded tokens like $Number%05d$ or $Time%06d$
    for (prefix, val) in [("$Number%0", number), ("$Time%0", time)] {
        while let Some(idx) = out.find(prefix) {
            let rest = &out[idx + prefix.len()..];
            if let Some(end) = rest.find("d$")
                && let Ok(width) = rest[..end].parse::<usize>()
            {
                let formatted = format!("{val:0width$}");
                out.replace_range(idx..idx + prefix.len() + end + 2, &formatted);
            } else {
                break;
            }
        }
    }
    out
}

fn parse_segment_template(
    tpl_tag: &str,
    tpl_body: &str,
    rep_id: &str,
    bandwidth: u64,
    mpd_duration_secs: Option<f64>,
) -> Option<DashTrackSource> {
    let media_tpl = xml_attr(tpl_tag, "media")?;
    let init_tpl = xml_attr(tpl_tag, "initialization")
        .map(|t| expand_dash_template(&t, rep_id, bandwidth, 0, 0));
    let start_num = xml_attr(tpl_tag, "startNumber")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(1);
    let timescale = xml_attr(tpl_tag, "timescale")
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&t| t > 0)
        .unwrap_or(1);

    let mut urls = Vec::new();
    let timeline_blocks = extract_tag_blocks(tpl_body, "SegmentTimeline");
    if let Some((_, tl_body)) = timeline_blocks.first() {
        let mut cur_time = 0u64;
        let mut cur_num = start_num;
        for (s_tag, _) in extract_tag_blocks(tl_body, "S") {
            if let Some(t) = xml_attr(s_tag, "t").and_then(|v| v.parse::<u64>().ok()) {
                cur_time = t;
            }
            let d = xml_attr(s_tag, "d")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            let r = xml_attr(s_tag, "r")
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(0)
                .clamp(0, MAX_SEGMENTS as i64) as u64;
            for _ in 0..=r {
                urls.push(expand_dash_template(&media_tpl, rep_id, bandwidth, cur_num, cur_time));
                cur_num += 1;
                cur_time += d;
                if urls.len() >= MAX_SEGMENTS {
                    break;
                }
            }
            if urls.len() >= MAX_SEGMENTS {
                break;
            }
        }
    } else if let Some(dur) = xml_attr(tpl_tag, "duration").and_then(|s| s.parse::<u64>().ok())
        && dur > 0
    {
        let seg_secs = dur as f64 / timescale as f64;
        let count = mpd_duration_secs
            .map(|total| ((total / seg_secs).ceil() as usize).clamp(1, MAX_SEGMENTS))
            .unwrap_or(1);
        for idx in 0..count {
            let num = start_num + idx as u64;
            let time = (idx as u64) * dur;
            urls.push(expand_dash_template(&media_tpl, rep_id, bandwidth, num, time));
        }
    }

    (!urls.is_empty()).then_some(DashTrackSource::SegmentUrls {
        init_url: init_tpl,
        segment_urls: urls,
    })
}

pub(crate) fn parse_dash_mpd(mpd: &str) -> BotResult<Vec<DashTrack>> {
    let mpd_blocks = extract_tag_blocks(mpd, "MPD");
    let (mpd_tag, mpd_body) = mpd_blocks
        .first()
        .ok_or_else(|| BotError::Download("manifest DASH <MPD> tidak valid".to_owned()))?;
    if xml_attr(mpd_tag, "type").as_deref() == Some("dynamic") {
        return Err(BotError::Download(
            "live stream DASH dinamis belum didukung".to_owned(),
        ));
    }

    let mpd_duration = xml_attr(mpd_tag, "mediaPresentationDuration")
        .as_deref()
        .and_then(parse_iso8601_duration_secs);
    let mpd_base = first_base_url(mpd_body);

    let mut tracks = Vec::new();
    for (ad_tag, ad_body) in extract_tag_blocks(mpd_body, "AdaptationSet") {
        let ad_mime = xml_attr(ad_tag, "mimeType");
        let ad_ct = xml_attr(ad_tag, "contentType");
        let ad_base = first_base_url(ad_body).or_else(|| mpd_base.clone());
        let ad_tpl = extract_tag_blocks(ad_body, "SegmentTemplate").into_iter().next();

        for (rep_tag, rep_body) in extract_tag_blocks(ad_body, "Representation") {
            let mime = xml_attr(rep_tag, "mimeType")
                .or_else(|| ad_mime.clone())
                .unwrap_or_default();
            let is_video = ad_ct.as_deref() == Some("video") || mime.starts_with("video/");
            let is_audio = ad_ct.as_deref() == Some("audio") || mime.starts_with("audio/");
            if !is_video && !is_audio {
                continue;
            }
            let rep_id = xml_attr(rep_tag, "id").unwrap_or_else(|| "0".to_owned());
            let bandwidth = xml_attr(rep_tag, "bandwidth")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let height = xml_attr(rep_tag, "height")
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);
            let rep_base = first_base_url(rep_body).or_else(|| ad_base.clone());

            let source = if let Some((tpl_tag, tpl_body)) =
                extract_tag_blocks(rep_body, "SegmentTemplate")
                    .into_iter()
                    .next()
                    .or(ad_tpl)
            {
                parse_segment_template(tpl_tag, tpl_body, &rep_id, bandwidth, mpd_duration)
            } else if let Some((_, list_body)) =
                extract_tag_blocks(rep_body, "SegmentList").into_iter().next()
            {
                let init_url = extract_tag_blocks(list_body, "Initialization")
                    .into_iter()
                    .next()
                    .and_then(|(t, _)| xml_attr(t, "sourceURL"));
                let segment_urls: Vec<String> = extract_tag_blocks(list_body, "SegmentURL")
                    .into_iter()
                    .filter_map(|(t, _)| xml_attr(t, "media"))
                    .take(MAX_SEGMENTS)
                    .collect();
                (!segment_urls.is_empty()).then_some(DashTrackSource::SegmentUrls {
                    init_url,
                    segment_urls,
                })
            } else {
                rep_base.clone().map(DashTrackSource::SingleUrl)
            };

            if let Some(mut src) = source {
                // Prepend BaseURL when segment URLs are relative and BaseURL is set.
                if let Some(ref base) = rep_base
                    && let DashTrackSource::SegmentUrls {
                        ref mut init_url,
                        ref mut segment_urls,
                    } = src
                {
                    let join_base = |u: &str| {
                        if u.contains("://") || u.starts_with('/') || base.is_empty() {
                            u.to_owned()
                        } else if base.ends_with('/') {
                            format!("{base}{u}")
                        } else {
                            format!("{base}/{u}")
                        }
                    };
                    if let Some(i) = init_url {
                        *i = join_base(i);
                    }
                    for s in segment_urls {
                        *s = join_base(s);
                    }
                }
                tracks.push(DashTrack {
                    is_video,
                    mime,
                    bandwidth,
                    height,
                    source: src,
                });
            }
        }
    }

    if tracks.is_empty() {
        return Err(BotError::Download(
            "tidak ditemukan track video/audio di manifest DASH".to_owned(),
        ));
    }
    Ok(tracks)
}

fn download_dash_track(
    track: &DashTrack,
    base_uri: &Uri,
    opts: &HttpOptions,
    total_limit: u64,
    budget: &mut u64,
) -> Result<Vec<u8>, TrackError> {
    let mut tr_opts = opts.clone();
    tr_opts.referer = opts.referer.clone().or_else(|| Some(base_uri.to_string()));
    let mut out = Vec::new();
    let mut fetched_count = 0usize;

    let mut fetch_part = |u: &str, rem: &mut u64| -> Result<Vec<u8>, TrackError> {
        if *rem < 1024 {
            return Err(TrackError::BudgetExceeded {
                label: "DASH",
                downloaded: total_limit.saturating_sub(*rem),
                next_size: None,
                limit: total_limit,
                segments: fetched_count,
            });
        }
        let resolved = resolve_redirect_uri(base_uri, u, opts.allow_ip)?.to_string();
        tr_opts.max_bytes = (*rem).min(total_limit);
        match fetch_bytes_checked(&resolved, &tr_opts) {
            Ok(res) => {
                merge_cookie_jar(&mut tr_opts.initial_cookies, &res.cookie_jar);
                *rem = rem.saturating_sub(res.body.len() as u64);
                fetched_count += 1;
                Ok(res.body)
            }
            Err(FetchErr::SizeLimit { actual, .. }) => Err(TrackError::BudgetExceeded {
                label: "DASH",
                downloaded: total_limit.saturating_sub(*rem),
                next_size: actual,
                limit: total_limit,
                segments: fetched_count,
            }),
            Err(FetchErr::Other(e)) => Err(TrackError::Other(e)),
        }
    };

    match &track.source {
        DashTrackSource::SingleUrl(u) => {
            out = fetch_part(u, budget)?;
        }
        DashTrackSource::SegmentUrls {
            init_url,
            segment_urls,
        } => {
            for u in init_url.iter().chain(segment_urls.iter()) {
                let part = fetch_part(u, budget)?;
                out.extend_from_slice(&part);
            }
        }
    }
    if out.is_empty() {
        return Err(TrackError::Other(BotError::Download("track DASH kosong".to_owned())));
    }
    Ok(out)
}

pub fn resolve_dash(
    mpd_url: &str,
    mpd_body: &str,
    opts: &HttpOptions,
    stem: &str,
) -> BotResult<ResolvedStream> {
    let tracks = parse_dash_mpd(mpd_body)?;
    let base_uri: Uri = mpd_url
        .parse()
        .map_err(|_| BotError::Download("URL manifest DASH tidak valid".to_owned()))?;

    let mut video_tracks: Vec<&DashTrack> = tracks
        .iter()
        .filter(|t| t.is_video && t.height > 0 && t.height <= 720)
        .collect();
    video_tracks.sort_by_key(|t| std::cmp::Reverse((t.height, t.bandwidth)));
    let mut other_videos: Vec<&DashTrack> = tracks
        .iter()
        .filter(|t| t.is_video && (t.height == 0 || t.height > 720))
        .collect();
    other_videos.sort_by_key(|t| (t.height, t.bandwidth));
    video_tracks.extend(other_videos);

    let audio_track = tracks
        .iter()
        .filter(|t| !t.is_video)
        .max_by_key(|t| (t.mime.contains("mp4"), t.bandwidth));

    let total_limit = opts.max_bytes.min(MAX_STREAM_TOTAL_BYTES);

    if video_tracks.is_empty() {
        let at = audio_track
            .ok_or_else(|| BotError::Download("manifest DASH tidak berisi track".to_owned()))?;
        let mut budget = total_limit;
        let a_bytes = download_dash_track(at, &base_uri, opts, total_limit, &mut budget)?;
        let mime = if at.mime.is_empty() {
            "audio/mp4".to_owned()
        } else {
            at.mime.clone()
        };
        let ext = if mime.contains("mpeg") { "mp3" } else { "m4a" };
        return Ok(ResolvedStream {
            bytes: a_bytes,
            is_audio_only: true,
            mime,
            filename: format!("{stem}.{ext}"),
        });
    }

    let mut last_err: Option<TrackError> = None;
    for vt in video_tracks {
        let mut budget = total_limit;
        let v_bytes = match download_dash_track(vt, &base_uri, opts, total_limit, &mut budget) {
            Ok(b) => b,
            Err(err) => {
                last_err = Some(err);
                continue;
            }
        };
        if let Some(at) = audio_track {
            let a_bytes = match download_dash_track(at, &base_uri, opts, total_limit, &mut budget) {
                Ok(b) => b,
                Err(err @ TrackError::BudgetExceeded { .. }) => {
                    last_err = Some(err);
                    continue;
                }
                Err(_) => Vec::new(),
            };
            if !a_bytes.is_empty() {
                let muxed = mux_video_audio_mp4(&v_bytes, &a_bytes)?;
                return Ok(ResolvedStream {
                    bytes: muxed,
                    is_audio_only: false,
                    mime: "video/mp4".to_owned(),
                    filename: format!("{stem}.mp4"),
                });
            }
        }
        return Ok(ResolvedStream {
            bytes: crate::downloader::media::ensure_mp4_faststart(&v_bytes),
            is_audio_only: false,
            mime: "video/mp4".to_owned(),
            filename: format!("{stem}.mp4"),
        });
    }

    Err(last_err
        .map(Into::into)
        .unwrap_or_else(|| BotError::Download("manifest DASH tidak berisi track".to_owned())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hls_master_and_picks_720p_with_audio_group() {
        let master = "\
#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"English\",URI=\"audio/eng.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360,AUDIO=\"aud\"
360p.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1280x720,AUDIO=\"aud\"
720p.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=6000000,RESOLUTION=1920x1080,AUDIO=\"aud\"
1080p.m3u8
";
        let parsed = parse_hls_master(master).unwrap();
        assert_eq!(parsed.variants.len(), 3);
        let picked = select_best_variant(&parsed).unwrap();
        assert_eq!(picked.uri, "720p.m3u8");
        assert_eq!(picked.height, 720);
        assert_eq!(
            parsed.audio_tracks.get("aud").map(String::as_str),
            Some("audio/eng.m3u8")
        );
    }

    #[test]
    fn parses_hls_media_playlist_with_map_and_key() {
        let media = "\
#EXTM3U
#EXT-X-TARGETDURATION:6
#EXT-X-KEY:METHOD=AES-128,URI=\"https://cdn.example.com/k.key\",IV=0x01
#EXT-X-MAP:URI=\"init.mp4\"
#EXTINF:6.0,
seg0.m4s
#EXTINF:5.5,
seg1.m4s
#EXT-X-ENDLIST
";
        let parsed = parse_hls_media_playlist(media).unwrap();
        assert_eq!(parsed.target_duration, "6");
        assert_eq!(parsed.segments.len(), 2);
        assert_eq!(parsed.segments[0].map_uri.as_deref(), Some("init.mp4"));
        assert_eq!(parsed.segments[0].uri, "seg0.m4s");
    }

    #[test]
    fn parses_dash_mpd_baseurl_and_segment_timeline() {
        let mpd_single = r#"<?xml version="1.0"?>
<MPD type="static" mediaPresentationDuration="PT12S">
  <Period>
    <AdaptationSet mimeType="video/mp4">
      <Representation id="v1" bandwidth="1500000" height="720">
        <BaseURL>DASH_720.mp4</BaseURL>
      </Representation>
    </AdaptationSet>
    <AdaptationSet mimeType="audio/mp4">
      <Representation id="a1" bandwidth="128000">
        <BaseURL>DASH_AUDIO_128.mp4</BaseURL>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;
        let tracks = parse_dash_mpd(mpd_single).unwrap();
        assert_eq!(tracks.len(), 2);
        assert!(tracks[0].is_video);
        assert_eq!(
            tracks[0].source,
            DashTrackSource::SingleUrl("DASH_720.mp4".to_owned())
        );

        let mpd_tpl = r#"<MPD type="static">
  <Period>
    <AdaptationSet contentType="video" mimeType="video/mp4">
      <SegmentTemplate initialization="init-$RepresentationID$.mp4" media="chunk-$RepresentationID$-$Number%03d$.m4s" startNumber="1">
        <SegmentTimeline>
          <S t="0" d="2000" r="2"/>
        </SegmentTimeline>
      </SegmentTemplate>
      <Representation id="720p" bandwidth="2000000" height="720"/>
    </AdaptationSet>
  </Period>
</MPD>"#;
        let t2 = parse_dash_mpd(mpd_tpl).unwrap();
        assert_eq!(
            t2[0].source,
            DashTrackSource::SegmentUrls {
                init_url: Some("init-720p.mp4".to_owned()),
                segment_urls: vec![
                    "chunk-720p-001.m4s".to_owned(),
                    "chunk-720p-002.m4s".to_owned(),
                    "chunk-720p-003.m4s".to_owned(),
                ],
            }
        );
    }

    #[test]
    fn resolves_local_hls_and_dash_streams_via_ffmpeg_when_installed() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::Arc;

        let Some(ffmpeg) = ffmpeg_bin() else {
            return;
        };

        let tmp = TempDirGuard::new("stream_test").unwrap();
        let ts_path = tmp.0.join("seg.ts");
        let mp4_path = tmp.0.join("vid.mp4");
        let m4a_path = tmp.0.join("aud.m4a");

        assert!(
            Command::new(ffmpeg)
                .args([
                    "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=red:s=64x64:d=0.5",
                    "-f", "lavfi", "-i", "anullsrc=r=44100:cl=mono", "-t", "0.5",
                    "-c:v", "libx264", "-c:a", "aac", &ts_path.to_string_lossy(), "-y",
                ])
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new(ffmpeg)
                .args([
                    "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=blue:s=64x64:d=0.5",
                    "-c:v", "libx264", "-pix_fmt", "yuv420p", &mp4_path.to_string_lossy(), "-y",
                ])
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new(ffmpeg)
                .args([
                    "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "anullsrc=r=44100:cl=mono",
                    "-t", "0.5", "-c:a", "aac", &m4a_path.to_string_lossy(), "-y",
                ])
                .status()
                .unwrap()
                .success()
        );

        let ts_bytes = Arc::new(std::fs::read(&ts_path).unwrap());
        let mp4_bytes = Arc::new(std::fs::read(&mp4_path).unwrap());
        let m4a_bytes = Arc::new(std::fs::read(&m4a_path).unwrap());
        let media_m3u8 = "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:0.5,\n/seg.ts\n#EXT-X-ENDLIST\n";
        let mpd_xml = r#"<?xml version="1.0"?><MPD type="static"><Period><AdaptationSet mimeType="video/mp4"><Representation id="v" bandwidth="500000" height="360"><BaseURL>/vid.mp4</BaseURL></Representation></AdaptationSet><AdaptationSet mimeType="audio/mp4"><Representation id="a" bandwidth="64000"><BaseURL>/aud.m4a</BaseURL></Representation></AdaptationSet></Period></MPD>"#;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let ts_c = Arc::clone(&ts_bytes);
        let mp4_c = Arc::clone(&mp4_bytes);
        let m4a_c = Arc::clone(&m4a_bytes);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut s = stream;
                let mut buf = [0u8; 2048];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let body: &[u8] = if req.starts_with("GET /media.m3u8 ") {
                    media_m3u8.as_bytes()
                } else if req.starts_with("GET /seg.ts ") {
                    &ts_c
                } else if req.starts_with("GET /vid.mp4 ") {
                    &mp4_c
                } else if req.starts_with("GET /aud.m4a ") {
                    &m4a_c
                } else {
                    b""
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(body);
            }
        });

        let allow_all = |_: std::net::IpAddr| true;
        let opts = HttpOptions {
            allow_ip: allow_all,
            ..Default::default()
        };

        let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=500000,RESOLUTION=64x64\n/media.m3u8\n";
        let hls_res = resolve_hls(&format!("http://{addr}/master.m3u8"), master, &opts, "test").unwrap();
        assert!(!hls_res.is_audio_only);
        assert_eq!(hls_res.mime, "video/mp4");
        assert!(hls_res.bytes.len() > 12 && &hls_res.bytes[4..8] == b"ftyp");

        let dash_res = resolve_dash(&format!("http://{addr}/manifest.mpd"), mpd_xml, &opts, "test").unwrap();
        assert!(!dash_res.is_audio_only);
        assert_eq!(dash_res.mime, "video/mp4");
        assert!(dash_res.bytes.len() > 12 && &dash_res.bytes[4..8] == b"ftyp");
    }

    #[test]
    fn sniffs_php_and_disguised_segment_extensions_and_falls_back_on_budget() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::Arc;

        // Disguised MPEG-TS packet (0x47 sync bytes at 0, 188, 376) must save as `.ts`, never `.php`/`.png`
        let mut fake_ts = vec![0u8; 400];
        fake_ts[0] = 0x47;
        fake_ts[188] = 0x47;
        fake_ts[376] = 0x47;
        assert_eq!(
            choose_local_segment_ext("https://host/stream.php?seg=1&t=abc", &fake_ts, "ts"),
            "ts"
        );
        assert_eq!(
            choose_local_segment_ext("https://host/chunk_01.png?t=abc", &fake_ts, "ts"),
            "ts"
        );
        assert_eq!(
            choose_local_segment_ext("https://host/key.php?id=1", b"1234567890123456", "key"),
            "key"
        );

        let Some(ffmpeg) = ffmpeg_bin() else {
            return;
        };

        let tmp = TempDirGuard::new("stream_php_test").unwrap();
        let ts_path = tmp.0.join("small.ts");
        assert!(
            Command::new(ffmpeg)
                .args([
                    "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=green:s=64x64:d=0.4",
                    "-f", "lavfi", "-i", "anullsrc=r=44100:cl=mono", "-t", "0.4",
                    "-c:v", "libx264", "-c:a", "aac", &ts_path.to_string_lossy(), "-y",
                ])
                .status()
                .unwrap()
                .success()
        );
        let small_ts = Arc::new(std::fs::read(&ts_path).unwrap());
        let big_payload = Arc::new(vec![0x47u8; 180 * 1024]);
        let token = "tok_test_123";

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let small_c = Arc::clone(&small_ts);
        let big_c = Arc::clone(&big_payload);

        let master = format!(
            "#EXTM3U\n\
             #EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=1280x720\n\
             stream.php?bucket=demo&q=720&t={token}\n\
             #EXT-X-STREAM-INF:BANDWIDTH=500000,RESOLUTION=640x360\n\
             stream.php?bucket=demo&q=360&t={token}\n"
        );
        let master_c = master.clone();

        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut s = stream;
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                let lower = req.to_ascii_lowercase();
                let req_line = req.lines().next().unwrap_or("");
                let has_tok = req_line.contains(&format!("t={token}"));
                let has_cookie = lower.contains("cookie: sid=ok");

                let (status, ctype, body): (&str, &str, Vec<u8>) = if !has_tok {
                    ("403 Forbidden", "text/plain", b"bad token".to_vec())
                } else if req_line.contains("q=master") {
                    ("200 OK", "video/mp4", master_c.as_bytes().to_vec())
                } else if !has_cookie {
                    ("403 Forbidden", "text/plain", b"missing cookie".to_vec())
                } else if req_line.contains("q=720") {
                    let pl = format!(
                        "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:1.0,\nstream.php?seg=big&t={token}\n#EXT-X-ENDLIST\n"
                    );
                    ("200 OK", "application/vnd.apple.mpegurl", pl.into_bytes())
                } else if req_line.contains("q=360") {
                    let pl = format!(
                        "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:0.4,\nstream.php?seg=small&t={token}\n#EXT-X-ENDLIST\n"
                    );
                    ("200 OK", "application/vnd.apple.mpegurl", pl.into_bytes())
                } else if req_line.contains("seg=big") {
                    ("200 OK", "application/octet-stream", big_c.to_vec())
                } else if req_line.contains("seg=small") {
                    ("200 OK", "image/png", small_c.to_vec())
                } else {
                    ("404 Not Found", "text/plain", Vec::new())
                };

                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(&body);
            }
        });

        let allow_all = |_: std::net::IpAddr| true;
        let mut cookie_jar = HashMap::new();
        cookie_jar.insert(
            "127.0.0.1".to_owned(),
            HashMap::from([("sid".to_owned(), "ok".to_owned())]),
        );
        let opts = HttpOptions {
            allow_ip: allow_all,
            initial_cookies: cookie_jar,
            max_bytes: 120 * 1024, // 720p (180 KB) exceeds budget -> falls back to 360p!
            ..Default::default()
        };

        let master_url = format!("http://{addr}/stream.php?bucket=demo&q=master&t={token}");
        let res = resolve_hls(&master_url, &master, &opts, "stream").unwrap();
        assert_eq!(res.mime, "video/mp4");
        assert!(res.bytes.len() > 12 && &res.bytes[4..8] == b"ftyp");

        // When even a single media playlist exceeds budget, error must show real limit (not "0 MB")
        let too_big_pl = format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:1.0,\nstream.php?seg=big&t={token}\n#EXT-X-ENDLIST\n"
        );
        let err = resolve_hls(&master_url, &too_big_pl, &opts, "stream")
            .unwrap_err()
            .to_string();
        assert!(err.contains("total ukuran segmen HLS"), "{err}");
        assert!(err.contains("120.0 KB"), "{err}");
        assert!(!err.contains("(0 MB)"), "{err}");
    }
}
