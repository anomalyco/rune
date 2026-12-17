//! Zero-dependency, `#![no_std]` + `alloc`, `#![forbid(unsafe_code)]` RFC 4648
//! base64 encoder and decoder.
//!
//! # Engines
//!
//! - [`STANDARD`] — RFC 4648 §4 alphabet (`+`, `/`) with required canonical `=` padding.
//! - [`STANDARD_NO_PAD`] — RFC 4648 §4 alphabet (`+`, `/`) rejecting any `=` padding.
//! - [`URL_SAFE`] — RFC 4648 §5 alphabet (`-`, `_`) with required canonical `=` padding.
//! - [`URL_SAFE_NO_PAD`] — RFC 4648 §5 alphabet (`-`, `_`) rejecting any `=` padding.
//!
//! Decoding strictly follows RFC 4648 §3.5: non-zero trailing padding bits are
//! rejected with [`DecodeError::InvalidLastSymbol`], whitespace is never ignored,
//! padding rules are enforced strictly per engine, lengths use checked arithmetic,
//! and heap allocations reserve via `try_reserve_exact`.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod error;
mod tables;

pub use error::DecodeError;
pub use error::EncodeSliceError;

use alloc::string::String;
use alloc::vec::Vec;

use tables::{INVALID, PAD, STANDARD_DECODE, STANDARD_ENCODE, URL_SAFE_DECODE, URL_SAFE_ENCODE};

/// Stack chunk input size for [`Engine::encode_string`] (multiple of 3 bytes).
const ENCODE_STACK_IN: usize = 768;

/// Stack chunk output size for [`Engine::encode_string`] (`ENCODE_STACK_IN / 3 * 4`).
const ENCODE_STACK_OUT: usize = 1024;

/// RFC 4648 §4 standard alphabet (`+` and `/`) with required canonical `=` padding.
pub const STANDARD: Engine = Engine {
    encode_table: &STANDARD_ENCODE,
    decode_table: &STANDARD_DECODE,
    pad: true,
};

/// RFC 4648 §4 standard alphabet (`+` and `/`) without padding (rejects `=`).
pub const STANDARD_NO_PAD: Engine = Engine {
    encode_table: &STANDARD_ENCODE,
    decode_table: &STANDARD_DECODE,
    pad: false,
};

/// RFC 4648 §5 URL- and filename-safe alphabet (`-` and `_`) with required canonical `=` padding.
pub const URL_SAFE: Engine = Engine {
    encode_table: &URL_SAFE_ENCODE,
    decode_table: &URL_SAFE_DECODE,
    pad: true,
};

/// RFC 4648 §5 URL- and filename-safe alphabet (`-` and `_`) without padding (rejects `=`).
pub const URL_SAFE_NO_PAD: Engine = Engine {
    encode_table: &URL_SAFE_ENCODE,
    decode_table: &URL_SAFE_DECODE,
    pad: false,
};

/// Configured RFC 4648 base64 encoder and decoder.
///
/// Use one of the prebuilt constants: [`STANDARD`], [`STANDARD_NO_PAD`],
/// [`URL_SAFE`], or [`URL_SAFE_NO_PAD`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Engine {
    encode_table: &'static [u8; 64],
    decode_table: &'static [u8; 256],
    pad: bool,
}

impl Engine {
    /// Returns the exact encoded byte length for `bytes_len` raw bytes under this engine,
    /// or `None` if the encoded length would overflow `usize`.
    #[must_use]
    #[inline]
    pub const fn encoded_len(&self, bytes_len: usize) -> Option<usize> {
        encoded_len(bytes_len, self.pad)
    }

    /// Returns a tight, overflow-free upper bound on the decoded byte length for an
    /// encoded input of `encoded_len` bytes.
    #[must_use]
    #[inline]
    pub const fn decoded_len_estimate(&self, encoded_len: usize) -> usize {
        decoded_len_estimate(encoded_len)
    }

    /// Encodes `input` into a newly allocated ASCII base64 [`String`].
    ///
    /// # Panics
    ///
    /// Panics if the encoded length exceeds `usize::MAX` or if output allocation fails.
    #[must_use]
    #[inline]
    pub fn encode<T: AsRef<[u8]>>(&self, input: T) -> String {
        encode_inner(input.as_ref(), self.encode_table, self.pad)
    }

    /// Appends the ASCII base64 encoding of `input` onto `output`.
    ///
    /// # Panics
    ///
    /// Panics if the encoded length exceeds `usize::MAX` or if output reservation fails.
    #[inline]
    pub fn encode_string<T: AsRef<[u8]>>(&self, input: T, output: &mut String) {
        encode_string_inner(input.as_ref(), output, self.encode_table, self.pad);
    }

    /// Encodes `input` into `output`, returning the number of ASCII bytes written.
    ///
    /// Bytes in `output` beyond the returned count are untouched.
    ///
    /// # Errors
    ///
    /// Returns [`EncodeSliceError::OutputSliceTooSmall`] if `output` is shorter than the
    /// encoded length or if the encoded length overflows `usize`.
    #[inline]
    pub fn encode_slice<T: AsRef<[u8]>>(
        &self,
        input: T,
        output: &mut [u8],
    ) -> Result<usize, EncodeSliceError> {
        encode_slice_inner(input.as_ref(), output, self.encode_table, self.pad)
    }

    /// Decodes `input` into a newly allocated [`Vec<u8>`].
    ///
    /// # Errors
    ///
    /// Returns a [`DecodeError`] if `input` is malformed, violates padding rules, contains
    /// non-zero trailing padding bits, or if output allocation fails.
    #[inline]
    pub fn decode<T: AsRef<[u8]>>(&self, input: T) -> Result<Vec<u8>, DecodeError> {
        decode_inner(input.as_ref(), self.decode_table, self.pad)
    }

    /// Appends the decoded bytes of `input` onto `buffer`.
    ///
    /// On error, `buffer` is truncated back to its original length before returning.
    ///
    /// # Errors
    ///
    /// Returns a [`DecodeError`] if `input` is malformed, violates padding rules, contains
    /// non-zero trailing padding bits, or if reserving capacity fails.
    #[inline]
    pub fn decode_vec<T: AsRef<[u8]>>(
        &self,
        input: T,
        buffer: &mut Vec<u8>,
    ) -> Result<(), DecodeError> {
        decode_vec_inner(input.as_ref(), buffer, self.decode_table, self.pad)
    }

    /// Decodes `input` into `output`, returning the number of decoded bytes written.
    ///
    /// On success, bytes in `output` beyond the returned count are untouched. On error,
    /// the contents of `output` are unspecified.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError::OutputSliceTooSmall`] if `output` cannot hold the decoded
    /// bytes, or another [`DecodeError`] variant if `input` is invalid.
    #[inline]
    pub fn decode_slice<T: AsRef<[u8]>>(
        &self,
        input: T,
        output: &mut [u8],
    ) -> Result<usize, DecodeError> {
        decode_slice_inner(input.as_ref(), output, self.decode_table, self.pad)
    }
}

/// Returns the exact encoded byte length for `bytes_len` raw bytes, with or without `=`
/// padding, or `None` if the encoded length would overflow `usize`.
#[must_use]
pub const fn encoded_len(bytes_len: usize, padding: bool) -> Option<usize> {
    let complete_chunks = bytes_len / 3;
    let rem = bytes_len % 3;
    let Some(base) = complete_chunks.checked_mul(4) else {
        return None;
    };
    let tail = if rem == 0 {
        0
    } else if padding {
        4
    } else {
        rem + 1
    };
    base.checked_add(tail)
}

/// Returns a tight, overflow-free upper bound on the decoded byte length for an
/// encoded base64 input of `encoded_len` bytes.
#[must_use]
pub const fn decoded_len_estimate(encoded_len: usize) -> usize {
    let full_quads = encoded_len / 4;
    let tail = match encoded_len % 4 {
        0 => 0,
        1 | 2 => 1,
        _ => 2,
    };
    full_quads * 3 + tail
}

fn encode_inner(input: &[u8], table: &[u8; 64], pad: bool) -> String {
    let out_len =
        encoded_len(input.len(), pad).expect("base64 encoded length exceeds usize::MAX");
    let mut buf = Vec::new();
    buf.try_reserve_exact(out_len)
        .expect("base64 encode output allocation failed");
    buf.resize(out_len, 0);
    encode_exact(input, &mut buf, table, pad);
    String::from_utf8(buf).expect("base64 output is valid ASCII")
}

fn encode_string_inner(input: &[u8], output: &mut String, table: &[u8; 64], pad: bool) {
    let out_len =
        encoded_len(input.len(), pad).expect("base64 encoded length exceeds usize::MAX");
    output
        .try_reserve_exact(out_len)
        .expect("base64 encode output allocation failed");
    let mut scratch = [0u8; ENCODE_STACK_OUT];
    let chunks = input.chunks_exact(ENCODE_STACK_IN);
    let rem = chunks.remainder();
    for chunk in chunks {
        encode_exact(chunk, &mut scratch, table, false);
        let text = core::str::from_utf8(&scratch).expect("base64 output is valid ASCII");
        output.push_str(text);
    }
    if !rem.is_empty() {
        let Some(rem_out_len) = encoded_len(rem.len(), pad) else {
            unreachable!("remainder is strictly smaller than ENCODE_STACK_IN");
        };
        let dst = &mut scratch[..rem_out_len];
        encode_exact(rem, dst, table, pad);
        let text = core::str::from_utf8(dst).expect("base64 output is valid ASCII");
        output.push_str(text);
    }
}

fn encode_slice_inner(
    input: &[u8],
    output: &mut [u8],
    table: &[u8; 64],
    pad: bool,
) -> Result<usize, EncodeSliceError> {
    let Some(out_len) = encoded_len(input.len(), pad) else {
        return Err(error::encode_too_small());
    };
    let Some(dst) = output.get_mut(..out_len) else {
        return Err(error::encode_too_small());
    };
    encode_exact(input, dst, table, pad);
    Ok(out_len)
}

fn encode_exact(input: &[u8], dst: &mut [u8], table: &[u8; 64], pad: bool) {
    let in_chunks = input.chunks_exact(3);
    let rem = in_chunks.remainder();
    let full_out_len = (input.len() / 3) * 4;
    let (dst_full, dst_rem) = dst.split_at_mut(full_out_len);

    for (src, out) in in_chunks.zip(dst_full.chunks_exact_mut(4)) {
        let b0 = src[0];
        let b1 = src[1];
        let b2 = src[2];
        out[0] = table[usize::from(b0 >> 2)];
        out[1] = table[usize::from(((b0 & 0x03) << 4) | (b1 >> 4))];
        out[2] = table[usize::from(((b1 & 0x0F) << 2) | (b2 >> 6))];
        out[3] = table[usize::from(b2 & 0x3F)];
    }

    match rem {
        [] => {}
        [b0] => {
            let b0 = *b0;
            dst_rem[0] = table[usize::from(b0 >> 2)];
            dst_rem[1] = table[usize::from((b0 & 0x03) << 4)];
            if pad {
                dst_rem[2] = PAD;
                dst_rem[3] = PAD;
            }
        }
        [b0, b1] => {
            let b0 = *b0;
            let b1 = *b1;
            dst_rem[0] = table[usize::from(b0 >> 2)];
            dst_rem[1] = table[usize::from(((b0 & 0x03) << 4) | (b1 >> 4))];
            dst_rem[2] = table[usize::from((b1 & 0x0F) << 2)];
            if pad {
                dst_rem[3] = PAD;
            }
        }
        _ => unreachable!("chunks_exact(3) remainder is at most 2 bytes"),
    }
}

fn decode_inner(input: &[u8], table: &[u8; 256], pad: bool) -> Result<Vec<u8>, DecodeError> {
    let (data_len, decoded_len) = inspect_layout(input, pad)?;
    let mut out = Vec::new();
    out.try_reserve_exact(decoded_len)
        .map_err(|_| error::out_of_memory())?;
    out.resize(decoded_len, 0);
    decode_with_layout(&input[..data_len], &mut out, table)?;
    Ok(out)
}

fn decode_vec_inner(
    input: &[u8],
    buffer: &mut Vec<u8>,
    table: &[u8; 256],
    pad: bool,
) -> Result<(), DecodeError> {
    let (data_len, decoded_len) = inspect_layout(input, pad)?;
    let start = buffer.len();
    let new_len = start
        .checked_add(decoded_len)
        .ok_or_else(error::out_of_memory)?;
    buffer
        .try_reserve_exact(decoded_len)
        .map_err(|_| error::out_of_memory())?;
    buffer.resize(new_len, 0);
    if let Err(err) = decode_with_layout(&input[..data_len], &mut buffer[start..], table) {
        buffer.truncate(start);
        return Err(err);
    }
    Ok(())
}

fn decode_slice_inner(
    input: &[u8],
    output: &mut [u8],
    table: &[u8; 256],
    pad: bool,
) -> Result<usize, DecodeError> {
    let (data_len, decoded_len) = inspect_layout(input, pad)?;
    let Some(dst) = output.get_mut(..decoded_len) else {
        return Err(error::output_too_small());
    };
    decode_with_layout(&input[..data_len], dst, table)?;
    Ok(decoded_len)
}

/// Validates input length and trailing padding in `O(1)`, returning
/// `(data_len_without_trailing_pad, exact_decoded_len)`.
fn inspect_layout(input: &[u8], pad: bool) -> Result<(usize, usize), DecodeError> {
    let len = input.len();
    if len == 0 {
        return Ok((0, 0));
    }
    if pad {
        let rem = len % 4;
        if rem != 0 {
            if rem == 1 && input[len - 1] != PAD {
                return Err(error::invalid_length(len));
            }
            return Err(error::invalid_padding());
        }
        let pad_count = if input[len - 1] == PAD {
            if input[len - 2] == PAD { 2 } else { 1 }
        } else {
            0
        };
        let data_len = len - pad_count;
        let decoded_len = (len / 4) * 3 - pad_count;
        Ok((data_len, decoded_len))
    } else {
        if input[len - 1] == PAD {
            return Err(error::invalid_padding());
        }
        let extra = match len % 4 {
            0 => 0,
            1 => return Err(error::invalid_length(len)),
            2 => 1,
            _ => 2,
        };
        let decoded_len = (len / 4) * 3 + extra;
        Ok((len, decoded_len))
    }
}

fn decode_with_layout(data: &[u8], dst: &mut [u8], table: &[u8; 256]) -> Result<(), DecodeError> {
    let in_chunks = data.chunks_exact(4);
    let rem = in_chunks.remainder();
    let full_out_len = (data.len() / 4) * 3;
    let (dst_full, dst_rem) = dst.split_at_mut(full_out_len);

    for (chunk_idx, (src, out)) in in_chunks.zip(dst_full.chunks_exact_mut(3)).enumerate() {
        let v0 = table[usize::from(src[0])];
        let v1 = table[usize::from(src[1])];
        let v2 = table[usize::from(src[2])];
        let v3 = table[usize::from(src[3])];
        if (v0 | v1 | v2 | v3) == INVALID {
            return Err(find_invalid_byte(src, table, chunk_idx * 4));
        }
        out[0] = (v0 << 2) | (v1 >> 4);
        out[1] = (v1 << 4) | (v2 >> 2);
        out[2] = (v2 << 6) | v3;
    }

    let tail_offset = data.len() - rem.len();
    match rem {
        [] => {}
        [b0, b1] => {
            let v0 = table[usize::from(*b0)];
            if v0 == INVALID {
                return Err(error::invalid_byte(tail_offset, *b0));
            }
            let v1 = table[usize::from(*b1)];
            if v1 == INVALID {
                return Err(error::invalid_byte(tail_offset + 1, *b1));
            }
            if (v1 & 0x0F) != 0 {
                return Err(error::invalid_last_symbol(tail_offset + 1, *b1));
            }
            dst_rem[0] = (v0 << 2) | (v1 >> 4);
        }
        [b0, b1, b2] => {
            let v0 = table[usize::from(*b0)];
            if v0 == INVALID {
                return Err(error::invalid_byte(tail_offset, *b0));
            }
            let v1 = table[usize::from(*b1)];
            if v1 == INVALID {
                return Err(error::invalid_byte(tail_offset + 1, *b1));
            }
            let v2 = table[usize::from(*b2)];
            if v2 == INVALID {
                return Err(error::invalid_byte(tail_offset + 2, *b2));
            }
            if (v2 & 0x03) != 0 {
                return Err(error::invalid_last_symbol(tail_offset + 2, *b2));
            }
            dst_rem[0] = (v0 << 2) | (v1 >> 4);
            dst_rem[1] = (v1 << 4) | (v2 >> 2);
        }
        _ => unreachable!("inspect_layout rejects 1-byte base64 remainders"),
    }

    Ok(())
}

#[cold]
#[inline(never)]
fn find_invalid_byte(chunk: &[u8], table: &[u8; 256], base_offset: usize) -> DecodeError {
    for (i, &byte) in chunk.iter().enumerate() {
        if table[usize::from(byte)] == INVALID {
            return DecodeError::InvalidByte(base_offset + i, byte);
        }
    }
    unreachable!("find_invalid_byte called on valid base64 chunk")
}
