//! YouTube downloader (-mp3 / -mp4): optional yt-dlp -> Innertube player -> omdown fallback.

use super::http::{MAX_MEDIA_BYTES, get_bytes_ranged, post_json_fast};
use super::media::{
    MediaItem, ResolvedDownload, TOOL_TIMEOUT, deliver_download, ensure_mp4_faststart,
    extract_mp3_from_bytes, find_binary, mux_video_audio_mp4, run_cli_timeout,
};
use super::omdown;
use crate::ban::BanState;
use crate::throttle::SendThrottle;
use cel_core::messages;
use cel_plugin_api::{BotError, BotMode, BotResult, IncomingMessage, YoutubeFormat};
use cel_store::RuntimeState;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};
use whatsapp_rust::bot::MessageContext;
use whatsapp_rust::prelude::MessageBuilderExt;
use whatsapp_rust::waproto::whatsapp as wa;

const SEARCH_SESSION_TTL: Duration = Duration::from_secs(10 * 60);
const MAX_SEARCH_SESSIONS: usize = 128;
const VIDEO_ID_CACHE_TTL: Duration = Duration::from_secs(30 * 60);
const MAX_VIDEO_ID_CACHE: usize = 128;
const PREFERRED_AUDIO_BITRATE: u64 = 160_000;

static VIDEO_ID_CACHE: LazyLock<Mutex<HashMap<String, (String, Instant)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn cache_get_video_id(query: &str) -> Option<String> {
    let key = query.trim().to_ascii_lowercase();
    let now = Instant::now();
    let mut map = VIDEO_ID_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let (id, ts) = map.get(&key)?;
    if now.saturating_duration_since(*ts) < VIDEO_ID_CACHE_TTL {
        return Some(id.clone());
    }
    map.remove(&key);
    None
}

fn cache_set_video_id(query: &str, video_id: &str) {
    let key = query.trim().to_ascii_lowercase();
    if key.is_empty() || video_id.len() != 11 {
        return;
    }
    let now = Instant::now();
    let mut map = VIDEO_ID_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if map.len() >= MAX_VIDEO_ID_CACHE {
        map.retain(|_, (_, ts)| now.saturating_duration_since(*ts) < VIDEO_ID_CACHE_TTL);
        if map.len() >= MAX_VIDEO_ID_CACHE
            && let Some(oldest) = map
                .iter()
                .min_by_key(|(_, (_, ts))| *ts)
                .map(|(k, _)| k.clone())
        {
            map.remove(&oldest);
        }
    }
    map.insert(key, (video_id.to_owned(), now));
}

pub fn is_not_found_error(err: &BotError) -> bool {
    err.to_string().to_ascii_lowercase().contains("tidak ditemukan")
}

struct TempDirGuard(std::path::PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YtSearchItem {
    pub video_id: String,
    pub title: String,
    pub channel: String,
    pub duration: String,
}

struct YtSearchSession {
    chat_jid: String,
    items: Vec<YtSearchItem>,
    default_format: YoutubeFormat,
    created_at: Instant,
}

static YT_SEARCH_SESSIONS: LazyLock<Mutex<HashMap<String, YtSearchSession>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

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

fn innertube_search_json(query: &str) -> BotResult<Value> {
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
    let resp = post_json_fast(
        "https://www.youtube.com/youtubei/v1/search?prettyPrint=false",
        &payload,
        &[("Origin", "https://www.youtube.com")],
    )?;
    if resp.status >= 400 {
        return Err(BotError::Download(format!("YouTube search HTTP {}", resp.status)));
    }
    Ok(serde_json::from_str(&resp.body)?)
}

fn innertube_search_first_id(query: &str) -> BotResult<String> {
    if let Some(cached) = cache_get_video_id(query) {
        return Ok(cached);
    }
    let root = innertube_search_json(query)?;
    let id = find_first_video_id(&root)
        .ok_or_else(|| BotError::Download(format!("lagu/video '{query}' tidak ditemukan di YouTube")))?;
    cache_set_video_id(query, &id);
    Ok(id)
}

fn extract_yt_text(node: &Value) -> String {
    if let Some(simple) = node["simpleText"].as_str() {
        return simple.trim().to_owned();
    }
    if let Some(runs) = node["runs"].as_array() {
        return runs
            .iter()
            .filter_map(|r| r["text"].as_str())
            .collect::<String>()
            .trim()
            .to_owned();
    }
    String::new()
}

fn collect_video_renderers(
    val: &Value,
    seen: &mut HashSet<String>,
    out: &mut Vec<YtSearchItem>,
    limit: usize,
) {
    if out.len() >= limit {
        return;
    }
    match val {
        Value::Object(map) => {
            if let Some(vr) = map.get("videoRenderer")
                && let Some(id) = vr["videoId"].as_str()
                && id.len() == 11
                && !seen.contains(id)
            {
                let title = extract_yt_text(&vr["title"]);
                if !title.is_empty() {
                    let channel = ["ownerText", "longBylineText", "shortBylineText"]
                        .into_iter()
                        .map(|k| extract_yt_text(&vr[k]))
                        .find(|s| !s.is_empty())
                        .unwrap_or_default();
                    let duration = {
                        let d = extract_yt_text(&vr["lengthText"]);
                        if d.is_empty() { "LIVE".to_owned() } else { d }
                    };
                    seen.insert(id.to_owned());
                    out.push(YtSearchItem {
                        video_id: id.to_owned(),
                        title,
                        channel,
                        duration,
                    });
                    if out.len() >= limit {
                        return;
                    }
                }
            }
            for v in map.values() {
                collect_video_renderers(v, seen, out, limit);
                if out.len() >= limit {
                    return;
                }
            }
        }
        Value::Array(arr) => {
            for v in arr {
                collect_video_renderers(v, seen, out, limit);
                if out.len() >= limit {
                    return;
                }
            }
        }
        _ => {}
    }
}

pub fn search_top(query: &str, limit: usize) -> BotResult<Vec<YtSearchItem>> {
    let root = innertube_search_json(query)?;
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    collect_video_renderers(&root, &mut seen, &mut out, limit.max(1));
    if out.is_empty() {
        return Err(BotError::Download(format!(
            "video '{query}' tidak ditemukan di YouTube"
        )));
    }
    Ok(out)
}

pub fn format_search_list(query: &str, items: &[YtSearchItem], elapsed_secs: f64) -> String {
    let mut lines = vec![
        "*YOUTUBE SEARCH*".to_owned(),
        format!("> _Query: \"{query}\"_"),
        format!("> Speed: {elapsed_secs:.2}s | Ditemukan: {}", items.len()),
        String::new(),
    ];
    for (i, item) in items.iter().enumerate() {
        let title = if item.title.chars().count() > 64 {
            let cut: String = item.title.chars().take(63).collect();
            format!("{cut}…")
        } else {
            item.title.clone()
        };
        let artist = if item.channel.is_empty() {
            "-"
        } else {
            item.channel.as_str()
        };
        lines.push(format!("*{}. {} - {}*", i + 1, title, item.duration));
        lines.push(format!("> 👤 *Artist:* {artist}"));
    }
    lines.push(String::new());
    lines.push("*cth :*".to_owned());
    lines.push("> _Balas *[nomor] -mp3* | *-mp4* untuk download_".to_owned());
    lines.join("\n")
}

pub fn save_search_session(
    message_id: String,
    chat_jid: String,
    items: Vec<YtSearchItem>,
    default_format: YoutubeFormat,
) {
    if message_id.is_empty() || items.is_empty() {
        return;
    }
    let now = Instant::now();
    let mut map = YT_SEARCH_SESSIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    map.retain(|_, s| now.saturating_duration_since(s.created_at) < SEARCH_SESSION_TTL);
    if map.len() >= MAX_SEARCH_SESSIONS {
        if let Some(oldest_key) = map
            .iter()
            .min_by_key(|(_, s)| s.created_at)
            .map(|(k, _)| k.clone())
        {
            map.remove(&oldest_key);
        }
    }
    map.insert(
        message_id,
        YtSearchSession {
            chat_jid,
            items,
            default_format,
            created_at: now,
        },
    );
}

fn lookup_search_session(
    stanza_id: &str,
    chat_jid: &str,
    idx: usize,
) -> Option<(String, YoutubeFormat)> {
    let now = Instant::now();
    let mut map = YT_SEARCH_SESSIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    map.retain(|_, s| now.saturating_duration_since(s.created_at) < SEARCH_SESSION_TTL);
    let session = map.get(stanza_id)?;
    if session.chat_jid != chat_jid {
        return None;
    }
    let item = session.items.get(idx)?;
    Some((
        format!("https://www.youtube.com/watch?v={}", item.video_id),
        session.default_format,
    ))
}

/// Parses replies like `1`, `1 -mp4`, `2 -mp3`, `3 mp3` (1-based index, max 2 tokens).
pub fn parse_selection(
    body: &str,
    max_items: usize,
    default_format: YoutubeFormat,
) -> Option<(usize, YoutubeFormat)> {
    let tokens: Vec<&str> = body.split_whitespace().collect();
    if tokens.is_empty() || tokens.len() > 2 {
        return None;
    }
    let num_str = tokens[0].trim_end_matches('.');
    if num_str.is_empty() || !num_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let one_based: usize = num_str.parse().ok()?;
    if one_based == 0 || one_based > max_items {
        return None;
    }
    let format = match tokens.get(1).map(|s| s.to_ascii_lowercase()).as_deref() {
        None => default_format,
        Some("-mp4" | "--mp4" | "mp4" | "-video" | "--video" | "video") => YoutubeFormat::Mp4,
        Some("-mp3" | "--mp3" | "mp3" | "-audio" | "--audio" | "audio") => YoutubeFormat::Mp3,
        Some(_) => return None,
    };
    Some((one_based - 1, format))
}

fn reply_allowed(incoming: &IncomingMessage, state: &RuntimeState) -> bool {
    match state.mode() {
        BotMode::Public => true,
        BotMode::SelfOnly => incoming.caller.is_owner,
        BotMode::GroupOnly => incoming.caller.is_group || incoming.caller.is_owner,
        BotMode::PrivateOnly => !incoming.caller.is_group || incoming.caller.is_owner,
    }
}

/// Intercepts a reply to a `dl <query>` search list message (`1 -mp4`, `2 -mp3`, or `1`).
pub async fn try_consume_search_reply(
    ctx: &MessageContext,
    incoming: &IncomingMessage,
    state: &RuntimeState,
    ban: &BanState,
    throttle: &SendThrottle,
) -> bool {
    let Some(quoted) = incoming.quoted.as_ref() else {
        return false;
    };
    if quoted.id.is_empty() {
        return false;
    }
    let chat = ctx.info.source.chat.to_string();

    let (count, default_fmt) = {
        let now = Instant::now();
        let mut map = YT_SEARCH_SESSIONS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.retain(|_, s| now.saturating_duration_since(s.created_at) < SEARCH_SESSION_TTL);
        let Some(sess) = map.get(&quoted.id) else {
            return false;
        };
        if sess.chat_jid != chat {
            return false;
        }
        (sess.items.len(), sess.default_format)
    };

    let Some((idx, format)) = parse_selection(&incoming.body, count, default_fmt) else {
        return false;
    };
    if !reply_allowed(incoming, state) {
        return false;
    }
    let Some((watch_url, _)) = lookup_search_session(&quoted.id, &chat, idx) else {
        return false;
    };

    if ban.may_send(&chat, Instant::now()) {
        throttle.wait(&chat).await;
        let _ = ctx.react("⏳").await;
    }

    let resolved = tokio::task::spawn_blocking(move || resolve(&watch_url, format)).await;
    match resolved {
        Ok(Ok(dl)) => {
            match deliver_download(ctx, throttle, ban, dl).await {
                Ok(()) => {
                    let _ = ctx.react("✅").await;
                }
                Err(err) => {
                    let _ = ctx.react("❌").await;
                    let text = messages::error(&format!("Gagal mengirim media: {err}"));
                    let payload = wa::Message::text_with_context(&text, ctx.build_quote_context());
                    let _ = ctx
                        .client
                        .send(whatsapp_rust::SendRequest::new(&ctx.info.source.chat, payload))
                        .await;
                }
            }
        }
        Ok(Err(err)) => {
            let _ = ctx.react("❌").await;
            let text = messages::error(&format!("Gagal mengunduh media: {err}"));
            let payload = wa::Message::text_with_context(&text, ctx.build_quote_context());
            let _ = ctx
                .client
                .send(whatsapp_rust::SendRequest::new(&ctx.info.source.chat, payload))
                .await;
        }
        Err(err) => {
            let _ = ctx.react("❌").await;
            let text = messages::error(&format!("Worker downloader gagal: {err}"));
            let payload = wa::Message::text_with_context(&text, ctx.build_quote_context());
            let _ = ctx
                .client
                .send(whatsapp_rust::SendRequest::new(&ctx.info.source.chat, payload))
                .await;
        }
    }
    true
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
    resolve_with_id(query_or_url, format).map(|(dl, _)| dl)
}

pub fn resolve_audio(query_or_url: &str) -> BotResult<(ResolvedDownload, String)> {
    resolve_with_id(query_or_url, YoutubeFormat::Mp3)
}

fn resolve_with_id(query_or_url: &str, format: YoutubeFormat) -> BotResult<(ResolvedDownload, String)> {
    let t0 = Instant::now();
    let video_id = match extract_video_id(query_or_url) {
        Some(id) => id,
        None => innertube_search_first_id(query_or_url)?,
    };
    let search_ms = t0.elapsed().as_millis();
    let watch_url = format!("https://www.youtube.com/watch?v={video_id}");

    let t1 = Instant::now();
    match resolve_via_innertube(&video_id, format) {
        Ok(res) => {
            tracing::info!(
                video_id = %video_id,
                backend = "innertube",
                search_ms,
                dl_ms = t1.elapsed().as_millis(),
                "yt resolve selesai"
            );
            return Ok((res, video_id));
        }
        Err(err) => {
            tracing::debug!(video_id = %video_id, error = %err, "innertube gagal, lanjut fallback");
        }
    }

    if let Some(bin) = ytdlp_bin() {
        let t2 = Instant::now();
        match resolve_via_ytdlp(bin, &watch_url, format) {
            Ok(res) => {
                tracing::info!(
                    video_id = %video_id,
                    backend = "yt-dlp",
                    search_ms,
                    dl_ms = t2.elapsed().as_millis(),
                    "yt resolve selesai"
                );
                return Ok((res, video_id));
            }
            Err(err) => {
                tracing::debug!(video_id = %video_id, error = %err, "yt-dlp gagal, lanjut omdown");
            }
        }
    }

    let t3 = Instant::now();
    let res = resolve_via_omdown(&watch_url, format)?;
    tracing::info!(
        video_id = %video_id,
        backend = "omdown",
        search_ms,
        dl_ms = t3.elapsed().as_millis(),
        "yt resolve selesai"
    );
    Ok((res, video_id))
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
    let dir = TempDirGuard(std::env::temp_dir().join(format!("cel_ytdlp_{pid}_{seq}")));
    std::fs::create_dir_all(&dir.0)?;
    let out_tmpl = match format {
        YoutubeFormat::Mp3 => dir.0.join("audio.%(ext)s").to_string_lossy().into_owned(),
        YoutubeFormat::Mp4 => dir.0.join("video.mp4").to_string_lossy().into_owned(),
    };

    let status = match format {
        YoutubeFormat::Mp3 => run_cli_timeout(
            Command::new(bin).args([
                "-f",
                "ba[ext=m4a][abr<=160]/ba[ext=m4a]/ba[abr<=160]/ba",
                "--no-warnings",
                "--no-playlist",
                "--concurrent-fragments",
                "4",
                "--match-filter",
                "!is_live",
                "--max-filesize",
                "80M",
                "-o",
                &out_tmpl,
                watch_url,
            ]),
            TOOL_TIMEOUT,
            "yt-dlp",
        )?,
        YoutubeFormat::Mp4 => run_cli_timeout(
            Command::new(bin).args([
                "-f",
                "bv*[ext=mp4][height<=720]+ba[ext=m4a]/b[ext=mp4][height<=720]/b[height<=720]",
                "--merge-output-format",
                "mp4",
                "--no-warnings",
                "--no-playlist",
                "--concurrent-fragments",
                "4",
                "--match-filter",
                "!is_live",
                "--max-filesize",
                "80M",
                "-o",
                &out_tmpl,
                watch_url,
            ]),
            TOOL_TIMEOUT,
            "yt-dlp",
        )?,
    };

    if !status.status.success() {
        return Err(BotError::Download("yt-dlp gagal".to_owned()));
    }
    let out_path = std::fs::read_dir(&dir.0)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) != Some("part"))
        .ok_or_else(|| BotError::Download("output yt-dlp kosong".to_owned()))?;
    let bytes = std::fs::read(&out_path)?;
    if bytes.is_empty() {
        return Err(BotError::Download("output yt-dlp kosong".to_owned()));
    }

    match format {
        YoutubeFormat::Mp3 => {
            let (audio, is_mp3) = if is_mp3_bytes(&bytes) {
                (bytes, true)
            } else if is_mp4_audio_bytes(&bytes) {
                (bytes, false)
            } else {
                let ext = out_path
                    .extension()
                    .and_then(|s| s.to_str())
                    .unwrap_or("webm");
                match extract_mp3_from_bytes(&bytes, ext) {
                    Ok(mp3) => (mp3, true),
                    Err(_) => (bytes, false),
                }
            };
            Ok(ResolvedDownload {
                platform: "YouTube MP3",
                author: None,
                title: Some(watch_url.to_owned()),
                items: Vec::new(),
                audio_bytes: Some(audio),
                audio_is_mp3: is_mp3,
                require_audio: false,
            })
        }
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
        let Ok(resp) = post_json_fast(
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

fn pick_best_audio_url(adaptive: Option<&Vec<Value>>) -> Option<&str> {
    let pick_from = |prefix: &str| -> Option<&str> {
        let candidates: Vec<&Value> = adaptive
            .into_iter()
            .flatten()
            .filter(|f| {
                f["mimeType"].as_str().is_some_and(|m| m.starts_with(prefix))
                    && f["url"].as_str().is_some()
            })
            .collect();
        // Prefer standard ~128kbps (itag 140) or highest <= 160kbps for fast downloads & WA uploads.
        candidates
            .iter()
            .copied()
            .find(|f| prefix == "audio/mp4" && f["itag"].as_u64() == Some(140))
            .or_else(|| {
                candidates
                    .iter()
                    .copied()
                    .filter(|f| f["bitrate"].as_u64().unwrap_or(0) <= PREFERRED_AUDIO_BITRATE)
                    .max_by_key(|f| f["bitrate"].as_u64().unwrap_or(0))
            })
            .or_else(|| {
                candidates
                    .iter()
                    .copied()
                    .min_by_key(|f| f["bitrate"].as_u64().unwrap_or(u64::MAX))
            })
            .and_then(|f| f["url"].as_str())
    };
    pick_from("audio/mp4").or_else(|| pick_from("audio/"))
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
            let best_audio = pick_best_audio_url(adaptive)
                .ok_or_else(|| BotError::Download("stream audio YouTube tidak tersedia".to_owned()))?;

            let raw = get_bytes_ranged(best_audio, &[], MAX_MEDIA_BYTES)?;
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
                && let Ok(raw) = get_bytes_ranged(url, &[], MAX_MEDIA_BYTES)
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

            let v_bytes = get_bytes_ranged(v_url, &[], MAX_MEDIA_BYTES)?;
            let a_bytes = get_bytes_ranged(a_url, &[], MAX_MEDIA_BYTES)?;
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
    use super::*;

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

    #[test]
    fn extracts_top_video_renderers_and_dedups() {
        let json: Value = serde_json::json!({
            "contents": [
                {
                    "videoRenderer": {
                        "videoId": "abcdefghijk",
                        "title": { "runs": [{ "text": "Vivarium" }] },
                        "ownerText": { "runs": [{ "text": "Channel A" }] },
                        "lengthText": { "simpleText": "03:45" }
                    }
                },
                {
                    "videoRenderer": {
                        "videoId": "abcdefghijk",
                        "title": { "simpleText": "Duplicate" }
                    }
                },
                {
                    "videoRenderer": {
                        "videoId": "12345678901",
                        "title": { "simpleText": "Vivarium Cover" },
                        "shortBylineText": { "runs": [{ "text": "Channel B" }] }
                    }
                }
            ]
        });
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        collect_video_renderers(&json, &mut seen, &mut out, 5);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].video_id, "abcdefghijk");
        assert_eq!(out[0].channel, "Channel A");
        assert_eq!(out[0].duration, "03:45");
        assert_eq!(out[1].video_id, "12345678901");
        assert_eq!(out[1].duration, "LIVE");
    }

    #[test]
    fn parses_search_selection_and_sessions() {
        assert_eq!(
            parse_selection("1 -mp4", 5, YoutubeFormat::Mp3),
            Some((0, YoutubeFormat::Mp4))
        );
        assert_eq!(
            parse_selection("2 -mp3", 5, YoutubeFormat::Mp4),
            Some((1, YoutubeFormat::Mp3))
        );
        assert_eq!(
            parse_selection("3", 5, YoutubeFormat::Mp4),
            Some((2, YoutubeFormat::Mp4))
        );
        assert_eq!(
            parse_selection("5. mp3", 5, YoutubeFormat::Mp4),
            Some((4, YoutubeFormat::Mp3))
        );
        assert_eq!(parse_selection("6 -mp4", 5, YoutubeFormat::Mp4), None);
        assert_eq!(parse_selection("0 -mp4", 5, YoutubeFormat::Mp4), None);
        assert_eq!(parse_selection("1 orang datang", 5, YoutubeFormat::Mp4), None);
        assert_eq!(parse_selection("mantap", 5, YoutubeFormat::Mp4), None);

        save_search_session(
            "YT-TEST-MSG-1".to_owned(),
            "123@g.us".to_owned(),
            vec![YtSearchItem {
                video_id: "abcdefghijk".to_owned(),
                title: "Vivarium".to_owned(),
                channel: "Ado".to_owned(),
                duration: "04:01".to_owned(),
            }],
            YoutubeFormat::Mp4,
        );
        assert_eq!(
            lookup_search_session("YT-TEST-MSG-1", "123@g.us", 0),
            Some((
                "https://www.youtube.com/watch?v=abcdefghijk".to_owned(),
                YoutubeFormat::Mp4
            ))
        );
        assert_eq!(lookup_search_session("YT-TEST-MSG-1", "other@g.us", 0), None);
    }
}
