//! RFC 2104 HMAC (SHA-256 and SHA-512) and RFC 5869 HKDF extract/expand.

#![forbid(unsafe_code)]

use core::error::Error;
use core::fmt;

use crate::ct::{constant_time_eq, wipe_bytes};
use crate::sha256::{Sha256, sha256};
use crate::sha512::{Sha512, sha512};

const IPAD: u8 = 0x36;
const OPAD: u8 = 0x5c;

/// Maximum output length in bytes for HKDF-SHA256 (`255 * 32 = 8160`, RFC 5869 Section 2.3).
pub const HKDF_SHA256_MAX_LEN: usize = 255 * Sha256::DIGEST_LEN;

/// Maximum output length in bytes for HKDF-SHA512 (`255 * 64 = 16320`, RFC 5869 Section 2.3).
pub const HKDF_SHA512_MAX_LEN: usize = 255 * Sha512::DIGEST_LEN;

/// Error returned when an HKDF expansion receives a pseudorandom key shorter than `HashLen`
/// bytes (RFC 5869 Section 2.3) or an output buffer exceeding `255 * HashLen` bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HkdfInvalidLength;

impl fmt::Display for HkdfInvalidLength {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HKDF PRK shorter than hash length or output exceeds 255 * hash length")
    }
}

impl Error for HkdfInvalidLength {}

/// Incremental RFC 2104 HMAC-SHA256.
///
/// Pre-hashes the padded inner and outer key blocks once in [`Self::new`]; clone a freshly keyed
/// instance to authenticate multiple messages without re-keying. Internal [`Sha256`] states redact
/// in [`fmt::Debug`] and wipe themselves on drop.
#[derive(Clone)]
pub struct HmacSha256 {
    inner: Sha256,
    outer: Sha256,
}

impl HmacSha256 {
    /// Block size in bytes (64).
    pub const BLOCK_LEN: usize = Sha256::BLOCK_LEN;

    /// Output tag length in bytes (32).
    pub const DIGEST_LEN: usize = Sha256::DIGEST_LEN;

    /// Creates a new HMAC-SHA256 instance keyed with `key`.
    #[must_use]
    #[inline]
    pub fn new(key: impl AsRef<[u8]>) -> Self {
        Self::from_key_slice(key.as_ref())
    }

    /// Feeds message bytes into the HMAC computation.
    #[inline]
    pub fn update(&mut self, data: impl AsRef<[u8]>) {
        self.inner.update(data);
    }

    /// Feeds message bytes into the HMAC computation and returns it for chaining.
    #[must_use]
    #[inline]
    pub fn chain_update(mut self, data: impl AsRef<[u8]>) -> Self {
        self.inner.update(data);
        self
    }

    /// Consumes the instance and returns the 32-byte HMAC-SHA256 tag.
    #[must_use]
    pub fn finalize(mut self) -> [u8; 32] {
        let mut inner_digest = self.inner.finalize();
        self.outer.update(inner_digest);
        wipe_bytes(&mut inner_digest);
        self.outer.finalize()
    }

    /// Consumes the instance and verifies the computed tag against `expected` in constant time.
    ///
    /// Returns `false` if `expected.len() != 32` or any byte differs.
    #[must_use]
    pub fn verify(self, expected: &[u8]) -> bool {
        let mut tag = self.finalize();
        let ok = constant_time_eq(&tag, expected);
        wipe_bytes(&mut tag);
        ok
    }

    /// Computes the 32-byte HMAC-SHA256 tag of `data` under `key` in one call.
    #[must_use]
    #[inline]
    pub fn mac(key: impl AsRef<[u8]>, data: impl AsRef<[u8]>) -> [u8; 32] {
        hmac_sha256(key.as_ref(), data.as_ref())
    }

    fn from_key_slice(key: &[u8]) -> Self {
        let mut key_block = [0u8; Sha256::BLOCK_LEN];
        if key.len() > Sha256::BLOCK_LEN {
            let mut hashed = sha256(key);
            key_block[..Sha256::DIGEST_LEN].copy_from_slice(&hashed);
            wipe_bytes(&mut hashed);
        } else {
            key_block[..key.len()].copy_from_slice(key);
        }

        let mut pad = [0u8; Sha256::BLOCK_LEN];
        for (dst, &src) in pad.iter_mut().zip(key_block.iter()) {
            *dst = src ^ IPAD;
        }
        let mut inner = Sha256::new();
        inner.update(pad);

        for (dst, &src) in pad.iter_mut().zip(key_block.iter()) {
            *dst = src ^ OPAD;
        }
        let mut outer = Sha256::new();
        outer.update(pad);

        wipe_bytes(&mut key_block);
        wipe_bytes(&mut pad);
        Self { inner, outer }
    }
}

impl fmt::Debug for HmacSha256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HmacSha256").finish_non_exhaustive()
    }
}

/// Incremental RFC 2104 HMAC-SHA512.
///
/// Pre-hashes the padded inner and outer key blocks once in [`Self::new`]; clone a freshly keyed
/// instance to authenticate multiple messages without re-keying. Internal [`Sha512`] states redact
/// in [`fmt::Debug`] and wipe themselves on drop.
#[derive(Clone)]
pub struct HmacSha512 {
    inner: Sha512,
    outer: Sha512,
}

impl HmacSha512 {
    /// Block size in bytes (128).
    pub const BLOCK_LEN: usize = Sha512::BLOCK_LEN;

    /// Output tag length in bytes (64).
    pub const DIGEST_LEN: usize = Sha512::DIGEST_LEN;

    /// Creates a new HMAC-SHA512 instance keyed with `key`.
    #[must_use]
    #[inline]
    pub fn new(key: impl AsRef<[u8]>) -> Self {
        Self::from_key_slice(key.as_ref())
    }

    /// Feeds message bytes into the HMAC computation.
    #[inline]
    pub fn update(&mut self, data: impl AsRef<[u8]>) {
        self.inner.update(data);
    }

    /// Feeds message bytes into the HMAC computation and returns it for chaining.
    #[must_use]
    #[inline]
    pub fn chain_update(mut self, data: impl AsRef<[u8]>) -> Self {
        self.inner.update(data);
        self
    }

    /// Consumes the instance and returns the 64-byte HMAC-SHA512 tag.
    #[must_use]
    pub fn finalize(mut self) -> [u8; 64] {
        let mut inner_digest = self.inner.finalize();
        self.outer.update(inner_digest);
        wipe_bytes(&mut inner_digest);
        self.outer.finalize()
    }

    /// Consumes the instance and verifies the computed tag against `expected` in constant time.
    ///
    /// Returns `false` if `expected.len() != 64` or any byte differs.
    #[must_use]
    pub fn verify(self, expected: &[u8]) -> bool {
        let mut tag = self.finalize();
        let ok = constant_time_eq(&tag, expected);
        wipe_bytes(&mut tag);
        ok
    }

    /// Computes the 64-byte HMAC-SHA512 tag of `data` under `key` in one call.
    #[must_use]
    #[inline]
    pub fn mac(key: impl AsRef<[u8]>, data: impl AsRef<[u8]>) -> [u8; 64] {
        hmac_sha512(key.as_ref(), data.as_ref())
    }

    fn from_key_slice(key: &[u8]) -> Self {
        let mut key_block = [0u8; Sha512::BLOCK_LEN];
        if key.len() > Sha512::BLOCK_LEN {
            let mut hashed = sha512(key);
            key_block[..Sha512::DIGEST_LEN].copy_from_slice(&hashed);
            wipe_bytes(&mut hashed);
        } else {
            key_block[..key.len()].copy_from_slice(key);
        }

        let mut pad = [0u8; Sha512::BLOCK_LEN];
        for (dst, &src) in pad.iter_mut().zip(key_block.iter()) {
            *dst = src ^ IPAD;
        }
        let mut inner = Sha512::new();
        inner.update(pad);

        for (dst, &src) in pad.iter_mut().zip(key_block.iter()) {
            *dst = src ^ OPAD;
        }
        let mut outer = Sha512::new();
        outer.update(pad);

        wipe_bytes(&mut key_block);
        wipe_bytes(&mut pad);
        Self { inner, outer }
    }
}

impl fmt::Debug for HmacSha512 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HmacSha512").finish_non_exhaustive()
    }
}

/// Computes the 32-byte RFC 2104 HMAC-SHA256 tag of `data` under `key`.
#[must_use]
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new(key);
    mac.update(data);
    mac.finalize()
}

/// Computes the 64-byte RFC 2104 HMAC-SHA512 tag of `data` under `key`.
#[must_use]
pub fn hmac_sha512(key: &[u8], data: &[u8]) -> [u8; 64] {
    let mut mac = HmacSha512::new(key);
    mac.update(data);
    mac.finalize()
}

/// RFC 5869 `HKDF-Extract` using HMAC-SHA256.
///
/// An empty `salt` is treated as 32 zero bytes per RFC 5869 Section 2.2.
#[must_use]
pub fn hkdf_extract(salt: &[u8], ikm: &[u8]) -> [u8; 32] {
    let zeros = [0u8; Sha256::DIGEST_LEN];
    let salt = if salt.is_empty() { &zeros[..] } else { salt };
    hmac_sha256(salt, ikm)
}

/// RFC 5869 `HKDF-Expand` using HMAC-SHA256, filling `okm`.
///
/// Returns `Err(HkdfInvalidLength)` if `prk.len() < 32` (RFC 5869 Section 2.3 requires a PRK of at
/// least `HashLen` octets) or `okm.len() > HKDF_SHA256_MAX_LEN` (`8160` bytes).
pub fn hkdf_expand(prk: &[u8], info: &[u8], okm: &mut [u8]) -> Result<(), HkdfInvalidLength> {
    if prk.len() < Sha256::DIGEST_LEN || okm.len() > HKDF_SHA256_MAX_LEN {
        return Err(HkdfInvalidLength);
    }
    if okm.is_empty() {
        return Ok(());
    }
    let base = HmacSha256::new(prk);
    let mut prev = [0u8; Sha256::DIGEST_LEN];
    let mut has_prev = false;
    for (idx, chunk) in okm.chunks_mut(Sha256::DIGEST_LEN).enumerate() {
        let counter = (idx + 1) as u8;
        let mut mac = base.clone();
        if has_prev {
            mac.update(prev);
        }
        mac.update(info);
        mac.update([counter]);
        prev = mac.finalize();
        has_prev = true;
        chunk.copy_from_slice(&prev[..chunk.len()]);
    }
    wipe_bytes(&mut prev);
    Ok(())
}

/// RFC 5869 `HKDF-Extract` using HMAC-SHA512.
///
/// An empty `salt` is treated as 64 zero bytes per RFC 5869 Section 2.2.
#[must_use]
pub fn hkdf_extract_sha512(salt: &[u8], ikm: &[u8]) -> [u8; 64] {
    let zeros = [0u8; Sha512::DIGEST_LEN];
    let salt = if salt.is_empty() { &zeros[..] } else { salt };
    hmac_sha512(salt, ikm)
}

/// RFC 5869 `HKDF-Expand` using HMAC-SHA512, filling `okm`.
///
/// Returns `Err(HkdfInvalidLength)` if `prk.len() < 64` (RFC 5869 Section 2.3 requires a PRK of at
/// least `HashLen` octets) or `okm.len() > HKDF_SHA512_MAX_LEN` (`16320` bytes).
pub fn hkdf_expand_sha512(
    prk: &[u8],
    info: &[u8],
    okm: &mut [u8],
) -> Result<(), HkdfInvalidLength> {
    if prk.len() < Sha512::DIGEST_LEN || okm.len() > HKDF_SHA512_MAX_LEN {
        return Err(HkdfInvalidLength);
    }
    if okm.is_empty() {
        return Ok(());
    }
    let base = HmacSha512::new(prk);
    let mut prev = [0u8; Sha512::DIGEST_LEN];
    let mut has_prev = false;
    for (idx, chunk) in okm.chunks_mut(Sha512::DIGEST_LEN).enumerate() {
        let counter = (idx + 1) as u8;
        let mut mac = base.clone();
        if has_prev {
            mac.update(prev);
        }
        mac.update(info);
        mac.update([counter]);
        prev = mac.finalize();
        has_prev = true;
        chunk.copy_from_slice(&prev[..chunk.len()]);
    }
    wipe_bytes(&mut prev);
    Ok(())
}
