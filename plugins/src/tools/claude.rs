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
