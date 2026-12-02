# `ml-ext-api`: `chrome.action`, `chrome.alarms`, and `chrome.tabs` — Design Spec

Date: 2026-12-02
Status: Approved
Related docs: `docs/02-technical-architecture.md`, `docs/03-chrome-extension-spec.md`, `docs/05-roadmap.md`

## Goal

Implement the remaining core Alpha `chrome.*` APIs in `crates/ml-ext-api` — `chrome.action`, `chrome.alarms`, and `chrome.tabs` — integrated into `ApiDispatcher` with mandatory Rust-side permission enforcement and zero `servo` or `ml-shell` coupling.

## Security Requirements (Hard Rules)

- Zero `unwrap()` / `expect()` on any untrusted input path (JSON args, URLs, colors, alarm timings, tab filters).
- `chrome.action` requires the manifest to declare `"action"`; `action.setPopup` normalizes non-empty popup paths via `normalize_extension_url`.
- `chrome.alarms` requires `PermissionGate::check_api("alarms")` on every call; enforces MV3 500-alarm cap and 30-second minimum delay/period floor; rejects `NaN`, `Infinity`, and negative durations.
- `chrome.tabs` enforces Chrome MV3 privacy redaction in Rust: `url` and `title` fields are stripped (`None`) unless the extension holds `"tabs"` permission OR `PermissionGate::check_host(tab_url, Some(tab.id))` passes. `tabs.query` URL filters MUST NOT leak non-visible tabs.
- `tabs.create` and `tabs.update` reject dangerous URL schemes (`javascript:`, `data:`, `file:`, `blob:`, `moonlight:`) and cross-extension `chrome-extension://` URLs (only permitting `http://`, `https://`, `about:blank`, and the caller's own `chrome-extension://<ext_id>/...`).
- `crates/ml-ext-api` MUST NOT depend on `servo` or `ml-shell`.

## Dependencies

Add `url.workspace = true` (already in workspace `Cargo.toml` and `Cargo.lock`) to `crates/ml-ext-api/Cargo.toml`. Zero new external crates.

## Modules

1. `crates/ml-ext-api/src/action.rs` — `ActionState`, `BadgeColor`, `handle_action_call` (`setTitle`, `getTitle`, `setBadgeText`, `getBadgeText`, `setBadgeBackgroundColor`, `getBadgeBackgroundColor`, `setPopup`, `getPopup`, `enable`, `disable`), and `trigger_action_click` (with automatic `activeTab` temporary origin grant).
2. `crates/ml-ext-api/src/alarms.rs` — `Alarm`, `AlarmManager`, `handle_alarms_call` (`create`, `get`, `getAll`, `clear`, `clearAll`), and `poll_due_alarms(now_ms)` emitting `alarms.onAlarm` events.
3. `crates/ml-ext-api/src/tabs.rs` — `TabInfo`, `TabCreateOptions`, `TabUpdateOptions`, `TabsHost` trait, `InMemoryTabsHost`, `handle_tabs_call` (`query`, `get`, `create`, `update`, `remove`, `sendMessage`) with Rust-side redaction and URL validation.
4. `crates/ml-ext-api/src/lib.rs` — integrate `ActionState`, `AlarmManager`, and optional `Box<dyn TabsHost>` + deterministic `now_ms` clock into `ExtensionContext` and `ApiDispatcher`.

## Verification Strategy

All compilation, formatting, clippy, license/advisory audit, and unit testing run exclusively on **GitHub Actions CI** (zero local Cargo builds on the low-spec VPS).
