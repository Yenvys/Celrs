use crate::context::PluginContext;
use crate::registry::PluginEntry;
use cel_types::{BotError, BotResult};
use std::panic::{AssertUnwindSafe, catch_unwind};

/// Runs a plugin handler behind `catch_unwind` so a bug/panic inside a single
/// command never crashes the bot process.
pub fn execute_isolated(entry: &PluginEntry, ctx: &PluginContext) -> BotResult<()> {
    let res = catch_unwind(AssertUnwindSafe(|| (entry.handler)(ctx)));
    match res {
        Ok(inner) => inner,
        Err(payload) => {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_owned()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "unknown panic payload".to_owned()
            };
            Err(BotError::PluginPanic {
                plugin: entry.meta.name,
                message: msg,
            })
        }
    }
}
