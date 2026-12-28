//! Threads downloader: threadsdl public endpoint -> the post page itself -> omdown fallback.

use super::http::{
    MAX_MEDIA_BYTES, get_bytes, get_text, percent_encode, post_json,
};
use super::media::{MediaItem, ResolvedDownload, ensure_mp4_faststart};
use super::omdown;
use cel_plugin_api::{BotError, BotResult};
use serde_json::Value;

pub fn resolve(url: &str) -> BotResult<ResolvedDownload> {
    if let Ok(res) = resolve_via_threadsdl(url) {
        return Ok(res);
    }
    if let Ok(res) = resolve_direct(url) {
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

/// Reads the post from its own page, so it works without any third-party downloader.
fn resolve_direct(url: &str) -> BotResult<ResolvedDownload> {
    // Without the Sec-Fetch headers Threads sends a page that has no posts in it.
    let page = get_text(
        url,
        &[
            ("Accept", "text/html,application/xhtml+xml"),
            ("Sec-Fetch-Dest", "document"),
            ("Sec-Fetch-Mode", "navigate"),
            ("Sec-Fetch-Site", "none"),
        ],
    )?;
    // Short links (/t/, /share/) redirect to the full address.
    let post = page
        .final_url
        .split_once("/post/")
        .and_then(|(_, rest)| rest.split(['/', '?', '#']).next())
        .and_then(|code| find_post(&page.body, code))
        .ok_or_else(|| BotError::Download("postingan Threads tidak ditemukan atau privat".to_owned()))?;

    let items = post_media(&post)
        .into_iter()
        .take(15)
        .map(|(media_url, is_video)| {
            let bytes = get_bytes(media_url, &[], MAX_MEDIA_BYTES)?;
            Ok(MediaItem {
                bytes: if is_video { ensure_mp4_faststart(&bytes) } else { bytes },
                is_video,
                mime: is_video.then(|| "video/mp4".to_owned()),
            })
        })
        .collect::<BotResult<Vec<_>>>()?;
    if items.is_empty() {
        return Err(BotError::Download("postingan Threads ini tidak punya foto atau video".to_owned()));
    }

    Ok(ResolvedDownload {
        platform: "Threads",
        author: post["user"]["username"].as_str().map(|u| format!("@{u}")),
        title: post["caption"]["text"].as_str().map(ToOwned::to_owned),
        items,
        audio_bytes: None,
        audio_is_mp3: false,
        require_audio: false,
    })
}

/// The page also carries suggested posts from other people, so only an exact code counts.
fn find_post(html: &str, code: &str) -> Option<Value> {
    fn search(value: Value, code: &str) -> Option<Value> {
        match value {
            Value::Object(o) if o.get("code").is_some_and(|c| c == code) && o.contains_key("text_post_app_info") => {
                Some(Value::Object(o))
            }
            Value::Object(o) => o.into_iter().find_map(|(_, v)| search(v, code)),
            Value::Array(a) => a.into_iter().find_map(|v| search(v, code)),
            _ => None,
        }
    }
    html.split("<script")
        .filter_map(|part| part.split_once('>'))
        .filter(|(tag, body)| tag.contains("data-sjs") && body.contains(code))
        .filter_map(|(_, body)| serde_json::from_str(body.split("</script>").next()?).ok())
        .find_map(|json| search(json, code))
}

/// Address of every photo and video in a post, and whether it is a video.
fn post_media(post: &Value) -> Vec<(&str, bool)> {
    fn largest(versions: &Value) -> Option<&str> {
        versions
            .as_array()?
            .iter()
            .max_by_key(|v| v["width"].as_u64().unwrap_or(0) * v["height"].as_u64().unwrap_or(0))?["url"]
            .as_str()
    }
    let parts = match post["carousel_media"].as_array() {
        Some(gallery) if !gallery.is_empty() => gallery.as_slice(),
        _ => std::slice::from_ref(post),
    };
    parts
        .iter()
        .filter_map(|part| {
            largest(&part["video_versions"])
                .map(|url| (url, true))
                .or_else(|| largest(&part["image_versions2"]["candidates"]).map(|url| (url, false)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<script type="application/json" data-sjs>{"a":[{"thread_items":[{"post":
        {"pk":"1","code":"LAIN","user":{"username":"orang_lain"},"text_post_app_info":{},
        "video_versions":[{"url":"https://cdn/lain.mp4","width":9,"height":9}]}}]}]}</script>
        <script>var rusak = {"code":"INI"}</script><script type="application/json" data-sjs>{"code":"INI" rusak</script>
        <script type="application/json" data-content-len="9" data-sjs>{"link":{"code":"INI"},"b":{"post":
        {"pk":"2","code":"INI","user":{"username":"pemilik"},"text_post_app_info":{},"caption":{"text":"halo"},
        "image_versions2":{"candidates":[{"url":"https://cdn/sampul.jpg","width":50,"height":50}]},
        "carousel_media":[
        {"image_versions2":{"candidates":[{"url":"https://cdn/kecil.jpg","width":10,"height":10},{"url":"https://cdn/besar.jpg","width":90,"height":90}]}},
        {"video_versions":[{"url":"https://cdn/video.mp4"}],"image_versions2":{"candidates":[{"url":"https://cdn/sampul2.jpg","width":1,"height":1}]}}
        ]}}}</script>"#;

    #[test]
    fn finds_the_linked_post_among_suggested_ones() {
        assert_eq!(find_post(PAGE, "INI").unwrap()["user"]["username"], "pemilik");
    }

    #[test]
    fn a_missing_post_is_never_replaced_by_a_suggested_one() {
        assert!(find_post(PAGE, "HILANG").is_none());
    }

    #[test]
    fn takes_the_whole_gallery_in_its_largest_size() {
        let post = find_post(PAGE, "INI").unwrap_or_default();
        assert_eq!(post_media(&post), [("https://cdn/besar.jpg", false), ("https://cdn/video.mp4", true)]);
    }

    #[test]
    fn a_post_without_a_gallery_is_one_item() {
        let post = find_post(PAGE, "LAIN").unwrap_or_default();
        assert_eq!(post_media(&post), [("https://cdn/lain.mp4", true)]);
        assert!(post_media(&serde_json::json!({ "code": "TEKS", "carousel_media": null })).is_empty());
    }
}
