//! Google Lens: puts a photo on a temporary host and replies with a link that searches for it.
//!
//! The owner opens the link. The bot cannot read the results: Google answers a headless browser
//! with a captcha, and a result page stays empty in any browser but the one that started it.

use crate::ban::BanState;
use crate::downloader::http::{MultipartValue, percent_encode, post_multipart};
use crate::downloader::media::send_checked;
use crate::media_ops::{IncomingMedia, SourceKind, download_target_media};
use crate::ssweb::web_url;
use crate::throttle::SendThrottle;
use cel_plugin_api::{BotError, BotResult};
use serde_json::Value;
use whatsapp_rust::bot::MessageContext;
use whatsapp_rust::prelude::MessageBuilderExt;
use whatsapp_rust::waproto::whatsapp as wa;

/// Deletes files by itself after 7 days, so photos do not stay public for good.
// shortcut: one host, add a second one when it turns out to be down often.
const PHOTO_HOST: &str = "https://tmpfile.link/api/upload";

fn lens_link(photo: &str) -> String {
    format!("https://lens.google.com/uploadbyurl?url={}", percent_encode(photo))
}

fn hosted_photo(status: u16, answer: &[u8]) -> BotResult<String> {
    let answer: Value = serde_json::from_slice(answer).unwrap_or_default();
    match answer["downloadLinkEncoded"].as_str() {
        Some(link) if status < 400 && link.starts_with("https://") => Ok(link.to_owned()),
        _ => Err(BotError::PluginExec(format!("tmpfile.link tidak memberi link foto (HTTP {status})"))),
    }
}

fn host(photo: &IncomingMedia) -> BotResult<String> {
    let file = MultipartValue::File { filename: &photo.filename, mime: &photo.mime, bytes: &photo.bytes };
    let (status, answer) = post_multipart(PHOTO_HOST, &[("file", file)], &[], 64 * 1024)?;
    hosted_photo(status, &answer)
}

/// `query` may hold the address of a photo. Without one the sent or quoted photo is used.
pub async fn search_and_send(msg_ctx: &MessageContext, throttle: &SendThrottle, ban: &BanState, query: &str) -> BotResult<()> {
    let (photo, note) = if query.contains("://") {
        (web_url(query).map_err(BotError::PluginExec)?, "")
    } else {
        let media = download_target_media(msg_ctx).await?;
        if !matches!(media.kind, SourceKind::Image | SourceKind::Sticker) {
            return Err(BotError::PluginExec("target harus berupa foto atau stiker".to_owned()));
        }
        let hosted = tokio::task::spawn_blocking(move || host(&media))
            .await
            .map_err(|e| BotError::PluginExec(format!("worker Lens gagal: {e}")))??;
        (hosted, "\n> Fotonya kehapus sendiri setelah 7 hari")
    };
    let body = format!("♯ *GOOGLE LENS*\n\n{}\n\n> Buka link di atas buat lihat hasilnya{note}\n> By Cel", lens_link(&photo));
    send_checked(
        msg_ctx,
        throttle,
        ban,
        &msg_ctx.info.source.chat,
        wa::Message::text_with_context(&body, msg_ctx.build_quote_context()),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photo_address_survives_inside_the_link() {
        assert_eq!(
            lens_link("https://a.com/x%20y.jpg?b=1&c=2"),
            "https://lens.google.com/uploadbyurl?url=https%3A%2F%2Fa.com%2Fx%2520y.jpg%3Fb%3D1%26c%3D2"
        );
    }

    #[test]
    fn reads_the_address_of_the_hosted_photo() {
        let answer = br#"{"fileName":"a b.jpg","downloadLink":"https://d.tmpfile.link/public/1/a b.jpg","downloadLinkEncoded":"https://d.tmpfile.link/public/1/a%20b.jpg","size":1}"#;
        assert_eq!(hosted_photo(200, answer).unwrap(), "https://d.tmpfile.link/public/1/a%20b.jpg");
    }

    #[test]
    fn a_refused_photo_is_an_error() {
        let link = br#"{"downloadLinkEncoded":"https://d.tmpfile.link/a.jpg"}"#;
        let answers: [(u16, &[u8]); 4] =
            [(500, link), (200, b"<html>500</html>"), (200, b"{}"), (200, br#"{"downloadLinkEncoded":"javascript:1"}"#)];
        for (status, answer) in answers {
            assert!(hosted_photo(status, answer).is_err(), "{status} {}", String::from_utf8_lossy(answer));
        }
    }
}
