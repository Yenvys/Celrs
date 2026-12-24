use cel_core::{messages, parse_target_jid};
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "spyrvo",
    aliases = ["spyrvo", "autorvo"],
    category = "owner",
    description = "Aktifkan/matikan auto-tangkap view-once global (grup & private) & atur target kirim",
    usage = "<on|off|target [jid|nomor|here|reset]>",
    owner_only = true
)]
fn handle_spyrvo(ctx: &PluginContext) -> BotResult<()> {
    let first = ctx.args.first().map(|s| s.to_ascii_lowercase());
    let offset = usize::from(matches!(first.as_deref(), Some("global" | "all")));
    let arg = ctx.args.get(offset).map(|s| s.to_ascii_lowercase());

    let status = ctx.actions.spyrvo_status(&ctx.msg.caller.chat_jid);
    let target = ctx.actions.spyrvo_target();
    match arg.as_deref() {
        Some("on" | "1" | "aktif" | "enable") => {
            if status.global_enabled {
                return ctx.reply(messages::warn(&format!(
                    "*SpyRVO* sudah dalam keadaan *AKTIF*.\n> • Target: _{target}_"
                )));
            }
            ctx.actions.set_spyrvo_global(true)?;
            let _ = ctx.react("✅");
            ctx.reply(messages::ok(&format!(
                "*SpyRVO Global* diaktifkan.\n> Semua pesan view-once di grup maupun private chat otomatis dikirim ke:\n> • _{target}_"
            )))
        }
        Some("off" | "0" | "mati" | "disable") => {
            if !status.global_enabled {
                return ctx.reply(messages::warn("*SpyRVO* sudah dalam keadaan *NONAKTIF*."));
            }
            ctx.actions.set_spyrvo_global(false)?;
            let _ = ctx.react("✅");
            ctx.reply(messages::ok("*SpyRVO Global* dinonaktifkan."))
        }
        Some("target" | "tujuan" | "set" | "to") => {
            let raw = ctx.args.get(offset + 1..).unwrap_or_default().join(" ");
            let raw = raw.trim();
            if raw.is_empty() {
                return ctx.reply(messages::section(
                    "TARGET SPYRVO",
                    &[
                        format!("> • *Target aktif:* _{target}_"),
                        format!(
                            "> • *Ubah:* _{}{} target <jid|nomor|here|reset>_",
                            ctx.prefix, ctx.command
                        ),
                    ],
                ));
            }
            if matches!(
                raw.to_ascii_lowercase().as_str(),
                "reset" | "default" | "owner"
            ) {
                ctx.actions.set_spyrvo_target(None)?;
                let next = ctx.actions.spyrvo_target();
                let _ = ctx.react("✅");
                return ctx.reply(messages::ok(&format!(
                    "Target *SpyRVO* direset ke default.\n> • Target: _{next}_"
                )));
            }
            let jid = match parse_target_jid(raw, &ctx.msg.caller.chat_jid) {
                Ok(j) => j,
                Err(reason) => return ctx.reply(messages::warn(reason)),
            };
            ctx.actions.set_spyrvo_target(Some(jid))?;
            let next = ctx.actions.spyrvo_target();
            let _ = ctx.react("✅");
            ctx.reply(messages::ok(&format!(
                "Target *SpyRVO* diperbarui.\n> • Target: _{next}_"
            )))
        }
        _ => ctx.reply(messages::format_usage(
            &ctx.prefix,
            &format!("{} <on|off|target [jid|nomor|here|reset]>", ctx.command),
            &[
                &format!("{} on", ctx.command),
                &format!("{} off", ctx.command),
                &format!("{} target here", ctx.command),
                &format!("{} target 120363...@g.us", ctx.command),
                &format!("{} target 6281234567890", ctx.command),
                &format!("{} target reset", ctx.command),
            ],
            &[
                &format!(
                    "Status SpyRVO Global saat ini: _{}_",
                    if status.global_enabled { "AKTIF" } else { "NONAKTIF" }
                ),
                &format!("Target kirim: _{target}_"),
            ],
            "SpyRVO Global (Grup & Private)",
        )),
    }
}
