use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "restart",
    aliases = ["restart", "reboot"],
    category = "owner",
    description = "Memulai ulang proses bot secara bersih",
    owner_only = true
)]
fn handle_restart(ctx: &PluginContext) -> BotResult<()> {
    let _ = ctx.react("🔄");
    let _ = ctx.reply(messages::ok("Memulai ulang proses bot..."));
    ctx.actions.request_restart();
    Ok(())
}
