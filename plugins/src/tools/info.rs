use cel_core::{collect_stats, format_bytes, messages};
use cel_plugin_api::{BotResult, CommandScope, PluginContext, cel_plugin};

fn on_off(flag: bool) -> &'static str {
    if flag { "ON" } else { "OFF" }
}

#[cel_plugin(
    name = "info",
    aliases = ["info", "i", "botinfo"],
    category = "tools",
    description = "Statistik sistem, memori, CPU, runtime bot, dan info command",
    usage = "[command]"
)]
fn handle_info(ctx: &PluginContext) -> BotResult<()> {
    let needle = ctx.query.trim().trim_start_matches(&ctx.prefix).to_ascii_lowercase();
    if !needle.is_empty() {
        let found = ctx.plugins.iter().find(|meta| {
            (!meta.owner_only || ctx.msg.caller.is_owner)
                && (meta.name == needle || meta.aliases.contains(&needle.as_str()))
        });
        let Some(meta) = found else {
            return ctx.reply(messages::warn(&format!("Command _{needle}_ tidak ditemukan.")));
        };

        let scope = match meta.scope {
            CommandScope::Anywhere => "Semua chat",
            CommandScope::GroupOnly => "Khusus grup",
            CommandScope::PrivateOnly => "Khusus chat pribadi",
        };
        let mut flags = Vec::new();
        if meta.owner_only {
            flags.push("Owner");
        }
        if meta.admin_only {
            flags.push("Admin grup");
        }
        if meta.bot_admin_only {
            flags.push("Bot admin");
        }
        let access = if flags.is_empty() {
            "Umum".to_owned()
        } else {
            flags.join(", ")
        };
        let cmd_prefix = if matches!(meta.name, ">" | "$" | "~") {
            ""
        } else {
            ctx.prefix.as_str()
        };
        let usage = if meta.usage.is_empty() {
            format!("{cmd_prefix}{}", meta.name)
        } else {
            format!("{cmd_prefix}{} {}", meta.name, meta.usage)
        };

        return ctx.reply(format!(
            "♯ *INFO COMMAND — _{cmd_prefix}{}_*\n\
             > *Kategori:* {}\n\
             > *Alias:* {}\n\
             > *Pakai:* _{}_\n\
             > *Scope:* {} | *Akses:* {}\n\
             > *Deskripsi:* {}",
            meta.name,
            meta.category.label(),
            meta.aliases.join(", "),
            usage,
            scope,
            access,
            meta.description
        ));
    }

    let stats = collect_stats();
    let rt = ctx.actions.runtime_snapshot();
    let caller = &ctx.msg.caller;

    let bot_ram = stats
        .proc_rss_kb
        .map(|kb| format_bytes(kb * 1024))
        .unwrap_or_else(|| "-".to_owned());

    let host_ram = match (stats.mem_total_kb, stats.mem_avail_kb) {
        (Some(total), Some(avail)) if total > 0 => {
            let used = total.saturating_sub(avail);
            let pct = (used as f64 / total as f64) * 100.0;
            format!(
                "{} / {} ({pct:.0}%)",
                format_bytes(used * 1024),
                format_bytes(total * 1024)
            )
        }
        _ => "-".to_owned(),
    };

    let cpu_info = match (&stats.cpu_model, stats.load_avg) {
        (Some(model), Some([l1, l5, l15])) => {
            format!("{} core ({model}) | Load: {l1:.2}, {l5:.2}, {l15:.2}", stats.cpu_cores)
        }
        (Some(model), None) => format!("{} core ({model})", stats.cpu_cores),
        (None, Some([l1, l5, l15])) => {
            format!("{} core | Load: {l1:.2}, {l5:.2}, {l15:.2}", stats.cpu_cores)
        }
        (None, None) => format!("{} core", stats.cpu_cores),
    };

    let db_size = rt
        .wa_db_bytes
        .map(format_bytes)
        .unwrap_or_else(|| "-".to_owned());

    let role = if caller.is_owner {
        "Owner"
    } else if caller.is_admin {
        "Admin Grup"
    } else {
        "Pengguna"
    };
    let chat_info = if caller.is_group {
        format!(
            "Grup (Bot Admin: {})",
            if caller.is_bot_admin { "Ya" } else { "Tidak" }
        )
    } else {
        "Chat Pribadi".to_owned()
    };

    let (prefixes, _) = ctx.actions.prefix_config();
    let prefix_disp = if !ctx.prefix.is_empty() {
        ctx.prefix.clone()
    } else if prefixes.is_empty() {
        "none".to_owned()
    } else {
        prefixes.join(" ")
    };

    let caller_disp = if caller.push_name.is_empty() {
        format!("_{}_ ({role})", caller.sender_num)
    } else {
        format!("{} · _{}_ ({role})", caller.push_name, caller.sender_num)
    };
    let visible_cmds = ctx
        .plugins
        .iter()
        .filter(|m| !m.owner_only || caller.is_owner)
        .count();
    let rfr_state = on_off(ctx.actions.claude_watch_enabled());
    let rfr_threads = ctx.actions.claude_watch_threads_status();
    let rfr_x = ctx.actions.claude_watch_x_status();

    ctx.reply(format!(
        "♯ *INFO BOT — {}*\n\
         > *Versi:* v{} | *Platform:* {}/{}\n\
         > *Mode:* _{}_ | *Prefix:* _{}_ | *Lang:* _{}_\n\
         > *Runtime:* {} | *Total:* {visible_cmds} Commands\n\n\
         ♯ *Sistem & Memori*\n\
         > *RAM Bot:* {}\n\
         > *RAM Host:* {}\n\
         > *CPU:* {}\n\
         > *Sesi DB:* {}\n\n\
         ♯ *Konfigurasi Aktif*\n\
         > *AntiCall:* _{}_ | *AutoRead:* _{}_\n\
         > *TypoSuggest:* _{}_ | *NoPrefix:* _{}_\n\
         > *SpyRVO:* _{}_ | *Defender:* _{}_ ({} diblokir)\n\
         > *RFR Watcher:* _{rfr_state}_ | *Threads:* _{rfr_threads}_ | *X:* _{rfr_x}_\n\n\
         ♯ *Sesi Chat*\n\
         > *Pengirim:* {caller_disp}\n\
         > *Lokasi:* {}\n\
         > *Tip:* _{}{} <cmd>_ detail · _{}menu <kategori>_ filter",
        ctx.actions.bot_name(),
        env!("CARGO_PKG_VERSION"),
        stats.os,
        stats.arch,
        ctx.actions.current_mode(),
        prefix_disp,
        rt.lang,
        super::format_uptime(ctx.actions.uptime_secs()),
        bot_ram,
        host_ram,
        cpu_info,
        db_size,
        on_off(rt.anti_call),
        on_off(rt.auto_read),
        on_off(rt.typo_suggest),
        on_off(rt.no_prefix),
        on_off(rt.spyrvo_global),
        on_off(rt.defense_active),
        rt.defense_blocked,
        chat_info,
        ctx.prefix,
        ctx.command,
        ctx.prefix
    ))
}
