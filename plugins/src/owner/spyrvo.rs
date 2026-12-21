use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "spyrvo",
    aliases = ["spyrvo", "autorvo"],
    category = "owner",
    description = "Tangkap pesan view-once diam-diam lalu kirim hasilnya ke PC Owner",
    usage = "<on|off|global on|global off|list>",
    owner_only = true
)]
fn handle_spyrvo(ctx: &PluginContext) -> BotResult<()> {
    let sub = ctx.args.first().map(|s| s.to_ascii_lowercase());
    let sub2 = ctx.args.get(1).map(|s| s.to_ascii_lowercase());
    let chat = &ctx.msg.caller.chat_jid;
    let status = ctx.actions.spyrvo_status(chat);

    match sub.as_deref() {
        Some("on") | Some("off") => {
            let next = sub.as_deref() == Some("on");
            if status.chat_enabled == next {
                return ctx.reply(messages::warn(&format!(
                    "*SpyRVO* di chat ini sudah *{}*.",
                    if next { "AKTIF" } else { "NONAKTIF" }
                )));
            }
            ctx.actions.set_spyrvo_chat(chat, next)?;
            ctx.reply(messages::ok(if next {
                "*SpyRVO* diaktifkan untuk chat ini.\n> Pesan view-once yang masuk akan dikirim diam-diam ke PC Owner."
            } else {
                "*SpyRVO* dinonaktifkan untuk chat ini."
            }))
        }
        Some("global") | Some("all") => match sub2.as_deref() {
            Some("on") | Some("off") => {
                let next = sub2.as_deref() == Some("on");
                ctx.actions.set_spyrvo_global(next)?;
                ctx.reply(messages::ok(if next {
                    "*SpyRVO Global* diaktifkan.\n> Semua pesan view-once di seluruh chat/grup akan dikirim ke PC Owner."
                } else {
                    "*SpyRVO Global* dinonaktifkan (kembali mengikuti per chat)."
                }))
            }
            _ => ctx.reply(messages::warn(&format!(
                "Status SpyRVO Global: *{}*\n> Pakai: `{}{} global on` atau `off`",
                if status.global_enabled { "AKTIF" } else { "NONAKTIF" },
                ctx.prefix,
                ctx.command
            ))),
        },
        Some("list") => {
            let mut text = format!(
                "♯ *DAFTAR SPYRVO*\n> *Mode Global:* `{}`",
                if status.global_enabled { "AKTIF" } else { "NONAKTIF" }
            );
            if status.active_chats.is_empty() {
                text.push_str("\n\n> _Belum ada chat/grup spesifik yang aktif._");
            } else {
                text.push_str(&format!("\n\n♯ *Chat/Grup Aktif ({})*\n", status.active_chats.len()));
                for (i, jid) in status.active_chats.iter().enumerate() {
                    text.push_str(&format!("> {}. `{jid}`\n", i + 1));
                }
            }
            ctx.reply(text.trim_end())
        }
        _ => ctx.reply(format!(
            "♯ *SPYRVO — Auto-Capture View Once*\n\
             > *Chat ini:* `{}` | *Global:* `{}`\n\n\
             ♯ *Perintah Atur*\n\
             > • `{}{} on` / `off` (per chat)\n\
             > • `{}{} global on` / `off` (semua chat)\n\
             > • `{}{} list` (daftar chat aktif)",
            if status.chat_enabled { "AKTIF" } else { "NONAKTIF" },
            if status.global_enabled { "AKTIF" } else { "NONAKTIF" },
            ctx.prefix,
            ctx.command,
            ctx.prefix,
            ctx.command,
            ctx.prefix,
            ctx.command
        )),
    }
}
