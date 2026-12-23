use cel_core::messages;
use cel_plugin_api::{BotResult, CommandCategory, PluginContext, cel_plugin};
use std::collections::BTreeMap;

fn matches_category(cat: CommandCategory, filter: &str) -> bool {
    let label = cat.label().to_ascii_lowercase();
    if label.contains(filter) {
        return true;
    }
    cat == CommandCategory::Tools
        && (filter.contains("general") || filter.contains("umum") || filter.contains("media"))
}

#[cel_plugin(
    name = "menu",
    aliases = ["menu", "help"],
    category = "tools",
    usage = "[kategori]",
    description = "Menampilkan daftar perintah bot (dukung filter kategori)"
)]
fn handle_menu(ctx: &PluginContext) -> BotResult<()> {
    let filter = ctx.query.trim().to_ascii_lowercase();
    let is_filtered = !filter.is_empty();
    let mut grouped: BTreeMap<CommandCategory, Vec<String>> = BTreeMap::new();

    for meta in &ctx.plugins {
        if meta.owner_only && !ctx.msg.caller.is_owner {
            continue;
        }
        if is_filtered && !matches_category(meta.category, &filter) {
            continue;
        }
        let cmd_disp = if matches!(meta.name, ">" | "$" | "~") {
            meta.name.to_owned()
        } else {
            format!("{}{}", ctx.prefix, meta.name)
        };
        let entry = if is_filtered {
            format!("> ◦ {cmd_disp} — {}", meta.description)
        } else {
            cmd_disp
        };
        grouped.entry(meta.category).or_default().push(entry);
    }

    if is_filtered && grouped.is_empty() {
        return ctx.reply(messages::warn(&format!(
            "Kategori `{}` tidak ditemukan.\nTersedia: `tools`, `downloader`, `sticker`, `search`{}",
            ctx.query.trim(),
            if ctx.msg.caller.is_owner { ", `owner`" } else { "" }
        )));
    }

    let mut lines: Vec<String> = grouped
        .into_iter()
        .map(|(cat, items)| {
            let body = if is_filtered {
                items.join("\n")
            } else {
                format!("> {}", items.join(", "))
            };
            format!("♯ *{}*\n{body}", cat.label().to_ascii_uppercase())
        })
        .collect();
    if !is_filtered {
        lines.push("✦────────────────────✦".to_owned());
    }

    ctx.reply(lines.join(if is_filtered { "\n\n" } else { "\n" }))
}
