# Chrome Match Pattern & PermissionGate Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Implement Chrome Manifest V3 `MatchPattern` parsing and matching, and the Rust-enforced `PermissionGate` with API checks, host permission checks, and user site restrictions in `crates/ml-ext`.

**Architecture:** Split into two modules under `crates/ml-ext`: `match_pattern` handles parsing Chrome URL match patterns (`<scheme>://<host><path>` and `<all_urls>`) and testing URLs against them; `permissions` implements `PermissionGate` which holds manifest permissions, host permissions, optional permissions, activeTab grants, and user site access controls (`SiteAccessMode`). Both are re-exported in `ml-ext::lib`.

**Tech Stack:** Rust, `url`, `serde`, `serde_json`, `thiserror`.

**Spec:** `docs/03-chrome-extension-spec.md` (Extension runtime architecture, PermissionGate), `docs/02-technical-architecture.md` (Security principles).

## Global Constraints

- **Language:** English only for all code, comments, docs, and commits.
- **Engine boundary:** `crates/ml-ext` does not depend on `servo`.
- **Security:** No `unwrap()` or `expect()` on untrusted input paths (manifest permissions, host pattern strings, URLs).
- **License:** MPL-2.0 compliance (`cargo deny check`).
- **Convention:** Conventional Commits (`feat(ext): ...`).

## Review Focus

1. **Malformed match patterns without delimiters:** Patterns like `htp:/invalid` or `*` without `://` must return explicit `MatchPatternError` rather than panicking.
2. **Subdomain wildcard edge cases:** Pattern `*://*.example.com/*` must match `example.com` and `foo.example.com`, but MUST NOT match `notexample.com` or `fooexample.com`.
3. **Scheme wildcards:** Pattern `*://example.com/*` matches `http://` and `https://`, but MUST NOT match `file://`, `ws://`, or `chrome-extension://`.
4. **SiteAccessMode restrictions:** If user sets `SiteAccessMode::OnSpecificSites(["example.org"])`, an extension with `<all_urls>` permission MUST be denied on `example.com` with `PermissionDenied::SiteAccessRestricted`.
5. **ActiveTab temporary grant:** `activeTab` permission allows temporary single-tab host access without permanent host permissions when user invokes the extension.

---

### Task 1: Add dependencies to `crates/ml-ext/Cargo.toml`

**Files:**
- Modify: `crates/ml-ext/Cargo.toml`

**Interfaces:**
- Consumes: Workspace dependencies `url` and `thiserror`
- Produces: `url::Url` and `thiserror::Error` in `crates/ml-ext`

- [ ] **Step 1: Edit `crates/ml-ext/Cargo.toml` to add `url` and `thiserror`**
- [ ] **Step 2: Run `cargo check -p ml-ext` to verify dependency resolution**
- [ ] **Step 3: Commit dependency changes**
  ```bash
  git add crates/ml-ext/Cargo.toml
  git commit -m "build(ext): add url and thiserror dependencies to ml-ext"
  ```

---

### Task 2: Implement `MatchPattern` parser and matcher

**Files:**
- Create: `crates/ml-ext/src/match_pattern.rs`
- Modify: `crates/ml-ext/src/lib.rs`

**Interfaces:**
- Produces:
  ```rust
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub enum SchemePattern {
      All, // "*" -> http and https
      Specific(String), // "http", "https", "file", "ftp", "urn"
  }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub enum HostPattern {
      All, // "*"
      Domain(String), // "example.com"
      Subdomains(String), // "*.example.com"
  }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct MatchPattern {
      pub is_all_urls: bool,
      pub scheme: SchemePattern,
      pub host: HostPattern,
      pub path: String, // Wildcard pattern, e.g. "/*", "/foo/*"
  }

  impl MatchPattern {
      pub fn parse(pattern: &str) -> Result<Self, MatchPatternError>;
      pub fn matches_url(&self, url: &url::Url) -> bool;
  }
  ```

- [ ] **Step 1: Write unit tests in `crates/ml-ext/src/match_pattern.rs`**
  - Test `<all_urls>` matches `http://`, `https://`, `file://` but not `javascript:`
  - Test `*://*.example.com/*` matches `https://example.com/foo` and `http://sub.example.com/`
  - Test subdomain wildcard does not match `notexample.com`
  - Test invalid patterns return `Err(MatchPatternError)`
- [ ] **Step 2: Run `cargo test -p ml-ext match_pattern` to verify failure**
- [ ] **Step 3: Implement `MatchPattern` and `MatchPatternError`**
- [ ] **Step 4: Run `cargo test -p ml-ext match_pattern` to verify pass**
- [ ] **Step 5: Commit `match_pattern` module**
  ```bash
  git add crates/ml-ext/src/match_pattern.rs crates/ml-ext/src/lib.rs
  git commit -m "feat(ext): implement Chrome match pattern parser and matcher"
  ```

---

### Task 3: Implement `PermissionGate` and Site Access Controls

**Files:**
- Create: `crates/ml-ext/src/permissions.rs`
- Modify: `crates/ml-ext/src/lib.rs`

**Interfaces:**
- Consumes: `MatchPattern` from `match_pattern.rs`, `ManifestV3` from `lib.rs`
- Produces:
  ```rust
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub enum SiteAccessMode {
      OnAllSites,
      OnClick,
      OnSpecificSites(Vec<String>), // list of allowed domain names
  }

  #[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
  pub enum PermissionDenied {
      #[error("extension does not have permission '{0}'")]
      ApiNotGranted(String),
      #[error("extension does not have host permission for URL: {0}")]
      HostNotGranted(String),
      #[error("user site access restrictions prevent access to origin: {0}")]
      SiteAccessRestricted(String),
  }

  pub struct PermissionGate {
      api_permissions: std::collections::HashSet<String>,
      host_permissions: Vec<MatchPattern>,
      optional_permissions: std::collections::HashSet<String>,
      optional_hosts: Vec<MatchPattern>,
      granted_optional_apis: std::collections::HashSet<String>,
      granted_optional_hosts: Vec<MatchPattern>,
      site_access_mode: SiteAccessMode,
      active_tab_grants: std::collections::HashMap<u64, String>, // tab_id -> origin
  }

  impl PermissionGate {
      pub fn from_manifest(manifest: &ManifestV3) -> Result<Self, MatchPatternError>;
      pub fn check_api(&self, api: &str) -> Result<(), PermissionDenied>;
      pub fn check_host(&self, url: &url::Url, active_tab_id: Option<u64>) -> Result<(), PermissionDenied>;
      pub fn set_site_access_mode(&mut self, mode: SiteAccessMode);
      pub fn grant_optional_api(&mut self, api: &str) -> bool;
      pub fn revoke_optional_api(&mut self, api: &str) -> bool;
      pub fn grant_active_tab(&mut self, tab_id: u64, origin: String);
      pub fn clear_active_tab(&mut self, tab_id: u64);
  }
  ```

- [ ] **Step 1: Write unit tests in `crates/ml-ext/src/permissions.rs`**
  - Test manifest with `storage`, `alarms` grants `storage` and denies `tabs`
  - Test host permissions allow matched hosts and deny unmatched hosts
  - Test `SiteAccessMode::OnSpecificSites` restricts hosts even if manifest requested `<all_urls>`
  - Test `activeTab` temporary grant allows access to current tab origin
  - Test optional permission grant and revoke
- [ ] **Step 2: Run `cargo test -p ml-ext permissions` to verify failure**
- [ ] **Step 3: Implement `PermissionGate` and re-export in `crates/ml-ext/src/lib.rs`**
- [ ] **Step 4: Run `cargo test -p ml-ext permissions` to verify pass**
- [ ] **Step 5: Commit `permissions` module**
  ```bash
  git add crates/ml-ext/src/permissions.rs crates/ml-ext/src/lib.rs
  git commit -m "feat(ext): implement PermissionGate with host matching and site restrictions"
  ```

---

### Task 4: Comprehensive Verification & Linting

**Files:** Workspace

- [ ] **Step 1: Run format check: `cargo fmt --all -- --check`**
- [ ] **Step 2: Run clippy: `cargo clippy --workspace -- -D warnings`**
- [ ] **Step 3: Run full workspace test suite: `cargo nextest run --workspace`**
- [ ] **Step 4: Run license check: `cargo deny check`**

---

### Task 5: Documentation Fulfillment & Merge

**Files:**
- Modify: `docs/03-chrome-extension-spec.md`
- Modify: `docs/05-roadmap.md`
- Modify: `docs/06-engineering-handbook.md`

- [ ] **Step 1: Update documentation with completed `PermissionGate` and `MatchPattern` status**
- [ ] **Step 2: Verify git status is clean and all tests pass**
- [ ] **Step 3: Commit docs changes**
  ```bash
  git add docs/
  git commit -m "docs: document Phase F2 PermissionGate and MatchPattern completion"
  ```
