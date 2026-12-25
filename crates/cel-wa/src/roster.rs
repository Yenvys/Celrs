//! Group admin cache to eliminate per-message `fetch_metadata` latency.

use cel_core::normalize_digits;
use cel_router::sanitize_display_text;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use whatsapp_rust::prelude::{Client, Jid};
use whatsapp_rust::wacore_binary::JidExt;

// shortcut: a missed GroupUpdate leaves admin status stale for up to 1h, shorten if that ever shows up.
const ROSTER_TTL: Duration = Duration::from_secs(3600);
const SUBJECT_TTL: Duration = Duration::from_secs(900);
const MAX_GROUPS: usize = 512;

struct CachedSubject {
    subject: String,
    fetched_at: Instant,
}

static GROUP_SUBJECTS: LazyLock<Mutex<(HashMap<String, CachedSubject>, VecDeque<String>)>> =
    LazyLock::new(|| Mutex::new((HashMap::new(), VecDeque::new())));

pub(crate) fn note_group_subject(group_jid: &str, subject: Option<&str>) {
    let Some(clean) = subject
        .map(|s| sanitize_display_text(s.trim(), 64))
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    let now = Instant::now();
    let mut guard = GROUP_SUBJECTS.lock().unwrap_or_else(|e| e.into_inner());
    let (map, order) = &mut *guard;
    if !map.contains_key(group_jid) {
        map.retain(|_, v| now.saturating_duration_since(v.fetched_at) < SUBJECT_TTL);
        order.retain(|k| map.contains_key(k));
        while map.len() >= MAX_GROUPS {
            if let Some(old) = order.pop_front() {
                map.remove(&old);
            } else {
                break;
            }
        }
        order.push_back(group_jid.to_owned());
    }
    map.insert(
        group_jid.to_owned(),
        CachedSubject {
            subject: clean,
            fetched_at: now,
        },
    );
}

fn cached_group_subject(group_jid: &str) -> Option<String> {
    let now = Instant::now();
    let guard = GROUP_SUBJECTS.lock().unwrap_or_else(|e| e.into_inner());
    let entry = guard.0.get(group_jid)?;
    if now.saturating_duration_since(entry.fetched_at) >= SUBJECT_TTL {
        return None;
    }
    Some(entry.subject.clone())
}

pub(crate) fn format_chat_with_cached_subject(chat_jid: &str) -> String {
    if chat_jid.ends_with("@g.us")
        && let Some(subj) = cached_group_subject(chat_jid)
    {
        return format!("{subj}({chat_jid})");
    }
    chat_jid.to_owned()
}

pub(crate) async fn resolve_group_subject(client: &Client, group_jid: &str) -> Option<String> {
    if let Some(subj) = cached_group_subject(group_jid) {
        return Some(subj);
    }
    let jid: Jid = group_jid.parse().ok()?;
    let meta = client.groups().fetch_metadata(&jid).await.ok()?;
    note_group_subject(group_jid, meta.subject.as_deref());
    cached_group_subject(group_jid)
}

pub(crate) async fn resolve_chat_label(client: &Client, chat: &Jid) -> String {
    let chat_str = chat.to_string();
    if !chat.is_group() {
        return chat_str;
    }
    if let Some(subj) = cached_group_subject(&chat_str) {
        return format!("{subj}({chat_str})");
    }
    if let Ok(meta) = client.groups().fetch_metadata(chat).await {
        note_group_subject(&chat_str, meta.subject.as_deref());
    }
    format_chat_with_cached_subject(&chat_str)
}

#[derive(Clone)]
pub struct CachedGroupAdmins {
    pub admin_ids: HashSet<String>,
    pub bot_admin: bool,
    pub fetched_at: Instant,
}

pub struct RosterCache {
    groups: Mutex<HashMap<String, CachedGroupAdmins>>,
}

impl RosterCache {
    pub fn new() -> Self {
        Self {
            groups: Mutex::new(HashMap::new()),
        }
    }

    pub fn lookup(&self, group_jid: &str, sender_jid: &str, sender_num: &str) -> Option<(bool, bool)> {
        let now = Instant::now();
        let guard = self.groups.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.get(group_jid)?;
        if now.saturating_duration_since(entry.fetched_at) >= ROSTER_TTL {
            return None;
        }
        let caller_admin = entry.admin_ids.contains(sender_jid)
            || (!sender_num.is_empty() && entry.admin_ids.contains(sender_num));
        Some((caller_admin, entry.bot_admin))
    }

    pub fn insert(&self, group_jid: String, admin_ids: HashSet<String>, bot_admin: bool) {
        let now = Instant::now();
        let mut guard = self.groups.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= MAX_GROUPS {
            guard.retain(|_, v| now.saturating_duration_since(v.fetched_at) < ROSTER_TTL);
            if guard.len() >= MAX_GROUPS {
                guard.clear();
            }
        }
        guard.insert(
            group_jid,
            CachedGroupAdmins {
                admin_ids,
                bot_admin,
                fetched_at: now,
            },
        );
    }

    pub fn invalidate(&self, group_jid: &str) {
        self.groups
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(group_jid);
        GROUP_SUBJECTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .remove(group_jid);
    }
}

impl Default for RosterCache {
    fn default() -> Self {
        Self::new()
    }
}

pub fn collect_admin_ids(
    participants: &[whatsapp_rust::features::GroupParticipant],
    bot_nums: &[String],
) -> (HashSet<String>, bool) {
    let mut admin_ids = HashSet::new();
    let mut bot_admin = false;

    for p in participants {
        if !p.is_admin() {
            continue;
        }
        let ids = [
            Some(p.jid.to_string()),
            p.phone_number.as_ref().map(ToString::to_string),
            p.lid.as_ref().map(ToString::to_string),
        ];

        for id in ids.into_iter().flatten() {
            let num = normalize_digits(&id);
            if !num.is_empty() {
                if bot_nums.iter().any(|b| b == &num) {
                    bot_admin = true;
                }
                admin_ids.insert(num);
            }
            admin_ids.insert(id);
        }
    }

    (admin_ids, bot_admin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caches_and_invalidates_group_admins() {
        let cache = RosterCache::new();
        let mut admins = HashSet::new();
        admins.insert("628111".to_owned());
        cache.insert("123@g.us".to_owned(), admins, true);

        assert_eq!(cache.lookup("123@g.us", "628111@s.whatsapp.net", "628111"), Some((true, true)));
        assert_eq!(cache.lookup("123@g.us", "628222@s.whatsapp.net", "628222"), Some((false, true)));

        cache.invalidate("123@g.us");
        assert_eq!(cache.lookup("123@g.us", "628111@s.whatsapp.net", "628111"), None);
    }

    #[test]
    fn formats_group_chat_with_cached_subject() {
        let jid = "120363404663016824@g.us";
        note_group_subject(jid, Some("Elysium"));
        assert_eq!(
            format_chat_with_cached_subject(jid),
            "Elysium(120363404663016824@g.us)"
        );
        assert_eq!(
            format_chat_with_cached_subject("6281234@s.whatsapp.net"),
            "6281234@s.whatsapp.net"
        );
    }
}
