//! Shared ureq HTTP client, percent-encoding, and HTML/JSON scraping utilities.

use cel_plugin_api::{BotError, BotResult};
use std::sync::OnceLock;
use std::time::Duration;
use ureq::Agent;
use ureq::ResponseExt;
use ureq::config::Config;

pub const DEFAULT_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";
pub const MAX_MEDIA_BYTES: u64 = 85 * 1024 * 1024;
const MAX_TEXT_BYTES: u64 = 8 * 1024 * 1024;

static AGENT: OnceLock<Agent> = OnceLock::new();
static FAST_AGENT: OnceLock<Agent> = OnceLock::new();
static BOUNDARY_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

const RANGE_PROBE_BYTES: usize = 512 * 1024;
const RANGE_WORKERS: usize = 4;

fn sanitize_header_param(raw: &str) -> String {
    raw.chars()
        .filter(|c| !matches!(c, '\r' | '\n' | '"'))
        .collect()
}

pub fn agent() -> &'static Agent {
    AGENT.get_or_init(|| {
        Config::builder()
            .input_buffer_size(64 * 1024)
            .output_buffer_size(32 * 1024)
            .max_idle_connections(8)
            .max_idle_connections_per_host(4)
            .timeout_connect(Some(Duration::from_secs(8)))
            .timeout_global(Some(Duration::from_secs(45)))
            .http_status_as_error(false)
            .build()
            .into()
    })
}

/// Short-timeout agent for metadata, search, oEmbed, and player API calls.
pub fn fast_agent() -> &'static Agent {
    FAST_AGENT.get_or_init(|| {
        Config::builder()
            .input_buffer_size(64 * 1024)
            .output_buffer_size(16 * 1024)
            .max_idle_connections(8)
            .max_idle_connections_per_host(4)
            .timeout_connect(Some(Duration::from_secs(5)))
            .timeout_global(Some(Duration::from_secs(8)))
            .http_status_as_error(false)
            .build()
            .into()
    })
}

pub struct TextResponse {
    pub status: u16,
    pub final_url: String,
    pub set_cookies: Vec<String>,
    pub body: String,
}

pub(crate) fn collect_cookies(headers: &ureq::http::HeaderMap) -> Vec<String> {
    headers
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|raw| raw.split(';').next())
        .map(str::trim)
        .filter(|kv| kv.contains('='))
        .map(ToOwned::to_owned)
        .collect()
}

fn get_text_with(client: &Agent, url: &str, headers: &[(&str, &str)]) -> BotResult<TextResponse> {
    let mut req = client.get(url).header("User-Agent", DEFAULT_UA);
    for &(k, v) in headers {
        req = req.header(k, v);
    }
    let resp = req
        .call()
        .map_err(|e| BotError::Download(format!("HTTP GET gagal ({url}): {e}")))?;
    let status = resp.status().as_u16();
    let final_url = resp.get_uri().to_string();
    let set_cookies = collect_cookies(resp.headers());
    let bytes = resp
        .into_body()
        .into_with_config()
        .limit(MAX_TEXT_BYTES)
        .read_to_vec()
        .map_err(|e| BotError::Download(format!("baca respons gagal: {e}")))?;
    Ok(TextResponse {
        status,
        final_url,
        set_cookies,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    })
}

pub fn get_text(url: &str, headers: &[(&str, &str)]) -> BotResult<TextResponse> {
    get_text_with(agent(), url, headers)
}

pub fn get_text_fast(url: &str, headers: &[(&str, &str)]) -> BotResult<TextResponse> {
    get_text_with(fast_agent(), url, headers)
}

pub fn resolve_redirect_url(url: &str) -> String {
    let resp = agent()
        .get(url)
        .config()
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
        .header("User-Agent", DEFAULT_UA)
        .call();
    if let Ok(r) = resp
        && let Some(loc) = r.headers().get("location").and_then(|v| v.to_str().ok())
        && loc.starts_with("http")
    {
        return loc.to_owned();
    }
    url.to_owned()
}

/// Status, `Location` and cookies of a page that answers with a redirect, without following it.
pub fn get_redirect(url: &str, headers: &[(&str, &str)]) -> BotResult<(u16, Option<String>, Vec<String>)> {
    let mut req = agent().get(url).config().max_redirects(0).build().header("User-Agent", DEFAULT_UA);
    for &(k, v) in headers {
        req = req.header(k, v);
    }
    let resp = req
        .call()
        .map_err(|e| BotError::Download(format!("HTTP GET gagal ({url}): {e}")))?;
    let location = resp.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_owned);
    Ok((resp.status().as_u16(), location, collect_cookies(resp.headers())))
}

pub fn get_bytes(url: &str, headers: &[(&str, &str)], max_bytes: u64) -> BotResult<Vec<u8>> {
    let mut req = agent().get(url).header("User-Agent", DEFAULT_UA);
    for &(k, v) in headers {
        req = req.header(k, v);
    }
    let resp = req
        .call()
        .map_err(|e| BotError::Download(format!("unduh media gagal: {e}")))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(BotError::Download(format!("HTTP {status} saat mengunduh media")));
    }
    resp.into_body()
        .into_with_config()
        .limit(max_bytes)
        .read_to_vec()
        .map_err(|e| BotError::Download(format!("unduh media melebihi batas / gagal: {e}")))
}

fn parse_content_range_total(header_val: &str) -> Option<u64> {
    let total = header_val.rsplit('/').next()?.trim();
    if total == "*" {
        return None;
    }
    total.parse::<u64>().ok()
}

/// Downloads a media URL using a ranged probe + up to 4 parallel chunks when the server
/// supports byte ranges (helps avoid YouTube CDN single-stream throttling). Falls back
/// cleanly to a single GET when ranges aren't supported.
pub fn get_bytes_ranged(url: &str, headers: &[(&str, &str)], max_bytes: u64) -> BotResult<Vec<u8>> {
    let probe_end = (RANGE_PROBE_BYTES as u64).min(max_bytes).saturating_sub(1);
    let range_hdr = format!("bytes=0-{probe_end}");
    let mut req = agent()
        .get(url)
        .header("User-Agent", DEFAULT_UA)
        .header("Range", &range_hdr);
    for &(k, v) in headers {
        req = req.header(k, v);
    }
    let resp = req
        .call()
        .map_err(|e| BotError::Download(format!("unduh media gagal: {e}")))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(BotError::Download(format!("HTTP {status} saat mengunduh media")));
    }

    let total_opt = if status == 206 {
        resp.headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range_total)
    } else {
        None
    };

    let first_chunk = resp
        .into_body()
        .into_with_config()
        .limit(max_bytes)
        .read_to_vec()
        .map_err(|e| BotError::Download(format!("unduh media melebihi batas / gagal: {e}")))?;

    let Some(total) = total_opt else {
        return Ok(first_chunk);
    };
    if total > max_bytes {
        return Err(BotError::Download("ukuran media melebihi batas".to_owned()));
    }
    let first_len = first_chunk.len() as u64;
    if first_len >= total || first_len == 0 {
        return Ok(first_chunk);
    }

    let remaining = total - first_len;
    let workers = RANGE_WORKERS.min(((remaining + RANGE_PROBE_BYTES as u64 - 1) / RANGE_PROBE_BYTES as u64) as usize).max(1);
    let chunk_size = (remaining + workers as u64 - 1) / workers as u64;

    let mut ranges = Vec::with_capacity(workers);
    let mut cursor = first_len;
    while cursor < total {
        let end = (cursor + chunk_size - 1).min(total - 1);
        ranges.push((cursor, end));
        cursor = end + 1;
    }

    let chunks_res: Vec<BotResult<Vec<u8>>> = std::thread::scope(|scope| {
        let handles: Vec<_> = ranges
            .into_iter()
            .map(|(start, end)| {
                scope.spawn(move || {
                    let rh = format!("bytes={start}-{end}");
                    let mut r = agent()
                        .get(url)
                        .header("User-Agent", DEFAULT_UA)
                        .header("Range", &rh);
                    for &(k, v) in headers {
                        r = r.header(k, v);
                    }
                    let resp = r
                        .call()
                        .map_err(|e| BotError::Download(format!("unduh chunk gagal: {e}")))?;
                    let st = resp.status().as_u16();
                    if st != 206 {
                        return Err(BotError::Download(format!("HTTP {st} saat mengunduh chunk")));
                    }
                    let expected = end - start + 1;
                    let data = resp
                        .into_body()
                        .into_with_config()
                        .limit(expected)
                        .read_to_vec()
                        .map_err(|e| BotError::Download(format!("baca chunk gagal: {e}")))?;
                    if data.len() as u64 != expected {
                        return Err(BotError::Download("ukuran chunk tidak sesuai".to_owned()));
                    }
                    Ok(data)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_else(|_| Err(BotError::Download("worker chunk panic".to_owned()))))
            .collect()
    });

    let mut out = Vec::with_capacity(total as usize);
    out.extend_from_slice(&first_chunk);
    for res in chunks_res {
        let part = match res {
            Ok(p) => p,
            Err(_) => return get_bytes(url, headers, max_bytes),
        };
        out.extend_from_slice(&part);
    }
    Ok(out)
}

pub fn post_json(
    url: &str,
    payload: &serde_json::Value,
    headers: &[(&str, &str)],
) -> BotResult<TextResponse> {
    let body = serde_json::to_string(payload)?;
    post_raw(url, "application/json", body.as_bytes(), headers)
}

pub fn post_json_fast(
    url: &str,
    payload: &serde_json::Value,
    headers: &[(&str, &str)],
) -> BotResult<TextResponse> {
    let body = serde_json::to_string(payload)?;
    post_raw_with(fast_agent(), url, "application/json", body.as_bytes(), headers)
}

pub fn post_form(
    url: &str,
    pairs: &[(&str, &str)],
    headers: &[(&str, &str)],
) -> BotResult<TextResponse> {
    let encoded: Vec<String> = pairs
        .iter()
        .map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v)))
        .collect();
    post_raw(
        url,
        "application/x-www-form-urlencoded; charset=UTF-8",
        encoded.join("&").as_bytes(),
        headers,
    )
}

fn post_raw_with(
    client: &Agent,
    url: &str,
    content_type: &str,
    body: &[u8],
    headers: &[(&str, &str)],
) -> BotResult<TextResponse> {
    let mut req = client
        .post(url)
        .header("User-Agent", DEFAULT_UA)
        .header("Content-Type", content_type);
    for &(k, v) in headers {
        req = req.header(k, v);
    }
    let resp = req
        .send(body)
        .map_err(|e| BotError::Download(format!("HTTP POST gagal ({url}): {e}")))?;
    let status = resp.status().as_u16();
    let set_cookies = collect_cookies(resp.headers());
    let bytes = resp
        .into_body()
        .into_with_config()
        .limit(MAX_TEXT_BYTES)
        .read_to_vec()
        .map_err(|e| BotError::Download(format!("baca respons POST gagal: {e}")))?;
    Ok(TextResponse {
        status,
        final_url: url.to_owned(),
        set_cookies,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    })
}

pub fn post_raw(
    url: &str,
    content_type: &str,
    body: &[u8],
    headers: &[(&str, &str)],
) -> BotResult<TextResponse> {
    post_raw_with(agent(), url, content_type, body, headers)
}

pub fn post_raw_fast(
    url: &str,
    content_type: &str,
    body: &[u8],
    headers: &[(&str, &str)],
) -> BotResult<TextResponse> {
    post_raw_with(fast_agent(), url, content_type, body, headers)
}

pub enum MultipartValue<'a> {
    Text(&'a str),
    File {
        filename: &'a str,
        mime: &'a str,
        bytes: &'a [u8],
    },
}

pub fn post_multipart(
    url: &str,
    parts: &[(&str, MultipartValue<'_>)],
    headers: &[(&str, &str)],
    max_resp_bytes: u64,
) -> BotResult<(u16, Vec<u8>)> {
    let seq = BOUNDARY_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let boundary = format!("----CelB{:x}{:x}{:x}", std::process::id(), seq, nanos);
    let mut body = Vec::with_capacity(4096);
    for (name, val) in parts {
        let safe_name = sanitize_header_param(name);
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        match val {
            MultipartValue::Text(txt) => {
                body.extend_from_slice(
                    format!("Content-Disposition: form-data; name=\"{safe_name}\"\r\n\r\n{txt}\r\n")
                        .as_bytes(),
                );
            }
            MultipartValue::File {
                filename,
                mime,
                bytes,
            } => {
                let safe_file = sanitize_header_param(filename);
                let safe_mime = sanitize_header_param(mime);
                body.extend_from_slice(
                    format!(
                        "Content-Disposition: form-data; name=\"{safe_name}\"; filename=\"{safe_file}\"\r\n\
                         Content-Type: {safe_mime}\r\n\r\n"
                    )
                    .as_bytes(),
                );
                body.extend_from_slice(bytes);
                body.extend_from_slice(b"\r\n");
            }
        }
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());

    let ctype = format!("multipart/form-data; boundary={boundary}");
    let mut req = agent()
        .post(url)
        .header("User-Agent", DEFAULT_UA)
        .header("Content-Type", &ctype);
    for &(k, v) in headers {
        req = req.header(k, v);
    }
    let resp = req
        .send(&body[..])
        .map_err(|e| BotError::Download(format!("multipart POST gagal ({url}): {e}")))?;
    let status = resp.status().as_u16();
    let bytes = resp
        .into_body()
        .into_with_config()
        .limit(max_resp_bytes)
        .read_to_vec()
        .map_err(|e| BotError::Download(format!("baca respons multipart gagal: {e}")))?;
    Ok((status, bytes))
}

pub fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    unescape_html_and_json_url(out.split_whitespace().collect::<Vec<_>>().join(" ").trim())
}

pub fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push_str(&format!("{b:02X}"));
        }
    }
    out
}

pub fn unescape_html_and_json_url(raw: &str) -> String {
    raw.replace("\\u0026", "&")
        .replace("\\u002F", "/")
        .replace("\\u002f", "/")
        .replace("\\u003D", "=")
        .replace("\\u003d", "=")
        .replace("\\u003F", "?")
        .replace("\\u003f", "?")
        .replace("\\u0025", "%")
        .replace("\\u002B", "+")
        .replace("\\u002b", "+")
        .replace("\\/", "/")
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

/// Extracts balanced `{...}` JSON text starting from `needle` (first `{` at or after `needle`).
pub fn extract_json_object_after<'a>(text: &'a str, needle: &str) -> Option<&'a str> {
    let start_idx = text.find(needle)?;
    let rest = &text[start_idx..];
    let brace_rel = rest.find('{')?;
    let json_slice = &rest[brace_rel..];

    let mut depth = 0usize;
    let mut in_str = false;
    let mut escaped = false;
    for (idx, ch) in json_slice.char_indices() {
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
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&json_slice[..=idx]);
                }
            }
            _ => {}
        }
    }
    None
}

pub fn extract_meta_content(html: &str, key: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let key_l = key.to_ascii_lowercase();
    let mut search_from = 0usize;
    while let Some(pos) = lower[search_from..].find("<meta") {
        let abs = search_from + pos;
        let end = lower[abs..].find('>')? + abs;
        let tag = &html[abs..=end];
        let tag_l = &lower[abs..=end];
        let matched = tag_l.contains(&format!("property=\"{key_l}\""))
            || tag_l.contains(&format!("property='{key_l}'"))
            || tag_l.contains(&format!("name=\"{key_l}\""))
            || tag_l.contains(&format!("name='{key_l}'"));
        if matched
            && let Some(val) = extract_attr(tag, "content")
        {
            return Some(unescape_html_and_json_url(&val));
        }
        search_from = end + 1;
    }
    None
}

pub fn extract_attr(tag: &str, attr: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    for quote in ['"', '\''] {
        let pat = format!("{attr}={quote}");
        if let Some(i) = lower.find(&pat) {
            let val_start = i + pat.len();
            if let Some(end) = tag[val_start..].find(quote) {
                return Some(tag[val_start..val_start + end].to_owned());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_object_extractor_handles_nested_strings() {
        let src = r#"window.__DATA__ = {"ok":true,"nested":{"txt":"} fake brace"},"n":1}; rest()"#;
        let got = extract_json_object_after(src, "window.__DATA__").unwrap();
        let v: serde_json::Value = serde_json::from_str(got).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["nested"]["txt"], "} fake brace");
    }

    #[test]
    fn meta_extractor_reads_og_video() {
        let html = r#"<html><head><meta property="og:video" content="https://cdn.example.com/v.mp4?a=1&amp;b=2"></head></html>"#;
        assert_eq!(
            extract_meta_content(html, "og:video").as_deref(),
            Some("https://cdn.example.com/v.mp4?a=1&b=2")
        );
    }

    #[test]
    fn sanitizes_multipart_header_params() {
        assert_eq!(sanitize_header_param("a\"\r\nX-Evil: 1.pdf"), "aX-Evil: 1.pdf");
    }
}
