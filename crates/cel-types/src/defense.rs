//! Configurable anti-bug / anti-virtex defender types.

use serde::{Deserialize, Serialize};

pub const DEFAULT_MAX_TEXT_CHARS: usize = 60_000;

pub fn default_allow_status() -> Vec<String> {
    [
        "extendedTextMessage",
        "videoMessage",
        "imageMessage",
        "audioMessage",
        "protocolMessage",
        "senderKeyDistributionMessage",
        "associatedChildMessage",
        "reactionMessage",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

fn default_true() -> bool {
    true
}

fn default_max_chars() -> usize {
    DEFAULT_MAX_TEXT_CHARS
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefenseConfig {
    #[serde(default = "default_true")]
    pub active: bool,
    #[serde(default = "default_true")]
    pub auto_block: bool,
    #[serde(default = "default_true")]
    pub auto_delete: bool,
    #[serde(default = "default_true")]
    pub auto_kick: bool,
    #[serde(default = "default_true")]
    pub notify_owner: bool,
    #[serde(default = "default_true")]
    pub anti_flood: bool,
    #[serde(default = "default_max_chars")]
    pub max_text_chars: usize,
    #[serde(default = "default_allow_status")]
    pub allow_status: Vec<String>,
    #[serde(default)]
    pub whitelist: Vec<String>,
}

impl Default for DefenseConfig {
    fn default() -> Self {
        Self {
            active: true,
            auto_block: true,
            auto_delete: true,
            auto_kick: true,
            notify_owner: true,
            anti_flood: true,
            max_text_chars: DEFAULT_MAX_TEXT_CHARS,
            allow_status: default_allow_status(),
            whitelist: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DefenseStatus {
    pub config: DefenseConfig,
    pub blocked_count: u64,
    pub last_reason: String,
    pub last_sender: String,
}
