use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "s",
    aliases = ["s", "sticker", "stiker"],
    category = "sticker",
    usage = "[pack|author|crop] (kirim/reply foto/video/stiker)",
    description = "Buat stiker dari foto/video atau rename watermark (pack|author) stiker"
)]
fn handle_s(ctx: &PluginContext) -> BotResult<()> {
    let has_media = ctx.msg.has_media
        || ctx
            .msg
            .quoted
            .as_ref()
            .is_some_and(|q| q.has_media || q.is_album);
    if !has_media {
        return ctx.reply(messages::format_usage(
            &ctx.prefix,
            &format!("{} [-crop] [-t rentang] [pack|author]", ctx.command),
            &[
                &format!("{} (reply/kirim foto atau video)", ctx.command),
                &format!("{} crop (penuh 1:1 tanpa padding)", ctx.command),
                &format!("{} -crop 5-12 (crop 1:1 + potong detik 5-12)", ctx.command),
                &format!("{} -crop PackKu|AuthorKu (crop 1:1 + watermark)", ctx.command),
            ],
            &["Video otomatis dipotong maks. 8 detik menjadi stiker animasi; _|_ mengubah pack & author EXIF."],
            "Pembuat & Watermark Stiker WhatsApp",
        ));
    }

    let _ = ctx.react("⏳");
    match ctx.actions.make_sticker(&ctx.query) {
        Ok(()) => {
            let _ = ctx.react("✅");
            Ok(())
        }
        Err(err) => {
            let _ = ctx.react("❌");
            ctx.reply(messages::error(&format!("Gagal membuat stiker: {err}")))
        }
    }
}
