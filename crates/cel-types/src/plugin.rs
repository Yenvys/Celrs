use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandCategory {
    Tools,
    Downloader,
    Sticker,
    Owner,
}

impl CommandCategory {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Tools => "Tools",
            Self::Downloader => "Downloader",
            Self::Sticker => "Sticker",
            Self::Owner => "Owner",
        }
    }
}

impl fmt::Display for CommandCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CommandScope {
    #[default]
    Anywhere,
    GroupOnly,
    PrivateOnly,
}

#[derive(Debug, Clone, Copy)]
pub struct PluginMeta {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub category: CommandCategory,
    pub description: &'static str,
    pub usage: &'static str,
    pub scope: CommandScope,
    pub owner_only: bool,
    pub admin_only: bool,
}

impl PluginMeta {
    pub const fn simple(
        name: &'static str,
        aliases: &'static [&'static str],
        category: CommandCategory,
        description: &'static str,
    ) -> Self {
        Self {
            name,
            aliases,
            category,
            description,
            usage: "",
            scope: CommandScope::Anywhere,
            owner_only: false,
            admin_only: false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Caller {
    pub sender_jid: String,
    pub sender_num: String,
    pub chat_jid: String,
    pub push_name: String,
    pub is_from_me: bool,
    /// The chat is the bot account's own "message yourself" chat.
    pub is_self_chat: bool,
    pub is_owner: bool,
    pub is_group: bool,
    pub is_admin: bool,
    pub is_bot_admin: bool,
}

#[derive(Debug, Clone, Default)]
pub struct QuotedMessage {
    pub id: String,
    pub sender_jid: String,
    pub sender_num: String,
    pub body: String,
    pub is_view_once: bool,
    pub has_media: bool,
    pub is_album: bool,
}

#[derive(Debug, Clone, Default)]
pub struct IncomingMessage {
    pub id: String,
    pub caller: Caller,
    pub body: String,
    pub timestamp_secs: i64,
    pub has_media: bool,
    pub is_forwarded: bool,
    pub quoted: Option<QuotedMessage>,
    pub received_at: Option<std::time::Instant>,
}
