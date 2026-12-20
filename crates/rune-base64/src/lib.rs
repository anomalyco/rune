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

use tables::{
    DECODE_INVALID, DecodeLut, EncodePairLut, PAD, STANDARD_DECODE, STANDARD_ENCODE_PAIRS,
    URL_SAFE_DECODE, URL_SAFE_ENCODE_PAIRS,
};

/// Stack chunk input size for [`Engine::encode`] and [`Engine::encode_string`] (multiple of 6).
const ENCODE_STACK_IN: usize = 192;

/// Stack chunk output size for [`Engine::encode`] and [`Engine::encode_string`]
/// (`ENCODE_STACK_IN / 3 * 4`, 4 cache lines).
const ENCODE_STACK_OUT: usize = 256;

/// Stack chunk input size for decoding (multiple of 8, 4 cache lines).
const DECODE_STACK_IN: usize = 256;

/// Stack chunk output size for [`Engine::decode`] and [`Engine::decode_vec`]
/// (`DECODE_STACK_IN / 4 * 3`, 3 cache lines).
const DECODE_STACK_OUT: usize = 192;

const _: () = {
    assert!(ENCODE_STACK_IN % 6 == 0);
    assert!((ENCODE_STACK_IN / 3) * 4 == ENCODE_STACK_OUT);
    assert!(DECODE_STACK_IN % 8 == 0);
    assert!((DECODE_STACK_IN / 4) * 3 == DECODE_STACK_OUT);
};

/// RFC 4648 §4 standard alphabet (`+` and `/`) with required canonical `=` padding.
pub const STANDARD: Engine = Engine {
    alphabet: Alphabet::Standard,
    pad: true,
};

/// RFC 4648 §4 standard alphabet (`+` and `/`) without padding (rejects `=`).
pub const STANDARD_NO_PAD: Engine = Engine {
    alphabet: Alphabet::Standard,
    pad: false,
};

/// RFC 4648 §5 URL- and filename-safe alphabet (`-` and `_`) with required canonical `=` padding.
pub const URL_SAFE: Engine = Engine {
    alphabet: Alphabet::UrlSafe,
    pad: true,
};

/// RFC 4648 §5 URL- and filename-safe alphabet (`-` and `_`) without padding (rejects `=`).
pub const URL_SAFE_NO_PAD: Engine = Engine {
    alphabet: Alphabet::UrlSafe,
    pad: false,
};

/// Selected RFC 4648 alphabet for an [`Engine`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Alphabet {
    Standard,
    UrlSafe,
}

impl Alphabet {
    #[inline]
    fn encode_pairs(self) -> &'static EncodePairLut {
        match self {
            Self::Standard => &STANDARD_ENCODE_PAIRS,
            Self::UrlSafe => &URL_SAFE_ENCODE_PAIRS,
        }
    }

    #[inline]
    fn decode_lut(self) -> &'static DecodeLut {
        match self {
            Self::Standard => &STANDARD_DECODE,
            Self::UrlSafe => &URL_SAFE_DECODE,
        }
    }
}

/// Configured RFC 4648 base64 encoder and decoder.
///
/// Use one of the prebuilt constants: [`STANDARD`], [`STANDARD_NO_PAD`],
/// [`URL_SAFE`], or [`URL_SAFE_NO_PAD`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Engine {
    alphabet: Alphabet,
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
        encode_inner(input.as_ref(), self.alphabet.encode_pairs(), self.pad)
    }

    /// Appends the ASCII base64 encoding of `input` onto `output`.
    ///
    /// # Panics
    ///
    /// Panics if the encoded length exceeds `usize::MAX` or if output reservation fails.
    #[inline]
    pub fn encode_string<T: AsRef<[u8]>>(&self, input: T, output: &mut String) {
        encode_string_inner(
            input.as_ref(),
            output,
            self.alphabet.encode_pairs(),
            self.pad,
        );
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
        encode_slice_inner(
            input.as_ref(),
            output,
            self.alphabet.encode_pairs(),
            self.pad,
        )
    }

    /// Decodes `input` into a newly allocated [`Vec<u8>`].
    ///
    /// # Errors
    ///
    /// Returns a [`DecodeError`] if `input` is malformed, violates padding rules, contains
    /// non-zero trailing padding bits, or if output allocation fails.
    #[inline]
    pub fn decode<T: AsRef<[u8]>>(&self, input: T) -> Result<Vec<u8>, DecodeError> {
        decode_inner(input.as_ref(), self.alphabet.decode_lut(), self.pad)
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
        decode_vec_inner(
            input.as_ref(),
            buffer,
            self.alphabet.decode_lut(),
            self.pad,
        )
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
        decode_slice_inner(
            input.as_ref(),
            output,
            self.alphabet.decode_lut(),
            self.pad,
        )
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

fn encode_inner(input: &[u8], lut: &EncodePairLut, pad: bool) -> String {
    let mut output = String::new();
    encode_string_inner(input, &mut output, lut, pad);
    output
}

fn encode_string_inner(input: &[u8], output: &mut String, lut: &EncodePairLut, pad: bool) {
    if input.is_empty() {
        return;
    }
    let out_len =
        encoded_len(input.len(), pad).expect("base64 encoded length exceeds usize::MAX");
    output
        .try_reserve_exact(out_len)
        .expect("base64 encode output allocation failed");
    let mut scratch = [0u8; ENCODE_STACK_OUT];
    let (chunks, rem) = input.as_chunks::<ENCODE_STACK_IN>();
    for chunk in chunks {
        encode_sixes(
            chunk.as_chunks::<6>().0,
            scratch.as_chunks_mut::<8>().0,
            &lut.0,
        );
        let text = core::str::from_utf8(&scratch).expect("base64 output is valid ASCII");
        output.push_str(text);
    }
    if !rem.is_empty() {
        if let Some(rem_out_len) = encoded_len(rem.len(), pad) {
            let dst = &mut scratch[..rem_out_len];
            encode_exact(rem, dst, lut, pad);
            let text = core::str::from_utf8(dst).expect("base64 output is valid ASCII");
            output.push_str(text);
        }
    }
}

fn encode_slice_inner(
    input: &[u8],
    output: &mut [u8],
    lut: &EncodePairLut,
    pad: bool,
) -> Result<usize, EncodeSliceError> {
    let Some(out_len) = encoded_len(input.len(), pad) else {
        return Err(error::encode_too_small());
    };
    let Some(dst) = output.get_mut(..out_len) else {
        return Err(error::encode_too_small());
    };
    encode_exact(input, dst, lut, pad);
    Ok(out_len)
}

#[inline]
fn encode_sixes(input: &[[u8; 6]], dst: &mut [[u8; 8]], pairs: &[[u8; 2]; 4096]) {
    for (&[b0, b1, b2, b3, b4, b5], out) in input.iter().zip(dst.iter_mut()) {
        let p0 = pairs[(usize::from(b0) << 4) | usize::from(b1 >> 4)];
        let p1 = pairs[(usize::from(b1 & 0x0F) << 8) | usize::from(b2)];
        let p2 = pairs[(usize::from(b3) << 4) | usize::from(b4 >> 4)];
        let p3 = pairs[(usize::from(b4 & 0x0F) << 8) | usize::from(b5)];
        *out = [p0[0], p0[1], p1[0], p1[1], p2[0], p2[1], p3[0], p3[1]];
    }
}

fn encode_exact(input: &[u8], dst: &mut [u8], lut: &EncodePairLut, pad: bool) {
    let pairs = &lut.0;
    let (in_chunks6, rem6) = input.as_chunks::<6>();
    let (dst_full6, dst_tail6) = dst.split_at_mut(in_chunks6.len() * 8);
    encode_sixes(in_chunks6, dst_full6.as_chunks_mut::<8>().0, pairs);

    let (in_chunks3, rem) = rem6.as_chunks::<3>();
    let (dst_full3, dst_rem) = dst_tail6.split_at_mut(in_chunks3.len() * 4);
    if let Some(&[b0, b1, b2]) = in_chunks3.first() {
        let p0 = pairs[(usize::from(b0) << 4) | usize::from(b1 >> 4)];
        let p1 = pairs[(usize::from(b1 & 0x0F) << 8) | usize::from(b2)];
        dst_full3.copy_from_slice(&[p0[0], p0[1], p1[0], p1[1]]);
    }

    match rem {
        [] => {}
        [b0] => {
            let p0 = pairs[usize::from(*b0) << 4];
            if pad {
                dst_rem.copy_from_slice(&[p0[0], p0[1], PAD, PAD]);
            } else {
                dst_rem.copy_from_slice(&p0);
            }
        }
        [b0, b1] => {
            let b0 = *b0;
            let b1 = *b1;
            let p0 = pairs[(usize::from(b0) << 4) | usize::from(b1 >> 4)];
            let c2 = pairs[usize::from(b1 & 0x0F) << 2][1];
            if pad {
                dst_rem.copy_from_slice(&[p0[0], p0[1], c2, PAD]);
            } else {
                dst_rem.copy_from_slice(&[p0[0], p0[1], c2]);
            }
        }
        _ => unreachable!("as_chunks::<3> remainder is at most 2 bytes"),
    }
}

fn decode_inner(input: &[u8], lut: &DecodeLut, pad: bool) -> Result<Vec<u8>, DecodeError> {
    let mut out = Vec::new();
    decode_vec_inner(input, &mut out, lut, pad)?;
    Ok(out)
}

fn decode_vec_inner(
    input: &[u8],
    buffer: &mut Vec<u8>,
    lut: &DecodeLut,
    pad: bool,
) -> Result<(), DecodeError> {
    let (data_len, decoded_len) = inspect_layout(input, pad)?;
    if decoded_len == 0 {
        return Ok(());
    }
    let start = buffer.len();
    if start.checked_add(decoded_len).is_none() {
        return Err(error::out_of_memory());
    }
    buffer
        .try_reserve_exact(decoded_len)
        .map_err(|_| error::out_of_memory())?;

    let data = &input[..data_len];
    let mut scratch = [0u8; DECODE_STACK_OUT];
    let (chunks, rem) = data.as_chunks::<DECODE_STACK_IN>();
    for (chunk_idx, chunk) in chunks.iter().enumerate() {
        if decode_eights(chunk.as_chunks::<8>().0, scratch.as_chunks_mut::<6>().0, lut) != 0 {
            buffer.truncate(start);
            return Err(find_invalid_byte(
                chunk,
                &lut.d3,
                chunk_idx * DECODE_STACK_IN,
            ));
        }
        buffer.extend_from_slice(&scratch);
    }
    if !rem.is_empty() {
        let consumed_in = chunks.len() * DECODE_STACK_IN;
        let rem_out_len = decoded_len - chunks.len() * DECODE_STACK_OUT;
        let dst = &mut scratch[..rem_out_len];
        if let Err(err) = decode_block(rem, dst, lut, consumed_in) {
            buffer.truncate(start);
            return Err(err);
        }
        buffer.extend_from_slice(dst);
    }
    Ok(())
}

fn decode_slice_inner(
    input: &[u8],
    output: &mut [u8],
    lut: &DecodeLut,
    pad: bool,
) -> Result<usize, DecodeError> {
    let (data_len, decoded_len) = inspect_layout(input, pad)?;
    let Some(dst) = output.get_mut(..decoded_len) else {
        return Err(error::output_too_small());
    };
    let data = &input[..data_len];
    let (chunks, rem) = data.as_chunks::<DECODE_STACK_IN>();
    let (dst_chunks_buf, dst_rem) = dst.split_at_mut(chunks.len() * DECODE_STACK_OUT);
    for (chunk_idx, (chunk, out_chunk)) in chunks
        .iter()
        .zip(dst_chunks_buf.as_chunks_mut::<DECODE_STACK_OUT>().0.iter_mut())
        .enumerate()
    {
        if decode_eights(
            chunk.as_chunks::<8>().0,
            out_chunk.as_chunks_mut::<6>().0,
            lut,
        ) != 0
        {
            return Err(find_invalid_byte(
                chunk,
                &lut.d3,
                chunk_idx * DECODE_STACK_IN,
            ));
        }
    }
    if !rem.is_empty() {
        decode_block(rem, dst_rem, lut, chunks.len() * DECODE_STACK_IN)?;
    }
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

#[inline]
fn decode_eights(src: &[[u8; 8]], dst: &mut [[u8; 6]], lut: &DecodeLut) -> u32 {
    let mut bad = 0u32;
    for (&[a0, a1, a2, a3, b0, b1, b2, b3], out) in src.iter().zip(dst.iter_mut()) {
        let v0 = lut.d0[usize::from(a0)]
            | lut.d1[usize::from(a1)]
            | lut.d2[usize::from(a2)]
            | lut.d3[usize::from(a3)];
        let v1 = lut.d0[usize::from(b0)]
            | lut.d1[usize::from(b1)]
            | lut.d2[usize::from(b2)]
            | lut.d3[usize::from(b3)];
        bad |= v0 | v1;
        let [_, o0, o1, o2] = v0.to_be_bytes();
        let [_, o3, o4, o5] = v1.to_be_bytes();
        *out = [o0, o1, o2, o3, o4, o5];
    }
    bad & DECODE_INVALID
}

fn decode_block(
    data: &[u8],
    dst: &mut [u8],
    lut: &DecodeLut,
    base_offset: usize,
) -> Result<(), DecodeError> {
    let (in_chunks8, rem8) = data.as_chunks::<8>();
    let consumed_in8 = in_chunks8.len() * 8;
    let (dst_full8, dst_tail8) = dst.split_at_mut(in_chunks8.len() * 6);
    if decode_eights(in_chunks8, dst_full8.as_chunks_mut::<6>().0, lut) != 0 {
        return Err(find_invalid_byte(
            &data[..consumed_in8],
            &lut.d3,
            base_offset,
        ));
    }

    let (in_chunks4, rem) = rem8.as_chunks::<4>();
    let consumed_in4 = in_chunks4.len() * 4;
    let (dst_full4, dst_rem) = dst_tail8.split_at_mut(in_chunks4.len() * 3);
    if let Some(quad) = in_chunks4.first() {
        let v = lut.d0[usize::from(quad[0])]
            | lut.d1[usize::from(quad[1])]
            | lut.d2[usize::from(quad[2])]
            | lut.d3[usize::from(quad[3])];
        if (v & DECODE_INVALID) != 0 {
            return Err(find_invalid_byte(quad, &lut.d3, base_offset + consumed_in8));
        }
        let [_, o0, o1, o2] = v.to_be_bytes();
        dst_full4.copy_from_slice(&[o0, o1, o2]);
    }

    decode_tail(rem, dst_rem, lut, base_offset + consumed_in8 + consumed_in4)
}

fn decode_tail(
    rem: &[u8],
    dst_rem: &mut [u8],
    lut: &DecodeLut,
    tail_offset: usize,
) -> Result<(), DecodeError> {
    match rem {
        [] => {}
        [b0, b1] => {
            let v = lut.d0[usize::from(*b0)] | lut.d1[usize::from(*b1)];
            if (v & DECODE_INVALID) != 0 {
                return Err(find_invalid_byte(rem, &lut.d3, tail_offset));
            }
            let [_, o0, trailing, _] = v.to_be_bytes();
            if trailing != 0 {
                return Err(error::invalid_last_symbol(tail_offset + 1, *b1));
            }
            dst_rem.copy_from_slice(&[o0]);
        }
        [b0, b1, b2] => {
            let v =
                lut.d0[usize::from(*b0)] | lut.d1[usize::from(*b1)] | lut.d2[usize::from(*b2)];
            if (v & DECODE_INVALID) != 0 {
                return Err(find_invalid_byte(rem, &lut.d3, tail_offset));
            }
            let [_, o0, o1, trailing] = v.to_be_bytes();
            if trailing != 0 {
                return Err(error::invalid_last_symbol(tail_offset + 2, *b2));
            }
            dst_rem.copy_from_slice(&[o0, o1]);
        }
        _ => unreachable!("inspect_layout rejects 1-byte base64 remainders"),
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn find_invalid_byte(chunk: &[u8], d3: &[u32; 256], base_offset: usize) -> DecodeError {
    for (i, &byte) in chunk.iter().enumerate() {
        if d3[usize::from(byte)] == DECODE_INVALID {
            return error::invalid_byte(base_offset + i, byte);
        }
    }
    unreachable!("find_invalid_byte called on valid base64 chunk")
}
