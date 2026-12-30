use cel_core::{messages, parse_target_jid};
use cel_plugin_api::{BotError, BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "rfr",
    aliases = ["rfr"],
    category = "owner",
    description = "Auto-pantau link referral Claude terbaru dari Threads & X tiap 1 menit",
    usage = "<on|off|check|target [jid|nomor|here|reset]|x set|t set>",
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
        Some(source @ ("x" | "twitter" | "t" | "threads")) if ctx.args.len() > 1 => {
            let is_x = matches!(source, "x" | "twitter");
            let rest = ctx.query.trim_start()[source.len()..].trim();
            let word = rest.split_whitespace().next().unwrap_or_default();
            // Without "set" it is most likely still a token, so it is handled as one.
            let raw = if word.eq_ignore_ascii_case("set") { rest[word.len()..].trim() } else { rest };
            if raw.is_empty() {
                return ctx.reply(login_help(ctx, is_x));
            }
            let deleted = ctx.actions.delete_command().is_ok();
            let mut text = if !ctx.msg.caller.is_self_chat {
                messages::error("Token cuma bisa dipasang di chat ke nomor sendiri. Yang tadi tidak disimpan. Kalau ada orang lain di chat ini, login ulang biar token itu mati.")
            } else {
                match ctx.actions.set_rfr_login(is_x, raw) {
                    Ok(report) => messages::ok(&report),
                    Err(BotError::PluginExec(why)) => messages::error(&why),
                    Err(err) => messages::error(&err.to_string()),
                }
            };
            if !deleted {
                text.push_str("\n> Pesan berisi token gagal dihapus, *hapus sendiri sekarang*.");
            }
            // A reply would quote the message and show the token again.
            ctx.actions.send_text(&ctx.msg.caller.chat_jid, &text)
        }
        Some(source @ ("x" | "twitter" | "t" | "threads")) => {
            ctx.reply(login_help(ctx, matches!(source, "x" | "twitter")))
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
            &format!("{} <on|off|check|target [jid|nomor|here|reset]|x set|t set>", ctx.command),
            &[
                &format!("{} on", ctx.command),
                &format!("{} off", ctx.command),
                &format!("{} check", ctx.command),
                &format!("{} target here", ctx.command),
                &format!("{} target 120363...@g.us", ctx.command),
                &format!("{} target reset", ctx.command),
                &format!("{} x set <auth_token> <ct0>", ctx.command),
                &format!("{} t set <sessionid>", ctx.command),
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

fn login_help(ctx: &PluginContext, is_x: bool) -> String {
    let cmd = format!("{}{}", ctx.prefix, ctx.command);
    let how = if is_x {
        format!("> • *Pasang:* _{cmd} x set <auth_token> <ct0>_\n> • _ct0_ boleh dikosongkan kalau masih dari login yang sama")
    } else {
        format!("> • *Pasang:* _{cmd} t set <sessionid>_\n> • Bisa juga cookie lengkap yang berisi _sessionid_")
    };
    let title = if is_x { "LOGIN X" } else { "LOGIN THREADS" };
    messages::section(title, &[how, "> • Cuma bisa di chat ke nomor sendiri. Pesannya langsung dihapus bot".to_owned()])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::owner::testing::{Recorder, context};
    use cel_plugin_api::Caller;
    use std::sync::Arc;

    fn run(is_self_chat: bool, query: &str) -> Arc<Recorder> {
        let actions = Arc::new(Recorder::default());
        let mut ctx = context(&actions, Caller { is_self_chat, ..Default::default() });
        ctx.command = "rfr".to_owned();
        ctx.query = query.to_owned();
        ctx.args = query.split_whitespace().map(str::to_owned).collect();
        handle_claude_watch(&ctx).unwrap();
        actions
    }

    #[test]
    fn a_login_is_deleted_from_the_chat_and_never_quoted() {
        for (query, saved) in [
            ("x set TOKEN  ct0", (true, "TOKEN  ct0")),
            ("X SET TOKEN", (true, "TOKEN")),
            ("t set a=b; c=d", (false, "a=b; c=d")),
            ("t TOKEN", (false, "TOKEN")),
        ] {
            let actions = run(true, query);
            assert_eq!(*actions.logins.lock().unwrap(), [(saved.0, saved.1.to_owned())], "{query}");
            assert_eq!(*actions.deleted.lock().unwrap(), 1);
            assert!(actions.replies.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn a_login_outside_the_own_chat_is_deleted_but_not_saved() {
        let actions = run(false, "x set TOKEN");
        assert!(actions.logins.lock().unwrap().is_empty() && actions.replies.lock().unwrap().is_empty());
        assert_eq!(*actions.deleted.lock().unwrap(), 1);
    }

    #[test]
    fn without_a_token_it_explains_itself() {
        for query in ["x", "t set", "x set"] {
            let actions = run(true, query);
            assert!(actions.logins.lock().unwrap().is_empty() && *actions.deleted.lock().unwrap() == 0);
            assert!(actions.replies.lock().unwrap()[0].contains("set <"), "{query}");
        }
    }
}
