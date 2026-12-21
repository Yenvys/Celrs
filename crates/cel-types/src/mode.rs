use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotMode {
    #[default]
    SelfOnly,
    Public,
    GroupOnly,
    PrivateOnly,
}

impl BotMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SelfOnly => "self",
            Self::Public => "public",
            Self::GroupOnly => "group",
            Self::PrivateOnly => "private",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::SelfOnly => "Hanya merespons perintah Owner / diri sendiri.",
            Self::Public => "Merespons semua pesan di chat pribadi maupun grup.",
            Self::GroupOnly => "Hanya merespons perintah di dalam grup.",
            Self::PrivateOnly => "Hanya merespons perintah di chat pribadi.",
        }
    }
}

impl fmt::Display for BotMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BotMode {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "self" | "selfonly" | "self_only" => Ok(Self::SelfOnly),
            "public" | "pub" => Ok(Self::Public),
            "group" | "gc" | "grup" => Ok(Self::GroupOnly),
            "private" | "pc" | "pv" => Ok(Self::PrivateOnly),
            other => Err(format!("mode tidak dikenal: '{other}' (gunakan: self, public, group, private)")),
        }
    }
}
