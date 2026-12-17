//! Little/native-endian X11 wire reading and writing helpers.

use super::errors::ParseError;

#[inline]
pub(crate) fn rd_u8(buf: &[u8], off: usize) -> Result<u8, ParseError> {
    buf.get(off).copied().ok_or(ParseError::InsufficientData)
}

#[inline]
pub(crate) fn rd_u16(buf: &[u8], off: usize) -> Result<u16, ParseError> {
    let bytes: [u8; 2] = buf
        .get(off..off + 2)
        .ok_or(ParseError::InsufficientData)?
        .try_into()
        .map_err(|_| ParseError::InsufficientData)?;
    Ok(u16::from_ne_bytes(bytes))
}

#[inline]
pub(crate) fn rd_i16(buf: &[u8], off: usize) -> Result<i16, ParseError> {
    let bytes: [u8; 2] = buf
        .get(off..off + 2)
        .ok_or(ParseError::InsufficientData)?
        .try_into()
        .map_err(|_| ParseError::InsufficientData)?;
    Ok(i16::from_ne_bytes(bytes))
}

#[inline]
pub(crate) fn rd_u32(buf: &[u8], off: usize) -> Result<u32, ParseError> {
    let bytes: [u8; 4] = buf
        .get(off..off + 4)
        .ok_or(ParseError::InsufficientData)?
        .try_into()
        .map_err(|_| ParseError::InsufficientData)?;
    Ok(u32::from_ne_bytes(bytes))
}

#[inline]
pub(crate) fn rd_i32(buf: &[u8], off: usize) -> Result<i32, ParseError> {
    let bytes: [u8; 4] = buf
        .get(off..off + 4)
        .ok_or(ParseError::InsufficientData)?
        .try_into()
        .map_err(|_| ParseError::InsufficientData)?;
    Ok(i32::from_ne_bytes(bytes))
}

/// Validates that `count * elem_size` fits within `remaining` bytes without overflowing before
/// calling `Vec::with_capacity(count)`, preventing OOM/panic on truncated wire replies.
#[inline]
pub(crate) fn check_capacity(
    remaining: usize,
    count: usize,
    elem_size: usize,
) -> Result<usize, ParseError> {
    let needed = count.checked_mul(elem_size).ok_or(ParseError::InsufficientData)?;
    if needed > remaining {
        return Err(ParseError::InsufficientData);
    }
    Ok(count)
}

#[inline]
pub(crate) fn rd_u32_vec(buf: &[u8], off: usize, count: usize) -> Result<(Vec<u32>, usize), ParseError> {
    let bytes_len = count.checked_mul(4).ok_or(ParseError::InsufficientData)?;
    let end = off.checked_add(bytes_len).ok_or(ParseError::InsufficientData)?;
    let slice = buf.get(off..end).ok_or(ParseError::InsufficientData)?;
    let mut out = Vec::with_capacity(count);
    for chunk in slice.chunks_exact(4) {
        out.push(u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Ok((out, end))
}

#[inline]
pub(crate) fn wr_u16(dst: &mut [u8], off: usize, val: u16) {
    dst[off..off + 2].copy_from_slice(&val.to_ne_bytes());
}

#[inline]
pub(crate) fn wr_i16(dst: &mut [u8], off: usize, val: i16) {
    dst[off..off + 2].copy_from_slice(&val.to_ne_bytes());
}

#[inline]
pub(crate) fn wr_u32(dst: &mut [u8], off: usize, val: u32) {
    dst[off..off + 4].copy_from_slice(&val.to_ne_bytes());
}

#[inline]
pub(crate) fn wr_i32(dst: &mut [u8], off: usize, val: i32) {
    dst[off..off + 4].copy_from_slice(&val.to_ne_bytes());
}

/// Converts a slice of `u32` words into native-endian bytes.
pub(crate) fn u32s_to_bytes(words: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(words.len() * 4);
    for &w in words {
        out.extend_from_slice(&w.to_ne_bytes());
    }
    out
}

/// Converts a slice of `u16` words into native-endian bytes.
pub(crate) fn u16s_to_bytes(words: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(words.len() * 2);
    for &w in words {
        out.extend_from_slice(&w.to_ne_bytes());
    }
    out
}