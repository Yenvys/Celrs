//! Zero-API Google Web & News search with DuckDuckGo/Bing web scraping + Google News RSS fallback.

use crate::downloader::http::{
    extract_attr, get_text, percent_encode, strip_html_tags, unescape_html_and_json_url,
};
use cel_plugin_api::{BotError, BotResult, SearchResultItem};

pub fn google_search(query: &str, news_only: bool) -> BotResult<Vec<SearchResultItem>> {
    let q = query.trim();
    if q.is_empty() {
        return Err(BotError::PluginExec("kata kunci pencarian kosong".to_owned()));
    }

    if news_only {
        return search_google_news_rss(q);
    }

    if let Ok(items) = search_duckduckgo_html(q)
        && !items.is_empty()
    {
        return Ok(items);
    }
    if let Ok(items) = search_bing_html(q)
        && !items.is_empty()
    {
        return Ok(items);
    }
    search_google_news_rss(q)
}

fn decode_percent_to_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(b) = u8::from_str_radix(hex_str, 16)
        {
            out.push(b);
            i += 3;
            continue;
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn unwrap_ddg_redirect(href: &str) -> String {
    let clean = unescape_html_and_json_url(href);
    if let Some(pos) = clean.find("uddg=") {
        let rest = &clean[pos + 5..];
        let end = rest.find('&').unwrap_or(rest.len());
        let decoded = decode_percent_to_utf8(&rest[..end]);
        if decoded.starts_with("http") {
            return decoded;
        }
    }
    if clean.starts_with("//") {
        return format!("https:{clean}");
    }
    clean
}

fn search_duckduckgo_html(query: &str) -> BotResult<Vec<SearchResultItem>> {
    let url = format!("https://html.duckduckgo.com/html/?q={}", percent_encode(query));
    let resp = get_text(
        &url,
        &[
            ("Accept", "text/html,application/xhtml+xml"),
            ("Accept-Language", "id,en-US;q=0.9,en;q=0.8"),
        ],
    )?;
    if resp.status >= 400 {
        return Err(BotError::PluginExec(format!("DDG HTTP {}", resp.status)));
    }
    Ok(parse_ddg_html(&resp.body))
}

fn parse_ddg_html(html: &str) -> Vec<SearchResultItem> {
    let mut items = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = html[pos..].find("result__a") {
        let abs = pos + rel;
        let tag_start = html[..abs].rfind('<').unwrap_or(abs);
        let Some(tag_end_rel) = html[tag_start..].find('>') else {
            break;
        };
        let tag_end = tag_start + tag_end_rel;
        let tag = &html[tag_start..=tag_end];
        let href = extract_attr(tag, "href").unwrap_or_default();
        let url = unwrap_ddg_redirect(&href);

        let close_a = html[tag_end + 1..].find("</a>").map(|i| tag_end + 1 + i);
        let title = close_a
            .map(|e| strip_html_tags(&html[tag_end + 1..e]))
            .unwrap_or_default();
        let next_pos = close_a.unwrap_or(tag_end + 1);

        let snippet = if let Some(s_rel) = html[next_pos..next_pos.saturating_add(1600).min(html.len())].find("result__snippet") {
            let s_abs = next_pos + s_rel;
            if let Some(gt) = html[s_abs..].find('>') {
                let start = s_abs + gt + 1;
                let end = html[start..]
                    .find("</")
                    .map_or(start, |i| start + i);
                strip_html_tags(&html[start..end])
            } else {
                String::new()
            }
        } else {
            String::new()
        };

        if !title.is_empty() && url.starts_with("http") {
            items.push(SearchResultItem {
                title,
                url,
                snippet,
                source: "Web".to_owned(),
            });
            if items.len() >= 8 {
                break;
            }
        }
        pos = next_pos + 1;
    }
    items
}

fn search_bing_html(query: &str) -> BotResult<Vec<SearchResultItem>> {
    let url = format!("https://www.bing.com/search?q={}&setlang=id", percent_encode(query));
    let resp = get_text(
        &url,
        &[
            ("Accept", "text/html,application/xhtml+xml"),
            ("Accept-Language", "id,en-US;q=0.9,en;q=0.8"),
        ],
    )?;
    if resp.status >= 400 {
        return Err(BotError::PluginExec(format!("Bing HTTP {}", resp.status)));
    }
    Ok(parse_bing_html(&resp.body))
}

fn parse_bing_html(html: &str) -> Vec<SearchResultItem> {
    let mut items = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = html[pos..].find("class=\"b_algo\"") {
        let abs = pos + rel;
        let block_end = html[abs + 14..]
            .find("class=\"b_algo\"")
            .map_or(html.len().min(abs + 3500), |n| abs + 14 + n);
        let block = &html[abs..block_end];
        pos = abs + 14;

        if let Some(h2_start) = block.find("<h2")
            && let Some(a_rel) = block[h2_start..].find("<a ")
        {
            let a_abs = h2_start + a_rel;
            let Some(gt) = block[a_abs..].find('>') else {
                continue;
            };
            let href = extract_attr(&block[a_abs..=a_abs + gt], "href").unwrap_or_default();
            let close_a = block[a_abs + gt + 1..]
                .find("</a>")
                .map_or(block.len(), |n| a_abs + gt + 1 + n);
            let title = strip_html_tags(&block[a_abs + gt + 1..close_a]);
            let snippet = block
                .find("<p")
                .and_then(|p| {
                    let s = block[p..].find('>')? + p + 1;
                    let e = block[s..].find("</p>")? + s;
                    Some(strip_html_tags(&block[s..e]))
                })
                .unwrap_or_default();

            if !title.is_empty() && href.starts_with("http") {
                items.push(SearchResultItem {
                    title,
                    url: unescape_html_and_json_url(&href),
                    snippet,
                    source: "Bing".to_owned(),
                });
                if items.len() >= 8 {
                    break;
                }
            }
        }
    }
    items
}

fn search_google_news_rss(query: &str) -> BotResult<Vec<SearchResultItem>> {
    let url = format!(
        "https://news.google.com/rss/search?q={}&hl=id&gl=ID&ceid=ID:id",
        percent_encode(query)
    );
    let resp = get_text(&url, &[("Accept", "application/rss+xml, application/xml, text/xml")])?;
    if resp.status >= 400 {
        return Err(BotError::PluginExec(format!("Google News HTTP {}", resp.status)));
    }
    Ok(parse_rss_items(&resp.body))
}

fn xml_tag_text(block: &str, tag: &str) -> String {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let Some(start) = block.find(&open) else {
        return String::new();
    };
    let Some(gt) = block[start..].find('>') else {
        return String::new();
    };
    let body_start = start + gt + 1;
    let Some(end) = block[body_start..].find(&close) else {
        return String::new();
    };
    let raw = block[body_start..body_start + end].trim();
    let raw = raw
        .strip_prefix("<![CDATA[")
        .and_then(|s| s.strip_suffix("]]>"))
        .unwrap_or(raw);
    unescape_html_and_json_url(raw)
}

fn decode_google_news_link(raw_url: &str) -> String {
    let Some(idx) = raw_url.find("articles/") else {
        return raw_url.to_owned();
    };
    let token = raw_url[idx + 9..]
        .split('?')
        .next()
        .unwrap_or("")
        .replace('-', "+")
        .replace('_', "/");
    let decoded = decode_base64_lossy(&token);
    if let Some(pos) = decoded.find("https://").or_else(|| decoded.find("http://")) {
        let extracted: String = decoded[pos..]
            .chars()
            .take_while(|c| c.is_ascii_graphic() && !matches!(c, '"' | '<' | '>'))
            .collect();
        if extracted.starts_with("http") {
            return extracted;
        }
    }
    raw_url.to_owned()
}

fn decode_base64_lossy(input: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut lut = [255u8; 256];
    for (idx, &b) in TABLE.iter().enumerate() {
        lut[b as usize] = idx as u8;
    }

    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0u8;
    for b in input.bytes() {
        if b == b'=' {
            break;
        }
        let val = lut[b as usize];
        if val == 255 {
            continue;
        }
        acc = (acc << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_rss_items(xml: &str) -> Vec<SearchResultItem> {
    let mut items = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = xml[pos..].find("<item>") {
        let abs = pos + rel;
        let Some(end_rel) = xml[abs..].find("</item>") else {
            break;
        };
        let block = &xml[abs..abs + end_rel];
        pos = abs + end_rel + 7;

        let title = xml_tag_text(block, "title");
        let link = decode_google_news_link(&xml_tag_text(block, "link"));
        let source = xml_tag_text(block, "source");
        let pub_date = xml_tag_text(block, "pubDate");
        if !title.is_empty() && link.starts_with("http") {
            items.push(SearchResultItem {
                title,
                url: link,
                snippet: pub_date,
                source,
            });
            if items.len() >= 8 {
                break;
            }
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ddg_and_google_news_rss() {
        let ddg = r#"<div class="result"><a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Frust-lang.org%2F">Rust Language</a><a class="result__snippet">Systems programming language</a></div>"#;
        let parsed = parse_ddg_html(ddg);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].title, "Rust Language");
        assert_eq!(parsed[0].url, "https://rust-lang.org/");

        let rss = r#"<rss><channel><item><title>Berita AI</title><link>https://example.com/ai</link><source>Detik</source><pubDate>Mon, 21 Dec 2026</pubDate></item></channel></rss>"#;
        let news = parse_rss_items(rss);
        assert_eq!(news.len(), 1);
        assert_eq!(news[0].source, "Detik");
    }
}
