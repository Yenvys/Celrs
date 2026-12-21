//! Music search & delivery (`play` audio-only and `spotify` thumbnail+info+audio) without external API keys.

use super::http::{MAX_MEDIA_BYTES, extract_meta_content, get_bytes, get_text, percent_encode};
use super::media::{self, extract_mp3_from_bytes, send_checked};
use super::yt;
use crate::ban::BanState;
use crate::throttle::SendThrottle;
use cel_plugin_api::{BotError, BotResult, YoutubeFormat};
use serde_json::Value;
use whatsapp_rust::UploadOptions;
use whatsapp_rust::bot::MessageContext;
use whatsapp_rust::media::{AudioOptions, ImageOptions, audio_message, image_message};
use whatsapp_rust::prelude::*;
use whatsapp_rust::wacore::download::MediaType;
use whatsapp_rust::waproto::whatsapp as wa;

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
    let html_meta = get_text(url, &[("Accept-Language", "en-US,en;q=0.9")]).ok();
    if let Some(ref resp) = html_meta
        && resp.status < 400
    {
        let title = extract_meta_content(&resp.body, "og:title").unwrap_or_default();
        let desc = extract_meta_content(&resp.body, "og:description").unwrap_or_default();
        let cover = extract_meta_content(&resp.body, "og:image");
        if !title.is_empty() {
            let (artist, album, year) = parse_spotify_og_description(&desc);
            return Some(TrackMeta {
                title,
                artist,
                album,
                duration_ms: None,
                genre: None,
                year,
                cover_url: cover,
                source_url: Some(url.to_owned()),
            });
        }
    }

    let oembed = format!("https://open.spotify.com/oembed?url={}", percent_encode(url));
    let resp = get_text(&oembed, &[]).ok()?;
    let v: Value = serde_json::from_str(&resp.body).ok()?;
    let title = v["title"].as_str()?.trim().to_owned();
    let cover_url = v["thumbnail_url"].as_str().map(str::to_owned);
    Some(TrackMeta {
        title,
        artist: String::new(),
        album: String::new(),
        duration_ms: None,
        genre: None,
        year: None,
        cover_url,
        source_url: Some(url.to_owned()),
    })
}

fn lookup_itunes_track(query: &str) -> Option<TrackMeta> {
    let url = format!(
        "https://itunes.apple.com/search?term={}&entity=song&limit=1",
        percent_encode(query)
    );
    let resp = get_text(&url, &[]).ok()?;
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

    Some(TrackMeta {
        title,
        artist,
        album,
        duration_ms,
        genre,
        year,
        cover_url,
        source_url,
    })
}

pub async fn play_and_send(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    query: &str,
) -> BotResult<()> {
    let q = query.trim().to_owned();
    let resolved = tokio::task::spawn_blocking(move || yt::resolve(&q, YoutubeFormat::Mp3))
        .await
        .map_err(|e| BotError::Download(format!("worker play gagal: {e}")))??;

    media::deliver_download(msg_ctx, throttle, ban, resolved).await
}

pub async fn spotify_and_send(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    query: &str,
) -> BotResult<()> {
    let raw = query.trim().to_owned();
    let (meta, audio_bytes, is_mp3) = tokio::task::spawn_blocking(move || {
        let mut meta_opt = clean_spotify_url(&raw).and_then(|u| lookup_spotify_url(&u));
        if meta_opt.is_none() {
            meta_opt = lookup_itunes_track(&raw);
        }

        let yt_query = match &meta_opt {
            Some(m) if !m.artist.is_empty() => format!("{} - {} audio", m.artist, m.title),
            Some(m) => format!("{} audio", m.title),
            None => raw.clone(),
        };

        let resolved = yt::resolve(&yt_query, YoutubeFormat::Mp3)
            .or_else(|_| yt::resolve(&raw, YoutubeFormat::Mp3))?;
        let raw_audio = resolved
            .audio_bytes
            .ok_or_else(|| BotError::Download("audio MP3 tidak tersedia".to_owned()))?;
        let (audio, mp3_flag) = if resolved.audio_is_mp3 {
            (raw_audio, true)
        } else if let Ok(converted) = extract_mp3_from_bytes(&raw_audio, "m4a") {
            (converted, true)
        } else {
            (raw_audio, false)
        };

        let final_meta = meta_opt.unwrap_or_else(|| TrackMeta {
            title: resolved.title.clone().unwrap_or_else(|| raw.clone()),
            artist: resolved.author.clone().unwrap_or_default(),
            album: String::new(),
            duration_ms: None,
            genre: None,
            year: None,
            cover_url: yt::extract_video_id(resolved.title.as_deref().unwrap_or(""))
                .map(|id| format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg")),
            source_url: None,
        });

        Ok::<_, BotError>((final_meta, audio, mp3_flag))
    })
    .await
    .map_err(|e| BotError::Download(format!("worker spotify gagal: {e}")))??;

    let cover_bytes = match meta.cover_url.clone() {
        Some(url) => tokio::task::spawn_blocking(move || get_bytes(&url, &[], MAX_MEDIA_BYTES).ok())
            .await
            .ok()
            .flatten()
            .filter(|b| !b.is_empty()),
        None => None,
    };

    let chat_jid = &msg_ctx.info.source.chat;
    let info_text = meta.format_caption();
    let mut audio_quote = msg_ctx.build_quote_context();

    if let Some(ref thumb) = cover_bytes
        && let Ok(img_up) = msg_ctx
            .client
            .upload(thumb.clone(), MediaType::Image, UploadOptions::default())
            .await
    {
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

    if let Some(thumb) = cover_bytes {
        let mut ad = wa::context_info::ExternalAdReplyInfo::default();
        ad.title = Some(meta.title.clone());
        if !meta.artist.is_empty() {
            ad.body = Some(meta.artist.clone());
        }
        ad.media_type = Some(wa::context_info::external_ad_reply_info::MediaType::IMAGE);
        ad.thumbnail = Some(thumb);
        ad.render_larger_thumbnail = Some(false);
        if let Some(ref url) = meta.source_url {
            ad.source_url = Some(url.clone());
        }
        audio_quote.external_ad_reply = waproto::protobuf::MessageField::some(ad);
    }

    let aud_up = msg_ctx
        .client
        .upload(audio_bytes, MediaType::Audio, UploadOptions::default())
        .await
        .map_err(|e| BotError::WhatsApp(format!("unggah audio gagal: {e}")))?;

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
