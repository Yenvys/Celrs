use cel_core::messages;
use cel_plugin_api::{BotError, BotResult, PluginContext};

/// Handles a message that holds a login. The message is deleted, and `save` only runs in the chat with
/// the own number.
pub(crate) fn take(ctx: &PluginContext, save: impl FnOnce() -> BotResult<String>) -> BotResult<()> {
    let deleted = ctx.actions.delete_command().is_ok();
    let mut text = if !ctx.msg.caller.is_self_chat {
        messages::error("Login cuma bisa dipasang di chat ke nomor sendiri. Yang tadi tidak disimpan. Kalau ada orang lain di chat ini, login ulang biar yang tadi mati.")
    } else {
        match save() {
            Ok(report) => messages::ok(&report),
            Err(BotError::PluginExec(why)) => messages::error(&why),
            Err(err) => messages::error(&err.to_string()),
        }
    };
    if !deleted {
        text.push_str("\n> Pesan berisi login gagal dihapus, *hapus sendiri sekarang*.");
    }
    // A reply would quote the message and show the login again.
    ctx.actions.send_text(&ctx.msg.caller.chat_jid, &text)
}
