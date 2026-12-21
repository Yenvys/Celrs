use cel_core::messages;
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
    aliases = ["defender", "def", "defense", "skip"],
    category = "owner",
    description = "Atur sistem pertahanan anti-bug/virtex/flood dan whitelist status",
    usage = "[on|off|set <opsi> <on|off>|maxchars <n>|skip <add|del> <tipe>|reset]",
    owner_only = true
)]
fn handle_defender(ctx: &PluginContext) -> BotResult<()> {
    let status = ctx.actions.defense_status();
    let mut cfg = status.config.clone();

    let first = ctx.args.first().map(|s| s.to_ascii_lowercase());
    let arg1 = ctx.args.get(1).map(String::as_str);
    let arg2 = ctx.args.get(2).map(String::as_str);

    // Shortcut when invoked directly via `.skip ...`
    if ctx.command == "skip" {
        return handle_skip(ctx, &mut cfg, first.as_deref(), arg1);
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
        Some("maxchars") | Some("max") => {
            let Some(val) = arg1.and_then(|s| s.parse::<usize>().ok()) else {
                return ctx.reply(messages::warn(&format!(
                    "Contoh: `{}{} maxchars 60000` (rentang 5000..250000)",
                    ctx.prefix, ctx.command
                )));
            };
            if !(5_000..=250_000).contains(&val) {
                return ctx.reply(messages::warn("Nilai `maxchars` harus antara `5000` dan `250000`."));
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
                    "Pakai: `{}{} set <block|delete|kick|notif|flood> <on|off>`",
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
                        "Opsi tidak dikenal. Pilih: `block`, `delete`, `kick`, `notif`, atau `flood`.",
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
                    "\n> *Serangan Diblokir:* {} (terakhir: `{}` oleh `{}`)",
                    status.blocked_count, status.last_reason, status.last_sender
                )
            } else {
                "\n> *Serangan Diblokir:* 0".to_owned()
            };

            ctx.reply(format!(
                "♯ *DEFENDER — Anti-Bug & Virtex*\n\
                 > *Status:* *{}*{stats_line}\n\n\
                 ♯ *Pengaturan Tindakan*\n\
                 > *Block Pengirim:* `{}` | *Hapus Pesan:* `{}`\n\
                 > *Kick Grup:* `{}` | *Notif Owner:* `{}`\n\
                 > *Anti-Flood:* `{}` | *Max Teks:* `{}`\n\
                 > *Whitelist Status:* `{}` tipe\n\n\
                 ♯ *Perintah Atur*\n\
                 > • `{}{} on` / `off`\n\
                 > • `{}{} set <block|delete|kick|notif|flood> <on|off>`\n\
                 > • `{}{} maxchars <5000..250000>`\n\
                 > • `{}{} skip` (kelola tipe status diizinkan)\n\
                 > • `{}{} reset`",
                flag(cfg.active),
                flag(cfg.auto_block),
                flag(cfg.auto_delete),
                flag(cfg.auto_kick),
                flag(cfg.notify_owner),
                flag(cfg.anti_flood),
                cfg.max_text_chars,
                cfg.allow_status.len(),
                ctx.prefix,
                ctx.command,
                ctx.prefix,
                ctx.command,
                ctx.prefix,
                ctx.command,
                ctx.prefix,
                ctx.command,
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
                    "Pakai: `{}skip add <tipe>` (contoh: `audioMessage`)",
                    ctx.prefix
                )));
            };
            if !cfg.allow_status.iter().any(|t| t == ty) {
                cfg.allow_status.push(ty.to_owned());
                ctx.actions.set_defense_config(cfg.clone())?;
            }
            ctx.reply(messages::ok(&format!(
                "Tipe status `{ty}` ditambahkan ke whitelist."
            )))
        }
        Some("del") | Some("delete") | Some("remove") | Some("-") => {
            let Some(ty) = target.filter(|s| !s.is_empty()) else {
                return ctx.reply(messages::warn(&format!(
                    "Pakai: `{}skip del <tipe>`",
                    ctx.prefix
                )));
            };
            cfg.allow_status.retain(|t| t != ty);
            ctx.actions.set_defense_config(cfg.clone())?;
            ctx.reply(messages::ok(&format!(
                "Tipe status `{ty}` dihapus dari whitelist."
            )))
        }
        _ => {
            let list = if cfg.allow_status.is_empty() {
                "> _(kosong)_".to_owned()
            } else {
                cfg.allow_status
                    .iter()
                    .map(|t| format!("> • `{t}`"))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            ctx.reply(format!(
                "♯ *WHITELIST TIPE STATUS*\n{list}\n\n\
                 > • `{}skip add <tipe>`\n\
                 > • `{}skip del <tipe>`",
                ctx.prefix, ctx.prefix
            ))
        }
    }
}
