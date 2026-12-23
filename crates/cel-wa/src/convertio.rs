//! Zero-API Convertio visitor-session web fallback for 300+ formats and quota lookup.

use crate::downloader::http::{
    DEFAULT_UA, MAX_MEDIA_BYTES, MultipartValue, extract_attr, get_bytes, get_text,
    percent_encode, post_form, post_multipart,
};
use cel_plugin_api::{BotError, BotResult};
use rand::Rng;
use serde_json::Value;
use std::time::{Duration, Instant};

const BASE_URL: &str = "https://convertio.co";

fn generate_file_id() -> String {
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

struct Session {
    csrf: String,
    cookies: String,
    settings: Value,
}

fn open_session() -> BotResult<Session> {
    let home = get_text(BASE_URL, &[("Accept", "text/html,application/xhtml+xml")])?;
    let csrf_pos = home
        .body
        .find("name=\"csrf-token\"")
        .ok_or_else(|| BotError::PluginExec("gagal ambil CSRF token Convertio".to_owned()))?;
    let tag_start = home.body[..csrf_pos].rfind('<').unwrap_or(csrf_pos);
    let tag_end = home.body[tag_start..]
        .find('>')
        .map_or(home.body.len(), |n| tag_start + n);
    let csrf = extract_attr(&home.body[tag_start..=tag_end], "content")
        .ok_or_else(|| BotError::PluginExec("CSRF token Convertio kosong".to_owned()))?;

    let mut cookies = home.set_cookies;
    let cookie_str = cookies.join("; ");
    let settings_res = get_text(
        &format!("{BASE_URL}/js/settings"),
        &[
            ("X-CSRF-TOKEN", &csrf),
            ("X-Requested-With", "XMLHttpRequest"),
            ("Cookie", &cookie_str),
            ("Referer", &format!("{BASE_URL}/")),
        ],
    )?;
    cookies.extend(settings_res.set_cookies);
    let full_cookie = cookies.join("; ");
    let settings: Value = serde_json::from_str(&settings_res.body)?;
    Ok(Session {
        csrf,
        cookies: full_cookie,
        settings,
    })
}

pub fn get_quota_summary() -> BotResult<String> {
    let s = open_session()?;
    let plan = s.settings["plan_name"].as_str().unwrap_or("Visitor");
    let mins = match &s.settings["day_mins_left"] {
        Value::String(st) => st.clone(),
        Value::Number(n) => n.to_string(),
        _ => "-".to_owned(),
    };
    let max_mb = s.settings["max_file_size"].as_u64().unwrap_or(0) / (1024 * 1024);
    let conc = s.settings["concurrency"]
        .as_u64()
        .map(|n| n.to_string())
        .unwrap_or_else(|| "-".to_owned());
    Ok(format!(
        "*♯ KUOTA CONVERTIO*\n> *Paket:* {plan}\n> *Sisa Menit/Hari:* {mins}\n> *Maks. Berkas:* {max_mb} MB (batas bot: 85 MB)\n> *Concurrency:* {conc}"
    ))
}

fn validate_output_format(out_format: &str) -> BotResult<String> {
    let clean_fmt = out_format
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    if clean_fmt.is_empty() || !clean_fmt.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(BotError::PluginExec(
            "format tujuan konversi tidak valid".to_owned(),
        ));
    }
    Ok(clean_fmt)
}

pub fn convert_input(
    bytes: Option<&[u8]>,
    source_url: Option<&str>,
    filename: &str,
    out_format: &str,
) -> BotResult<(Vec<u8>, String)> {
    let clean_fmt = validate_output_format(out_format)?;

    let s = open_session()?;
    let session_id = s.settings["session_id"]
        .as_str()
        .ok_or_else(|| BotError::PluginExec("session_id Convertio tidak ditemukan".to_owned()))?;

    let max_size = s.settings["max_file_size"].as_u64().unwrap_or(MAX_MEDIA_BYTES);
    let file_size = bytes.map_or(0, |b| b.len());
    if (file_size as u64) > max_size {
        return Err(BotError::PluginExec(format!(
            "ukuran berkas melebihi batas Convertio ({} MB)",
            max_size / (1024 * 1024)
        )));
    }

    let file_id = generate_file_id();
    let fn_hash = generate_file_id();
    let size_str = file_size.to_string();
    let fmt_upper = clean_fmt.to_ascii_uppercase();

    let mut meta_fields = vec![
        ("file_id", file_id.as_str()),
        ("session_id", session_id),
        ("user_fn", filename),
        ("user_fn_hash", fn_hash.as_str()),
        ("file_size", size_str.as_str()),
        ("file_out_format", fmt_upper.as_str()),
        ("settings", "{}"),
    ];
    if let Some(u) = source_url.filter(|s| !s.is_empty()) {
        meta_fields.push(("file_source", "url"));
        meta_fields.push(("file_url", u));
    }

    let alloc = post_form(
        &format!("{BASE_URL}/process/upload_metadata"),
        &meta_fields,
        &[
            ("X-CSRF-TOKEN", &s.csrf),
            ("X-Requested-With", "XMLHttpRequest"),
            ("Cookie", &s.cookies),
            ("Referer", &format!("{BASE_URL}/")),
        ],
    )?;

    let node_url = alloc.body.trim();
    if alloc.status >= 400 || !node_url.starts_with("http") {
        let msg = if node_url.contains("No minutes left") {
            "kuota harian Convertio untuk IP ini sudah habis"
        } else {
            node_url
        };
        return Err(BotError::PluginExec(format!("Convertio alokasi gagal: {msg}")));
    }

    let mut parts = vec![("file_id", MultipartValue::Text(&file_id))];
    if let Some(buf) = bytes {
        parts.push((
            "file",
            MultipartValue::File {
                filename,
                mime: "application/octet-stream",
                bytes: buf,
            },
        ));
    }

    let (up_status, up_body) = post_multipart(
        node_url,
        &parts,
        &[("Referer", &format!("{BASE_URL}/"))],
        1024 * 1024,
    )?;

    let up_text = String::from_utf8_lossy(&up_body).trim().to_owned();
    if up_status != 200 {
        return Err(BotError::PluginExec(format!(
            "upload ke worker Convertio gagal (HTTP {up_status}): {up_text}"
        )));
    }

    let _ = post_form(
        &format!("{BASE_URL}/process/up_code"),
        &[("file_id", &file_id), ("code", "200")],
        &[
            ("X-CSRF-TOKEN", &s.csrf),
            ("X-Requested-With", "XMLHttpRequest"),
            ("Cookie", &s.cookies),
            ("Referer", &format!("{BASE_URL}/")),
        ],
    )?;

    let _ = post_form(
        &format!("{BASE_URL}/process/start"),
        &[
            ("file_id", &file_id),
            ("session_id", session_id),
            ("format", &clean_fmt),
        ],
        &[
            ("X-CSRF-TOKEN", &s.csrf),
            ("X-Requested-With", "XMLHttpRequest"),
            ("Cookie", &s.cookies),
            ("Referer", &format!("{BASE_URL}/")),
        ],
    )?;

    let deadline = Instant::now() + Duration::from_secs(90);
    while Instant::now() < deadline {
        let status_res = get_text(
            &format!("{BASE_URL}/process/{}", percent_encode(&file_id)),
            &[
                ("X-CSRF-TOKEN", &s.csrf),
                ("X-Requested-With", "XMLHttpRequest"),
                ("Cookie", &s.cookies),
                ("Referer", &format!("{BASE_URL}/")),
            ],
        )?;
        if let Ok(v) = serde_json::from_str::<Value>(&status_res.body) {
            let step = v["step"].as_str().unwrap_or("");
            if step == "finish"
                && let Some(dl_url) = v["output"]["url"].as_str()
            {
                let out_url = if dl_url.starts_with("http") {
                    dl_url.to_owned()
                } else {
                    format!("{BASE_URL}{dl_url}")
                };
                let out_bytes = get_bytes(
                    &out_url,
                    &[("User-Agent", DEFAULT_UA), ("Cookie", &s.cookies)],
                    MAX_MEDIA_BYTES,
                )?;
                let stem = filename.rsplit_once('.').map_or(filename, |(st, _)| st);
                return Ok((out_bytes, format!("{stem}.{clean_fmt}")));
            }
            if step == "error" {
                let err_msg = v["error"].as_str().unwrap_or("konversi gagal di Convertio");
                return Err(BotError::PluginExec(err_msg.to_owned()));
            }
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            break;
        }
        std::thread::sleep(rem.min(Duration::from_secs(2)));
    }

    Err(BotError::PluginExec(
        "timeout menunggu hasil Convertio".to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::validate_output_format;

    #[test]
    fn validates_convertio_output_format() {
        assert_eq!(validate_output_format(".DOCX").unwrap(), "docx");
        assert!(validate_output_format("../sh").is_err());
        assert!(validate_output_format("").is_err());
    }
}
