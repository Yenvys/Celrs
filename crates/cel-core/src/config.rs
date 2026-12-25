use cel_types::{BotError, BotMode, BotResult};
use std::collections::HashSet;
use std::env;
use std::path::PathBuf;
use std::str::FromStr;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginMethod {
    Pairing {
        phone_number: String,
        custom_code: Option<String>,
    },
    Qr,
}

#[derive(Debug, Clone)]
pub struct BotConfig {
    pub bot_name: String,
    pub owners: HashSet<String>,
    pub prefixes: Vec<String>,
    pub default_mode: BotMode,
    pub no_prefix: bool,
    pub typo_suggest: bool,
    pub anti_call: bool,
    pub auto_read: bool,
    pub login: LoginMethod,
    pub data_dir: PathBuf,
    pub wa_db_path: PathBuf,
    pub state_path: PathBuf,
}

pub fn normalize_digits(raw: &str) -> String {
    raw.split('@')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .chars()
        .filter(char::is_ascii_digit)
        .collect()
}

pub fn normalize_phone_digits(raw: &str) -> String {
    let digits = normalize_digits(raw);
    if digits.starts_with("08") && digits.len() >= 9 {
        format!("62{}", &digits[1..])
    } else {
        digits
    }
}

impl BotConfig {
    pub fn load() -> BotResult<Self> {
        // dotenvy stops at the first bad line, so every setting after it would silently be missing.
        match dotenvy::dotenv() {
            Err(dotenvy::Error::LineParse(..)) => {
                let items = dotenvy::dotenv_iter().into_iter().flatten();
                return Err(BotError::Config(describe_bad_env_line(items)));
            }
            Err(err) if !err.not_found() => {
                return Err(BotError::Config(format!(".env tidak bisa dibaca: {err}")));
            }
            _ => {}
        }

        let bot_name = env_or("BOT_NAME", "CelRust");
        let owners = env::var("OWNER_NUMBERS")
            .unwrap_or_default()
            .split(',')
            .map(normalize_phone_digits)
            .filter(|s| !s.is_empty())
            .collect();

        let env_prefixes = env::var("PREFIXES").ok();
        let (prefixes, force_no_prefix) = parse_prefixes_env(env_prefixes.as_deref());

        let default_mode = match env::var("BOT_MODE") {
            Ok(v) if !v.trim().is_empty() => BotMode::from_str(&v).map_err(BotError::Config)?,
            _ => BotMode::SelfOnly,
        };

        let no_prefix = force_no_prefix || env_bool("NO_PREFIX", false);
        let typo_suggest = env_bool("TYPO_SUGGEST", true);
        let anti_call = env_bool("ANTICALL", true);
        let auto_read = env_bool("AUTOREAD", false);

        let login_method = env_or("LOGIN_METHOD", "qr").to_ascii_lowercase();
        let login = match login_method.as_str() {
            "pairing" | "pair" | "code" => {
                let phone_number =
                    normalize_phone_digits(&env::var("PAIRING_NUMBER").unwrap_or_default());
                if phone_number.is_empty() {
                    return Err(BotError::Config(
                        "PAIRING_NUMBER wajib diisi saat LOGIN_METHOD=pairing".to_owned(),
                    ));
                }
                let custom_code = env::var("PAIRING_CODE")
                    .ok()
                    .map(|s| s.trim().to_ascii_uppercase())
                    .filter(|s| !s.is_empty());
                LoginMethod::Pairing {
                    phone_number,
                    custom_code,
                }
            }
            _ => LoginMethod::Qr,
        };

        let data_dir = PathBuf::from(env_or("DATA_DIR", "./data"));
        let wa_db_path = PathBuf::from(env::var("WA_DB_PATH").unwrap_or_else(|_| {
            data_dir.join("wa.db").to_string_lossy().into_owned()
        }));
        let state_path = PathBuf::from(env::var("STATE_PATH").unwrap_or_else(|_| {
            data_dir.join("state.json").to_string_lossy().into_owned()
        }));

        Ok(Self {
            bot_name,
            owners,
            prefixes,
            default_mode,
            no_prefix,
            typo_suggest,
            anti_call,
            auto_read,
            login,
            data_dir,
            wa_db_path,
            state_path,
        })
    }
}

/// Points at the bad line by the last good key: dotenvy's own message quotes the secret value.
fn describe_bad_env_line(
    items: impl Iterator<Item = dotenvy::Result<(String, String)>>,
) -> String {
    let place = items
        .map_while(Result::ok)
        .last()
        .map_or("pertama".to_owned(), |(key, _)| format!("setelah {key}"));
    format!(
        "baris {place} di .env salah format. Nilai yang berisi spasi atau ; harus diapit tanda kutip tunggal: NAMA='...'"
    )
}

fn env_or(key: &str, default: &str) -> String {
    env::var(key)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default.to_owned())
}

fn parse_prefixes_env(raw: Option<&str>) -> (Vec<String>, bool) {
    let Some(val) = raw else {
        return (vec![".".to_owned(), "/".to_owned()], false);
    };
    let trimmed = val.trim();
    if trimmed.is_empty()
        || matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "none" | "off" | "null" | "noprefix" | "no-prefix" | "tanpa" | "-"
        )
    {
        return (Vec::new(), true);
    }
    let list: Vec<String> = trimmed.split_whitespace().map(str::to_owned).collect();
    if list.is_empty() {
        (Vec::new(), true)
    } else {
        (list, false)
    }
}

fn env_bool(key: &str, default: bool) -> bool {
    match env::var(key) {
        Ok(v) => match v.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => true,
            "0" | "false" | "no" | "off" => false,
            _ => default,
        },
        Err(_) => default,
    }
}

#[cfg(test)]
mod tests {
    use super::{describe_bad_env_line, normalize_phone_digits, parse_prefixes_env};

    #[test]
    fn example_env_file_has_no_bad_line() {
        let example = include_str!("../../../.env.example");
        for item in dotenvy::from_read_iter(example.as_bytes()) {
            item.unwrap();
        }
    }

    #[test]
    fn bad_env_line_is_located_without_showing_the_secret() {
        let env = "BOT_NAME=Cel\nTHREADS_COOKIE=ig_did=abc; sesi=SANGATRAHASIA\nX_CT0=lain\n";
        let text = describe_bad_env_line(dotenvy::from_read_iter(env.as_bytes()));
        assert!(text.contains("setelah BOT_NAME"), "{text}");
        assert!(!text.contains("RAHASIA") && !text.contains("ig_did"), "{text}");
    }

    #[test]
    fn normalizes_indonesian_leading_zero_to_62() {
        assert_eq!(normalize_phone_digits("0812-3456-7890"), "6281234567890");
        assert_eq!(
            normalize_phone_digits("+62 812 3456 7890@s.whatsapp.net"),
            "6281234567890"
        );
    }

    #[test]
    fn parses_none_and_custom_prefixes_cleanly() {
        assert_eq!(parse_prefixes_env(Some("none")), (Vec::<String>::new(), true));
        assert_eq!(parse_prefixes_env(Some("")), (Vec::<String>::new(), true));
        assert_eq!(
            parse_prefixes_env(Some(". !")),
            (vec![".".to_owned(), "!".to_owned()], false)
        );
        assert_eq!(
            parse_prefixes_env(None),
            (vec![".".to_owned(), "/".to_owned()], false)
        );
    }
}
