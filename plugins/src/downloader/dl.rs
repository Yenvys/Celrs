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

fn detect_yt_format(raw: &str) -> YoutubeFormat {
    for token in raw.split_whitespace() {
        let lower = token.to_ascii_lowercase();
        if matches!(lower.as_str(), "-mp3" | "--mp3" | "-audio" | "--audio") {
            return YoutubeFormat::Mp3;
        }
    }
    YoutubeFormat::Mp4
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
            format: detect_yt_format(raw),
        })
    } else {
        Err("unsupported_domain")
    }
}

#[cel_plugin(
    name = "dl",
    aliases = ["dl", "downloader", "download"],
    category = "downloader",
    usage = "<url> [-mp3]",
    description = "Auto downloader IG, TikTok, FB, Threads, X, dan YouTube (default MP4)"
)]
fn handle_dl(ctx: &PluginContext) -> BotResult<()> {
    let raw = raw_input(ctx);
    let target = match detect_target(&raw) {
        Ok(t) => t,
        Err("missing_url") => {
            return ctx.reply(messages::format_usage(
                &ctx.prefix,
                &format!("{} <url> [-mp3]", ctx.command),
                &[
                    &format!("{} https://www.instagram.com/reel/...", ctx.command),
                    &format!("{} https://vt.tiktok.com/...", ctx.command),
                    &format!("{} https://youtu.be/kJQP7kiw5Fk", ctx.command),
                    &format!("{} https://youtu.be/kJQP7kiw5Fk -mp3", ctx.command),
                ],
                &[
                    "Mendukung Instagram, TikTok, Facebook, Threads, X/Twitter, & YouTube (atau reply pesan berisi link).",
                    "Link YouTube otomatis MP4 (tambah `-mp3` untuk audio MP3); IG/TT >1 foto dikirim sebagai Album + audio MP3.",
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
    match ctx.actions.download_and_send(target) {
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
    fn rejects_spoofed_and_missing_urls() {
        assert_eq!(detect_target("https://evil-tiktok.com/abc"), Err("unsupported_domain"));
        assert_eq!(detect_target("bukan link"), Err("missing_url"));
    }
}
