//! X (Twitter) live-search watcher via Lightpanda (`--cookie` + `--dump html`).
//!
//! Automatically runs when both `X_AUTH_TOKEN` and `X_CT0` env vars are set and
//! a `lightpanda` binary is available (`LIGHTPANDA_BIN`, `/usr/local/bin/lightpanda`, or `PATH`).

use crate::downloader::http::resolve_redirect_url;
use crate::threads_watch::{ClaudeReferralHit, extract_claude_referrals};
use cel_plugin_api::{BotError, BotResult};
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const X_SEARCH_URL: &str = "https://x.com/search?q=https%3A%2F%2Fclaude.ai%2Freferral%2F&f=live";
const LIGHTPANDA_TIMEOUT: Duration = Duration::from_secs(25);
const MAX_TCO_PER_ARTICLE: usize = 4;

fn env_non_empty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

pub fn lightpanda_bin() -> Option<PathBuf> {
    if let Some(custom) = env_non_empty("LIGHTPANDA_BIN") {
        let p = PathBuf::from(custom);
        if p.is_file() {
            return Some(p);
        }
    }
    let usr_local = Path::new("/usr/local/bin/lightpanda");
    if usr_local.is_file() {
        return Some(usr_local.to_path_buf());
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            for name in ["lightpanda", "lightpanda.exe"] {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

pub fn is_configured() -> bool {
    env_non_empty("X_AUTH_TOKEN").is_some()
        && env_non_empty("X_CT0").is_some()
        && lightpanda_bin().is_some()
}

pub fn status_label() -> &'static str {
    let has_cookies = env_non_empty("X_AUTH_TOKEN").is_some() && env_non_empty("X_CT0").is_some();
    let has_bin = lightpanda_bin().is_some();
    match (has_cookies, has_bin) {
        (true, true) => "AKTIF (Lightpanda)",
        (false, true) => "OFF (isi X_AUTH_TOKEN & X_CT0 di .env)",
        (true, false) => "OFF (binary lightpanda tidak ditemukan)",
        (false, false) => "OFF (belum ada cookie X & lightpanda)",
    }
}

fn ensure_cookie_file(data_dir: &Path, auth_token: &str, ct0: &str) -> BotResult<PathBuf> {
    fs::create_dir_all(data_dir)?;
    let path = data_dir.join("x_cookies.json");
    // Preserve refreshed jar cookies (e.g. rotated ct0 / __cf_bm) while auth_token matches .env.
    if let Ok(existing) = fs::read_to_string(&path)
        && let Ok(arr) = serde_json::from_str::<Vec<serde_json::Value>>(&existing)
        && let Some(cur_auth) = arr
            .iter()
            .find(|c| c["name"].as_str() == Some("auth_token"))
            .and_then(|c| c["value"].as_str())
        && cur_auth == auth_token
        && arr
            .iter()
            .any(|c| c["name"].as_str() == Some("ct0") && !c["value"].as_str().unwrap_or("").is_empty())
    {
        return Ok(path);
    }

    let json = serde_json::json!([
        {
            "name": "auth_token",
            "value": auth_token,
            "domain": ".x.com",
            "path": "/",
            "secure": true,
            "httpOnly": true
        },
        {
            "name": "ct0",
            "value": ct0,
            "domain": ".x.com",
            "path": "/",
            "secure": true,
            "httpOnly": false
        }
    ]);
    let content = serde_json::to_string(&json)?;
    fs::write(&path, &content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    }
    Ok(path)
}

fn commit_refreshed_cookie_jar(jar_tmp: &Path, cookie_path: &Path) {
    let Ok(raw) = fs::read_to_string(jar_tmp) else {
        return;
    };
    let valid = serde_json::from_str::<Vec<serde_json::Value>>(&raw).is_ok_and(|arr| {
        arr.iter()
            .any(|c| c["name"].as_str() == Some("auth_token") && !c["value"].as_str().unwrap_or("").is_empty())
            && arr
                .iter()
                .any(|c| c["name"].as_str() == Some("ct0") && !c["value"].as_str().unwrap_or("").is_empty())
    });
    if valid {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(jar_tmp, fs::Permissions::from_mode(0o600));
        }
        let _ = fs::rename(jar_tmp, cookie_path);
    } else {
        let _ = fs::remove_file(jar_tmp);
    }
}

pub fn fetch_recent_referrals(data_dir: &Path) -> BotResult<Vec<ClaudeReferralHit>> {
    let (Some(auth_token), Some(ct0), Some(bin)) = (
        env_non_empty("X_AUTH_TOKEN"),
        env_non_empty("X_CT0"),
        lightpanda_bin(),
    ) else {
        return Ok(Vec::new());
    };

    let cookie_path = ensure_cookie_file(data_dir, &auth_token, &ct0)?;
    let jar_tmp = data_dir.join("x_cookies.jar.tmp");
    let _ = fs::remove_file(&jar_tmp);

    let mut child = Command::new(bin)
        .args([
            "fetch",
            "--cookie",
            &cookie_path.to_string_lossy(),
            "--cookie-jar",
            &jar_tmp.to_string_lossy(),
            "--dump",
            "html",
            "--wait-until",
            "networkalmostidle",
            "--wait-ms",
            "8000",
            "--log-level",
            "error",
            X_SEARCH_URL,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| BotError::Download(format!("gagal menjalankan lightpanda: {e}")))?;

    let mut stdout_handle = child.stdout.take();
    let mut stderr_handle = child.stderr.take();
    let started = Instant::now();
    let mut timed_out = false;

    let (stdout_buf, stderr_buf, status) = std::thread::scope(|scope| {
        let out_t = scope.spawn(move || {
            let mut buf = Vec::new();
            if let Some(ref mut out) = stdout_handle {
                let _ = out.read_to_end(&mut buf);
            }
            buf
        });
        let err_t = scope.spawn(move || {
            let mut buf = Vec::new();
            if let Some(ref mut err) = stderr_handle {
                let _ = err.read_to_end(&mut buf);
            }
            buf
        });

        let status = loop {
            if let Some(st) = child.try_wait().ok().flatten() {
                break Some(st);
            }
            if started.elapsed() >= LIGHTPANDA_TIMEOUT {
                timed_out = true;
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(50));
        };

        (
            out_t.join().unwrap_or_default(),
            err_t.join().unwrap_or_default(),
            status,
        )
    });

    if timed_out {
        let _ = fs::remove_file(&jar_tmp);
        return Err(BotError::Download("lightpanda X search timeout".to_owned()));
    }
    if !status.is_some_and(|s| s.success()) {
        let _ = fs::remove_file(&jar_tmp);
        let err_txt = String::from_utf8_lossy(&stderr_buf);
        let short: String = err_txt.trim().chars().take(180).collect();
        return Err(BotError::Download(format!(
            "lightpanda X exit gagal: {short}"
        )));
    }

    let html = String::from_utf8_lossy(&stdout_buf);
    if html.contains("jf/onboarding/web") || html.contains("Continue with phone") {
        let _ = fs::remove_file(&jar_tmp);
        return Err(BotError::Download(
            "sesi cookie X tidak valid / perlu login ulang (X_AUTH_TOKEN & X_CT0)".to_owned(),
        ));
    }

    commit_refreshed_cookie_jar(&jar_tmp, &cookie_path);
    Ok(parse_x_search_html(&html, true))
}

pub fn parse_x_search_html(html: &str, resolve_tco: bool) -> Vec<ClaudeReferralHit> {
    let mut hits = Vec::new();
    let mut seen_urls = HashSet::new();

    for chunk in html.split("<article").skip(1) {
        let article = chunk.split("</article>").next().unwrap_or(chunk);
        let Some((username, status_id)) = extract_status_link(article) else {
            continue;
        };
        let taken_at = extract_time_epoch(article).unwrap_or(0);
        let post_url = format!("https://x.com/{username}/status/{status_id}");

        let mut found_refs = extract_claude_referrals(article);
        if resolve_tco {
            for tco in extract_tco_urls(article)
                .into_iter()
                .take(MAX_TCO_PER_ARTICLE)
            {
                let target = resolve_redirect_url(&tco);
                for ref_url in extract_claude_referrals(&target) {
                    if !found_refs.contains(&ref_url) {
                        found_refs.push(ref_url);
                    }
                }
            }
        }

        for referral_url in found_refs {
            if seen_urls.insert(referral_url.clone()) {
                hits.push(ClaudeReferralHit {
                    referral_url,
                    username: username.clone(),
                    post_url: post_url.clone(),
                    taken_at,
                });
            }
        }
    }

    hits.sort_by(|a, b| b.taken_at.cmp(&a.taken_at));
    hits
}

fn extract_status_link(article: &str) -> Option<(String, String)> {
    let mut from = 0usize;
    let needle = "href=\"/";
    while let Some(rel) = article[from..].find(needle) {
        let start = from + rel + needle.len();
        let end = article[start..].find('"')? + start;
        let path = &article[start..end];
        let mut parts = path.split('/');
        if let (Some(user), Some("status"), Some(id)) = (parts.next(), parts.next(), parts.next())
            && !user.is_empty()
            && !matches!(user, "i" | "home" | "search" | "explore")
            && user.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && !id.is_empty()
            && id.chars().all(|c| c.is_ascii_digit())
            && parts.next().is_none()
        {
            return Some((user.to_owned(), id.to_owned()));
        }
        from = end + 1;
    }
    None
}

fn extract_tco_urls(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut from = 0usize;
    let needle = "https://t.co/";
    while let Some(rel) = text[from..].find(needle) {
        let start = from + rel + needle.len();
        let code: String = text[start..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        if code.len() >= 4 {
            let url = format!("{needle}{code}");
            if !out.contains(&url) {
                out.push(url);
            }
        }
        from = start;
    }
    out
}

fn extract_time_epoch(article: &str) -> Option<i64> {
    let idx = article.find("datetime=\"")?;
    let start = idx + "datetime=\"".len();
    let end = article[start..].find('"')? + start;
    parse_iso8601_utc(&article[start..end])
}

/// Parses `YYYY-MM-DDTHH:MM:SS...` (UTC) into Unix timestamp without chrono.
fn parse_iso8601_utc(raw: &str) -> Option<i64> {
    if raw.len() < 19 {
        return None;
    }
    let y: i64 = raw.get(0..4)?.parse().ok()?;
    let m: u32 = raw.get(5..7)?.parse().ok()?;
    let d: u32 = raw.get(8..10)?.parse().ok()?;
    let hh: i64 = raw.get(11..13)?.parse().ok()?;
    let mm: i64 = raw.get(14..16)?.parse().ok()?;
    let ss: i64 = raw.get(17..19)?.parse().ok()?;
    let days = days_from_civil(y, m, d);
    Some(days * 86_400 + hh * 3_600 + mm * 60 + ss)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(m);
    let d = i64::from(d);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_x_article_html_and_iso_timestamp() {
        let html = r#"
            <main>
                <article role="article">
                    <a href="/Jeonghyeon_US/status/2135697637202645037"><time datetime="2026-12-23T11:24:00.000Z">42m</time></a>
                    <div>https://claude.ai/referral/Ba9BpJTOwA Claude Pro 1 week free trial</div>
                </article>
            </main>
        "#;
        let hits = parse_x_search_html(html, false);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].username, "Jeonghyeon_US");
        assert_eq!(hits[0].referral_url, "https://claude.ai/referral/Ba9BpJTOwA");
        assert_eq!(
            hits[0].post_url,
            "https://x.com/Jeonghyeon_US/status/2135697637202645037"
        );
        assert_eq!(hits[0].taken_at, 1_798_025_040);
    }

    #[test]
    fn extracts_tco_links_safely() {
        let sample = r#"<a href="https://t.co/dGGxupf0VQ">link</a> and https://t.co/dGGxupf0VQ and https://t.co/ab"#;
        assert_eq!(extract_tco_urls(sample), vec!["https://t.co/dGGxupf0VQ"]);
    }

    #[test]
    fn preserves_jar_when_auth_token_matches_and_reseeds_on_change() {
        let dir = std::env::temp_dir().join(format!("cel-xjar-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let p = ensure_cookie_file(&dir, "tok_a", "ct0_old").unwrap();
        let tmp = dir.join("x_cookies.jar.tmp");
        fs::write(
            &tmp,
            r#"[{"name":"auth_token","value":"tok_a","domain":".x.com"},{"name":"ct0","value":"ct0_new","domain":".x.com"},{"name":"__cf_bm","value":"bm1","domain":".x.com"}]"#,
        )
        .unwrap();
        commit_refreshed_cookie_jar(&tmp, &p);
        let _ = ensure_cookie_file(&dir, "tok_a", "ct0_old").unwrap();
        let kept = fs::read_to_string(&p).unwrap();
        assert!(kept.contains("ct0_new") && kept.contains("bm1"));

        let _ = ensure_cookie_file(&dir, "tok_b", "ct0_b").unwrap();
        let reset = fs::read_to_string(&p).unwrap();
        assert!(reset.contains("tok_b") && reset.contains("ct0_b"));
        let _ = fs::remove_dir_all(&dir);
    }
}
