# `ml-ext-api`: `chrome.action`, `chrome.alarms`, and `chrome.tabs` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Implement `chrome.action`, `chrome.alarms`, and `chrome.tabs` inside `crates/ml-ext-api` and wire them into `ApiDispatcher` with full Rust-side permission enforcement and MV3 security checks.

**Architecture:** Three focused modules (`action.rs`, `alarms.rs`, `tabs.rs`) wired into `ApiDispatcher` (`lib.rs`). `ExtensionContext` owns `ActionState` and `AlarmManager`, while `ApiDispatcher` holds an optional `Box<dyn TabsHost>` (defaulting to none until attached, with `InMemoryTabsHost` for tests) and a `now_ms: u64` clock hook for deterministic alarm scheduling.

**Tech Stack:** Rust, `ml-ext`, `url`, `rusqlite`, `serde`, `serde_json`, `thiserror`. Zero new external crates.

**Spec:** `docs/superpowers/specs/2026-12-02-ext-api-action-alarms-tabs-design.md`, `docs/03-chrome-extension-spec.md`.

## Global Constraints

- **Language:** English only.
- **Engine boundary:** `crates/ml-ext-api` MUST NOT depend on `servo` or `ml-shell`.
- **Security:** Zero `unwrap()` / `expect()` on untrusted inputs; every permission check and tab URL redaction enforced in Rust.
- **Compilation & Testing:** **GitHub Actions CI ONLY** — zero local Cargo builds on this VPS.
- **Convention:** Conventional Commits; update `docs/03-chrome-extension-spec.md`, `docs/05-roadmap.md`, `docs/06-engineering-handbook.md`.

## Review Focus

1. **Tab URL/title privacy leak:** An extension without `"tabs"` permission or matching host permission MUST receive `url: None` and `title: None` from `tabs.get` and `tabs.query`, and MUST NOT be able to probe hidden tabs via `tabs.query({ url: "*://secret.example/*" })`.
2. **Dangerous navigation URLs in `tabs.create` / `tabs.update`:** `javascript:alert(1)`, `data:text/html,...`, `file:///etc/passwd`, `moonlight://settings`, and another extension's `chrome-extension://<other>/x.html` MUST be rejected with `ApiError::InvalidArguments`.
3. **Alarm flooding & NaN/negative durations:** Creating > 500 alarms MUST fail with `ApiError::QuotaExceeded`; `NaN`/`Infinity`/negative `delayInMinutes`/`periodInMinutes` MUST fail with `ApiError::InvalidArguments`; delays < 0.5 min clamp cleanly to the 30-second MV3 minimum floor.
4. **Action popup vs `onClicked` + `activeTab` grant:** Clicking an extension action MUST emit `action.onClicked` ONLY when no popup is set for that tab, AND MUST grant temporary `activeTab` access for the tab's origin when `"activeTab"` is declared in the manifest.
5. **Action manifest gate & `setPopup` path traversal:** Calling `action.*` on an extension without `"action"` in its manifest MUST fail with `ApiError::PermissionDenied`; `action.setPopup({ popup: "../evil.html" })` MUST fail with `ApiError::InvalidArguments`.

---

### Task 1: Add `url` workspace dependency to `crates/ml-ext-api/Cargo.toml`

- [ ] **Step 1:** Add `url.workspace = true` to `crates/ml-ext-api/Cargo.toml`
- [ ] **Step 2:** Refresh `Cargo.lock` offline (`cargo metadata --offline --format-version 1 > /dev/null`) and commit (`build(ext-api): add url workspace dependency to ml-ext-api`)

### Task 2: Implement `chrome.action` (`crates/ml-ext-api/src/action.rs`)

- [ ] **Step 1:** Implement `BadgeColor`, `ActionState` (global defaults from `ManifestV3::action` + per-tab overrides), `handle_action_call` (`setTitle`, `getTitle`, `setBadgeText`, `getBadgeText`, `setBadgeBackgroundColor`, `getBadgeBackgroundColor`, `setPopup`, `getPopup`, `enable`, `disable`)
- [ ] **Step 2:** Add unit tests for manifest defaults, per-tab overrides, hex/RGBA badge colors, popup validation & clearing, enable/disable, and `action.onClicked` suppression when popup is set

### Task 3: Implement `chrome.alarms` (`crates/ml-ext-api/src/alarms.rs`)

- [ ] **Step 1:** Implement `Alarm`, `AlarmManager` (500-alarm cap, 30 s MV3 minimum floor, `when`/`delayInMinutes`/`periodInMinutes`, deterministic `now_ms`), `handle_alarms_call` (`create`, `get`, `getAll`, `clear`, `clearAll`), and `poll_due_alarms(now_ms)`
- [ ] **Step 2:** Add unit tests for one-shot & periodic alarms, 30 s floor clamping, NaN/negative rejection, 500-alarm cap, clearing, and `alarms.onAlarm` event emission

### Task 4: Implement `chrome.tabs` (`crates/ml-ext-api/src/tabs.rs`) & wire `ApiDispatcher` (`crates/ml-ext-api/src/lib.rs`)

- [ ] **Step 1:** Implement `TabInfo`, `TabCreateOptions`, `TabUpdateOptions`, `TabsHost` trait, `InMemoryTabsHost`, URL validation, MV3 privacy redaction, and `handle_tabs_call` (`query`, `get`, `create`, `update`, `remove`, `sendMessage`)
- [ ] **Step 2:** Wire `action.*`, `alarms.*`, `tabs.*`, `set_tabs_host`, `trigger_action_click`, and `poll_due_alarms` into `ApiDispatcher` (`crates/ml-ext-api/src/lib.rs`)
- [ ] **Step 3:** Add integration tests for `PermissionGate` checks (`action`, `alarms`, `tabs`, `activeTab`), URL/title redaction, `tabs.query` anti-probing, dangerous URL rejection, and `trigger_action_click` + `activeTab` unlock
- [ ] **Step 4:** Format with `rustfmt --edition 2021` and commit

### Task 5: Documentation fulfillment, GitHub CI verification, and whole-branch review

- [ ] **Step 1:** Update `docs/03-chrome-extension-spec.md`, `docs/05-roadmap.md`, and `docs/06-engineering-handbook.md`, commit, push Draft PR #5, verify on GitHub Actions `Fast CI`
- [ ] **Step 2:** Run fresh `pro` whole-branch security review, fix any Critical/Important findings, re-verify on GitHub `Fast CI`, mark PR Ready for Review
