# `ml-ext-api`: Core `ApiDispatcher`, `chrome.runtime`, and `chrome.storage` — Design Spec

Date: 2026-12-02
Status: Approved
Related docs: `docs/02-technical-architecture.md`, `docs/03-chrome-extension-spec.md`, `docs/05-roadmap.md`

## Goal

Build the core Rust-side `chrome.*` API dispatch layer in `crates/ml-ext-api` and implement the first two Alpha MV3 namespaces: `chrome.runtime` and SQLite-backed `chrome.storage` (`local`, `sync`, `session`, and `onChanged` events).

## Security Requirements (Hard Rules)

- Every API call carries `ext_id` and `ctx_id` populated by the Rust host (`ExtensionContext`), never trusted from untrusted JS arguments.
- Every permission-gated API (including all `chrome.storage.*` operations) MUST pass `PermissionGate::check_api(...)` in Rust before executing any storage or state operation.
- Zero `unwrap()` / `expect()` on any untrusted input path (JSON args, storage keys/values, URL paths, SQLite rows).
- `chrome.runtime.getURL` MUST normalize paths safely and prevent scheme injection or `..` traversal outside `chrome-extension://<ext_id>/`.
- Enforce Chrome MV3 storage quotas (`local`/`session`: 10 MiB total; `sync`: 100 KiB total and 8 KiB per item) so extensions cannot exhaust memory or disk.
- Keep `crates/ml-ext-api` free of any `servo` dependency.

## Dependencies

All dependencies already exist in workspace `[workspace.dependencies]` (zero new crates added to `Cargo.lock`):
- `ml-ext`
- `rusqlite` (bundled SQLite, WAL mode)
- `serde`, `serde_json`
- `thiserror`
- dev-dependencies: `tempfile`

## Architecture

### 1. Core Dispatch Contract (`crates/ml-ext-api/src/lib.rs`)
- `ApiError` (`thiserror::Error`): `PermissionDenied(PermissionDenied)`, `UnknownApi(String)`, `InvalidArguments(String)`, `QuotaExceeded(String)`, `Storage(String)`, `ExtensionNotRegistered(String)`.
- `ApiCall`: `ext_id: String`, `ctx_id: u64`, `api: String` (e.g. `"storage.local.set"`, `"runtime.getURL"`), `args: serde_json::Value`, `call_id: u64`.
- `ExtensionEvent`: `ext_id: String`, `event_name: String` (e.g. `"storage.onChanged"`, `"runtime.onMessage"`), `args: Vec<serde_json::Value>`.
- `ApiDispatchOutput`: `call_id: u64`, `result: Result<serde_json::Value, ApiError>`, `events: Vec<ExtensionEvent>`.
- `ExtensionContext`: `ext_id: String`, `manifest: ManifestV3`, `permissions: PermissionGate`, `storage: ExtensionStorage`.
- `ApiDispatcher`: owns registered `HashMap<String, ExtensionContext>` and dispatches `ApiCall` to namespace handlers (`runtime`, `storage`), verifying extension registration and permissions in Rust before running handlers.

### 2. `chrome.runtime` (`crates/ml-ext-api/src/runtime.rs`)
Always available to registered MV3 extensions (no manifest permission required):
- `runtime.getId` -> `Value::String(ext_id)`
- `runtime.getManifest` -> `serde_json::to_value(&manifest)`
- `runtime.getURL` -> expects `[path]` (string); normalizes leading `/` and rejects `..`, backslashes, NUL bytes, or absolute schemes; returns `"chrome-extension://<ext_id>/<path>"`.
- `runtime.sendMessage` -> expects `[message]` (any JSON value); emits `ExtensionEvent { ext_id, event_name: "runtime.onMessage", args: [message, sender] }` where `sender` contains `{ "id": ext_id, "contextId": ctx_id }` filled in by Rust.

### 3. `chrome.storage` (`crates/ml-ext-api/src/storage.rs`)
Requires `PermissionGate::check_api("storage")`:
- `StorageArea`: `Local`, `Sync`, `Session`.
- `ExtensionStorage`:
  - Opens per-extension SQLite DB (`extension-storage/<id>.db`, WAL mode, `PRAGMA foreign_keys = ON`, schema table `kv_store(area TEXT NOT NULL, key TEXT NOT NULL, value_json TEXT NOT NULL, PRIMARY KEY (area, key))`) via `open_file(path)` or `open_in_memory()`.
  - `local` and `sync` persist in SQLite (`sync` behaves like `local` with sync quotas until Sync exists, per `docs/03-chrome-extension-spec.md`).
  - `session` lives in an in-memory `BTreeMap<String, serde_json::Value>`.
- Operations for `storage.<area>.<method>` (`area` in `local | sync | session`):
  - `get`: accepts `null` (all keys), `string` (single key), `array<string>` (list of keys), or `object` (keys with default values).
  - `set`: accepts `object` (`Map<String, Value>`); validates quotas before writing transactionally; computes `{ key: { oldValue?, newValue } }` diff for keys that actually changed; emits `storage.onChanged` event `[changes, area_name]` if non-empty.
  - `remove`: accepts `string` or `array<string>`; removes keys transactionally; emits `storage.onChanged` with `{ key: { oldValue } }` for keys that existed.
  - `clear`: removes all keys in area; emits `storage.onChanged` for all removed keys if area was non-empty.
  - `getBytesInUse`: accepts `null`, `string`, or `array<string>`; returns total serialized UTF-8 byte count (`key.len() + value_json.len()`).

## Verification Strategy

All compilation, formatting, clippy, license/advisory audit, and unit testing run exclusively on **GitHub Actions CI** (zero local Cargo builds on the low-spec VPS).
