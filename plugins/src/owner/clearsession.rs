use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "clearsession",
    aliases = ["clearsession", "cs", "prunedb"],
    category = "owner",
    description = "Membersihkan prekey dan sesi SQLite usang secara manual",
    owner_only = true
)]
fn handle_clearsession(ctx: &PluginContext) -> BotResult<()> {
    let _ = ctx.react("🧹");
    let cleaned = ctx.actions.clean_sessions()?;
    ctx.reply(messages::ok(&format!(
        "Pembersihan SQLite sesi selesai: *{cleaned}* entri dibersihkan."
    )))
}
