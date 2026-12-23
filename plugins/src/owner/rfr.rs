use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "rfr",
    aliases = ["rfr"],
    category = "owner",
    description = "Auto-pantau link referral Claude terbaru dari Threads tiap 1 menit",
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
                    "*Claude Referral Watcher* sudah *AKTIF*.\n> • Target: `{target}`\n> • Interval: `1 menit`\n> • Sumber X: `{x_status}`"
                )));
            }
            ctx.actions.set_claude_watch(true)?;
            let _ = ctx.react("✅");
            ctx.reply(messages::ok(&format!(
                "*Claude Referral Watcher* diaktifkan.\n> • Target: `{target}`\n> • Interval: `1 menit` (cek pertama berjalan sekarang)\n> • Sumber X: `{x_status}`"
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
                &format!("{} on (mulai pantau link referral Claude tiap 1 menit)", ctx.command),
                &format!("{} off (hentikan watcher agar tidak kerja terus)", ctx.command),
            ],
            &[
                &format!(
                    "Status saat ini: `{}`",
                    if enabled { "AKTIF" } else { "NONAKTIF" }
                ),
                &format!("Target kirim: `{target}`"),
                &format!("Threads: `AKTIF` · X: `{x_status}`"),
            ],
            "Claude Threads & X Watcher",
        )),
    }
}
