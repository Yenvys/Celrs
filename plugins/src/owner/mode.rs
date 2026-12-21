use cel_core::messages;
use cel_plugin_api::{BotMode, BotResult, PluginContext, cel_plugin};
use std::str::FromStr;

#[cel_plugin(
    name = "mode",
    aliases = ["mode", "m"],
    category = "owner",
    description = "Mengubah mode akses bot (self/public/group/private)",
    usage = "<self|public|group|private>",
    owner_only = true
)]
fn handle_mode(ctx: &PluginContext) -> BotResult<()> {
    let raw = ctx.query.trim();
    if raw.is_empty() {
        let cur = ctx.actions.current_mode();
        return ctx.reply(format!(
            "♯ *MODE BOT*\n\
             > *Aktif:* `{cur}` — {}\n\
             > *Pakai:* `{}{} <self|public|group|private>`",
            cur.description(),
            ctx.prefix,
            ctx.command
        ));
    }

    match BotMode::from_str(raw) {
        Ok(next) => {
            ctx.actions.set_mode(next)?;
            let _ = ctx.react("✅");
            ctx.reply(messages::ok(&format!(
                "Mode bot diubah ke `{next}` ({})",
                next.description()
            )))
        }
        Err(msg) => ctx.reply(messages::warn(&msg)),
    }
}
