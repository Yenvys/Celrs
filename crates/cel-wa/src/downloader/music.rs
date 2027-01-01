//! Music search & delivery (`play` audio-only and `spotify` thumbnail+info+audio) without external API keys.

use super::http::{extract_meta_content, get_bytes, get_text_fast, percent_encode};
use super::media::send_checked;
use super::yt;
use crate::ban::BanState;
use crate::throttle::SendThrottle;
use cel_plugin_api::{BotError, BotResult};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use whatsapp_rust::UploadOptions;
use whatsapp_rust::bot::MessageContext;
use whatsapp_rust::media::{AudioOptions, ImageOptions, audio_message, image_message};
use whatsapp_rust::prelude::*;
use whatsapp_rust::wacore::download::MediaType;
use whatsapp_rust::waproto::whatsapp as wa;

const META_CACHE_TTL: Duration = Duration::from_secs(60 * 60);
const MAX_META_CACHE: usize = 128;
const MAX_COVER_BYTES: u64 = 5 * 1024 * 1024;

static META_CACHE: LazyLock<Mutex<HashMap<String, (TrackMeta, Instant)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn cache_get_meta(key: &str) -> Option<TrackMeta> {
    let k = key.trim().to_ascii_lowercase();
    let now = Instant::now();
    let mut map = META_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let (meta, ts) = map.get(&k)?;
    if now.saturating_duration_since(*ts) < META_CACHE_TTL {
        return Some(meta.clone());
    }
    map.remove(&k);
    None
}

fn cache_set_meta(key: &str, meta: &TrackMeta) {
    let k = key.trim().to_ascii_lowercase();
    if k.is_empty() {
        return;
    }
    let now = Instant::now();
    let mut map = META_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if map.len() >= MAX_META_CACHE {
        map.retain(|_, (_, ts)| now.saturating_duration_since(*ts) < META_CACHE_TTL);
        if map.len() >= MAX_META_CACHE
            && let Some(oldest) = map
                .iter()
                .min_by_key(|(_, (_, ts))| *ts)
                .map(|(k, _)| k.clone())
        {
            map.remove(&oldest);
        }
    }
    map.insert(k, (meta.clone(), now));
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackMeta {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: Option<u64>,
    pub genre: Option<String>,
    pub year: Option<String>,
    pub cover_url: Option<String>,
    pub source_url: Option<String>,
}

impl TrackMeta {
    pub fn format_duration(&self) -> Option<String> {
        let secs = (self.duration_ms? / 1000) as u64;
        if secs == 0 {
            return None;
        }
        Some(format!("{}:{:02}", secs / 60, secs % 60))
    }

    pub fn format_caption(&self) -> String {
        let mut lines = vec![
            "♯ *SPOTIFY MUSIC*".to_owned(),
            format!("> *Judul:* {}", self.title),
        ];
        if !self.artist.is_empty() {
            lines.push(format!("> *Artis:* {}", self.artist));
        }
        if !self.album.is_empty() {
            lines.push(format!("> *Album:* {}", self.album));
        }
        if let Some(dur) = self.format_duration() {
            lines.push(format!("> *Durasi:* {dur}"));
        }
        match (&self.genre, &self.year) {
            (Some(g), Some(y)) => lines.push(format!("> *Info:* {g} · {y}")),
            (Some(g), None) => lines.push(format!("> *Genre:* {g}")),
            (None, Some(y)) => lines.push(format!("> *Rilis:* {y}")),
            (None, None) => {}
        }
        if let Some(url) = &self.source_url {
            lines.push(format!("> *Link:* {url}"));
        }
        lines.join("\n")
    }
}

pub fn parse_spotify_og_description(desc: &str) -> (String, String, Option<String>) {
    let parts: Vec<&str> = desc.split('·').map(str::trim).filter(|s| !s.is_empty()).collect();
    let artist = parts.first().copied().unwrap_or("").to_owned();
    let album = parts
        .get(1)
        .copied()
        .filter(|s| !matches!(s.to_ascii_lowercase().as_str(), "song" | "single" | "track"))
        .unwrap_or("")
        .to_owned();
    let year = parts
        .iter()
        .rev()
        .find(|s| s.len() == 4 && s.bytes().all(|b| b.is_ascii_digit()))
        .map(|s| (*s).to_owned());
    (artist, album, year)
}

fn clean_spotify_url(raw: &str) -> Option<String> {
    let tok = raw
        .split_whitespace()
        .find(|t| t.contains("open.spotify.com/") || t.contains("spotify.link/"))?;
    Some(tok.split('?').next().unwrap_or(tok).to_owned())
}

fn lookup_spotify_url(url: &str) -> Option<TrackMeta> {
    if let Some(cached) = cache_get_meta(url) {
        return Some(cached);
    }
    let html_meta = get_text_fast(url, &[("Accept-Language", "en-US,en;q=0.9")]).ok();
    if let Some(ref resp) = html_meta
        && resp.status < 400
    {
        let title = extract_meta_content(&resp.body, "og:title").unwrap_or_default();
        let desc = extract_meta_content(&resp.body, "og:description").unwrap_or_default();
        let cover = extract_meta_content(&resp.body, "og:image");
        if !title.is_empty() {
            let (artist, album, year) = parse_spotify_og_description(&desc);
            let meta = TrackMeta {
                title,
                artist,
                album,
                duration_ms: None,
                genre: None,
                year,
                cover_url: cover,
                source_url: Some(url.to_owned()),
            };
            cache_set_meta(url, &meta);
            return Some(meta);
        }
    }

    let oembed = format!("https://open.spotify.com/oembed?url={}", percent_encode(url));
    let resp = get_text_fast(&oembed, &[]).ok()?;
    let v: Value = serde_json::from_str(&resp.body).ok()?;
    let title = v["title"].as_str()?.trim().to_owned();
    let cover_url = v["thumbnail_url"].as_str().map(str::to_owned);
    let meta = TrackMeta {
        title,
        artist: String::new(),
        album: String::new(),
        duration_ms: None,
        genre: None,
        year: None,
        cover_url,
        source_url: Some(url.to_owned()),
    };
    cache_set_meta(url, &meta);
    Some(meta)
}

fn lookup_itunes_track(query: &str) -> Option<TrackMeta> {
    if let Some(cached) = cache_get_meta(query) {
        return Some(cached);
    }
    let url = format!(
        "https://itunes.apple.com/search?term={}&entity=song&limit=1",
        percent_encode(query)
    );
    let resp = get_text_fast(&url, &[]).ok()?;
    if resp.status >= 400 {
        return None;
    }
    let root: Value = serde_json::from_str(&resp.body).ok()?;
    let first = root["results"].as_array()?.first()?;
    let title = first["trackName"].as_str()?.trim().to_owned();
    let artist = first["artistName"].as_str().unwrap_or("").trim().to_owned();
    let album = first["collectionName"].as_str().unwrap_or("").trim().to_owned();
    let duration_ms = first["trackTimeMillis"].as_u64();
    let genre = first["primaryGenreName"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let year = first["releaseDate"]
        .as_str()
        .and_then(|d| d.get(0..4))
        .map(ToOwned::to_owned);
    let cover_url = first["artworkUrl100"]
        .as_str()
        .map(|u| u.replace("100x100bb", "600x600bb"));
    let source_url = first["trackViewUrl"].as_str().map(ToOwned::to_owned);

    let meta = TrackMeta {
        title,
        artist,
        album,
        duration_ms,
        genre,
        year,
        cover_url,
        source_url,
    };
    cache_set_meta(query, &meta);
    Some(meta)
}

fn download_cover(url: Option<&str>) -> Option<Vec<u8>> {
    let u = url?.trim();
    if u.is_empty() {
        return None;
    }
    get_bytes(u, &[], MAX_COVER_BYTES)
        .ok()
        .filter(|b| !b.is_empty())
}

pub async fn play_and_send(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    query: &str,
) -> BotResult<()> {
    let total_start = Instant::now();
    let q = query.trim().to_owned();
    let t_res = Instant::now();
    let (resolved, video_id) = tokio::task::spawn_blocking(move || yt::resolve_audio(&q))
        .await
        .map_err(|e| BotError::Download(format!("worker play gagal: {e}")))??;
    let resolve_ms = t_res.elapsed().as_millis();

    let audio_bytes = resolved
        .audio_bytes
        .ok_or_else(|| BotError::Download("audio tidak tersedia".to_owned()))?;
    let audio_kb = audio_bytes.len() / 1024;
    let mime = if resolved.audio_is_mp3 {
        "audio/mpeg"
    } else {
        "audio/mp4"
    };
    let t_up = Instant::now();
    let aud_up = msg_ctx
        .client
        .upload(audio_bytes, MediaType::Audio, UploadOptions::default())
        .await
        .map_err(|e| BotError::WhatsApp(format!("unggah audio gagal: {e}")))?;
    let upload_ms = t_up.elapsed().as_millis();
    let aud_opts = AudioOptions::default()
        .with_mimetype(mime)
        .with_ptt(false)
        .with_context_info(Box::new(msg_ctx.build_quote_context()));
    send_checked(
        msg_ctx,
        throttle,
        ban,
        &msg_ctx.info.source.chat,
        audio_message(aud_up, aud_opts),
    )
    .await?;
    tracing::info!(
        video_id = %video_id,
        audio_kb,
        resolve_ms,
        upload_ms,
        total_ms = total_start.elapsed().as_millis(),
        "play selesai"
    );
    Ok(())
}

pub async fn spotify_and_send(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    query: &str,
) -> BotResult<()> {
    let total_start = Instant::now();
    let raw = query.trim().to_owned();
    let t_fetch = Instant::now();

    let (meta, audio_bytes, is_mp3, mut cover_bytes, video_id) =
        if let Some(sp_url) = clean_spotify_url(&raw) {
            let meta_opt = tokio::task::spawn_blocking(move || lookup_spotify_url(&sp_url))
                .await
                .ok()
                .flatten();
            let yt_query = match &meta_opt {
                Some(m) if !m.artist.is_empty() => format!("{} - {} audio", m.artist, m.title),
                Some(m) => format!("{} audio", m.title),
                None => raw.clone(),
            };
            let cover_url = meta_opt.as_ref().and_then(|m| m.cover_url.clone());
            let raw_fallback = raw.clone();

            let (yt_res, cover_res) = tokio::join!(
                tokio::task::spawn_blocking(move || {
                    yt::resolve_audio(&yt_query).or_else(|err| {
                        if yt::is_not_found_error(&err) && yt_query != raw_fallback {
                            yt::resolve_audio(&raw_fallback)
                        } else {
                            Err(err)
                        }
                    })
                }),
                tokio::task::spawn_blocking(move || download_cover(cover_url.as_deref())),
            );
            let (resolved, vid) = yt_res
                .map_err(|e| BotError::Download(format!("worker spotify gagal: {e}")))??;
            let cover = cover_res.ok().flatten();
            let raw_audio = resolved
                .audio_bytes
                .ok_or_else(|| BotError::Download("audio tidak tersedia".to_owned()))?;
            let final_meta = meta_opt.unwrap_or_else(|| TrackMeta {
                title: resolved.title.clone().unwrap_or_else(|| raw.clone()),
                artist: resolved.author.clone().unwrap_or_default(),
                album: String::new(),
                duration_ms: None,
                genre: None,
                year: None,
                cover_url: Some(format!("https://i.ytimg.com/vi/{vid}/hqdefault.jpg")),
                source_url: Some(format!("https://www.youtube.com/watch?v={vid}")),
            });
            (final_meta, raw_audio, resolved.audio_is_mp3, cover, vid)
        } else {
            // Plain text query: run iTunes metadata + cover fetch in parallel with YouTube audio resolve.
            let raw_meta = raw.clone();
            let raw_yt = raw.clone();
            let (meta_res, yt_res) = tokio::join!(
                tokio::task::spawn_blocking(move || {
                    let meta = lookup_itunes_track(&raw_meta);
                    let cover = meta
                        .as_ref()
                        .and_then(|m| download_cover(m.cover_url.as_deref()));
                    (meta, cover)
                }),
                tokio::task::spawn_blocking(move || yt::resolve_audio(&raw_yt)),
            );
            let (resolved, vid) = yt_res
                .map_err(|e| BotError::Download(format!("worker spotify gagal: {e}")))??;
            let (meta_opt, cover) = meta_res.ok().unwrap_or((None, None));
            let raw_audio = resolved
                .audio_bytes
                .ok_or_else(|| BotError::Download("audio tidak tersedia".to_owned()))?;
            let final_meta = meta_opt.unwrap_or_else(|| TrackMeta {
                title: resolved.title.clone().unwrap_or_else(|| raw.clone()),
                artist: resolved.author.clone().unwrap_or_default(),
                album: String::new(),
                duration_ms: None,
                genre: None,
                year: None,
                cover_url: Some(format!("https://i.ytimg.com/vi/{vid}/hqdefault.jpg")),
                source_url: Some(format!("https://www.youtube.com/watch?v={vid}")),
            });
            (final_meta, raw_audio, resolved.audio_is_mp3, cover, vid)
        };

    // Only fetch fallback YouTube thumbnail if primary cover wasn't available yet.
    if cover_bytes.is_none()
        && let Some(url) = meta.cover_url.clone()
    {
        cover_bytes = tokio::task::spawn_blocking(move || download_cover(Some(&url)))
            .await
            .ok()
            .flatten();
    }

    let fetch_ms = t_fetch.elapsed().as_millis();
    let audio_kb = audio_bytes.len() / 1024;
    let chat_jid = &msg_ctx.info.source.chat;
    let info_text = meta.format_caption();
    let mut audio_quote = msg_ctx.build_quote_context();

    // Upload cover image and audio bytes concurrently.
    let t_up = Instant::now();
    let client = &msg_ctx.client;
    let cover_upload_fut = async {
        match cover_bytes {
            Some(thumb) => client
                .upload(thumb, MediaType::Image, UploadOptions::default())
                .await
                .ok(),
            None => None,
        }
    };
    let audio_upload_fut = client.upload(audio_bytes, MediaType::Audio, UploadOptions::default());
    let (img_up_opt, aud_up_res) = tokio::join!(cover_upload_fut, audio_upload_fut);
    let upload_ms = t_up.elapsed().as_millis();

    if let Some(img_up) = img_up_opt {
        let opts = ImageOptions::default()
            .with_mimetype("image/jpeg")
            .with_caption(&info_text)
            .with_context_info(Box::new(msg_ctx.build_quote_context()));
        if let Ok(sent_card) = send_checked(
            msg_ctx,
            throttle,
            ban,
            chat_jid,
            image_message(img_up, opts),
        )
        .await
        {
            let mut card_quote = wa::ContextInfo::default();
            card_quote.stanza_id = Some(sent_card.message_id.to_string());
            card_quote.participant = msg_ctx.client.pn().map(|p| p.to_string());
            card_quote.quoted_message =
                waproto::protobuf::MessageField::some((*sent_card.message).clone());
            audio_quote = card_quote;
        }
    } else {
        let _ = send_checked(
            msg_ctx,
            throttle,
            ban,
            chat_jid,
            wa::Message::text_with_context(&info_text, msg_ctx.build_quote_context()),
        )
        .await;
    }

    let aud_up = aud_up_res.map_err(|e| BotError::WhatsApp(format!("unggah audio gagal: {e}")))?;

    let mut aud_opts = AudioOptions::default()
        .with_mimetype(if is_mp3 { "audio/mpeg" } else { "audio/mp4" })
        .with_ptt(false)
        .with_context_info(Box::new(audio_quote));
    if let Some(ms) = meta.duration_ms
        && ms >= 1000
    {
        aud_opts = aud_opts.with_duration_seconds((ms / 1000) as u32);
    }

    send_checked(msg_ctx, throttle, ban, chat_jid, audio_message(aud_up, aud_opts)).await?;
    tracing::info!(
        video_id = %video_id,
        audio_kb,
        fetch_ms,
        upload_ms,
        total_ms = total_start.elapsed().as_millis(),
        "spotify selesai"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_spotify_og_description_fields() {
        let (artist, album, year) =
            parse_spotify_og_description("Gigi Perez · Sailor Song · Song · 2024");
        assert_eq!(artist, "Gigi Perez");
        assert_eq!(album, "Sailor Song");
        assert_eq!(year.as_deref(), Some("2024"));
    }

    #[test]
    fn cleans_spotify_track_url_from_text() {
        assert_eq!(
            clean_spotify_url("putar https://open.spotify.com/track/2262bWmqomIaJXwCRHr13j?si=abc sekarang"),
            Some("https://open.spotify.com/track/2262bWmqomIaJXwCRHr13j".to_owned())
        );
    }
}
