use cel_core::messages;
use cel_plugin_api::{BotResult, CommandCategory, PluginContext, cel_plugin};
use std::collections::BTreeMap;

fn matches_category(cat: CommandCategory, filter: &str) -> bool {
    let label = cat.label().to_ascii_lowercase();
    if label.contains(filter) {
        return true;
    }
    cat == CommandCategory::General && filter.contains("general")
}

#[cel_plugin(
    name = "menu",
    aliases = ["menu", "help"],
    category = "general",
    usage = "[kategori]",
    description = "Menampilkan daftar perintah bot (dukung filter kategori)"
)]
fn handle_menu(ctx: &PluginContext) -> BotResult<()> {
    let filter = ctx.query.trim().to_ascii_lowercase();
    let is_filtered = !filter.is_empty();
    let mut grouped: BTreeMap<CommandCategory, Vec<String>> = BTreeMap::new();
    let mut visible_count = 0usize;

    for meta in &ctx.plugins {
        if meta.owner_only && !ctx.msg.caller.is_owner {
            continue;
        }
        visible_count += 1;
        if is_filtered && !matches_category(meta.category, &filter) {
            continue;
        }
        let cmd_disp = if matches!(meta.name, ">" | "$" | "~") {
            meta.name.to_owned()
        } else {
            format!("{}{}", ctx.prefix, meta.name)
        };
        let line = if is_filtered {
            format!("> ◦ `{cmd_disp}` — {}", meta.description)
        } else {
            format!("> ◦ `{cmd_disp}`")
        };
        grouped.entry(meta.category).or_default().push(line);
    }

    if is_filtered && grouped.is_empty() {
        return ctx.reply(messages::warn(&format!(
            "Kategori `{}` tidak ditemukan.\nTersedia: `umum`, `downloader`, `media`, `sticker`, `search`{}",
            ctx.query.trim(),
            if ctx.msg.caller.is_owner { ", `owner`" } else { "" }
        )));
    }

    let caller_name = if ctx.msg.caller.push_name.is_empty() {
        &ctx.msg.caller.sender_num
    } else {
        &ctx.msg.caller.push_name
    };
    let runtime = super::format_uptime(ctx.actions.uptime_secs());
    let (prefixes, _) = ctx.actions.prefix_config();
    let prefix_disp = if !ctx.prefix.is_empty() {
        ctx.prefix.clone()
    } else if prefixes.is_empty() {
        "none".to_owned()
    } else {
        prefixes.join(" ")
    };

    let mut sections = vec![
        format!(
            "♯ *{} Menu*\n\
             > Hii {caller_name} 👋, I'm {}.",
            ctx.actions.bot_name(),
            ctx.actions.bot_name(),
        ),
        format!(
            "♯ *Information*\n\
             > *Mode:* `{}`\n\
             > *Prefix:* `{prefix_disp}`\n\
             > *Total:* {visible_count} Commands\n\
             > *Runtime:* {runtime}",
            ctx.actions.current_mode(),
        ),
        format!(
            "_Ketik `{}{} <kategori>` untuk filter, atau `{}info <cmd>` untuk detail._",
            ctx.prefix, ctx.command, ctx.prefix
        ),
    ];

    for (cat, lines) in grouped {
        sections.push(format!(
            "♯ *{} ({})*\n{}",
            cat.label().to_ascii_uppercase(),
            lines.len(),
            lines.join("\n")
        ));
    }

    ctx.reply(sections.join("\n\n"))
}
