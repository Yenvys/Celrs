use cel_core::messages;
use cel_plugin_api::{
    BotResult, DownloadPlatform, DownloadTarget, PluginContext, YoutubeFormat, cel_plugin,
};

fn raw_input(ctx: &PluginContext) -> String {
    let q = ctx.query.trim();
    if !q.is_empty() {
        return q.to_owned();
    }
    ctx.msg
        .quoted
        .as_ref()
        .map(|qt| qt.body.trim().to_owned())
        .unwrap_or_default()
}

fn extract_first_url(text: &str) -> Option<String> {
    for token in text.split_whitespace() {
        let trimmed =
            token.trim_matches(|c: char| matches!(c, '<' | '>' | '"' | '\'' | ',' | ')' | ']'));
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            return Some(trimmed.to_owned());
        }
    }
    None
}

fn url_matches_any_domain(url: &str, domains: &[&str]) -> bool {
    let lower = url.to_ascii_lowercase();
    let Some(after_scheme) = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
    else {
        return false;
    };
    let host = after_scheme.split('/').next().unwrap_or("");
    let host = host.split(':').next().unwrap_or("");
    domains
        .iter()
        .any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

fn strip_format_flags(raw: &str) -> (String, YoutubeFormat) {
    let mut format = YoutubeFormat::Mp4;
    let mut kept = Vec::new();
    for token in raw.split_whitespace() {
        let lower = token.to_ascii_lowercase();
        if matches!(lower.as_str(), "-mp3" | "--mp3" | "-audio" | "--audio") {
            format = YoutubeFormat::Mp3;
        } else if matches!(lower.as_str(), "-mp4" | "--mp4" | "-video" | "--video") {
            format = YoutubeFormat::Mp4;
        } else {
            kept.push(token);
        }
    }
    (kept.join(" "), format)
}

#[derive(Debug, PartialEq, Eq)]
enum DlAction {
    Download(DownloadTarget),
    Search {
        query: String,
        format: YoutubeFormat,
    },
}

fn detect_action(raw: &str) -> Result<DlAction, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("missing_input");
    }
    if extract_first_url(trimmed).is_some() {
        return detect_target(trimmed).map(DlAction::Download);
    }
    let (query, format) = strip_format_flags(trimmed);
    if query.is_empty() {
        return Err("missing_input");
    }
    Ok(DlAction::Search { query, format })
}

fn detect_target(raw: &str) -> Result<DownloadTarget, &'static str> {
    let url = extract_first_url(raw).ok_or("missing_url")?;

    if url_matches_any_domain(&url, &["instagram.com", "instagr.am", "ig.me"]) {
        Ok(DownloadTarget::Social {
            platform: DownloadPlatform::Instagram,
            url,
        })
    } else if url_matches_any_domain(&url, &["tiktok.com", "douyin.com"]) {
        Ok(DownloadTarget::Social {
            platform: DownloadPlatform::TikTok,
            url,
        })
    } else if url_matches_any_domain(&url, &["facebook.com", "fb.watch", "fb.com", "fb.gg"]) {
        Ok(DownloadTarget::Social {
            platform: DownloadPlatform::Facebook,
            url,
        })
    } else if url_matches_any_domain(&url, &["threads.net", "threads.com"]) {
        Ok(DownloadTarget::Social {
            platform: DownloadPlatform::Threads,
            url,
        })
    } else if url_matches_any_domain(&url, &["x.com", "twitter.com", "t.co"]) {
        Ok(DownloadTarget::Social {
            platform: DownloadPlatform::Twitter,
            url,
        })
    } else if url_matches_any_domain(&url, &["youtube.com", "youtu.be", "music.youtube.com"]) {
        Ok(DownloadTarget::YouTube {
            query_or_url: url,
            format: strip_format_flags(raw).1,
        })
    } else {
        Err("unsupported_domain")
    }
}

#[cel_plugin(
    name = "dl",
    aliases = ["dl", "downloader", "download"],
    category = "downloader",
    usage = "<url|judul youtube> [-mp3|-mp4]",
    description = "Auto downloader IG, TikTok, FB, Threads, X, dan YouTube (support cari judul + reply index)"
)]
fn handle_dl(ctx: &PluginContext) -> BotResult<()> {
    let raw = raw_input(ctx);
    let action = match detect_action(&raw) {
        Ok(a) => a,
        Err("missing_input") => {
            return ctx.reply(messages::format_usage(
                &ctx.prefix,
                &format!("{} <url|judul youtube> [-mp3|-mp4]", ctx.command),
                &[
                    &format!("{} vivarium", ctx.command),
                    &format!("{} vivarium -mp3", ctx.command),
                    &format!("{} https://www.instagram.com/reel/...", ctx.command),
                    &format!("{} https://vt.tiktok.com/...", ctx.command),
                    &format!("{} https://youtu.be/kJQP7kiw5Fk -mp3", ctx.command),
                ],
                &[
                    "Mendukung Instagram, TikTok, Facebook, Threads, X/Twitter, & YouTube (atau reply pesan berisi link).",
                    "Kalau bukan link, bot mencari 5 hasil teratas YouTube — cukup reply list dengan _1 -mp4_ atau _1 -mp3_.",
                    "Link YouTube otomatis MP4 (tambah _-mp3_ untuk audio MP3); IG/TT >1 foto dikirim sebagai Album + audio MP3.",
                ],
                "Auto Media & Video Downloader (Zero-API)",
            ));
        }
        Err(_) => {
            return ctx.reply(messages::warn(
                "Link belum didukung. Gunakan tautan Instagram, TikTok, Facebook, Threads, X/Twitter, atau YouTube.",
            ));
        }
    };

    let _ = ctx.react("⏳");
    let res = match action {
        DlAction::Download(target) => ctx.actions.download_and_send(target),
        DlAction::Search { query, format } => ctx.actions.yt_search_and_send(&query, format),
    };
    match res {
        Ok(()) => {
            let _ = ctx.react("✅");
            Ok(())
        }
        Err(err) => {
            let _ = ctx.react("❌");
            ctx.reply(messages::error(&format!("Gagal mengunduh media: {err}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_detects_all_supported_platforms_and_yt_defaults_mp4() {
        assert_eq!(
            detect_target("https://www.instagram.com/reel/C8Ab/"),
            Ok(DownloadTarget::Social {
                platform: DownloadPlatform::Instagram,
                url: "https://www.instagram.com/reel/C8Ab/".to_owned(),
            })
        );
        assert_eq!(
            detect_target("https://vt.tiktok.com/ZSY123/"),
            Ok(DownloadTarget::Social {
                platform: DownloadPlatform::TikTok,
                url: "https://vt.tiktok.com/ZSY123/".to_owned(),
            })
        );
        assert_eq!(
            detect_target("https://fb.watch/abc/"),
            Ok(DownloadTarget::Social {
                platform: DownloadPlatform::Facebook,
                url: "https://fb.watch/abc/".to_owned(),
            })
        );
        assert_eq!(
            detect_target("https://www.threads.net/@u/post/123"),
            Ok(DownloadTarget::Social {
                platform: DownloadPlatform::Threads,
                url: "https://www.threads.net/@u/post/123".to_owned(),
            })
        );
        assert_eq!(
            detect_target("https://x.com/user/status/12345"),
            Ok(DownloadTarget::Social {
                platform: DownloadPlatform::Twitter,
                url: "https://x.com/user/status/12345".to_owned(),
            })
        );
        assert_eq!(
            detect_target("https://youtu.be/kJQP7kiw5Fk"),
            Ok(DownloadTarget::YouTube {
                query_or_url: "https://youtu.be/kJQP7kiw5Fk".to_owned(),
                format: YoutubeFormat::Mp4,
            })
        );
        assert_eq!(
            detect_target("https://youtu.be/kJQP7kiw5Fk -mp3"),
            Ok(DownloadTarget::YouTube {
                query_or_url: "https://youtu.be/kJQP7kiw5Fk".to_owned(),
                format: YoutubeFormat::Mp3,
            })
        );
    }

    #[test]
    fn rejects_spoofed_and_missing_urls_and_detects_search() {
        assert_eq!(detect_target("https://evil-tiktok.com/abc"), Err("unsupported_domain"));
        assert_eq!(detect_action("   "), Err("missing_input"));
        assert_eq!(detect_action("-mp3"), Err("missing_input"));
        assert_eq!(
            detect_action("vivarium"),
            Ok(DlAction::Search {
                query: "vivarium".to_owned(),
                format: YoutubeFormat::Mp4,
            })
        );
        assert_eq!(
            detect_action("vivarium -mp3"),
            Ok(DlAction::Search {
                query: "vivarium".to_owned(),
                format: YoutubeFormat::Mp3,
            })
        );
    }
}
