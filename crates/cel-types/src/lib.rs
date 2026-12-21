//! Shared domain definitions: errors, bot modes, permission reasons, and plugin metadata.

pub mod defense;
pub mod downloader;
pub mod error;
pub mod mode;
pub mod plugin;
pub mod reason;
pub mod search;

pub use defense::{DefenseConfig, DefenseStatus};
pub use downloader::{DownloadPlatform, DownloadTarget, YoutubeFormat};
pub use search::SearchResultItem;

pub use error::{BotError, BotResult};
pub use mode::BotMode;
pub use plugin::{Caller, CommandCategory, CommandScope, IncomingMessage, PluginMeta, QuotedMessage};
pub use reason::{DenyReason, LogoutReason, SecurityThreat, ShutdownReason, SkipReason};
