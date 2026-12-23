use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "nobg",
    aliases = ["nobg", "removebg", "rmbg"],
    category = "tools",
    usage = "(kirim/reply foto)",
    description = "Hapus background foto lokal menjadi PNG transparan (rembg u2netp)"
)]
fn handle_nobg(ctx: &PluginContext) -> BotResult<()> {
    let has_media = ctx.msg.has_media || ctx.msg.quoted.as_ref().is_some_and(|q| q.has_media);
    if !has_media {
        return ctx.reply(messages::format_usage(
            &ctx.prefix,
            &ctx.command,
            &[&format!("{} (reply/kirim foto)", ctx.command)],
            &["Output berupa dokumen PNG transparan; dijalankan on-demand via _rembg_."],
            "Remove Background Lokal",
        ));
    }
    let _ = ctx.react("⏳");
    match ctx.actions.remove_bg() {
        Ok(()) => {
            let _ = ctx.react("✅");
            Ok(())
        }
        Err(err) => {
            let _ = ctx.react("❌");
            ctx.reply(messages::error(&format!("Hapus background gagal: {err}")))
        }
    }
}
