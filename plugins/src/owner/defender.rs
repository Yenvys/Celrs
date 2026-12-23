use cel_core::{messages, normalize_phone_digits};
use cel_plugin_api::{BotResult, DefenseConfig, PluginContext, cel_plugin};

fn flag(v: bool) -> &'static str {
    if v { "ON" } else { "OFF" }
}

fn parse_bool(raw: Option<&str>) -> Option<bool> {
    match raw?.to_ascii_lowercase().as_str() {
        "on" | "1" | "true" | "enable" => Some(true),
        "off" | "0" | "false" | "disable" => Some(false),
        _ => None,
    }
}

#[cel_plugin(
    name = "defender",
    aliases = ["defender", "def", "defense", "skip", "whitelist", "wl"],
    category = "owner",
    description = "Atur sistem pertahanan anti-bug/virtex/flood, whitelist nomor & tipe status",
    usage = "[on|off|set <opsi> <on|off>|maxchars <n>|whitelist <add|del|list|clear>|skip <add|del> <tipe>|reset]",
    owner_only = true
)]
fn handle_defender(ctx: &PluginContext) -> BotResult<()> {
    let status = ctx.actions.defense_status();
    let mut cfg = status.config.clone();

    let first = ctx.args.first().map(|s| s.to_ascii_lowercase());
    let arg1 = ctx.args.get(1).map(String::as_str);
    let arg2 = ctx.args.get(2).map(String::as_str);

    // Shortcuts when invoked directly via `.skip ...` or `.whitelist ...` / `.wl ...`
    if ctx.command == "skip" {
        return handle_skip(ctx, &mut cfg, first.as_deref(), arg1);
    }
    if matches!(ctx.command.as_str(), "whitelist" | "wl") {
        return handle_whitelist(ctx, &mut cfg, first.as_deref(), &ctx.args[1.min(ctx.args.len())..]);
    }

    match first.as_deref() {
        Some("on") | Some("enable") | Some("1") => {
            cfg.active = true;
            ctx.actions.set_defense_config(cfg)?;
            ctx.reply(messages::ok("Sistem *Defender* diaktifkan."))
        }
        Some("off") | Some("disable") | Some("0") => {
            cfg.active = false;
            ctx.actions.set_defense_config(cfg)?;
            ctx.reply(messages::ok("Sistem *Defender* dinonaktifkan."))
        }
        Some("reset") => {
            ctx.actions.set_defense_config(DefenseConfig::default())?;
            ctx.reply(messages::ok("Konfigurasi *Defender* dikembalikan ke default."))
        }
        Some("skip") => handle_skip(ctx, &mut cfg, arg1.map(|s| s.to_ascii_lowercase()).as_deref(), arg2),
        Some("whitelist") | Some("wl") => {
            let sub = arg1.map(|s| s.to_ascii_lowercase());
            let rest = &ctx.args[2.min(ctx.args.len())..];
            handle_whitelist(ctx, &mut cfg, sub.as_deref(), rest)
        }
        Some("maxchars") | Some("max") => {
            let Some(val) = arg1.and_then(|s| s.parse::<usize>().ok()) else {
                return ctx.reply(messages::warn(&format!(
                    "Contoh: _{}{} maxchars 60000_ (rentang 5000..250000)",
                    ctx.prefix, ctx.command
                )));
            };
            if !(5_000..=250_000).contains(&val) {
                return ctx.reply(messages::warn("Nilai _maxchars_ harus antara _5000_ dan _250000_."));
            }
            cfg.max_text_chars = val;
            ctx.actions.set_defense_config(cfg)?;
            ctx.reply(messages::ok(&format!(
                "Batas aman teks Defender diubah ke *{val} karakter*."
            )))
        }
        Some("set") => {
            let key = arg1.map(|s| s.to_ascii_lowercase());
            let next = parse_bool(arg2);
            let Some(val) = next else {
                return ctx.reply(messages::warn(&format!(
                    "Pakai: _{}{} set <block|delete|kick|notif|flood> <on|off>_",
                    ctx.prefix, ctx.command
                )));
            };
            let label = match key.as_deref() {
                Some("block") => {
                    cfg.auto_block = val;
                    "Auto Block"
                }
                Some("delete") | Some("del") => {
                    cfg.auto_delete = val;
                    "Auto Delete"
                }
                Some("kick") => {
                    cfg.auto_kick = val;
                    "Auto Kick"
                }
                Some("notif") | Some("notify") => {
                    cfg.notify_owner = val;
                    "Notif Owner"
                }
                Some("flood") | Some("spam") => {
                    cfg.anti_flood = val;
                    "Anti Flood"
                }
                _ => {
                    return ctx.reply(messages::warn(
                        "Opsi tidak dikenal. Pilih: _block_, _delete_, _kick_, _notif_, atau _flood_.",
                    ));
                }
            };
            ctx.actions.set_defense_config(cfg)?;
            ctx.reply(messages::ok(&format!(
                "*{label}* diubah menjadi *{}*.",
                flag(val)
            )))
        }
        _ => {
            let stats_line = if status.blocked_count > 0 {
                format!(
                    "\n> *Serangan Diblokir:* {} (terakhir: _{}_ oleh _{}_)",
                    status.blocked_count, status.last_reason, status.last_sender
                )
            } else {
                "\n> *Serangan Diblokir:* 0".to_owned()
            };

            ctx.reply(format!(
                "♯ *DEFENDER — Anti-Bug & Virtex*\n\
                 > *Status:* *{}*{stats_line}\n\n\
                 ♯ *Pengaturan Tindakan*\n\
                 > *Block Pengirim:* _{}_ | *Hapus Pesan:* _{}_\n\
                 > *Kick Grup:* _{}_ | *Notif Owner:* _{}_\n\
                 > *Anti-Flood:* _{}_ | *Max Teks:* _{}_\n\
                 > *Whitelist Nomor:* _{}_ nomor | *Whitelist Status:* _{}_ tipe\n\n\
                 ♯ *Perintah Atur*\n\
                 > • _{}{} on_ / _off_\n\
                 > • _{}{} set <block|delete|kick|notif|flood> <on|off>_\n\
                 > • _{}{} maxchars <5000..250000>_\n\
                 > • _{}whitelist <add|del|list|clear> [nomor/reply]_\n\
                 > • _{}skip <add|del> <tipe>_\n\
                 > • _{}{} reset_",
                flag(cfg.active),
                flag(cfg.auto_block),
                flag(cfg.auto_delete),
                flag(cfg.auto_kick),
                flag(cfg.notify_owner),
                flag(cfg.anti_flood),
                cfg.max_text_chars,
                cfg.whitelist.len(),
                cfg.allow_status.len(),
                ctx.prefix,
                ctx.command,
                ctx.prefix,
                ctx.command,
                ctx.prefix,
                ctx.command,
                ctx.prefix,
                ctx.prefix,
                ctx.prefix,
                ctx.command,
            ))
        }
    }
}

fn handle_skip(
    ctx: &PluginContext,
    cfg: &mut DefenseConfig,
    action: Option<&str>,
    target: Option<&str>,
) -> BotResult<()> {
    match action {
        Some("add") | Some("+") => {
            let Some(ty) = target.filter(|s| !s.is_empty()) else {
                return ctx.reply(messages::warn(&format!(
                    "Pakai: _{}skip add <tipe>_ (contoh: _audioMessage_)",
                    ctx.prefix
                )));
            };
            if !cfg.allow_status.iter().any(|t| t == ty) {
                cfg.allow_status.push(ty.to_owned());
                ctx.actions.set_defense_config(cfg.clone())?;
            }
            ctx.reply(messages::ok(&format!(
                "Tipe status _{ty}_ ditambahkan ke whitelist."
            )))
        }
        Some("del") | Some("delete") | Some("remove") | Some("-") => {
            let Some(ty) = target.filter(|s| !s.is_empty()) else {
                return ctx.reply(messages::warn(&format!(
                    "Pakai: _{}skip del <tipe>_",
                    ctx.prefix
                )));
            };
            cfg.allow_status.retain(|t| t != ty);
            ctx.actions.set_defense_config(cfg.clone())?;
            ctx.reply(messages::ok(&format!(
                "Tipe status _{ty}_ dihapus dari whitelist."
            )))
        }
        _ => {
            let list = if cfg.allow_status.is_empty() {
                "> _(kosong)_".to_owned()
            } else {
                cfg.allow_status
                    .iter()
                    .map(|t| format!("> • _{t}_"))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            ctx.reply(format!(
                "♯ *WHITELIST TIPE STATUS*\n{list}\n\n\
                 > • _{}skip add <tipe>_\n\
                 > • _{}skip del <tipe>_",
                ctx.prefix, ctx.prefix
            ))
        }
    }
}

fn collect_whitelist_numbers(ctx: &PluginContext, args: &[String]) -> Vec<String> {
    let mut nums = Vec::new();
    for raw in args {
        for part in raw.split(',') {
            let n = normalize_phone_digits(part);
            if n.len() >= 6 && !nums.contains(&n) {
                nums.push(n);
            }
        }
    }
    if nums.is_empty()
        && let Some(q) = &ctx.msg.quoted
    {
        let n = normalize_phone_digits(&q.sender_num);
        if n.len() >= 6 {
            nums.push(n);
        }
    }
    nums
}

fn handle_whitelist(
    ctx: &PluginContext,
    cfg: &mut DefenseConfig,
    action: Option<&str>,
    rest: &[String],
) -> BotResult<()> {
    match action {
        Some("add") | Some("+") => {
            let nums = collect_whitelist_numbers(ctx, rest);
            if nums.is_empty() {
                return ctx.reply(messages::warn(&format!(
                    "Masukkan nomor atau reply pesan target.\nContoh: _{}whitelist add 628123456789_ atau _{}wl add 08123456789_",
                    ctx.prefix, ctx.prefix
                )));
            }
            let mut added = Vec::new();
            for n in nums {
                if !cfg.whitelist.contains(&n) {
                    cfg.whitelist.push(n.clone());
                }
                added.push(format!("_{n}_"));
            }
            ctx.actions.set_defense_config(cfg.clone())?;
            let _ = ctx.react("✅");
            ctx.reply(messages::ok(&format!(
                "Nomor ditambahkan ke whitelist Defense: {}",
                added.join(", ")
            )))
        }
        Some("del") | Some("delete") | Some("rm") | Some("remove") | Some("-") => {
            let nums = collect_whitelist_numbers(ctx, rest);
            if nums.is_empty() {
                return ctx.reply(messages::warn(&format!(
                    "Masukkan nomor atau reply pesan target.\nContoh: _{}whitelist del 628123456789_",
                    ctx.prefix
                )));
            }
            cfg.whitelist.retain(|w| !nums.contains(w));
            ctx.actions.set_defense_config(cfg.clone())?;
            let _ = ctx.react("✅");
            ctx.reply(messages::ok(&format!(
                "Nomor dihapus dari whitelist Defense: {}",
                nums.iter().map(|n| format!("_{n}_")).collect::<Vec<_>>().join(", ")
            )))
        }
        Some("clear") | Some("reset") => {
            cfg.whitelist.clear();
            ctx.actions.set_defense_config(cfg.clone())?;
            let _ = ctx.react("✅");
            ctx.reply(messages::ok("Semua nomor whitelist Defense telah dikosongkan."))
        }
        _ => {
            // If user wrote `.wl 628123...` directly without `add`, treat as usage unless list requested
            let list = if cfg.whitelist.is_empty() {
                "> _(belum ada nomor di whitelist)_".to_owned()
            } else {
                cfg.whitelist
                    .iter()
                    .enumerate()
                    .map(|(i, n)| format!("> {}. _{n}_", i + 1))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            ctx.reply(format!(
                "♯ *WHITELIST NOMOR DEFENSE ({})*\n{list}\n\n\
                 > • _{}whitelist add <nomor|reply>_\n\
                 > • _{}whitelist del <nomor|reply>_\n\
                 > • _{}whitelist clear_",
                cfg.whitelist.len(),
                ctx.prefix,
                ctx.prefix,
                ctx.prefix
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_dedups_whitelist_numbers() {
        let ctx = PluginContext {
            msg: cel_plugin_api::IncomingMessage::default(),
            prefix: ".".to_owned(),
            command: "wl".to_owned(),
            args: Vec::new(),
            query: String::new(),
            plugins: Vec::new(),
            actions: std::sync::Arc::new(MockActions),
        };
        let got = collect_whitelist_numbers(
            &ctx,
            &["0812-3456-7890,@6281234567890".to_owned(), "+62899112233".to_owned()],
        );
        assert_eq!(got, vec!["6281234567890", "62899112233"]);
    }

    struct MockActions;
    impl cel_plugin_api::BotActions for MockActions {
        fn send_text(&self, _: &str, _: &str) -> BotResult<()> { Ok(()) }
        fn reply_text(&self, _: &str) -> BotResult<()> { Ok(()) }
        fn react(&self, _: &str) -> BotResult<()> { Ok(()) }
        fn bot_name(&self) -> &str { "Cel" }
        fn current_mode(&self) -> cel_plugin_api::BotMode { cel_plugin_api::BotMode::SelfOnly }
        fn set_mode(&self, _: cel_plugin_api::BotMode) -> BotResult<()> { Ok(()) }
        fn request_restart(&self) {}
        fn uptime_secs(&self) -> u64 { 0 }
    }
}
