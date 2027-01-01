use cel_core::messages;
use cel_plugin_api::{BotError, BotResult, PluginContext, cel_plugin};

fn extract_quoted_url(text: &str) -> Option<String> {
    for token in text.split_whitespace() {
        let trimmed =
            token.trim_matches(|c: char| matches!(c, '<' | '>' | '"' | '\'' | ',' | ')' | ']'));
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            return Some(trimmed.to_owned());
        }
    }
    None
}

fn has_non_flag_arg(raw: &str) -> bool {
    let is_flag = |w: &str| w.starts_with(['-', '\u{2013}', '\u{2014}']);
    let mut skip_next = false;
    for tok in raw.split_whitespace() {
        if skip_next {
            skip_next = false;
            continue;
        }
        if is_flag(tok) {
            let cleaned = tok
                .trim_start_matches(['-', '\u{2013}', '\u{2014}'])
                .to_ascii_lowercase();
            if matches!(
                cleaned.as_str(),
                "referer" | "ref" | "r" | "ua" | "user-agent" | "range" | "timeout" | "t"
            ) {
                skip_next = true;
            }
            continue;
        }
        return true;
    }
    false
}

fn build_fetch_spec(ctx: &PluginContext) -> Option<String> {
    let q = ctx.query.trim();
    if !q.is_empty() && has_non_flag_arg(q) {
        return Some(q.to_owned());
    }
    let quoted_url = ctx
        .msg
        .quoted
        .as_ref()
        .and_then(|qt| extract_quoted_url(&qt.body))?;
    if q.is_empty() {
        Some(quoted_url)
    } else {
        Some(format!("{quoted_url} {q}"))
    }
}

#[cel_plugin(
    name = "fetch",
    aliases = ["fetch", "get"],
    category = "downloader",
    usage = "<url> [--referer <url>]",
    description = "Ambil media langsung dari URL atau platform dengan inspeksi signature, Range, & HLS/DASH"
)]
fn handle_fetch(ctx: &PluginContext) -> BotResult<()> {
    let Some(spec) = build_fetch_spec(ctx) else {
        let cmd = &ctx.command;
        return ctx.reply(messages::format_usage(
            &ctx.prefix,
            &format!("{cmd} <url> [--referer <url>]"),
            &[
                &format!("{cmd} https://example.com/gambar.png"),
                &format!("{cmd} https://i.pximg.net/img-original/... --referer https://www.pixiv.net/"),
                &format!("{cmd} https://cdn.example.com/stream.m3u8"),
                &format!("{cmd} https://www.reddit.com/r/.../comments/..."),
                &format!("{cmd} https://example.com/file.mp4 --doc"),
            ],
            &[
                "Mendeteksi tipe media lewat *signature file* (bukan sekadar _Content-Type_), mendukung redirect, _Range_, HLS (_.m3u8_), DASH (_.mpd_), serta platform (IG, TikTok, FB, Threads, X, YouTube, Reddit, Pinterest, Pixiv, Imgur, Streamable, SoundCloud).",
                "*Opsi:* _--referer <url>_, _--ua <user-agent>_, _--range <start-end>_, _--timeout <detik>_, _--doc_ (paksa kirim sebagai dokumen), _--raw_ (lewati extractor platform).",
                "Bisa juga reply pesan yang berisi URL dengan perintah ini.",
            ],
            "Fetch Media by URL",
        ));
    };

    let _ = ctx.react("⏳");
    match ctx.actions.fetch_url(&spec) {
        Ok(()) => {
            let _ = ctx.react("✅");
            Ok(())
        }
        Err(err) => {
            let _ = ctx.react("❌");
            let why = match err {
                BotError::Download(why) | BotError::PluginExec(why) => why,
                other => other.to_string(),
            };
            ctx.reply(messages::error(&format!("Gagal mengambil media: {why}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cel_plugin_api::{
        BotActions, BotMode, IncomingMessage, QuotedMessage,
    };
    use std::sync::Arc;

    struct DummyActions;
    impl BotActions for DummyActions {
        fn send_text(&self, _: &str, _: &str) -> BotResult<()> { Ok(()) }
        fn reply_text(&self, _: &str) -> BotResult<()> { Ok(()) }
        fn react(&self, _: &str) -> BotResult<()> { Ok(()) }
        fn bot_name(&self) -> &str { "Test" }
        fn current_mode(&self) -> BotMode { BotMode::SelfOnly }
        fn set_mode(&self, _: BotMode) -> BotResult<()> { Ok(()) }
        fn request_restart(&self) {}
        fn uptime_secs(&self) -> u64 { 0 }
    }

    fn make_ctx(query: &str, quoted_body: Option<&str>) -> PluginContext {
        PluginContext {
            msg: IncomingMessage {
                quoted: quoted_body.map(|b| QuotedMessage {
                    body: b.to_owned(),
                    ..Default::default()
                }),
                ..Default::default()
            },
            prefix: ".".to_owned(),
            command: "fetch".to_owned(),
            args: Vec::new(),
            query: query.to_owned(),
            plugins: Vec::new(),
            actions: Arc::new(DummyActions),
        }
    }

    #[test]
    fn resolves_direct_and_quoted_fetch_specs() {
        let c1 = make_ctx("https://cdn.example.com/a.png --referer https://example.com/", None);
        assert_eq!(
            build_fetch_spec(&c1).as_deref(),
            Some("https://cdn.example.com/a.png --referer https://example.com/")
        );

        let c2 = make_ctx("--referer https://pixiv.net/", Some("cek https://i.pximg.net/a.png"));
        assert_eq!(
            build_fetch_spec(&c2).as_deref(),
            Some("https://i.pximg.net/a.png --referer https://pixiv.net/")
        );

        let c3 = make_ctx("", Some("tidak ada link"));
        assert_eq!(build_fetch_spec(&c3), None);
    }
}
