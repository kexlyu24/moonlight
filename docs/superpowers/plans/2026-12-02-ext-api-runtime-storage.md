# `ml-ext-api` Core Dispatcher, `chrome.runtime`, and `chrome.storage` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Implement the permission-enforcing `ApiDispatcher`, `chrome.runtime` namespace, and SQLite-backed `chrome.storage` namespace (`local`, `sync`, `session`, `onChanged`) in `crates/ml-ext-api`.

**Architecture:** `crates/ml-ext-api` splits cleanly into three files: `lib.rs` (RPC call/response/event types, `ExtensionContext`, and `ApiDispatcher`), `runtime.rs` (`runtime.getId`, `runtime.getManifest`, `runtime.getURL`, `runtime.sendMessage`), and `storage.rs` (`ExtensionStorage` with WAL SQLite for `local`/`sync`, in-memory `BTreeMap` for `session`, quota enforcement, and `storage.onChanged` diff generation).

**Tech Stack:** Rust, `ml-ext`, `rusqlite` (bundled), `serde`, `serde_json`, `thiserror`, `tempfile` (dev-dep). All already pinned in workspace `Cargo.toml` and `Cargo.lock`.

**Spec:** `docs/superpowers/specs/2026-12-02-ext-api-runtime-storage-design.md`, `docs/03-chrome-extension-spec.md`.

## Global Constraints

- **Language:** English only for all code, comments, docs, and commits.
- **Engine boundary:** `crates/ml-ext-api` MUST NOT depend on `servo`.
- **Security:** Every `chrome.storage.*` call MUST be permission-checked via `PermissionGate::check_api("storage")` in Rust. Zero `unwrap()` or `expect()` on any untrusted input path (JSON args, paths, keys, DB values).
- **License:** MPL-2.0 compatible (`cargo deny check` on GitHub CI).
- **Compilation & Testing:** **GitHub Actions CI ONLY** — do NOT run local `cargo build`, `cargo clippy`, `cargo test`, or `cargo nextest` on the low-spec VPS. Format with `rustfmt --edition 2021` and verify all builds/tests on GitHub Actions CI.
- **Convention:** Conventional Commits (`feat(ext-api): ...`, `docs: ...`). Update the API matrix in `docs/03-chrome-extension-spec.md` and checklists in `docs/05-roadmap.md` and `docs/06-engineering-handbook.md`. Flag `crates/ml-ext-api` permission checks in the PR description per `AGENTS.md`.

## Review Focus

1. **Permission enforcement bypass attempt:** Calling any `storage.local.*`, `storage.sync.*`, or `storage.session.*` method for an extension whose manifest omits `"storage"` MUST fail with `ApiError::PermissionDenied` without mutating or reading storage.
2. **Unchanged value no-op on `storage.onChanged`:** Calling `storage.local.set({ "k": 1 })` when `"k"` is already `1` MUST NOT emit a spurious `storage.onChanged` event.
3. **`runtime.getURL` path traversal & scheme injection:** Inputs like `"../secret"`, `"/a/../../b"`, `"https://evil.com"`, `"foo\\bar"`, or `"a\0b"` MUST return `Err(ApiError::InvalidArguments(_))`.
4. **Storage quota enforcement & transactional rollback:** A `storage.sync.set` item exceeding 8,192 bytes or batch exceeding 102,400 bytes MUST return `Err(ApiError::QuotaExceeded(_))` and leave prior stored keys completely unchanged (no partial writes).
5. **SQLite persistence vs `session` volatility:** Reopening `ExtensionStorage::open_file(db_path)` MUST retain `local` and `sync` keys while starting with an empty `session` area, and separate extensions MUST remain isolated.

---

### Task 1: Wire workspace dependencies in `crates/ml-ext-api/Cargo.toml`

**Files:**
- Modify: `crates/ml-ext-api/Cargo.toml`

**Interfaces:**
- Consumes: workspace `ml-ext`, `rusqlite`, `serde`, `serde_json`, `thiserror`, `tempfile` (dev)

- [ ] **Step 1: Add dependencies to `crates/ml-ext-api/Cargo.toml`**
- [ ] **Step 2: Refresh `Cargo.lock` if needed with `cargo metadata --format-version 1 > /dev/null` (metadata-only, zero compilation)**
- [ ] **Step 3: Commit (`build(ext-api): add storage and serialization dependencies to ml-ext-api`)**

---

### Task 2: Implement `chrome.runtime` handler (`crates/ml-ext-api/src/runtime.rs`)

**Files:**
- Create: `crates/ml-ext-api/src/runtime.rs`

**Interfaces:**
- Produces:
  ```rust
  pub fn normalize_extension_url(ext_id: &str, raw_path: &str) -> Result<String, ApiError>;
  pub(crate) fn handle_runtime_call(
      ext_id: &str,
      ctx_id: u64,
      manifest: &ManifestV3,
      method: &str,
      args: &serde_json::Value,
  ) -> Result<(serde_json::Value, Vec<ExtensionEvent>), ApiError>;
  ```

- [ ] **Step 1: Implement `normalize_extension_url` rejecting `..`, `\`, NUL, `:` (scheme injection), and building `chrome-extension://<ext_id>/<path>`**
- [ ] **Step 2: Implement `handle_runtime_call` for `getId`, `getManifest`, `getURL`, `sendMessage`**
- [ ] **Step 3: Add unit tests for valid URLs, leading slashes, traversal/scheme rejection, `getManifest`, and `sendMessage` event emission**

---

### Task 3: Implement SQLite-backed `chrome.storage` (`crates/ml-ext-api/src/storage.rs`)

**Files:**
- Create: `crates/ml-ext-api/src/storage.rs`

**Interfaces:**
- Produces:
  ```rust
  pub const LOCAL_QUOTA_BYTES: usize = 10 * 1024 * 1024;
  pub const SESSION_QUOTA_BYTES: usize = 10 * 1024 * 1024;
  pub const SYNC_QUOTA_BYTES: usize = 102_400;
  pub const SYNC_QUOTA_BYTES_PER_ITEM: usize = 8_192;

  #[derive(Debug, Clone, Copy, PartialEq, Eq)]
  pub enum StorageArea { Local, Sync, Session }

  pub struct ExtensionStorage { ... }

  impl ExtensionStorage {
      pub fn open_file(path: &Path) -> Result<Self, ApiError>;
      pub fn open_in_memory() -> Result<Self, ApiError>;
      pub fn get(&self, area: StorageArea, query: &Value) -> Result<Value, ApiError>;
      pub fn set(&mut self, area: StorageArea, items: &Map<String, Value>) -> Result<Map<String, Value>, ApiError>;
      pub fn remove(&mut self, area: StorageArea, keys: &[String]) -> Result<Map<String, Value>, ApiError>;
      pub fn clear(&mut self, area: StorageArea) -> Result<Map<String, Value>, ApiError>;
      pub fn get_bytes_in_use(&self, area: StorageArea, query: &Value) -> Result<usize, ApiError>;
  }

  pub(crate) fn handle_storage_call(
      ext_id: &str,
      storage: &mut ExtensionStorage,
      area_name: &str,
      method: &str,
      args: &serde_json::Value,
  ) -> Result<(serde_json::Value, Vec<ExtensionEvent>), ApiError>;
  ```

- [ ] **Step 1: Implement WAL SQLite initialization (`kv_store(area, key, value_json)`) + in-memory `session` map**
- [ ] **Step 2: Implement `get` (null/string/array/object-with-defaults), transactional `set` (with pre-write quota validation + change diffing), `remove`, `clear`, and `get_bytes_in_use`**
- [ ] **Step 3: Emit `storage.onChanged` `[changes, area_name]` ONLY when `changes` is non-empty**
- [ ] **Step 4: Add unit tests for `local`/`sync`/`session`, persistence across reopen, defaults, unchanged no-op, `remove`/`clear` diffs, and `sync` 8 KiB / 100 KiB quota rollback**

---

### Task 4: Implement `ApiDispatcher` & `ExtensionContext` (`crates/ml-ext-api/src/lib.rs`)

**Files:**
- Modify: `crates/ml-ext-api/src/lib.rs`

**Interfaces:**
- Consumes: `runtime::handle_runtime_call`, `storage::handle_storage_call`, `ml_ext::{ManifestV3, PermissionGate, PermissionDenied}`
- Produces:
  ```rust
  pub struct ApiCall { pub ext_id: String, pub ctx_id: u64, pub api: String, pub args: serde_json::Value, pub call_id: u64 }
  pub struct ExtensionEvent { pub ext_id: String, pub event_name: String, pub args: Vec<serde_json::Value> }
  pub struct ApiDispatchOutput { pub call_id: u64, pub result: Result<serde_json::Value, ApiError>, pub events: Vec<ExtensionEvent> }
  pub struct ExtensionContext { ... }
  pub struct ApiDispatcher { ... }
  impl ApiDispatcher {
      pub fn new() -> Self;
      pub fn register_extension(&mut self, ctx: ExtensionContext);
      pub fn unregister_extension(&mut self, ext_id: &str) -> bool;
      pub fn dispatch(&mut self, call: &ApiCall) -> ApiDispatchOutput;
  }
  ```

- [ ] **Step 1: Implement `ApiDispatcher::dispatch` checking extension registration and calling `ctx.permissions.check_api("storage")` before any `storage.*` call**
- [ ] **Step 2: Add integration unit tests covering permission denial when `"storage"` is absent, full `runtime.*` and `storage.*` round-trips, cross-extension isolation, and unknown API rejection**
- [ ] **Step 3: Format with `rustfmt --edition 2021` and commit**

---

### Task 5: Documentation fulfillment & GitHub CI verification

**Files:**
- Modify: `docs/03-chrome-extension-spec.md` (API matrix implementation status for `runtime` and `storage`)
- Modify: `docs/05-roadmap.md` (Phase F2 checklist)
- Modify: `docs/06-engineering-handbook.md` (Phase F2 checklist)

- [ ] **Step 1: Update docs and commit (`docs: update Phase F2 API matrix for chrome.runtime and chrome.storage`)**
- [ ] **Step 2: Push `feat/ext-api-runtime-storage`, open PR flagging `crates/ml-ext-api` permission checks per `AGENTS.md`, and verify on GitHub Actions CI (`Fast CI` + `Windows CI`)**
- [ ] **Step 3: Run fresh whole-branch review (`pro` model) and address any findings before finishing**
