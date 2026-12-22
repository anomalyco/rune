//! Streaming `std::io::Read` adapter for `bipatch` 1.0.0 streams with lossless `WouldBlock`
//! resumption, `Interrupted` retries (including absolute `SeekFrom::Start`), and deferred error
//! delivery after returning completed bytes.

use alloc::vec::Vec;
use core::mem;
use std::io::{self, Read, Seek, SeekFrom};

use crate::error::PatchError;
use crate::patch::{
    HEADER_LEN, add_bytes_in_place, check_output_limit, checked_advance_old, parse_header,
};
use crate::varint::{VarintDecoder, zigzag_decode};

const CHUNK_BUF_LEN: usize = 4096;
const SCRATCH_LEN: usize = CHUNK_BUF_LEN * 2;

/// Explicit state machine tracking partial varints, staged `add` chunks, seeks, and deferred
/// errors so transient `WouldBlock` returns preserve exact progress across retries.
enum ReaderState {
    /// Decoding the next record's `add_len` varint; `started == false` permits clean EOF.
    ReadAddLen {
        decoder: VarintDecoder,
        started: bool,
    },
    /// Staging `chunk_len` differential bytes from `patch` into `scratch[..chunk_len]`.
    AddReadDiff {
        remaining: u64,
        chunk_len: usize,
        filled: usize,
    },
    /// Staging `chunk_len` base bytes from `old` into `scratch[CHUNK_BUF_LEN..]`.
    AddReadOld {
        remaining: u64,
        chunk_len: usize,
        filled: usize,
    },
    /// Draining already-combined bytes when the caller shrinks `buf` after a `WouldBlock` retry.
    AddDrain {
        remaining: u64,
        chunk_len: usize,
        pos: usize,
    },
    /// Decoding the current record's `copy_len` varint.
    ReadCopyLen { decoder: VarintDecoder },
    /// Copying `remaining` literal bytes directly from `patch` into the caller's buffer.
    Copy { remaining: u64 },
    /// Decoding the current record's signed `seek` varint.
    ReadSeek { decoder: VarintDecoder },
    /// Seeking `old` to the already-validated absolute byte offset `dest`.
    SeekOld { dest: u64 },
    /// Cleanly reached end-of-stream on a record boundary.
    Done,
    /// Fatal error held until the next `read` call after returning `Ok(produced)`.
    PendingError(io::Error),
    /// Terminal failed state; further reads return [`PatchError::ReaderFailed`].
    Failed,
}

trait ReadSeek: Read + Seek {}

impl<T: Read + Seek> ReadSeek for T {}

const _: Option<&dyn ReadSeek> = None;

struct ReaderCore {
    old_pos: u64,
    old_len: u64,
    written: u64,
    max_output_bytes: u64,
    state: ReaderState,
    scratch: Vec<u8>,
}

impl ReaderCore {
    #[inline(never)]
    fn with_limit(
        patch: &mut dyn Read,
        old: &mut dyn Seek,
        max_output_bytes: u64,
    ) -> io::Result<Self> {
        let mut header = [0u8; HEADER_LEN];
        read_exact_retry(patch, &mut header, PatchError::UnexpectedEof)?;
        parse_header(header)?;

        let old_pos = seek_retry(old, SeekFrom::Current(0))?;
        let old_len = seek_retry(old, SeekFrom::End(0))?;
        seek_retry(old, SeekFrom::Start(old_pos))?;
        if old_pos > old_len {
            return Err(PatchError::OldOutOfBounds.into());
        }

        let mut scratch = Vec::new();
        scratch
            .try_reserve_exact(SCRATCH_LEN)
            .map_err(|_| PatchError::OutOfMemory)?;
        scratch.resize(SCRATCH_LEN, 0);

        Ok(Self {
            old_pos,
            old_len,
            written: 0,
            max_output_bytes,
            state: ReaderState::ReadAddLen {
                decoder: VarintDecoder::new(),
                started: false,
            },
            scratch,
        })
    }

    fn read_inner(
        &mut self,
        patch: &mut dyn Read,
        old: &mut dyn ReadSeek,
        mut buf: &mut [u8],
        total: &mut usize,
    ) -> io::Result<()> {
        while !buf.is_empty() {
            match &mut self.state {
                ReaderState::ReadAddLen { decoder, started } => {
                    let Some(add_raw) = step_varint(patch, decoder, started, true)?
                    else {
                        self.state = ReaderState::Done;
                        break;
                    };
                    check_output_limit(self.written, add_raw, self.max_output_bytes)?;
                    if add_raw > self.old_len - self.old_pos {
                        return Err(PatchError::OldOutOfBounds.into());
                    }
                    self.state = if add_raw == 0 {
                        ReaderState::ReadCopyLen {
                            decoder: VarintDecoder::new(),
                        }
                    } else {
                        ReaderState::AddReadDiff {
                            remaining: add_raw,
                            chunk_len: 0,
                            filled: 0,
                        }
                    };
                }
                ReaderState::AddReadDiff {
                    remaining,
                    chunk_len,
                    filled,
                } => {
                    if *remaining == 0 {
                        self.state = ReaderState::ReadCopyLen {
                            decoder: VarintDecoder::new(),
                        };
                        continue;
                    }
                    if *chunk_len == 0 {
                        *chunk_len =
                            (*remaining).min(buf.len() as u64).min(CHUNK_BUF_LEN as u64) as usize;
                    }
                    let target = *chunk_len;
                    while *filled < target {
                        let got = read_some_retry(
                            patch,
                            &mut self.scratch[*filled..target],
                            PatchError::UnexpectedEof,
                        )?;
                        *filled += got;
                    }
                    let remaining = *remaining;
                    self.state = ReaderState::AddReadOld {
                        remaining,
                        chunk_len: target,
                        filled: 0,
                    };
                }
                ReaderState::AddReadOld {
                    remaining,
                    chunk_len,
                    filled,
                } => {
                    let target = *chunk_len;
                    let mut direct = false;
                    if *filled == 0 && buf.len() >= target {
                        let got = read_some_retry(
                            old,
                            &mut buf[..target],
                            PatchError::OldOutOfBounds,
                        )?;
                        self.old_pos += got as u64;
                        if got == target {
                            add_bytes_in_place(&mut buf[..target], &self.scratch[..target]);
                            direct = true;
                        } else {
                            self.scratch[CHUNK_BUF_LEN..CHUNK_BUF_LEN + got]
                                .copy_from_slice(&buf[..got]);
                            *filled = got;
                        }
                    }
                    let emit = if direct {
                        target
                    } else {
                        while *filled < target {
                            let start = CHUNK_BUF_LEN + *filled;
                            let end = CHUNK_BUF_LEN + target;
                            let got = read_some_retry(
                                old,
                                &mut self.scratch[start..end],
                                PatchError::OldOutOfBounds,
                            )?;
                            *filled += got;
                            self.old_pos += got as u64;
                        }
                        let (diff_buf, old_buf) = self.scratch.split_at_mut(CHUNK_BUF_LEN);
                        add_bytes_in_place(&mut old_buf[..target], &diff_buf[..target]);
                        let emit = target.min(buf.len());
                        buf[..emit].copy_from_slice(&old_buf[..emit]);
                        emit
                    };
                    self.written += emit as u64;
                    *total += emit;
                    buf = &mut buf[emit..];
                    let rem = *remaining - emit as u64;
                    self.state = if emit < target {
                        ReaderState::AddDrain {
                            remaining: rem,
                            chunk_len: target,
                            pos: emit,
                        }
                    } else if rem == 0 {
                        ReaderState::ReadCopyLen {
                            decoder: VarintDecoder::new(),
                        }
                    } else {
                        ReaderState::AddReadDiff {
                            remaining: rem,
                            chunk_len: 0,
                            filled: 0,
                        }
                    };
                }
                ReaderState::AddDrain {
                    remaining,
                    chunk_len,
                    pos,
                } => {
                    let avail = *chunk_len - *pos;
                    let emit = avail.min(buf.len());
                    let start = CHUNK_BUF_LEN + *pos;
                    buf[..emit].copy_from_slice(&self.scratch[start..start + emit]);
                    self.written += emit as u64;
                    *total += emit;
                    buf = &mut buf[emit..];
                    let rem = *remaining - emit as u64;
                    let next_pos = *pos + emit;
                    if next_pos < *chunk_len {
                        *remaining = rem;
                        *pos = next_pos;
                    } else if rem == 0 {
                        self.state = ReaderState::ReadCopyLen {
                            decoder: VarintDecoder::new(),
                        };
                    } else {
                        self.state = ReaderState::AddReadDiff {
                            remaining: rem,
                            chunk_len: 0,
                            filled: 0,
                        };
                    }
                }
                ReaderState::ReadCopyLen { decoder } => {
                    let mut started = true;
                    let Some(copy_raw) =
                        step_varint(patch, decoder, &mut started, false)?
                    else {
                        return Err(PatchError::UnexpectedEof.into());
                    };
                    check_output_limit(self.written, copy_raw, self.max_output_bytes)?;
                    self.state = if copy_raw == 0 {
                        ReaderState::ReadSeek {
                            decoder: VarintDecoder::new(),
                        }
                    } else {
                        ReaderState::Copy {
                            remaining: copy_raw,
                        }
                    };
                }
                ReaderState::Copy { remaining } => {
                    if *remaining == 0 {
                        self.state = ReaderState::ReadSeek {
                            decoder: VarintDecoder::new(),
                        };
                        continue;
                    }
                    let n = (*remaining).min(buf.len() as u64) as usize;
                    let got =
                        read_some_retry(patch, &mut buf[..n], PatchError::UnexpectedEof)?;
                    self.written += got as u64;
                    *total += got;
                    buf = &mut buf[got..];
                    *remaining -= got as u64;
                    if *remaining == 0 {
                        self.state = ReaderState::ReadSeek {
                            decoder: VarintDecoder::new(),
                        };
                    }
                }
                ReaderState::ReadSeek { decoder } => {
                    let mut started = true;
                    let Some(seek_raw) =
                        step_varint(patch, decoder, &mut started, false)?
                    else {
                        return Err(PatchError::UnexpectedEof.into());
                    };
                    let seek = zigzag_decode(seek_raw);
                    let dest = checked_advance_old(self.old_pos, seek, self.old_len)?;
                    self.state = if dest == self.old_pos {
                        ReaderState::ReadAddLen {
                            decoder: VarintDecoder::new(),
                            started: false,
                        }
                    } else {
                        ReaderState::SeekOld { dest }
                    };
                }
                ReaderState::SeekOld { dest } => {
                    let dest = *dest;
                    seek_retry(old, SeekFrom::Start(dest))?;
                    self.old_pos = dest;
                    self.state = ReaderState::ReadAddLen {
                        decoder: VarintDecoder::new(),
                        started: false,
                    };
                }
                ReaderState::Done => break,
                ReaderState::PendingError(_) | ReaderState::Failed => {
                    return Err(PatchError::ReaderFailed.into());
                }
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn read_dyn(
        &mut self,
        patch: &mut dyn Read,
        old: &mut dyn ReadSeek,
        buf: &mut [u8],
    ) -> io::Result<usize> {
        match self.state {
            ReaderState::Failed => return Err(PatchError::ReaderFailed.into()),
            ReaderState::Done => return Ok(0),
            ReaderState::PendingError(_) if buf.is_empty() => return Ok(0),
            ReaderState::PendingError(_) => {
                let prev = mem::replace(&mut self.state, ReaderState::Failed);
                if let ReaderState::PendingError(err) = prev {
                    return Err(err);
                }
            }
            _ if buf.is_empty() => return Ok(0),
            _ => {}
        }
        let mut total = 0usize;
        match self.read_inner(patch, old, buf, &mut total) {
            Ok(()) => Ok(total),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                if total > 0 {
                    Ok(total)
                } else {
                    Err(err)
                }
            }
            Err(err) => {
                if total > 0 {
                    self.state = ReaderState::PendingError(err);
                    Ok(total)
                } else {
                    self.state = ReaderState::Failed;
                    Err(err)
                }
            }
        }
    }
}

/// Streaming `bipatch` 1.0.0 reader implementing [`Read`] over any `Read` patch stream and
/// `Read + Seek` base input using a bounded 8 KiB scratch buffer (two 4 KiB staging halves).
///
/// [`io::ErrorKind::Interrupted`] is retried internally for both reads and absolute
/// [`SeekFrom::Start`] seeks. [`io::ErrorKind::WouldBlock`] preserves partial varint, payload,
/// and seek progress without poisoning the reader. If bytes were already written before a fatal
/// error is encountered, [`Read::read`] returns `Ok(n)` first and reports the deferred error on
/// the following call before entering the terminal failed state.
pub struct Reader<R, RS> {
    patch: R,
    old: RS,
    core: ReaderCore,
}

impl<R: Read, RS: Read + Seek> Reader<R, RS> {
    /// Reads and validates the 8-byte header with no explicit output byte cap.
    pub fn new(patch: R, old: RS) -> io::Result<Self> {
        Self::with_limit(patch, old, u64::MAX)
    }

    /// Reads and validates the 8-byte header, capping total emitted bytes at `max_output_bytes`.
    pub fn with_limit(mut patch: R, mut old: RS, max_output_bytes: u64) -> io::Result<Self> {
        let core = ReaderCore::with_limit(&mut patch, &mut old, max_output_bytes)?;
        Ok(Self { patch, old, core })
    }

    /// Returns the total number of reconstructed bytes emitted so far.
    #[inline]
    pub fn bytes_written(&self) -> u64 {
        self.core.written
    }

    /// Consumes the reader and returns the underlying `(patch, old)` streams.
    #[inline]
    pub fn into_inner(self) -> (R, RS) {
        (self.patch, self.old)
    }
}

impl<R: Read, RS: Read + Seek> Read for Reader<R, RS> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.core.read_dyn(&mut self.patch, &mut self.old, buf)
    }
}

fn read_some_retry(
    reader: &mut dyn Read,
    buf: &mut [u8],
    eof_err: PatchError,
) -> io::Result<usize> {
    loop {
        match reader.read(buf) {
            Ok(0) => return Err(eof_err.into()),
            Ok(n) => return Ok(n),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

fn read_exact_retry(
    reader: &mut dyn Read,
    mut buf: &mut [u8],
    eof_err: PatchError,
) -> io::Result<()> {
    while !buf.is_empty() {
        let n = read_some_retry(reader, buf, eof_err)?;
        buf = &mut buf[n..];
    }
    Ok(())
}

fn seek_retry(seeker: &mut dyn Seek, pos: SeekFrom) -> io::Result<u64> {
    loop {
        match seeker.seek(pos) {
            Ok(offset) => return Ok(offset),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

fn step_varint(
    reader: &mut dyn Read,
    decoder: &mut VarintDecoder,
    started: &mut bool,
    allow_eof: bool,
) -> io::Result<Option<u64>> {
    let mut byte = [0u8; 1];
    loop {
        match reader.read(&mut byte) {
            Ok(0) => {
                if allow_eof && !*started {
                    return Ok(None);
                }
                return Err(PatchError::UnexpectedEof.into());
            }
            Ok(_) => {
                *started = true;
                if let Some(value) = decoder.push(byte[0])? {
                    return Ok(Some(value));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}
