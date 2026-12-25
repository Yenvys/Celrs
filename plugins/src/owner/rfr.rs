use cel_core::{messages, parse_target_jid};
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "rfr",
    aliases = ["rfr"],
    category = "owner",
    description = "Auto-pantau link referral Claude terbaru dari Threads & X tiap 1 menit",
    usage = "<on|off|check|target [jid|nomor|here|reset]>",
    owner_only = true
)]
fn handle_claude_watch(ctx: &PluginContext) -> BotResult<()> {
    let arg = ctx.args.first().map(|s| s.to_ascii_lowercase());
    let enabled = ctx.actions.claude_watch_enabled();
    let target = ctx.actions.claude_watch_target();
    let threads_status = ctx.actions.claude_watch_threads_status();
    let x_status = ctx.actions.claude_watch_x_status();

    match arg.as_deref() {
        Some("on" | "1" | "aktif" | "enable" | "start") => {
            if enabled {
                return ctx.reply(messages::warn(&format!(
                    "*Claude Referral Watcher* sudah *AKTIF*.\n> • Target: _{target}_\n> • Threads: _{threads_status}_\n> • Sumber X: _{x_status}_"
                )));
            }
            ctx.actions.set_claude_watch(true)?;
            let _ = ctx.react("✅");
            ctx.reply(messages::ok(&format!(
                "*Claude Referral Watcher* diaktifkan.\n> • Target: _{target}_\n> • Threads: _{threads_status}_ (cek pertama berjalan sekarang)\n> • Sumber X: _{x_status}_"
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
        Some("check" | "cek" | "test" | "status") => {
            let _ = ctx.react("⏳");
            let report = ctx.actions.claude_watch_check();
            let _ = ctx.react("✅");
            ctx.reply(messages::section("CEK RFR WATCHER", &[report]))
        }
        Some("target" | "tujuan" | "set" | "to") => {
            let raw = ctx.args.get(1..).unwrap_or_default().join(" ");
            let raw = raw.trim();
            if raw.is_empty() {
                return ctx.reply(messages::section(
                    "TARGET RFR WATCHER",
                    &[
                        format!("> • *Target aktif:* _{target}_"),
                        format!(
                            "> • *Ubah:* _{}{} target <jid|nomor|here|reset>_",
                            ctx.prefix, ctx.command
                        ),
                    ],
                ));
            }
            if matches!(raw.to_ascii_lowercase().as_str(), "reset" | "default") {
                ctx.actions.set_claude_watch_target(None)?;
                let next = ctx.actions.claude_watch_target();
                let _ = ctx.react("✅");
                return ctx.reply(messages::ok(&format!(
                    "Target *RFR Watcher* direset ke default.\n> • Target: _{next}_"
                )));
            }
            let jid = match parse_target_jid(raw, &ctx.msg.caller.chat_jid) {
                Ok(j) => j,
                Err(reason) => return ctx.reply(messages::warn(reason)),
            };
            ctx.actions.set_claude_watch_target(Some(jid))?;
            let next = ctx.actions.claude_watch_target();
            let _ = ctx.react("✅");
            ctx.reply(messages::ok(&format!(
                "Target *RFR Watcher* diperbarui.\n> • Target: _{next}_"
            )))
        }
        _ => ctx.reply(messages::format_usage(
            &ctx.prefix,
            &format!("{} <on|off|check|target [jid|nomor|here|reset]>", ctx.command),
            &[
                &format!("{} on", ctx.command),
                &format!("{} off", ctx.command),
                &format!("{} check", ctx.command),
                &format!("{} target here", ctx.command),
                &format!("{} target 120363...@g.us", ctx.command),
                &format!("{} target reset", ctx.command),
            ],
            &[
                &format!(
                    "Status saat ini: _{}_",
                    if enabled { "AKTIF" } else { "NONAKTIF" }
                ),
                &format!("Target kirim: _{target}_"),
                "Filter umur: _< 1 jam_ · Interval: _~90 detik (RFR_INTERVAL_SECS)_",
                &format!("Threads: _{threads_status}_ · X: _{x_status}_"),
            ],
            "Claude Threads & X Watcher",
        )),
    }
}
