//! Zero-API Instagram downloader: embed/GraphQL direct scrape -> omdown fallback.

use super::http::{
    MAX_MEDIA_BYTES, extract_json_object_after, extract_meta_content, get_bytes, get_text,
    post_form, resolve_redirect_url, unescape_html_and_json_url,
};
use super::media::{MediaItem, ResolvedDownload, ensure_mp4_faststart};
use super::omdown;
use cel_plugin_api::{BotError, BotResult};
use serde_json::Value;

pub fn resolve(url: &str) -> BotResult<ResolvedDownload> {
    let resolved_url = if url.contains("instagr.am") || url.contains("/share/") {
        resolve_redirect_url(url)
    } else {
        url.to_owned()
    };

    if let Some(shortcode) = extract_shortcode(&resolved_url) {
        if let Ok(res) = resolve_via_embed(&shortcode) {
            return Ok(res);
        }
        if let Ok(res) = resolve_via_graphql(&shortcode) {
            return Ok(res);
        }
    }

    omdown::resolve_social(&resolved_url, "Instagram", "Instagram", true)
}

pub fn extract_shortcode(url: &str) -> Option<String> {
    for prefix in ["/reel/", "/reels/", "/p/", "/tv/"] {
        if let Some(idx) = url.find(prefix) {
            let rest = &url[idx + prefix.len()..];
            let code: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            if !code.is_empty() {
                return Some(code);
            }
        }
    }
    None
}

fn resolve_via_embed(shortcode: &str) -> BotResult<ResolvedDownload> {
    let embed_url = format!("https://www.instagram.com/p/{shortcode}/embed/captioned/");
    let page = get_text(
        &embed_url,
        &[
            ("Referer", "https://www.instagram.com/"),
            ("Accept", "text/html,application/xhtml+xml"),
        ],
    )?;
    if page.status >= 400 {
        return Err(BotError::Download(format!("IG embed HTTP {}", page.status)));
    }

    if let Some(gql_json) = extract_json_object_after(&page.body, "\"gql_data\"")
        && let Ok(v) = serde_json::from_str::<Value>(gql_json)
        && let Some(media) = v.pointer("/shortcode_media").filter(|m| m.is_object())
        && let Ok(res) = parse_shortcode_media(media)
    {
        return Ok(res);
    }

    // Fallback: meta tags in embed HTML
    if let Some(vid) = extract_meta_content(&page.body, "og:video")
        && let Ok(raw) = get_bytes(&vid, &[("Referer", "https://www.instagram.com/")], MAX_MEDIA_BYTES)
    {
        return Ok(ResolvedDownload {
            platform: "Instagram",
            author: None,
            title: extract_meta_content(&page.body, "og:title"),
            items: vec![MediaItem {
                bytes: ensure_mp4_faststart(&raw),
                is_video: true,
                mime: Some("video/mp4".to_owned()),
            }],
            audio_bytes: None,
            audio_is_mp3: true,
            require_audio: true,
        });
    }

    Err(BotError::Download("IG embed tidak berisi media".to_owned()))
}

fn resolve_via_graphql(shortcode: &str) -> BotResult<ResolvedDownload> {
    let vars = serde_json::json!({ "shortcode": shortcode }).to_string();
    let resp = post_form(
        "https://www.instagram.com/graphql/query",
        &[
            ("variables", &vars),
            ("doc_id", "8845758582119845"),
        ],
        &[
            ("X-IG-App-ID", "936619743392459"),
            ("Referer", &format!("https://www.instagram.com/p/{shortcode}/")),
            ("Origin", "https://www.instagram.com"),
        ],
    )?;
    if resp.status >= 400 {
        return Err(BotError::Download(format!("IG GraphQL HTTP {}", resp.status)));
    }
    let root: Value = serde_json::from_str(&resp.body)?;
    let media = root
        .pointer("/data/xdt_shortcode_media")
        .or_else(|| root.pointer("/data/shortcode_media"))
        .filter(|m| m.is_object())
        .ok_or_else(|| BotError::Download("IG GraphQL media kosong".to_owned()))?;
    parse_shortcode_media(media)
}

fn parse_shortcode_media(media: &Value) -> BotResult<ResolvedDownload> {
    let hdrs = [("Referer", "https://www.instagram.com/")];
    let author = media["owner"]["username"]
        .as_str()
        .map(|u| format!("@{u}"));
    let title = media["edge_media_to_caption"]["edges"]
        .as_array()
        .and_then(|e| e.first())
        .and_then(|n| n["node"]["text"].as_str())
        .map(ToOwned::to_owned);

    let mut items = Vec::new();
    if let Some(edges) = media["edge_sidecar_to_children"]["edges"].as_array() {
        for edge in edges.iter().take(15) {
            let node = &edge["node"];
            if node["is_video"].as_bool() == Some(true)
                && let Some(u) = node["video_url"].as_str()
                && let Ok(raw) = get_bytes(&unescape_html_and_json_url(u), &hdrs, MAX_MEDIA_BYTES)
            {
                items.push(MediaItem {
                    bytes: ensure_mp4_faststart(&raw),
                    is_video: true,
                    mime: Some("video/mp4".to_owned()),
                });
            } else if let Some(u) = node["display_url"].as_str()
                && let Ok(raw) = get_bytes(&unescape_html_and_json_url(u), &hdrs, MAX_MEDIA_BYTES)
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
        if media["is_video"].as_bool() == Some(true)
            && let Some(u) = media["video_url"].as_str()
        {
            let raw = get_bytes(&unescape_html_and_json_url(u), &hdrs, MAX_MEDIA_BYTES)?;
            items.push(MediaItem {
                bytes: ensure_mp4_faststart(&raw),
                is_video: true,
                mime: Some("video/mp4".to_owned()),
            });
        } else if let Some(u) = media["display_url"].as_str() {
            let raw = get_bytes(&unescape_html_and_json_url(u), &hdrs, MAX_MEDIA_BYTES)?;
            items.push(MediaItem {
                bytes: raw,
                is_video: false,
                mime: None,
            });
        }
    }

    if items.is_empty() {
        return Err(BotError::Download("media IG tidak ditemukan".to_owned()));
    }

    let audio_bytes = media
        .pointer("/clips_music_attribution_info/audio_asset_info/progressive_download_url")
        .or_else(|| media.pointer("/music_metadata/music_info/music_asset_info/progressive_download_url"))
        .and_then(Value::as_str)
        .and_then(|u| get_bytes(&unescape_html_and_json_url(u), &hdrs, MAX_MEDIA_BYTES).ok())
        .filter(|b| !b.is_empty());

    Ok(ResolvedDownload {
        platform: "Instagram",
        author,
        title,
        items,
        audio_bytes,
        audio_is_mp3: false,
        require_audio: true,
    })
}

#[cfg(test)]
mod tests {
    use super::extract_shortcode;

    #[test]
    fn shortcode_extraction_covers_variants() {
        assert_eq!(
            extract_shortcode("https://www.instagram.com/reel/C8AbCd123/?igsh=abc"),
            Some("C8AbCd123".to_owned())
        );
        assert_eq!(
            extract_shortcode("https://instagram.com/p/DelWj4GmqXa/"),
            Some("DelWj4GmqXa".to_owned())
        );
    }
}
