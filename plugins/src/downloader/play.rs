use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "play",
    aliases = ["play", "song", "lagu"],
    category = "downloader",
    usage = "<judul lagu / url>",
    description = "Cari & unduh lagu berdasarkan judul lalu kirim langsung sebagai audio MP3"
)]
fn handle_play(ctx: &PluginContext) -> BotResult<()> {
    let query = if !ctx.query.trim().is_empty() {
        ctx.query.trim()
    } else if let Some(q) = &ctx.msg.quoted
        && !q.body.trim().is_empty()
    {
        q.body.trim()
    } else {
        return ctx.reply(messages::format_usage(
            &ctx.prefix,
            &format!("{} <judul lagu / url>", ctx.command),
            &[
                &format!("{} sailor song", ctx.command),
                &format!("{} night dancer imase", ctx.command),
            ],
            &["Mencari lagu otomatis dan langsung mengirim output berupa audio MP3."],
            "Putar & Unduh Audio Lagu",
        ));
    };

    let _ = ctx.react("⏳");
    match ctx.actions.play_audio(query, false) {
        Ok(()) => {
            let _ = ctx.react("✅");
            Ok(())
        }
        Err(err) => {
            let _ = ctx.react("❌");
            ctx.reply(messages::error(&format!("Gagal memutar lagu: {err}")))
        }
    }
}
