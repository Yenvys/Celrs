//! Zero-API Twitter/X downloader: fxtwitter -> vxtwitter -> syndication -> omdown fallback.

use super::http::{MAX_MEDIA_BYTES, get_bytes, get_text, resolve_redirect_url};
use super::media::{MediaItem, ResolvedDownload, ensure_mp4_faststart};
use super::omdown;
use cel_plugin_api::{BotError, BotResult};
use serde_json::Value;

pub fn resolve(url: &str) -> BotResult<ResolvedDownload> {
    let clean_url = if url.contains("t.co/") {
        resolve_redirect_url(url)
    } else {
        url.to_owned()
    };

    if let Some((user, id)) = extract_status(&clean_url) {
        if let Ok(res) = resolve_via_fx(&user, &id) {
            return Ok(res);
        }
        if let Ok(res) = resolve_via_vx(&user, &id) {
            return Ok(res);
        }
        if let Ok(res) = resolve_via_syndication(&id) {
            return Ok(res);
        }
    }

    omdown::resolve_social(&clean_url, "X", "Twitter / X", false)
}

pub fn extract_status(url: &str) -> Option<(String, String)> {
    let idx = url.find("/status/")?;
    let before = &url[..idx];
    let user = before.rsplit('/').next().unwrap_or("i").to_owned();
    let after = &url[idx + "/status/".len()..];
    let id: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
    (!id.is_empty()).then_some((user, id))
}

fn resolve_via_fx(user: &str, id: &str) -> BotResult<ResolvedDownload> {
    let resp = get_text(&format!("https://api.fxtwitter.com/{user}/status/{id}"), &[])?;
    if resp.status >= 400 {
        return Err(BotError::Download(format!("fxtwitter HTTP {}", resp.status)));
    }
    let json: Value = serde_json::from_str(&resp.body)?;
    let tweet = &json["tweet"];
    let author = tweet["author"]["screen_name"]
        .as_str()
        .map(|s| format!("@{s}"));
    let title = tweet["text"].as_str().map(ToOwned::to_owned);

    let mut items = Vec::new();
    if let Some(all) = tweet["media"]["all"].as_array() {
        for m in all.iter().take(15) {
            let Some(u) = m["url"].as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            let is_video = matches!(m["type"].as_str(), Some("video" | "gif"));
            if let Ok(raw) = get_bytes(u, &[], MAX_MEDIA_BYTES)
                && !raw.is_empty()
            {
                items.push(MediaItem {
                    bytes: if is_video { ensure_mp4_faststart(&raw) } else { raw },
                    is_video,
                    mime: is_video.then(|| "video/mp4".to_owned()),
                });
            }
        }
    }
    if items.is_empty() {
        return Err(BotError::Download("fxtwitter tidak menemukan media".to_owned()));
    }

    Ok(ResolvedDownload {
        platform: "Twitter / X",
        author,
        title,
        items,
        audio_bytes: None,
        audio_is_mp3: false,
        require_audio: false,
    })
}

fn resolve_via_vx(user: &str, id: &str) -> BotResult<ResolvedDownload> {
    let resp = get_text(&format!("https://api.vxtwitter.com/{user}/status/{id}"), &[])?;
    if resp.status >= 400 {
        return Err(BotError::Download(format!("vxtwitter HTTP {}", resp.status)));
    }
    let json: Value = serde_json::from_str(&resp.body)?;
    let author = json["user_screen_name"].as_str().map(|s| format!("@{s}"));
    let title = json["text"].as_str().map(ToOwned::to_owned);

    let mut items = Vec::new();
    if let Some(arr) = json["media_extended"].as_array() {
        for m in arr.iter().take(15) {
            let Some(u) = m["url"].as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            let is_video = matches!(m["type"].as_str(), Some("video" | "gif"));
            if let Ok(raw) = get_bytes(u, &[], MAX_MEDIA_BYTES)
                && !raw.is_empty()
            {
                items.push(MediaItem {
                    bytes: if is_video { ensure_mp4_faststart(&raw) } else { raw },
                    is_video,
                    mime: is_video.then(|| "video/mp4".to_owned()),
                });
            }
        }
    }
    if items.is_empty() {
        return Err(BotError::Download("vxtwitter tidak menemukan media".to_owned()));
    }

    Ok(ResolvedDownload {
        platform: "Twitter / X",
        author,
        title,
        items,
        audio_bytes: None,
        audio_is_mp3: false,
        require_audio: false,
    })
}

fn resolve_via_syndication(id: &str) -> BotResult<ResolvedDownload> {
    let resp = get_text(
        &format!("https://cdn.syndication.twimg.com/tweet-result?id={id}&token=4"),
        &[],
    )?;
    if resp.status >= 400 {
        return Err(BotError::Download(format!("syndication HTTP {}", resp.status)));
    }
    let json: Value = serde_json::from_str(&resp.body)?;
    let author = json["user"]["screen_name"]
        .as_str()
        .map(|s| format!("@{s}"));
    let title = json["text"].as_str().map(ToOwned::to_owned);

    let mut items = Vec::new();
    if let Some(details) = json["mediaDetails"].as_array() {
        for d in details.iter().take(15) {
            if let Some(variants) = d["video_info"]["variants"].as_array()
                && let Some(best) = variants
                    .iter()
                    .filter(|v| v["content_type"].as_str() == Some("video/mp4"))
                    .max_by_key(|v| v["bitrate"].as_u64().unwrap_or(0))
                && let Some(u) = best["url"].as_str()
                && let Ok(raw) = get_bytes(u, &[], MAX_MEDIA_BYTES)
            {
                items.push(MediaItem {
                    bytes: ensure_mp4_faststart(&raw),
                    is_video: true,
                    mime: Some("video/mp4".to_owned()),
                });
            } else if let Some(u) = d["media_url_https"].as_str()
                && let Ok(raw) = get_bytes(u, &[], MAX_MEDIA_BYTES)
            {
                items.push(MediaItem {
                    bytes: raw,
                    is_video: false,
                    mime: None,
                });
            }
        }
    }
    if items.is_empty() {
        return Err(BotError::Download("syndication tidak menemukan media".to_owned()));
    }

    Ok(ResolvedDownload {
        platform: "Twitter / X",
        author,
        title,
        items,
        audio_bytes: None,
        audio_is_mp3: false,
        require_audio: false,
    })
}

#[cfg(test)]
mod tests {
    use super::extract_status;

    #[test]
    fn extracts_twitter_user_and_status_id() {
        assert_eq!(
            extract_status("https://x.com/rustlang/status/189999999999999?s=20"),
            Some(("rustlang".to_owned(), "189999999999999".to_owned()))
        );
    }
}
