use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "rvo",
    aliases = ["rvo", "readviewonce", "once"],
    category = "general",
    description = "Ekstrak pesan media sekali lihat (view-once) yang di-reply"
)]
fn handle_rvo(ctx: &PluginContext) -> BotResult<()> {
    let Some(quoted) = ctx.msg.quoted.as_ref() else {
        return ctx.reply(messages::format_usage(
            &ctx.prefix,
            &ctx.command,
            &[&ctx.command],
            &["Reply pesan media sekali lihat (view-once) terlebih dahulu."],
            "Ekstrak Media View-Once",
        ));
    };

    if !quoted.is_view_once {
        return ctx.reply(messages::warn("Pesan yang di-reply bukan media view-once."));
    }

    let _ = ctx.react("⏳");
    ctx.actions.extract_view_once()?;
    let _ = ctx.react("✅");
    Ok(())
}
