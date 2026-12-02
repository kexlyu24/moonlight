# Moonlight — Roadmap

Last updated: 2026-11-23

Related documents: [Product Requirements](01-product-requirements.md) · [Technical Architecture](02-technical-architecture.md)

## Phase order

```mermaid
flowchart LR
    F0["F0<br/>Foundation and spike"] -->|gate: ADR-001 validated| F1["F1<br/>Shell MVP"]
    F1 -->|gate: Nightly 0.1| F2["F2<br/>Extension runtime"]
    F2 -->|gate: Public Alpha 0.2| F3["F3<br/>Daily driver"]
    F3 -->|gate: Beta 0.5| F4["F4<br/>Hardening and 1.0"]
    F4 -->|gate| GA(["Release 1.0"])
```

Platforms: F0–F2 (through Alpha) are Windows only. From F3 (Beta) and in 1.0: Windows, Linux, and macOS.

There are no fixed dates: each phase starts when the previous phase's exit criteria are met. The most important gate is validating ADR-001 at the end of F0.

## Phase details and exit criteria

A phase only closes when its exit criteria are met; if not, the phase continues or P1/P2 scope is cut, never quality.

| Phase | Main outputs | Exit criteria | Status |
| --- | --- | --- | --- |
| **F0 — Foundation & spike** | Repo + Windows CI (F0–F2 are Windows only); Servo prototype with 1 WebView; list of 50 test sites + 20 test extensions; RAM/startup benchmarks; ADR-001 validation | ADR-001 criteria measured and met; hooks H1–H8 rated present / addable / blocker | **Completed** |
| **F1 — Shell MVP** | Tabs, omnibox, navigation, Lucide icons, New Tab, Settings, history, bookmarks, downloads, error pages, SQLite profile storage, built-in tracker blocker & DNR | Nightly 0.1 usable for light daily browsing; New Tab RAM ≤ 150 MB | **Completed** |
| **F2 — Extension runtime v1** | Manifest, CRX3, install from CWS/.crx/unpacked, permission dialog, action + popup, Alpha APIs from the matrix, shield, compatibility banner | Public Alpha 0.2; the 7 Alpha-target test extensions work; hook H4 (isolated world) available; fuzzing manifest/CRX/DNR for 24 hours without a crash | **In progress** |
| **F3 — Daily driver** | 1.0-phase APIs, private window, session restore, site permissions, DevTools, print/PDF, import, auto-update, Linux and macOS support | Beta 0.5; ≥ 12 of 20 test extensions work; ≥ 80% of test sites pass | Planned |
| **F4 — Hardening & 1.0** | Separate content processes, external security audit, accessibility audit, performance work | Every success metric in the PRD is met; no open critical security bugs | Planned |

### Phase F1 checklist (Shell MVP) — Completed

- [x] Multi-tab manager & egui tab strip (`crates/ml-shell/src/tab.rs`)
- [x] Omnibox with URL parsing, domain highlighting, and search fallback
- [x] Pure vector Lucide toolbar icons (`ArrowLeft`, `ArrowRight`, `RotateCw`, `Star`, `Puzzle`, `MoreVertical`, `X`, `Plus`)
- [x] Internal pages framework (`crates/ml-pages`):
  - [x] `moonlight://newtab` with local privacy telemetry, shortcuts, and search
  - [x] `moonlight://settings` with two-column layout and setting cards
  - [x] `moonlight://extensions` dashboard with action buttons and extension cards
  - [x] `moonlight://history` with search filter and clear browsing data
  - [x] `moonlight://bookmarks` manager with folders and direct launch tiles
  - [x] `moonlight://downloads` manager with progress bars and status
  - [x] `moonlight://error` offline and network failure handling
- [x] Transactional SQLite profile storage (`crates/ml-storage`):
  - [x] WAL-mode database with automatic migrations
  - [x] History visit logging and time-range clearing
  - [x] Hierarchical bookmarks storage
  - [x] Download progress and status tracking
- [x] Network policy and interception (`crates/ml-net`):
  - [x] Built-in tracker blocker with curated domain blocklists
  - [x] Chrome Manifest V3 `declarativeNetRequest` rule evaluator (`DnrEngine`)
  - [x] HTTPS-Only mode automatic scheme upgrade
  - [x] Dynamic tab shield metrics and origin blocking toggle

### Phase F2 checklist (Extension Runtime v1) — In Progress

- [x] `PermissionGate` & `MatchPattern`: permission checking in Rust for API permissions, host permissions, `activeTab` temporary grants, and user site restrictions (`crates/ml-ext`)
- [x] CRX3 package verification (`CrxVerifier`) and hardened ZIP unpacking (`unpack_verified_crx`) with MV3 manifest validation (`crates/ml-ext`)
- [ ] Alpha `chrome.*` APIs implementation (`crates/ml-ext-api`):
  - [x] `chrome.runtime` (`getId`, `getURL`, `getManifest`, `sendMessage`, `onMessage` event)
  - [x] `chrome.storage` (WAL SQLite-backed `local`/`sync`, in-memory `session`, MV3 quotas, `onChanged`)
  - [x] `chrome.action` (per-tab/global title, badge text/color, popup, enable/disable, `onClicked` + `activeTab`)
  - [x] `chrome.tabs` (`TabsHost` trait, `query`/`get`/`create`/`update`/`remove`/`sendMessage`, MV3 privacy redaction)
  - [x] `chrome.alarms` (`create`/`get`/`getAll`/`clear`/`clearAll`, `onAlarm` polling, 30 s floor, 500-alarm cap)
- [ ] EventRouter and service worker 30 s idle lifecycle (hook H6: core `EventRouter` & `OffscreenWorkerHost` in `crates/ml-ext` complete; Servo `OffscreenRenderingContext` adapter pending)
- [ ] Content script manager and injection (hooks H3/H4)
- [ ] Chrome Web Store install dialog and permission prompts

## How we work: solo + AI

Moonlight is built solo with AI assistance and no fixed schedule; quality comes from tests, CI, and manual review of security-sensitive code.

1. Split work into small tasks that fit in one session, one branch per task.
2. Ask the AI to write tests together with the code; code without tests is not merged.
3. CI must be green before merging into `main`.
4. Read security-sensitive code yourself: CRX verification, `PermissionGate`, the JS ↔ Rust bridge, the updater, and the manifest and DNR rule parsers.
5. Record big decisions as ADRs so the next AI session has the same context.
6. Keep project conventions in an AI instruction file at the repo root (`AGENTS.md`) so every AI session follows the same rules.
7. Nightly builds run automatically every night; upgrade Servo every month to follow upstream releases.
