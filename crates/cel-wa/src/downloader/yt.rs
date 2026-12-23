//! Zero-API YouTube downloader (-mp3 / -mp4): optional yt-dlp -> Innertube player -> omdown fallback.

use super::http::{MAX_MEDIA_BYTES, get_bytes, post_json};
use super::media::{
    MediaItem, ResolvedDownload, ensure_mp4_faststart, extract_mp3_from_bytes, find_binary,
    mux_video_audio_mp4,
};
use super::omdown;
use cel_plugin_api::{BotError, BotResult, YoutubeFormat};
use serde_json::Value;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

static YTDLP_BIN: OnceLock<Option<String>> = OnceLock::new();
static YTDLP_SEQ: AtomicU64 = AtomicU64::new(1);

fn ytdlp_bin() -> Option<&'static str> {
    YTDLP_BIN
        .get_or_init(|| find_binary("yt-dlp", "YTDLP_PATH"))
        .as_deref()
}

pub fn extract_video_id(input: &str) -> Option<String> {
    let s = input.trim();
    for marker in ["youtu.be/", "/shorts/", "/live/", "/embed/"] {
        if let Some(pos) = s.find(marker) {
            let rest = &s[pos + marker.len()..];
            let id: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            if id.len() == 11 {
                return Some(id);
            }
        }
    }
    if s.contains("youtube.com")
        && let Some(pos) = s.find("v=")
    {
        let rest = &s[pos + 2..];
        let id: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if id.len() == 11 {
            return Some(id);
        }
    }
    None
}

fn innertube_search_first_id(query: &str) -> BotResult<String> {
    let payload = serde_json::json!({
        "context": {
            "client": {
                "clientName": "WEB",
                "clientVersion": "2.20250312.04.00",
                "hl": "id",
                "gl": "ID"
            }
        },
        "query": query
    });
    let resp = post_json(
        "https://www.youtube.com/youtubei/v1/search?prettyPrint=false",
        &payload,
        &[("Origin", "https://www.youtube.com")],
    )?;
    if resp.status >= 400 {
        return Err(BotError::Download(format!("YouTube search HTTP {}", resp.status)));
    }
    let root: Value = serde_json::from_str(&resp.body)?;
    find_first_video_id(&root)
        .ok_or_else(|| BotError::Download(format!("lagu/video '{query}' tidak ditemukan di YouTube")))
}

fn find_first_video_id(val: &Value) -> Option<String> {
    match val {
        Value::Object(map) => {
            if let Some(vr) = map.get("videoRenderer")
                && let Some(id) = vr["videoId"].as_str()
                && id.len() == 11
            {
                return Some(id.to_owned());
            }
            for v in map.values() {
                if let Some(id) = find_first_video_id(v) {
                    return Some(id);
                }
            }
            None
        }
        Value::Array(arr) => arr.iter().find_map(find_first_video_id),
        _ => None,
    }
}

pub fn resolve(query_or_url: &str, format: YoutubeFormat) -> BotResult<ResolvedDownload> {
    let video_id = match extract_video_id(query_or_url) {
        Some(id) => id,
        None => innertube_search_first_id(query_or_url)?,
    };
    let watch_url = format!("https://www.youtube.com/watch?v={video_id}");

    if let Ok(res) = resolve_via_innertube(&video_id, format) {
        return Ok(res);
    }

    if let Some(bin) = ytdlp_bin()
        && let Ok(res) = resolve_via_ytdlp(bin, &watch_url, format)
    {
        return Ok(res);
    }

    resolve_via_omdown(&watch_url, format)
}

fn is_mp3_bytes(bytes: &[u8]) -> bool {
    bytes.starts_with(b"ID3")
        || bytes.starts_with(&[0xFF, 0xFB])
        || bytes.starts_with(&[0xFF, 0xF3])
        || bytes.starts_with(&[0xFF, 0xF2])
}

fn is_mp4_audio_bytes(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && &bytes[4..8] == b"ftyp"
}

fn resolve_via_ytdlp(bin: &str, watch_url: &str, format: YoutubeFormat) -> BotResult<ResolvedDownload> {
    let seq = YTDLP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let ext = match format {
        YoutubeFormat::Mp3 => "mp3",
        YoutubeFormat::Mp4 => "mp4",
    };
    let out_path = std::env::temp_dir().join(format!("cel_ytdlp_{pid}_{seq}.{ext}"));
    let out_str = out_path.to_string_lossy().into_owned();

    let status = match format {
        YoutubeFormat::Mp3 => Command::new(bin)
            .args([
                "-x",
                "--audio-format",
                "mp3",
                "--audio-quality",
                "0",
                "--no-playlist",
                "--max-filesize",
                "80M",
                "-o",
                &out_str,
                watch_url,
            ])
            .output()?,
        YoutubeFormat::Mp4 => Command::new(bin)
            .args([
                "-f",
                "bv*[ext=mp4][height<=720]+ba[ext=m4a]/b[ext=mp4][height<=720]/b[height<=720]",
                "--merge-output-format",
                "mp4",
                "--no-playlist",
                "--max-filesize",
                "80M",
                "-o",
                &out_str,
                watch_url,
            ])
            .output()?,
    };

    if !status.status.success() || !out_path.exists() {
        let _ = std::fs::remove_file(&out_path);
        return Err(BotError::Download("yt-dlp gagal".to_owned()));
    }
    let bytes = std::fs::read(&out_path)?;
    let _ = std::fs::remove_file(&out_path);
    if bytes.is_empty() {
        return Err(BotError::Download("output yt-dlp kosong".to_owned()));
    }

    match format {
        YoutubeFormat::Mp3 => Ok(ResolvedDownload {
            platform: "YouTube MP3",
            author: None,
            title: Some(watch_url.to_owned()),
            items: Vec::new(),
            audio_bytes: Some(bytes),
            audio_is_mp3: true,
            require_audio: false,
        }),
        YoutubeFormat::Mp4 => Ok(ResolvedDownload {
            platform: "YouTube MP4",
            author: None,
            title: Some(watch_url.to_owned()),
            items: vec![MediaItem {
                bytes: ensure_mp4_faststart(&bytes),
                is_video: true,
                mime: Some("video/mp4".to_owned()),
            }],
            audio_bytes: None,
            audio_is_mp3: false,
            require_audio: false,
        }),
    }
}

fn innertube_player(video_id: &str) -> BotResult<Value> {
    let clients = [
        ("IOS", "20.10.4", "iPhone16,2"),
        ("ANDROID_VR", "1.60.19", "Quest 3"),
    ];
    for (name, ver, model) in clients {
        let payload = serde_json::json!({
            "context": {
                "client": {
                    "clientName": name,
                    "clientVersion": ver,
                    "deviceModel": model,
                    "hl": "en",
                    "gl": "US"
                }
            },
            "videoId": video_id,
            "contentCheckOk": true,
            "racyCheckOk": true
        });
        let Ok(resp) = post_json(
            "https://www.youtube.com/youtubei/v1/player?prettyPrint=false",
            &payload,
            &[("Origin", "https://www.youtube.com")],
        ) else {
            continue;
        };
        if resp.status >= 400 {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(&resp.body)
            && v["playabilityStatus"]["status"].as_str() == Some("OK")
            && (v["streamingData"]["formats"].is_array()
                || v["streamingData"]["adaptiveFormats"].is_array())
        {
            return Ok(v);
        }
    }
    Err(BotError::Download("Innertube player tidak mengembalikan stream".to_owned()))
}

fn resolve_via_innertube(video_id: &str, format: YoutubeFormat) -> BotResult<ResolvedDownload> {
    let player = innertube_player(video_id)?;
    let title = player["videoDetails"]["title"]
        .as_str()
        .map(ToOwned::to_owned);
    let author = player["videoDetails"]["author"]
        .as_str()
        .map(ToOwned::to_owned);

    let formats = player["streamingData"]["formats"].as_array();
    let adaptive = player["streamingData"]["adaptiveFormats"].as_array();

    match format {
        YoutubeFormat::Mp3 => {
            let best_audio = adaptive
                .into_iter()
                .flatten()
                .filter(|f| {
                    f["mimeType"].as_str().is_some_and(|m| m.starts_with("audio/mp4"))
                        && f["url"].as_str().is_some()
                })
                .max_by_key(|f| f["bitrate"].as_u64().unwrap_or(0))
                .or_else(|| {
                    adaptive
                        .into_iter()
                        .flatten()
                        .filter(|f| {
                            f["mimeType"].as_str().is_some_and(|m| m.starts_with("audio/"))
                                && f["url"].as_str().is_some()
                        })
                        .max_by_key(|f| f["bitrate"].as_u64().unwrap_or(0))
                })
                .and_then(|f| f["url"].as_str())
                .ok_or_else(|| BotError::Download("stream audio YouTube tidak tersedia".to_owned()))?;

            let raw = get_bytes(best_audio, &[], MAX_MEDIA_BYTES)?;
            let (audio, is_mp3) = if is_mp3_bytes(&raw) {
                (raw, true)
            } else if is_mp4_audio_bytes(&raw) {
                (raw, false)
            } else {
                match extract_mp3_from_bytes(&raw, "webm") {
                    Ok(mp3) => (mp3, true),
                    Err(_) => (raw, false),
                }
            };
            Ok(ResolvedDownload {
                platform: "YouTube MP3",
                author,
                title,
                items: Vec::new(),
                audio_bytes: Some(audio),
                audio_is_mp3: is_mp3,
                require_audio: false,
            })
        }
        YoutubeFormat::Mp4 => {
            // Prefer progressive MP4 first (zero muxing needed)
            if let Some(url) = formats
                .into_iter()
                .flatten()
                .filter(|f| {
                    f["mimeType"].as_str().is_some_and(|m| m.starts_with("video/mp4"))
                        && f["url"].as_str().is_some()
                })
                .max_by_key(|f| f["height"].as_u64().unwrap_or(0))
                .and_then(|f| f["url"].as_str())
                && let Ok(raw) = get_bytes(url, &[], MAX_MEDIA_BYTES)
            {
                return Ok(ResolvedDownload {
                    platform: "YouTube MP4",
                    author,
                    title,
                    items: vec![MediaItem {
                        bytes: ensure_mp4_faststart(&raw),
                        is_video: true,
                        mime: Some("video/mp4".to_owned()),
                    }],
                    audio_bytes: None,
                    audio_is_mp3: false,
                    require_audio: false,
                });
            }

            // Otherwise mux <=720p H.264/MP4 adaptive video + best audio via ffmpeg
            let v_url = adaptive
                .into_iter()
                .flatten()
                .filter(|f| {
                    f["mimeType"].as_str().is_some_and(|m| m.starts_with("video/mp4"))
                        && f["height"].as_u64().unwrap_or(9999) <= 720
                        && f["url"].as_str().is_some()
                })
                .max_by_key(|f| f["height"].as_u64().unwrap_or(0))
                .and_then(|f| f["url"].as_str())
                .ok_or_else(|| BotError::Download("stream video YouTube tidak tersedia".to_owned()))?;
            let a_url = adaptive
                .into_iter()
                .flatten()
                .filter(|f| {
                    f["mimeType"].as_str().is_some_and(|m| m.starts_with("audio/mp4"))
                        && f["url"].as_str().is_some()
                })
                .max_by_key(|f| f["bitrate"].as_u64().unwrap_or(0))
                .and_then(|f| f["url"].as_str())
                .ok_or_else(|| BotError::Download("stream audio YouTube tidak tersedia".to_owned()))?;

            let v_bytes = get_bytes(v_url, &[], MAX_MEDIA_BYTES)?;
            let a_bytes = get_bytes(a_url, &[], MAX_MEDIA_BYTES)?;
            let muxed = mux_video_audio_mp4(&v_bytes, &a_bytes)?;

            Ok(ResolvedDownload {
                platform: "YouTube MP4",
                author,
                title,
                items: vec![MediaItem {
                    bytes: muxed,
                    is_video: true,
                    mime: Some("video/mp4".to_owned()),
                }],
                audio_bytes: None,
                audio_is_mp3: false,
                require_audio: false,
            })
        }
    }
}

fn resolve_via_omdown(watch_url: &str, format: YoutubeFormat) -> BotResult<ResolvedDownload> {
    let om = omdown::resolve(watch_url, "YouTube")?;
    let cookies = &om.cookies;
    let title = (!om.title.is_empty()).then_some(om.title);
    let author = (!om.author.is_empty()).then_some(om.author);

    match format {
        YoutubeFormat::Mp3 => {
            let fmt = om
                .formats
                .iter()
                .find(|f| f.kind == "audio" || f.id.contains("mp3") || f.id.contains("audio"))
                .ok_or_else(|| BotError::Download("format MP3 YouTube tidak ditemukan".to_owned()))?;
            let raw = omdown::download_with_session(&fmt.url, cookies)?;
            let (audio, is_mp3) = if is_mp3_bytes(&raw) {
                (raw, true)
            } else if is_mp4_audio_bytes(&raw) {
                (raw, false)
            } else {
                let mp3 = extract_mp3_from_bytes(&raw, "mp3").unwrap_or(raw);
                let flag = is_mp3_bytes(&mp3);
                (mp3, flag)
            };
            Ok(ResolvedDownload {
                platform: "YouTube MP3",
                author,
                title,
                items: Vec::new(),
                audio_bytes: Some(audio),
                audio_is_mp3: is_mp3,
                require_audio: false,
            })
        }
        YoutubeFormat::Mp4 => {
            let fmt = om
                .formats
                .iter()
                .find(|f| f.kind == "video" || f.id.contains("mp4") || f.id.contains("720") || f.id.contains("360"))
                .ok_or_else(|| BotError::Download("format MP4 YouTube tidak ditemukan".to_owned()))?;
            let raw = omdown::download_with_session(&fmt.url, cookies)?;
            Ok(ResolvedDownload {
                platform: "YouTube MP4",
                author,
                title,
                items: vec![MediaItem {
                    bytes: ensure_mp4_faststart(&raw),
                    is_video: true,
                    mime: Some("video/mp4".to_owned()),
                }],
                audio_bytes: None,
                audio_is_mp3: false,
                require_audio: false,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::extract_video_id;

    #[test]
    fn parses_youtube_video_ids() {
        assert_eq!(
            extract_video_id("https://www.youtube.com/watch?v=kJQP7kiw5Fk&t=12s"),
            Some("kJQP7kiw5Fk".to_owned())
        );
        assert_eq!(
            extract_video_id("https://youtu.be/kJQP7kiw5Fk"),
            Some("kJQP7kiw5Fk".to_owned())
        );
        assert_eq!(
            extract_video_id("https://www.youtube.com/shorts/dQw4w9WgXcQ"),
            Some("dQw4w9WgXcQ".to_owned())
        );
        assert_eq!(extract_video_id("night dancer imase"), None);
    }
}
