use crate::gate::authorize;
use crate::parser::parse_command_with_options;
use crate::security;
use cel_core::{BotConfig, messages, redact_log};
use cel_plugin_api::{
    BotActions, BotError, BotMode, DenyReason, IncomingMessage, PluginContext, all_plugins,
    execute_isolated, find_plugin,
};
use cel_store::RuntimeState;
use cel_types::SkipReason;
use std::sync::Arc;

#[derive(Debug)]
pub enum DispatchOutcome {
    Executed { command: String },
    Skipped(SkipReason),
    Denied(DenyReason),
    Failed(BotError),
}

pub fn dispatch(
    msg: IncomingMessage,
    cfg: &BotConfig,
    state: &RuntimeState,
    actions: Arc<dyn BotActions>,
) -> DispatchOutcome {
    let def_cfg = state.defense_config();
    if def_cfg.active
        && !msg.caller.is_owner
        && let Err(threat) = security::scan_text_with_limit(&msg.body, def_cfg.max_text_chars)
    {
        tracing::warn!(
            sender = %redact_log(&msg.caller.sender_num),
            threat = %threat,
            "pesan diblokir oleh anti-bug"
        );
        return DispatchOutcome::Skipped(SkipReason::BugDetected(threat));
    }

    let (prefixes, no_prefix) = state.effective_prefixes(&cfg.prefixes, cfg.no_prefix);
    let bare_sigil = msg.caller.is_self_chat && !msg.is_forwarded;
    let parsed = match parse_command_with_options(&msg.body, &prefixes, no_prefix, bare_sigil) {
        Ok(p) => p,
        Err(reason) => return DispatchOutcome::Skipped(reason),
    };

    let Some(entry) = find_plugin(&parsed.command) else {
        // Without prefix, bare words that aren't commands are normal chat — ignore silently.
        if !parsed.used_prefix {
            return DispatchOutcome::Skipped(SkipReason::NoMatchingPrefix);
        }
        let mode = state.mode();
        if cfg.typo_suggest
            && can_suggest_for_mode(&msg.caller, mode)
            && let Some(best) = suggest_command(&parsed.command, msg.caller.is_owner)
        {
            let _ = actions.reply_text(&messages::warn(&format!(
                "Perintah _{}{}_ tidak dikenal. Mungkin maksudmu: _{}{best}_?",
                parsed.prefix, parsed.command, parsed.prefix
            )));
        }
        return DispatchOutcome::Skipped(SkipReason::UnknownCommand);
    };

    let mode = state.mode();
    if let Err(reason) = authorize(&msg.caller, &entry.meta, mode) {
        let should_notify = reason.should_notify_user()
            && (parsed.used_prefix || !matches!(reason, DenyReason::OwnerOnly));
        if should_notify {
            let _ = actions.reply_text(&messages::warn(&reason.message()));
        }
        return DispatchOutcome::Denied(reason);
    }

    tracing::info!(
        command = %parsed.command,
        sender = %redact_log(&msg.caller.sender_num),
        group = msg.caller.is_group,
        "mengeksekusi command"
    );

    let ctx = PluginContext {
        msg,
        prefix: parsed.prefix,
        command: parsed.command.clone(),
        args: parsed.args,
        query: parsed.query,
        plugins: all_plugins().into_iter().map(|e| e.meta).collect(),
        actions: Arc::clone(&actions),
    };

    match execute_isolated(entry, &ctx) {
        Ok(()) => DispatchOutcome::Executed {
            command: parsed.command,
        },
        Err(err) => {
            tracing::error!(plugin = entry.meta.name, error = %err, "eksekusi plugin gagal");
            let _ = actions.reply_text(&messages::error(&err.to_string()));
            DispatchOutcome::Failed(err)
        }
    }
}

fn can_suggest_for_mode(caller: &cel_types::Caller, mode: BotMode) -> bool {
    if caller.is_owner {
        return true;
    }
    match mode {
        BotMode::SelfOnly => false,
        BotMode::Public => true,
        BotMode::GroupOnly => caller.is_group,
        BotMode::PrivateOnly => !caller.is_group,
    }
}

fn suggest_command(input: &str, is_owner: bool) -> Option<&'static str> {
    if input.len() < 2 || input.len() > 24 {
        return None;
    }
    let mut best: Option<(&'static str, usize)> = None;
    for entry in all_plugins() {
        if entry.meta.owner_only && !is_owner {
            continue;
        }
        for candidate in std::iter::once(&entry.meta.name).chain(entry.meta.aliases.iter()) {
            let d = levenshtein(input, candidate);
            let max_dist = if candidate.len() <= 4 { 1 } else { 2 };
            if d <= max_dist && best.is_none_or(|(_, bd)| d < bd) {
                best = Some((entry.meta.name, d));
            }
        }
    }
    best.map(|(name, _)| name)
}

fn levenshtein(a: &str, b: &str) -> usize {
    let b_bytes = b.as_bytes();
    let mut prev: Vec<usize> = (0..=b_bytes.len()).collect();
    let mut cur = vec![0usize; b_bytes.len() + 1];
    for (i, ca) in a.bytes().enumerate() {
        cur[0] = i + 1;
        for (j, &cb) in b_bytes.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b_bytes.len()]
}

#[cfg(test)]
mod tests {
    use super::levenshtein;

    #[test]
    fn levenshtein_measures_small_typos() {
        assert_eq!(levenshtein("pimg", "ping"), 1);
        assert_eq!(levenshtein("mnu", "menu"), 1);
        assert_eq!(levenshtein("restrat", "restart"), 2);
    }
}
