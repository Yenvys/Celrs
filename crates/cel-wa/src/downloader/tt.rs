//! Zero-API TikTok downloader: direct HTML hydration -> TikWM public form -> omdown fallback.

use super::http::{
    MAX_MEDIA_BYTES, extract_json_object_after, get_bytes, get_text, post_form,
    resolve_redirect_url,
};
use super::media::{MediaItem, ResolvedDownload, ensure_mp4_faststart};
use super::omdown;
use cel_plugin_api::{BotError, BotResult};
use serde_json::Value;

pub fn resolve(url: &str) -> BotResult<ResolvedDownload> {
    let clean_url = if url.contains("vt.tiktok.com") || url.contains("vm.tiktok.com") {
        resolve_redirect_url(url)
    } else {
        url.to_owned()
    };

    if let Ok(res) = resolve_via_html(&clean_url) {
        return Ok(res);
    }
    if let Ok(res) = resolve_via_tikwm(&clean_url) {
        return Ok(res);
    }
    omdown::resolve_social(&clean_url, "TikTok", "TikTok", true)
}

fn resolve_via_html(url: &str) -> BotResult<ResolvedDownload> {
    let page = get_text(
        url,
        &[
            ("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"),
            ("Accept-Language", "en-US,en;q=0.9"),
            ("Referer", "https://www.tiktok.com/"),
        ],
    )?;
    let json_str = extract_json_object_after(&page.body, "__UNIVERSAL_DATA_FOR_REHYDRATION__")
        .ok_or_else(|| BotError::Download("rehydration JSON TikTok tidak ditemukan".to_owned()))?;
    let root: Value = serde_json::from_str(json_str)?;
    let item = &root["__DEFAULT_SCOPE__"]["webapp.video-detail"]["itemInfo"]["itemStruct"];
    if !item.is_object() {
        return Err(BotError::Download("itemStruct TikTok kosong".to_owned()));
    }

    let cookie_hdr = page.set_cookies.join("; ");
    let mut dl_hdrs = vec![("Referer", "https://www.tiktok.com/")];
    if !cookie_hdr.is_empty() {
        dl_hdrs.push(("Cookie", cookie_hdr.as_str()));
    }

    let author = item["author"]["nickname"]
        .as_str()
        .or_else(|| item["author"]["uniqueId"].as_str())
        .map(ToOwned::to_owned);
    let title = item["desc"].as_str().map(ToOwned::to_owned);

    let mut items = Vec::new();
    if let Some(imgs) = item["imagePost"]["images"].as_array() {
        for img in imgs.iter().take(15) {
            if let Some(u) = img["imageURL"]["urlList"]
                .as_array()
                .and_then(|arr| arr.first())
                .and_then(Value::as_str)
                && let Ok(bytes) = get_bytes(u, &dl_hdrs, MAX_MEDIA_BYTES)
                && !bytes.is_empty()
            {
                items.push(MediaItem {
                    bytes,
                    is_video: false,
                    mime: None,
                });
            }
        }
    }

    if items.is_empty() {
        let vid_url = item["video"]["playAddr"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| item["video"]["downloadAddr"].as_str().filter(|s| !s.is_empty()))
            .or_else(|| {
                item["video"]["bitrateInfo"]
                    .as_array()
                    .and_then(|arr| arr.first())
                    .and_then(|b| b["PlayAddr"]["UrlList"].as_array())
                    .and_then(|arr| arr.first())
                    .and_then(Value::as_str)
            })
            .ok_or_else(|| BotError::Download("URL video TikTok tidak ada".to_owned()))?;
        let raw = get_bytes(vid_url, &dl_hdrs, MAX_MEDIA_BYTES)?;
        items.push(MediaItem {
            bytes: ensure_mp4_faststart(&raw),
            is_video: true,
            mime: Some("video/mp4".to_owned()),
        });
    }

    let audio_bytes = item["music"]["playUrl"]
        .as_str()
        .filter(|s| !s.is_empty())
        .and_then(|u| get_bytes(u, &dl_hdrs, MAX_MEDIA_BYTES).ok())
        .filter(|b| !b.is_empty());

    Ok(ResolvedDownload {
        platform: "TikTok",
        author,
        title,
        items,
        audio_bytes,
        audio_is_mp3: true,
        require_audio: true,
    })
}

fn resolve_via_tikwm(url: &str) -> BotResult<ResolvedDownload> {
    let resp = post_form(
        "https://www.tikwm.com/api/",
        &[("url", url), ("hd", "1")],
        &[("Referer", "https://www.tikwm.com/")],
    )?;
    let json: Value = serde_json::from_str(&resp.body)?;
    if json["code"].as_i64() != Some(0) {
        return Err(BotError::Download(
            json["msg"].as_str().unwrap_or("tikwm gagal").to_owned(),
        ));
    }
    let d = &json["data"];
    let author = d["author"]["nickname"]
        .as_str()
        .or_else(|| d["author"]["unique_id"].as_str())
        .map(ToOwned::to_owned);
    let title = d["title"].as_str().map(ToOwned::to_owned);

    let mut items = Vec::new();
    if let Some(imgs) = d["images"].as_array() {
        for u in imgs.iter().filter_map(Value::as_str).take(15) {
            if let Ok(bytes) = get_bytes(u, &[], MAX_MEDIA_BYTES)
                && !bytes.is_empty()
            {
                items.push(MediaItem {
                    bytes,
                    is_video: false,
                    mime: None,
                });
            }
        }
    }

    if items.is_empty() {
        let vid = d["hdplay"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| d["play"].as_str().filter(|s| !s.is_empty()))
            .or_else(|| d["wmplay"].as_str().filter(|s| !s.is_empty()))
            .ok_or_else(|| BotError::Download("tikwm tidak mengembalikan video".to_owned()))?;
        let raw = get_bytes(vid, &[], MAX_MEDIA_BYTES)?;
        items.push(MediaItem {
            bytes: ensure_mp4_faststart(&raw),
            is_video: true,
            mime: Some("video/mp4".to_owned()),
        });
    }

    let audio_bytes = d["music"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| d["music_info"]["play"].as_str().filter(|s| !s.is_empty()))
        .and_then(|u| get_bytes(u, &[], MAX_MEDIA_BYTES).ok())
        .filter(|b| !b.is_empty());

    Ok(ResolvedDownload {
        platform: "TikTok",
        author,
        title,
        items,
        audio_bytes,
        audio_is_mp3: true,
        require_audio: true,
    })
}
