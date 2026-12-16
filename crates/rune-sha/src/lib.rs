//! Zero-dependency, `#![no_std]`, `#![forbid(unsafe_code)]` SHA-2 cryptographic primitives.
//!
//! # Provided primitives
//!
//! - **FIPS 180-4 SHA-256** ([`Sha256`], [`sha256`]): incremental and one-shot 256-bit hashing
//!   with a 64-byte block size and `u64` bit-length counter.
//! - **FIPS 180-4 SHA-512** ([`Sha512`], [`sha512`]): incremental and one-shot 512-bit hashing
//!   with a 128-byte block size and `u128` bit-length counter.
//! - **RFC 2104 HMAC** ([`HmacSha256`], [`HmacSha512`], [`hmac_sha256`], [`hmac_sha512`]): keyed
//!   message authentication codes with streaming `update`, cloning for keyed reuse, and
//!   constant-time `verify`.
//! - **RFC 5869 HKDF** ([`hkdf_extract`], [`hkdf_expand`], [`hkdf_extract_sha512`],
//!   [`hkdf_expand_sha512`]): zero-allocation extract-and-expand key derivation over HMAC-SHA256
//!   and HMAC-SHA512.
//! - **Constant-time comparison & hex helpers** ([`constant_time_eq`], [`hex_lower_32`],
//!   [`hex_lower_64`], [`hex_lower_into`], plus `hex_lower` when the default `alloc` feature is
//!   enabled).
//!
//! Disabling default features (`default-features = false`) drops `alloc` completely for `core`-only
//! targets. All hasher and HMAC `Debug` implementations redact internal state. Retained
//! compression state, buffered blocks, and temporary key blocks receive best-effort zeroing on
//! `reset` and `Drop` via `fill(0)` + `core::hint::black_box` + `compiler_fence` under
//! `#![forbid(unsafe_code)]`.

#![no_std]
#![forbid(unsafe_code)]

#[cfg(feature = "alloc")]
extern crate alloc;

mod ct;
mod hmac;
mod sha256;
mod sha512;

#[cfg(feature = "alloc")]
pub use ct::hex_lower;
pub use ct::{constant_time_eq, hex_lower_32, hex_lower_64, hex_lower_into};
pub use hmac::{
    HKDF_SHA256_MAX_LEN, HKDF_SHA512_MAX_LEN, HkdfInvalidLength, HmacSha256, HmacSha512,
    hkdf_expand, hkdf_expand_sha512, hkdf_extract, hkdf_extract_sha512, hmac_sha256, hmac_sha512,
};
pub use sha256::{Sha256, sha256};
pub use sha512::{Sha512, sha512};
