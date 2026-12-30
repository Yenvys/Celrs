//! Finds pages that show a photo and reads the text in it: puts the photo on a temporary host, has
//! Yandex Images look it up and Google Lens read it.
//!
//! The matches of Google Lens are only linked. The bot cannot read them: Google answers a headless
//! browser with a captcha. The link starts a new search for whoever opens it, because a search only
//! answers to the cookies it was started with.

use crate::ban::BanState;
use crate::downloader::http::{MultipartValue, get_redirect, get_text, percent_encode, post_multipart};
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
/// A photo of a full page would bury the matches. `.ocr` gives the whole text.
const MAX_TEXT_CHARS: usize = 1500;
const LANGUAGE: (&str, &str) = ("Accept-Language", "id-ID,id;q=0.9,en;q=0.8");

fn lens_link(photo: &str, question: &str) -> String {
    let link = format!("https://lens.google.com/uploadbyurl?url={}", percent_encode(photo));
    if question.is_empty() { link } else { format!("{link}&q={}", percent_encode(question)) }
}

/// Value of a query parameter, still percent-encoded.
fn param<'a>(url: &'a str, name: &str) -> Option<&'a str> {
    url.split_once('?')?.1.split('&').find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='))
}

/// Adds the words below `node` to `out`, each with the space or line break that follows it.
fn collect_words(node: &Value, out: &mut String) {
    if let (true, Some(word), Some(separator), true) =
        (node[0].is_array(), node[1].as_str(), node[2].as_str(), node[3][0].is_array())
    {
        out.push_str(word);
        out.push_str(separator);
    } else if let Some(children) = node.as_array() {
        children.iter().for_each(|child| collect_words(child, out));
    }
}

/// The text Lens found, one block per line. Empty when the photo has none, `None` when the answer
/// is not the expected one.
fn read_text(answer: &str) -> Option<String> {
    let answer: Value = serde_json::from_str(answer.trim_start_matches(")]}'").trim()).ok()?;
    let found = answer.as_array()?.iter().find(|part| part[0] == "fetch_query_formulation_metadata_response")?;
    let blocks = found[2][0][0].as_array().map(Vec::as_slice).unwrap_or_default();
    let lines = blocks.iter().map(|block| {
        let mut text = String::new();
        collect_words(block, &mut text);
        text.trim().to_owned()
    });
    Some(lines.filter(|line| !line.is_empty()).collect::<Vec<_>>().join("\n"))
}

/// Starts a Lens search and asks it for the text in the photo. The error is a note for the reader.
fn text_in(photo: &str) -> Result<String, &'static str> {
    const UNREADABLE: &str = "Teks di foto sedang tidak bisa dibaca";
    let started = get_redirect(&lens_link(photo, ""), &[LANGUAGE]);
    let Ok((300..=399, Some(results), cookies)) = started else {
        return Err(UNREADABLE);
    };
    // Lens leaves out the size of a photo it could not fetch.
    if param(&results, "vsdim").is_none() || param(&results, "lns_vfs") == Some("d") {
        return Err("Google tidak bisa membuka foto ini, link Lens di bawah mungkin kosong");
    }
    let (Some(search), Some(session)) = (param(&results, "vsrid"), param(&results, "lsessionid")) else {
        return Err(UNREADABLE);
    };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let url = format!(
        "https://lens.google.com/qfmetadata?vsrid={search}&lsessionid={session}&hl=id&qf=CAI%3D&st={now}&vpw=1903&vph=953&source=lens"
    );
    let answer = get_text(&url, &[LANGUAGE, ("Referer", &results), ("Cookie", &cookies.join("; "))]);
    answer.ok().filter(|a| a.status == 200).and_then(|a| read_text(&a.body)).ok_or(UNREADABLE)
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

fn report(photo: &str, question: &str, matches: Option<&[(String, String)]>, text: Result<&str, &str>) -> String {
    let (list, note) = match matches {
        None => ("Daftar situsnya sedang tidak bisa dibaca, coba lewat Google Lens.".to_owned(), ""),
        Some([]) => ("Tidak ada situs yang ketemu, coba lewat Google Lens.".to_owned(), ""),
        Some(found) => {
            let lines: Vec<String> =
                found.iter().enumerate().map(|(i, (title, url))| format!("{}. *{title}*\n{url}", i + 1)).collect();
            (lines.join("\n\n"), "> Dari Yandex, bisa ada yang cuma mirip\n")
        }
    };
    let (text, warning) = match text {
        Ok("") => (String::new(), String::new()),
        Ok(text) => {
            let cut = if text.chars().count() > MAX_TEXT_CHARS { "… (dipotong)" } else { "" };
            let text: String = text.chars().take(MAX_TEXT_CHARS).collect();
            (format!("*Teks di foto:*\n{text}{cut}\n\n"), String::new())
        }
        Err(why) => (String::new(), format!("> {why}\n")),
    };
    let label = if question.is_empty() { "Google Lens" } else { "Jawaban Google Lens" };
    format!("♯ *KECOCOKAN FOTO*\n\n{list}\n\n{text}{note}{warning}> {label}: {}", lens_link(photo, question))
}

/// Address of a photo, if there is one, and the question around it.
fn split_query(query: &str) -> (Option<&str>, String) {
    let link = query.split_whitespace().find(|word| word.contains("://"));
    let question: Vec<&str> = query.split_whitespace().filter(|word| Some(*word) != link).collect();
    (link, question.join(" "))
}

/// `query` may hold the address of a photo and a question for Lens. Without an address the sent or
/// quoted photo is used.
pub async fn search_and_send(msg_ctx: &MessageContext, throttle: &SendThrottle, ban: &BanState, query: &str) -> BotResult<()> {
    let (link, question) = split_query(query);
    // Checked first, so a wrong link does not cost a download.
    let link = link.map(web_url).transpose().map_err(BotError::PluginExec)?;
    let media = if link.is_some() {
        None
    } else {
        let media = download_target_media(msg_ctx).await?;
        if !matches!(media.kind, SourceKind::Image | SourceKind::Sticker) {
            return Err(BotError::PluginExec("target harus berupa foto atau stiker".to_owned()));
        }
        Some(media)
    };
    let body = tokio::task::spawn_blocking(move || -> BotResult<String> {
        let photo = match (link, media) {
            (Some(link), _) => link,
            (None, Some(media)) => host(&media)?,
            (None, None) => return Err(BotError::PluginExec("tidak ada foto".to_owned())),
        };
        let (matches, text) = std::thread::scope(|scope| {
            let text = scope.spawn(|| text_in(&photo));
            (search(&photo), text.join().unwrap_or(Err("Teks di foto sedang tidak bisa dibaca")))
        });
        Ok(report(&photo, &question, matches.as_deref(), text.as_deref().map_err(|why| *why)))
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
            lens_link("https://a.com/x%20y.jpg?b=1&c=2", ""),
            "https://lens.google.com/uploadbyurl?url=https%3A%2F%2Fa.com%2Fx%2520y.jpg%3Fb%3D1%26c%3D2"
        );
        assert_eq!(lens_link("https://a.com", "apa ini?"), "https://lens.google.com/uploadbyurl?url=https%3A%2F%2Fa.com&q=apa%20ini%3F");
    }

    #[test]
    fn separates_the_link_from_the_question() {
        assert_eq!(split_query("https://a.com/x.jpg  beli di mana"), (Some("https://a.com/x.jpg"), "beli di mana".to_owned()));
        assert_eq!(split_query(" beli di mana "), (None, "beli di mana".to_owned()));
        assert_eq!(split_query(""), (None, String::new()));
    }

    #[test]
    fn reads_parameters_by_their_whole_name() {
        let url = "https://www.google.com/search?lns_vsrid=x&vsrid=a%3D&vsdim=1,2&hl=";
        assert_eq!(param(url, "vsrid"), Some("a%3D"));
        assert_eq!(param(url, "hl"), Some(""));
        assert_eq!(param(url, "vs"), None);
        assert_eq!(param("https://a.com", "vsrid"), None);
    }

    /// Shortened from a real answer.
    #[test]
    fn reads_the_text_lens_found() {
        let answer = r#")]}'

[["fetch_query_formulation_metadata_response",[["DetectedObject-WholeImage",[[0.5,0.5,1,1,null,1]],null,[]]],[[[[[],[[[[[2],"Halo"," ",[[0.09,0.2,0.1,0.09,0,1]]],[[3],"dunia"," ",[[0.23,0.2,0.13,0.09,0,1]]]],[[0.3,0.2,0.5,0.09,0,1]]]],[[0.3,0.2,0.5,0.09,0,1]],null,null,"text:0:a"],[[6],[[[[[8],"kedua","",[[0.1,0.4,0.1,0.09,0,1]]],[[9],":"," ",[[0.2,0.4,0.1,0.09,0,1]]],[[10],"123","",[[0.4,0.4,0.1,0.09,0,1]]]],[[0.2,0.4,0.4,0.09,0,1]]]],[[0.2,0.4,0.4,0.09,0,1]],null,null,"text:0:b"]]],"id"],null],["di",193]]"#;
        assert_eq!(read_text(answer).as_deref(), Some("Halo dunia\nkedua: 123"));
    }

    #[test]
    fn a_photo_without_text_is_not_a_failure() {
        assert_eq!(read_text(r#")]}'

[["fetch_query_formulation_metadata_response",[],[null,"id"]],["di",1]]"#).as_deref(), Some(""));
        for broken in ["", "<html>captcha</html>", ")]}'\n[[\"di\",1]]"] {
            assert_eq!(read_text(broken), None, "{broken}");
        }
    }

    #[test]
    fn reports_text_question_and_warning() {
        let long = "é".repeat(MAX_TEXT_CHARS + 1);
        let cut = report("https://a.com/x.jpg", "", None, Ok(&long));
        assert!(cut.contains("*Teks di foto:*") && cut.contains("(dipotong)"));
        assert!(!report("https://a.com/x.jpg", "", None, Ok("")).contains("Teks"));
        let asked = report("https://a.com/x.jpg", "apa ini", None, Err("gagal"));
        assert!(asked.contains("> gagal\n> Jawaban Google Lens: ") && asked.ends_with("&q=apa%20ini"));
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
            assert!(report("https://a.com/x.jpg", "", matches, Ok("")).contains("https://lens.google.com/"));
        }
    }

    /// Talks to Yandex: `cargo test -p cel-wa lens -- --ignored --nocapture`
    #[test]
    #[ignore = "butuh internet"]
    fn live_search_finds_sites() {
        let photo = "https://upload.wikimedia.org/wikipedia/commons/3/3a/Cat03.jpg";
        let found = search(photo).unwrap();
        println!("{}", report(photo, "", Some(&found), Ok("")));
        assert_eq!(found.len(), MAX_MATCHES);
    }

    /// Talks to Google. `LENS_PHOTO` is the address of a photo with text in it.
    #[test]
    #[ignore = "butuh internet"]
    fn live_lens_reads_text() {
        let photo = std::env::var("LENS_PHOTO").expect("isi LENS_PHOTO");
        let text = text_in(&photo).unwrap();
        println!("{text}");
        assert!(!text.is_empty());
    }
}
