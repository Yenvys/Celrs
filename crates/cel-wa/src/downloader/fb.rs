//! Zero-API Facebook downloader: direct HTML scrape -> savefbs web -> omdown fallback.

use super::http::{
    MAX_MEDIA_BYTES, extract_attr, extract_meta_content, get_bytes, get_text, post_json,
    resolve_redirect_url, unescape_html_and_json_url,
};
use super::media::{MediaItem, ResolvedDownload, ensure_mp4_faststart};
use super::omdown;
use cel_plugin_api::{BotError, BotResult};

pub fn resolve(url: &str) -> BotResult<ResolvedDownload> {
    let clean_url = if url.contains("fb.watch") || url.contains("/share/") {
        resolve_redirect_url(url)
    } else {
        url.to_owned()
    };

    if let Ok(res) = resolve_via_html(&clean_url) {
        return Ok(res);
    }
    if let Ok(res) = resolve_via_savefbs(&clean_url) {
        return Ok(res);
    }
    omdown::resolve_social(&clean_url, "Facebook", "Facebook", false)
}

fn extract_json_string_field(html: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\":\"");
    let idx = html.find(&needle)?;
    let rest = &html[idx + needle.len()..];
    let mut out = String::new();
    let mut escaped = false;
    for ch in rest.chars() {
        if escaped {
            out.push('\\');
            out.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            let decoded = serde_json::from_str::<String>(&format!("\"{out}\""))
                .unwrap_or_else(|_| unescape_html_and_json_url(&out));
            return decoded.starts_with("http").then_some(decoded);
        }
        out.push(ch);
    }
    None
}

fn resolve_via_html(url: &str) -> BotResult<ResolvedDownload> {
    let page = get_text(
        url,
        &[
            ("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"),
            ("Accept-Language", "en-US,en;q=0.9"),
            ("Sec-Fetch-Site", "none"),
        ],
    )?;

    let title = extract_meta_content(&page.body, "og:title")
        .or_else(|| extract_meta_content(&page.body, "og:description"));

    let vid_url = [
        "browser_native_hd_url",
        "playable_url_quality_hd",
        "browser_native_sd_url",
        "playable_url",
    ]
    .iter()
    .find_map(|k| extract_json_string_field(&page.body, k))
    .or_else(|| extract_meta_content(&page.body, "og:video"));

    if let Some(v) = vid_url
        && let Ok(raw) = get_bytes(&v, &[("Referer", "https://www.facebook.com/")], MAX_MEDIA_BYTES)
        && !raw.is_empty()
    {
        return Ok(ResolvedDownload {
            platform: "Facebook",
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
        && let Ok(raw) = get_bytes(&img, &[("Referer", "https://www.facebook.com/")], MAX_MEDIA_BYTES)
        && !raw.is_empty()
    {
        return Ok(ResolvedDownload {
            platform: "Facebook",
            author: None,
            title,
            items: vec![MediaItem {
                bytes: raw,
                is_video: false,
                mime: None,
            }],
            audio_bytes: None,
            audio_is_mp3: false,
            require_audio: false,
        });
    }

    Err(BotError::Download("media Facebook tidak ditemukan pada HTML".to_owned()))
}

fn extract_savefbs_links(html: &str) -> Vec<String> {
    let mut links = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = html[pos..].find("<a ") {
        let abs = pos + rel;
        let Some(end_rel) = html[abs..].find('>') else {
            break;
        };
        let tag = &html[abs..=abs + end_rel];
        pos = abs + end_rel + 1;
        if tag.contains("download-btn")
            && let Some(href) = extract_attr(tag, "href")
        {
            let clean = unescape_html_and_json_url(&href);
            if clean.starts_with("http") && !links.contains(&clean) {
                links.push(clean);
            }
        }
    }
    links
}

fn resolve_via_savefbs(url: &str) -> BotResult<ResolvedDownload> {
    let resp = post_json(
        "https://savefbs.com/api/v1/aio/html",
        &serde_json::json!({
            "vid": url,
            "prefix": "savefbs.com",
            "ex": "",
            "format": ""
        }),
        &[
            ("Origin", "https://savefbs.com"),
            ("Referer", "https://savefbs.com/"),
        ],
    )?;
    if resp.status >= 400 {
        return Err(BotError::Download(format!("savefbs HTTP {}", resp.status)));
    }

    let links = extract_savefbs_links(&resp.body);
    let first = links
        .first()
        .ok_or_else(|| BotError::Download("savefbs tidak mengembalikan link unduhan".to_owned()))?;
    let raw = get_bytes(first, &[("Referer", "https://savefbs.com/")], MAX_MEDIA_BYTES)?;
    if raw.is_empty() {
        return Err(BotError::Download("berkas video Facebook kosong".to_owned()));
    }

    Ok(ResolvedDownload {
        platform: "Facebook",
        author: None,
        title: None,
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

#[cfg(test)]
mod tests {
    use super::{extract_json_string_field, extract_savefbs_links};

    #[test]
    fn extracts_native_hd_video_and_savefbs_links() {
        let html = r#"{"browser_native_hd_url":"https:\/\/video.xx.fbcdn.net\/v\/clip.mp4?a=1&b=2"}"#;
        assert_eq!(
            extract_json_string_field(html, "browser_native_hd_url").as_deref(),
            Some("https://video.xx.fbcdn.net/v/clip.mp4?a=1&b=2")
        );

        let savefbs = r#"<a class="download-btn" href="https://cdn.savefbs.com/hd.mp4?x=1&amp;y=2">HD</a>"#;
        assert_eq!(
            extract_savefbs_links(savefbs),
            vec!["https://cdn.savefbs.com/hd.mp4?x=1&y=2"]
        );
    }
}
