use cel_types::{BotMode, BotResult, DefenseConfig};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;
use std::time::Instant;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// The owner's claude.ai login and the choices for `.claude`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ClaudeSettings {
    pub cookie: String,
    pub org: String,
    pub chat: String,
    pub model: String,
    pub effort: String,
    pub thinking: bool,
    /// Whether the active conversation already got the writing instructions.
    pub briefed: bool,
}

impl Default for ClaudeSettings {
    fn default() -> Self {
        Self {
            cookie: String::new(),
            org: String::new(),
            chat: String::new(),
            model: "claude-haiku-5-5".to_owned(),
            effort: "low".to_owned(),
            thinking: false,
            briefed: false,
        }
    }
}

/// Logins set with `.rfr x set` and `.rfr t set`. An empty one means the value in `.env` is used.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RfrLogins {
    pub x_auth_token: String,
    pub x_ct0: String,
    pub threads_cookie: String,
}

/// Keeps the logins out of logs.
impl std::fmt::Debug for RfrLogins {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RfrLogins(..)")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedState {
    pub mode: BotMode,
    #[serde(default)]
    pub spyrvo_global: bool,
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
    #[serde(default)]
    pub claude: ClaudeSettings,
    #[serde(default)]
    pub rfr_logins: RfrLogins,
}

impl Default for PersistedState {
    fn default() -> Self {
        Self {
            mode: BotMode::SelfOnly,
            spyrvo_global: false,
            spyrvo_target: None,
            defense: DefenseConfig::default(),
            prefixes: None,
            no_prefix: None,
            vps_watch: false,
            claude_watch: false,
            claude_watch_target: None,
            claude_watch_seen: Vec::new(),
            claude: ClaudeSettings::default(),
            rfr_logins: RfrLogins::default(),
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
            match serde_json::from_slice::<PersistedState>(&fs::read(&path)?) {
                Ok(state) => state,
                Err(err) => {
                    let backup = path.with_extension("json.bad");
                    fs::rename(&path, &backup)?;
                    tracing::warn!(
                        "state.json korup ({err}), reset ke default; file lama disimpan di {}",
                        backup.display()
                    );
                    PersistedState {
                        mode: default_mode,
                        ..Default::default()
                    }
                }
            }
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

    /// Saves while still holding the lock, so an older snapshot can never overwrite a newer one.
    fn update_and_save(&self, mutate: impl FnOnce(&mut PersistedState)) -> BotResult<()> {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        mutate(&mut guard);
        save_atomic(&self.path, &guard)
    }

    pub fn set_mode(&self, mode: BotMode) -> BotResult<()> {
        self.update_and_save(|s| s.mode = mode)
    }

    pub fn spyrvo_global(&self) -> bool {
        self.inner
            .read()
            .map(|g| g.spyrvo_global)
            .unwrap_or(false)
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
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        let before = guard.claude_watch_seen.len();
        for url in urls {
            if !guard.claude_watch_seen.contains(url) {
                guard.claude_watch_seen.push(url.clone());
            }
        }
        if guard.claude_watch_seen.len() == before {
            return Ok(());
        }
        let excess = guard.claude_watch_seen.len().saturating_sub(150);
        guard.claude_watch_seen.drain(..excess);
        save_atomic(&self.path, &guard)
    }

    pub fn claude(&self) -> ClaudeSettings {
        self.inner.read().map(|g| g.claude.clone()).unwrap_or_default()
    }

    pub fn update_claude(&self, change: impl FnOnce(&mut ClaudeSettings)) -> BotResult<()> {
        self.update_and_save(|s| change(&mut s.claude))
    }

    pub fn rfr_logins(&self) -> RfrLogins {
        self.inner.read().map(|g| g.rfr_logins.clone()).unwrap_or_default()
    }

    pub fn update_rfr_logins(&self, change: impl FnOnce(&mut RfrLogins)) -> BotResult<()> {
        self.update_and_save(|s| change(&mut s.rfr_logins))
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
    // The file holds the claude.ai, X and Threads logins.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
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
    fn corrupt_state_is_kept_as_a_backup() {
        let path = std::env::temp_dir().join(format!("cel-state-bad-{}.json", std::process::id()));
        let backup = path.with_extension("json.bad");
        fs::write(&path, b"{\"mode\": \xff rusak").unwrap();
        let state = RuntimeState::load_or_init(&path, BotMode::Public).unwrap();
        assert_eq!(state.mode(), BotMode::Public);
        assert_eq!(fs::read(&backup).unwrap(), b"{\"mode\": \xff rusak");
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(&backup);
    }

    #[test]
    fn file_matches_memory_after_parallel_changes() {
        let path = std::env::temp_dir().join(format!("cel-state-par-{}.json", std::process::id()));
        let state = RuntimeState::load_or_init(&path, BotMode::SelfOnly).unwrap();
        for _ in 0..10 {
            std::thread::scope(|scope| {
                for t in 0..8 {
                    let state = &state;
                    scope.spawn(move || {
                        for i in 0..5 {
                            state.set_claude_watch_target(Some(format!("{t}-{i}"))).unwrap();
                        }
                    });
                }
            });
            let on_disk = RuntimeState::load_or_init(&path, BotMode::SelfOnly).unwrap();
            assert_eq!(on_disk.claude_watch_target(), state.claude_watch_target());
        }
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn persists_settings_across_restarts() {
        let path = std::env::temp_dir().join(format!("cel-state-{}.json", std::process::id()));
        let _ = fs::remove_file(&path);

        {
            let st = RuntimeState::load_or_init(&path, BotMode::SelfOnly).unwrap();
            assert!(!st.spyrvo_global());
            st.set_spyrvo_global(true).unwrap();
        }

        // Files written by older versions still carry keys that were removed since.
        let old = fs::read_to_string(&path).unwrap().replacen('{', r#"{"spyrvo_chats": ["1@g.us"], "disabled_plugins": ["dl"],"#, 1);
        fs::write(&path, old).unwrap();
        let reloaded = RuntimeState::load_or_init(&path, BotMode::SelfOnly).unwrap();
        assert!(reloaded.spyrvo_global());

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
