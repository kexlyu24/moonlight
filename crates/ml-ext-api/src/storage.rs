//! SQLite-backed `chrome.storage` API implementation (`local`, `sync`, `session`, and `onChanged`).
//!
//! Per `docs/03-chrome-extension-spec.md`:
//! - `local` and `sync` persist in a per-extension SQLite database (`extension-storage/<id>.db`, WAL mode).
//!   `sync` behaves like `local` with Chrome's stricter sync quotas until a Sync backend exists.
//! - `session` is stored strictly in memory and cleared when the browser restarts.

use crate::{ApiError, ExtensionEvent};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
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
    /// In-memory session map storing `(serialized_json, parsed_value)` to avoid
    /// re-serializing untouched entries on quota and byte-usage checks.
    session: BTreeMap<String, (String, Value)>,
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
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;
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

    fn get_sqlite_value(&self, area: StorageArea, key: &str) -> Result<Option<Value>, ApiError> {
        let raw_json: Option<String> = self
            .conn
            .query_row(
                "SELECT value_json FROM kv_store WHERE area = ?1 AND key = ?2",
                params![area.as_str(), key],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| ApiError::Storage(format!("failed to read key '{key}': {e}")))?;
        match raw_json {
            Some(json_str) => {
                let val: Value = serde_json::from_str(&json_str)
                    .map_err(|e| ApiError::Storage(format!("corrupt JSON for key '{key}': {e}")))?;
                Ok(Some(val))
            }
            None => Ok(None),
        }
    }

    fn load_sqlite_all(&self, area: StorageArea) -> Result<Map<String, Value>, ApiError> {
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

        let mut out = Map::new();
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
        let mut result = Map::new();

        match query {
            Value::Null => {
                if area == StorageArea::Session {
                    for (k, (_, v)) in &self.session {
                        result.insert(k.clone(), v.clone());
                    }
                } else {
                    result = self.load_sqlite_all(area)?;
                }
            }
            Value::String(key) => {
                let maybe_val = if area == StorageArea::Session {
                    self.session.get(key).map(|(_, v)| v.clone())
                } else {
                    self.get_sqlite_value(area, key)?
                };
                if let Some(val) = maybe_val {
                    result.insert(key.clone(), val);
                }
            }
            Value::Array(keys) => {
                for key_val in keys {
                    let key = key_val.as_str().ok_or_else(|| {
                        ApiError::InvalidArguments(
                            "storage.get key array must contain only strings".to_string(),
                        )
                    })?;
                    let maybe_val = if area == StorageArea::Session {
                        self.session.get(key).map(|(_, v)| v.clone())
                    } else {
                        self.get_sqlite_value(area, key)?
                    };
                    if let Some(val) = maybe_val {
                        result.insert(key.to_string(), val);
                    }
                }
            }
            Value::Object(defaults) => {
                for (key, default_val) in defaults {
                    let maybe_val = if area == StorageArea::Session {
                        self.session.get(key).map(|(_, v)| v.clone())
                    } else {
                        self.get_sqlite_value(area, key)?
                    };
                    result.insert(
                        key.clone(),
                        maybe_val.unwrap_or_else(|| default_val.clone()),
                    );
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
        let mut incoming_total: usize = 0;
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
            incoming_total = incoming_total.saturating_add(item_bytes);
            serialized.push((key.as_str(), val_json, val));
        }

        let total_limit = area.total_quota();

        if area == StorageArea::Session {
            let mut current_total: usize = 0;
            for (k, (v_json, _)) in &self.session {
                current_total = current_total
                    .saturating_add(k.len())
                    .saturating_add(v_json.len());
            }
            let mut replaced_bytes: usize = 0;
            for (key, _, _) in &serialized {
                if let Some((old_json, _)) = self.session.get(*key) {
                    replaced_bytes = replaced_bytes
                        .saturating_add(key.len())
                        .saturating_add(old_json.len());
                }
            }
            let projected_total = current_total
                .saturating_sub(replaced_bytes)
                .saturating_add(incoming_total);
            if projected_total > total_limit {
                return Err(ApiError::QuotaExceeded(format!(
                    "{} storage usage {projected_total} bytes exceeds quota ({total_limit} bytes)",
                    area.as_str()
                )));
            }

            let mut changes = Map::new();
            for (key, val_json, new_val) in serialized {
                let old_val = self.session.get(key).map(|(_, v)| v.clone());
                if old_val.as_ref() != Some(new_val) {
                    let mut change = Map::new();
                    if let Some(prev) = old_val {
                        change.insert("oldValue".to_string(), prev);
                    }
                    change.insert("newValue".to_string(), new_val.clone());
                    changes.insert(key.to_string(), Value::Object(change));
                }
                self.session
                    .insert(key.to_string(), (val_json, new_val.clone()));
            }
            return Ok(changes);
        }

        // Perform quota calculation, diffing, and writes inside a single IMMEDIATE transaction.
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| ApiError::Storage(format!("failed to start transaction: {e}")))?;

        let current_total_i64: i64 = tx
            .query_row(
                "SELECT COALESCE(SUM(LENGTH(CAST(key AS BLOB)) + LENGTH(CAST(value_json AS BLOB))), 0) \
                 FROM kv_store WHERE area = ?1",
                params![area.as_str()],
                |row| row.get(0),
            )
            .map_err(|e| ApiError::Storage(format!("failed to measure area usage: {e}")))?;
        let current_total = usize::try_from(current_total_i64).unwrap_or(usize::MAX);

        let mut replaced_bytes: usize = 0;
        let mut changes = Map::new();
        {
            let mut lookup = tx
                .prepare("SELECT value_json FROM kv_store WHERE area = ?1 AND key = ?2")
                .map_err(|e| ApiError::Storage(format!("failed to prepare lookup: {e}")))?;
            for (key, _, new_val) in &serialized {
                let existing_json: Option<String> = lookup
                    .query_row(params![area.as_str(), key], |row| row.get(0))
                    .optional()
                    .map_err(|e| ApiError::Storage(format!("failed to lookup key '{key}': {e}")))?;

                let old_val = match existing_json {
                    Some(raw) => {
                        replaced_bytes = replaced_bytes
                            .saturating_add(key.len())
                            .saturating_add(raw.len());
                        let parsed: Value = serde_json::from_str(&raw).map_err(|e| {
                            ApiError::Storage(format!("corrupt JSON for key '{key}': {e}"))
                        })?;
                        Some(parsed)
                    }
                    None => None,
                };

                if old_val.as_ref() != Some(*new_val) {
                    let mut change = Map::new();
                    if let Some(prev) = old_val {
                        change.insert("oldValue".to_string(), prev);
                    }
                    change.insert("newValue".to_string(), (*new_val).clone());
                    changes.insert((*key).to_string(), Value::Object(change));
                }
            }
        }

        let projected_total = current_total
            .saturating_sub(replaced_bytes)
            .saturating_add(incoming_total);
        if projected_total > total_limit {
            return Err(ApiError::QuotaExceeded(format!(
                "{} storage usage {projected_total} bytes exceeds quota ({total_limit} bytes)",
                area.as_str()
            )));
        }

        {
            let mut upsert = tx
                .prepare(
                    "INSERT OR REPLACE INTO kv_store (area, key, value_json) VALUES (?1, ?2, ?3)",
                )
                .map_err(|e| ApiError::Storage(format!("failed to prepare upsert: {e}")))?;
            for (key, val_json, _) in &serialized {
                upsert
                    .execute(params![area.as_str(), key, val_json])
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

        let mut seen: HashSet<&str> = HashSet::new();
        let unique_keys: Vec<&str> = keys
            .iter()
            .map(String::as_str)
            .filter(|k| seen.insert(*k))
            .collect();

        let mut changes = Map::new();

        if area == StorageArea::Session {
            for key in unique_keys {
                if let Some((_, old_val)) = self.session.remove(key) {
                    let mut change = Map::new();
                    change.insert("oldValue".to_string(), old_val);
                    changes.insert(key.to_string(), Value::Object(change));
                }
            }
            return Ok(changes);
        }

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| ApiError::Storage(format!("failed to start transaction: {e}")))?;
        {
            let mut lookup = tx
                .prepare("SELECT value_json FROM kv_store WHERE area = ?1 AND key = ?2")
                .map_err(|e| ApiError::Storage(format!("failed to prepare lookup: {e}")))?;
            let mut delete = tx
                .prepare("DELETE FROM kv_store WHERE area = ?1 AND key = ?2")
                .map_err(|e| ApiError::Storage(format!("failed to prepare delete: {e}")))?;

            for key in unique_keys {
                let existing_json: Option<String> = lookup
                    .query_row(params![area.as_str(), key], |row| row.get(0))
                    .optional()
                    .map_err(|e| ApiError::Storage(format!("failed to lookup key '{key}': {e}")))?;
                if let Some(raw) = existing_json {
                    let old_val: Value = serde_json::from_str(&raw).map_err(|e| {
                        ApiError::Storage(format!("corrupt JSON for key '{key}': {e}"))
                    })?;
                    delete.execute(params![area.as_str(), key]).map_err(|e| {
                        ApiError::Storage(format!("failed to delete key '{key}': {e}"))
                    })?;
                    let mut change = Map::new();
                    change.insert("oldValue".to_string(), old_val);
                    changes.insert(key.to_string(), Value::Object(change));
                }
            }
        }
        tx.commit()
            .map_err(|e| ApiError::Storage(format!("failed to commit transaction: {e}")))?;

        Ok(changes)
    }

    /// Clear all keys in `area`, returning `{ key: { oldValue } }` for every removed key.
    pub fn clear(&mut self, area: StorageArea) -> Result<Map<String, Value>, ApiError> {
        let mut changes = Map::new();

        if area == StorageArea::Session {
            let drained = std::mem::take(&mut self.session);
            for (key, (_, old_val)) in drained {
                let mut change = Map::new();
                change.insert("oldValue".to_string(), old_val);
                changes.insert(key, Value::Object(change));
            }
            return Ok(changes);
        }

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| ApiError::Storage(format!("failed to start transaction: {e}")))?;
        {
            let mut stmt = tx
                .prepare("SELECT key, value_json FROM kv_store WHERE area = ?1")
                .map_err(|e| ApiError::Storage(format!("failed to prepare clear read: {e}")))?;
            let rows = stmt
                .query_map(params![area.as_str()], |row| {
                    let key: String = row.get(0)?;
                    let raw: String = row.get(1)?;
                    Ok((key, raw))
                })
                .map_err(|e| ApiError::Storage(format!("failed to read area for clear: {e}")))?;

            for row in rows {
                let (key, raw) =
                    row.map_err(|e| ApiError::Storage(format!("failed to read row: {e}")))?;
                let old_val: Value = serde_json::from_str(&raw)
                    .map_err(|e| ApiError::Storage(format!("corrupt JSON for key '{key}': {e}")))?;
                let mut change = Map::new();
                change.insert("oldValue".to_string(), old_val);
                changes.insert(key, Value::Object(change));
            }
        }

        if !changes.is_empty() {
            tx.execute(
                "DELETE FROM kv_store WHERE area = ?1",
                params![area.as_str()],
            )
            .map_err(|e| ApiError::Storage(format!("failed to clear area: {e}")))?;
        }
        tx.commit()
            .map_err(|e| ApiError::Storage(format!("failed to commit clear transaction: {e}")))?;

        Ok(changes)
    }

    /// Compute UTF-8 serialized byte usage (`key.len() + json.len()`) for `null`, a key, or a key list.
    pub fn get_bytes_in_use(&self, area: StorageArea, query: &Value) -> Result<usize, ApiError> {
        if area == StorageArea::Session {
            let mut total: usize = 0;
            match query {
                Value::Null => {
                    for (k, (v_json, _)) in &self.session {
                        total = total.saturating_add(k.len()).saturating_add(v_json.len());
                    }
                }
                Value::String(key) => {
                    if let Some((v_json, _)) = self.session.get(key) {
                        total = key.len().saturating_add(v_json.len());
                    }
                }
                Value::Array(keys) => {
                    let mut seen: HashSet<&str> = HashSet::new();
                    for key_val in keys {
                        let key = key_val.as_str().ok_or_else(|| {
                            ApiError::InvalidArguments(
                                "storage.getBytesInUse key array must contain only strings"
                                    .to_string(),
                            )
                        })?;
                        if seen.insert(key) {
                            if let Some((v_json, _)) = self.session.get(key) {
                                total =
                                    total.saturating_add(key.len()).saturating_add(v_json.len());
                            }
                        }
                    }
                }
                _ => {
                    return Err(ApiError::InvalidArguments(
                        "storage.getBytesInUse expects null, string, or string[]".to_string(),
                    ));
                }
            }
            return Ok(total);
        }

        match query {
            Value::Null => {
                let sum_i64: i64 = self
                    .conn
                    .query_row(
                        "SELECT COALESCE(SUM(LENGTH(CAST(key AS BLOB)) + LENGTH(CAST(value_json AS BLOB))), 0) \
                         FROM kv_store WHERE area = ?1",
                        params![area.as_str()],
                        |row| row.get(0),
                    )
                    .map_err(|e| ApiError::Storage(format!("failed to measure bytes in use: {e}")))?;
                Ok(usize::try_from(sum_i64).unwrap_or(usize::MAX))
            }
            Value::String(key) => {
                let bytes_opt: Option<i64> = self
                    .conn
                    .query_row(
                        "SELECT LENGTH(CAST(key AS BLOB)) + LENGTH(CAST(value_json AS BLOB)) \
                         FROM kv_store WHERE area = ?1 AND key = ?2",
                        params![area.as_str(), key],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(|e| {
                        ApiError::Storage(format!("failed to measure key '{key}': {e}"))
                    })?;
                Ok(bytes_opt.and_then(|v| usize::try_from(v).ok()).unwrap_or(0))
            }
            Value::Array(keys) => {
                let mut stmt = self
                    .conn
                    .prepare(
                        "SELECT LENGTH(CAST(key AS BLOB)) + LENGTH(CAST(value_json AS BLOB)) \
                         FROM kv_store WHERE area = ?1 AND key = ?2",
                    )
                    .map_err(|e| {
                        ApiError::Storage(format!("failed to prepare size lookup: {e}"))
                    })?;
                let mut seen: HashSet<&str> = HashSet::new();
                let mut total: usize = 0;
                for key_val in keys {
                    let key = key_val.as_str().ok_or_else(|| {
                        ApiError::InvalidArguments(
                            "storage.getBytesInUse key array must contain only strings".to_string(),
                        )
                    })?;
                    if seen.insert(key) {
                        let bytes_opt: Option<i64> = stmt
                            .query_row(params![area.as_str(), key], |row| row.get(0))
                            .optional()
                            .map_err(|e| {
                                ApiError::Storage(format!("failed to measure key '{key}': {e}"))
                            })?;
                        if let Some(b) = bytes_opt.and_then(|v| usize::try_from(v).ok()) {
                            total = total.saturating_add(b);
                        }
                    }
                }
                Ok(total)
            }
            _ => Err(ApiError::InvalidArguments(
                "storage.getBytesInUse expects null, string, or string[]".to_string(),
            )),
        }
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

    if method == "clear" {
        match args {
            Value::Null => {}
            Value::Array(arr) if arr.is_empty() => {}
            _ => {
                return Err(ApiError::InvalidArguments(format!(
                    "storage.{area_name}.clear takes no arguments"
                )));
            }
        }
        let changes = storage.clear(area)?;
        let events = build_change_events(ext_id, area, changes);
        return Ok((Value::Null, events));
    }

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
    fn test_local_set_overwrite_defaults_remove_clear_and_changes() {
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

        // Overwriting with a different value emits both oldValue and newValue
        let (_, overwrite_events) = handle_storage_call(
            ext_id,
            &mut storage,
            "local",
            "set",
            &json!([{ "count": 2 }]),
        )
        .expect("overwrite count");
        assert_eq!(overwrite_events.len(), 1);
        assert_eq!(
            overwrite_events[0].args[0]["count"],
            json!({ "oldValue": 1, "newValue": 2 })
        );

        // Setting identical value must NOT emit storage.onChanged
        let (_, noop_events) = handle_storage_call(
            ext_id,
            &mut storage,
            "local",
            "set",
            &json!([{ "count": 2 }]),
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

        // Clear with unexpected arguments must be rejected
        assert!(matches!(
            handle_storage_call(ext_id, &mut storage, "local", "clear", &json!(["count"])),
            Err(ApiError::InvalidArguments(_))
        ));

        // Clear remaining keys
        let (_, clear_events) =
            handle_storage_call(ext_id, &mut storage, "local", "clear", &json!([])).expect("clear");
        assert_eq!(clear_events.len(), 1);
        assert_eq!(
            clear_events[0].args[0],
            json!({ "count": { "oldValue": 2 } })
        );

        // Clearing empty area emits no event
        let (_, empty_clear) =
            handle_storage_call(ext_id, &mut storage, "local", "clear", &json!([]))
                .expect("clear empty");
        assert!(empty_clear.is_empty());
    }

    #[test]
    fn test_sqlite_persistence_area_isolation_and_session_volatility() {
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
                &json!([{ "shared_key": "local_val" }]),
            )
            .expect("set local");
            handle_storage_call(
                ext_id,
                &mut storage,
                "sync",
                "set",
                &json!([{ "shared_key": "sync_val" }]),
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

        // Reopen database: local and sync remain isolated and persisted, session is empty
        let mut reopened = ExtensionStorage::open_file(&db_path).expect("reopen file db");
        let (local_all, _) =
            handle_storage_call(ext_id, &mut reopened, "local", "get", &json!([null]))
                .expect("get local");
        assert_eq!(local_all, json!({ "shared_key": "local_val" }));

        let (sync_all, _) =
            handle_storage_call(ext_id, &mut reopened, "sync", "get", &json!([null]))
                .expect("get sync");
        assert_eq!(sync_all, json!({ "shared_key": "sync_val" }));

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
        storage
            .set(StorageArea::Session, &items)
            .expect("set session a");

        for area in [StorageArea::Local, StorageArea::Session] {
            let single = storage
                .get_bytes_in_use(area, &json!("a"))
                .expect("single key");
            let dup = storage
                .get_bytes_in_use(area, &json!(["a", "a"]))
                .expect("duplicate keys");
            assert_eq!(single, 4); // "a" (1) + "123" (3)
            assert_eq!(dup, single);
        }
    }
}
