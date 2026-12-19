//! Pluggable manifest signature verification and streaming digest traits.
//!
//! Host applications that must run inside OS or FIPS-validated cryptographic boundaries can supply
//! custom [`SignatureVerifier`] (optionally paired with a sidecar [`SigningKeySet`]) and
//! [`DigestProvider`] implementations on `UpdateEngine`, the platform builders
//! (`WindowsPlatform::with_engine`, `MacPlatform::with_engine`, `Linux::with_engine`), and the
//! `--apply-update` supervisor entry points (`apply::run_if_asked_with_digest`,
//! `windows::run_if_asked_with_digest`, `windows::supervisor::run_apply_args_with_digest`, and
//! `linux::run_if_asked_with_digest`), without altering manifest schemas or existing public struct
//! layouts (`TrustPolicy`, `ApplyHostConfig`, `SupervisorConfig`).
//!
//! To keep `default-features = false` callers backward-compatible, `runtime`, `in-app`, and
//! `delta` continue to imply the `sha` feature on desktop targets; callers disabling all of them
//! omit `rune-sha`, while callers enabling them can disable `ed25519` and inject a custom
//! [`DigestProvider`] and [`SignatureVerifier`] at runtime so built-in `ShaDigestProvider` and
//! [`Ed25519Verifier`] are not invoked.
//!
//! [`crate::trust::TrustPolicy`] and [`SigningKeySet`] enforce `signature_mode`, key-ID lookup,
//! revocation filtering, and threshold semantics (currently 1-of-N) *before* invoking
//! [`SignatureVerifier::verify`]. Note that RFC 8032 Ed25519's internal SHA-512 hash is intrinsic
//! to [`Ed25519Verifier`] itself and is **not** routed through [`DigestProvider`]; apps requiring
//! OS or FIPS-validated cryptography for manifest signature verification must replace
//! [`SignatureVerifier`] with their own OS/FIPS implementation.

#![forbid(unsafe_code)]

use std::io;
use std::sync::{Arc, OnceLock};

use crate::model::{Checksum, UpdateError, UpdateErrorKind};

/// A single active (non-revoked) public key entry supplied to [`SignatureVerifier::verify`] after
/// [`crate::trust::TrustPolicy`] and [`SigningKeySet`] resolution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerificationKey {
    id: Option<String>,
    bytes: Vec<u8>,
}

impl VerificationKey {
    /// Creates an unnamed verification key from raw or algorithm-encoded public key material
    /// (for example, a 32-byte Ed25519 verifying key or a DER/SPKI-encoded ECDSA P-256 key).
    pub fn new(bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            id: None,
            bytes: bytes.into(),
        }
    }

    /// Creates a verification key tagged with a stable identifier `id` for key-ID lookup and
    /// revocation filtering.
    pub fn with_id(id: impl Into<String>, bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            id: Some(id.into()),
            bytes: bytes.into(),
        }
    }

    /// Creates an unnamed verification key holding a 32-byte RFC 8032 Ed25519 public key.
    pub fn ed25519(public_key: [u8; 32]) -> Self {
        Self {
            id: None,
            bytes: public_key.to_vec(),
        }
    }

    /// Returns the optional stable key identifier for this entry.
    pub fn id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    /// Returns the raw or algorithm-encoded public key bytes.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

/// Sidecar active/revoked public-key set resolved by [`crate::trust::TrustPolicy`] and
/// `UpdateEngine` *before* invoking [`SignatureVerifier::verify`].
///
/// Kept outside [`crate::trust::TrustPolicy`] to preserve exhaustive struct literals and JSON wire
/// compatibility. When no [`SigningKeySet`] is attached, [`crate::trust::TrustPolicy`] resolves
/// its `ed25519_public_keys` slice directly as the active key set.
///
/// # Threshold semantics
/// Threshold semantics strictly follow [`crate::trust::TrustPolicy`]: currently 1-of-N (a single
/// valid signature matching any non-revoked active key in the resolved slice satisfies
/// verification). When a `key_id` is supplied, lookup narrows the resolved slice to the matching
/// non-revoked key entry (or entries). Blank, unknown, or revoked key IDs, revoked key bytes, and
/// empty active sets all fail closed before [`SignatureVerifier::verify`] is called.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SigningKeySet {
    keys: Vec<VerificationKey>,
    revoked_ids: Vec<String>,
    revoked_bytes: Vec<Vec<u8>>,
}

impl SigningKeySet {
    /// Creates an empty key set (fails closed until at least one active key is added).
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a key set containing `keys` with no revocations.
    pub fn from_keys(keys: impl Into<Vec<VerificationKey>>) -> Self {
        Self {
            keys: keys.into(),
            revoked_ids: Vec::new(),
            revoked_bytes: Vec::new(),
        }
    }

    /// Creates a key set from raw 32-byte Ed25519 public keys.
    pub fn from_ed25519_keys(keys: &[[u8; 32]]) -> Self {
        Self::from_keys(
            keys.iter()
                .copied()
                .map(VerificationKey::ed25519)
                .collect::<Vec<_>>(),
        )
    }

    /// Appends a [`VerificationKey`] to the set.
    pub fn with_key(mut self, key: VerificationKey) -> Self {
        self.keys.push(key);
        self
    }

    /// Marks every key carrying `id` as revoked so resolution excludes it before verification.
    pub fn revoke_id(mut self, id: impl Into<String>) -> Self {
        self.revoked_ids.push(id.into());
        self
    }

    /// Marks every key with exact public key `bytes` as revoked (even if registered under another
    /// key ID or without a key ID).
    pub fn revoke_key_bytes(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.revoked_bytes.push(bytes.into());
        self
    }

    /// Returns all configured keys (including entries that revocation rules filter out).
    pub fn keys(&self) -> &[VerificationKey] {
        &self.keys
    }

    /// Returns `true` if `key` matches any revoked key ID or revoked public key bytes.
    pub fn is_revoked(&self, key: &VerificationKey) -> bool {
        key.id
            .as_deref()
            .is_some_and(|id| self.revoked_ids.iter().any(|r| r == id))
            || self
                .revoked_bytes
                .iter()
                .any(|r| r.as_slice() == key.bytes.as_slice())
    }

    /// Performs key-ID lookup and revocation filtering, returning a non-empty list of active keys
    /// eligible to verify a signature.
    ///
    /// - When `key_id` is `Some(raw)`, trims whitespace, rejects blank, revoked, or unknown IDs,
    ///   and returns only the matching non-revoked entry (or entries).
    /// - When `key_id` is `None`, returns every non-revoked key in the set.
    /// - Always fails closed when the resulting active set is empty.
    pub fn resolve(&self, key_id: Option<&str>) -> Result<Vec<VerificationKey>, UpdateError> {
        if let Some(raw_id) = key_id {
            let id = raw_id.trim();
            if id.is_empty() {
                return Err(UpdateError::verification(
                    "signing key ID must not be empty",
                ));
            }
            if self.revoked_ids.iter().any(|r| r == id) {
                return Err(UpdateError::verification(format!(
                    "signing key '{id}' is revoked"
                )));
            }
            let matching: Vec<&VerificationKey> = self
                .keys
                .iter()
                .filter(|k| k.id.as_deref() == Some(id))
                .collect();
            if matching.is_empty() {
                return Err(UpdateError::verification(format!(
                    "unknown signing key ID '{id}'"
                )));
            }
            let active: Vec<VerificationKey> = matching
                .into_iter()
                .filter(|k| !self.is_revoked(k))
                .cloned()
                .collect();
            if active.is_empty() {
                return Err(UpdateError::verification(format!(
                    "signing key '{id}' is revoked"
                )));
            }
            return Ok(active);
        }
        let active: Vec<VerificationKey> = self
            .keys
            .iter()
            .filter(|k| !self.is_revoked(k))
            .cloned()
            .collect();
        if active.is_empty() {
            return Err(UpdateError::verification(
                "no active non-revoked signing keys configured",
            ));
        }
        Ok(active)
    }
}

/// Pluggable cryptographic verifier for canonical `rune-update-v1` manifest signing tuples.
///
/// Implementations receive:
/// - `allowed_keys`: the already-resolved, non-revoked active key set produced by
///   [`crate::trust::TrustPolicy`] (or [`SigningKeySet`]) after key-ID lookup and revocation
///   filtering.
/// - `message`: the exact canonical NUL-delimited byte slice produced by
///   [`crate::trust::target_signing_message`] or [`crate::trust::patch_signing_message`].
/// - `signature`: the trimmed, non-empty opaque `signature` string from the feed manifest.
///
/// # Security contract
/// - **Engine-enforced policy:** [`crate::trust::TrustPolicy`] and `UpdateEngine` enforce
///   `signature_mode`, key-ID lookup, revocation filtering, canonical tuple construction, and
///   post-verification monotonic `sequence` anti-rollback / anti-equivocation checks. Verifiers
///   must validate strictly against `allowed_keys` and must not fall back to keys excluded by the
///   engine.
/// - **Threshold semantics:** threshold semantics follow [`crate::trust::TrustPolicy`] (currently
///   1-of-N: accept if `signature` validates under at least one key in `allowed_keys`, and reject
///   otherwise). When `key_id` lookup runs, `allowed_keys` contains only the matching non-revoked
///   key(s).
/// - **Fail closed:** return `Err` when `allowed_keys` is empty, for any invalid, malformed,
///   truncated, or unsupported signature, or on any underlying backend error.
pub trait SignatureVerifier: Send + Sync {
    /// Verifies `signature` over the canonical `message` tuple bytes against `allowed_keys`.
    fn verify(
        &self,
        allowed_keys: &[VerificationKey],
        message: &[u8],
        signature: &str,
    ) -> Result<(), UpdateError>;
}

/// Default [`SignatureVerifier`] backed by [`crate::trust::verify_signature_strict`].
///
/// Verifies strictly against the 32-byte Ed25519 keys present in the `allowed_keys` slice resolved
/// by [`crate::trust::TrustPolicy`] (or passed by a direct caller).
///
/// RFC 8032 Ed25519's internal SHA-512 hash is intrinsic to `Ed25519Verifier` itself and is
/// **not** routed through [`DigestProvider`]. Applications requiring OS or FIPS-validated
/// cryptography for manifest signature verification must replace [`SignatureVerifier`] with their
/// own OS/FIPS verifier (for example, Windows CNG, Apple Security/CryptoKit, or an OpenSSL FIPS
/// provider).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ed25519Verifier;

impl SignatureVerifier for Ed25519Verifier {
    fn verify(
        &self,
        allowed_keys: &[VerificationKey],
        message: &[u8],
        signature: &str,
    ) -> Result<(), UpdateError> {
        let mut ed_keys = Vec::with_capacity(allowed_keys.len());
        for key in allowed_keys {
            if let Ok(arr) = <[u8; 32]>::try_from(key.bytes()) {
                ed_keys.push(arr);
            }
        }
        if ed_keys.is_empty() {
            return Err(UpdateError::verification(
                "no valid 32-byte Ed25519 public keys in allowed key set",
            ));
        }
        crate::trust::verify_signature_strict(&ed_keys, message, signature)
    }
}

/// Streaming cryptographic digest state created by [`DigestProvider`].
pub trait DigestHasher: Send {
    /// Feeds `data` into the running digest.
    ///
    /// Backends whose underlying update call can fail should latch the error internally and return
    /// it from [`Self::finalize`] so callers fail closed before accepting the payload.
    fn update(&mut self, data: &[u8]);

    /// Finalizes the running digest and returns the resulting [`Checksum`].
    fn finalize(self: Box<Self>) -> Result<Checksum, UpdateError>;
}

/// Pluggable SHA-256 and SHA-512 provider used for payload downloads, artifact and bundle
/// hashing, delta patching, `--apply-update` supervisor integrity checks, manifest-packaging
/// helpers (`packaging::manifest::sha256_checksum_with_digest` / `sha256_reader_with_digest`), and
/// `UpdateEngine` rollout-bucket derivation (with FNV-1a fallback if unavailable).
///
/// Defaults to [`ShaDigestProvider`], which uses `rune-sha` when `feature = "sha"` is enabled on
/// desktop targets (implied by `runtime`, `in-app`, and `delta`) and fails closed with
/// [`UpdateErrorKind::Unsupported`] otherwise.
///
/// Note that RFC 8032 Ed25519's internal SHA-512 hash is intrinsic to [`Ed25519Verifier`] itself
/// and is **not** routed through `DigestProvider` (replace [`SignatureVerifier`] for OS/FIPS
/// manifest signature verification). The standalone `win-install` self-extracting setup-overlay
/// feature does not depend on `runtime` and is likewise outside this hook.
pub trait DigestProvider: Send + Sync {
    /// Creates a fresh streaming SHA-256 hasher.
    fn sha256(&self) -> Result<Box<dyn DigestHasher>, UpdateError>;

    /// Creates a fresh streaming SHA-512 hasher.
    fn sha512(&self) -> Result<Box<dyn DigestHasher>, UpdateError>;
}

#[cfg(all(
    feature = "sha",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
struct BuiltinSha256(rune_sha::Sha256);

#[cfg(all(
    feature = "sha",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
impl DigestHasher for BuiltinSha256 {
    fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    fn finalize(self: Box<Self>) -> Result<Checksum, UpdateError> {
        Ok(Checksum::Sha256(self.0.finalize()))
    }
}

#[cfg(all(
    feature = "sha",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
struct BuiltinSha512(rune_sha::Sha512);

#[cfg(all(
    feature = "sha",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
impl DigestHasher for BuiltinSha512 {
    fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    fn finalize(self: Box<Self>) -> Result<Checksum, UpdateError> {
        Ok(Checksum::Sha512(self.0.finalize()))
    }
}

/// Default [`DigestProvider`] backed by `rune-sha` (`feature = "sha"` on desktop targets, implied
/// by `runtime`, `in-app`, and `delta`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShaDigestProvider;

impl DigestProvider for ShaDigestProvider {
    fn sha256(&self) -> Result<Box<dyn DigestHasher>, UpdateError> {
        #[cfg(all(
            feature = "sha",
            not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
        ))]
        {
            Ok(Box::new(BuiltinSha256(rune_sha::Sha256::new())))
        }
        #[cfg(not(all(
            feature = "sha",
            not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
        )))]
        {
            Err(UpdateError::unsupported(
                "streaming SHA-256 verification is unavailable on this build/target (supply a custom DigestProvider or enable `sha` on desktop)",
            ))
        }
    }

    fn sha512(&self) -> Result<Box<dyn DigestHasher>, UpdateError> {
        #[cfg(all(
            feature = "sha",
            not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
        ))]
        {
            Ok(Box::new(BuiltinSha512(rune_sha::Sha512::new())))
        }
        #[cfg(not(all(
            feature = "sha",
            not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
        )))]
        {
            Err(UpdateError::unsupported(
                "streaming SHA-512 verification is unavailable on this build/target (supply a custom DigestProvider or enable `sha` on desktop)",
            ))
        }
    }
}

/// Returns a shared handle to the default [`ShaDigestProvider`].
pub fn default_digest_provider() -> Arc<dyn DigestProvider> {
    static DEFAULT: OnceLock<Arc<dyn DigestProvider>> = OnceLock::new();
    DEFAULT
        .get_or_init(|| Arc::new(ShaDigestProvider) as Arc<dyn DigestProvider>)
        .clone()
}

pub(crate) fn for_checksum(
    provider: &dyn DigestProvider,
    expected: &Checksum,
) -> Result<Box<dyn DigestHasher>, UpdateError> {
    match expected {
        Checksum::Sha256(_) => provider.sha256(),
        Checksum::Sha512(_) => provider.sha512(),
    }
}

pub(crate) fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub(crate) fn digest_err_to_io(err: UpdateError) -> io::Error {
    let kind = match err.kind() {
        UpdateErrorKind::Unsupported(_) => io::ErrorKind::Unsupported,
        UpdateErrorKind::Verification(_) | UpdateErrorKind::Format(_) => io::ErrorKind::InvalidData,
        UpdateErrorKind::Cancelled(_) => io::ErrorKind::ConnectionAborted,
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, err.to_string())
}

#[cfg(any(
    all(
        feature = "delta",
        not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
    ),
    all(
        feature = "manifest-sign",
        not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
    ),
    all(any(target_os = "linux", windows), feature = "in-app")
))]
pub(crate) fn finish_sha256(hasher: Box<dyn DigestHasher>) -> Result<[u8; 32], UpdateError> {
    match hasher.finalize()? {
        Checksum::Sha256(bytes) => Ok(bytes),
        other => Err(UpdateError::verification(format!(
            "digest provider returned {} for a sha256 hasher",
            other.algorithm()
        ))),
    }
}

#[cfg(any(
    all(
        feature = "delta",
        not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
    ),
    all(any(target_os = "linux", windows), feature = "in-app")
))]
pub(crate) fn hash_reader_sha256(
    reader: &mut dyn io::Read,
    digest: &dyn DigestProvider,
    buf: &mut [u8],
) -> io::Result<(u64, [u8; 32])> {
    let mut hasher = digest.sha256().map_err(digest_err_to_io)?;
    let mut total = 0u64;
    loop {
        let n = match reader.read(buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        hasher.update(&buf[..n]);
        total = total
            .checked_add(n as u64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "input size overflow"))?;
    }
    let sum = finish_sha256(hasher).map_err(digest_err_to_io)?;
    Ok((total, sum))
}
