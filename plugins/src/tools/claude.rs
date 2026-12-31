use cel_core::messages;
use cel_plugin_api::{BotError, BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "claude",
    aliases = ["claude", "cl"],
    category = "tools",
    usage = "<pertanyaan> | new | list | models | setcookie",
    description = "Ngobrol dengan Claude lewat akun claude.ai sendiri",
    owner_only = true
)]
fn handle_claude(ctx: &PluginContext) -> BotResult<()> {
    let quoted = ctx.msg.quoted.as_ref();
    let has_content = ctx.msg.has_media || quoted.is_some_and(|q| q.has_media || !q.body.trim().is_empty());
    if ctx.query.trim().is_empty() && !has_content {
        let cmd = &ctx.command;
        return ctx.reply(messages::format_usage(
            &ctx.prefix,
            &format!("{cmd} <pertanyaan> (bisa kirim/reply pesan, foto, atau file)"),
            &[
                &format!("{cmd} jelasin bedanya async sama sync"),
                &format!("{cmd} sonnet high review kode ini"),
                &format!("{cmd} new bahas resep nasi goreng"),
            ],
            &[
                "Balas jawaban Claude untuk lanjut ngobrol tanpa command.",
                "*Obrolan:* _new_ (tambah _-use_ biar langsung aktif), _reset_, _list_, _use <link>_, _rename <nama>_, _pin_, _unpin_, _del <link>_",
                "*Setelan:* _setcookie_, _setorg_, _models_, _setmodel_, _seteffort_, _setthinking on|off_",
                "Memakai akun claude.ai sendiri, jadi ikut batas pemakaian akun itu.",
            ],
            "Tanya Claude",
        ));
    }

    let query = ctx.query.trim();
    let word = query.split_whitespace().next().unwrap_or_default();
    let cookie = if word.eq_ignore_ascii_case("setcookie") { query[word.len()..].trim() } else { query };
    // A bare session key is a forgotten "setcookie", not a question.
    if !cookie.is_empty() && (cookie.len() < query.len() || word.starts_with("sk-ant-") || word.starts_with("sessionKey")) {
        return crate::login::take(ctx, || ctx.actions.set_claude_cookie(cookie));
    }
    if cookie.is_empty() && !query.is_empty() {
        return ctx.reply(messages::warn(&format!(
            "Isi cookie-nya: _{}{} setcookie <sessionKey>_\n> Cuma bisa di chat ke nomor sendiri. Pesannya langsung dihapus bot.",
            ctx.prefix, ctx.command
        )));
    }

    let _ = ctx.react("⏳");
    match ctx.actions.ask_claude(&ctx.query, quoted) {
        Ok(()) => {
            let _ = ctx.react("✅");
            Ok(())
        }
        Err(err) => {
            let _ = ctx.react("❌");
            let why = match err {
                BotError::PluginExec(why) => why,
                other => other.to_string(),
            };
            ctx.reply(messages::error(&why))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::owner::testing::{Recorder, context};
    use cel_plugin_api::Caller;
    use std::sync::Arc;

    /// What was saved, how often the message was deleted, and how many replies quoted it.
    fn run(is_self_chat: bool, query: &str) -> (Vec<String>, u32, usize) {
        let actions = Arc::new(Recorder::default());
        let mut ctx = context(&actions, Caller { is_self_chat, ..Default::default() });
        ctx.query = query.to_owned();
        handle_claude(&ctx).unwrap();
        let saved = actions.cookies.lock().unwrap().clone();
        (saved, *actions.deleted.lock().unwrap(), actions.replies.lock().unwrap().len())
    }

    #[test]
    fn a_cookie_is_deleted_and_saved_only_in_the_own_chat() {
        for query in ["setcookie sk-ant-1", "SetCookie\nsk-ant-1", "sk-ant-1"] {
            assert_eq!(run(true, query), (vec!["sk-ant-1".to_owned()], 1, 0), "{query}");
            assert_eq!(run(false, query), (Vec::new(), 1, 0), "{query}");
        }
        assert_eq!(run(true, "setcookie"), (Vec::new(), 0, 1));
        // A question stays one; the recorder cannot ask Claude, so it answers with an error.
        assert_eq!(run(true, "apa itu setcookie"), (Vec::new(), 0, 1));
    }
}
