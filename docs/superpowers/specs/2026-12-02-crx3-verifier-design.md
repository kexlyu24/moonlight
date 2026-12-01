# CRX3 Package Verification & Safe ZIP Unpacking — Design Spec

Date: 2026-12-02
Status: Approved
Related docs: `docs/02-technical-architecture.md`, `docs/03-chrome-extension-spec.md`, `docs/05-roadmap.md`

## Goal

Implement Chrome CRX3 extension package verification (`CrxVerifier`) and hardened ZIP unpacking (`unpack_verified_crx`) in `crates/ml-ext`, enforcing every security requirement in `AGENTS.md` and `docs/03-chrome-extension-spec.md`.

## Security Requirements (Hard Rules)

- Zero `unwrap()` or `expect()` on any untrusted input path (CRX bytes, protobuf headers, signatures, ZIP entries, paths, manifest JSON).
- Verify CRX3 magic (`Cr24`), version (`3`), bounded header length, protobuf `CrxFileHeader` & `SignedData`, and at least one cryptographic developer-key proof (RSA PKCS#1 v1.5 SHA-256 or ECDSA P-256 SHA-256) BEFORE any ZIP extraction.
- Derive the 32-character Chrome extension ID (`a`–`p` base16 of the first 16 bytes of `SHA-256(public_key)`) and verify it matches both `SignedData.crx_id` and any caller-supplied expected extension ID.
- Reject ZIP path traversal (`..`, absolute paths, Windows drive prefixes, backslashes, NUL bytes, symlinks) and enforce hard limits (max file count, max single-file size, max total uncompressed size) to prevent ZIP bombs.
- Validate the extracted `manifest.json` using `parse_manifest()` (Manifest V3 required).
- Keep `crates/ml-ext` strictly free of any `servo` dependency.

## Dependencies

Align versions with existing `Cargo.lock` entries where available to avoid duplicate dependencies (`cargo deny check`):
- `prost = "0.13"` (hand-defined `#[derive(prost::Message)]` structs; no `protoc` build tool required)
- `zip = { version = "2.2", default-features = false, features = ["deflate"] }` (pure Rust deflate)
- `rsa = { version = "0.9", features = ["sha2"] }` (already in `Cargo.lock` as `0.9.10`)
- `p256 = { version = "0.13", features = ["ecdsa"] }` (already in `Cargo.lock` as `0.13.2`)
- `sha2 = "0.10"` (already in `Cargo.lock` as `0.10.9`)
- `pkcs8 = "0.10"` (already in `Cargo.lock` as `0.10.2`, for SubjectPublicKeyInfo DER decoding)

## Module Design (`crates/ml-ext/src/crx.rs`)

### Public Types
- `CrxError` (`thiserror::Error`): structured variants for `TruncatedHeader`, `InvalidMagic`, `UnsupportedVersion(u32)`, `HeaderTooLarge(u32)`, `ProtobufDecode(String)`, `MissingSignedData`, `InvalidCrxIdLength(usize)`, `NoValidSignature`, `ExtensionIdMismatch { expected, actual }`, `ZipError(String)`, `UnsafeZipPath(String)`, `SymlinkNotAllowed(String)`, `ArchiveLimitExceeded(String)`, `MissingManifest`, `InvalidManifest(ManifestError)`, `Io(String)`.
- `UnpackLimits`: configurable caps with safe defaults (`max_files: 5_000`, `max_file_bytes: 50 * 1024 * 1024`, `max_total_bytes: 100 * 1024 * 1024`, `max_header_bytes: 1024 * 1024`).
- `VerifiedCrx<'a>`: `extension_id: String`, `crx_id: [u8; 16]`, `zip_bytes: &'a [u8]`.
- `UnpackedExtension`: `extension_id: String`, `manifest: ManifestV3`, `files_extracted: usize`, `total_bytes: u64`.

### Public Functions
- `derive_extension_id(public_key_der: &[u8]) -> ([u8; 16], String)`
- `encode_crx_id(crx_id: &[u8; 16]) -> String`
- `CrxVerifier::verify<'a>(bytes: &'a [u8], expected_id: Option<&str>) -> Result<VerifiedCrx<'a>, CrxError>`
- `CrxVerifier::verify_with_limits<'a>(bytes: &'a [u8], expected_id: Option<&str>, limits: &UnpackLimits) -> Result<VerifiedCrx<'a>, CrxError>`
- `unpack_verified_crx(verified: &VerifiedCrx<'_>, dest_dir: &Path, limits: &UnpackLimits) -> Result<UnpackedExtension, CrxError>`

## Verification Strategy

All compilation, formatting, clippy, license/advisory audit, and unit testing run exclusively on **GitHub Actions CI** (no local Cargo builds on the low-spec VPS).
