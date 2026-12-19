//! Pluggable manifest signature verification and streaming digest traits.
//!
//! Host applications that must run inside OS or FIPS-validated cryptographic boundaries can
//! disable the default `ed25519` and `sha` Cargo features and supply custom [`SignatureVerifier`]
//! and [`DigestProvider`] implementations on `UpdateEngine`, the platform builders
//! (`WindowsPlatform::with_engine`, `MacPlatform::with_engine`, `Linux::with_engine`), and
//! `ApplyHostConfig` (for `--apply-update` supervisor parity), without altering manifest schemas
//! or [`crate::trust::TrustPolicy`].

#![forbid(unsafe_code)]

use std::io;
use std::sync::{Arc, OnceLock};

use crate::model::{Checksum, UpdateError, UpdateErrorKind};

/// Pluggable cryptographic verifier for canonical `rune-update-v1` manifest signing tuples.
///
/// Implementations receive the exact canonical NUL-delimited byte slice produced by
/// [`crate::trust::target_signing_message`] or [`crate::trust::patch_signing_message`] together
/// with the trimmed, non-empty opaque `signature` string from the feed manifest.
///
/// # Security contract
/// - **Fail closed:** return `Err` for any invalid, malformed, truncated, or unsupported signature
///   (and when no trusted keys are configured).
/// - **Key ownership:** a custom verifier owns its public keys and any key-ID lookup, rotation, or
///   revocation state. When a custom verifier is installed, [`crate::trust::TrustPolicy`]'s
///   `ed25519_public_keys` slice is not consulted; however, `signature_mode`, canonical tuple
///   construction, and monotonic `sequence` anti-rollback / anti-equivocation checks remain
///   enforced unchanged.
pub trait SignatureVerifier: Send + Sync {
    /// Verifies `signature` over the canonical `message` tuple bytes.
    fn verify(&self, message: &[u8], signature: &str) -> Result<(), UpdateError>;
}

/// Default [`SignatureVerifier`] backed by [`crate::trust::verify_signature_strict`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ed25519Verifier {
    public_keys: Vec<[u8; 32]>,
}

impl Ed25519Verifier {
    /// Creates a verifier accepting signatures from any of `public_keys` (an empty list fails closed).
    pub fn new(public_keys: impl Into<Vec<[u8; 32]>>) -> Self {
        Self {
            public_keys: public_keys.into(),
        }
    }

    /// Returns the trusted 32-byte Ed25519 public keys held by this verifier.
    pub fn public_keys(&self) -> &[[u8; 32]] {
        &self.public_keys
    }
}

impl SignatureVerifier for Ed25519Verifier {
    fn verify(&self, message: &[u8], signature: &str) -> Result<(), UpdateError> {
        crate::trust::verify_signature_strict(&self.public_keys, message, signature)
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

/// Pluggable SHA-256 and SHA-512 provider used for payload downloads, delta patching, and
/// `--apply-update` supervisor integrity checks.
///
/// Defaults to [`ShaDigestProvider`], which uses `rune-sha` when `feature = "sha"` is enabled on
/// desktop targets and fails closed with [`UpdateErrorKind::Unsupported`] otherwise.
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

/// Default [`DigestProvider`] backed by `rune-sha` (`feature = "sha"` on desktop targets).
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
                "streaming digest verification is unavailable on this build/target",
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
                "streaming digest verification is unavailable on this build/target",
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
