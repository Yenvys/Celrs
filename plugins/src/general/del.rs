use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "del",
    aliases = ["del", "delete"],
    category = "general",
    description = "Hapus pesan yang di-reply (pesan sendiri atau pesan grup jika bot admin)"
)]
fn handle_del(ctx: &PluginContext) -> BotResult<()> {
    let Some(quoted) = ctx.msg.quoted.as_ref() else {
        return ctx.reply(messages::format_usage(
            &ctx.prefix,
            &ctx.command,
            &[&ctx.command],
            &["Reply pesan target yang ingin dihapus terlebih dahulu."],
            "Hapus Pesan WhatsApp",
        ));
    };

    if ctx.msg.caller.is_group
        && !quoted.sender_num.is_empty()
        && quoted.sender_num != ctx.msg.caller.sender_num
    {
        if !ctx.msg.caller.is_admin && !ctx.msg.caller.is_owner {
            return ctx.reply(messages::warn("Kamu harus menjadi Admin grup untuk menghapus pesan orang lain."));
        }
        if !ctx.msg.caller.is_bot_admin {
            return ctx.reply(messages::warn("Bot harus menjadi Admin grup untuk menghapus pesan orang lain."));
        }
    }

    ctx.actions.revoke_quoted()?;
    let _ = ctx.react("🗑️");
    Ok(())
}
