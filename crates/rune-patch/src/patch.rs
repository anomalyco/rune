//! Slice-based and incremental `#![no_std]` `bipatch` 1.0.0 binary patch application.

use alloc::vec::Vec;

use crate::error::PatchError;
use crate::varint::decode_u64;
use crate::varint::zigzag_decode;

/// Little-endian 32-bit magic starting every `bidiff` / `bipatch` 1.0.0 stream (`0x0000_B1DF`).
pub const MAGIC: u32 = 0xB1DF;
/// Little-endian 32-bit format version following [`MAGIC`] (`0x0000_1000`).
pub const VERSION: u32 = 0x1000;
/// Byte length of the binary patch header (`MAGIC` + `VERSION`).
pub const HEADER_LEN: usize = 8;

const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7f;

/// Adds eight packed `u8` lanes modulo 256 without cross-lane carry propagation.
#[inline]
pub(crate) const fn swar_wrapping_add_bytes(a: u64, b: u64) -> u64 {
    ((a & SWAR_LO7).wrapping_add(b & SWAR_LO7)) ^ ((a ^ b) & !SWAR_LO7)
}

/// Writes `old[i].wrapping_add(diff[i])` into `dst[i]` across 8-byte SWAR lanes, copying
/// unchanged zero-diff words directly and finishing the trailing `0..7` bytes scalarly.
pub(crate) fn add_bytes_into(dst: &mut [u8], old: &[u8], diff: &[u8]) {
    debug_assert!(dst.len() == old.len() && old.len() == diff.len());
    let (dst_chunks, dst_tail) = dst.as_chunks_mut::<8>();
    let (old_chunks, old_tail) = old.as_chunks::<8>();
    let (diff_chunks, diff_tail) = diff.as_chunks::<8>();
    for ((dst_chunk, old_chunk), diff_chunk) in dst_chunks
        .iter_mut()
        .zip(old_chunks.iter())
        .zip(diff_chunks.iter())
    {
        let diff_word = u64::from_le_bytes(*diff_chunk);
        if diff_word == 0 {
            *dst_chunk = *old_chunk;
            continue;
        }
        let sum = swar_wrapping_add_bytes(u64::from_le_bytes(*old_chunk), diff_word);
        *dst_chunk = sum.to_le_bytes();
    }
    for ((dst_byte, &old_byte), &diff_byte) in dst_tail
        .iter_mut()
        .zip(old_tail.iter())
        .zip(diff_tail.iter())
    {
        *dst_byte = old_byte.wrapping_add(diff_byte);
    }
}

/// Adds `diff[i]` wrapping into `buf[i]` across 8-byte SWAR lanes, skipping unchanged zero-diff
/// words and finishing the trailing `0..7` bytes scalarly.
#[cfg(any(test, feature = "std"))]
pub(crate) fn add_bytes_in_place(buf: &mut [u8], diff: &[u8]) {
    debug_assert_eq!(buf.len(), diff.len());
    let (buf_chunks, buf_tail) = buf.as_chunks_mut::<8>();
    let (diff_chunks, diff_tail) = diff.as_chunks::<8>();
    for (buf_chunk, diff_chunk) in buf_chunks.iter_mut().zip(diff_chunks.iter()) {
        let diff_word = u64::from_le_bytes(*diff_chunk);
        if diff_word == 0 {
            continue;
        }
        let sum = swar_wrapping_add_bytes(u64::from_le_bytes(*buf_chunk), diff_word);
        *buf_chunk = sum.to_le_bytes();
    }
    for (buf_byte, &diff_byte) in buf_tail.iter_mut().zip(diff_tail.iter()) {
        *buf_byte = buf_byte.wrapping_add(diff_byte);
    }
}

/// Explicit state machine for [`SliceReader`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StreamState {
    /// Expecting the next record's `add_len` varint; clean EOF at byte 0 terminates the stream.
    ReadAddLen,
    /// Emitting `remaining` bytes of `old[i].wrapping_add(diff[i])`.
    Add { remaining: u64 },
    /// Emitting `remaining` literal bytes copied verbatim from the patch stream.
    Copy { remaining: u64 },
    /// Reached clean end-of-stream on a record boundary.
    Done,
    /// Fatal error held until the next `read` call after returning `Ok(produced)`.
    PendingError(PatchError),
    /// Encountered a fatal error; subsequent reads fail with [`PatchError::ReaderFailed`].
    Failed,
}

/// Validates an 8-byte `bidiff` / `bipatch` 1.0.0 header.
pub(crate) fn parse_header(header: [u8; HEADER_LEN]) -> Result<(), PatchError> {
    let magic = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    if magic != MAGIC {
        return Err(PatchError::WrongMagic {
            expected: MAGIC,
            actual: magic,
        });
    }
    let version = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
    if version != VERSION {
        return Err(PatchError::WrongVersion {
            expected: VERSION,
            actual: version,
        });
    }
    Ok(())
}

fn parse_header_slice(patch: &[u8]) -> Result<(), PatchError> {
    let Some(raw) = patch.get(..HEADER_LEN) else {
        return Err(PatchError::UnexpectedEof);
    };
    let header = <[u8; HEADER_LEN]>::try_from(raw).map_err(|_| PatchError::UnexpectedEof)?;
    parse_header(header)
}

#[inline]
pub(crate) fn check_output_limit(
    written: u64,
    delta: u64,
    max_output_bytes: u64,
) -> Result<(), PatchError> {
    let next = written
        .checked_add(delta)
        .ok_or(PatchError::OutputLimitExceeded {
            needed: None,
            max: max_output_bytes,
        })?;
    if next > max_output_bytes {
        return Err(PatchError::OutputLimitExceeded {
            needed: Some(next),
            max: max_output_bytes,
        });
    }
    Ok(())
}

#[inline]
fn check_slice_len(
    written: usize,
    raw: u64,
    max_output_bytes: usize,
) -> Result<usize, PatchError> {
    check_output_limit(written as u64, raw, max_output_bytes as u64)?;
    usize::try_from(raw).map_err(|_| PatchError::OutputLimitExceeded {
        needed: Some(raw),
        max: max_output_bytes as u64,
    })
}

#[inline]
pub(crate) fn checked_advance_old(pos: u64, delta: i64, len: u64) -> Result<u64, PatchError> {
    let next = pos
        .checked_add_signed(delta)
        .ok_or(PatchError::SeekOutOfBounds)?;
    if next > len {
        return Err(PatchError::SeekOutOfBounds);
    }
    Ok(next)
}

fn grow_capped(out: &mut Vec<u8>, add: usize, max_total: usize) -> Result<(), PatchError> {
    if add == 0 {
        return Ok(());
    }
    let need = out.len().checked_add(add).ok_or(PatchError::OutOfMemory)?;
    if need > max_total {
        return Err(PatchError::OutOfMemory);
    }
    if need > out.capacity() {
        let doubled = out.capacity().saturating_mul(2).max(64);
        let target = doubled.max(need).min(max_total);
        out.try_reserve_exact(target - out.len())
            .map_err(|_| PatchError::OutOfMemory)?;
    }
    Ok(())
}

/// Applies `patch` onto `old` and returns the reconstructed output buffer.
///
/// Equivalent to `patch_with_limit(old, patch, usize::MAX)`. Reservations are still bounded by
/// the remaining patch bytes and performed fallibly via `try_reserve_exact`.
pub fn patch(old: &[u8], patch: &[u8]) -> Result<Vec<u8>, PatchError> {
    patch_with_limit(old, patch, usize::MAX)
}

/// Applies `patch` onto `old`, failing with [`PatchError::OutputLimitExceeded`] if the patch
/// would emit more than `max_output_bytes` bytes.
pub fn patch_with_limit(
    old: &[u8],
    patch: &[u8],
    max_output_bytes: usize,
) -> Result<Vec<u8>, PatchError> {
    let mut out = Vec::new();
    patch_into_with_limit(old, patch, &mut out, max_output_bytes)?;
    Ok(out)
}

/// Appends the result of applying `patch` onto `old` into `out`, returning the number of bytes
/// appended. On error, `out` is truncated back to its original length.
pub fn patch_into(old: &[u8], patch: &[u8], out: &mut Vec<u8>) -> Result<usize, PatchError> {
    patch_into_with_limit(old, patch, out, usize::MAX)
}

/// Appends the result of applying `patch` onto `old` into `out`, returning the number of bytes
/// appended.
///
/// Fails with [`PatchError::OutputLimitExceeded`] if the patch would emit more than
/// `max_output_bytes` bytes (excluding any bytes already present in `out`). On error, `out` is
/// truncated back to its original length.
pub fn patch_into_with_limit(
    old: &[u8],
    patch: &[u8],
    out: &mut Vec<u8>,
    max_output_bytes: usize,
) -> Result<usize, PatchError> {
    let out_base = out.len();
    match patch_into_inner(old, patch, out, out_base, max_output_bytes) {
        Ok(written) => Ok(written),
        Err(err) => {
            out.truncate(out_base);
            Err(err)
        }
    }
}

fn patch_into_inner(
    old: &[u8],
    patch: &[u8],
    out: &mut Vec<u8>,
    out_base: usize,
    max_output_bytes: usize,
) -> Result<usize, PatchError> {
    parse_header_slice(patch)?;
    // Every emitted byte consumes at least one literal or differential byte in `patch`.
    let max_possible = (patch.len() - HEADER_LEN).min(max_output_bytes);
    let out_cap_limit = out_base
        .saturating_add(max_possible)
        .min(isize::MAX as usize);

    let mut patch_pos = HEADER_LEN;
    let mut old_pos = 0usize;
    let mut written = 0usize;

    while patch_pos < patch.len() {
        let (add_raw, used) = decode_u64(&patch[patch_pos..])?;
        patch_pos += used;
        let add_len = check_slice_len(written, add_raw, max_output_bytes)?;
        if add_len > old.len() - old_pos {
            return Err(PatchError::OldOutOfBounds);
        }
        if add_len > patch.len() - patch_pos {
            return Err(PatchError::UnexpectedEof);
        }
        if add_len > 0 {
            grow_capped(out, add_len, out_cap_limit)?;
            let dst_start = out.len();
            let dst_end = dst_start.checked_add(add_len).ok_or(PatchError::OutOfMemory)?;
            out.resize(dst_end, 0);
            let old_slice = &old[old_pos..old_pos + add_len];
            let diff_slice = &patch[patch_pos..patch_pos + add_len];
            add_bytes_into(&mut out[dst_start..dst_end], old_slice, diff_slice);
            old_pos += add_len;
            patch_pos += add_len;
            written += add_len;
        }

        let (copy_raw, used) = decode_u64(&patch[patch_pos..])?;
        patch_pos += used;
        let copy_len = check_slice_len(written, copy_raw, max_output_bytes)?;
        if copy_len > patch.len() - patch_pos {
            return Err(PatchError::UnexpectedEof);
        }
        grow_capped(out, copy_len, out_cap_limit)?;
        out.extend_from_slice(&patch[patch_pos..patch_pos + copy_len]);
        patch_pos += copy_len;
        written += copy_len;

        let (seek_raw, used) = decode_u64(&patch[patch_pos..])?;
        patch_pos += used;
        let seek = zigzag_decode(seek_raw);
        old_pos = checked_advance_old(old_pos as u64, seek, old.len() as u64)? as usize;
    }

    Ok(written)
}

/// Zero-allocation incremental `#![no_std]` reader that applies an in-memory `bipatch` stream
/// onto an in-memory base slice.
///
/// If bytes were already written to `buf` before a later record fails validation, [`Self::read`]
/// returns `Ok(n)` first and reports the deferred error on the following call.
#[derive(Clone, Debug)]
pub struct SliceReader<'a> {
    patch: &'a [u8],
    patch_pos: usize,
    old: &'a [u8],
    old_pos: usize,
    written: usize,
    max_output_bytes: usize,
    state: StreamState,
}

impl<'a> SliceReader<'a> {
    /// Validates the patch header and creates a reader with no explicit output byte cap.
    pub fn new(patch: &'a [u8], old: &'a [u8]) -> Result<Self, PatchError> {
        Self::with_limit(patch, old, usize::MAX)
    }

    /// Validates the patch header and creates a reader capped at `max_output_bytes`.
    pub fn with_limit(
        patch: &'a [u8],
        old: &'a [u8],
        max_output_bytes: usize,
    ) -> Result<Self, PatchError> {
        parse_header_slice(patch)?;
        Ok(Self {
            patch,
            patch_pos: HEADER_LEN,
            old,
            old_pos: 0,
            written: 0,
            max_output_bytes,
            state: StreamState::ReadAddLen,
        })
    }

    /// Returns the total number of reconstructed bytes emitted so far.
    #[inline]
    pub fn bytes_written(&self) -> usize {
        self.written
    }

    /// Returns the number of unread bytes remaining in the patch slice.
    #[inline]
    pub fn patch_remaining(&self) -> usize {
        self.patch.len() - self.patch_pos
    }

    /// Pulls up to `buf.len()` reconstructed bytes into `buf`, returning `Ok(0)` at clean EOF
    /// (or when `buf` is empty).
    pub fn read(&mut self, buf: &mut [u8]) -> Result<usize, PatchError> {
        match self.state {
            StreamState::Failed => return Err(PatchError::ReaderFailed),
            StreamState::Done => return Ok(0),
            StreamState::PendingError(_) if buf.is_empty() => return Ok(0),
            StreamState::PendingError(err) => {
                self.state = StreamState::Failed;
                return Err(err);
            }
            _ if buf.is_empty() => return Ok(0),
            _ => {}
        }
        let mut total = 0usize;
        match self.read_inner(buf, &mut total) {
            Ok(()) => Ok(total),
            Err(err) => {
                if total > 0 {
                    self.state = StreamState::PendingError(err);
                    Ok(total)
                } else {
                    self.state = StreamState::Failed;
                    Err(err)
                }
            }
        }
    }

    fn read_inner(&mut self, mut buf: &mut [u8], total: &mut usize) -> Result<(), PatchError> {
        while !buf.is_empty() {
            match self.state {
                StreamState::ReadAddLen => {
                    if self.patch_pos == self.patch.len() {
                        self.state = StreamState::Done;
                        break;
                    }
                    let (add_raw, used) = decode_u64(&self.patch[self.patch_pos..])?;
                    self.patch_pos += used;
                    let add_len = check_slice_len(self.written, add_raw, self.max_output_bytes)?;
                    if add_len > self.old.len() - self.old_pos {
                        return Err(PatchError::OldOutOfBounds);
                    }
                    if add_len > self.patch.len() - self.patch_pos {
                        return Err(PatchError::UnexpectedEof);
                    }
                    self.state = StreamState::Add { remaining: add_raw };
                }
                StreamState::Add { remaining } => {
                    let n = remaining.min(buf.len() as u64) as usize;
                    if n > 0 {
                        let old_slice = &self.old[self.old_pos..self.old_pos + n];
                        let diff_slice = &self.patch[self.patch_pos..self.patch_pos + n];
                        add_bytes_into(&mut buf[..n], old_slice, diff_slice);
                        self.old_pos += n;
                        self.patch_pos += n;
                        self.written += n;
                        *total += n;
                        buf = &mut buf[n..];
                    }
                    let rem = remaining - n as u64;
                    if rem == 0 {
                        let (copy_raw, used) = decode_u64(&self.patch[self.patch_pos..])?;
                        self.patch_pos += used;
                        let copy_len =
                            check_slice_len(self.written, copy_raw, self.max_output_bytes)?;
                        if copy_len > self.patch.len() - self.patch_pos {
                            return Err(PatchError::UnexpectedEof);
                        }
                        self.state = StreamState::Copy {
                            remaining: copy_raw,
                        };
                    } else {
                        self.state = StreamState::Add { remaining: rem };
                    }
                }
                StreamState::Copy { remaining } => {
                    let n = remaining.min(buf.len() as u64) as usize;
                    if n > 0 {
                        buf[..n].copy_from_slice(&self.patch[self.patch_pos..self.patch_pos + n]);
                        self.patch_pos += n;
                        self.written += n;
                        *total += n;
                        buf = &mut buf[n..];
                    }
                    let rem = remaining - n as u64;
                    if rem == 0 {
                        let (seek_raw, used) = decode_u64(&self.patch[self.patch_pos..])?;
                        self.patch_pos += used;
                        let seek = zigzag_decode(seek_raw);
                        self.old_pos = checked_advance_old(
                            self.old_pos as u64,
                            seek,
                            self.old.len() as u64,
                        )? as usize;
                        self.state = StreamState::ReadAddLen;
                    } else {
                        self.state = StreamState::Copy { remaining: rem };
                    }
                }
                StreamState::Done => break,
                StreamState::PendingError(err) => return Err(err),
                StreamState::Failed => return Err(PatchError::ReaderFailed),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "patch_fast_tests.rs"]
mod fast_tests;
