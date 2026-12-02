//! SQLite-backed `chrome.storage` API implementation (`local`, `sync`, `session`, and `onChanged`).
//!
//! Per `docs/03-chrome-extension-spec.md`:
//! - `local` and `sync` persist in a per-extension SQLite database (`extension-storage/<id>.db`, WAL mode).
//!   `sync` behaves like `local` with Chrome's stricter sync quotas until a Sync backend exists.
//! - `session` is stored strictly in memory and cleared when the browser restarts.

use crate::{ApiError, ExtensionEvent};
use rusqlite::{params, Connection};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;

/// Total byte quota for `chrome.storage.local` (10 MiB, matching Chrome MV3).
pub const LOCAL_QUOTA_BYTES: usize = 10 * 1024 * 1024;

/// Total byte quota for `chrome.storage.session` (10 MiB, matching Chrome MV3).
pub const SESSION_QUOTA_BYTES: usize = 10 * 1024 * 1024;

/// Total byte quota for `chrome.storage.sync` (100 KiB, matching Chrome MV3).
pub const SYNC_QUOTA_BYTES: usize = 102_400;

/// Per-item byte quota for `chrome.storage.sync` (8 KiB, matching Chrome MV3).
pub const SYNC_QUOTA_BYTES_PER_ITEM: usize = 8_192;

/// Supported `chrome.storage` storage areas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageArea {
    Local,
    Sync,
    Session,
}

impl StorageArea {
    /// Parse a storage area name (`"local"`, `"sync"`, `"session"`).
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "local" => Some(Self::Local),
            "sync" => Some(Self::Sync),
            "session" => Some(Self::Session),
            _ => None,
        }
    }

    /// Return the canonical Chrome area name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Sync => "sync",
            Self::Session => "session",
        }
    }

    fn total_quota(self) -> usize {
        match self {
            Self::Local => LOCAL_QUOTA_BYTES,
            Self::Sync => SYNC_QUOTA_BYTES,
            Self::Session => SESSION_QUOTA_BYTES,
        }
    }

    fn per_item_quota(self) -> Option<usize> {
        match self {
            Self::Sync => Some(SYNC_QUOTA_BYTES_PER_ITEM),
            Self::Local | Self::Session => None,
        }
    }
}

/// Per-extension key-value storage backing `chrome.storage.{local,sync,session}`.
pub struct ExtensionStorage {
    conn: Connection,
    session: BTreeMap<String, Value>,
}

impl ExtensionStorage {
    /// Open or create a persistent WAL-mode SQLite storage database at `path`.
    pub fn open_file(path: &Path) -> Result<Self, ApiError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| ApiError::Storage(format!("failed to create storage dir: {e}")))?;
            }
        }
        let conn = Connection::open(path)
            .map_err(|e| ApiError::Storage(format!("failed to open storage db: {e}")))?;
        Self::init(conn)
    }

    /// Create an in-memory SQLite storage instance (for tests and private browsing).
    pub fn open_in_memory() -> Result<Self, ApiError> {
        let conn = Connection::open_in_memory()
            .map_err(|e| ApiError::Storage(format!("failed to open in-memory storage db: {e}")))?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self, ApiError> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             CREATE TABLE IF NOT EXISTS kv_store (
                 area TEXT NOT NULL,
                 key TEXT NOT NULL,
                 value_json TEXT NOT NULL,
                 PRIMARY KEY (area, key)
             );",
        )
        .map_err(|e| ApiError::Storage(format!("failed to initialize storage schema: {e}")))?;
        Ok(Self {
            conn,
            session: BTreeMap::new(),
        })
    }

    fn load_area_map(&self, area: StorageArea) -> Result<BTreeMap<String, Value>, ApiError> {
        if area == StorageArea::Session {
            return Ok(self.session.clone());
        }
        let mut stmt = self
            .conn
            .prepare("SELECT key, value_json FROM kv_store WHERE area = ?1")
            .map_err(|e| ApiError::Storage(format!("failed to prepare query: {e}")))?;
        let rows = stmt
            .query_map(params![area.as_str()], |row| {
                let key: String = row.get(0)?;
                let raw_json: String = row.get(1)?;
                Ok((key, raw_json))
            })
            .map_err(|e| ApiError::Storage(format!("failed to query storage: {e}")))?;

        let mut out = BTreeMap::new();
        for row in rows {
            let (key, raw_json) =
                row.map_err(|e| ApiError::Storage(format!("failed to read row: {e}")))?;
            let val: Value = serde_json::from_str(&raw_json)
                .map_err(|e| ApiError::Storage(format!("corrupt JSON for key '{key}': {e}")))?;
            out.insert(key, val);
        }
        Ok(out)
    }

    /// Read items from `area` using Chrome's flexible query selector:
    /// - `null`: all stored items
    /// - `string`: single key
    /// - `array<string>`: list of keys
    /// - `object`: map of keys to fallback default values
    pub fn get(&self, area: StorageArea, query: &Value) -> Result<Value, ApiError> {
        let stored = self.load_area_map(area)?;
        let mut result = Map::new();

        match query {
            Value::Null => {
                for (k, v) in stored {
                    result.insert(k, v);
                }
            }
            Value::String(key) => {
                if let Some(val) = stored.get(key) {
                    result.insert(key.clone(), val.clone());
                }
            }
            Value::Array(keys) => {
                for key_val in keys {
                    let key = key_val.as_str().ok_or_else(|| {
                        ApiError::InvalidArguments(
                            "storage.get key array must contain only strings".to_string(),
                        )
                    })?;
                    if let Some(val) = stored.get(key) {
                        result.insert(key.to_string(), val.clone());
                    }
                }
            }
            Value::Object(defaults) => {
                for (key, default_val) in defaults {
                    let val = stored
                        .get(key)
                        .cloned()
                        .unwrap_or_else(|| default_val.clone());
                    result.insert(key.clone(), val);
                }
            }
            _ => {
                return Err(ApiError::InvalidArguments(
                    "storage.get expects null, string, string[], or object".to_string(),
                ));
            }
        }

        Ok(Value::Object(result))
    }

    /// Transactionally write `items` into `area`, enforcing Chrome MV3 quotas before writing.
    /// Returns a map of `{ key: { oldValue?, newValue } }` for keys whose values actually changed.
    pub fn set(
        &mut self,
        area: StorageArea,
        items: &Map<String, Value>,
    ) -> Result<Map<String, Value>, ApiError> {
        if items.is_empty() {
            return Ok(Map::new());
        }

        let mut serialized: Vec<(&str, String, &Value)> = Vec::with_capacity(items.len());
        for (key, val) in items {
            let val_json = serde_json::to_string(val).map_err(|e| {
                ApiError::InvalidArguments(format!("failed to serialize value for '{key}': {e}"))
            })?;
            let item_bytes = key.len().saturating_add(val_json.len());
            if let Some(limit) = area.per_item_quota() {
                if item_bytes > limit {
                    return Err(ApiError::QuotaExceeded(format!(
                        "key '{key}' size {item_bytes} bytes exceeds {} per-item limit ({limit} bytes)",
                        area.as_str()
                    )));
                }
            }
            serialized.push((key.as_str(), val_json, val));
        }

        let existing = self.load_area_map(area)?;

        // Compute exact post-write byte total before mutating any state.
        let mut projected_total: usize = 0;
        for (k, v) in &existing {
            if !items.contains_key(k) {
                let v_json = serde_json::to_string(v).map_err(|e| {
                    ApiError::Storage(format!("failed to re-measure key '{k}': {e}"))
                })?;
                projected_total = projected_total
                    .saturating_add(k.len())
                    .saturating_add(v_json.len());
            }
        }
        for (k, val_json, _) in &serialized {
            projected_total = projected_total
                .saturating_add(k.len())
                .saturating_add(val_json.len());
        }

        let total_limit = area.total_quota();
        if projected_total > total_limit {
            return Err(ApiError::QuotaExceeded(format!(
                "{} storage usage {projected_total} bytes exceeds quota ({total_limit} bytes)",
                area.as_str()
            )));
        }

        let mut changes = Map::new();
        for (key, _, new_val) in &serialized {
            let old_val = existing.get(*key);
            if old_val == Some(*new_val) {
                continue;
            }
            let mut change = Map::new();
            if let Some(prev) = old_val {
                change.insert("oldValue".to_string(), prev.clone());
            }
            change.insert("newValue".to_string(), (*new_val).clone());
            changes.insert((*key).to_string(), Value::Object(change));
        }

        if area == StorageArea::Session {
            for (key, _, new_val) in serialized {
                self.session.insert(key.to_string(), new_val.clone());
            }
            return Ok(changes);
        }

        let tx = self
            .conn
            .transaction()
            .map_err(|e| ApiError::Storage(format!("failed to start transaction: {e}")))?;
        {
            let mut stmt = tx
                .prepare(
                    "INSERT OR REPLACE INTO kv_store (area, key, value_json) VALUES (?1, ?2, ?3)",
                )
                .map_err(|e| ApiError::Storage(format!("failed to prepare upsert: {e}")))?;
            for (key, val_json, _) in &serialized {
                stmt.execute(params![area.as_str(), key, val_json])
                    .map_err(|e| ApiError::Storage(format!("failed to write key '{key}': {e}")))?;
            }
        }
        tx.commit()
            .map_err(|e| ApiError::Storage(format!("failed to commit transaction: {e}")))?;

        Ok(changes)
    }

    /// Transactionally remove `keys` from `area`, returning `{ key: { oldValue } }` for removed keys.
    pub fn remove(
        &mut self,
        area: StorageArea,
        keys: &[String],
    ) -> Result<Map<String, Value>, ApiError> {
        if keys.is_empty() {
            return Ok(Map::new());
        }

        let existing = self.load_area_map(area)?;
        let mut changes = Map::new();
        let mut unique_keys: Vec<&str> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();

        for key in keys {
            if seen.insert(key.as_str()) {
                if let Some(old_val) = existing.get(key) {
                    let mut change = Map::new();
                    change.insert("oldValue".to_string(), old_val.clone());
                    changes.insert(key.clone(), Value::Object(change));
                    unique_keys.push(key.as_str());
                }
            }
        }

        if unique_keys.is_empty() {
            return Ok(changes);
        }

        if area == StorageArea::Session {
            for key in unique_keys {
                self.session.remove(key);
            }
            return Ok(changes);
        }

        let tx = self
            .conn
            .transaction()
            .map_err(|e| ApiError::Storage(format!("failed to start transaction: {e}")))?;
        {
            let mut stmt = tx
                .prepare("DELETE FROM kv_store WHERE area = ?1 AND key = ?2")
                .map_err(|e| ApiError::Storage(format!("failed to prepare delete: {e}")))?;
            for key in unique_keys {
                stmt.execute(params![area.as_str(), key])
                    .map_err(|e| ApiError::Storage(format!("failed to delete key '{key}': {e}")))?;
            }
        }
        tx.commit()
            .map_err(|e| ApiError::Storage(format!("failed to commit transaction: {e}")))?;

        Ok(changes)
    }

    /// Clear all keys in `area`, returning `{ key: { oldValue } }` for every removed key.
    pub fn clear(&mut self, area: StorageArea) -> Result<Map<String, Value>, ApiError> {
        let existing = self.load_area_map(area)?;
        if existing.is_empty() {
            return Ok(Map::new());
        }

        let mut changes = Map::new();
        for (key, old_val) in existing {
            let mut change = Map::new();
            change.insert("oldValue".to_string(), old_val);
            changes.insert(key, Value::Object(change));
        }

        if area == StorageArea::Session {
            self.session.clear();
            return Ok(changes);
        }

        self.conn
            .execute(
                "DELETE FROM kv_store WHERE area = ?1",
                params![area.as_str()],
            )
            .map_err(|e| ApiError::Storage(format!("failed to clear area: {e}")))?;

        Ok(changes)
    }

    /// Compute UTF-8 serialized byte usage (`key.len() + json.len()`) for `null`, a key, or a key list.
    pub fn get_bytes_in_use(&self, area: StorageArea, query: &Value) -> Result<usize, ApiError> {
        let stored = self.load_area_map(area)?;
        let mut total: usize = 0;

        let mut add_key = |key: &str| -> Result<(), ApiError> {
            if let Some(val) = stored.get(key) {
                let json = serde_json::to_string(val).map_err(|e| {
                    ApiError::Storage(format!("failed to measure key '{key}': {e}"))
                })?;
                total = total.saturating_add(key.len()).saturating_add(json.len());
            }
            Ok(())
        };

        match query {
            Value::Null => {
                for key in stored.keys() {
                    add_key(key)?;
                }
            }
            Value::String(key) => {
                add_key(key)?;
            }
            Value::Array(keys) => {
                let mut seen: HashSet<&str> = HashSet::new();
                for key_val in keys {
                    let key = key_val.as_str().ok_or_else(|| {
                        ApiError::InvalidArguments(
                            "storage.getBytesInUse key array must contain only strings".to_string(),
                        )
                    })?;
                    if seen.insert(key) {
                        add_key(key)?;
                    }
                }
            }
            _ => {
                return Err(ApiError::InvalidArguments(
                    "storage.getBytesInUse expects null, string, or string[]".to_string(),
                ));
            }
        }

        Ok(total)
    }
}

pub(crate) fn handle_storage_call(
    ext_id: &str,
    storage: &mut ExtensionStorage,
    area_name: &str,
    method: &str,
    args: &Value,
) -> Result<(Value, Vec<ExtensionEvent>), ApiError> {
    let area = StorageArea::parse(area_name)
        .ok_or_else(|| ApiError::UnknownApi(format!("storage.{area_name}.{method}")))?;

    let first_arg = match args {
        Value::Null => Value::Null,
        Value::Array(arr) => arr.first().cloned().unwrap_or(Value::Null),
        _ => {
            return Err(ApiError::InvalidArguments(format!(
                "storage.{area_name}.{method} expects an argument array"
            )));
        }
    };

    match method {
        "get" => {
            let result = storage.get(area, &first_arg)?;
            Ok((result, Vec::new()))
        }
        "set" => {
            let items = first_arg.as_object().ok_or_else(|| {
                ApiError::InvalidArguments(format!("storage.{area_name}.set expects a JSON object"))
            })?;
            let changes = storage.set(area, items)?;
            let events = build_change_events(ext_id, area, changes);
            Ok((Value::Null, events))
        }
        "remove" => {
            let keys = parse_key_list(&first_arg, area_name)?;
            let changes = storage.remove(area, &keys)?;
            let events = build_change_events(ext_id, area, changes);
            Ok((Value::Null, events))
        }
        "clear" => {
            let changes = storage.clear(area)?;
            let events = build_change_events(ext_id, area, changes);
            Ok((Value::Null, events))
        }
        "getBytesInUse" => {
            let bytes = storage.get_bytes_in_use(area, &first_arg)?;
            Ok((Value::from(bytes as u64), Vec::new()))
        }
        _ => Err(ApiError::UnknownApi(format!(
            "storage.{area_name}.{method}"
        ))),
    }
}

fn parse_key_list(val: &Value, area_name: &str) -> Result<Vec<String>, ApiError> {
    match val {
        Value::String(k) => Ok(vec![k.clone()]),
        Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item.as_str().ok_or_else(|| {
                    ApiError::InvalidArguments(format!(
                        "storage.{area_name}.remove key array must contain only strings"
                    ))
                })?;
                out.push(s.to_string());
            }
            Ok(out)
        }
        _ => Err(ApiError::InvalidArguments(format!(
            "storage.{area_name}.remove expects a string or string[]"
        ))),
    }
}

fn build_change_events(
    ext_id: &str,
    area: StorageArea,
    changes: Map<String, Value>,
) -> Vec<ExtensionEvent> {
    if changes.is_empty() {
        return Vec::new();
    }
    vec![ExtensionEvent {
        ext_id: ext_id.to_string(),
        event_name: "storage.onChanged".to_string(),
        args: vec![
            Value::Object(changes),
            Value::String(area.as_str().to_string()),
        ],
    }]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    #[test]
    fn test_local_set_get_defaults_remove_clear_and_changes() {
        let mut storage = ExtensionStorage::open_in_memory().expect("open in-memory db");
        let ext_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

        // Set initial keys
        let (_, events) = handle_storage_call(
            ext_id,
            &mut storage,
            "local",
            "set",
            &json!([{ "theme": "dark", "count": 1 }]),
        )
        .expect("set initial");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_name, "storage.onChanged");
        assert_eq!(events[0].args[1], json!("local"));
        assert_eq!(events[0].args[0]["theme"], json!({ "newValue": "dark" }));
        assert_eq!(events[0].args[0]["count"], json!({ "newValue": 1 }));

        // Setting identical value must NOT emit storage.onChanged
        let (_, noop_events) = handle_storage_call(
            ext_id,
            &mut storage,
            "local",
            "set",
            &json!([{ "count": 1 }]),
        )
        .expect("set unchanged");
        assert!(noop_events.is_empty());

        // Get with defaults object
        let (got, _) = handle_storage_call(
            ext_id,
            &mut storage,
            "local",
            "get",
            &json!([{ "theme": "light", "missing": true }]),
        )
        .expect("get with defaults");
        assert_eq!(got, json!({ "theme": "dark", "missing": true }));

        // Remove key emits oldValue
        let (_, rm_events) =
            handle_storage_call(ext_id, &mut storage, "local", "remove", &json!(["theme"]))
                .expect("remove");
        assert_eq!(rm_events.len(), 1);
        assert_eq!(
            rm_events[0].args[0],
            json!({ "theme": { "oldValue": "dark" } })
        );

        // Clear remaining keys
        let (_, clear_events) =
            handle_storage_call(ext_id, &mut storage, "local", "clear", &json!([])).expect("clear");
        assert_eq!(clear_events.len(), 1);
        assert_eq!(
            clear_events[0].args[0],
            json!({ "count": { "oldValue": 1 } })
        );

        // Clearing empty area emits no event
        let (_, empty_clear) =
            handle_storage_call(ext_id, &mut storage, "local", "clear", &json!([]))
                .expect("clear empty");
        assert!(empty_clear.is_empty());
    }

    #[test]
    fn test_sqlite_persistence_and_session_volatility() {
        let dir = tempdir().expect("create tempdir");
        let db_path = dir.path().join("extension-storage").join("ext1.db");
        let ext_id = "cccccccccccccccccccccccccccccccc";

        {
            let mut storage = ExtensionStorage::open_file(&db_path).expect("open file db");
            handle_storage_call(
                ext_id,
                &mut storage,
                "local",
                "set",
                &json!([{ "persisted": "yes" }]),
            )
            .expect("set local");
            handle_storage_call(
                ext_id,
                &mut storage,
                "sync",
                "set",
                &json!([{ "synced": 42 }]),
            )
            .expect("set sync");
            handle_storage_call(
                ext_id,
                &mut storage,
                "session",
                "set",
                &json!([{ "ephemeral": "secret" }]),
            )
            .expect("set session");
        }

        // Reopen database: local and sync must persist, session must be empty
        let mut reopened = ExtensionStorage::open_file(&db_path).expect("reopen file db");
        let (local_all, _) =
            handle_storage_call(ext_id, &mut reopened, "local", "get", &json!([null]))
                .expect("get local");
        assert_eq!(local_all, json!({ "persisted": "yes" }));

        let (sync_all, _) =
            handle_storage_call(ext_id, &mut reopened, "sync", "get", &json!([null]))
                .expect("get sync");
        assert_eq!(sync_all, json!({ "synced": 42 }));

        let (session_all, _) =
            handle_storage_call(ext_id, &mut reopened, "session", "get", &json!([null]))
                .expect("get session");
        assert_eq!(session_all, json!({}));
    }

    #[test]
    fn test_sync_quota_enforcement_and_rollback() {
        let mut storage = ExtensionStorage::open_in_memory().expect("open in-memory db");
        let ext_id = "dddddddddddddddddddddddddddddddd";

        // Seed initial valid item
        handle_storage_call(
            ext_id,
            &mut storage,
            "sync",
            "set",
            &json!([{ "ok": "initial" }]),
        )
        .expect("seed sync");

        // Item exceeding 8 KiB per-item quota must fail atomically without writing sibling keys
        let oversized = "x".repeat(SYNC_QUOTA_BYTES_PER_ITEM + 10);
        let err = handle_storage_call(
            ext_id,
            &mut storage,
            "sync",
            "set",
            &json!([{ "sibling": "must_not_write", "huge": oversized }]),
        )
        .expect_err("oversized sync item must fail");
        assert!(matches!(err, ApiError::QuotaExceeded(_)));

        // Verify sibling key was NOT written
        let (all, _) = handle_storage_call(ext_id, &mut storage, "sync", "get", &json!([null]))
            .expect("get sync after failed batch");
        assert_eq!(all, json!({ "ok": "initial" }));

        // Total quota exceeding 100 KiB across valid-sized items must also fail atomically
        let mut batch = Map::new();
        let chunk = "y".repeat(7_000);
        for idx in 0..20 {
            batch.insert(format!("k{idx}"), Value::String(chunk.clone()));
        }
        let total_err = storage
            .set(StorageArea::Sync, &batch)
            .expect_err("total sync quota exceeded");
        assert!(matches!(total_err, ApiError::QuotaExceeded(_)));

        let bytes = storage
            .get_bytes_in_use(StorageArea::Sync, &Value::Null)
            .expect("bytes in use");
        assert_eq!(bytes, "ok".len() + "\"initial\"".len());
    }

    #[test]
    fn test_get_bytes_in_use_deduplicates_keys() {
        let mut storage = ExtensionStorage::open_in_memory().expect("open in-memory db");
        let mut items = Map::new();
        items.insert("a".to_string(), json!(123));
        storage.set(StorageArea::Local, &items).expect("set a");

        let single = storage
            .get_bytes_in_use(StorageArea::Local, &json!("a"))
            .expect("single key");
        let dup = storage
            .get_bytes_in_use(StorageArea::Local, &json!(["a", "a"]))
            .expect("duplicate keys");
        assert_eq!(single, 4); // "a" (1) + "123" (3)
        assert_eq!(dup, single);
    }
}
