use cel_core::messages;
use cel_plugin_api::{BotError, BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "ssweb",
    aliases = ["ssweb"],
    category = "tools",
    usage = "<link> [-hp|-full|-gelap|-pdf|-video|-el|-info]",
    description = "Foto situs: layar HP/laptop, seluruh halaman, PDF, atau video",
    owner_only = true
)]
fn handle_ssweb(ctx: &PluginContext) -> BotResult<()> {
    if ctx.query.trim().is_empty() {
        let cmd = &ctx.command;
        return ctx.reply(messages::format_usage(
            &ctx.prefix,
            &format!("{cmd} <link> [opsi]"),
            &[
                &format!("{cmd} situs.com"),
                &format!("{cmd} situs.com -hp -full -gelap"),
                &format!("{cmd} situs.com -el .harga"),
            ],
            &[
                "*Layar:* _-pc_ (default), _-hp_, _-tablet_",
                "*Hasil:* _-full_ (seluruh halaman), _-el <selector>_ (satu bagian), _-pdf_, _-video_",
                "*Tambahan:* _-gelap_, _-info_ (status, waktu muat, IP, error)",
                "Dibuka tanpa akun, jadi halaman yang butuh login tidak bisa difoto.",
            ],
            "Foto Situs",
        ));
    }

    let _ = ctx.react("⏳");
    match ctx.actions.capture_web(&ctx.query) {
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
            ctx.reply(messages::error(&format!("Foto situs gagal: {why}")))
        }
    }
}
