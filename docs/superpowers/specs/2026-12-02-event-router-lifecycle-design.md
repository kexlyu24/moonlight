# `EventRouter` & MV3 Service Worker Lifecycle (Hook H6) — Design Spec

Date: 2026-12-02
Status: Approved
Related docs: `docs/02-technical-architecture.md`, `docs/03-chrome-extension-spec.md`, `docs/05-roadmap.md`

## Goal

Implement the MV3 `EventRouter` and hidden offscreen service worker lifecycle manager (hook H6 abstraction, 30-second idle shutdown, wake-on-event, and bounded pending-event queue) in `crates/ml-ext/src/lifecycle.rs`.

## Security Requirements (Hard Rules)

- Zero `unwrap()` / `expect()` on any untrusted input path (manifest `background.service_worker`, extension IDs, event names, listener registrations).
- Strict engine boundary: `crates/ml-ext` MUST NOT depend on `servo`; hook H6 is abstracted behind the `OffscreenWorkerHost` trait.
- Strict extension isolation: listeners and event deliveries are scoped exclusively to `(ext_id, ctx_id)`; an extension cannot register listeners or receive events belonging to another extension.
- Validate `background.service_worker` path (relative path only; reject control chars, backslashes, `..` traversal, percent-encoded traversal/separators, and URL schemes) before spawning a hidden WebView at `chrome-extension://<ext_id>/<path>`.
- Bound pending events queued while a service worker is starting (`MAX_PENDING_EVENTS_PER_EXT = 256`) and bound startup timeout (`SERVICE_WORKER_STARTUP_TIMEOUT_MS = 15_000`) to prevent unbounded memory growth or stuck `Starting` workers.

## Dependencies

Zero new dependencies — `serde`, `serde_json`, `thiserror`, and `url` are already in `crates/ml-ext/Cargo.toml`.

## Architecture (`crates/ml-ext/src/lifecycle.rs`)

- Constants:
  - `SERVICE_WORKER_IDLE_TIMEOUT_MS: u64 = 30_000`
  - `SERVICE_WORKER_STARTUP_TIMEOUT_MS: u64 = 15_000`
  - `MAX_PENDING_EVENTS_PER_EXT: usize = 256`
- Types:
  - `LifecycleError` (`thiserror::Error`): `ExtensionNotRegistered`, `ContextNotRegistered`, `ContextOwnerMismatch`, `InvalidWorkerScript`, `InvalidExtensionId`, `PendingQueueFull`, `HostError`.
  - `ContextKind`: `ServiceWorker`, `ExtensionPage`, `ContentScript`.
  - `InstallReason`: `Install`, `Update`, `BrowserUpdate`.
  - `QueuedEvent`: `event_name: String`, `args: Vec<serde_json::Value>`.
  - `ServiceWorkerStatus`: `NotConfigured`, `Stopped`, `Starting { ctx_id, started_at_ms, pending_count }`, `Running { ctx_id, last_activity_ms }`.
  - `OffscreenWorkerHost` trait: `spawn_worker`, `deliver_event`, `terminate_worker` + `InMemoryWorkerHost` test implementation.
  - `EventRouter`: manages registered extensions, live contexts, per-context & persistent worker event listeners, wake-on-event dispatch, `mark_worker_ready`, `record_activity`, `tick_idle(now_ms)`, `emit_installed`, `emit_startup`, and `unregister_extension`.

## Verification Strategy

All compilation, formatting, clippy, license/advisory audit, and unit testing run exclusively on **GitHub Actions CI** (zero local Cargo builds on the low-spec VPS).
