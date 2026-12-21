use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

fn parse_search_query(command: &str, raw: &str) -> (String, bool) {
    let mut news_only = command.eq_ignore_ascii_case("gnews");
    let mut tokens = Vec::new();
    for t in raw.split_whitespace() {
        if matches!(t.to_ascii_lowercase().as_str(), "-news" | "--news" | "news") {
            news_only = true;
        } else {
            tokens.push(t);
        }
    }
    (tokens.join(" "), news_only)
}

#[cel_plugin(
    name = "google",
    aliases = ["google", "googlesearch", "gsearch", "gnews"],
    category = "search",
    usage = "<kata kunci> [-news]",
    description = "Pencarian web & berita Google tanpa API key"
)]
fn handle_google(ctx: &PluginContext) -> BotResult<()> {
    let raw = if !ctx.query.trim().is_empty() {
        ctx.query.trim().to_owned()
    } else {
        ctx.msg
            .quoted
            .as_ref()
            .map(|q| q.body.trim().to_owned())
            .unwrap_or_default()
    };

    let (query, news_only) = parse_search_query(&ctx.command, &raw);
    if query.is_empty() {
        return ctx.reply(messages::format_usage(
            &ctx.prefix,
            &format!("{} <kata kunci> [-news]", ctx.command),
            &[
                &format!("{} rust programming", ctx.command),
                &format!("{} harga emas -news", ctx.command),
            ],
            &["Gunakan `-news` atau `.gnews` untuk fokus hasil berita Google News."],
            "Pencarian Web & Berita (Zero-API)",
        ));
    }

    let _ = ctx.react("⏳");
    match ctx.actions.google_search(&query, news_only) {
        Ok(results) if results.is_empty() => {
            let _ = ctx.react("❌");
            ctx.reply(messages::warn(&format!(
                "Tidak ditemukan hasil untuk `\"{}\"`.",
                query
            )))
        }
        Ok(results) => {
            let _ = ctx.react("✅");
            let header = if news_only {
                "♯ *HASIL GOOGLE NEWS*"
            } else {
                "♯ *HASIL PENCARIAN GOOGLE*"
            };
            let mut lines = vec![format!(
                "{header}\n> *Kata Kunci:* {query}\n> *Ditemukan:* {} hasil\n",
                results.len()
            )];
            for (i, item) in results.iter().enumerate() {
                lines.push(format!("*{}. {}*", i + 1, item.title));
                if !item.source.is_empty() {
                    lines.push(format!("> *Sumber:* {}", item.source));
                }
                if !item.snippet.is_empty() {
                    lines.push(format!("> *Info:* {}", item.snippet));
                }
                lines.push(format!("> *Link:* {}\n", item.url));
            }
            ctx.reply(lines.join("\n").trim_end())
        }
        Err(err) => {
            let _ = ctx.react("❌");
            ctx.reply(messages::error(&format!("Pencarian gagal: {err}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_search_query;

    #[test]
    fn parses_news_flag_and_alias() {
        assert_eq!(
            parse_search_query("google", "rust lang -news"),
            ("rust lang".to_owned(), true)
        );
        assert_eq!(
            parse_search_query("gnews", "timnas indonesia"),
            ("timnas indonesia".to_owned(), true)
        );
        assert_eq!(
            parse_search_query("gsearch", "tutorial docker"),
            ("tutorial docker".to_owned(), false)
        );
    }
}
