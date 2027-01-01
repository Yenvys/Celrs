//! SSRF-safe HTTP client handling User-Agent, Referer, Range (explicit, 206 continuation, resume),
//! manual redirect validation, domain-scoped cookies, Response headers, and timeouts.

use super::validator::{GuardedResolver, IpAllowFn, resolve_redirect_uri, validate_url};
use crate::downloader::http::{DEFAULT_UA, MAX_MEDIA_BYTES, collect_cookies};
use crate::ssweb::guard::is_public;
use cel_core::format_bytes;
use cel_plugin_api::{BotError, BotResult};
use std::collections::{HashMap, HashSet};
use std::io::{self, Read};
use std::time::{Duration, Instant};
use ureq::Agent;
use ureq::Error as UreqError;
use ureq::config::Config;
use ureq::http::{HeaderMap, Uri};
use ureq::unversioned::transport::DefaultConnector;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
const DEFAULT_MAX_REDIRECTS: usize = 10;
const MAX_HTML_BYTES: u64 = 8 * 1024 * 1024;
const MAX_RANGE_CHUNKS: usize = 128;
const MAX_RESUME_RETRIES: usize = 3;
const READ_BUF_SIZE: usize = 32 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentRangeInfo {
    pub start: u64,
    pub end: u64,
    pub total: Option<u64>,
}

pub(crate) type CookieJar = HashMap<String, HashMap<String, String>>;

#[derive(Debug)]
pub(crate) enum FetchErr {
    SizeLimit { actual: Option<u64>, limit: u64 },
    Other(BotError),
}

impl From<BotError> for FetchErr {
    fn from(err: BotError) -> Self {
        Self::Other(err)
    }
}

impl From<FetchErr> for BotError {
    fn from(err: FetchErr) -> Self {
        match err {
            FetchErr::SizeLimit {
                actual: Some(actual),
                limit,
            } => BotError::Download(format!(
                "ukuran berkas ({}) melebihi batas maksimum ({})",
                format_bytes(actual),
                format_bytes(limit)
            )),
            FetchErr::SizeLimit {
                actual: None,
                limit,
            } => BotError::Download(format!(
                "ukuran berkas melebihi batas maksimum ({})",
                format_bytes(limit)
            )),
            FetchErr::Other(e) => e,
        }
    }
}

#[derive(Debug, Clone)]
pub struct HttpOptions {
    pub user_agent: String,
    pub referer: Option<String>,
    pub range: Option<String>,
    pub extra_headers: Vec<(String, String)>,
    pub initial_cookies: CookieJar,
    pub timeout: Duration,
    pub max_redirects: usize,
    pub max_bytes: u64,
    pub allow_ip: IpAllowFn,
}

impl Default for HttpOptions {
    fn default() -> Self {
        Self {
            user_agent: DEFAULT_UA.to_owned(),
            referer: None,
            range: None,
            extra_headers: Vec::new(),
            initial_cookies: HashMap::new(),
            timeout: DEFAULT_TIMEOUT,
            max_redirects: DEFAULT_MAX_REDIRECTS,
            max_bytes: MAX_MEDIA_BYTES,
            allow_ip: is_public,
        }
    }
}

#[derive(Debug, Clone)]
pub struct HttpFetchResponse {
    pub status: u16,
    pub final_url: String,
    pub redirect_chain: Vec<String>,
    pub content_type: Option<String>,
    pub content_disposition_filename: Option<String>,
    pub content_length: Option<u64>,
    pub content_range: Option<ContentRangeInfo>,
    pub accept_ranges: bool,
    pub cookies: Vec<String>,
    pub cookie_jar: CookieJar,
    pub body: Vec<u8>,
}

pub(crate) fn merge_cookie_jar(dst: &mut CookieJar, src: &CookieJar) {
    for (domain, pairs) in src {
        let entry = dst.entry(domain.clone()).or_default();
        for (k, v) in pairs {
            entry.insert(k.clone(), v.clone());
        }
    }
}

fn build_agent(allow_ip: IpAllowFn, call_timeout: Duration) -> Agent {
    let resolve_t = Duration::from_secs(5).min(call_timeout);
    let connect_t = Duration::from_secs(10).min(call_timeout);
    let recv_resp_t = Duration::from_secs(15).min(call_timeout);
    let per_read_t = Duration::from_secs(20).min(call_timeout);

    let cfg = Config::builder()
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .user_agent("")
        .input_buffer_size(32 * 1024)
        .output_buffer_size(16 * 1024)
        .max_idle_connections(4)
        .max_idle_connections_per_host(2)
        .timeout_resolve(Some(resolve_t))
        .timeout_connect(Some(connect_t))
        .timeout_recv_response(Some(recv_resp_t))
        .timeout_per_read(Some(per_read_t))
        .timeout_per_call(Some(call_timeout))
        .build();

    Agent::with_parts(cfg, DefaultConnector::default(), GuardedResolver { allow_ip })
}

pub fn normalize_range_header(raw: &str) -> BotResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BotError::Download("nilai _--range_ tidak boleh kosong".to_owned()));
    }
    let spec = trimmed
        .strip_prefix("bytes=")
        .or_else(|| trimmed.strip_prefix("BYTES="))
        .unwrap_or(trimmed)
        .trim();
    let Some((start_s, end_s)) = spec.split_once('-') else {
        return Err(BotError::Download(
            "format _--range_ tidak valid (contoh: _0-1048575_ atau _bytes=0-1023_)".to_owned(),
        ));
    };
    let start_ok = start_s.is_empty() || start_s.bytes().all(|b| b.is_ascii_digit());
    let end_ok = end_s.is_empty() || end_s.bytes().all(|b| b.is_ascii_digit());
    if !start_ok || !end_ok || (start_s.is_empty() && end_s.is_empty()) {
        return Err(BotError::Download(
            "format _--range_ harus berupa angka seperti _0-1048575_".to_owned(),
        ));
    }
    if let (Ok(s), Ok(e)) = (start_s.parse::<u64>(), end_s.parse::<u64>())
        && e < s
    {
        return Err(BotError::Download(
            "nilai akhir _--range_ tidak boleh lebih kecil dari nilai awal".to_owned(),
        ));
    }
    Ok(format!("bytes={spec}"))
}

pub fn parse_content_range(raw: &str) -> Option<ContentRangeInfo> {
    let rest = raw.trim().strip_prefix("bytes")?.trim();
    let (span, total_str) = rest.split_once('/')?;
    let total = if total_str.trim() == "*" {
        None
    } else {
        Some(total_str.trim().parse::<u64>().ok()?)
    };
    let (start_s, end_s) = span.trim().split_once('-')?;
    let start = start_s.trim().parse::<u64>().ok()?;
    let end = end_s.trim().parse::<u64>().ok()?;
    if end < start {
        return None;
    }
    Some(ContentRangeInfo { start, end, total })
}

fn sanitize_filename_part(raw: &str) -> Option<String> {
    let last = raw.rsplit(['/', '\\']).next()?.trim();
    let clean: String = last
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '"' | '<' | '>' | '|' | ':' | '*' | '?'))
        .collect();
    let clean = clean.trim();
    (!matches!(clean, "" | "." | "..")).then(|| clean.to_owned())
}

fn percent_decode_lossy(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((h << 4) | l) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_content_disposition_filename(header: &str) -> Option<String> {
    let mut fallback: Option<String> = None;
    for part in header.split(';') {
        let p = part.trim();
        let lower = p.to_ascii_lowercase();
        if lower.starts_with("filename*=") {
            let val = p.split_once('=')?.1.trim().trim_matches('"');
            let encoded = val
                .split_once("''")
                .map(|(_, after)| after)
                .unwrap_or(val);
            let decoded = percent_decode_lossy(encoded);
            if let Some(clean) = sanitize_filename_part(&decoded) {
                return Some(clean);
            }
        } else if lower.starts_with("filename=") {
            let val = p.split_once('=')?.1.trim().trim_matches('"');
            if let Some(clean) = sanitize_filename_part(val) {
                fallback = Some(clean);
            }
        }
    }
    fallback
}

/// Host-specific referer defaults when caller did not explicitly provide one.
pub fn auto_referer_for_url(uri: &Uri) -> Option<&'static str> {
    let host = uri.host()?.to_ascii_lowercase();
    if host == "i.pximg.net" || host.ends_with(".pximg.net") {
        Some("https://www.pixiv.net/")
    } else if host == "sinaimg.cn" || host.ends_with(".sinaimg.cn") {
        Some("https://weibo.com/")
    } else if host == "hdslb.com" || host.ends_with(".hdslb.com") || host.ends_with(".bilivideo.com") {
        Some("https://www.bilibili.com/")
    } else {
        None
    }
}

fn origin_referer(uri: &Uri) -> Option<String> {
    let scheme = uri.scheme_str()?;
    let auth = uri.authority()?.as_str();
    Some(format!("{scheme}://{auth}/"))
}

fn store_domain_cookies(jar: &mut HashMap<String, HashMap<String, String>>, host: &str, headers: &HeaderMap) {
    let key = host.to_ascii_lowercase();
    let entry = jar.entry(key).or_default();
    for kv in collect_cookies(headers) {
        if let Some((name, val)) = kv.split_once('=') {
            entry.insert(name.trim().to_owned(), val.trim().to_owned());
        }
    }
}

fn cookies_for_host(jar: &HashMap<String, HashMap<String, String>>, host: &str) -> String {
    let lower = host.to_ascii_lowercase();
    let mut pairs = Vec::new();
    for (domain, map) in jar {
        if lower == *domain || lower.ends_with(&format!(".{domain}")) {
            for (k, v) in map {
                pairs.push(format!("{k}={v}"));
            }
        }
    }
    pairs.join("; ")
}

fn header_str(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn map_ureq_err(err: UreqError, context: &str) -> BotError {
    match err {
        UreqError::Timeout(_) => BotError::Download(format!("{context}: koneksi atau transfer timeout")),
        UreqError::Io(ref e) if e.kind() == io::ErrorKind::PermissionDenied => {
            BotError::Download(e.to_string())
        }
        other => BotError::Download(format!("{context}: {other}")),
    }
}

struct HopResponse {
    final_uri: Uri,
    redirect_chain: Vec<String>,
    cookie_jar: HashMap<String, HashMap<String, String>>,
    response: ureq::http::Response<ureq::Body>,
}

fn execute_with_redirects(
    agent: &Agent,
    initial_uri: Uri,
    opts: &HttpOptions,
    range_override: Option<&str>,
    referer_override: Option<&str>,
    deadline: Instant,
) -> BotResult<HopResponse> {
    let mut current = initial_uri;
    let mut redirect_chain = Vec::new();
    let mut visited = HashSet::from([current.to_string()]);
    let mut cookie_jar: CookieJar = opts.initial_cookies.clone();

    for hop in 0..=opts.max_redirects {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(BotError::Download("timeout sebelum respons diterima".to_owned()));
        }

        let current_str = current.to_string();
        let host = current.host().unwrap_or("");
        let mut req = agent
            .get(&current_str)
            .config()
            .timeout_per_call(Some(remaining))
            .build()
            .header("User-Agent", &opts.user_agent)
            .header("Accept", "*/*")
            .header("Accept-Language", "en-US,en;q=0.9,id;q=0.8");

        if let Some(rf) = referer_override
            .or(opts.referer.as_deref())
            .or_else(|| auto_referer_for_url(&current))
        {
            req = req.header("Referer", rf);
        }

        if let Some(rng) = range_override.or(opts.range.as_deref()) {
            req = req.header("Range", rng);
        }

        let cookie_hdr = cookies_for_host(&cookie_jar, host);
        if !cookie_hdr.is_empty() {
            req = req.header("Cookie", &cookie_hdr);
        }

        for (k, v) in &opts.extra_headers {
            req = req.header(k.as_str(), v.as_str());
        }

        let resp = req
            .call()
            .map_err(|e| map_ureq_err(e, "HTTP request gagal"))?;
        store_domain_cookies(&mut cookie_jar, host, resp.headers());

        let status = resp.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if hop >= opts.max_redirects {
                return Err(BotError::Download(format!(
                    "terlalu banyak redirect (>{} lompatan)",
                    opts.max_redirects
                )));
            }
            let Some(loc) = header_str(resp.headers(), "location") else {
                return Err(BotError::Download(format!(
                    "server menjawab HTTP {status} tanpa header Location"
                )));
            };
            let next_uri = resolve_redirect_uri(&current, &loc, opts.allow_ip)?;
            let next_str = next_uri.to_string();
            if !visited.insert(next_str.clone()) {
                return Err(BotError::Download("terdeteksi redirect loop".to_owned()));
            }
            redirect_chain.push(current_str);
            current = next_uri;
            continue;
        }

        return Ok(HopResponse {
            final_uri: current,
            redirect_chain,
            cookie_jar,
            response: resp,
        });
    }

    Err(BotError::Download("melebihi batas maksimum redirect".to_owned()))
}

fn looks_like_html_prefix(prefix: &[u8]) -> bool {
    let trimmed = prefix
        .iter()
        .copied()
        .skip_while(|b| b.is_ascii_whitespace())
        .take(32)
        .collect::<Vec<u8>>();
    let lower = String::from_utf8_lossy(&trimmed).to_ascii_lowercase();
    lower.starts_with("<!doctype html") || lower.starts_with("<html") || lower.starts_with("<head")
}

fn read_bounded_body(
    body: ureq::Body,
    max_bytes: u64,
    content_type_is_html: bool,
    enforce_html_cap: bool,
    deadline: Instant,
) -> Result<Vec<u8>, (Vec<u8>, FetchErr, bool)> {
    let mut reader = body.into_reader();
    let mut out = Vec::new();
    let mut buf = [0u8; READ_BUF_SIZE];
    let mut is_html = content_type_is_html;

    loop {
        if Instant::now() >= deadline {
            return Err((
                out,
                FetchErr::Other(BotError::Download(
                    "timeout saat mengunduh body respons".to_owned(),
                )),
                false,
            ));
        }
        match reader.read(&mut buf) {
            Ok(0) => return Ok(out),
            Ok(n) => {
                if out.is_empty() && !is_html && looks_like_html_prefix(&buf[..n]) {
                    is_html = true;
                }
                let effective_cap = if enforce_html_cap && is_html {
                    max_bytes.min(MAX_HTML_BYTES)
                } else {
                    max_bytes
                };
                let next_len = (out.len() + n) as u64;
                if next_len > effective_cap {
                    return Err((
                        out,
                        FetchErr::SizeLimit {
                            actual: Some(next_len),
                            limit: effective_cap,
                        },
                        false,
                    ));
                }
                out.extend_from_slice(&buf[..n]);
            }
            Err(e) => {
                let resumable = matches!(
                    e.kind(),
                    io::ErrorKind::UnexpectedEof
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionAborted
                );
                return Err((
                    out,
                    FetchErr::Other(BotError::Download(format!(
                        "gagal membaca body respons: {e}"
                    ))),
                    resumable,
                ));
            }
        }
    }
}

/// Fetches `raw_url` while keeping size-limit failures typed so stream handlers can fall back cleanly.
pub(crate) fn fetch_bytes_checked(
    raw_url: &str,
    opts: &HttpOptions,
) -> Result<HttpFetchResponse, FetchErr> {
    let initial_uri = validate_url(raw_url, opts.allow_ip)?;
    let normalized_range = opts
        .range
        .as_deref()
        .map(normalize_range_header)
        .transpose()?;
    let mut effective_opts = opts.clone();
    effective_opts.range = normalized_range;

    let deadline = Instant::now() + effective_opts.timeout;
    let agent = build_agent(effective_opts.allow_ip, effective_opts.timeout);

    let mut active_referer: Option<String> = effective_opts.referer.clone();
    let mut hop = execute_with_redirects(
        &agent,
        initial_uri.clone(),
        &effective_opts,
        None,
        active_referer.as_deref(),
        deadline,
    )?;

    // Automatic hotlink bypass: if server returns 403 and caller didn't pass `--referer`,
    // retry once with the destination origin as Referer.
    if hop.response.status().as_u16() == 403 && effective_opts.referer.is_none()
        && let Some(orig_ref) = origin_referer(&hop.final_uri)
        && let Ok(retry_hop) = execute_with_redirects(
            &agent,
            hop.final_uri.clone(),
            &effective_opts,
            None,
            Some(&orig_ref),
            deadline,
        )
        && (200..300).contains(&retry_hop.response.status().as_u16())
    {
        active_referer = Some(orig_ref);
        hop = retry_hop;
    }

    let status = hop.response.status().as_u16();
    if status == 416 {
        return Err(FetchErr::Other(BotError::Download(
            "server menolak rentang byte yang diminta (HTTP 416 Range Not Satisfiable)".to_owned(),
        )));
    }
    if !(200..300).contains(&status) {
        let host = hop.final_uri.host().unwrap_or("server");
        return Err(FetchErr::Other(BotError::Download(format!(
            "HTTP {status} dari {host}"
        ))));
    }

    let content_type = header_str(hop.response.headers(), "content-type");
    let content_disposition_filename = header_str(hop.response.headers(), "content-disposition")
        .and_then(|v| parse_content_disposition_filename(&v));
    let content_length = header_str(hop.response.headers(), "content-length")
        .and_then(|v| v.parse::<u64>().ok());
    let content_range = header_str(hop.response.headers(), "content-range")
        .and_then(|v| parse_content_range(&v));
    let accept_ranges = header_str(hop.response.headers(), "accept-ranges")
        .is_some_and(|v| v.eq_ignore_ascii_case("bytes"))
        || content_range.is_some();

    let expected_total = content_range
        .as_ref()
        .and_then(|r| r.total)
        .or(content_length);
    if let Some(total) = expected_total
        && effective_opts.range.is_none()
        && total > effective_opts.max_bytes
    {
        return Err(FetchErr::SizeLimit {
            actual: Some(total),
            limit: effective_opts.max_bytes,
        });
    }

    let ct_is_html = content_type
        .as_deref()
        .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("text/html"));

    let initial_body = hop.response.into_body();
    let mut resume_retries = 0usize;

    let mut body_bytes = match read_bounded_body(
        initial_body,
        effective_opts.max_bytes,
        ct_is_html,
        effective_opts.range.is_none(),
        deadline,
    ) {
        Ok(b) => b,
        Err((partial, err, resumable)) => {
            if resumable
                && effective_opts.range.is_none()
                && accept_ranges
                && !partial.is_empty()
                && expected_total.is_some_and(|tot| (partial.len() as u64) < tot)
            {
                resume_retries = 1;
                partial
            } else {
                return Err(err);
            }
        }
    };

    // Continue via Range when server answered 206 partial chunk or when a resumable stream dropped.
    let mut chunk_loops = 0usize;
    let need_more = |cur_len: usize, retries: usize| -> bool {
        let missing_total = expected_total.is_some_and(|tot| (cur_len as u64) < tot);
        let cont_206 = effective_opts.range.is_none()
            && status == 206
            && content_range
                .as_ref()
                .and_then(|r| r.total)
                .is_some_and(|tot| (cur_len as u64) < tot);
        let cont_resume = retries > 0 && retries <= MAX_RESUME_RETRIES && missing_total;
        cont_206 || cont_resume
    };

    while need_more(body_bytes.len(), resume_retries) && chunk_loops < MAX_RANGE_CHUNKS {
        chunk_loops += 1;
        let offset = body_bytes.len() as u64;
        if offset >= effective_opts.max_bytes {
            return Err(FetchErr::SizeLimit {
                actual: expected_total,
                limit: effective_opts.max_bytes,
            });
        }
        let range_hdr = format!("bytes={offset}-");
        let next_hop = execute_with_redirects(
            &agent,
            hop.final_uri.clone(),
            &effective_opts,
            Some(&range_hdr),
            active_referer.as_deref(),
            deadline,
        )?;
        let next_st = next_hop.response.status().as_u16();
        if next_st == 416 {
            break;
        }
        if next_st != 206 && !(next_st == 200 && offset == 0) {
            return Err(FetchErr::Other(BotError::Download(format!(
                "gagal melanjutkan Range unduhan (HTTP {next_st})"
            ))));
        }

        let remaining_cap = effective_opts.max_bytes - offset;
        match read_bounded_body(
            next_hop.response.into_body(),
            remaining_cap,
            false,
            false,
            deadline,
        ) {
            Ok(chunk) => {
                if chunk.is_empty() {
                    break;
                }
                body_bytes.extend_from_slice(&chunk);
                resume_retries = 0;
            }
            Err((partial, err, resumable)) => {
                if resumable && !partial.is_empty() && resume_retries < MAX_RESUME_RETRIES {
                    body_bytes.extend_from_slice(&partial);
                    resume_retries += 1;
                } else {
                    return Err(match err {
                        FetchErr::SizeLimit { actual, .. } => FetchErr::SizeLimit {
                            actual: actual.map(|a| a.saturating_add(offset)),
                            limit: effective_opts.max_bytes,
                        },
                        other => other,
                    });
                }
            }
        }
    }

    let final_url = hop.final_uri.to_string();
    let host_key = hop.final_uri.host().unwrap_or("");
    let final_cookies = {
        let joined = cookies_for_host(&hop.cookie_jar, host_key);
        if joined.is_empty() {
            Vec::new()
        } else {
            vec![joined]
        }
    };

    Ok(HttpFetchResponse {
        status,
        final_url,
        redirect_chain: hop.redirect_chain,
        content_type,
        content_disposition_filename,
        content_length,
        content_range,
        accept_ranges,
        cookies: final_cookies,
        cookie_jar: hop.cookie_jar,
        body: body_bytes,
    })
}

/// Fetches `raw_url` with full URL validation, redirects, headers, Range support, and timeouts.
pub fn fetch_bytes(raw_url: &str, opts: &HttpOptions) -> BotResult<HttpFetchResponse> {
    fetch_bytes_checked(raw_url, opts).map_err(Into::into)
}

pub fn fetch_text(raw_url: &str, opts: &HttpOptions) -> BotResult<(HttpFetchResponse, String)> {
    let mut text_opts = opts.clone();
    text_opts.max_bytes = text_opts.max_bytes.min(MAX_HTML_BYTES);
    let resp = fetch_bytes(raw_url, &text_opts)?;
    let text = String::from_utf8_lossy(&resp.body).into_owned();
    Ok((resp, text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;

    fn allow_all(_: std::net::IpAddr) -> bool {
        true
    }

    fn spawn_http_server<F>(handler: F) -> String
    where
        F: Fn(String, &mut std::net::TcpStream) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut s = stream;
                let mut req_buf = [0u8; 4096];
                let n = s.read(&mut req_buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&req_buf[..n]).into_owned();
                handler(req, &mut s);
            }
        });
        format!("http://{addr}")
    }

    #[test]
    fn parses_content_disposition_and_content_range() {
        assert_eq!(
            parse_content_disposition_filename(
                "attachment; filename=\"fallback.bin\"; filename*=UTF-8''laporan%202026%20final.pdf"
            )
            .as_deref(),
            Some("laporan 2026 final.pdf")
        );
        assert_eq!(
            parse_content_disposition_filename("inline; filename=\"../../etc/passwd\"").as_deref(),
            Some("passwd")
        );
        assert_eq!(
            parse_content_range("bytes 0-1023/4096"),
            Some(ContentRangeInfo {
                start: 0,
                end: 1023,
                total: Some(4096),
            })
        );
        assert_eq!(
            normalize_range_header("0-511").unwrap(),
            "bytes=0-511"
        );
        assert!(normalize_range_header("500-100").is_err());
    }

    #[test]
    fn sends_user_agent_referer_cookies_and_follows_redirects() {
        let base = spawn_http_server(|req, stream| {
            let lower = req.to_ascii_lowercase();
            if req.starts_with("GET /start ") {
                let _ = stream.write_all(
                    b"HTTP/1.1 302 Found\r\nLocation: /media/file.png\r\nSet-Cookie: tok=abc123; Path=/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            } else if req.starts_with("GET /media/file.png ") {
                let has_ua = lower.contains("user-agent: custombot/1.0");
                let has_ref = lower.contains("referer: https://ref.example.com/post");
                let has_cookie = lower.contains("cookie: tok=abc123");
                if !has_ua || !has_ref || !has_cookie {
                    let msg = format!("missing headers:\n{req}");
                    let head = format!(
                        "HTTP/1.1 400 Bad Request\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        msg.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(msg.as_bytes());
                    return;
                }
                let body = b"\x89PNG\r\n\x1a\nHELLO";
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"pic.png\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
            }
        });

        let opts = HttpOptions {
            user_agent: "CustomBot/1.0".to_owned(),
            referer: Some("https://ref.example.com/post".to_owned()),
            allow_ip: allow_all,
            ..Default::default()
        };
        let res = fetch_bytes(&format!("{base}/start"), &opts).unwrap();
        assert_eq!(res.status, 200);
        assert_eq!(res.final_url, format!("{base}/media/file.png"));
        assert_eq!(res.redirect_chain, vec![format!("{base}/start")]);
        assert_eq!(res.content_disposition_filename.as_deref(), Some("pic.png"));
        assert_eq!(res.body, b"\x89PNG\r\n\x1a\nHELLO");
    }

    #[test]
    fn handles_explicit_range_and_206_multi_chunk_continuation() {
        let base = spawn_http_server(|req, stream| {
            let full = b"ABCDEFGHIJ";
            let lower = req.to_ascii_lowercase();
            if lower.contains("range: bytes=0-3") {
                let _ = stream.write_all(
                    b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-3/10\r\nContent-Length: 4\r\nConnection: close\r\n\r\nABCD",
                );
            } else if lower.contains("range: bytes=5-") {
                let _ = stream.write_all(
                    b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 5-9/10\r\nContent-Length: 5\r\nConnection: close\r\n\r\nFGHIJ",
                );
            } else {
                // Server forces chunked 206 on initial GET
                let _ = stream.write_all(&[
                    b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-4/10\r\nContent-Length: 5\r\nConnection: close\r\n\r\n".as_slice(),
                    &full[..5],
                ].concat());
            }
        });

        let explicit = fetch_bytes(
            &format!("{base}/chunked"),
            &HttpOptions {
                range: Some("0-3".to_owned()),
                allow_ip: allow_all,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(explicit.body, b"ABCD");

        let stitched = fetch_bytes(
            &format!("{base}/chunked"),
            &HttpOptions {
                allow_ip: allow_all,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(stitched.body, b"ABCDEFGHIJ");
    }

    #[test]
    fn retries_403_with_origin_referer_and_resumes_truncated_range_stream() {
        let base = spawn_http_server(|req, stream| {
            let lower = req.to_ascii_lowercase();
            if req.starts_with("GET /hotlink ") {
                if lower.contains("referer: http://127.0.0.1:") {
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nOKAY",
                    );
                } else {
                    let _ = stream.write_all(
                        b"HTTP/1.1 403 Forbidden\r\nContent-Length: 6\r\nConnection: close\r\n\r\nDENIED",
                    );
                }
            } else if req.starts_with("GET /resume ") {
                if lower.contains("range: bytes=4-") {
                    let _ = stream.write_all(
                        b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 4-9/10\r\nContent-Length: 6\r\nConnection: close\r\n\r\n456789",
                    );
                } else {
                    // Advertise Accept-Ranges and total length 10, send only 4 bytes, then drop TCP
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: 10\r\nConnection: close\r\n\r\n0123",
                    );
                }
            }
        });

        let hotlink = fetch_bytes(
            &format!("{base}/hotlink"),
            &HttpOptions {
                allow_ip: allow_all,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(hotlink.body, b"OKAY");

        let resumed = fetch_bytes(
            &format!("{base}/resume"),
            &HttpOptions {
                allow_ip: allow_all,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(resumed.body, b"0123456789");
    }

    #[test]
    fn blocks_redirect_to_private_ip_and_enforces_timeout() {
        let redir = spawn_http_server(|_req, stream| {
            let _ = stream.write_all(
                b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9999/secret\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        });
        // Even if initial connection isn't filtered by allow_all, test validator on redirect directly:
        let uri: Uri = format!("{redir}/x").parse().unwrap();
        assert!(resolve_redirect_uri(&uri, "http://127.0.0.1:9999/secret", is_public).is_err());

        let slow = spawn_http_server(|_req, stream| {
            std::thread::sleep(Duration::from_millis(600));
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        });
        let err = fetch_bytes(
            &format!("{slow}/slow"),
            &HttpOptions {
                timeout: Duration::from_millis(150),
                allow_ip: allow_all,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("timeout"), "{err}");
    }

    #[test]
    fn size_limit_error_formats_sub_megabyte_limits_without_zero_mb() {
        let err: BotError = FetchErr::SizeLimit {
            actual: Some(1_363_148),
            limit: 524_288,
        }
        .into();
        let msg = err.to_string();
        assert!(msg.contains("1.3 MB"), "{msg}");
        assert!(msg.contains("512.0 KB"), "{msg}");
        assert!(!msg.contains("(0 MB)"), "{msg}");
    }
}
