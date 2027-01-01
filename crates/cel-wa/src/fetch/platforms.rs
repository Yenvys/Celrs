//! Platform extractors (existing social downloaders + Reddit, Pinterest, Pixiv, Imgur, Streamable,
//! SoundCloud) and generic HTML OpenGraph/HTML5 media extraction.

use super::http_client::{HttpOptions, fetch_bytes, fetch_text};
use super::inspector::{InspectedKind, inspect_media};
use super::stream::{resolve_dash, resolve_hls};
use super::validator::resolve_redirect_uri;
use crate::downloader::http::{
    extract_attr, extract_json_object_after, extract_meta_content, unescape_html_and_json_url,
};
use crate::downloader::media::{
    MediaItem, ResolvedDownload, ensure_mp4_faststart, mux_video_audio_mp4,
};
use crate::downloader::{fb, ig, threads, tt, twt, yt};
use cel_plugin_api::{BotError, BotResult, YoutubeFormat};
use serde_json::Value;
use ureq::http::Uri;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchPlatform {
    Instagram,
    TikTok,
    Facebook,
    Threads,
    Twitter,
    YouTube,
    Reddit,
    Pinterest,
    Pixiv,
    Imgur,
    Streamable,
    SoundCloud,
}

impl FetchPlatform {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Instagram => "Instagram",
            Self::TikTok => "TikTok",
            Self::Facebook => "Facebook",
            Self::Threads => "Threads",
            Self::Twitter => "Twitter / X",
            Self::YouTube => "YouTube",
            Self::Reddit => "Reddit",
            Self::Pinterest => "Pinterest",
            Self::Pixiv => "Pixiv",
            Self::Imgur => "Imgur",
            Self::Streamable => "Streamable",
            Self::SoundCloud => "SoundCloud",
        }
    }
}

fn host_matches(host: &str, domains: &[&str]) -> bool {
    let lower = host.to_ascii_lowercase();
    domains
        .iter()
        .any(|d| lower == *d || lower.ends_with(&format!(".{d}")))
}

fn looks_like_direct_media_path(path: &str) -> bool {
    let clean = path.split(['?', '#']).next().unwrap_or(path).to_ascii_lowercase();
    [
        ".jpg", ".jpeg", ".png", ".gif", ".webp", ".bmp", ".svg", ".avif", ".heic", ".mp4",
        ".webm", ".mkv", ".mov", ".m3u8", ".mpd", ".mp3", ".m4a", ".ogg", ".opus", ".wav",
        ".flac", ".pdf", ".zip",
    ]
    .iter()
    .any(|ext| clean.ends_with(ext))
}

/// Detects whether a URL is a supported platform post/page (never intercepting direct CDN assets).
pub fn detect_platform(url: &str) -> Option<FetchPlatform> {
    let uri: Uri = url.parse().ok()?;
    let host = uri.host()?.to_ascii_lowercase();
    let path = uri.path();

    if looks_like_direct_media_path(path) {
        return None;
    }

    if host_matches(&host, &["instagram.com", "instagr.am", "ig.me"]) {
        if host != "instagram.com" && host != "www.instagram.com" {
            return Some(FetchPlatform::Instagram);
        }
        if ["/p/", "/reel/", "/reels/", "/tv/", "/share/"]
            .iter()
            .any(|p| path.contains(p))
        {
            return Some(FetchPlatform::Instagram);
        }
    }

    if host_matches(&host, &["tiktok.com", "douyin.com"]) {
        if host.starts_with("vt.") || host.starts_with("vm.") {
            return Some(FetchPlatform::TikTok);
        }
        if ["/video/", "/photo/", "/t/"].iter().any(|p| path.contains(p)) {
            return Some(FetchPlatform::TikTok);
        }
    }

    if host_matches(&host, &["facebook.com", "fb.watch", "fb.com", "fb.gg"]) {
        if host == "fb.watch"
            || ["/watch", "/reel", "/videos", "/share/", "/posts/", "/photo"]
                .iter()
                .any(|p| path.contains(p))
        {
            return Some(FetchPlatform::Facebook);
        }
    }

    if host_matches(&host, &["threads.net", "threads.com"])
        && (path.contains("/post/") || path.contains("/t/"))
    {
        return Some(FetchPlatform::Threads);
    }

    if host_matches(&host, &["x.com", "twitter.com", "t.co"])
        && (host == "t.co" || path.contains("/status/"))
    {
        return Some(FetchPlatform::Twitter);
    }

    if host_matches(&host, &["youtube.com", "youtu.be", "music.youtube.com"])
        && (host == "youtu.be"
            || ["/watch", "/shorts/", "/live/", "/embed/"]
                .iter()
                .any(|p| path.contains(p)))
    {
        return Some(FetchPlatform::YouTube);
    }

    if host_matches(&host, &["reddit.com", "redd.it", "v.redd.it"])
        && (host == "redd.it"
            || host == "v.redd.it"
            || path.contains("/comments/")
            || path.contains("/s/")
            || path.contains("/gallery/"))
    {
        return Some(FetchPlatform::Reddit);
    }

    if (host == "pin.it" || host.contains("pinterest."))
        && (host == "pin.it" || path.contains("/pin/"))
    {
        return Some(FetchPlatform::Pinterest);
    }

    if host_matches(&host, &["pixiv.net"])
        && (path.contains("/artworks/") || uri.query().is_some_and(|q| q.contains("illust_id=")))
    {
        return Some(FetchPlatform::Pixiv);
    }

    if (host == "imgur.com" || host == "www.imgur.com" || host == "m.imgur.com")
        && path.len() > 1
    {
        return Some(FetchPlatform::Imgur);
    }

    if host_matches(&host, &["streamable.com"])
        && path.len() > 1
        && !matches!(
            path.trim_matches('/'),
            "about" | "login" | "signup" | "pricing" | "privacy" | "terms"
        )
    {
        return Some(FetchPlatform::Streamable);
    }

    if host_matches(&host, &["soundcloud.com", "on.soundcloud.com"])
        && (host == "on.soundcloud.com" || path.trim_matches('/').contains('/'))
    {
        return Some(FetchPlatform::SoundCloud);
    }

    None
}

pub fn resolve_platform(
    platform: FetchPlatform,
    url: &str,
    opts: &HttpOptions,
) -> BotResult<ResolvedDownload> {
    match platform {
        FetchPlatform::Instagram => ig::resolve(url),
        FetchPlatform::TikTok => tt::resolve(url),
        FetchPlatform::Facebook => fb::resolve(url),
        FetchPlatform::Threads => threads::resolve(url),
        FetchPlatform::Twitter => twt::resolve(url),
        FetchPlatform::YouTube => yt::resolve(url, YoutubeFormat::Mp4),
        FetchPlatform::Reddit => resolve_reddit(url, opts),
        FetchPlatform::Pinterest => resolve_pinterest(url, opts),
        FetchPlatform::Pixiv => resolve_pixiv(url, opts),
        FetchPlatform::Imgur => resolve_imgur(url, opts),
        FetchPlatform::Streamable => resolve_streamable(url, opts),
        FetchPlatform::SoundCloud => resolve_soundcloud(url, opts),
    }
}

// ---------------------------------------------------------------------------
// Reddit extractor
// ---------------------------------------------------------------------------

fn reddit_json_url(canonical_url: &str) -> String {
    let base = canonical_url.split(['?', '#']).next().unwrap_or(canonical_url);
    let trimmed = base.trim_end_matches('/');
    if trimmed.ends_with(".json") {
        format!("{trimmed}?raw_json=1")
    } else {
        format!("{trimmed}.json?raw_json=1")
    }
}

pub(crate) fn parse_reddit_post(root: &Value) -> Option<&Value> {
    let post = root
        .as_array()?
        .first()?
        .pointer("/data/children/0/data")?;
    if !post.is_object() {
        return None;
    }
    if post["secure_media"]["reddit_video"].is_object()
        || post["media"]["reddit_video"].is_object()
        || post["is_gallery"].as_bool() == Some(true)
    {
        return Some(post);
    }
    if let Some(cp) = post["crosspost_parent_list"].as_array().and_then(|a| a.first())
        && cp.is_object()
    {
        return Some(cp);
    }
    Some(post)
}

fn resolve_reddit(url: &str, opts: &HttpOptions) -> BotResult<ResolvedDownload> {
    let uri: Uri = url
        .parse()
        .map_err(|_| BotError::Download("URL Reddit tidak valid".to_owned()))?;

    // Handle direct v.redd.it/<id> by probing HLSPlaylist.m3u8
    if uri.host() == Some("v.redd.it") {
        let id = uri.path().trim_matches('/').split('/').next().unwrap_or("");
        if id.is_empty() {
            return Err(BotError::Download("ID video v.redd.it kosong".to_owned()));
        }
        let hls_url = format!("https://v.redd.it/{id}/HLSPlaylist.m3u8");
        if let Ok((resp, text)) = fetch_text(&hls_url, opts) {
            let stream = resolve_hls(&resp.final_url, &text, opts, "reddit")?;
            return Ok(ResolvedDownload {
                platform: "Reddit",
                author: None,
                title: None,
                items: vec![MediaItem {
                    bytes: stream.bytes,
                    is_video: !stream.is_audio_only,
                    mime: Some(stream.mime),
                }],
                audio_bytes: None,
                audio_is_mp3: false,
                require_audio: false,
            });
        }
    }

    // Resolve redd.it / /s/ shortlinks to canonical /comments/ post URL
    let canonical = if url.contains("/comments/") {
        url.to_owned()
    } else {
        let (resp, _) = fetch_text(url, opts)?;
        resp.final_url
    };

    let json_url = reddit_json_url(&canonical);
    let mut json_opts = opts.clone();
    json_opts.extra_headers.push((
        "Accept".to_owned(),
        "application/json,text/plain,*/*".to_owned(),
    ));
    let (_, body) = fetch_text(&json_url, &json_opts)?;
    let root: Value = serde_json::from_str(&body)
        .map_err(|_| BotError::Download("gagal membaca JSON postingan Reddit".to_owned()))?;
    let post = parse_reddit_post(&root)
        .ok_or_else(|| BotError::Download("data postingan Reddit tidak ditemukan".to_owned()))?;

    let author = post["author"]
        .as_str()
        .filter(|a| !a.is_empty() && *a != "[deleted]")
        .map(|a| format!("u/{a}"));
    let title = post["title"]
        .as_str()
        .filter(|t| !t.is_empty())
        .map(ToOwned::to_owned);

    // 1. Reddit hosted video (HLS -> DASH -> fallback_url + separate audio)
    let rvid = if post["secure_media"]["reddit_video"].is_object() {
        Some(&post["secure_media"]["reddit_video"])
    } else if post["media"]["reddit_video"].is_object() {
        Some(&post["media"]["reddit_video"])
    } else {
        None
    };

    if let Some(rv) = rvid {
        if let Some(hls) = rv["hls_url"].as_str().filter(|s| !s.is_empty())
            && let Ok((h_resp, h_txt)) = fetch_text(&unescape_html_and_json_url(hls), opts)
            && let Ok(stream) = resolve_hls(&h_resp.final_url, &h_txt, opts, "reddit")
        {
            return Ok(ResolvedDownload {
                platform: "Reddit",
                author,
                title,
                items: vec![MediaItem {
                    bytes: stream.bytes,
                    is_video: !stream.is_audio_only,
                    mime: Some(stream.mime),
                }],
                audio_bytes: None,
                audio_is_mp3: false,
                require_audio: false,
            });
        }
        if let Some(dash) = rv["dash_url"].as_str().filter(|s| !s.is_empty())
            && let Ok((d_resp, d_txt)) = fetch_text(&unescape_html_and_json_url(dash), opts)
            && let Ok(stream) = resolve_dash(&d_resp.final_url, &d_txt, opts, "reddit")
        {
            return Ok(ResolvedDownload {
                platform: "Reddit",
                author,
                title,
                items: vec![MediaItem {
                    bytes: stream.bytes,
                    is_video: !stream.is_audio_only,
                    mime: Some(stream.mime),
                }],
                audio_bytes: None,
                audio_is_mp3: false,
                require_audio: false,
            });
        }
        if let Some(fb) = rv["fallback_url"].as_str().filter(|s| !s.is_empty()) {
            let v_url = unescape_html_and_json_url(fb);
            let v_res = fetch_bytes(&v_url, opts)?;
            let base_dir = v_url.split('?').next().unwrap_or(&v_url);
            let base_dir = base_dir.rsplit_once('/').map(|(d, _)| d).unwrap_or(base_dir);
            let audio = ["DASH_AUDIO_128.mp4", "DASH_AUDIO_64.mp4", "DASH_audio.mp4", "audio"]
                .iter()
                .find_map(|suffix| fetch_bytes(&format!("{base_dir}/{suffix}"), opts).ok())
                .filter(|r| !r.body.is_empty());
            let final_vid = match audio {
                Some(a) => mux_video_audio_mp4(&v_res.body, &a.body)
                    .unwrap_or_else(|_| ensure_mp4_faststart(&v_res.body)),
                None => ensure_mp4_faststart(&v_res.body),
            };
            return Ok(ResolvedDownload {
                platform: "Reddit",
                author,
                title,
                items: vec![MediaItem {
                    bytes: final_vid,
                    is_video: true,
                    mime: Some("video/mp4".to_owned()),
                }],
                audio_bytes: None,
                audio_is_mp3: false,
                require_audio: false,
            });
        }
    }

    // 2. Reddit Gallery
    if post["is_gallery"].as_bool() == Some(true)
        && let Some(meta) = post["media_metadata"].as_object()
    {
        let mut ordered_ids: Vec<String> = post["gallery_data"]["items"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|it| it["media_id"].as_str().map(ToOwned::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        if ordered_ids.is_empty() {
            ordered_ids = meta.keys().cloned().collect();
        }
        let mut items = Vec::new();
        for id in ordered_ids.into_iter().take(15) {
            let Some(m) = meta.get(&id) else {
                continue;
            };
            let is_anim = m["e"].as_str() == Some("AnimatedImage");
            let u = if is_anim {
                m["s"]["mp4"].as_str().or_else(|| m["s"]["u"].as_str())
            } else {
                m["s"]["u"].as_str()
            };
            if let Some(raw_u) = u
                && let Ok(res) = fetch_bytes(&unescape_html_and_json_url(raw_u), opts)
                && !res.body.is_empty()
            {
                let ins = inspect_media(
                    &res.body,
                    &res.final_url,
                    res.content_type.as_deref(),
                    None,
                );
                items.push(MediaItem {
                    bytes: if ins.kind == InspectedKind::Video {
                        ensure_mp4_faststart(&res.body)
                    } else {
                        res.body
                    },
                    is_video: ins.kind == InspectedKind::Video,
                    mime: Some(ins.mime),
                });
            }
        }
        if !items.is_empty() {
            return Ok(ResolvedDownload {
                platform: "Reddit",
                author,
                title,
                items,
                audio_bytes: None,
                audio_is_mp3: false,
                require_audio: false,
            });
        }
    }

    // 3. Direct destination media (i.redd.it / i.imgur.com / etc.)
    if let Some(dest) = post["url_overridden_by_dest"]
        .as_str()
        .or_else(|| post["url"].as_str())
        .filter(|u| !u.contains("reddit.com/r/"))
        && let Ok(res) = fetch_bytes(&unescape_html_and_json_url(dest), opts)
    {
        let ins = inspect_media(
            &res.body,
            &res.final_url,
            res.content_type.as_deref(),
            res.content_disposition_filename.as_deref(),
        );
        if matches!(ins.kind, InspectedKind::Image | InspectedKind::Video) {
            return Ok(ResolvedDownload {
                platform: "Reddit",
                author,
                title,
                items: vec![MediaItem {
                    bytes: if ins.kind == InspectedKind::Video {
                        ensure_mp4_faststart(&res.body)
                    } else {
                        res.body
                    },
                    is_video: ins.kind == InspectedKind::Video,
                    mime: Some(ins.mime),
                }],
                audio_bytes: None,
                audio_is_mp3: false,
                require_audio: false,
            });
        }
    }

    Err(BotError::Download(
        "media tidak ditemukan pada postingan Reddit ini".to_owned(),
    ))
}

// ---------------------------------------------------------------------------
// Pinterest extractor
// ---------------------------------------------------------------------------

fn find_pinterest_video_url(val: &Value) -> Option<String> {
    match val {
        Value::Object(map) => {
            if let Some(vl) = map.get("video_list").and_then(Value::as_object) {
                for key in ["V_720P", "V_EXP7", "V_480P", "V_HLSV4", "V_HLSV3_WEB"] {
                    if let Some(u) = vl.get(key).and_then(|v| v["url"].as_str())
                        && u.starts_with("http")
                    {
                        return Some(u.to_owned());
                    }
                }
                for v in vl.values() {
                    if let Some(u) = v["url"].as_str()
                        && u.starts_with("http")
                    {
                        return Some(u.to_owned());
                    }
                }
            }
            map.values().find_map(find_pinterest_video_url)
        }
        Value::Array(arr) => arr.iter().find_map(find_pinterest_video_url),
        _ => None,
    }
}

fn find_pinterest_orig_image(val: &Value) -> Option<String> {
    match val {
        Value::Object(map) => {
            if let Some(imgs) = map.get("images").and_then(Value::as_object)
                && let Some(u) = imgs
                    .get("orig")
                    .or_else(|| imgs.get("736x"))
                    .and_then(|v| v["url"].as_str())
                && u.starts_with("http")
            {
                return Some(u.to_owned());
            }
            map.values().find_map(find_pinterest_orig_image)
        }
        Value::Array(arr) => arr.iter().find_map(find_pinterest_orig_image),
        _ => None,
    }
}

pub(crate) fn extract_pinterest_from_html(html: &str) -> (Option<String>, Option<String>, Option<String>) {
    let mut video_url: Option<String> = None;
    let mut image_url: Option<String> = None;
    let title = extract_meta_content(html, "og:title");

    for chunk in html.split("<script").skip(1) {
        let Some((tag, rest)) = chunk.split_once('>') else {
            continue;
        };
        if !tag.contains("json") {
            continue;
        }
        let Some(body) = rest.split("</script>").next() else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<Value>(body.trim()) else {
            continue;
        };
        if video_url.is_none() {
            video_url = find_pinterest_video_url(&v);
        }
        if image_url.is_none() {
            image_url = find_pinterest_orig_image(&v);
        }
    }

    if video_url.is_none() {
        video_url = extract_meta_content(html, "og:video:secure_url")
            .or_else(|| extract_meta_content(html, "og:video"));
    }
    if image_url.is_none() {
        image_url = extract_meta_content(html, "og:image");
    }

    (video_url, image_url, title)
}

fn resolve_pinterest(url: &str, opts: &HttpOptions) -> BotResult<ResolvedDownload> {
    let (resp, html) = fetch_text(url, opts)?;
    let (video_url, image_url, title) = extract_pinterest_from_html(&html);

    let mut media_opts = opts.clone();
    media_opts.referer = opts.referer.clone().or(Some(resp.final_url));

    if let Some(vu) = video_url
        && let Ok(dl) = fetch_bytes(&vu, &media_opts)
    {
        let ins = inspect_media(&dl.body, &dl.final_url, dl.content_type.as_deref(), None);
        let vid_res = if ins.kind == InspectedKind::Hls {
            let txt = String::from_utf8_lossy(&dl.body);
            resolve_hls(&dl.final_url, &txt, &media_opts, "pinterest").map(|s| s.bytes)
        } else {
            Ok(ensure_mp4_faststart(&dl.body))
        };
        if let Ok(bytes) = vid_res
            && !bytes.is_empty()
        {
            return Ok(ResolvedDownload {
                platform: "Pinterest",
                author: None,
                title,
                items: vec![MediaItem {
                    bytes,
                    is_video: true,
                    mime: Some("video/mp4".to_owned()),
                }],
                audio_bytes: None,
                audio_is_mp3: false,
                require_audio: false,
            });
        }
    }

    if let Some(iu) = image_url {
        let dl = fetch_bytes(&iu, &media_opts)?;
        let ins = inspect_media(&dl.body, &dl.final_url, dl.content_type.as_deref(), None);
        return Ok(ResolvedDownload {
            platform: "Pinterest",
            author: None,
            title,
            items: vec![MediaItem {
                bytes: dl.body,
                is_video: ins.kind == InspectedKind::Video,
                mime: Some(ins.mime),
            }],
            audio_bytes: None,
            audio_is_mp3: false,
            require_audio: false,
        });
    }

    Err(BotError::Download(
        "media Pinterest tidak ditemukan pada tautan tersebut".to_owned(),
    ))
}

// ---------------------------------------------------------------------------
// Pixiv extractor
// ---------------------------------------------------------------------------

pub(crate) fn extract_pixiv_id(url: &str) -> Option<String> {
    if let Some(pos) = url.find("/artworks/") {
        let rest = &url[pos + "/artworks/".len()..];
        let id: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !id.is_empty() {
            return Some(id);
        }
    }
    if let Some(pos) = url.find("illust_id=") {
        let rest = &url[pos + "illust_id=".len()..];
        let id: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !id.is_empty() {
            return Some(id);
        }
    }
    None
}

fn resolve_pixiv(url: &str, opts: &HttpOptions) -> BotResult<ResolvedDownload> {
    let id = extract_pixiv_id(url)
        .ok_or_else(|| BotError::Download("ID artwork Pixiv tidak ditemukan".to_owned()))?;

    let mut api_opts = opts.clone();
    api_opts.referer = Some(format!("https://www.pixiv.net/artworks/{id}"));
    api_opts
        .extra_headers
        .push(("Accept".to_owned(), "application/json".to_owned()));

    let (_, meta_txt) = fetch_text(&format!("https://www.pixiv.net/ajax/illust/{id}"), &api_opts)?;
    let meta_json: Value = serde_json::from_str(&meta_txt)
        .map_err(|_| BotError::Download("respons metadata Pixiv tidak valid".to_owned()))?;
    if meta_json["error"].as_bool() == Some(true) {
        return Err(BotError::Download(
            meta_json["message"]
                .as_str()
                .unwrap_or("artwork Pixiv tidak dapat diakses")
                .to_owned(),
        ));
    }
    let title = meta_json["body"]["illustTitle"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let author = meta_json["body"]["userName"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let (_, pages_txt) = fetch_text(
        &format!("https://www.pixiv.net/ajax/illust/{id}/pages"),
        &api_opts,
    )?;
    let pages_json: Value = serde_json::from_str(&pages_txt)
        .map_err(|_| BotError::Download("daftar halaman Pixiv tidak valid".to_owned()))?;
    let pages = pages_json["body"]
        .as_array()
        .ok_or_else(|| BotError::Download("halaman Pixiv kosong".to_owned()))?;

    let mut img_opts = opts.clone();
    img_opts.referer = Some("https://www.pixiv.net/".to_owned());

    let mut items = Vec::new();
    for page in pages.iter().take(15) {
        let u = page["urls"]["original"]
            .as_str()
            .or_else(|| page["urls"]["regular"].as_str());
        if let Some(img_url) = u
            && let Ok(res) = fetch_bytes(img_url, &img_opts)
            && !res.body.is_empty()
        {
            let ins = inspect_media(&res.body, &res.final_url, res.content_type.as_deref(), None);
            items.push(MediaItem {
                bytes: res.body,
                is_video: false,
                mime: Some(ins.mime),
            });
        }
    }
    if items.is_empty() {
        return Err(BotError::Download("gambar Pixiv gagal diunduh".to_owned()));
    }

    Ok(ResolvedDownload {
        platform: "Pixiv",
        author,
        title,
        items,
        audio_bytes: None,
        audio_is_mp3: false,
        require_audio: false,
    })
}

// ---------------------------------------------------------------------------
// Imgur extractor
// ---------------------------------------------------------------------------

pub(crate) fn extract_imgur_target(url: &str) -> Option<(bool, String)> {
    let uri: Uri = url.parse().ok()?;
    let segs: Vec<&str> = uri
        .path()
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    match segs.as_slice() {
        ["a" | "gallery", raw_id, ..] => {
            let id = raw_id.rsplit('-').next().unwrap_or(raw_id);
            (!id.is_empty()).then(|| (true, id.to_owned()))
        }
        [raw_id] => {
            let id = raw_id.split('.').next().unwrap_or(raw_id);
            (!id.is_empty()).then(|| (false, id.to_owned()))
        }
        _ => None,
    }
}

fn resolve_imgur(url: &str, opts: &HttpOptions) -> BotResult<ResolvedDownload> {
    let (is_album, id) = extract_imgur_target(url)
        .ok_or_else(|| BotError::Download("ID Imgur tidak ditemukan".to_owned()))?;

    let endpoints = if is_album {
        vec![
            format!("https://api.imgur.com/post/v1/albums/{id}?client_id=546c25a59c58ad7&include=media"),
            format!("https://api.imgur.com/post/v1/posts/{id}?client_id=546c25a59c58ad7&include=media"),
        ]
    } else {
        vec![
            format!("https://api.imgur.com/post/v1/posts/{id}?client_id=546c25a59c58ad7&include=media"),
            format!("https://api.imgur.com/post/v1/media/{id}?client_id=546c25a59c58ad7"),
        ]
    };

    for ep in endpoints {
        if let Ok((_, txt)) = fetch_text(&ep, opts)
            && let Ok(v) = serde_json::from_str::<Value>(&txt)
            && let Some(media_arr) = v["media"].as_array().filter(|a| !a.is_empty())
        {
            let title = v["title"].as_str().filter(|s| !s.is_empty()).map(ToOwned::to_owned);
            let mut items = Vec::new();
            for m in media_arr.iter().take(15) {
                let Some(u) = m["url"].as_str().filter(|s| s.starts_with("http")) else {
                    continue;
                };
                if let Ok(dl) = fetch_bytes(u, opts)
                    && !dl.body.is_empty()
                {
                    let ins = inspect_media(&dl.body, &dl.final_url, dl.content_type.as_deref(), None);
                    let is_video = ins.kind == InspectedKind::Video;
                    items.push(MediaItem {
                        bytes: if is_video { ensure_mp4_faststart(&dl.body) } else { dl.body },
                        is_video,
                        mime: Some(ins.mime),
                    });
                }
            }
            if !items.is_empty() {
                return Ok(ResolvedDownload {
                    platform: "Imgur",
                    author: None,
                    title,
                    items,
                    audio_bytes: None,
                    audio_is_mp3: false,
                    require_audio: false,
                });
            }
        }
    }

    // Fallback to Imgur HTML postDataJSON / meta tags
    let (resp, html) = fetch_text(url, opts)?;
    let media_url = extract_meta_content(&html, "og:video")
        .or_else(|| extract_meta_content(&html, "og:image"))
        .ok_or_else(|| BotError::Download("media Imgur tidak ditemukan".to_owned()))?;
    let mut media_opts = opts.clone();
    media_opts.referer = opts.referer.clone().or(Some(resp.final_url));
    let dl = fetch_bytes(&media_url, &media_opts)?;
    let ins = inspect_media(&dl.body, &dl.final_url, dl.content_type.as_deref(), None);
    let is_video = ins.kind == InspectedKind::Video;
    Ok(ResolvedDownload {
        platform: "Imgur",
        author: None,
        title: extract_meta_content(&html, "og:title"),
        items: vec![MediaItem {
            bytes: if is_video { ensure_mp4_faststart(&dl.body) } else { dl.body },
            is_video,
            mime: Some(ins.mime),
        }],
        audio_bytes: None,
        audio_is_mp3: false,
        require_audio: false,
    })
}

// ---------------------------------------------------------------------------
// Streamable extractor
// ---------------------------------------------------------------------------

fn resolve_streamable(url: &str, opts: &HttpOptions) -> BotResult<ResolvedDownload> {
    let uri: Uri = url
        .parse()
        .map_err(|_| BotError::Download("URL Streamable tidak valid".to_owned()))?;
    let code = uri
        .path()
        .trim_matches('/')
        .split('/')
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| BotError::Download("kode video Streamable kosong".to_owned()))?;

    let (_, txt) = fetch_text(&format!("https://api.streamable.com/videos/{code}"), opts)?;
    let json: Value = serde_json::from_str(&txt)
        .map_err(|_| BotError::Download("respons Streamable tidak valid".to_owned()))?;
    let mp4_url = json["files"]["mp4"]["url"]
        .as_str()
        .or_else(|| json["files"]["mp4-mobile"]["url"].as_str())
        .ok_or_else(|| BotError::Download("video Streamable tidak tersedia".to_owned()))?;
    let clean_url = if mp4_url.starts_with("//") {
        format!("https:{mp4_url}")
    } else {
        mp4_url.to_owned()
    };
    let dl = fetch_bytes(&clean_url, opts)?;
    Ok(ResolvedDownload {
        platform: "Streamable",
        author: None,
        title: json["title"].as_str().filter(|s| !s.is_empty()).map(ToOwned::to_owned),
        items: vec![MediaItem {
            bytes: ensure_mp4_faststart(&dl.body),
            is_video: true,
            mime: Some("video/mp4".to_owned()),
        }],
        audio_bytes: None,
        audio_is_mp3: false,
        require_audio: false,
    })
}

// ---------------------------------------------------------------------------
// SoundCloud extractor
// ---------------------------------------------------------------------------

pub(crate) fn extract_soundcloud_hydration(html: &str) -> Option<(String, Option<String>, Vec<(String, String)>)> {
    let needle = "window.__sc_hydration =";
    let idx = html.find(needle)?;
    let rest = &html[idx + needle.len()..];
    let arr_start = rest.find('[')?;
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escaped = false;
    let mut arr_end = None;
    for (i, ch) in rest[arr_start..].char_indices() {
        if in_str {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    arr_end = Some(arr_start + i + 1);
                    break;
                }
            }
            _ => {}
        }
    }
    let json_slice = &rest[arr_start..arr_end?];
    let hydration: Value = serde_json::from_str(json_slice).ok()?;
    let sound = hydration
        .as_array()?
        .iter()
        .find(|item| item["hydratable"].as_str() == Some("sound"))?;
    let data = &sound["data"];
    let title = data["title"].as_str().unwrap_or("SoundCloud Track").to_owned();
    let author = data["user"]["username"].as_str().map(ToOwned::to_owned);

    let mut transcodings = Vec::new();
    if let Some(arr) = data["media"]["transcodings"].as_array() {
        for t in arr {
            if let (Some(u), Some(proto)) = (
                t["url"].as_str().filter(|s| s.starts_with("http")),
                t["format"]["protocol"].as_str(),
            ) {
                transcodings.push((proto.to_owned(), u.to_owned()));
            }
        }
    }
    (!transcodings.is_empty()).then_some((title, author, transcodings))
}

fn discover_soundcloud_client_id(html: &str, opts: &HttpOptions) -> Option<String> {
    let mut script_urls = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = html[pos..].find("<script") {
        let abs = pos + rel;
        let Some(end_rel) = html[abs..].find('>') else {
            break;
        };
        let tag = &html[abs..=abs + end_rel];
        pos = abs + end_rel + 1;
        if let Some(src) = extract_attr(tag, "src")
            && src.contains("sndcdn.com/assets/")
            && src.ends_with(".js")
        {
            script_urls.push(src);
        }
    }

    for js_url in script_urls.into_iter().rev().take(4) {
        if let Ok((_, js)) = fetch_text(&js_url, opts)
            && let Some(idx) = js.find("client_id:")
        {
            let tail = &js[idx + "client_id:".len()..];
            for quote in ['"', '\''] {
                if let Some(q1) = tail.find(quote)
                    && let Some(q2) = tail[q1 + 1..].find(quote)
                {
                    let cid = &tail[q1 + 1..q1 + 1 + q2];
                    if (16..=64).contains(&cid.len()) && cid.bytes().all(|b| b.is_ascii_alphanumeric()) {
                        return Some(cid.to_owned());
                    }
                }
            }
        }
    }
    None
}

fn resolve_soundcloud(url: &str, opts: &HttpOptions) -> BotResult<ResolvedDownload> {
    let (resp, html) = fetch_text(url, opts)?;
    let (title, author, mut transcodings) = extract_soundcloud_hydration(&html)
        .ok_or_else(|| BotError::Download("data audio SoundCloud tidak ditemukan".to_owned()))?;
    let client_id = discover_soundcloud_client_id(&html, opts)
        .ok_or_else(|| BotError::Download("client_id SoundCloud tidak ditemukan".to_owned()))?;

    // Prefer progressive MP3 before HLS
    transcodings.sort_by_key(|(proto, _)| if proto == "progressive" { 0 } else { 1 });

    let mut api_opts = opts.clone();
    api_opts.referer = Some(resp.final_url);

    for (proto, t_url) in transcodings {
        let sep = if t_url.contains('?') { '&' } else { '?' };
        let endpoint = format!("{t_url}{sep}client_id={client_id}");
        let Ok((_, res_json)) = fetch_text(&endpoint, &api_opts) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<Value>(&res_json) else {
            continue;
        };
        let Some(stream_url) = v["url"].as_str().filter(|s| s.starts_with("http")) else {
            continue;
        };

        if proto == "progressive" {
            if let Ok(audio_res) = fetch_bytes(stream_url, &api_opts)
                && !audio_res.body.is_empty()
            {
                return Ok(ResolvedDownload {
                    platform: "SoundCloud",
                    author,
                    title: Some(title),
                    items: Vec::new(),
                    audio_bytes: Some(audio_res.body),
                    audio_is_mp3: true,
                    require_audio: false,
                });
            }
        } else if proto == "hls"
            && let Ok((m_resp, m_txt)) = fetch_text(stream_url, &api_opts)
            && let Ok(stream) = resolve_hls(&m_resp.final_url, &m_txt, &api_opts, "soundcloud")
        {
            return Ok(ResolvedDownload {
                platform: "SoundCloud",
                author,
                title: Some(title),
                items: Vec::new(),
                audio_bytes: Some(stream.bytes),
                audio_is_mp3: stream.mime == "audio/mpeg",
                require_audio: false,
            });
        }
    }

    Err(BotError::Download("gagal mengunduh audio SoundCloud".to_owned()))
}

// ---------------------------------------------------------------------------
// Generic HTML OpenGraph / HTML5 media extractor
// ---------------------------------------------------------------------------

pub(crate) fn extract_html_media_candidate(
    html: &str,
    base_url: &str,
    allow_ip: super::validator::IpAllowFn,
) -> Option<String> {
    let base_uri: Uri = base_url.parse().ok()?;

    let mut raw_candidates: Vec<String> = Vec::new();
    for meta_key in [
        "og:video:secure_url",
        "og:video:url",
        "og:video",
        "twitter:player:stream",
        "og:audio:secure_url",
        "og:audio",
    ] {
        if let Some(u) = extract_meta_content(html, meta_key) {
            raw_candidates.push(u);
        }
    }

    // <video src="..."> / <audio src="..."> / <source src="...">
    let lower = html.to_ascii_lowercase();
    for tag_prefix in ["<video", "<audio", "<source"] {
        let mut pos = 0usize;
        while let Some(rel) = lower[pos..].find(tag_prefix) {
            let abs = pos + rel;
            let Some(gt) = lower[abs..].find('>') else {
                break;
            };
            let tag = &html[abs..=abs + gt];
            pos = abs + gt + 1;
            if let Some(src) = extract_attr(tag, "src") {
                raw_candidates.push(unescape_html_and_json_url(&src));
            }
        }
    }

    // JSON-LD contentUrl
    for chunk in html.split("<script").skip(1) {
        let Some((tag, rest)) = chunk.split_once('>') else {
            continue;
        };
        if !tag.to_ascii_lowercase().contains("ld+json") {
            continue;
        }
        let Some(body) = rest.split("</script>").next() else {
            continue;
        };
        if let Some(obj) = extract_json_object_after(body, "{")
            && let Ok(v) = serde_json::from_str::<Value>(obj)
            && let Some(u) = v["contentUrl"].as_str()
        {
            raw_candidates.push(unescape_html_and_json_url(u));
        }
    }

    if let Some(img) = extract_meta_content(html, "og:image:secure_url")
        .or_else(|| extract_meta_content(html, "og:image"))
    {
        raw_candidates.push(img);
    }

    for cand in raw_candidates {
        let trimmed = cand.trim();
        if trimmed.is_empty() || trimmed.starts_with("data:") {
            continue;
        }
        if let Ok(resolved) = resolve_redirect_uri(&base_uri, trimmed, allow_ip) {
            return Some(resolved.to_string());
        }
    }
    None
}

pub(crate) fn looks_like_bot_block_html(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    lower.contains("cf-browser-verification")
        || lower.contains("just a moment...")
        || lower.contains("attention required! | cloudflare")
        || lower.contains("enable javascript and cookies to continue")
        || lower.contains("checking your browser before accessing")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ssweb::guard::is_public;

    #[test]
    fn detects_platform_pages_without_hijacking_direct_cdn_media() {
        assert_eq!(
            detect_platform("https://www.reddit.com/r/rust/comments/abc123/cool_clip/"),
            Some(FetchPlatform::Reddit)
        );
        assert_eq!(
            detect_platform("https://pin.it/xyz123"),
            Some(FetchPlatform::Pinterest)
        );
        assert_eq!(
            detect_platform("https://www.pixiv.net/en/artworks/12345678"),
            Some(FetchPlatform::Pixiv)
        );
        assert_eq!(
            detect_platform("https://imgur.com/gallery/abcDE"),
            Some(FetchPlatform::Imgur)
        );
        assert_eq!(
            detect_platform("https://streamable.com/abcdef"),
            Some(FetchPlatform::Streamable)
        );
        assert_eq!(
            detect_platform("https://soundcloud.com/artist/track-name"),
            Some(FetchPlatform::SoundCloud)
        );
        assert_eq!(
            detect_platform("https://x.com/user/status/1234567890"),
            Some(FetchPlatform::Twitter)
        );

        // Direct CDN image/video links MUST NOT trigger platform extractors
        assert_eq!(detect_platform("https://i.redd.it/abc.png"), None);
        assert_eq!(detect_platform("https://i.imgur.com/abc.mp4"), None);
        assert_eq!(detect_platform("https://pbs.twimg.com/media/abc.jpg"), None);
        assert_eq!(detect_platform("https://i.pximg.net/img-original/img/123_p0.png"), None);
    }

    #[test]
    fn extracts_reddit_crosspost_pinterest_pixiv_imgur_soundcloud_and_og() {
        let reddit = serde_json::json!([{
            "data": {"children": [{"data": {
                "author": "alice",
                "title": "Demo",
                "crosspost_parent_list": [{
                    "author": "bob",
                    "title": "Original",
                    "secure_media": {"reddit_video": {"hls_url": "https://v.redd.it/x/HLSPlaylist.m3u8"}}
                }]
            }}]}
        }]);
        let post = parse_reddit_post(&reddit).unwrap();
        assert_eq!(
            post["secure_media"]["reddit_video"]["hls_url"].as_str(),
            Some("https://v.redd.it/x/HLSPlaylist.m3u8")
        );

        let pin_html = r#"<html><head><meta property="og:title" content="Art"></head>
            <script data-relay-response="true" type="application/json">{"data":{"images":{"orig":{"url":"https://i.pinimg.com/originals/a/b/c.jpg"}}}}</script></html>"#;
        let (pv, pi, pt) = extract_pinterest_from_html(pin_html);
        assert_eq!(pv, None);
        assert_eq!(pi.as_deref(), Some("https://i.pinimg.com/originals/a/b/c.jpg"));
        assert_eq!(pt.as_deref(), Some("Art"));

        assert_eq!(
            extract_pixiv_id("https://www.pixiv.net/en/artworks/98765432"),
            Some("98765432".to_owned())
        );
        assert_eq!(
            extract_imgur_target("https://imgur.com/a/MyAlbum"),
            Some((true, "MyAlbum".to_owned()))
        );

        let sc_html = r#"<script>window.__sc_hydration = [{"hydratable":"sound","data":{"title":"Lagu","user":{"username":"DJ"},"media":{"transcodings":[{"url":"https://api-v2.soundcloud.com/media/1/stream/progressive","format":{"protocol":"progressive"}}]}}}];</script>"#;
        let (st, sa, strans) = extract_soundcloud_hydration(sc_html).unwrap();
        assert_eq!(st, "Lagu");
        assert_eq!(sa.as_deref(), Some("DJ"));
        assert_eq!(strans[0].0, "progressive");

        let og_html = r#"<html><body><video><source src="/clips/demo.mp4"></video></body></html>"#;
        assert_eq!(
            extract_html_media_candidate(og_html, "https://example.com/post/1", is_public).as_deref(),
            Some("https://example.com/clips/demo.mp4")
        );
    }
}
