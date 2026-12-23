use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

fn format_active_prefixes(prefixes: &[String], no_prefix: bool) -> String {
    if prefixes.is_empty() {
        return "_none_ (tanpa prefix)".to_owned();
    }
    let joined = prefixes.join(" ");
    if no_prefix {
        format!("_{joined}_ + tanpa prefix")
    } else {
        format!("_{joined}_")
    }
}

#[cel_plugin(
    name = "prefix",
    aliases = ["prefix", "setprefix"],
    category = "owner",
    usage = "[none|both <. !>|<. !>|reset]",
    description = "Atur prefix perintah bot atau aktifkan mode tanpa prefix (none)",
    owner_only = true
)]
fn handle_prefix(ctx: &PluginContext) -> BotResult<()> {
    let raw = ctx.query.trim();
    if raw.is_empty() {
        let (prefixes, no_prefix) = ctx.actions.prefix_config();
        let active = format_active_prefixes(&prefixes, no_prefix);
        return ctx.reply(messages::format_usage(
            &ctx.prefix,
            &format!("{} <none|simbol|both|reset>", ctx.command),
            &[
                &format!("{} none (tanpa prefix sama sekali)", ctx.command),
                &format!("{} . ! (hanya pakai prefix . dan !)", ctx.command),
                &format!("{} both . ! (boleh pakai . / ! atau tanpa prefix)", ctx.command),
                &format!("{} reset (kembali ke .env)", ctx.command),
            ],
            &[&format!("Prefix aktif sekarang: {active}")],
            "Pengaturan Prefix Bot",
        ));
    }

    let tokens: Vec<String> = raw.split_whitespace().map(str::to_owned).collect();
    let head = tokens[0].to_ascii_lowercase();

    match head.as_str() {
        "none" | "off" | "null" | "noprefix" | "no-prefix" | "tanpa" | "-" => {
            ctx.actions.set_prefix_config(Some(Vec::new()), Some(true))?;
            let _ = ctx.react("✅");
            ctx.reply(messages::ok(
                "Prefix diubah ke _none_ — kirim command langsung tanpa prefix (misal _menu_, _ping_, _s_).",
            ))
        }
        "reset" | "default" => {
            ctx.actions.set_prefix_config(None, None)?;
            let _ = ctx.react("✅");
            let (prefixes, no_prefix) = ctx.actions.prefix_config();
            ctx.reply(messages::ok(&format!(
                "Prefix dikembalikan ke _.env_: {}",
                format_active_prefixes(&prefixes, no_prefix)
            )))
        }
        "both" | "all" => {
            let list: Vec<String> = if tokens.len() > 1 {
                tokens[1..].to_vec()
            } else {
                let (cur, _) = ctx.actions.prefix_config();
                if cur.is_empty() {
                    vec![".".to_owned(), "/".to_owned()]
                } else {
                    cur
                }
            };
            ctx.actions.set_prefix_config(Some(list.clone()), Some(true))?;
            let _ = ctx.react("✅");
            ctx.reply(messages::ok(&format!(
                "Prefix aktif: {} (pakai prefix maupun tanpa prefix keduanya aktif).",
                format_active_prefixes(&list, true)
            )))
        }
        _ => {
            ctx.actions.set_prefix_config(Some(tokens.clone()), Some(false))?;
            let _ = ctx.react("✅");
            ctx.reply(messages::ok(&format!(
                "Prefix diubah ke {}",
                format_active_prefixes(&tokens, false)
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::format_active_prefixes;

    #[test]
    fn formats_none_and_symbol_prefixes() {
        assert_eq!(format_active_prefixes(&[], true), "_none_ (tanpa prefix)");
        assert_eq!(format_active_prefixes(&[".".to_owned()], false), "_._");
        assert_eq!(
            format_active_prefixes(&[".".to_owned(), "!".to_owned()], true),
            "_. !_ + tanpa prefix"
        );
    }
}
