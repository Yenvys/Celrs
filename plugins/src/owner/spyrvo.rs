use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "spyrvo",
    aliases = ["spyrvo", "autorvo"],
    category = "owner",
    description = "Aktifkan/matikan auto-tangkap view-once global (grup & private) ke PC Owner",
    usage = "<on|off>",
    owner_only = true
)]
fn handle_spyrvo(ctx: &PluginContext) -> BotResult<()> {
    let mut arg = ctx.args.first().map(|s| s.to_ascii_lowercase());
    if matches!(arg.as_deref(), Some("global" | "all")) {
        arg = ctx.args.get(1).map(|s| s.to_ascii_lowercase());
    }

    let status = ctx.actions.spyrvo_status(&ctx.msg.caller.chat_jid);
    match arg.as_deref() {
        Some("on" | "1" | "aktif" | "enable") => {
            if status.global_enabled {
                return ctx.reply(messages::warn("*SpyRVO* sudah dalam keadaan *AKTIF*."));
            }
            ctx.actions.set_spyrvo_global(true)?;
            let _ = ctx.react("✅");
            ctx.reply(messages::ok(
                "*SpyRVO Global* diaktifkan.\n> Semua pesan view-once di grup maupun private chat otomatis dikirim ke PC Owner.",
            ))
        }
        Some("off" | "0" | "mati" | "disable") => {
            if !status.global_enabled {
                return ctx.reply(messages::warn("*SpyRVO* sudah dalam keadaan *NONAKTIF*."));
            }
            ctx.actions.set_spyrvo_global(false)?;
            let _ = ctx.react("✅");
            ctx.reply(messages::ok("*SpyRVO Global* dinonaktifkan."))
        }
        _ => ctx.reply(messages::format_usage(
            &ctx.prefix,
            &format!("{} <on|off>", ctx.command),
            &[
                &format!("{} on (tangkap semua view-once di grup & private)", ctx.command),
                &format!("{} off (matikan auto-tangkap view-once)", ctx.command),
            ],
            &[&format!(
                "Status SpyRVO Global saat ini: _{}_",
                if status.global_enabled { "AKTIF" } else { "NONAKTIF" }
            )],
            "SpyRVO Global (Grup & Private)",
        )),
    }
}
