//! Local SQLite session/prekey maintenance to prevent WhatsApp DB bloat.

use cel_types::{BotError, BotResult};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;

const DAY_SECS: i64 = 86_400;
const SENT_TTL_SECS: i64 = 7_200;
const PENDING_TTL_SECS: i64 = DAY_SECS;
const BASE_TTL_SECS: i64 = 7_200;
const REGISTRY_FRESH_SECS: i64 = 7 * DAY_SECS;
const STALE_CHILD_SECS: i64 = 14 * DAY_SECS;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct CleanupReport {
    pub msg_secrets: u64,
    pub sent_messages: u64,
    pub pending_inbound: u64,
    pub bad_prekeys: u64,
    pub bad_identities: u64,
    pub empty_sessions: u64,
    pub orphan_sessions: u64,
    pub stale_sender_keys: u64,
    pub stale_registry: u64,
    pub stale_base_keys: u64,
    pub stale_groups: u64,
}

impl CleanupReport {
    pub fn total(&self) -> u64 {
        self.msg_secrets
            + self.sent_messages
            + self.pending_inbound
            + self.bad_prekeys
            + self.bad_identities
            + self.empty_sessions
            + self.orphan_sessions
            + self.stale_sender_keys
            + self.stale_registry
            + self.stale_base_keys
            + self.stale_groups
    }
}

pub async fn clean(db_path: &str, now_secs: i64) -> BotResult<CleanupReport> {
    if !Path::new(db_path).exists() {
        return Ok(CleanupReport::default());
    }
    let path = db_path.to_owned();
    tokio::task::spawn_blocking(move || clean_blocking(&path, now_secs))
        .await
        .map_err(|e| BotError::Store(format!("session_cleanup join error: {e}")))?
}

fn clean_blocking(db_path: &str, now: i64) -> BotResult<CleanupReport> {
    use diesel::connection::Connection;
    use diesel::sql_types::{BigInt, Binary, Integer, Text};
    use diesel::{QueryableByName, RunQueryDsl};

    #[derive(QueryableByName)]
    struct PrekeyRow {
        #[diesel(sql_type = Integer)]
        id: i32,
        #[diesel(sql_type = Integer)]
        device_id: i32,
        #[diesel(sql_type = Binary)]
        key: Vec<u8>,
    }

    #[derive(QueryableByName)]
    struct AddressRow {
        #[diesel(sql_type = Text)]
        address: String,
        #[diesel(sql_type = Integer)]
        device_id: i32,
    }

    #[derive(QueryableByName)]
    struct RegistryRow {
        #[diesel(sql_type = Text)]
        user_id: String,
        #[diesel(sql_type = Text)]
        devices_json: String,
        #[diesel(sql_type = BigInt)]
        updated_at: i64,
    }

    let mut conn = diesel::sqlite::SqliteConnection::establish(db_path)
        .map_err(|e| BotError::Store(format!("gagal buka db untuk cleanup: {e}")))?;
    diesel::sql_query("PRAGMA busy_timeout = 5000")
        .execute(&mut conn)
        .map_err(|e| BotError::Store(format!("PRAGMA busy_timeout gagal: {e}")))?;

    let mut report = CleanupReport {
        msg_secrets: diesel::sql_query(
            "DELETE FROM msg_secrets WHERE expires_at != 0 AND expires_at <= ?1",
        )
        .bind::<BigInt, _>(now)
        .execute(&mut conn)
        .unwrap_or(0) as u64,
        sent_messages: diesel::sql_query("DELETE FROM sent_messages WHERE created_at < ?1")
            .bind::<BigInt, _>(now.saturating_sub(SENT_TTL_SECS))
            .execute(&mut conn)
            .unwrap_or(0) as u64,
        pending_inbound: diesel::sql_query(
            "DELETE FROM pending_inbound_messages WHERE inserted_at < ?1",
        )
        .bind::<BigInt, _>(now.saturating_sub(PENDING_TTL_SECS))
        .execute(&mut conn)
        .unwrap_or(0) as u64,
        ..Default::default()
    };

    // Keep uploaded=1 prekeys intact so incoming prekey messages decrypt safely.
    report.bad_prekeys += diesel::sql_query(
        "DELETE FROM prekeys WHERE uploaded = 0 AND EXISTS (\
            SELECT 1 FROM device d WHERE d.id = prekeys.device_id \
            AND d.first_unupload_pre_key_id > 0 \
            AND prekeys.id < d.first_unupload_pre_key_id\
        )",
    )
    .execute(&mut conn)
    .unwrap_or(0) as u64;

    let prekeys: Vec<PrekeyRow> = diesel::sql_query("SELECT id, device_id, key FROM prekeys")
        .load(&mut conn)
        .unwrap_or_default();
    for row in prekeys {
        if whatsapp_rust::wacore::libsignal::protocol::PreKeyRecord::deserialize(&row.key).is_err() {
            diesel::sql_query("DELETE FROM prekeys WHERE id = ?1 AND device_id = ?2")
                .bind::<Integer, _>(row.id)
                .bind::<Integer, _>(row.device_id)
                .execute(&mut conn)
                .map_err(|e| BotError::Store(format!("hapus prekey rusak gagal: {e}")))?;
            report.bad_prekeys += 1;
        }
    }

    report.bad_identities = diesel::sql_query("DELETE FROM identities WHERE length(key) <> 32")
        .execute(&mut conn)
        .unwrap_or(0) as u64;
    report.empty_sessions = diesel::sql_query("DELETE FROM sessions WHERE length(record) = 0")
        .execute(&mut conn)
        .unwrap_or(0) as u64;

    let reg_rows: Vec<RegistryRow> =
        diesel::sql_query("SELECT user_id, devices_json, updated_at FROM device_registry")
            .load(&mut conn)
            .unwrap_or_default();
    let mut registry: HashMap<String, HashSet<u16>> = HashMap::new();
    for row in reg_rows {
        if row.updated_at < now.saturating_sub(REGISTRY_FRESH_SECS) {
            continue;
        }
        let Ok(Value::Array(devices)) = serde_json::from_str::<Value>(&row.devices_json) else {
            continue;
        };
        if devices.is_empty() {
            continue;
        }
        let ids: HashSet<u16> = devices
            .iter()
            .filter_map(|d| d.get("device_id")?.as_u64())
            .map(|id| id as u16)
            .collect();
        if !ids.is_empty() {
            registry.entry(row.user_id).or_default().extend(ids);
        }
    }

    if !registry.is_empty() {
        let addresses: Vec<AddressRow> =
            diesel::sql_query("SELECT address, device_id FROM sessions")
                .load(&mut conn)
                .unwrap_or_default();
        for row in addresses {
            let Some((user, device)) = split_device_address(&row.address) else {
                continue;
            };
            let Some(known_devices) = registry.get(&user) else {
                continue;
            };
            if known_devices.contains(&device) {
                continue;
            }
            for sql in [
                "DELETE FROM sessions WHERE address = ?1 AND device_id = ?2",
                "DELETE FROM identities WHERE address = ?1 AND device_id = ?2",
            ] {
                diesel::sql_query(sql)
                    .bind::<Text, _>(&row.address)
                    .bind::<Integer, _>(row.device_id)
                    .execute(&mut conn)
                    .map_err(|e| BotError::Store(format!("hapus sesi yatim gagal: {e}")))?;
            }
            report.orphan_sessions += 1;
        }
    }

    report.stale_sender_keys =
        diesel::sql_query("DELETE FROM sender_key_devices WHERE updated_at < ?1")
            .bind::<BigInt, _>(now.saturating_sub(STALE_CHILD_SECS))
            .execute(&mut conn)
            .unwrap_or(0) as u64;
    report.stale_registry =
        diesel::sql_query("DELETE FROM device_registry WHERE updated_at < ?1")
            .bind::<Integer, _>((now.saturating_sub(STALE_CHILD_SECS)) as i32)
            .execute(&mut conn)
            .unwrap_or(0) as u64;
    report.stale_base_keys = diesel::sql_query("DELETE FROM base_keys WHERE created_at < ?1")
        .bind::<Integer, _>((now.saturating_sub(BASE_TTL_SECS)) as i32)
        .execute(&mut conn)
        .unwrap_or(0) as u64;
    report.stale_groups =
        diesel::sql_query("DELETE FROM group_metadata WHERE updated_at < ?1")
            .bind::<BigInt, _>(now.saturating_sub(STALE_CHILD_SECS))
            .execute(&mut conn)
            .unwrap_or(0) as u64;

    let _ = diesel::sql_query("PRAGMA wal_checkpoint(TRUNCATE)").execute(&mut conn);
    let _ = diesel::sql_query("PRAGMA incremental_vacuum(256)").execute(&mut conn);
    let _ = diesel::sql_query("PRAGMA shrink_memory").execute(&mut conn);
    Ok(report)
}

fn split_device_address(address: &str) -> Option<(String, u16)> {
    let base = address.strip_suffix(".0").unwrap_or(address);
    let user_dev = base.split_once('@').map_or(base, |(u, _)| u);
    let (user, device) = user_dev.rsplit_once(':')?;
    let device: u16 = device.parse().ok()?;
    if user.is_empty() || device == 0 {
        return None;
    }
    Some((user.to_owned(), device))
}

#[cfg(test)]
mod tests {
    use super::*;
    use diesel::connection::Connection;
    use diesel::RunQueryDsl;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_db() -> String {
        let path = std::env::temp_dir().join(format!(
            "cel-cleanup-{}-{}.db",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
        path.to_string_lossy().into_owned()
    }

    #[tokio::test]
    async fn removes_corrupt_identities_empty_sessions_and_orphan_devices() {
        let db = temp_db();
        {
            let mut conn = diesel::sqlite::SqliteConnection::establish(&db).unwrap();
            for sql in [
                "CREATE TABLE msg_secrets (expires_at INTEGER)",
                "CREATE TABLE sent_messages (created_at INTEGER)",
                "CREATE TABLE pending_inbound_messages (inserted_at INTEGER)",
                "CREATE TABLE prekeys (id INTEGER, key BLOB, uploaded INTEGER, device_id INTEGER)",
                "CREATE TABLE device (id INTEGER PRIMARY KEY, first_unupload_pre_key_id INTEGER)",
                "CREATE TABLE identities (address TEXT, key BLOB, device_id INTEGER)",
                "CREATE TABLE sessions (address TEXT, record BLOB, device_id INTEGER)",
                "CREATE TABLE device_registry (user_id TEXT, devices_json TEXT, timestamp INTEGER, device_id INTEGER, updated_at INTEGER)",
                "CREATE TABLE sender_key_devices (group_jid TEXT, device_jid TEXT, has_key INTEGER, device_id INTEGER, updated_at INTEGER)",
                "CREATE TABLE base_keys (created_at INTEGER)",
                "CREATE TABLE group_metadata (group_jid TEXT, device_id INTEGER, updated_at INTEGER)",
                "INSERT INTO identities VALUES ('bad', x'01', 1)",
                "INSERT INTO sessions VALUES ('empty', x'', 1), ('6281:5@s.whatsapp.net.0', x'01', 1)",
                "INSERT INTO device_registry VALUES ('6281', '[{\"device_id\":0}]', 100, 1, 86500)",
            ] {
                diesel::sql_query(sql).execute(&mut conn).unwrap();
            }
        }

        let report = clean(&db, 86_500).await.unwrap();
        assert_eq!(report.bad_identities, 1);
        assert_eq!(report.empty_sessions, 1);
        assert_eq!(report.orphan_sessions, 1);

        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{db}{suffix}"));
        }
    }
}
