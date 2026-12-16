//! RFC 9562 version 4 UUID generation, formatting, and strict ASCII-hex parsing.

#![forbid(unsafe_code)]

use core::fmt;
use core::str::FromStr;

use crate::error::{EntropyError, UuidError};
use crate::os::fill_os_random;

/// Byte length of the canonical hyphenated UUID string (`xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`).
pub const HYPHENATED_LEN: usize = 36;

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

const HEX_LUT: [u8; 256] = {
    let mut table = [0xFFu8; 256];
    let mut i = 0usize;
    while i < 10 {
        table[b'0' as usize + i] = i as u8;
        i += 1;
    }
    let mut i = 0usize;
    while i < 6 {
        table[b'a' as usize + i] = (10 + i) as u8;
        table[b'A' as usize + i] = (10 + i) as u8;
        i += 1;
    }
    table
};

/// A 128-bit universally unique identifier stored in big-endian RFC 9562 byte order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(transparent)]
pub struct Uuid(pub [u8; 16]);

impl Uuid {
    /// Returns the all-zero nil UUID (`00000000-0000-0000-0000-000000000000`).
    #[inline]
    pub const fn nil() -> Self {
        Self([0u8; 16])
    }

    /// Returns `true` when all 16 bytes are zero.
    #[inline]
    pub const fn is_nil(&self) -> bool {
        self.as_u128() == 0
    }

    /// Wraps 16 big-endian bytes without modifying version or variant bits.
    #[inline]
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    /// Borrows the underlying 16 big-endian bytes.
    #[inline]
    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    /// Consumes the UUID and returns its 16 big-endian bytes.
    #[inline]
    pub const fn into_bytes(self) -> [u8; 16] {
        self.0
    }

    /// Converts a big-endian `u128` into a `Uuid`.
    #[inline]
    pub const fn from_u128(value: u128) -> Self {
        Self(value.to_be_bytes())
    }

    /// Returns the UUID encoded as a big-endian `u128`.
    #[inline]
    pub const fn as_u128(&self) -> u128 {
        u128::from_be_bytes(self.0)
    }

    /// Returns the 4-bit version nibble stored in the high half of byte 6.
    #[inline]
    pub const fn version_num(&self) -> u8 {
        self.0[6] >> 4
    }

    /// Returns `true` when the top two bits of byte 8 match the RFC 9562 variant (`0b10`).
    #[inline]
    pub const fn is_rfc9562_variant(&self) -> bool {
        (self.0[8] & 0xC0) == 0x80
    }

    /// Generates a random RFC 9562 version 4 UUID using OS cryptographic entropy via
    /// [`fill_os_random`].
    pub fn new_v4() -> Result<Self, EntropyError> {
        let mut bytes = [0u8; 16];
        fill_os_random(&mut bytes)?;
        Ok(Self::from_random_bytes_v4(bytes))
    }

    /// Sets the RFC 9562 version 4 (`0b0100`) and variant (`0b10`) bits on `bytes`, leaving
    /// the remaining 122 bits untouched.
    #[inline]
    pub const fn from_random_bytes_v4(mut bytes: [u8; 16]) -> Self {
        bytes[6] = (bytes[6] & 0x0F) | 0x40;
        bytes[8] = (bytes[8] & 0x3F) | 0x80;
        Self(bytes)
    }

    /// Formats the UUID as lowercase hyphenated ASCII into `buf` and returns it as `&str`.
    ///
    /// Writes exactly 36 ASCII bytes in `8-4-4-4-12` layout without heap allocation.
    pub fn encode_hyphenated<'a>(&self, buf: &'a mut [u8; HYPHENATED_LEN]) -> &'a str {
        let mut out = 0usize;
        let mut i = 0usize;
        while i < 16 {
            if matches!(i, 4 | 6 | 8 | 10) {
                buf[out] = b'-';
                out += 1;
            }
            let byte = self.0[i];
            buf[out] = HEX_LOWER[usize::from(byte >> 4)];
            buf[out + 1] = HEX_LOWER[usize::from(byte & 0x0F)];
            out += 2;
            i += 1;
        }
        core::str::from_utf8(buf).expect("UUID encoding writes only ASCII hex digits and hyphens")
    }

    /// Parses a canonical 36-byte hyphenated ASCII UUID (`8-4-4-4-12`, case-insensitive hex).
    ///
    /// Validates raw UTF-8 bytes without slicing `input`, so multi-byte non-ASCII characters
    /// (including 36-byte strings crossing hyphen offsets) return [`UuidError`] and never panic.
    pub const fn parse_str(input: &str) -> Result<Self, UuidError> {
        let raw = input.as_bytes();
        if raw.len() != HYPHENATED_LEN {
            return Err(UuidError::InvalidLength { found: raw.len() });
        }
        let mut out = [0u8; 16];
        let mut pos = 0usize;
        let mut i = 0usize;
        while i < 16 {
            if matches!(i, 4 | 6 | 8 | 10) {
                if raw[pos] != b'-' {
                    return Err(UuidError::InvalidHyphen { index: pos });
                }
                pos += 1;
            }
            let hi = HEX_LUT[raw[pos] as usize];
            if hi == 0xFF {
                return Err(UuidError::InvalidHexByte { index: pos });
            }
            let lo = HEX_LUT[raw[pos + 1] as usize];
            if lo == 0xFF {
                return Err(UuidError::InvalidHexByte { index: pos + 1 });
            }
            out[i] = (hi << 4) | lo;
            pos += 2;
            i += 1;
        }
        Ok(Self(out))
    }
}

impl From<[u8; 16]> for Uuid {
    #[inline]
    fn from(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }
}

impl From<Uuid> for [u8; 16] {
    #[inline]
    fn from(uuid: Uuid) -> Self {
        uuid.0
    }
}

impl FromStr for Uuid {
    type Err = UuidError;

    #[inline]
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_str(s)
    }
}

impl fmt::Display for Uuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut buf = [0u8; HYPHENATED_LEN];
        f.write_str(self.encode_hyphenated(&mut buf))
    }
}

impl fmt::Debug for Uuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut buf = [0u8; HYPHENATED_LEN];
        f.debug_tuple("Uuid")
            .field(&self.encode_hyphenated(&mut buf))
            .finish()
    }
}
