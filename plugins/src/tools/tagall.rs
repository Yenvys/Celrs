use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "tagall",
    aliases = ["tagall", "everyone", "all"],
    category = "tools",
    scope = "group",
    admin_only = true,
    usage = "[pesan]",
    description = "Mention semua anggota grup sekaligus (khusus Admin/Owner)"
)]
fn handle_tagall(ctx: &PluginContext) -> BotResult<()> {
    let text = if !ctx.query.trim().is_empty() {
        ctx.query.trim()
    } else if let Some(q) = &ctx.msg.quoted
        && !q.body.trim().is_empty()
    {
        q.body.trim()
    } else {
        "Panggilan Grup!"
    };

    ctx.actions.tagall_group(text).map_err(|err| {
        let _ = ctx.react("❌");
        err
    })?;
    let _ = ctx.react("✅");
    Ok(())
}
