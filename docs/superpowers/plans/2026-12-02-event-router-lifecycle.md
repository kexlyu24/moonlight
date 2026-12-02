# `EventRouter` & MV3 Service Worker Lifecycle Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Implement `EventRouter`, `OffscreenWorkerHost` (hook H6 abstraction), and MV3 30-second idle service worker lifecycle management in `crates/ml-ext/src/lifecycle.rs`.

**Architecture:** Self-contained `crates/ml-ext/src/lifecycle.rs` re-exported from `crates/ml-ext/src/lib.rs`, with zero new crates and zero `servo` coupling. Deterministic `now_ms: u64` timestamps drive idle/startup timeouts cleanly in tests.

**Tech Stack:** Rust, `serde`, `serde_json`, `thiserror`. Zero new dependencies.

**Spec:** `docs/superpowers/specs/2026-12-02-event-router-lifecycle-design.md`, `docs/03-chrome-extension-spec.md`.

## Global Constraints

- **Language:** English only.
- **Engine boundary:** `crates/ml-ext` MUST NOT depend on `servo`.
- **Security:** Zero `unwrap()` / `expect()` on untrusted inputs; strict `(ext_id, ctx_id)` isolation; validated service worker script paths; bounded pending queue.
- **Compilation & Testing:** **GitHub Actions CI ONLY** — zero local Cargo builds on this VPS.
- **Convention:** Conventional Commits; update `docs/03-chrome-extension-spec.md`, `docs/05-roadmap.md`, `docs/06-engineering-handbook.md`.

## Review Focus

1. **Malicious `background.service_worker` path:** Paths like `"../bg.js"`, `"https://evil.com/sw.js"`, `"sw\t.js"`, `"%2e%2e/sw.js"`, or `""` MUST be rejected on extension registration with `LifecycleError::InvalidWorkerScript`.
2. **Cross-extension context/listener hijacking:** Attempting to register a listener or mark a worker ready using another extension's `ctx_id` MUST fail with `LifecycleError::ContextOwnerMismatch` and deliver zero events cross-extension.
3. **30-second idle termination & re-wake:** A running worker inactive for >= 30,000 ms MUST be terminated by `tick_idle(now_ms)`, and a subsequent event MUST cleanly respawn a fresh worker, queue events while `Starting`, and flush them in FIFO order on `mark_worker_ready`.
4. **Pending queue cap & stuck startup recovery:** Exceeding 256 queued events while `Starting` MUST fail with `LifecycleError::PendingQueueFull` (not grow unbounded); a worker stuck in `Starting` past 15,000 ms MUST be terminated and reset to `Stopped` on `tick_idle(now_ms)`.
5. **Unregistering an extension:** `unregister_extension` MUST terminate any active (`Starting` or `Running`) service worker via `OffscreenWorkerHost::terminate_worker` and drop all listeners/contexts.

---

### Task 1: Implement `crates/ml-ext/src/lifecycle.rs` & re-export in `crates/ml-ext/src/lib.rs`

- [ ] **Step 1:** Implement `LifecycleError`, `ContextKind`, `InstallReason`, `QueuedEvent`, `ServiceWorkerStatus`, `OffscreenWorkerHost`, `InMemoryWorkerHost`, `validate_worker_script_url`, and `EventRouter`
- [ ] **Step 2:** Add unit tests covering all 5 Review Focus items + `emit_installed`, `emit_startup`, `record_activity` keeping workers alive past 30 s, non-worker `ExtensionPage` delivery, and persistent vs non-persistent listeners
- [ ] **Step 3:** Export `pub mod lifecycle; pub use lifecycle::*;` in `crates/ml-ext/src/lib.rs`
- [ ] **Step 4:** Format with `rustfmt --edition 2021` and commit (`feat(ext): implement EventRouter and MV3 30s idle service worker lifecycle`)

### Task 2: Documentation fulfillment, GitHub CI verification, and whole-branch review

- [ ] **Step 1:** Update `docs/03-chrome-extension-spec.md`, `docs/05-roadmap.md`, and `docs/06-engineering-handbook.md`
- [ ] **Step 2:** Commit docs, push `feat/ext-event-router`, open Draft PR #6 targeting `main`, and verify via GitHub Actions `Fast CI`
- [ ] **Step 3:** Dispatch fresh `pro` whole-branch security reviewer, resolve any Critical/Important findings, re-verify on GitHub `Fast CI`, mark PR Ready for Review
