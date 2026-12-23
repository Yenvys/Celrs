//! Embedded zero-API internationalization (`id` / `en`) with safe fallback.

use std::collections::HashMap;
use std::str::FromStr;
use std::sync::OnceLock;

const ID_RAW: &str = include_str!("../locales/id.json");
const EN_RAW: &str = include_str!("../locales/en.json");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Lang {
    #[default]
    Id,
    En,
}

impl Lang {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Id => "id",
            Self::En => "en",
        }
    }
}

impl FromStr for Lang {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "id" | "ind" | "indonesia" => Ok(Self::Id),
            "en" | "eng" | "english" => Ok(Self::En),
            other => Err(format!("bahasa tidak dikenal: '{other}' (gunakan: id, en)")),
        }
    }
}

fn catalog(lang: Lang) -> &'static HashMap<String, String> {
    static ID_MAP: OnceLock<HashMap<String, String>> = OnceLock::new();
    static EN_MAP: OnceLock<HashMap<String, String>> = OnceLock::new();

    match lang {
        Lang::Id => ID_MAP.get_or_init(|| serde_json::from_str(ID_RAW).unwrap_or_default()),
        Lang::En => EN_MAP.get_or_init(|| serde_json::from_str(EN_RAW).unwrap_or_default()),
    }
}

pub fn tr(lang: Lang, key: &str) -> &str {
    catalog(lang)
        .get(key)
        .or_else(|| catalog(Lang::Id).get(key))
        .map(String::as_str)
        .unwrap_or("")
}

pub fn tr_fmt(lang: Lang, key: &str, vars: &[(&str, &str)]) -> String {
    let mut out = tr(lang, key).to_owned();
    for (k, v) in vars {
        out = out.replace(&format!("{{{k}}}"), v);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_id_and_en_keys() {
        assert!(tr(Lang::Id, "deny.owner_only").contains("Owner"));
        assert!(tr(Lang::En, "deny.owner_only").contains("Owner"));
        assert_eq!(
            tr_fmt(Lang::En, "deny.mode_restricted", &[("mode", "self")]),
            "Bot is currently in _self_ mode."
        );
    }
}
