use crate::context::PluginContext;
use cel_types::{BotResult, PluginMeta};

pub type PluginHandler = fn(&PluginContext) -> BotResult<()>;

#[derive(Clone, Copy)]
pub struct PluginEntry {
    pub meta: PluginMeta,
    pub handler: PluginHandler,
}

#[linkme::distributed_slice]
pub static PLUGIN_REGISTRY: [PluginEntry] = [..];

pub fn all_plugins() -> Vec<&'static PluginEntry> {
    let mut entries: Vec<&'static PluginEntry> = PLUGIN_REGISTRY.iter().collect();
    entries.sort_by_key(|e| (e.meta.category, e.meta.name));
    entries
}

pub fn find_plugin(command: &str) -> Option<&'static PluginEntry> {
    let needle = command.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return None;
    }
    PLUGIN_REGISTRY
        .iter()
        .find(|entry| entry.meta.aliases.iter().any(|a| *a == needle))
}
