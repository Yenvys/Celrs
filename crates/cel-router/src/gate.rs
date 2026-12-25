use cel_types::{BotMode, Caller, CommandScope, DenyReason, PluginMeta};

/// Pure authorization gate: rule order is deterministic and always produces an
/// explicit [`DenyReason`] explaining why access was refused.
pub fn authorize(
    caller: &Caller,
    meta: &PluginMeta,
    mode: BotMode,
) -> Result<(), DenyReason> {
    if !caller.is_owner {
        match mode {
            BotMode::SelfOnly => return Err(DenyReason::ModeRestricted(mode)),
            BotMode::GroupOnly if !caller.is_group => return Err(DenyReason::ModeRestricted(mode)),
            BotMode::PrivateOnly if caller.is_group => return Err(DenyReason::ModeRestricted(mode)),
            BotMode::Public | BotMode::GroupOnly | BotMode::PrivateOnly => {}
        }
    }

    if meta.owner_only && !caller.is_owner {
        return Err(DenyReason::OwnerOnly);
    }

    match meta.scope {
        CommandScope::GroupOnly if !caller.is_group => return Err(DenyReason::GroupOnly),
        CommandScope::PrivateOnly if caller.is_group => return Err(DenyReason::PrivateOnly),
        _ => {}
    }

    if meta.admin_only && !caller.is_owner && !caller.is_admin {
        return Err(DenyReason::GroupAdminOnly);
    }

    Ok(())
}
