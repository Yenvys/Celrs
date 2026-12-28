//! Finds pages that show a photo: puts it on a temporary host and has Yandex Images look it up.
//!
//! Google Lens is only linked. The bot cannot read its results: Google answers a headless browser
//! with a captcha, and a result page stays empty in any browser but the one that started it.

use crate::ban::BanState;
use crate::downloader::http::{MultipartValue, get_text, percent_encode, post_multipart};
use crate::downloader::media::send_checked;
use crate::media_ops::{IncomingMedia, SourceKind, download_target_media};
use crate::ssweb::web_url;
use crate::throttle::SendThrottle;
use cel_plugin_api::{BotError, BotResult};
use serde_json::Value;
use std::collections::HashSet;
use whatsapp_rust::bot::MessageContext;
use whatsapp_rust::prelude::MessageBuilderExt;
use whatsapp_rust::waproto::whatsapp as wa;

/// Deletes files by itself after 7 days, so photos do not stay public for good.
// shortcut: one host, add a second one when it turns out to be down often.
const PHOTO_HOST: &str = "https://tmpfile.link/api/upload";
const SEARCH_URL: &str = "https://yandex.com/images/search?rpt=imageview&cbir_page=sites&url=";
/// Yandex adds this to every address.
const TRACKING: &str = "utm_medium=organic&utm_source=yandexsmartcamera";
const MAX_MATCHES: usize = 5;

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

/// Title and address of the best pages, one per site. `None` when the page holds no result list,
/// which is also what a captcha looks like.
fn read_matches(page: &str) -> Option<Vec<(String, String)>> {
    let state = page.split("data-state=\"").skip(1).filter_map(|s| s.split('"').next()).find(|s| s.contains("cbirSites"))?;
    // `&amp;` goes last, or an escaped quote inside a title would break the JSON.
    let state = state.replace("&quot;", "\"").replace("&#39;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&");
    let state: Value = serde_json::from_str(&state).ok()?;
    let mut seen = HashSet::new();
    let found = state["initialState"]["cbirSites"]["sites"].as_array()?.iter().filter_map(|site| {
        let domain = site["domain"].as_str()?;
        let url = site["url"].as_str().filter(|u| u.starts_with("http"))?;
        if !seen.insert(domain) {
            return None;
        }
        let title = site["title"].as_str().unwrap_or_default().replace('*', "");
        let title: String = title.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(80).collect();
        let title = if title.is_empty() { domain.to_owned() } else { title };
        Some((title, url.replace(TRACKING, "").trim_end_matches(['?', '&']).to_owned()))
    });
    Some(found.take(MAX_MATCHES).collect())
}

fn search(photo: &str) -> Option<Vec<(String, String)>> {
    let page = get_text(&format!("{SEARCH_URL}{}", percent_encode(photo)), &[("Accept-Language", "en-US,en;q=0.9")]).ok()?;
    read_matches(&page.body)
}

fn report(photo: &str, matches: Option<&[(String, String)]>) -> String {
    let (list, note) = match matches {
        None => ("Daftar situsnya sedang tidak bisa dibaca, coba lewat Google Lens.".to_owned(), ""),
        Some([]) => ("Tidak ada situs yang ketemu, coba lewat Google Lens.".to_owned(), ""),
        Some(found) => {
            let lines: Vec<String> =
                found.iter().enumerate().map(|(i, (title, url))| format!("{}. *{title}*\n{url}", i + 1)).collect();
            (lines.join("\n\n"), "> Dari Yandex, bisa ada yang cuma mirip\n")
        }
    };
    format!("♯ *KECOCOKAN FOTO*\n\n{list}\n\n{note}> Google Lens: {}", lens_link(photo))
}

/// `query` may hold the address of a photo. Without one the sent or quoted photo is used.
pub async fn search_and_send(msg_ctx: &MessageContext, throttle: &SendThrottle, ban: &BanState, query: &str) -> BotResult<()> {
    let media = if query.contains("://") {
        None
    } else {
        let media = download_target_media(msg_ctx).await?;
        if !matches!(media.kind, SourceKind::Image | SourceKind::Sticker) {
            return Err(BotError::PluginExec("target harus berupa foto atau stiker".to_owned()));
        }
        Some(media)
    };
    let query = query.to_owned();
    let body = tokio::task::spawn_blocking(move || -> BotResult<String> {
        let photo = match media {
            Some(media) => host(&media)?,
            None => web_url(&query).map_err(BotError::PluginExec)?,
        };
        Ok(report(&photo, search(&photo).as_deref()))
    })
    .await
    .map_err(|e| BotError::PluginExec(format!("worker Lens gagal: {e}")))??;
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

    fn page(sites: Value) -> String {
        let state = serde_json::json!({"initialState": {"cbirSites": {"sites": sites}}}).to_string();
        let state = state.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;");
        format!("<div data-state=\"{{&quot;x&quot;:1}}\"></div><div id=\"a\" data-state=\"{state}\"></div>")
    }

    #[test]
    fn lists_the_best_page_of_five_sites() {
        let site = |title: &str, domain: &str, url: &str| serde_json::json!({"title": title, "domain": domain, "url": url});
        let found = read_matches(&page(serde_json::json!([
            site("Judul  *\"a\" &quot;\n<b>", "a.com", &format!("https://a.com/1?{TRACKING}")),
            site("dobel", "a.com", "https://a.com/2"),
            site("jahat", "x.com", "javascript:1"),
            site("", "b.com", &format!("https://b.com/?id=1&{TRACKING}")),
            site("c", "c.com", "https://c.com"),
            site("d", "d.com", "https://d.com"),
            site("e", "e.com", "https://e.com"),
            site("f", "f.com", "https://f.com"),
        ])))
        .unwrap();
        assert_eq!(found.len(), 5);
        assert_eq!(found[0], ("Judul \"a\" &quot; <b>".to_owned(), "https://a.com/1".to_owned()));
        assert_eq!(found[1], ("b.com".to_owned(), "https://b.com/?id=1".to_owned()));
        assert_eq!(found[4].0, "e");
    }

    #[test]
    fn a_page_without_results_still_leads_to_lens() {
        assert_eq!(read_matches("<html>captcha</html>"), None);
        assert_eq!(read_matches(&page(serde_json::json!([]))), Some(Vec::new()));
        for matches in [None, Some(&[][..])] {
            assert!(report("https://a.com/x.jpg", matches).contains("https://lens.google.com/"));
        }
    }

    /// Talks to Yandex: `cargo test -p cel-wa lens -- --ignored --nocapture`
    #[test]
    #[ignore = "butuh internet"]
    fn live_search_finds_sites() {
        let photo = "https://upload.wikimedia.org/wikipedia/commons/3/3a/Cat03.jpg";
        let found = search(photo).unwrap();
        println!("{}", report(photo, Some(&found)));
        assert_eq!(found.len(), MAX_MATCHES);
    }
}
