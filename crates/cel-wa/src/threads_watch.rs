//! Threads recent-search watcher for `https://claude.ai/referral/...` links.
//!
//! Supports optional authenticated cookies (`THREADS_COOKIE` / `THREADS_SESSIONID`),
//! an external HTTPS relay (`RFR_RELAY_URL` + optional `RFR_RELAY_TOKEN`), and
//! in-memory session/token caching to minimize requests from shared NAT IPs.

use crate::downloader::http::{
    extract_json_object_after, get_text, post_form, post_json, unescape_html_and_json_url,
};
use cel_core::unix_now_secs;
use cel_plugin_api::{BotError, BotResult};
use cel_store::RfrLogins;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

const SEARCH_QUERY: &str = "claude referral";
const SEARCH_PAGE_URL: &str = "https://www.threads.com/search?q=claude%20referral&serp_type=default";
const GRAPHQL_URL: &str = "https://www.threads.com/graphql/query";
const SESSION_CACHE_TTL_SECS: i64 = 1800;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeReferralHit {
    pub referral_url: String,
    pub username: String,
    pub post_url: String,
    pub taken_at: i64,
}

#[derive(Clone)]
struct CachedThreadsSession {
    lsd: String,
    /// Required by GraphQL for logged-in sessions; `None` when anonymous.
    fb_dtsg: Option<String>,
    doc_id: String,
    vars: Value,
    cookie_header: String,
    csrf_token: String,
    cookie_key: Option<String>,
    fetched_at: i64,
}

static THREADS_SESSION: LazyLock<Mutex<Option<CachedThreadsSession>>> =
    LazyLock::new(|| Mutex::new(None));

pub(crate) fn env_non_empty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

pub(crate) fn is_rate_limit_message(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("429")
        || lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("too many requests")
        || lower.contains("please wait")
}

fn configured_threads_cookie(logins: &RfrLogins) -> Option<String> {
    if !logins.threads_cookie.is_empty() {
        return Some(logins.threads_cookie.clone());
    }
    if let Some(raw) = env_non_empty("THREADS_COOKIE") {
        return Some(raw);
    }
    env_non_empty("THREADS_SESSIONID").map(|sid| {
        if sid.contains("sessionid=") {
            sid
        } else {
            format!("sessionid={sid}")
        }
    })
}

pub fn status_label(logins: &RfrLogins) -> &'static str {
    let has_relay = env_non_empty("RFR_RELAY_URL").is_some();
    let has_cookie = configured_threads_cookie(logins).is_some();
    match (has_relay, has_cookie) {
        (true, true) => "AKTIF (Relay + Cookie)",
        (true, false) => "AKTIF (Relay)",
        (false, true) => "AKTIF (Cookie)",
        (false, false) => "AKTIF (Anonim)",
    }
}

fn merge_cookies(base: Option<&str>, set_cookies: &[String]) -> String {
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut upsert = |raw: &str| {
        let Some((k, v)) = raw.split_once('=') else {
            return;
        };
        let key = k.trim();
        let val = v.trim();
        if key.is_empty() || val.is_empty() {
            return;
        }
        if let Some(existing) = pairs.iter_mut().find(|(ek, _)| ek == key) {
            existing.1 = val.to_owned();
        } else {
            pairs.push((key.to_owned(), val.to_owned()));
        }
    };

    if let Some(raw_base) = base {
        for part in raw_base.split(';') {
            upsert(part);
        }
    }
    for sc in set_cookies {
        upsert(sc);
    }

    pairs
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ")
}

fn find_cookie_value<'a>(cookie_header: &'a str, name: &str) -> &'a str {
    cookie_header
        .split(';')
        .filter_map(|p| p.trim().split_once('='))
        .find_map(|(k, v)| (k.trim() == name).then(|| v.trim()))
        .unwrap_or("")
}

pub fn fetch_recent_referrals(logins: &RfrLogins) -> BotResult<Vec<ClaudeReferralHit>> {
    if let Some(relay_url) = env_non_empty("RFR_RELAY_URL") {
        return fetch_via_relay(&relay_url, logins);
    }
    fetch_via_direct(logins)
}

/// Whether Threads accepted the login in the last search. With a dead login the search still works, but
/// as a visitor. `None` when a relay did the search.
pub(crate) fn logged_in() -> Option<bool> {
    let session = THREADS_SESSION.lock().unwrap_or_else(|e| e.into_inner());
    session.as_ref().map(|s| s.fb_dtsg.is_some())
}

fn fetch_via_relay(relay_url: &str, logins: &RfrLogins) -> BotResult<Vec<ClaudeReferralHit>> {
    let mut payload = serde_json::json!({
        "query": SEARCH_QUERY,
        "recent": 1,
    });
    if let Some(cookie) = configured_threads_cookie(logins) {
        payload["cookie"] = Value::String(cookie);
    }

    let auth_header = env_non_empty("RFR_RELAY_TOKEN").map(|tok| format!("Bearer {tok}"));
    let mut headers: Vec<(&str, &str)> = vec![("Accept", "application/json")];
    if let Some(ref auth) = auth_header {
        headers.push(("Authorization", auth.as_str()));
    }

    let resp = post_json(relay_url, &payload, &headers)?;
    if resp.status >= 400 {
        let short: String = resp.body.trim().chars().take(180).collect();
        return Err(BotError::Download(format!(
            "Relay rfr HTTP {}: {short}",
            resp.status
        )));
    }

    if let Ok(root) = serde_json::from_str::<Value>(&resp.body)
        && let Some(arr) = root["hits"].as_array()
    {
        return parse_relay_hits(arr);
    }

    parse_threads_search_json(&resp.body)
}

fn parse_relay_hits(arr: &[Value]) -> BotResult<Vec<ClaudeReferralHit>> {
    let mut hits = Vec::new();
    let mut seen_urls = HashSet::new();
    for item in arr {
        let Some(ref_url) = item["referral_url"].as_str().map(str::trim) else {
            continue;
        };
        if ref_url.is_empty() || !seen_urls.insert(ref_url.to_owned()) {
            continue;
        }
        hits.push(ClaudeReferralHit {
            referral_url: ref_url.to_owned(),
            username: item["username"].as_str().unwrap_or("unknown").trim().to_owned(),
            post_url: item["post_url"].as_str().unwrap_or("").trim().to_owned(),
            taken_at: item["taken_at"].as_i64().unwrap_or(0),
        });
    }
    hits.sort_by(|a, b| b.taken_at.cmp(&a.taken_at));
    Ok(hits)
}

fn fetch_via_direct(logins: &RfrLogins) -> BotResult<Vec<ClaudeReferralHit>> {
    let cookie_key = configured_threads_cookie(logins);
    let now = unix_now_secs();

    let cached = {
        let guard = THREADS_SESSION.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().and_then(|s| {
            let fresh = now.saturating_sub(s.fetched_at) < SESSION_CACHE_TTL_SECS;
            (fresh && s.cookie_key == cookie_key).then(|| s.clone())
        })
    };

    if let Some(session) = cached {
        match execute_graphql_search(&session) {
            Ok(hits) => return Ok(hits),
            Err(err) if is_rate_limit_message(&err.to_string()) => return Err(err),
            Err(_) => {
                if let Ok(mut guard) = THREADS_SESSION.lock() {
                    *guard = None;
                }
            }
        }
    }

    let fresh_session = refresh_direct_session(cookie_key.as_deref())?;
    if let Ok(mut guard) = THREADS_SESSION.lock() {
        *guard = Some(fresh_session.clone());
    }
    execute_graphql_search(&fresh_session)
}

fn refresh_direct_session(cookie_key: Option<&str>) -> BotResult<CachedThreadsSession> {
    let mut page_headers = vec![
        ("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"),
        ("Accept-Language", "en-US,en;q=0.9"),
        ("Sec-Fetch-Mode", "navigate"),
    ];
    if let Some(cookie) = cookie_key {
        page_headers.push(("Cookie", cookie));
    }

    let page = get_text(SEARCH_PAGE_URL, &page_headers)?;
    if page.status >= 400 {
        return Err(BotError::Download(format!(
            "halaman search Threads HTTP {}",
            page.status
        )));
    }

    let lsd = extract_lsd_token(&page.body)
        .ok_or_else(|| BotError::Download("token LSD Threads tidak ditemukan".to_owned()))?;
    let (doc_id, mut vars) = extract_search_query_params(&page.body).ok_or_else(|| {
        BotError::Download("queryID/variables search Threads tidak ditemukan".to_owned())
    })?;

    let fb_dtsg = cookie_key.and_then(|_| extract_dtsg_token(&page.body));

    vars["query"] = Value::String(SEARCH_QUERY.to_owned());
    vars["recent"] = Value::from(1);

    let cookie_header = merge_cookies(cookie_key, &page.set_cookies);
    let csrf_token = find_cookie_value(&cookie_header, "csrftoken").to_owned();

    Ok(CachedThreadsSession {
        lsd,
        fb_dtsg,
        doc_id,
        vars,
        cookie_header,
        csrf_token,
        cookie_key: cookie_key.map(ToOwned::to_owned),
        fetched_at: unix_now_secs(),
    })
}

fn execute_graphql_search(session: &CachedThreadsSession) -> BotResult<Vec<ClaudeReferralHit>> {
    let vars_json = serde_json::to_string(&session.vars)?;

    let mut headers = vec![
        ("X-FB-LSD", session.lsd.as_str()),
        ("X-IG-App-ID", "238260118697367"),
        ("X-FB-Friendly-Name", "BarcelonaSearchResultsWWWQuery"),
        ("Origin", "https://www.threads.com"),
        ("Referer", SEARCH_PAGE_URL),
        ("Sec-Fetch-Site", "same-origin"),
        ("Sec-Fetch-Mode", "cors"),
        ("Sec-Fetch-Dest", "empty"),
    ];
    if !session.csrf_token.is_empty() {
        headers.push(("X-CSRFToken", session.csrf_token.as_str()));
    }
    if !session.cookie_header.is_empty() {
        headers.push(("Cookie", session.cookie_header.as_str()));
    }

    let mut form = vec![
        ("lsd", session.lsd.as_str()),
        ("doc_id", session.doc_id.as_str()),
        ("variables", vars_json.as_str()),
        ("fb_api_caller_class", "RelayModern"),
        ("fb_api_req_friendly_name", "BarcelonaSearchResultsWWWQuery"),
    ];
    if let Some(token) = session.fb_dtsg.as_deref() {
        form.push(("fb_dtsg", token));
    }

    let gql = post_form(GRAPHQL_URL, &form, &headers)?;
    if gql.status >= 400 {
        return Err(BotError::Download(format!(
            "GraphQL search Threads HTTP {}",
            gql.status
        )));
    }

    if !gql.set_cookies.is_empty()
        && let Ok(mut guard) = THREADS_SESSION.lock()
        && let Some(cur) = guard.as_mut()
    {
        cur.cookie_header = merge_cookies(Some(&cur.cookie_header), &gql.set_cookies);
        let next_csrf = find_cookie_value(&cur.cookie_header, "csrftoken").to_owned();
        if !next_csrf.is_empty() {
            cur.csrf_token = next_csrf;
        }
    }

    parse_threads_search_json(&gql.body)
}

fn extract_lsd_token(html: &str) -> Option<String> {
    extract_module_token(html, "\"LSD\",[],{\"token\":\"")
}

fn extract_dtsg_token(html: &str) -> Option<String> {
    extract_module_token(html, "\"DTSGInitialData\",[],{\"token\":\"")
        .or_else(|| extract_module_token(html, "\"DTSGInitData\",[],{\"token\":\""))
}

fn extract_module_token(html: &str, marker: &str) -> Option<String> {
    let idx = html.find(marker)?;
    let rest = &html[idx + marker.len()..];
    let end = rest.find('"')?;
    let tok = &rest[..end];
    (!tok.is_empty()).then(|| tok.to_owned())
}

fn extract_search_query_params(html: &str) -> Option<(String, Value)> {
    let mut search_from = 0usize;
    while let Some(rel) = html[search_from..].find("\"queryID\":\"") {
        let abs = search_from + rel + "\"queryID\":\"".len();
        let rest = &html[abs..];
        let id_end = rest.find('"')?;
        let doc_id = &rest[..id_end];
        let after_id = &rest[id_end..];
        if after_id.starts_with("\",\"variables\":")
            && doc_id.chars().all(|c| c.is_ascii_digit())
            && let Some(vars_raw) = extract_json_object_after(after_id, "\"variables\":")
            && let Ok(vars) = serde_json::from_str::<Value>(vars_raw)
        {
            return Some((doc_id.to_owned(), vars));
        }
        search_from = abs;
    }
    None
}

pub fn parse_threads_search_json(raw_json: &str) -> BotResult<Vec<ClaudeReferralHit>> {
    let raw_json = raw_json.trim_start();
    let raw_json = raw_json.strip_prefix("for (;;);").unwrap_or(raw_json);
    if raw_json.starts_with('<') {
        return Err(BotError::Download(
            "Threads membalas halaman HTML, bukan JSON (cookie/fb_dtsg ditolak?)".to_owned(),
        ));
    }
    let root: Value = serde_json::from_str(raw_json).map_err(|e| {
        BotError::Download(format!("respons GraphQL Threads bukan JSON valid: {e}"))
    })?;
    let Some(edges) = root["data"]["searchResults"]["edges"].as_array() else {
        if let Some(errs) = root.get("errors") {
            let short: String = errs.to_string().chars().take(180).collect();
            return Err(BotError::Download(format!(
                "GraphQL Threads mengembalikan error: {short}"
            )));
        }
        let short: String = raw_json.chars().take(180).collect();
        return Err(BotError::Download(format!(
            "GraphQL Threads tanpa data.searchResults.edges: {short}"
        )));
    };

    let mut hits: Vec<ClaudeReferralHit> = Vec::new();
    let mut seen_urls: HashSet<String> = HashSet::new();

    for edge in edges {
        let Some(items) = edge["node"]["thread"]["thread_items"].as_array() else {
            continue;
        };
        for item in items {
            let post = &item["post"];
            let username = post["user"]["username"].as_str().unwrap_or("").trim();
            let code = post["code"].as_str().unwrap_or("").trim();
            let taken_at = post["taken_at"].as_i64().unwrap_or(0);
            if username.is_empty() || code.is_empty() {
                continue;
            }
            let serialized = serde_json::to_string(post).unwrap_or_default();
            for referral_url in extract_claude_referrals(&serialized) {
                if seen_urls.insert(referral_url.clone()) {
                    hits.push(ClaudeReferralHit {
                        referral_url,
                        username: username.to_owned(),
                        post_url: format!("https://www.threads.com/@{username}/post/{code}"),
                        taken_at,
                    });
                }
            }
        }
    }

    hits.sort_by(|a, b| b.taken_at.cmp(&a.taken_at));
    Ok(hits)
}

pub fn extract_claude_referrals(raw: &str) -> Vec<String> {
    let normalized = percent_decode_slashes(&unescape_html_and_json_url(raw));
    let mut out = Vec::new();
    let mut from = 0usize;
    let needle = "claude.ai/referral/";
    while let Some(rel) = normalized[from..].find(needle) {
        let slug_start = from + rel + needle.len();
        let slug: String = normalized[slug_start..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        let after = &normalized[slug_start + slug.len()..];
        let truncated = after.starts_with('…') || after.starts_with("...");
        if slug.len() >= 6 && !truncated {
            let url = format!("https://claude.ai/referral/{slug}");
            if !out.contains(&url) {
                out.push(url);
            }
        }
        from = slug_start;
    }
    let copy = out.clone();
    out.retain(|u| !copy.iter().any(|other| other.len() > u.len() && other.starts_with(u)));
    out
}

fn percent_decode_slashes(input: &str) -> String {
    input
        .replace("%3A", ":")
        .replace("%3a", ":")
        .replace("%2F", "/")
        .replace("%2f", "/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_claude_referral_from_escaped_and_wrapped_text() {
        let sample = r#"
            "caption":{"text":"Nih link baru https:\/\/claude.ai\/referral\/s0OO-YORWQ buruan"},
            "url":"https://l.threads.com/?u=https%3A%2F%2Fclaude.ai%2Freferral%2F0RcStWs0Ww&e=AT1"
        "#;
        assert_eq!(
            extract_claude_referrals(sample),
            vec![
                "https://claude.ai/referral/s0OO-YORWQ",
                "https://claude.ai/referral/0RcStWs0Ww",
            ]
        );
    }

    #[test]
    fn parses_threads_search_graphql_json() {
        let json = r#"{
            "data": {
                "searchResults": {
                    "edges": [
                        {
                            "node": {
                                "thread": {
                                    "thread_items": [
                                        {
                                            "post": {
                                                "code": "DhSeHA0kZ5N",
                                                "taken_at": 1798023614,
                                                "user": { "username": "inkbotdesign" },
                                                "caption": { "text": "Gratis https://claude.ai/referral/s0OO-YORWQ" }
                                            }
                                        }
                                    ]
                                }
                            }
                        }
                    ]
                }
            }
        }"#;
        let hits = parse_threads_search_json(json).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].username, "inkbotdesign");
        assert_eq!(hits[0].referral_url, "https://claude.ai/referral/s0OO-YORWQ");
        assert_eq!(
            hits[0].post_url,
            "https://www.threads.com/@inkbotdesign/post/DhSeHA0kZ5N"
        );
    }

    #[test]
    fn drops_truncated_preview_slugs_and_surfaces_graphql_errors() {
        let text = r#"href="https://claude.ai/referral/IgHYEZIO8A" <span>claude.ai/referral/IgHYE…</span> <span>claude.ai/referral/IgHYE</span>"#;
        assert_eq!(
            extract_claude_referrals(text),
            vec!["https://claude.ai/referral/IgHYEZIO8A"]
        );

        let err_json = r#"{"errors":[{"message":"Rate limit exceeded"}]}"#;
        let err = parse_threads_search_json(err_json).unwrap_err();
        assert!(err.to_string().contains("Rate limit exceeded"));
    }

    #[test]
    fn merges_cookies_and_extracts_csrf_cleanly() {
        let merged = merge_cookies(
            Some("sessionid=abc123; csrftoken=old"),
            &[
                "csrftoken=fresh_tok".to_owned(),
                "rur=PRN".to_owned(),
            ],
        );
        assert_eq!(merged, "sessionid=abc123; csrftoken=fresh_tok; rur=PRN");
        assert_eq!(find_cookie_value(&merged, "csrftoken"), "fresh_tok");
        assert!(is_rate_limit_message("GraphQL Threads HTTP 429"));
        assert!(is_rate_limit_message("Rate limit exceeded"));
        assert!(!is_rate_limit_message("token LSD tidak ditemukan"));
    }
}
