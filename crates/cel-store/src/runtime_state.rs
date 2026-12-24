use cel_types::{BotMode, BotResult, DefenseConfig};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;
use std::time::Instant;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedState {
    pub mode: BotMode,
    #[serde(default)]
    pub disabled_plugins: HashSet<String>,
    #[serde(default)]
    pub spyrvo_global: bool,
    #[serde(default)]
    pub spyrvo_chats: HashSet<String>,
    #[serde(default)]
    pub spyrvo_target: Option<String>,
    #[serde(default)]
    pub defense: DefenseConfig,
    #[serde(default)]
    pub prefixes: Option<Vec<String>>,
    #[serde(default)]
    pub no_prefix: Option<bool>,
    #[serde(default)]
    pub vps_watch: bool,
    #[serde(default)]
    pub claude_watch: bool,
    #[serde(default)]
    pub claude_watch_target: Option<String>,
    #[serde(default)]
    pub claude_watch_seen: Vec<String>,
}

impl Default for PersistedState {
    fn default() -> Self {
        Self {
            mode: BotMode::SelfOnly,
            disabled_plugins: HashSet::new(),
            spyrvo_global: false,
            spyrvo_chats: HashSet::new(),
            spyrvo_target: None,
            defense: DefenseConfig::default(),
            prefixes: None,
            no_prefix: None,
            vps_watch: false,
            claude_watch: false,
            claude_watch_target: None,
            claude_watch_seen: Vec::new(),
        }
    }
}

pub struct RuntimeState {
    path: PathBuf,
    started_at: Instant,
    inner: RwLock<PersistedState>,
}

impl RuntimeState {
    pub fn load_or_init(path: impl Into<PathBuf>, default_mode: BotMode) -> BotResult<Self> {
        let path = path.into();
        let persisted = if path.exists() {
            let raw = fs::read_to_string(&path)?;
            serde_json::from_str::<PersistedState>(&raw).unwrap_or_else(|err| {
                tracing::warn!("state.json korup ({err}), reset ke default");
                PersistedState {
                    mode: default_mode,
                    ..Default::default()
                }
            })
        } else {
            let initial = PersistedState {
                mode: default_mode,
                ..Default::default()
            };
            save_atomic(&path, &initial)?;
            initial
        };

        Ok(Self {
            path,
            started_at: Instant::now(),
            inner: RwLock::new(persisted),
        })
    }

    pub fn mode(&self) -> BotMode {
        self.inner.read().map(|g| g.mode).unwrap_or_default()
    }

    fn update_and_save(&self, mutate: impl FnOnce(&mut PersistedState)) -> BotResult<()> {
        let snapshot = {
            let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
            mutate(&mut guard);
            guard.clone()
        };
        save_atomic(&self.path, &snapshot)
    }

    pub fn set_mode(&self, mode: BotMode) -> BotResult<()> {
        self.update_and_save(|s| s.mode = mode)
    }

    pub fn is_spyrvo_enabled(&self, _chat_jid: &str) -> bool {
        self.inner
            .read()
            .map(|g| g.spyrvo_global)
            .unwrap_or(false)
    }

    pub fn spyrvo_status(&self, chat_jid: &str) -> (bool, bool, Vec<String>) {
        let Ok(guard) = self.inner.read() else {
            return (false, false, Vec::new());
        };
        let mut list: Vec<String> = guard.spyrvo_chats.iter().cloned().collect();
        list.sort();
        (guard.spyrvo_chats.contains(chat_jid), guard.spyrvo_global, list)
    }

    pub fn set_spyrvo_chat(&self, chat_jid: &str, enabled: bool) -> BotResult<()> {
        self.update_and_save(|s| {
            if enabled {
                s.spyrvo_chats.insert(chat_jid.to_owned());
            } else {
                s.spyrvo_chats.remove(chat_jid);
            }
        })
    }

    pub fn set_spyrvo_global(&self, enabled: bool) -> BotResult<()> {
        self.update_and_save(|s| s.spyrvo_global = enabled)
    }

    pub fn spyrvo_target(&self) -> Option<String> {
        self.inner.read().ok().and_then(|g| g.spyrvo_target.clone())
    }

    pub fn set_spyrvo_target(&self, target: Option<String>) -> BotResult<()> {
        let normalized = target
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty());
        self.update_and_save(|s| s.spyrvo_target = normalized)
    }

    pub fn defense_config(&self) -> DefenseConfig {
        self.inner
            .read()
            .map(|g| g.defense.clone())
            .unwrap_or_default()
    }

    pub fn update_defense_config(&self, next: DefenseConfig) -> BotResult<()> {
        self.update_and_save(|s| s.defense = next)
    }

    pub fn effective_prefixes(
        &self,
        cfg_prefixes: &[String],
        cfg_no_prefix: bool,
    ) -> (Vec<String>, bool) {
        let Ok(g) = self.inner.read() else {
            return (cfg_prefixes.to_vec(), cfg_no_prefix);
        };
        (
            g.prefixes.clone().unwrap_or_else(|| cfg_prefixes.to_vec()),
            g.no_prefix.unwrap_or(cfg_no_prefix),
        )
    }

    pub fn set_prefix_config(
        &self,
        prefixes: Option<Vec<String>>,
        no_prefix: Option<bool>,
    ) -> BotResult<()> {
        self.update_and_save(|s| {
            s.prefixes = prefixes;
            s.no_prefix = no_prefix;
        })
    }

    pub fn vps_watch(&self) -> bool {
        self.inner.read().map(|g| g.vps_watch).unwrap_or(false)
    }

    pub fn set_vps_watch(&self, enabled: bool) -> BotResult<()> {
        self.update_and_save(|s| s.vps_watch = enabled)
    }

    pub fn claude_watch(&self) -> bool {
        self.inner.read().map(|g| g.claude_watch).unwrap_or(false)
    }

    pub fn set_claude_watch(&self, enabled: bool) -> BotResult<()> {
        self.update_and_save(|s| s.claude_watch = enabled)
    }

    pub fn claude_watch_target(&self) -> Option<String> {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.claude_watch_target.clone())
    }

    pub fn set_claude_watch_target(&self, target: Option<String>) -> BotResult<()> {
        let normalized = target
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty());
        self.update_and_save(|s| s.claude_watch_target = normalized)
    }

    pub fn claude_watch_seen_count(&self) -> usize {
        self.inner
            .read()
            .map(|g| g.claude_watch_seen.len())
            .unwrap_or(0)
    }

    /// Returns indices of referral URLs that are not yet recorded as seen (without mutating state).
    pub fn unseen_claude_referral_indices(&self, urls: &[String]) -> Vec<usize> {
        let Ok(guard) = self.inner.read() else {
            return Vec::new();
        };
        urls.iter()
            .enumerate()
            .filter(|(_, url)| !guard.claude_watch_seen.iter().any(|seen| seen == *url))
            .map(|(idx, _)| idx)
            .collect()
    }

    /// Marks delivered referral URLs as seen (capped to last 150) and persists atomically.
    pub fn mark_claude_referrals_seen(&self, urls: &[String]) -> BotResult<()> {
        let mut changed = false;
        let snapshot = {
            let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
            for url in urls {
                if !guard.claude_watch_seen.iter().any(|seen| seen == url) {
                    guard.claude_watch_seen.push(url.clone());
                    changed = true;
                }
            }
            if guard.claude_watch_seen.len() > 150 {
                let excess = guard.claude_watch_seen.len() - 150;
                guard.claude_watch_seen.drain(..excess);
            }
            changed.then(|| guard.clone())
        };
        if let Some(snap) = snapshot {
            save_atomic(&self.path, &snap)?;
        }
        Ok(())
    }

    pub fn is_plugin_disabled(&self, name: &str) -> bool {
        self.inner
            .read()
            .map(|g| g.disabled_plugins.contains(name))
            .unwrap_or(false)
    }

    pub fn uptime_secs(&self) -> u64 {
        self.started_at.elapsed().as_secs()
    }
}

fn save_atomic(path: &Path, state: &PersistedState) -> BotResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp.{}.{}", std::process::id(), seq));
    let json = serde_json::to_string_pretty(state)?;
    if let Err(err) = fs::write(&tmp, json) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persists_spyrvo_chat_and_global_flags() {
        let path = std::env::temp_dir().join(format!("cel-state-{}.json", std::process::id()));
        let _ = fs::remove_file(&path);

        {
            let st = RuntimeState::load_or_init(&path, BotMode::SelfOnly).unwrap();
            assert!(!st.is_spyrvo_enabled("123@g.us"));
            assert!(!st.is_spyrvo_enabled("628111@s.whatsapp.net"));
            st.set_spyrvo_global(true).unwrap();
            assert!(st.is_spyrvo_enabled("123@g.us"));
            assert!(st.is_spyrvo_enabled("628111@s.whatsapp.net"));
            st.set_spyrvo_global(false).unwrap();
            assert!(!st.is_spyrvo_enabled("123@g.us"));
        }

        let reloaded = RuntimeState::load_or_init(&path, BotMode::SelfOnly).unwrap();
        let (_, global, _) = reloaded.spyrvo_status("123@g.us");
        assert!(!global);

        reloaded.set_prefix_config(Some(Vec::new()), Some(true)).unwrap();
        let reloaded2 = RuntimeState::load_or_init(&path, BotMode::SelfOnly).unwrap();
        assert_eq!(
            reloaded2.effective_prefixes(&[".".to_owned()], false),
            (Vec::<String>::new(), true)
        );
        let ref_urls = vec![
            "https://claude.ai/referral/abc123".to_owned(),
            "https://claude.ai/referral/xyz999".to_owned(),
        ];
        assert_eq!(reloaded2.unseen_claude_referral_indices(&ref_urls), vec![0, 1]);
        reloaded2.mark_claude_referrals_seen(&ref_urls[..1]).unwrap();
        assert_eq!(reloaded2.unseen_claude_referral_indices(&ref_urls), vec![1]);
        assert_eq!(reloaded2.claude_watch_seen_count(), 1);

        assert_eq!(reloaded2.spyrvo_target(), None);
        assert_eq!(reloaded2.claude_watch_target(), None);
        reloaded2
            .set_spyrvo_target(Some("120363000000000000@g.us".to_owned()))
            .unwrap();
        reloaded2
            .set_claude_watch_target(Some("6281234567890@s.whatsapp.net".to_owned()))
            .unwrap();
        let reloaded3 = RuntimeState::load_or_init(&path, BotMode::SelfOnly).unwrap();
        assert_eq!(
            reloaded3.spyrvo_target().as_deref(),
            Some("120363000000000000@g.us")
        );
        assert_eq!(
            reloaded3.claude_watch_target().as_deref(),
            Some("6281234567890@s.whatsapp.net")
        );
        reloaded3.set_spyrvo_target(None).unwrap();
        reloaded3.set_claude_watch_target(Some("   ".to_owned())).unwrap();
        assert_eq!(reloaded3.spyrvo_target(), None);
        assert_eq!(reloaded3.claude_watch_target(), None);
        let _ = fs::remove_file(&path);
    }
}
