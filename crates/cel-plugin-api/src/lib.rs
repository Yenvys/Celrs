pub mod context;
pub mod registry;
pub mod sandbox;

pub use cel_plugin_macros::cel_plugin;
pub use cel_types::{
    BotError, BotMode, BotResult, Caller, CommandCategory, CommandScope, DefenseConfig,
    DefenseStatus, DenyReason, DownloadPlatform, DownloadTarget, IncomingMessage, PluginMeta,
    QuotedMessage, SearchResultItem, YoutubeFormat,
};
pub use context::{BotActions, PluginContext, RuntimeSnapshot, SpyRvoStatus};
pub use linkme;
pub use registry::{PLUGIN_REGISTRY, PluginEntry, PluginHandler, all_plugins, find_plugin};
pub use sandbox::execute_isolated;
