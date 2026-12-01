# CRX3 Package Verification & Safe ZIP Unpacking Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Implement Chrome CRX3 cryptographic verification (`CrxVerifier`), extension ID derivation, and hardened ZIP extraction (`unpack_verified_crx`) with MV3 manifest validation in `crates/ml-ext`.

**Architecture:** Add a self-contained `crates/ml-ext/src/crx.rs` module re-exported from `crates/ml-ext/src/lib.rs`. Protobuf CRX3 header structures (`CrxFileHeader`, `AsymmetricKeyProof`, `SignedData`) are defined directly with `#[derive(prost::Message)]` (zero `protoc` requirement). Signatures are verified using `rsa` (PKCS#1 v1.5 SHA-256) and `p256` (ECDSA SHA-256) with `pkcs8` SPKI DER decoding before any ZIP parsing occurs. ZIP extraction enforces path sanitization, symlink rejection, and streaming decompression byte caps (`std::io::Read::take`) before validating `manifest.json` via `parse_manifest`.

**Tech Stack:** Rust, `prost`, `zip`, `rsa`, `p256`, `sha2`, `pkcs8`, `thiserror`, `rand` (dev-dep), `tempfile` (dev-dep).

**Spec:** `docs/superpowers/specs/2026-12-02-crx3-verifier-design.md`, `docs/03-chrome-extension-spec.md`, `docs/02-technical-architecture.md`.

## Global Constraints

- **Language:** English only for all code, comments, docs, and commits.
- **Engine boundary:** `crates/ml-ext` MUST NOT depend on `servo`.
- **Security:** Zero `unwrap()` or `expect()` on any untrusted input path (CRX bytes, protobuf headers, signatures, ZIP archives, entry paths, manifest JSON).
- **License:** MPL-2.0 compatible (`cargo deny check` enforced on GitHub CI).
- **Compilation & Testing:** **GitHub Actions CI ONLY** — do NOT run local `cargo build`, `cargo clippy`, `cargo test`, or `cargo nextest` on the low-spec VPS. Use `rustfmt` locally only if needed, push commits to the feature branch / PR, and verify all checks (`Fast CI` + `Windows CI`) on GitHub Actions.
- **Convention:** Conventional Commits (`feat(ext): ...`, `docs: ...`). Flag security-sensitive changes (`crates/ml-ext/src/crx.rs`) explicitly in the PR description per `AGENTS.md`.

## Review Focus

1. **Tampered ZIP payload after valid signature:** Modifying 1 byte of the ZIP after signing MUST fail with `CrxError::NoValidSignature` before extraction runs.
2. **Key-ID substitution attack:** A valid signature from key B inside a CRX whose `SignedData.crx_id` claims key A's ID MUST be rejected, because verification must require `derive_extension_id(proof.public_key).0 == signed_data.crx_id`.
3. **ZIP slip & Windows traversal paths:** Entries such as `../evil.js`, `a/../../evil.js`, `/etc/passwd`, `C:\evil.js`, `foo\bar.js`, NUL-containing paths, and symlinks MUST be rejected (`UnsafeZipPath` / `SymlinkNotAllowed`) with zero files written outside `dest_dir`.
4. **ZIP bomb / lying headers:** Archives exceeding `max_files`, `max_file_bytes`, or `max_total_bytes` MUST fail with `ArchiveLimitExceeded` measured against actual decompressed bytes read (via `Read::take`), never trusting declared ZIP header sizes alone.
5. **Manifest V2 or missing `manifest.json`:** A validly signed CRX3 with MV2 or missing `manifest.json` MUST return `CrxError::InvalidManifest(ManifestError::UnsupportedVersion(2))` or `CrxError::MissingManifest`.

---

### Task 1: Add CRX3 dependencies to workspace and `crates/ml-ext`

**Files:**
- Modify: `Cargo.toml`
- Modify: `crates/ml-ext/Cargo.toml`
- Modify: `Cargo.lock` (metadata-only lockfile update via `cargo update -w`, no compilation)

**Interfaces:**
- Produces: workspace dependencies `prost = "0.13"`, `zip = { version = "2.2", default-features = false, features = ["deflate"] }`, `rsa = { version = "0.9", features = ["sha2"] }`, `p256 = { version = "0.13", features = ["ecdsa"] }`, `sha2 = "0.10"`, `pkcs8 = "0.10"`, plus dev-dependencies `rand = "0.8"` and `tempfile = "3"` in `crates/ml-ext/Cargo.toml`.

- [ ] **Step 1: Add the dependencies to `[workspace.dependencies]` in `Cargo.toml` and to `crates/ml-ext/Cargo.toml`**
- [ ] **Step 2: Refresh `Cargo.lock` without compiling (`cargo metadata --format-version 1 > /dev/null`)**
- [ ] **Step 3: Commit dependency additions**
  ```bash
  git add Cargo.toml crates/ml-ext/Cargo.toml Cargo.lock
  git commit -m "build(ext): add CRX3 verification and ZIP unpacking dependencies"
  ```

---

### Task 2: Implement CRX3 header parsing, ID derivation, and signature verification

**Files:**
- Create: `crates/ml-ext/src/crx.rs`
- Modify: `crates/ml-ext/src/lib.rs`

**Interfaces:**
- Consumes: `ManifestV3`, `ManifestError`, `parse_manifest` from `crates/ml-ext/src/lib.rs`
- Produces:
  ```rust
  pub const CRX3_MAGIC: &[u8; 4] = b"Cr24";
  pub const CRX3_VERSION: u32 = 3;
  pub const CRX3_SIGNED_DATA_PREFIX: &[u8] = b"CRX3 SignedData\x00";

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct UnpackLimits {
      pub max_header_bytes: u32,
      pub max_files: usize,
      pub max_file_bytes: u64,
      pub max_total_bytes: u64,
  }
  impl Default for UnpackLimits { ... } // 1 MiB header, 5_000 files, 50 MiB/file, 100 MiB total

  #[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
  pub enum CrxError {
      TruncatedHeader,
      InvalidMagic,
      UnsupportedVersion(u32),
      HeaderTooLarge(u32),
      ProtobufDecode(String),
      MissingSignedData,
      InvalidCrxIdLength(usize),
      NoValidSignature,
      ExtensionIdMismatch { expected: String, actual: String },
      ZipError(String),
      UnsafeZipPath(String),
      SymlinkNotAllowed(String),
      ArchiveLimitExceeded(String),
      MissingManifest,
      InvalidManifest(ManifestError),
      Io(String),
  }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct VerifiedCrx<'a> {
      pub extension_id: String,
      pub crx_id: [u8; 16],
      pub zip_bytes: &'a [u8],
  }

  pub fn encode_crx_id(crx_id: &[u8; 16]) -> String;
  pub fn derive_extension_id(public_key_der: &[u8]) -> ([u8; 16], String);

  pub struct CrxVerifier;
  impl CrxVerifier {
      pub fn verify<'a>(bytes: &'a [u8], expected_id: Option<&str>) -> Result<VerifiedCrx<'a>, CrxError>;
      pub fn verify_with_limits<'a>(bytes: &'a [u8], expected_id: Option<&str>, limits: &UnpackLimits) -> Result<VerifiedCrx<'a>, CrxError>;
  }
  ```

- [ ] **Step 1: Define protobuf structs (`CrxFileHeader`, `AsymmetricKeyProof`, `SignedData`) with `#[derive(prost::Message)]` matching Chromium's `crx3.proto` tag numbers:**
  - `CrxFileHeader`:
    - `tag = "2"` `repeated AsymmetricKeyProof sha256_with_rsa`
    - `tag = "3"` `repeated AsymmetricKeyProof sha256_with_ecdsa`
    - `tag = "10000"` `optional bytes signed_header_data`
  - `AsymmetricKeyProof`:
    - `tag = "1"` `optional bytes public_key`
    - `tag = "2"` `optional bytes signature`
  - `SignedData`:
    - `tag = "1"` `optional bytes crx_id`
- [ ] **Step 2: Implement `encode_crx_id`, `derive_extension_id`, and `CrxVerifier::verify_with_limits` with zero `unwrap()`/`expect()`:**
  - Check length >= 12 bytes, `Cr24` magic, little-endian version `3`, `header_size <= limits.max_header_bytes`, and `12 + header_size <= bytes.len()`.
  - Decode `CrxFileHeader` and `SignedData`; require `crx_id.len() == 16`.
  - Construct signed payload stream: `CRX3_SIGNED_DATA_PREFIX` + `le_u32(signed_header_data.len())` + `signed_header_data` + `zip_bytes`.
  - Verify RSA PKCS#1 v1.5 SHA-256 proofs (`rsa::pkcs1v15::VerifyingKey::<Sha256>`) and ECDSA P-256 SHA-256 proofs (`p256::ecdsa::VerifyingKey` + `DerSignature`). Only accept a proof whose `public_key` hashes to `signed_data.crx_id`.
  - Compare derived extension ID against `expected_id` (case-insensitive ASCII).
- [ ] **Step 3: Derive `Clone` on `ManifestError` and export `pub mod crx; pub use crx::*;` in `crates/ml-ext/src/lib.rs`**
- [ ] **Step 4: Commit CRX3 verifier implementation**
  ```bash
  git add crates/ml-ext/src/crx.rs crates/ml-ext/src/lib.rs
  git commit -m "feat(ext): implement CRX3 header parser, ID derivation, and signature verifier"
  ```

---

### Task 3: Implement hardened ZIP unpacking and MV3 manifest validation

**Files:**
- Modify: `crates/ml-ext/src/crx.rs`

**Interfaces:**
- Consumes: `VerifiedCrx`, `UnpackLimits`, `CrxError`, `parse_manifest`
- Produces:
  ```rust
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct UnpackedExtension {
      pub extension_id: String,
      pub manifest: ManifestV3,
      pub files_extracted: usize,
      pub total_bytes: u64,
  }

  pub fn sanitize_zip_entry_path(raw_name: &str) -> Result<std::path::PathBuf, CrxError>;
  pub fn unpack_verified_crx(
      verified: &VerifiedCrx<'_>,
      dest_dir: &std::path::Path,
      limits: &UnpackLimits,
  ) -> Result<UnpackedExtension, CrxError>;
  ```

- [ ] **Step 1: Implement `sanitize_zip_entry_path(raw_name: &str)` rejecting empty paths, NUL bytes, backslashes, Windows drive prefixes (`Component::Prefix`), root dirs (`Component::RootDir`), and parent traversal (`Component::ParentDir`)**
- [ ] **Step 2: Implement `unpack_verified_crx`:**
  - Reject symlink entries (`entry.unix_mode()` with `0o170000 == 0o120000` or `entry.is_symlink()`).
  - Enforce `limits.max_files`, `limits.max_file_bytes`, and `limits.max_total_bytes` using `std::io::Read::take(max_allowed + 1)` so deceptive ZIP headers cannot bypass byte caps.
  - Extract files into `dest_dir` creating parent directories safely.
  - Read `dest_dir.join("manifest.json")`; return `CrxError::MissingManifest` if absent, or validate via `parse_manifest(&json).map_err(CrxError::InvalidManifest)`.
- [ ] **Step 3: Commit safe ZIP unpacking implementation**
  ```bash
  git add crates/ml-ext/src/crx.rs
  git commit -m "feat(ext): implement hardened CRX3 ZIP unpacking and MV3 manifest validation"
  ```

---

### Task 4: Add comprehensive CRX3 & ZIP security unit tests

**Files:**
- Modify: `crates/ml-ext/src/crx.rs`

- [ ] **Step 1: Add test helpers in `#[cfg(test)] mod tests` to build valid synthetic CRX3 packages signed with generated RSA-2048 and ECDSA P-256 keys**
- [ ] **Step 2: Write unit tests covering every requirement and Review Focus item:**
  - `test_verify_and_unpack_valid_rsa_crx3`
  - `test_verify_and_unpack_valid_ecdsa_p256_crx3`
  - `test_reject_invalid_magic_and_version_and_truncated_header`
  - `test_reject_header_exceeding_limit`
  - `test_reject_tampered_zip_payload`
  - `test_reject_key_id_substitution_attack`
  - `test_reject_expected_extension_id_mismatch`
  - `test_reject_zip_slip_and_unsafe_paths` (`../evil.js`, `a/../../evil.js`, `/etc/passwd`, `C:\evil.js`, `dir\file.js`, `foo\0bar.js`)
  - `test_reject_zip_symlink`
  - `test_reject_zip_bomb_file_and_total_and_count_limits`
  - `test_reject_missing_manifest_and_manifest_v2`
- [ ] **Step 3: Format with `rustfmt --edition 2021 crates/ml-ext/src/crx.rs crates/ml-ext/src/lib.rs` (zero compilation) and commit**
  ```bash
  git add crates/ml-ext/src/crx.rs crates/ml-ext/src/lib.rs
  git commit -m "test(ext): add unit tests for CRX3 verification and hardened ZIP unpacking"
  ```

---

### Task 5: Documentation fulfillment & GitHub CI verification

**Files:**
- Modify: `docs/03-chrome-extension-spec.md`
- Modify: `docs/05-roadmap.md`
- Modify: `docs/06-engineering-handbook.md`

- [ ] **Step 1: Update `docs/03-chrome-extension-spec.md`, `docs/05-roadmap.md`, and `docs/06-engineering-handbook.md` to mark CRX3 verification and safe ZIP unpacking complete**
- [ ] **Step 2: Commit docs updates (`docs: document Phase F2 CRX3 verification and safe ZIP unpacking`)**
- [ ] **Step 3: Push feature branch `feat/ext-crx-verifier` and open a PR flagging `crates/ml-ext/src/crx.rs` as security-sensitive per `AGENTS.md`**
- [ ] **Step 4: Monitor GitHub Actions CI (`Fast CI` + `Windows CI`) until all checks pass (`fmt`, `deny`, `clippy`, `nextest`). Fix any compiler/clippy/test failures via commits pushed to CI.**
