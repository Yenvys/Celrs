//! Zero-API Threads recent-search watcher for `https://claude.ai/referral/...` links.

use crate::downloader::http::{
    extract_json_object_after, get_text, post_form, unescape_html_and_json_url,
};
use cel_plugin_api::{BotError, BotResult};
use serde_json::Value;
use std::collections::HashSet;

const SEARCH_QUERY: &str = "claude referral";
const SEARCH_PAGE_URL: &str = "https://www.threads.com/search?q=claude%20referral&serp_type=default";
const GRAPHQL_URL: &str = "https://www.threads.com/graphql/query";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeReferralHit {
    pub referral_url: String,
    pub username: String,
    pub post_url: String,
    pub taken_at: i64,
}

pub fn fetch_recent_referrals() -> BotResult<Vec<ClaudeReferralHit>> {
    let page = get_text(
        SEARCH_PAGE_URL,
        &[
            ("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"),
            ("Accept-Language", "en-US,en;q=0.9"),
            ("Sec-Fetch-Mode", "navigate"),
        ],
    )?;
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

    vars["query"] = Value::String(SEARCH_QUERY.to_owned());
    vars["recent"] = Value::from(1);
    let vars_json = serde_json::to_string(&vars)?;

    let cookie_header = page.set_cookies.join("; ");
    let csrf_token = page
        .set_cookies
        .iter()
        .find_map(|c| c.strip_prefix("csrftoken="))
        .unwrap_or("");

    let mut headers = vec![
        ("X-FB-LSD", lsd.as_str()),
        ("X-IG-App-ID", "238260118697367"),
        ("X-FB-Friendly-Name", "BarcelonaSearchResultsWWWQuery"),
        ("Origin", "https://www.threads.com"),
        ("Referer", SEARCH_PAGE_URL),
        ("Sec-Fetch-Site", "same-origin"),
        ("Sec-Fetch-Mode", "cors"),
        ("Sec-Fetch-Dest", "empty"),
    ];
    if !csrf_token.is_empty() {
        headers.push(("X-CSRFToken", csrf_token));
    }
    if !cookie_header.is_empty() {
        headers.push(("Cookie", &cookie_header));
    }

    let gql = post_form(
        GRAPHQL_URL,
        &[
            ("lsd", lsd.as_str()),
            ("doc_id", doc_id.as_str()),
            ("variables", vars_json.as_str()),
            ("fb_api_caller_class", "RelayModern"),
            ("fb_api_req_friendly_name", "BarcelonaSearchResultsWWWQuery"),
        ],
        &headers,
    )?;
    if gql.status >= 400 {
        return Err(BotError::Download(format!(
            "GraphQL search Threads HTTP {}",
            gql.status
        )));
    }

    parse_threads_search_json(&gql.body)
}

fn extract_lsd_token(html: &str) -> Option<String> {
    let idx = html.find("\"LSD\",[],{\"token\":\"")?;
    let rest = &html[idx + "\"LSD\",[],{\"token\":\"".len()..];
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
}
