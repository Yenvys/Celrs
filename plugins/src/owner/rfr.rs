use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "rfr",
    aliases = ["rfr"],
    category = "owner",
    description = "Auto-pantau link referral Claude terbaru dari Threads & X tiap 1 menit",
    usage = "<on|off>",
    owner_only = true
)]
fn handle_claude_watch(ctx: &PluginContext) -> BotResult<()> {
    let arg = ctx.args.first().map(|s| s.to_ascii_lowercase());
    let enabled = ctx.actions.claude_watch_enabled();
    let target = ctx.actions.claude_watch_target();
    let x_status = ctx.actions.claude_watch_x_status();

    match arg.as_deref() {
        Some("on" | "1" | "aktif" | "enable" | "start") => {
            if enabled {
                return ctx.reply(messages::warn(&format!(
                    "*Claude Referral Watcher* sudah *AKTIF*.\n> • Target: _{target}_\n> • Interval: _1 menit_\n> • Sumber X: _{x_status}_"
                )));
            }
            ctx.actions.set_claude_watch(true)?;
            let _ = ctx.react("✅");
            ctx.reply(messages::ok(&format!(
                "*Claude Referral Watcher* diaktifkan.\n> • Target: _{target}_\n> • Interval: _1 menit_ (cek pertama berjalan sekarang)\n> • Sumber X: _{x_status}_"
            )))
        }
        Some("off" | "0" | "mati" | "disable" | "stop") => {
            if !enabled {
                return ctx.reply(messages::warn("*Claude Referral Watcher* sudah *NONAKTIF*."));
            }
            ctx.actions.set_claude_watch(false)?;
            let _ = ctx.react("✅");
            ctx.reply(messages::ok("*Claude Referral Watcher* dinonaktifkan."))
        }
        _ => ctx.reply(messages::format_usage(
            &ctx.prefix,
            &format!("{} <on|off>", ctx.command),
            &[
                &format!("{} on", ctx.command),
                &format!("{} off", ctx.command),
            ],
            &[
                &format!(
                    "Status saat ini: _{}_",
                    if enabled { "AKTIF" } else { "NONAKTIF" }
                ),
                &format!("Target kirim: _{target}_"),
                &format!("Threads: _AKTIF_ · X: _{x_status}_"),
            ],
            "Claude Threads & X Watcher",
        )),
    }
}
