use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "sm",
    aliases = ["sm", "smeme", "memegen"],
    category = "sticker",
    usage = "<atas|bawah atau pack|author> (kirim/reply foto/stiker)",
    description = "Buat stiker meme dari foto atau rename watermark stiker (pack|author)"
)]
fn handle_sm(ctx: &PluginContext) -> BotResult<()> {
    let has_media = ctx.msg.has_media || ctx.msg.quoted.as_ref().is_some_and(|q| q.has_media);
    if !has_media || ctx.query.trim().is_empty() {
        return ctx.reply(messages::format_usage(
            &ctx.prefix,
            &format!("{} <teks atas | teks bawah>", ctx.command),
            &[
                &format!("{} Kapan gajian | Besok (reply/kirim foto)", ctx.command),
                &format!("{} Mantap jiwa (teks bawah saja)", ctx.command),
                &format!("{} Pack|Author (reply stiker -> rename watermark)", ctx.command),
            ],
            &[
                "Pada foto: `|` memisahkan teks atas dan bawah (tanpa `|` diletakkan di bawah).",
                "Pada reply stiker dengan format `pack|author`: langsung mengganti watermark stiker.",
            ],
            "Pembuat Stiker Meme & Watermark (SM)",
        ));
    }

    let _ = ctx.react("⏳");
    match ctx.actions.make_sticker_meme(&ctx.query) {
        Ok(()) => {
            let _ = ctx.react("✅");
            Ok(())
        }
        Err(err) => {
            let _ = ctx.react("❌");
            ctx.reply(messages::error(&format!("Gagal membuat stiker meme: {err}")))
        }
    }
}
