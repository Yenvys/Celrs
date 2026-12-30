use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "lens",
    aliases = ["lens", "glens", "googlelens"],
    category = "tools",
    usage = "[link foto] [pertanyaan] (kirim/reply foto)",
    description = "Cari 5 situs yang memuat sebuah foto dan baca teks di dalamnya"
)]
fn handle_lens(ctx: &PluginContext) -> BotResult<()> {
    let has_media = ctx.msg.has_media || ctx.msg.quoted.as_ref().is_some_and(|q| q.has_media);
    if !has_media && !ctx.query.contains("://") {
        return ctx.reply(messages::format_usage(
            &ctx.prefix,
            &ctx.command,
            &[
                &format!("{} (reply/kirim foto)", ctx.command),
                &format!("{} beli di mana (reply/kirim foto)", ctx.command),
                &format!("{} https://situs.com/foto.jpg", ctx.command),
            ],
            &[
                "Bot membalas dengan 5 situs teratas dari Yandex, teks di foto, dan link Google Lens.",
                "Pertanyaan dijawab Google di link Lens itu, bukan oleh bot.",
                "Foto ditaruh di tmpfile.link selama 7 hari dan bisa dibuka siapa pun yang punya link-nya, jangan untuk foto rahasia.",
            ],
            "Cari Asal Foto",
        ));
    }
    let _ = ctx.react("⏳");
    match ctx.actions.search_photo(ctx.query.trim()) {
        Ok(()) => {
            let _ = ctx.react("✅");
            Ok(())
        }
        Err(err) => {
            let _ = ctx.react("❌");
            ctx.reply(messages::error(&format!("Lens gagal: {err}")))
        }
    }
}
