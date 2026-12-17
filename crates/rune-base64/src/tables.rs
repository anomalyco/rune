//! Compile-time RFC 4648 base64 encoding and decoding lookup tables.

/// RFC 4648 §3.2 padding byte (`=`).
pub(crate) const PAD: u8 = b'=';

/// Sentinel entry in a 256-byte decode lookup table for bytes outside the alphabet.
pub(crate) const INVALID: u8 = 0xFF;

/// RFC 4648 §4 standard base64 alphabet (`+` and `/`).
pub(crate) const STANDARD_ENCODE: [u8; 64] =
    *b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// RFC 4648 §5 URL- and filename-safe base64 alphabet (`-` and `_`).
pub(crate) const URL_SAFE_ENCODE: [u8; 64] =
    *b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// 256-byte decode lookup table for [`STANDARD_ENCODE`].
pub(crate) const STANDARD_DECODE: [u8; 256] = build_decode_table(&STANDARD_ENCODE);

/// 256-byte decode lookup table for [`URL_SAFE_ENCODE`].
pub(crate) const URL_SAFE_DECODE: [u8; 256] = build_decode_table(&URL_SAFE_ENCODE);

const fn build_decode_table(alphabet: &[u8; 64]) -> [u8; 256] {
    let mut table = [INVALID; 256];
    let mut i = 0;
    while i < 64 {
        table[alphabet[i] as usize] = i as u8;
        i += 1;
    }
    table
}
