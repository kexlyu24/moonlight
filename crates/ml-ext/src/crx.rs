//! CRX3 extension package verification and hardened ZIP unpacking.
//!
//! Security-sensitive module: zero `unwrap()` / `expect()` on untrusted input paths.
//! Implements the verification pipeline defined in `docs/03-chrome-extension-spec.md`:
//! 1. Validate `Cr24` magic bytes, format version 3, and header size cap.
//! 2. Decode protobuf `CrxFileHeader` and `SignedData`.
//! 3. Verify at least one developer-key proof (RSA PKCS#1 v1.5 SHA-256 or ECDSA P-256 SHA-256)
//!    over the CRX3 signed payload and ensure the signing key hashes to `SignedData.crx_id`.
//! 4. Derive the 32-character Chrome extension ID and match any expected ID.
//! 5. Unpack the ZIP payload with path-traversal, symlink, and decompression-bomb protections.
//! 6. Parse and validate `manifest.json` as Manifest V3.

use crate::{parse_manifest, ManifestError, ManifestV3};
use p256::ecdsa::{Signature as P256Signature, VerifyingKey as P256VerifyingKey};
use pkcs8::DecodePublicKey;
use prost::Message;
use rsa::pkcs1v15::{Signature as RsaSignature, VerifyingKey as RsaVerifyingKey};
use rsa::signature::hazmat::PrehashVerifier;
use rsa::traits::PublicKeyParts;
use rsa::RsaPublicKey;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Cursor, Read};
use std::path::{Component, Path, PathBuf};
use thiserror::Error;
use zip::ZipArchive;

/// CRX3 magic header (`Cr24`).
pub const CRX3_MAGIC: &[u8; 4] = b"Cr24";

/// Required CRX format version.
pub const CRX3_VERSION: u32 = 3;

/// Fixed domain-separation prefix signed in every CRX3 package.
pub const CRX3_SIGNED_DATA_PREFIX: &[u8] = b"CRX3 SignedData\x00";

/// Length of the binary CRX ID (first 16 bytes of SHA-256 of the SPKI public key).
const CRX_ID_BYTE_LEN: usize = 16;

/// Size of the fixed CRX3 preamble: 4-byte magic + 4-byte version + 4-byte header length.
const CRX3_PREAMBLE_LEN: usize = 12;

/// Minimum RSA modulus size in bytes (2048 bits, matching Chromium's CRX3 verifier).
const MIN_RSA_MODULUS_BYTES: usize = 256;

/// Maximum RSA modulus size in bytes (8192 bits) to bound verification CPU cost.
const MAX_RSA_MODULUS_BYTES: usize = 1024;

/// Maximum number of signature proofs allowed in a single CRX3 header.
const MAX_PROOFS_PER_HEADER: usize = 32;

/// Hard safety limits enforced during CRX3 verification and ZIP extraction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnpackLimits {
    /// Maximum allowed protobuf header size in bytes (default: 1 MiB).
    pub max_header_bytes: u32,
    /// Maximum number of entries allowed in the ZIP archive (default: 5,000).
    pub max_files: usize,
    /// Maximum uncompressed size of any single file in bytes (default: 50 MiB).
    pub max_file_bytes: u64,
    /// Maximum total uncompressed size across all files in bytes (default: 100 MiB).
    pub max_total_bytes: u64,
}

impl Default for UnpackLimits {
    fn default() -> Self {
        Self {
            max_header_bytes: 1024 * 1024,
            max_files: 5_000,
            max_file_bytes: 50 * 1024 * 1024,
            max_total_bytes: 100 * 1024 * 1024,
        }
    }
}

/// Errors produced during CRX3 verification or safe ZIP unpacking.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CrxError {
    #[error("CRX3 package is truncated or shorter than required header")]
    TruncatedHeader,
    #[error("invalid CRX magic bytes (expected 'Cr24')")]
    InvalidMagic,
    #[error("unsupported CRX format version {0}: Moonlight requires CRX3")]
    UnsupportedVersion(u32),
    #[error("CRX3 header size {0} bytes exceeds allowed limit")]
    HeaderTooLarge(u32),
    #[error("failed to decode CRX3 protobuf header: {0}")]
    ProtobufDecode(String),
    #[error("CRX3 header is missing signed_header_data")]
    MissingSignedData,
    #[error("CRX3 signed_data.crx_id has invalid length {0} (expected 16 bytes)")]
    InvalidCrxIdLength(usize),
    #[error("no valid developer signature matching the extension key was found")]
    NoValidSignature,
    #[error("extension ID mismatch: expected '{expected}', got '{actual}'")]
    ExtensionIdMismatch { expected: String, actual: String },
    #[error("ZIP archive error: {0}")]
    ZipError(String),
    #[error("unsafe ZIP entry path rejected: '{0}'")]
    UnsafeZipPath(String),
    #[error("symbolic link entry rejected in extension archive: '{0}'")]
    SymlinkNotAllowed(String),
    #[error("archive safety limit exceeded: {0}")]
    ArchiveLimitExceeded(String),
    #[error("extension archive is missing required manifest.json")]
    MissingManifest,
    #[error("invalid manifest.json: {0}")]
    InvalidManifest(#[from] ManifestError),
    #[error("filesystem I/O error: {0}")]
    Io(String),
}

/// A cryptographically verified CRX3 package referencing its ZIP payload slice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedCrx<'a> {
    /// 32-character Chrome extension ID (`a`–`p` alphabet).
    pub extension_id: String,
    /// Raw 16-byte CRX ID prefix of `SHA-256(public_key)`.
    pub crx_id: [u8; CRX_ID_BYTE_LEN],
    /// Verified ZIP archive bytes following the CRX3 header.
    pub zip_bytes: &'a [u8],
}

/// Metadata returned after safely unpacking and validating a verified CRX3 package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnpackedExtension {
    /// Verified 32-character Chrome extension ID.
    pub extension_id: String,
    /// Parsed and validated Manifest V3.
    pub manifest: ManifestV3,
    /// Number of regular files extracted.
    pub files_extracted: usize,
    /// Total uncompressed bytes written to disk.
    pub total_bytes: u64,
}

/// Protobuf representation of Chromium's `crx_file.CrxFileHeader`.
#[derive(Clone, PartialEq, Message)]
struct CrxFileHeader {
    #[prost(message, repeated, tag = "2")]
    sha256_with_rsa: Vec<AsymmetricKeyProof>,
    #[prost(message, repeated, tag = "3")]
    sha256_with_ecdsa: Vec<AsymmetricKeyProof>,
    #[prost(bytes = "vec", optional, tag = "10000")]
    signed_header_data: Option<Vec<u8>>,
}

/// Protobuf representation of Chromium's `crx_file.AsymmetricKeyProof`.
#[derive(Clone, PartialEq, Message)]
struct AsymmetricKeyProof {
    #[prost(bytes = "vec", optional, tag = "1")]
    public_key: Option<Vec<u8>>,
    #[prost(bytes = "vec", optional, tag = "2")]
    signature: Option<Vec<u8>>,
}

/// Protobuf representation of Chromium's `crx_file.SignedData`.
#[derive(Clone, PartialEq, Message)]
struct SignedData {
    #[prost(bytes = "vec", optional, tag = "1")]
    crx_id: Option<Vec<u8>>,
}

/// Encode a 16-byte CRX ID into Chrome's 32-character `a`–`p` extension ID format.
pub fn encode_crx_id(crx_id: &[u8; CRX_ID_BYTE_LEN]) -> String {
    let mut out = String::with_capacity(CRX_ID_BYTE_LEN * 2);
    for &byte in crx_id {
        let hi = (byte >> 4) & 0x0f;
        let lo = byte & 0x0f;
        out.push((b'a' + hi) as char);
        out.push((b'a' + lo) as char);
    }
    out
}

/// Derive the raw 16-byte CRX ID and 32-character Chrome extension ID from a DER-encoded SPKI public key.
pub fn derive_extension_id(public_key_der: &[u8]) -> ([u8; CRX_ID_BYTE_LEN], String) {
    let digest = Sha256::digest(public_key_der);
    let mut crx_id = [0u8; CRX_ID_BYTE_LEN];
    crx_id.copy_from_slice(&digest[..CRX_ID_BYTE_LEN]);
    let ext_id = encode_crx_id(&crx_id);
    (crx_id, ext_id)
}

/// Verifier for Chrome CRX3 extension packages.
pub struct CrxVerifier;

impl CrxVerifier {
    /// Verify a CRX3 package using default [`UnpackLimits`].
    pub fn verify<'a>(
        bytes: &'a [u8],
        expected_id: Option<&str>,
    ) -> Result<VerifiedCrx<'a>, CrxError> {
        Self::verify_with_limits(bytes, expected_id, &UnpackLimits::default())
    }

    /// Verify a CRX3 package with custom [`UnpackLimits`].
    pub fn verify_with_limits<'a>(
        bytes: &'a [u8],
        expected_id: Option<&str>,
        limits: &UnpackLimits,
    ) -> Result<VerifiedCrx<'a>, CrxError> {
        if bytes.len() < CRX3_PREAMBLE_LEN {
            return Err(CrxError::TruncatedHeader);
        }

        if &bytes[..4] != CRX3_MAGIC {
            return Err(CrxError::InvalidMagic);
        }

        let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        if version != CRX3_VERSION {
            return Err(CrxError::UnsupportedVersion(version));
        }

        let header_size = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        if header_size > limits.max_header_bytes {
            return Err(CrxError::HeaderTooLarge(header_size));
        }

        let header_end = CRX3_PREAMBLE_LEN
            .checked_add(header_size as usize)
            .ok_or(CrxError::TruncatedHeader)?;
        if header_end > bytes.len() {
            return Err(CrxError::TruncatedHeader);
        }

        let header_bytes = &bytes[CRX3_PREAMBLE_LEN..header_end];
        let zip_bytes = &bytes[header_end..];

        let header = CrxFileHeader::decode(header_bytes)
            .map_err(|e| CrxError::ProtobufDecode(e.to_string()))?;

        let signed_header_data = header
            .signed_header_data
            .as_deref()
            .ok_or(CrxError::MissingSignedData)?;

        let signed_data = SignedData::decode(signed_header_data)
            .map_err(|e| CrxError::ProtobufDecode(e.to_string()))?;

        let raw_crx_id = signed_data
            .crx_id
            .as_deref()
            .ok_or(CrxError::InvalidCrxIdLength(0))?;
        let crx_id: [u8; CRX_ID_BYTE_LEN] = raw_crx_id
            .try_into()
            .map_err(|_| CrxError::InvalidCrxIdLength(raw_crx_id.len()))?;

        let total_proofs = header
            .sha256_with_rsa
            .len()
            .saturating_add(header.sha256_with_ecdsa.len());
        if total_proofs > MAX_PROOFS_PER_HEADER {
            return Err(CrxError::ArchiveLimitExceeded(format!(
                "CRX3 header contains {total_proofs} signature proofs (limit {MAX_PROOFS_PER_HEADER})"
            )));
        }

        let signed_len_u32 = u32::try_from(signed_header_data.len())
            .map_err(|_| CrxError::HeaderTooLarge(u32::MAX))?;

        // Compute the SHA-256 digest incrementally once without copying `zip_bytes`.
        let mut hasher = Sha256::new();
        hasher.update(CRX3_SIGNED_DATA_PREFIX);
        hasher.update(signed_len_u32.to_le_bytes());
        hasher.update(signed_header_data);
        hasher.update(zip_bytes);
        let payload_digest = hasher.finalize();

        let mut verified_matching_key = false;

        for proof in &header.sha256_with_rsa {
            if let (Some(pk), Some(sig)) = (proof.public_key.as_deref(), proof.signature.as_deref())
            {
                let (derived_id, _) = derive_extension_id(pk);
                if derived_id == crx_id && verify_rsa_proof(pk, sig, &payload_digest) {
                    verified_matching_key = true;
                    break;
                }
            }
        }

        if !verified_matching_key {
            for proof in &header.sha256_with_ecdsa {
                if let (Some(pk), Some(sig)) =
                    (proof.public_key.as_deref(), proof.signature.as_deref())
                {
                    let (derived_id, _) = derive_extension_id(pk);
                    if derived_id == crx_id && verify_ecdsa_proof(pk, sig, &payload_digest) {
                        verified_matching_key = true;
                        break;
                    }
                }
            }
        }

        if !verified_matching_key {
            return Err(CrxError::NoValidSignature);
        }

        let extension_id = encode_crx_id(&crx_id);
        if let Some(expected) = expected_id {
            if !expected.eq_ignore_ascii_case(&extension_id) {
                return Err(CrxError::ExtensionIdMismatch {
                    expected: expected.to_string(),
                    actual: extension_id,
                });
            }
        }

        Ok(VerifiedCrx {
            extension_id,
            crx_id,
            zip_bytes,
        })
    }
}

fn verify_rsa_proof(public_key_der: &[u8], signature_bytes: &[u8], payload_digest: &[u8]) -> bool {
    let Ok(public_key) = RsaPublicKey::from_public_key_der(public_key_der) else {
        return false;
    };
    let modulus_bytes = public_key.size();
    if !(MIN_RSA_MODULUS_BYTES..=MAX_RSA_MODULUS_BYTES).contains(&modulus_bytes) {
        return false;
    }
    let Ok(signature) = RsaSignature::try_from(signature_bytes) else {
        return false;
    };
    let verifying_key = RsaVerifyingKey::<Sha256>::new(public_key);
    verifying_key
        .verify_prehash(payload_digest, &signature)
        .is_ok()
}

fn verify_ecdsa_proof(
    public_key_der: &[u8],
    signature_bytes: &[u8],
    payload_digest: &[u8],
) -> bool {
    let Ok(verifying_key) = P256VerifyingKey::from_public_key_der(public_key_der) else {
        return false;
    };
    let Ok(signature) = P256Signature::from_der(signature_bytes) else {
        return false;
    };
    verifying_key
        .verify_prehash(payload_digest, &signature)
        .is_ok()
}

fn is_windows_reserved_name(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or("");
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Validate and normalize a ZIP entry path, rejecting traversal, absolute paths,
/// backslashes, Windows drive prefixes, reserved DOS device names, trailing dots/spaces,
/// and NUL bytes.
pub fn sanitize_zip_entry_path(raw_name: &str) -> Result<PathBuf, CrxError> {
    if raw_name.is_empty()
        || raw_name.contains('\0')
        || raw_name.contains('\\')
        || raw_name.starts_with('/')
    {
        return Err(CrxError::UnsafeZipPath(raw_name.to_string()));
    }

    let trimmed = raw_name.trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(CrxError::UnsafeZipPath(raw_name.to_string()));
    }

    let mut clean = PathBuf::new();
    for component in Path::new(trimmed).components() {
        match component {
            Component::Normal(seg) => {
                let Some(seg_str) = seg.to_str() else {
                    return Err(CrxError::UnsafeZipPath(raw_name.to_string()));
                };
                if seg_str.is_empty()
                    || seg_str.contains(':')
                    || seg_str.ends_with('.')
                    || seg_str.ends_with(' ')
                    || is_windows_reserved_name(seg_str)
                {
                    return Err(CrxError::UnsafeZipPath(raw_name.to_string()));
                }
                clean.push(seg_str);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(CrxError::UnsafeZipPath(raw_name.to_string()));
            }
        }
    }

    if clean.as_os_str().is_empty() {
        return Err(CrxError::UnsafeZipPath(raw_name.to_string()));
    }

    Ok(clean)
}

/// Rollback guard that removes all extracted artifacts if unpacking or validation fails.
struct CleanupGuard<'a> {
    dest_dir: &'a Path,
    created_dest_dir: bool,
    armed: bool,
}

impl<'a> CleanupGuard<'a> {
    fn new(dest_dir: &'a Path, created_dest_dir: bool) -> Self {
        Self {
            dest_dir,
            created_dest_dir,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CleanupGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if self.created_dest_dir {
            let _ = fs::remove_dir_all(self.dest_dir);
        } else if let Ok(entries) = fs::read_dir(self.dest_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let _ = fs::remove_file(&path);
                let _ = fs::remove_dir_all(&path);
            }
        }
    }
}

/// Safely unpack a cryptographically verified CRX3 package into a fresh or empty `dest_dir`
/// and validate its exact-case `manifest.json` as Manifest V3. Any error rolls back all
/// extracted files cleanly.
pub fn unpack_verified_crx(
    verified: &VerifiedCrx<'_>,
    dest_dir: &Path,
    limits: &UnpackLimits,
) -> Result<UnpackedExtension, CrxError> {
    let cursor = Cursor::new(verified.zip_bytes);
    let mut archive = ZipArchive::new(cursor).map_err(|e| CrxError::ZipError(e.to_string()))?;

    if archive.len() > limits.max_files {
        return Err(CrxError::ArchiveLimitExceeded(format!(
            "entry count {} exceeds limit {}",
            archive.len(),
            limits.max_files
        )));
    }

    archive
        .validate_header_consistency()
        .map_err(|e| CrxError::ZipError(e.to_string()))?;

    let created_dest_dir = if dest_dir.exists() {
        if !dest_dir.is_dir() {
            return Err(CrxError::Io(
                "destination path exists and is not a directory".to_string(),
            ));
        }
        let mut iter = fs::read_dir(dest_dir).map_err(|e| CrxError::Io(e.to_string()))?;
        if iter.next().is_some() {
            return Err(CrxError::Io(
                "destination directory must be empty before unpacking".to_string(),
            ));
        }
        false
    } else {
        fs::create_dir_all(dest_dir).map_err(|e| CrxError::Io(e.to_string()))?;
        true
    };

    let mut guard = CleanupGuard::new(dest_dir, created_dest_dir);

    let mut files_extracted: usize = 0;
    let mut total_bytes: u64 = 0;
    let mut seen_case_folded: HashSet<String> = HashSet::with_capacity(archive.len());
    let mut has_exact_manifest = false;

    for idx in 0..archive.len() {
        let entry = archive
            .by_index(idx)
            .map_err(|e| CrxError::ZipError(e.to_string()))?;
        let raw_name = entry
            .name()
            .map_err(|e| CrxError::ZipError(e.to_string()))?
            .into_owned();

        let is_unix_symlink = entry
            .unix_mode()
            .is_some_and(|mode| (mode & 0o170000) == 0o120000);
        if entry.is_symlink() || is_unix_symlink {
            return Err(CrxError::SymlinkNotAllowed(raw_name));
        }

        let rel_path = sanitize_zip_entry_path(&raw_name)?;
        let folded_key = rel_path.to_string_lossy().to_ascii_lowercase();
        if !seen_case_folded.insert(folded_key) {
            return Err(CrxError::UnsafeZipPath(raw_name));
        }

        let out_path = dest_dir.join(&rel_path);

        if entry.is_dir() {
            fs::create_dir_all(&out_path).map_err(|e| CrxError::Io(e.to_string()))?;
            continue;
        }

        if rel_path == Path::new("manifest.json") {
            has_exact_manifest = true;
        }

        files_extracted = files_extracted
            .checked_add(1)
            .ok_or_else(|| CrxError::ArchiveLimitExceeded("file counter overflow".to_string()))?;
        if files_extracted > limits.max_files {
            return Err(CrxError::ArchiveLimitExceeded(format!(
                "file count exceeds limit {}",
                limits.max_files
            )));
        }

        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent).map_err(|e| CrxError::Io(e.to_string()))?;
        }

        let remaining_total = limits.max_total_bytes.saturating_sub(total_bytes);
        let max_for_file = limits.max_file_bytes.min(remaining_total);

        let mut out_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&out_path)
            .map_err(|e| CrxError::Io(e.to_string()))?;
        let mut limited_reader = entry.take(max_for_file.saturating_add(1));
        let written = io::copy(&mut limited_reader, &mut out_file)
            .map_err(|e| CrxError::Io(e.to_string()))?;

        if written > max_for_file {
            return Err(CrxError::ArchiveLimitExceeded(format!(
                "entry '{raw_name}' exceeds uncompressed size limit"
            )));
        }

        total_bytes = total_bytes.checked_add(written).ok_or_else(|| {
            CrxError::ArchiveLimitExceeded("total byte count overflow".to_string())
        })?;
    }

    if !has_exact_manifest {
        return Err(CrxError::MissingManifest);
    }

    let manifest_path = dest_dir.join("manifest.json");
    let manifest_raw =
        fs::read_to_string(&manifest_path).map_err(|e| CrxError::Io(e.to_string()))?;
    let manifest = parse_manifest(&manifest_raw)?;

    guard.disarm();

    Ok(UnpackedExtension {
        extension_id: verified.extension_id.clone(),
        manifest,
        files_extracted,
        total_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::SigningKey as P256SigningKey;
    use pkcs8::EncodePublicKey;
    use rand::rngs::StdRng;
    use rand::SeedableRng;
    use rsa::pkcs1v15::SigningKey as RsaSigningKey;
    use rsa::signature::{SignatureEncoding, Signer};
    use rsa::RsaPrivateKey;
    use std::io::Write;
    use tempfile::tempdir;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    const VALID_MV3_MANIFEST: &str = r#"{
        "manifest_version": 3,
        "name": "Test CRX3 Extension",
        "version": "1.2.3",
        "permissions": ["storage"]
    }"#;

    const INVALID_MV2_MANIFEST: &str = r#"{
        "manifest_version": 2,
        "name": "Legacy MV2 Extension",
        "version": "1.0.0"
    }"#;

    fn build_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut buf);
            for (name, data) in entries {
                let opts =
                    SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
                writer
                    .start_file(*name, opts)
                    .expect("start zip file entry");
                writer.write_all(data).expect("write zip entry data");
            }
            writer.finish().expect("finish zip archive");
        }
        buf.into_inner()
    }

    fn build_signed_payload(signed_header_data: &[u8], zip_bytes: &[u8]) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend_from_slice(CRX3_SIGNED_DATA_PREFIX);
        payload.extend_from_slice(&(signed_header_data.len() as u32).to_le_bytes());
        payload.extend_from_slice(signed_header_data);
        payload.extend_from_slice(zip_bytes);
        payload
    }

    fn assemble_crx3(header: &CrxFileHeader, zip_bytes: &[u8]) -> Vec<u8> {
        let header_bytes = header.encode_to_vec();
        let mut out = Vec::with_capacity(12 + header_bytes.len() + zip_bytes.len());
        out.extend_from_slice(CRX3_MAGIC);
        out.extend_from_slice(&CRX3_VERSION.to_le_bytes());
        out.extend_from_slice(&(header_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&header_bytes);
        out.extend_from_slice(zip_bytes);
        out
    }

    fn make_rsa_crx3(zip_bytes: &[u8], seed: u64) -> (Vec<u8>, String) {
        let mut rng = StdRng::seed_from_u64(seed);
        let priv_key = RsaPrivateKey::new(&mut rng, 2048).expect("generate RSA-2048 key");
        let spki_der = priv_key
            .to_public_key()
            .to_public_key_der()
            .expect("encode RSA SPKI DER")
            .as_bytes()
            .to_vec();
        let (crx_id, ext_id) = derive_extension_id(&spki_der);

        let signed_header_data = SignedData {
            crx_id: Some(crx_id.to_vec()),
        }
        .encode_to_vec();
        let signed_payload = build_signed_payload(&signed_header_data, zip_bytes);

        let signing_key = RsaSigningKey::<Sha256>::new(priv_key);
        let sig = signing_key.sign(&signed_payload).to_bytes().to_vec();

        let header = CrxFileHeader {
            sha256_with_rsa: vec![AsymmetricKeyProof {
                public_key: Some(spki_der),
                signature: Some(sig),
            }],
            sha256_with_ecdsa: Vec::new(),
            signed_header_data: Some(signed_header_data),
        };

        (assemble_crx3(&header, zip_bytes), ext_id)
    }

    fn make_ecdsa_crx3(zip_bytes: &[u8], seed: u64) -> (Vec<u8>, String) {
        let mut rng = StdRng::seed_from_u64(seed);
        let signing_key = P256SigningKey::random(&mut rng);
        let spki_der = signing_key
            .verifying_key()
            .to_public_key_der()
            .expect("encode P-256 SPKI DER")
            .as_bytes()
            .to_vec();
        let (crx_id, ext_id) = derive_extension_id(&spki_der);

        let signed_header_data = SignedData {
            crx_id: Some(crx_id.to_vec()),
        }
        .encode_to_vec();
        let signed_payload = build_signed_payload(&signed_header_data, zip_bytes);

        let sig: P256Signature = signing_key.sign(&signed_payload);
        let der_sig = sig.to_der().as_bytes().to_vec();

        let header = CrxFileHeader {
            sha256_with_rsa: Vec::new(),
            sha256_with_ecdsa: vec![AsymmetricKeyProof {
                public_key: Some(spki_der),
                signature: Some(der_sig),
            }],
            signed_header_data: Some(signed_header_data),
        };

        (assemble_crx3(&header, zip_bytes), ext_id)
    }

    #[test]
    fn test_verify_and_unpack_valid_rsa_crx3() {
        let zip_bytes = build_zip(&[
            ("manifest.json", VALID_MV3_MANIFEST.as_bytes()),
            ("bg/worker.js", b"console.log('ok');"),
        ]);
        let (crx_bytes, expected_id) = make_rsa_crx3(&zip_bytes, 101);

        let verified = CrxVerifier::verify(&crx_bytes, Some(&expected_id))
            .expect("valid RSA CRX3 should verify");
        assert_eq!(verified.extension_id, expected_id);
        assert_eq!(verified.extension_id.len(), 32);
        assert!(verified
            .extension_id
            .chars()
            .all(|c| ('a'..='p').contains(&c)));

        let dir = tempdir().expect("create tempdir");
        let unpacked = unpack_verified_crx(&verified, dir.path(), &UnpackLimits::default())
            .expect("valid RSA CRX3 should unpack");
        assert_eq!(unpacked.extension_id, expected_id);
        assert_eq!(unpacked.manifest.name, "Test CRX3 Extension");
        assert_eq!(unpacked.files_extracted, 2);
        assert!(dir.path().join("bg/worker.js").is_file());
    }

    #[test]
    fn test_verify_and_unpack_valid_ecdsa_p256_crx3() {
        let zip_bytes = build_zip(&[("manifest.json", VALID_MV3_MANIFEST.as_bytes())]);
        let (crx_bytes, expected_id) = make_ecdsa_crx3(&zip_bytes, 202);

        let verified = CrxVerifier::verify(&crx_bytes, Some(&expected_id))
            .expect("valid ECDSA P-256 CRX3 should verify");
        assert_eq!(verified.extension_id, expected_id);

        let dir = tempdir().expect("create tempdir");
        let unpacked = unpack_verified_crx(&verified, dir.path(), &UnpackLimits::default())
            .expect("valid ECDSA CRX3 should unpack");
        assert_eq!(unpacked.manifest.version, "1.2.3");
        assert_eq!(unpacked.files_extracted, 1);
    }

    #[test]
    fn test_reject_invalid_magic_and_version_and_truncated_header() {
        assert_eq!(
            CrxVerifier::verify(b"short", None),
            Err(CrxError::TruncatedHeader)
        );

        let mut bad_magic = vec![0u8; 16];
        bad_magic[..4].copy_from_slice(b"NOPE");
        assert_eq!(
            CrxVerifier::verify(&bad_magic, None),
            Err(CrxError::InvalidMagic)
        );

        let mut crx2 = Vec::new();
        crx2.extend_from_slice(CRX3_MAGIC);
        crx2.extend_from_slice(&2u32.to_le_bytes());
        crx2.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(
            CrxVerifier::verify(&crx2, None),
            Err(CrxError::UnsupportedVersion(2))
        );

        let mut truncated = Vec::new();
        truncated.extend_from_slice(CRX3_MAGIC);
        truncated.extend_from_slice(&3u32.to_le_bytes());
        truncated.extend_from_slice(&100u32.to_le_bytes());
        truncated.extend_from_slice(&[0u8; 10]);
        assert_eq!(
            CrxVerifier::verify(&truncated, None),
            Err(CrxError::TruncatedHeader)
        );
    }

    #[test]
    fn test_reject_header_exceeding_limit() {
        let mut oversized = Vec::new();
        oversized.extend_from_slice(CRX3_MAGIC);
        oversized.extend_from_slice(&3u32.to_le_bytes());
        oversized.extend_from_slice(&2048u32.to_le_bytes());
        oversized.extend_from_slice(&vec![0u8; 2048]);

        let limits = UnpackLimits {
            max_header_bytes: 512,
            ..UnpackLimits::default()
        };
        assert_eq!(
            CrxVerifier::verify_with_limits(&oversized, None, &limits),
            Err(CrxError::HeaderTooLarge(2048))
        );
    }

    #[test]
    fn test_reject_tampered_zip_payload() {
        let zip_bytes = build_zip(&[("manifest.json", VALID_MV3_MANIFEST.as_bytes())]);
        let (mut crx_bytes, ext_id) = make_ecdsa_crx3(&zip_bytes, 303);

        // Flip 1 bit in the ZIP payload after signing
        let last = crx_bytes.len() - 1;
        crx_bytes[last] ^= 0x01;

        assert_eq!(
            CrxVerifier::verify(&crx_bytes, Some(&ext_id)),
            Err(CrxError::NoValidSignature)
        );
    }

    #[test]
    fn test_reject_key_id_substitution_attack() {
        let zip_bytes = build_zip(&[("manifest.json", VALID_MV3_MANIFEST.as_bytes())]);
        let mut rng_a = StdRng::seed_from_u64(401);
        let mut rng_b = StdRng::seed_from_u64(402);
        let key_a = P256SigningKey::random(&mut rng_a);
        let key_b = P256SigningKey::random(&mut rng_b);

        let spki_a = key_a
            .verifying_key()
            .to_public_key_der()
            .expect("encode key A")
            .as_bytes()
            .to_vec();
        let spki_b = key_b
            .verifying_key()
            .to_public_key_der()
            .expect("encode key B")
            .as_bytes()
            .to_vec();
        let (crx_id_a, _) = derive_extension_id(&spki_a);

        // Claim key A's crx_id inside SignedData, but sign with key B
        let signed_header_data = SignedData {
            crx_id: Some(crx_id_a.to_vec()),
        }
        .encode_to_vec();
        let signed_payload = build_signed_payload(&signed_header_data, &zip_bytes);
        let sig_b: P256Signature = key_b.sign(&signed_payload);

        let header = CrxFileHeader {
            sha256_with_rsa: Vec::new(),
            sha256_with_ecdsa: vec![AsymmetricKeyProof {
                public_key: Some(spki_b),
                signature: Some(sig_b.to_der().as_bytes().to_vec()),
            }],
            signed_header_data: Some(signed_header_data),
        };
        let forged_crx = assemble_crx3(&header, &zip_bytes);

        assert_eq!(
            CrxVerifier::verify(&forged_crx, None),
            Err(CrxError::NoValidSignature)
        );
    }

    #[test]
    fn test_reject_expected_extension_id_mismatch() {
        let zip_bytes = build_zip(&[("manifest.json", VALID_MV3_MANIFEST.as_bytes())]);
        let (crx_bytes, actual_id) = make_ecdsa_crx3(&zip_bytes, 505);
        let wrong_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        assert_ne!(actual_id, wrong_id);

        assert_eq!(
            CrxVerifier::verify(&crx_bytes, Some(wrong_id)),
            Err(CrxError::ExtensionIdMismatch {
                expected: wrong_id.to_string(),
                actual: actual_id,
            })
        );
    }

    #[test]
    fn test_reject_zip_slip_and_unsafe_paths() {
        let unsafe_paths = [
            "../evil.js",
            "a/../../evil.js",
            "/etc/passwd",
            "C:\\evil.js",
            "C:/evil.js",
            "dir\\file.js",
            "foo\0bar.js",
            "",
        ];
        for path in unsafe_paths {
            assert!(
                matches!(
                    sanitize_zip_entry_path(path),
                    Err(CrxError::UnsafeZipPath(_))
                ),
                "path '{path}' must be rejected"
            );
        }

        let zip_bytes = build_zip(&[
            ("manifest.json", VALID_MV3_MANIFEST.as_bytes()),
            ("../escape.js", b"alert(1)"),
        ]);
        let (crx_bytes, ext_id) = make_ecdsa_crx3(&zip_bytes, 606);
        let verified = CrxVerifier::verify(&crx_bytes, Some(&ext_id)).expect("valid signature");

        let parent = tempdir().expect("create parent tempdir");
        let dest = parent.path().join("ext");
        let err = unpack_verified_crx(&verified, &dest, &UnpackLimits::default())
            .expect_err("ZIP slip entry must fail unpacking");
        assert!(matches!(err, CrxError::UnsafeZipPath(_)));
        assert!(!parent.path().join("escape.js").exists());
    }

    #[test]
    fn test_reject_zip_symlink() {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut buf);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            writer
                .start_file("manifest.json", opts)
                .expect("start manifest");
            writer
                .write_all(VALID_MV3_MANIFEST.as_bytes())
                .expect("write manifest");
            writer
                .add_symlink("link.js", "/etc/passwd", SimpleFileOptions::default())
                .expect("add symlink entry");
            writer.finish().expect("finish zip archive");
        }
        let zip_bytes = buf.into_inner();
        let (crx_bytes, ext_id) = make_ecdsa_crx3(&zip_bytes, 707);
        let verified = CrxVerifier::verify(&crx_bytes, Some(&ext_id)).expect("valid signature");

        let dir = tempdir().expect("create tempdir");
        let err = unpack_verified_crx(&verified, dir.path(), &UnpackLimits::default())
            .expect_err("symlink entry must be rejected");
        assert!(matches!(err, CrxError::SymlinkNotAllowed(_)));
    }

    #[test]
    fn test_reject_zip_bomb_file_and_total_and_count_limits() {
        let big_payload = vec![b'A'; 4096];
        let zip_bytes = build_zip(&[
            ("manifest.json", VALID_MV3_MANIFEST.as_bytes()),
            ("big.txt", &big_payload),
        ]);
        let (crx_bytes, ext_id) = make_ecdsa_crx3(&zip_bytes, 808);
        let verified = CrxVerifier::verify(&crx_bytes, Some(&ext_id)).expect("valid signature");

        // Per-file limit exceeded
        let dir1 = tempdir().expect("create tempdir");
        let per_file_limits = UnpackLimits {
            max_file_bytes: 1024,
            ..UnpackLimits::default()
        };
        assert!(matches!(
            unpack_verified_crx(&verified, dir1.path(), &per_file_limits),
            Err(CrxError::ArchiveLimitExceeded(_))
        ));

        // Total uncompressed limit exceeded
        let dir2 = tempdir().expect("create tempdir");
        let total_limits = UnpackLimits {
            max_file_bytes: 10_000,
            max_total_bytes: 2048,
            ..UnpackLimits::default()
        };
        assert!(matches!(
            unpack_verified_crx(&verified, dir2.path(), &total_limits),
            Err(CrxError::ArchiveLimitExceeded(_))
        ));

        // File count limit exceeded
        let dir3 = tempdir().expect("create tempdir");
        let count_limits = UnpackLimits {
            max_files: 1,
            ..UnpackLimits::default()
        };
        assert!(matches!(
            unpack_verified_crx(&verified, dir3.path(), &count_limits),
            Err(CrxError::ArchiveLimitExceeded(_))
        ));
    }

    #[test]
    fn test_reject_missing_manifest_and_manifest_v2() {
        // Missing manifest.json
        let zip_no_manifest = build_zip(&[("index.js", b"console.log(1);")]);
        let (crx_no_manifest, id1) = make_ecdsa_crx3(&zip_no_manifest, 901);
        let verified1 = CrxVerifier::verify(&crx_no_manifest, Some(&id1)).expect("valid signature");
        let dir1 = tempdir().expect("create tempdir");
        assert_eq!(
            unpack_verified_crx(&verified1, dir1.path(), &UnpackLimits::default()),
            Err(CrxError::MissingManifest)
        );

        // Manifest V2 rejected (and partial manifest.json cleaned up on failure)
        let zip_mv2 = build_zip(&[("manifest.json", INVALID_MV2_MANIFEST.as_bytes())]);
        let (crx_mv2, id2) = make_ecdsa_crx3(&zip_mv2, 902);
        let verified2 = CrxVerifier::verify(&crx_mv2, Some(&id2)).expect("valid signature");
        let dir2 = tempdir().expect("create tempdir");
        assert_eq!(
            unpack_verified_crx(&verified2, dir2.path(), &UnpackLimits::default()),
            Err(CrxError::InvalidManifest(
                ManifestError::UnsupportedVersion(2)
            ))
        );
        assert!(
            !dir2.path().join("manifest.json").exists(),
            "failed unpack must roll back extracted files"
        );
    }

    #[test]
    fn test_reject_weak_rsa_1024_key() {
        let zip_bytes = build_zip(&[("manifest.json", VALID_MV3_MANIFEST.as_bytes())]);
        let mut rng = StdRng::seed_from_u64(1001);
        let weak_key = RsaPrivateKey::new(&mut rng, 1024).expect("generate 1024-bit RSA key");
        let spki_der = weak_key
            .to_public_key()
            .to_public_key_der()
            .expect("encode weak RSA SPKI DER")
            .as_bytes()
            .to_vec();
        let (crx_id, _) = derive_extension_id(&spki_der);

        let signed_header_data = SignedData {
            crx_id: Some(crx_id.to_vec()),
        }
        .encode_to_vec();
        let signed_payload = build_signed_payload(&signed_header_data, &zip_bytes);
        let signing_key = RsaSigningKey::<Sha256>::new(weak_key);
        let sig = signing_key.sign(&signed_payload).to_bytes().to_vec();

        let header = CrxFileHeader {
            sha256_with_rsa: vec![AsymmetricKeyProof {
                public_key: Some(spki_der),
                signature: Some(sig),
            }],
            sha256_with_ecdsa: Vec::new(),
            signed_header_data: Some(signed_header_data),
        };
        let crx = assemble_crx3(&header, &zip_bytes);

        assert_eq!(
            CrxVerifier::verify(&crx, None),
            Err(CrxError::NoValidSignature)
        );
    }

    #[test]
    fn test_reject_too_many_proofs() {
        let zip_bytes = build_zip(&[("manifest.json", VALID_MV3_MANIFEST.as_bytes())]);
        let signed_header_data = SignedData {
            crx_id: Some(vec![0u8; 16]),
        }
        .encode_to_vec();
        let header = CrxFileHeader {
            sha256_with_rsa: vec![
                AsymmetricKeyProof {
                    public_key: Some(vec![1u8; 4]),
                    signature: Some(vec![2u8; 4]),
                };
                MAX_PROOFS_PER_HEADER + 1
            ],
            sha256_with_ecdsa: Vec::new(),
            signed_header_data: Some(signed_header_data),
        };
        let crx = assemble_crx3(&header, &zip_bytes);

        assert!(matches!(
            CrxVerifier::verify(&crx, None),
            Err(CrxError::ArchiveLimitExceeded(_))
        ));
    }

    #[test]
    fn test_reject_windows_reserved_names_and_trailing_dots() {
        let bad_names = [
            "CON",
            "aux.js",
            "dir/NUL.txt",
            "com1",
            "LPT9.json",
            "manifest.json.",
            "script.js ",
        ];
        for name in bad_names {
            assert!(
                matches!(
                    sanitize_zip_entry_path(name),
                    Err(CrxError::UnsafeZipPath(_))
                ),
                "Windows-unsafe path '{name}' must be rejected"
            );
        }
    }

    #[test]
    fn test_reject_case_colliding_entries_and_uppercase_manifest() {
        // Case-colliding duplicate entries
        let colliding_zip = build_zip(&[
            ("manifest.json", VALID_MV3_MANIFEST.as_bytes()),
            ("Manifest.json", INVALID_MV2_MANIFEST.as_bytes()),
        ]);
        let (crx1, id1) = make_ecdsa_crx3(&colliding_zip, 1101);
        let verified1 = CrxVerifier::verify(&crx1, Some(&id1)).expect("valid signature");
        let dir1 = tempdir().expect("create tempdir");
        assert!(matches!(
            unpack_verified_crx(&verified1, dir1.path(), &UnpackLimits::default()),
            Err(CrxError::UnsafeZipPath(_))
        ));
        assert!(
            fs::read_dir(dir1.path())
                .expect("read tempdir")
                .next()
                .is_none(),
            "colliding unpack must roll back cleanly"
        );

        // Uppercase MANIFEST.JSON must not satisfy exact-case manifest.json requirement
        let upper_zip = build_zip(&[("MANIFEST.JSON", VALID_MV3_MANIFEST.as_bytes())]);
        let (crx2, id2) = make_ecdsa_crx3(&upper_zip, 1102);
        let verified2 = CrxVerifier::verify(&crx2, Some(&id2)).expect("valid signature");
        let dir2 = tempdir().expect("create tempdir");
        assert_eq!(
            unpack_verified_crx(&verified2, dir2.path(), &UnpackLimits::default()),
            Err(CrxError::MissingManifest)
        );
    }

    #[test]
    fn test_reject_non_empty_dest_dir() {
        let zip_bytes = build_zip(&[("manifest.json", VALID_MV3_MANIFEST.as_bytes())]);
        let (crx_bytes, ext_id) = make_ecdsa_crx3(&zip_bytes, 1201);
        let verified = CrxVerifier::verify(&crx_bytes, Some(&ext_id)).expect("valid signature");

        let dir = tempdir().expect("create tempdir");
        fs::write(dir.path().join("stale.txt"), b"stale").expect("write stale file");

        assert!(matches!(
            unpack_verified_crx(&verified, dir.path(), &UnpackLimits::default()),
            Err(CrxError::Io(_))
        ));
        assert!(
            dir.path().join("stale.txt").exists(),
            "pre-existing files in rejected non-empty dir must remain untouched"
        );
    }
}
