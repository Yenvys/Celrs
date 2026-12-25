use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "sa",
    aliases = ["sa", "saudio", "stickeraudio"],
    category = "sticker",
    usage = "[pack|author|batal] (kirim/reply video, foto, stiker, atau audio sesi)",
    description = "Buat stiker bersuara (video / sesi foto+audio) atau rename watermark stiker"
)]
fn handle_sa(ctx: &PluginContext) -> BotResult<()> {
    let cmd_arg = ctx.query.trim().to_ascii_lowercase();
    let is_cancel = matches!(cmd_arg.as_str(), "batal" | "cancel" | "stop");
    let has_media = ctx.msg.has_media || ctx.msg.quoted.as_ref().is_some_and(|q| q.has_media);

    if !is_cancel && !has_media {
        return ctx.reply(messages::format_usage(
            &ctx.prefix,
            &format!("{} [-crop] [rentang] [pack|author|batal]", ctx.command),
            &[
                &format!("{} (reply/kirim video -> stiker + suara langsung)", ctx.command),
                &format!("{} -crop 0:05-0:15 (crop 1:1 + potong klip)", ctx.command),
                &format!("{} -crop (reply/kirim foto -> sesi 60 detik)", ctx.command),
                &format!("{} Pack|Author (reply stiker -> rename watermark)", ctx.command),
                &format!("{} batal (batalkan sesi foto aktif)", ctx.command),
            ],
            &[
                "Jika mengirim foto, bot membuka sesi 60 detik untuk membalas audio/voice note (maks. 36 detik).",
                "Reply stiker dengan _pack|author_ langsung mengganti watermark stiker (audio stiker ikut dipertahankan).",
            ],
            "Pembuat & Watermark Audio Sticker",
        ));
    }

    let _ = ctx.react("⏳");
    match ctx.actions.make_sticker_audio(&ctx.query) {
        Ok(Some(msg)) => {
            let _ = ctx.react("✅");
            ctx.reply(msg)
        }
        Ok(None) => {
            let _ = ctx.react("✅");
            Ok(())
        }
        Err(err) => {
            let _ = ctx.react("❌");
            ctx.reply(messages::error(&format!("Gagal memproses Audio Sticker: {err}")))
        }
    }
}
