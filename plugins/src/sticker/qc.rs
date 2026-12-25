use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "qc",
    aliases = ["qc", "quote", "quoted"],
    category = "sticker",
    usage = "[teks | pack|author] (kirim/reply pesan atau stiker)",
    description = "Buat stiker chat quote dari pesan atau rename watermark stiker (pack|author)"
)]
fn handle_qc(ctx: &PluginContext) -> BotResult<()> {
    let has_quoted = ctx.msg.quoted.is_some();
    let has_media = ctx.msg.has_media;
    if !has_quoted && !has_media && ctx.query.trim().is_empty() {
        return ctx.reply(messages::format_usage(
            &ctx.prefix,
            &format!("{} [-crop] [teks | pack|author]", ctx.command),
            &[
                &format!("{} (reply pesan siapa saja untuk di-quote)", ctx.command),
                &format!("{} -crop (quote pesan foto dengan thumbnail penuh)", ctx.command),
                &format!("{} Halo semuanya (quote pakai foto profil sendiri)", ctx.command),
                &format!("{} -crop Pack|Author (reply stiker -> crop 1:1 + rename)", ctx.command),
            ],
            &[
                "Mengambil foto profil dan nama target otomatis saat me-reply pesan.",
                "Jika me-reply stiker dengan format _pack|author_, stiker langsung di-rename.",
            ],
            "Quote Chat & Watermark Sticker (QC)",
        ));
    }

    let _ = ctx.react("⏳");
    match ctx.actions.make_quote_chat(&ctx.query) {
        Ok(()) => {
            let _ = ctx.react("✅");
            Ok(())
        }
        Err(err) => {
            let _ = ctx.react("❌");
            ctx.reply(messages::error(&format!("Gagal membuat stiker quote: {err}")))
        }
    }
}
