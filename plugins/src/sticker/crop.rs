use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "crop",
    aliases = ["crop", "square", "kotak", "cropcenter", "crop11", "potong"],
    category = "sticker",
    usage = "[durasi / rentang] [-s] [-vn] (kirim/reply foto, video, stiker, atau audio)",
    description = "Crop foto/video/stiker jadi kotak 1:1 dan potong durasi video atau audio"
)]
fn handle_crop(ctx: &PluginContext) -> BotResult<()> {
    let has_media = ctx.msg.has_media || ctx.msg.quoted.as_ref().is_some_and(|q| q.has_media);
    if !has_media {
        return ctx.reply(messages::format_usage(
            &ctx.prefix,
            &format!("{} [durasi / rentang] [-s] [-vn]", ctx.command),
            &[
                &format!("{} (reply foto/video/stiker -> kotak 1:1)", ctx.command),
                &format!("{} 10 (potong 10 detik awal video/audio)", ctx.command),
                &format!("{} 0:30-1:00 (potong rentang waktu video/audio)", ctx.command),
                &format!("{} 5-12 -s (potong + crop 1:1 jadi stiker)", ctx.command),
            ],
            &[
                "Format waktu: detik (_10_, _5-15_, _5-10.5_) atau menit (_0:30-1:00_, _1:05-_).",
                "Opsi: _-s_ kirim hasil crop sebagai stiker, _-vn_ kirim hasil potong audio sebagai voice note.",
            ],
            "Crop Kotak 1:1 & Potong Video / Audio",
        ));
    }

    let _ = ctx.react("⏳");
    match ctx.actions.crop_media(&ctx.query) {
        Ok(()) => {
            let _ = ctx.react("✅");
            Ok(())
        }
        Err(err) => {
            let _ = ctx.react("❌");
            ctx.reply(messages::error(&format!("Gagal memproses crop/potong media: {err}")))
        }
    }
}
