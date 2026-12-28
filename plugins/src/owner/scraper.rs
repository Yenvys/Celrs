use cel_core::messages;
use cel_plugin_api::{BotError, BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "scraper",
    aliases = ["scraper", "scraperr", "webscraper", "genscraper", "buatscraper"],
    category = "owner",
    usage = "<url> | <instruksi> | [contoh_url]",
    description = "Buat kode scraper Node.js dari sebuah situs pakai AI",
    owner_only = true
)]
fn handle_scraper(ctx: &PluginContext) -> BotResult<()> {
    if ctx.query.trim().is_empty() {
        let cmd = &ctx.command;
        return ctx.reply(messages::format_usage(
            &ctx.prefix,
            &format!("{cmd} <url> | <instruksi> | [contoh_url]"),
            &[
                &format!("{cmd} https://spotidown.app | ambil link download nya aja | https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT"),
                &format!("{cmd} https://quotes.toscrape.com | ambil semua kutipan dan penulisnya"),
            ],
            &[
                "Hasilnya file _scrape.js_ buatan AI, jadi baca dulu sebelum dijalankan.",
                "Isi halaman situsnya dikirim ke layanan AI gratis (OmegaTech), jadi jangan pakai link yang berisi data pribadi.",
            ],
            "Web Scraper Generator",
        ));
    }

    let _ = ctx.react("⏳");
    match ctx.actions.make_scraper(&ctx.query) {
        Ok(()) => {
            let _ = ctx.react("✅");
            Ok(())
        }
        Err(err) => {
            let _ = ctx.react("❌");
            let why = match err {
                BotError::PluginExec(why) => why,
                other => other.to_string(),
            };
            ctx.reply(messages::error(&format!("Gagal membuat scraper: {why}")))
        }
    }
}
