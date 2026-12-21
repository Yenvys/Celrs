use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "spotify",
    aliases = ["spotify", "sp", "spdl"],
    category = "downloader",
    usage = "<judul lagu / link spotify>",
    description = "Unduh lagu dengan thumbnail cover album, info detail track, dan audio MP3"
)]
fn handle_spotify(ctx: &PluginContext) -> BotResult<()> {
    let query = if !ctx.query.trim().is_empty() {
        ctx.query.trim()
    } else if let Some(q) = &ctx.msg.quoted
        && !q.body.trim().is_empty()
    {
        q.body.trim()
    } else {
        return ctx.reply(messages::format_usage(
            &ctx.prefix,
            &format!("{} <judul lagu / url spotify>", ctx.command),
            &[
                &format!("{} sailor song", ctx.command),
                &format!("{} https://open.spotify.com/track/...", ctx.command),
            ],
            &["Mengirim thumbnail cover & detail lagu terlebih dahulu, lalu diikuti audio MP3."],
            "Spotify Music Player & Downloader",
        ));
    };

    let _ = ctx.react("⏳");
    match ctx.actions.play_audio(query, true) {
        Ok(()) => {
            let _ = ctx.react("✅");
            Ok(())
        }
        Err(err) => {
            let _ = ctx.react("❌");
            ctx.reply(messages::error(&format!("Gagal memproses lagu: {err}")))
        }
    }
}
