//! Public web scraper fallback via omdown.site Next.js Server Action (zero API key).

use super::http::{DEFAULT_UA, MAX_MEDIA_BYTES, get_bytes, get_text_fast, post_raw_fast};
use cel_plugin_api::{BotError, BotResult};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const BASE_URL: &str = "https://www.omdown.site";
const FALLBACK_ACTION_ID: &str = "708399a12b89c0c44316117a83426033874649eaec";
const NEXT_ROUTER_STATE_TREE: &str = "%5B%22%22%2C%7B%22children%22%3A%5B%5B%22locale%22%2C%22id%22%2C%22d%22%2Cnull%5D%2C%7B%22children%22%3A%5B%22__PAGE__%22%2C%7B%7D%2Cnull%2Cnull%2C4096%5D%7D%2Cnull%2Cnull%2C4112%5D%7D%2Cnull%2Cnull%2C4112%5D";

struct CachedSession {
    cookies: String,
    action_id: String,
    expires_at: Instant,
}

static SESSION: Mutex<Option<CachedSession>> = Mutex::new(None);

#[derive(Debug, Clone)]
pub struct OmSlide {
    pub url: String,
    pub is_video: bool,
}

#[derive(Debug, Clone)]
pub struct OmFormat {
    pub id: String,
    pub kind: String,
    pub url: String,
}

#[derive(Debug, Clone)]
pub struct OmResult {
    pub title: String,
    pub author: String,
    pub is_carousel: bool,
    pub music_url: Option<String>,
    pub slides: Vec<OmSlide>,
    pub formats: Vec<OmFormat>,
    pub cookies: String,
}

fn init_session() -> BotResult<(String, String)> {
    if let Ok(guard) = SESSION.lock()
        && let Some(s) = guard.as_ref()
        && Instant::now() < s.expires_at
    {
        return Ok((s.cookies.clone(), s.action_id.clone()));
    }

    let page = get_text_fast(&format!("{BASE_URL}/id"), &[])?;
    if page.status >= 400 {
        return Err(BotError::Download(format!(
            "omdown session HTTP {}",
            page.status
        )));
    }
    let cookies = page.set_cookies.join("; ");
    let action_id = discover_action_id(&page.body).unwrap_or_else(|| FALLBACK_ACTION_ID.to_owned());

    if let Ok(mut guard) = SESSION.lock() {
        *guard = Some(CachedSession {
            cookies: cookies.clone(),
            action_id: action_id.clone(),
            expires_at: Instant::now() + Duration::from_secs(3 * 3600),
        });
    }
    Ok((cookies, action_id))
}

fn discover_action_id(html: &str) -> Option<String> {
    let mut from = 0usize;
    let mut scanned = 0usize;
    while let Some(pos) = html[from..].find("/_next/static/chunks/") {
        if scanned >= 12 {
            break;
        }
        let abs = from + pos;
        let tail = &html[abs..];
        let end = tail.find(['"', '\''])?;
        let chunk_url = format!("{BASE_URL}{}", &tail[..end]);
        from = abs + end;
        scanned += 1;
        if let Ok(js) = get_text_fast(&chunk_url, &[])
            && js.body.contains("resolveMediaAction")
            && let Some(id) = find_hex_before_action(&js.body)
        {
            return Some(id);
        }
    }
    None
}

fn find_hex_before_action(js: &str) -> Option<String> {
    let idx = js.find("resolveMediaAction")?;
    let window_start = idx.saturating_sub(140);
    let snippet = &js[window_start..idx];
    for token in snippet.split(['"', '\'']) {
        if (32..=64).contains(&token.len()) && token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(token.to_owned());
        }
    }
    None
}

fn parse_flight_stream(raw: &str) -> HashMap<String, Value> {
    let mut chunks = HashMap::new();
    let bytes = raw.as_bytes();
    let mut pos = 0usize;

    while pos < bytes.len() {
        while pos < bytes.len() && (bytes[pos] == b'\r' || bytes[pos] == b'\n') {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let Some(colon_rel) = raw[pos..].find(':') else {
            break;
        };
        let colon = pos + colon_rel;
        let id = raw[pos..colon].to_owned();
        if raw.as_bytes().get(colon + 1) == Some(&b'T')
            && let Some(comma_rel) = raw[colon + 1..].find(',')
        {
            let comma = colon + 1 + comma_rel;
            let hex_len = &raw[colon + 2..comma];
            if let Ok(len) = usize::from_str_radix(hex_len, 16)
                && comma + 1 + len <= raw.len()
            {
                let text = &raw[comma + 1..comma + 1 + len];
                chunks.insert(id, Value::String(text.to_owned()));
                pos = comma + 1 + len;
                continue;
            }
        }

        let line_end = raw[colon + 1..]
            .find('\n')
            .map_or(raw.len(), |n| colon + 1 + n);
        let content = raw[colon + 1..line_end].trim();
        let val = serde_json::from_str(content).unwrap_or_else(|_| Value::String(content.to_owned()));
        chunks.insert(id, val);
        pos = line_end + 1;
    }
    chunks
}

fn resolve_refs(val: &Value, chunks: &HashMap<String, Value>, depth: usize) -> Value {
    if depth > 16 {
        return val.clone();
    }
    match val {
        Value::String(s) if s == "$undefined" => Value::Null,
        Value::String(s) if s.starts_with('$') => {
            if let Some(target) = chunks.get(&s[1..]) {
                resolve_refs(target, chunks, depth + 1)
            } else {
                val.clone()
            }
        }
        Value::Array(arr) => {
            Value::Array(arr.iter().map(|v| resolve_refs(v, chunks, depth + 1)).collect())
        }
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                out.insert(k.clone(), resolve_refs(v, chunks, depth + 1));
            }
            Value::Object(out)
        }
        _ => val.clone(),
    }
}

fn make_abs(url: &str) -> String {
    if url.starts_with("http://") || url.starts_with("https://") {
        url.to_owned()
    } else if url.starts_with('/') {
        format!("{BASE_URL}{url}")
    } else {
        format!("{BASE_URL}/{url}")
    }
}

fn call_resolve_action(url: &str, platform: &str, cookies: &str, action_id: &str) -> BotResult<super::http::TextResponse> {
    let payload = serde_json::to_string(&[url.trim(), platform, "id"])?;
    let mut hdrs = vec![
        ("Accept", "text/x-component"),
        ("Next-Action", action_id),
        ("Next-Router-State-Tree", NEXT_ROUTER_STATE_TREE),
        ("Origin", BASE_URL),
    ];
    let referer = format!("{BASE_URL}/id");
    hdrs.push(("Referer", referer.as_str()));
    if !cookies.is_empty() {
        hdrs.push(("Cookie", cookies));
    }
    post_raw_fast(
        &referer,
        "text/plain;charset=UTF-8",
        payload.as_bytes(),
        &hdrs,
    )
}

pub fn resolve(url: &str, platform: &str) -> BotResult<OmResult> {
    let cached = SESSION.lock().ok().and_then(|g| {
        g.as_ref()
            .filter(|s| Instant::now() < s.expires_at)
            .map(|s| (s.cookies.clone(), s.action_id.clone()))
    });

    let (mut cookies, resp) = if let Some((c, aid)) = cached {
        let r = call_resolve_action(url, platform, &c, &aid)?;
        (c, r)
    } else if let Ok(r) = call_resolve_action(url, platform, "", FALLBACK_ACTION_ID)
        && r.status < 400
        && r.body.contains("1:")
    {
        if let Ok(mut guard) = SESSION.lock() {
            *guard = Some(CachedSession {
                cookies: r.set_cookies.join("; "),
                action_id: FALLBACK_ACTION_ID.to_owned(),
                expires_at: Instant::now() + Duration::from_secs(3 * 3600),
            });
        }
        (r.set_cookies.join("; "), r)
    } else {
        let (c, aid) = init_session()?;
        let r = call_resolve_action(url, platform, &c, &aid)?;
        (c, r)
    };

    if resp.status >= 400 {
        return Err(BotError::Download(format!("omdown HTTP {}", resp.status)));
    }
    if cookies.is_empty() && !resp.set_cookies.is_empty() {
        cookies = resp.set_cookies.join("; ");
    }

    let chunks = parse_flight_stream(&resp.body);
    let main = chunks
        .get("1")
        .ok_or_else(|| BotError::Download("omdown respons tidak lengkap".to_owned()))?;
    if main["success"].as_bool() == Some(false) {
        let msg = main["error"].as_str().unwrap_or("media ditolak oleh sumber");
        return Err(BotError::Download(msg.to_owned()));
    }

    let data = resolve_refs(&main["data"], &chunks, 0);
    let title = data["title"].as_str().unwrap_or("").to_owned();
    let author = data["author"].as_str().unwrap_or("").to_owned();
    let is_carousel = data["isCarousel"].as_bool().unwrap_or(false);
    let music_url = data["music"]["playUrl"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(make_abs);

    let mut slides = Vec::new();
    if let Some(arr) = data["slides"].as_array() {
        for s in arr {
            let pick = ["downloadUrl", "imageUrl", "url", "previewUrl", "thumbnailUrl"]
                .iter()
                .find_map(|k| s[*k].as_str().filter(|u| !u.is_empty()));
            if let Some(u) = pick {
                slides.push(OmSlide {
                    url: make_abs(u),
                    is_video: s["type"].as_str() == Some("video"),
                });
            }
        }
    }

    let mut formats = Vec::new();
    if let Some(arr) = data["formats"].as_array() {
        for f in arr {
            let Some(raw_dl) = f["downloadUrl"].as_str().filter(|u| !u.is_empty()) else {
                continue;
            };
            if raw_dl == "all-playlist" || raw_dl == "all-slides" {
                continue;
            }
            let mut dl = make_abs(raw_dl);
            if !dl.contains("download=1") {
                dl.push_str(if dl.contains('?') { "&download=1" } else { "?download=1" });
            }
            formats.push(OmFormat {
                id: f["id"].as_str().unwrap_or("").to_owned(),
                kind: f["kind"].as_str().unwrap_or("").to_owned(),
                url: dl,
            });
        }
    }

    Ok(OmResult {
        title,
        author,
        is_carousel,
        music_url,
        slides,
        formats,
        cookies,
    })
}

pub fn download_with_session(url: &str, cookies: &str) -> BotResult<Vec<u8>> {
    let referer = format!("{BASE_URL}/id");
    let mut hdrs = vec![("User-Agent", DEFAULT_UA), ("Referer", referer.as_str())];
    if !cookies.is_empty() {
        hdrs.push(("Cookie", cookies));
    }
    get_bytes(url, &hdrs, MAX_MEDIA_BYTES)
}

pub fn resolve_social(
    url: &str,
    om_platform: &str,
    label: &'static str,
    require_audio: bool,
) -> BotResult<super::media::ResolvedDownload> {
    let om = resolve(url, om_platform)?;
    let cookies = &om.cookies;

    let mut items = Vec::new();
    if !om.slides.is_empty() || om.is_carousel {
        for s in om.slides.iter().take(15) {
            if let Ok(bytes) = download_with_session(&s.url, cookies)
                && !bytes.is_empty()
            {
                items.push(super::media::MediaItem {
                    bytes,
                    is_video: s.is_video,
                    mime: None,
                });
            }
        }
    }

    if items.is_empty() {
        if let Some(v) = om
            .formats
            .iter()
            .find(|f| f.kind == "video" || f.id.contains("video") || f.id.contains("hd") || f.id.contains("sd"))
        {
            let raw = download_with_session(&v.url, cookies)?;
            items.push(super::media::MediaItem {
                bytes: super::media::ensure_mp4_faststart(&raw),
                is_video: true,
                mime: Some("video/mp4".to_owned()),
            });
        } else {
            for img in om
                .formats
                .iter()
                .filter(|f| f.kind == "image" || f.id.starts_with("slide_") || f.id.contains("photo"))
                .take(15)
            {
                if let Ok(bytes) = download_with_session(&img.url, cookies)
                    && !bytes.is_empty()
                {
                    items.push(super::media::MediaItem {
                        bytes,
                        is_video: false,
                        mime: None,
                    });
                }
            }
        }
    }

    if items.is_empty() {
        return Err(BotError::Download(format!(
            "media {label} tidak ditemukan pada tautan tersebut"
        )));
    }

    let mut audio_bytes = None;
    if require_audio {
        let audio_url = om
            .formats
            .iter()
            .find(|f| f.kind == "audio" || f.id.contains("audio"))
            .map(|f| f.url.as_str())
            .or(om.music_url.as_deref());
        if let Some(au) = audio_url
            && let Ok(ab) = download_with_session(au, cookies)
            && !ab.is_empty()
        {
            audio_bytes = Some(ab);
        }
    }

    Ok(super::media::ResolvedDownload {
        platform: label,
        author: (!om.author.is_empty()).then_some(om.author),
        title: (!om.title.is_empty()).then_some(om.title),
        items,
        audio_bytes,
        audio_is_mp3: true,
        require_audio,
    })
}
