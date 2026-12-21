//! Zero-API Threads downloader: threadsdl public endpoint -> direct HTML OG meta -> omdown fallback.

use super::http::{
    MAX_MEDIA_BYTES, extract_meta_content, get_bytes, get_text, percent_encode, post_json,
};
use super::media::{MediaItem, ResolvedDownload, ensure_mp4_faststart};
use super::omdown;
use cel_plugin_api::{BotError, BotResult};
use serde_json::Value;

pub fn resolve(url: &str) -> BotResult<ResolvedDownload> {
    if let Ok(res) = resolve_via_threadsdl(url) {
        return Ok(res);
    }
    if let Ok(res) = resolve_via_html(url) {
        return Ok(res);
    }
    omdown::resolve_social(url, "Threads", "Threads", false)
}

fn fetch_threads_media(media_url: &str) -> BotResult<Vec<u8>> {
    let hdrs = [("Referer", "https://www.threadsdl.app/")];
    if let Ok(bytes) = get_bytes(media_url, &hdrs, MAX_MEDIA_BYTES)
        && !bytes.is_empty()
    {
        return Ok(bytes);
    }
    let proxy = format!(
        "https://www.threadsdl.app/api/proxy?url={}",
        percent_encode(media_url)
    );
    get_bytes(&proxy, &hdrs, MAX_MEDIA_BYTES)
}

fn resolve_via_threadsdl(url: &str) -> BotResult<ResolvedDownload> {
    let resp = post_json(
        "https://www.threadsdl.app/api/threads",
        &serde_json::json!({ "url": url }),
        &[
            ("Origin", "https://www.threadsdl.app"),
            ("Referer", "https://www.threadsdl.app/id/"),
        ],
    )?;
    if resp.status >= 400 {
        return Err(BotError::Download(format!("threadsdl HTTP {}", resp.status)));
    }
    let json: Value = serde_json::from_str(&resp.body)?;
    let raw_medias = json["medias"]
        .as_array()
        .ok_or_else(|| BotError::Download("threadsdl medias kosong".to_owned()))?;

    let mut items = Vec::new();
    for m in raw_medias.iter().take(15) {
        if m["mediaType"].as_i64() == Some(2)
            && let Some(u) = m["videos"]
                .as_array()
                .and_then(|v| v.first())
                .and_then(|v| v["url"].as_str())
        {
            if let Ok(raw) = fetch_threads_media(u) {
                items.push(MediaItem {
                    bytes: ensure_mp4_faststart(&raw),
                    is_video: true,
                    mime: Some("video/mp4".to_owned()),
                });
            }
        } else if let Some(u) = m["images"]
            .as_array()
            .and_then(|imgs| imgs.first())
            .and_then(|i| i["url"].as_str())
            .or_else(|| m["cover"].as_str())
            && let Ok(bytes) = fetch_threads_media(u)
        {
            items.push(MediaItem {
                bytes,
                is_video: false,
                mime: None,
            });
        }
    }

    if items.is_empty() {
        return Err(BotError::Download("media Threads tidak ditemukan".to_owned()));
    }

    let author = json["username"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|u| format!("@{u}"));
    let title = json["text"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    Ok(ResolvedDownload {
        platform: "Threads",
        author,
        title,
        items,
        audio_bytes: None,
        audio_is_mp3: false,
        require_audio: false,
    })
}

fn resolve_via_html(url: &str) -> BotResult<ResolvedDownload> {
    let page = get_text(
        url,
        &[
            ("Accept", "text/html,application/xhtml+xml"),
            ("Sec-Fetch-Site", "none"),
        ],
    )?;
    let title = extract_meta_content(&page.body, "og:description")
        .or_else(|| extract_meta_content(&page.body, "og:title"));

    if let Some(vid) = extract_meta_content(&page.body, "og:video")
        && let Ok(raw) = get_bytes(&vid, &[], MAX_MEDIA_BYTES)
    {
        return Ok(ResolvedDownload {
            platform: "Threads",
            author: None,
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

    if let Some(img) = extract_meta_content(&page.body, "og:image")
        && let Ok(bytes) = get_bytes(&img, &[], MAX_MEDIA_BYTES)
    {
        return Ok(ResolvedDownload {
            platform: "Threads",
            author: None,
            title,
            items: vec![MediaItem {
                bytes,
                is_video: false,
                mime: None,
            }],
            audio_bytes: None,
            audio_is_mp3: false,
            require_audio: false,
        });
    }

    Err(BotError::Download("meta Threads kosong".to_owned()))
}
