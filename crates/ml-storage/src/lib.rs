//! Profile storage, SQLite schema migrations, and user data persistence for Moonlight.
//!
//! Provides transactional profile-scoped storage for:
//! - Browsing history (`history`, `history_visits`)
//! - Bookmarks and bookmark folders (`bookmarks`)
//! - Download state and metrics (`downloads`)

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;
use url::Url;

/// Storage subsystem error variants.
#[derive(Debug, Error)]
pub enum StorageError {
    #[error("SQLite database error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("Schema migration error: {0}")]
    Migration(String),

    #[error("Invalid URL in stored record: {0}")]
    InvalidUrl(String),

    #[error("Storage mutex poisoned")]
    Poisoned,
}

/// A stored browser history entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: i64,
    pub url: String,
    pub title: String,
    pub visit_count: u32,
    pub last_visit_time: i64,
}

/// A stored bookmark or bookmark folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookmarkEntry {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub title: String,
    pub url: Option<String>,
    pub is_folder: bool,
    pub position: u32,
    pub created_at: i64,
}

/// Download transfer status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DownloadStatus {
    InProgress,
    Completed,
    Failed,
    Cancelled,
}

impl DownloadStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

impl FromStr for DownloadStatus {
    type Err = std::convert::Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => Self::InProgress,
        })
    }
}

/// A tracked browser download entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadEntry {
    pub id: i64,
    pub url: String,
    pub target_path: String,
    pub total_bytes: u64,
    pub received_bytes: u64,
    pub status: DownloadStatus,
    pub start_time: i64,
    pub end_time: Option<i64>,
}

/// Manager maintaining an SQLite database connection for profile data.
#[derive(Clone)]
pub struct StorageManager {
    conn: Arc<Mutex<Connection>>,
}

fn current_time_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl StorageManager {
    /// Open or create an in-memory database (ideal for private browsing and testing).
    pub fn in_memory() -> Result<Self, StorageError> {
        let conn = Connection::open_in_memory()?;
        let manager = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        manager.apply_migrations()?;
        Ok(manager)
    }

    /// Open or create an SQLite database file at `path`.
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self, StorageError> {
        if let Some(parent) = path.as_ref().parent() {
            std::fs::create_dir_all(parent).map_err(|e| StorageError::Migration(e.to_string()))?;
        }
        let conn = Connection::open(path)?;
        let manager = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        manager.apply_migrations()?;
        Ok(manager)
    }

    /// Apply incremental schema migrations.
    fn apply_migrations(&self) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Poisoned)?;

        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA journal_mode = WAL;
             CREATE TABLE IF NOT EXISTS schema_migrations (
                 version INTEGER PRIMARY KEY
             );",
        )?;

        let current_version: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);

        if current_version < 1 {
            conn.execute_batch(
                "BEGIN;
                 CREATE TABLE IF NOT EXISTS history (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     url TEXT NOT NULL UNIQUE,
                     title TEXT NOT NULL,
                     visit_count INTEGER NOT NULL DEFAULT 1,
                     last_visit_time INTEGER NOT NULL
                 );

                 CREATE TABLE IF NOT EXISTS history_visits (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     history_id INTEGER NOT NULL REFERENCES history(id) ON DELETE CASCADE,
                     visit_time INTEGER NOT NULL
                 );

                 CREATE INDEX IF NOT EXISTS idx_history_url ON history(url);
                 CREATE INDEX IF NOT EXISTS idx_history_time ON history(last_visit_time);
                 CREATE INDEX IF NOT EXISTS idx_history_visits_time ON history_visits(visit_time);

                 CREATE TABLE IF NOT EXISTS bookmarks (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     parent_id INTEGER REFERENCES bookmarks(id) ON DELETE CASCADE,
                     title TEXT NOT NULL,
                     url TEXT,
                     is_folder INTEGER NOT NULL DEFAULT 0,
                     position INTEGER NOT NULL DEFAULT 0,
                     created_at INTEGER NOT NULL
                 );

                 CREATE INDEX IF NOT EXISTS idx_bookmarks_parent ON bookmarks(parent_id);

                 CREATE TABLE IF NOT EXISTS downloads (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     url TEXT NOT NULL,
                     target_path TEXT NOT NULL,
                     total_bytes INTEGER NOT NULL DEFAULT 0,
                     received_bytes INTEGER NOT NULL DEFAULT 0,
                     status TEXT NOT NULL,
                     start_time INTEGER NOT NULL,
                     end_time INTEGER
                 );

                 CREATE INDEX IF NOT EXISTS idx_downloads_start ON downloads(start_time);

                 INSERT INTO schema_migrations (version) VALUES (1);
                 COMMIT;",
            )?;
        }

        Ok(())
    }

    // ==========================================
    // History API
    // ==========================================

    /// Record a visit to a URL, updating visit count and timestamp.
    pub fn record_visit(&self, url: &Url, title: &str) -> Result<HistoryEntry, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Poisoned)?;
        let now = current_time_ms();
        let url_str = url.as_str();

        conn.execute(
            "INSERT INTO history (url, title, visit_count, last_visit_time)
             VALUES (?1, ?2, 1, ?3)
             ON CONFLICT(url) DO UPDATE SET
                 title = CASE WHEN ?2 != '' THEN ?2 ELSE history.title END,
                 visit_count = history.visit_count + 1,
                 last_visit_time = ?3;",
            params![url_str, title, now],
        )?;

        let history_id: i64 = conn.query_row(
            "SELECT id, visit_count FROM history WHERE url = ?1",
            params![url_str],
            |row| row.get(0),
        )?;

        conn.execute(
            "INSERT INTO history_visits (history_id, visit_time) VALUES (?1, ?2);",
            params![history_id, now],
        )?;

        self.get_history_entry_by_id_locked(&conn, history_id)
    }

    fn get_history_entry_by_id_locked(
        &self,
        conn: &Connection,
        id: i64,
    ) -> Result<HistoryEntry, StorageError> {
        conn.query_row(
            "SELECT id, url, title, visit_count, last_visit_time FROM history WHERE id = ?1",
            params![id],
            |row| {
                Ok(HistoryEntry {
                    id: row.get(0)?,
                    url: row.get(1)?,
                    title: row.get(2)?,
                    visit_count: row.get(3)?,
                    last_visit_time: row.get(4)?,
                })
            },
        )
        .map_err(StorageError::Sqlite)
    }

    /// Retrieve the most recently visited history entries.
    pub fn recent_history(&self, limit: usize) -> Result<Vec<HistoryEntry>, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Poisoned)?;
        let mut stmt = conn.prepare(
            "SELECT id, url, title, visit_count, last_visit_time
             FROM history
             ORDER BY last_visit_time DESC
             LIMIT ?1",
        )?;

        let entries = stmt
            .query_map(params![limit as i64], |row| {
                Ok(HistoryEntry {
                    id: row.get(0)?,
                    url: row.get(1)?,
                    title: row.get(2)?,
                    visit_count: row.get(3)?,
                    last_visit_time: row.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(entries)
    }

    /// Search history entries by URL or title matching `query`.
    pub fn search_history(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<HistoryEntry>, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Poisoned)?;
        let pattern = format!("%{query}%");
        let mut stmt = conn.prepare(
            "SELECT id, url, title, visit_count, last_visit_time
             FROM history
             WHERE url LIKE ?1 OR title LIKE ?1
             ORDER BY last_visit_time DESC
             LIMIT ?2",
        )?;

        let entries = stmt
            .query_map(params![pattern, limit as i64], |row| {
                Ok(HistoryEntry {
                    id: row.get(0)?,
                    url: row.get(1)?,
                    title: row.get(2)?,
                    visit_count: row.get(3)?,
                    last_visit_time: row.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(entries)
    }

    /// Clear history records within an optional time range (in ms since UNIX epoch).
    pub fn clear_history(
        &self,
        from_ms: Option<i64>,
        to_ms: Option<i64>,
    ) -> Result<usize, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Poisoned)?;
        let from = from_ms.unwrap_or(0);
        let to = to_ms.unwrap_or(i64::MAX);

        let count = conn.execute(
            "DELETE FROM history_visits WHERE visit_time >= ?1 AND visit_time <= ?2",
            params![from, to],
        )?;

        // Remove history records that no longer have any visits
        conn.execute(
            "DELETE FROM history WHERE id NOT IN (SELECT DISTINCT history_id FROM history_visits)",
            [],
        )?;

        Ok(count)
    }

    /// Delete a single history entry by its ID.
    pub fn delete_history_entry(&self, id: i64) -> Result<bool, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Poisoned)?;
        let rows = conn.execute("DELETE FROM history WHERE id = ?1", params![id])?;
        Ok(rows > 0)
    }

    // ==========================================
    // Bookmarks API
    // ==========================================

    /// Add a bookmark entry.
    pub fn add_bookmark(
        &self,
        parent_id: Option<i64>,
        title: &str,
        url: Option<&Url>,
    ) -> Result<BookmarkEntry, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Poisoned)?;
        let now = current_time_ms();
        let is_folder = url.is_none();
        let url_str = url.map(|u| u.as_str().to_string());

        let pos: u32 = conn
            .query_row(
                "SELECT COALESCE(MAX(position), 0) + 1 FROM bookmarks WHERE parent_id IS ?1",
                params![parent_id],
                |row| row.get(0),
            )
            .unwrap_or(1);

        conn.execute(
            "INSERT INTO bookmarks (parent_id, title, url, is_folder, position, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![parent_id, title, url_str, is_folder as i32, pos, now],
        )?;

        let id = conn.last_insert_rowid();
        Ok(BookmarkEntry {
            id,
            parent_id,
            title: title.to_string(),
            url: url_str,
            is_folder,
            position: pos,
            created_at: now,
        })
    }

    /// Create a bookmark folder.
    pub fn create_folder(
        &self,
        parent_id: Option<i64>,
        title: &str,
    ) -> Result<BookmarkEntry, StorageError> {
        self.add_bookmark(parent_id, title, None)
    }

    /// List bookmarks in a given folder (or root if `parent_id` is None).
    pub fn list_bookmarks(
        &self,
        parent_id: Option<i64>,
    ) -> Result<Vec<BookmarkEntry>, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Poisoned)?;
        let mut stmt = conn.prepare(
            "SELECT id, parent_id, title, url, is_folder, position, created_at
             FROM bookmarks
             WHERE parent_id IS ?1
             ORDER BY position ASC",
        )?;

        let entries = stmt
            .query_map(params![parent_id], |row| {
                Ok(BookmarkEntry {
                    id: row.get(0)?,
                    parent_id: row.get(1)?,
                    title: row.get(2)?,
                    url: row.get(3)?,
                    is_folder: row.get::<_, i32>(4)? != 0,
                    position: row.get(5)?,
                    created_at: row.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(entries)
    }

    /// Search bookmarks by title or URL matching `query`.
    pub fn search_bookmarks(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<BookmarkEntry>, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Poisoned)?;
        let pattern = format!("%{query}%");
        let mut stmt = conn.prepare(
            "SELECT id, parent_id, title, url, is_folder, position, created_at
             FROM bookmarks
             WHERE (title LIKE ?1 OR url LIKE ?1) AND is_folder = 0
             ORDER BY position ASC
             LIMIT ?2",
        )?;

        let entries = stmt
            .query_map(params![pattern, limit as i64], |row| {
                Ok(BookmarkEntry {
                    id: row.get(0)?,
                    parent_id: row.get(1)?,
                    title: row.get(2)?,
                    url: row.get(3)?,
                    is_folder: row.get::<_, i32>(4)? != 0,
                    position: row.get(5)?,
                    created_at: row.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(entries)
    }

    /// Delete a bookmark or bookmark folder by its ID.
    pub fn delete_bookmark(&self, id: i64) -> Result<bool, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Poisoned)?;
        let rows = conn.execute("DELETE FROM bookmarks WHERE id = ?1", params![id])?;
        Ok(rows > 0)
    }

    // ==========================================
    // Downloads API
    // ==========================================

    /// Record a newly initiated download.
    pub fn record_download(
        &self,
        url: &Url,
        target_path: &str,
        total_bytes: u64,
    ) -> Result<DownloadEntry, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Poisoned)?;
        let now = current_time_ms();
        let status = DownloadStatus::InProgress;

        conn.execute(
            "INSERT INTO downloads (url, target_path, total_bytes, received_bytes, status, start_time)
             VALUES (?1, ?2, ?3, 0, ?4, ?5)",
            params![url.as_str(), target_path, total_bytes as i64, status.as_str(), now],
        )?;

        let id = conn.last_insert_rowid();
        Ok(DownloadEntry {
            id,
            url: url.as_str().to_string(),
            target_path: target_path.to_string(),
            total_bytes,
            received_bytes: 0,
            status,
            start_time: now,
            end_time: None,
        })
    }

    /// Update received bytes and status of an active download.
    pub fn update_download_progress(
        &self,
        id: i64,
        received_bytes: u64,
        status: DownloadStatus,
    ) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Poisoned)?;
        let end_time = match status {
            DownloadStatus::Completed | DownloadStatus::Failed | DownloadStatus::Cancelled => {
                Some(current_time_ms())
            }
            DownloadStatus::InProgress => None,
        };

        conn.execute(
            "UPDATE downloads
             SET received_bytes = ?1, status = ?2, end_time = COALESCE(?3, end_time)
             WHERE id = ?4",
            params![received_bytes as i64, status.as_str(), end_time, id],
        )?;

        Ok(())
    }

    /// Retrieve the most recent downloads.
    pub fn list_downloads(&self, limit: usize) -> Result<Vec<DownloadEntry>, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Poisoned)?;
        let mut stmt = conn.prepare(
            "SELECT id, url, target_path, total_bytes, received_bytes, status, start_time, end_time
             FROM downloads
             ORDER BY start_time DESC
             LIMIT ?1",
        )?;

        let entries = stmt
            .query_map(params![limit as i64], |row| {
                let status_str: String = row.get(5)?;
                Ok(DownloadEntry {
                    id: row.get(0)?,
                    url: row.get(1)?,
                    target_path: row.get(2)?,
                    total_bytes: row.get::<_, i64>(3)? as u64,
                    received_bytes: row.get::<_, i64>(4)? as u64,
                    status: status_str.parse().unwrap_or(DownloadStatus::InProgress),
                    start_time: row.get(6)?,
                    end_time: row.get(7)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_in_memory_initialization_and_migrations() {
        let storage = StorageManager::in_memory().expect("in-memory db must initialize");
        let conn = storage.conn.lock().unwrap();
        let version: i64 = conn
            .query_row(
                "SELECT version FROM schema_migrations ORDER BY version DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .expect("migration version must exist");
        assert_eq!(version, 1);
    }

    #[test]
    fn test_history_record_and_search() {
        let storage = StorageManager::in_memory().unwrap();
        let url1 = Url::parse("https://rust-lang.org/").unwrap();
        let url2 = Url::parse("https://crates.io/").unwrap();

        let entry1 = storage.record_visit(&url1, "Rust Programming").unwrap();
        assert_eq!(entry1.visit_count, 1);
        assert_eq!(entry1.title, "Rust Programming");

        // Visiting again should increment visit count
        let entry1_revisit = storage.record_visit(&url1, "Rust Language").unwrap();
        assert_eq!(entry1_revisit.visit_count, 2);
        assert_eq!(entry1_revisit.title, "Rust Language");

        let _entry2 = storage
            .record_visit(&url2, "Crates Package Registry")
            .unwrap();

        let recent = storage.recent_history(10).unwrap();
        assert_eq!(recent.len(), 2);

        let search = storage.search_history("crates", 10).unwrap();
        assert_eq!(search.len(), 1);
        assert_eq!(search[0].url, "https://crates.io/");

        assert!(storage.delete_history_entry(entry1.id).unwrap());
        assert_eq!(storage.recent_history(10).unwrap().len(), 1);
    }

    #[test]
    fn test_history_clear_range() {
        let storage = StorageManager::in_memory().unwrap();
        let url = Url::parse("https://example.com/").unwrap();

        let entry = storage.record_visit(&url, "Example").unwrap();
        assert_eq!(storage.recent_history(10).unwrap().len(), 1);

        let deleted = storage
            .clear_history(
                Some(entry.last_visit_time - 1000),
                Some(entry.last_visit_time + 1000),
            )
            .unwrap();
        assert_eq!(deleted, 1);
        assert_eq!(storage.recent_history(10).unwrap().len(), 0);
    }

    #[test]
    fn test_bookmarks_folders_and_hierarchy() {
        let storage = StorageManager::in_memory().unwrap();
        let folder = storage.create_folder(None, "Dev").unwrap();
        assert!(folder.is_folder);

        let url = Url::parse("https://github.com/").unwrap();
        let bm = storage
            .add_bookmark(Some(folder.id), "GitHub", Some(&url))
            .unwrap();
        assert!(!bm.is_folder);
        assert_eq!(bm.parent_id, Some(folder.id));

        let folder_items = storage.list_bookmarks(Some(folder.id)).unwrap();
        assert_eq!(folder_items.len(), 1);
        assert_eq!(folder_items[0].title, "GitHub");

        let search = storage.search_bookmarks("git", 10).unwrap();
        assert_eq!(search.len(), 1);
        assert_eq!(search[0].title, "GitHub");

        // Deleting folder cascades to bookmark
        assert!(storage.delete_bookmark(folder.id).unwrap());
        assert_eq!(storage.list_bookmarks(Some(folder.id)).unwrap().len(), 0);
    }

    #[test]
    fn test_downloads_tracking() {
        let storage = StorageManager::in_memory().unwrap();
        let url = Url::parse("https://example.com/file.zip").unwrap();

        let dl = storage
            .record_download(&url, "/tmp/file.zip", 10_000)
            .unwrap();
        assert_eq!(dl.status, DownloadStatus::InProgress);
        assert_eq!(dl.received_bytes, 0);

        storage
            .update_download_progress(dl.id, 5_000, DownloadStatus::InProgress)
            .unwrap();
        let list = storage.list_downloads(10).unwrap();
        assert_eq!(list[0].received_bytes, 5_000);
        assert_eq!(list[0].status, DownloadStatus::InProgress);

        storage
            .update_download_progress(dl.id, 10_000, DownloadStatus::Completed)
            .unwrap();
        let list = storage.list_downloads(10).unwrap();
        assert_eq!(list[0].received_bytes, 10_000);
        assert_eq!(list[0].status, DownloadStatus::Completed);
        assert!(list[0].end_time.is_some());
    }
}
