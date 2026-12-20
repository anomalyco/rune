//! Streaming `std::io::Read` Zstandard decoder with bounded sliding window, zero read-ahead past
//! frame boundaries, and `WouldBlock`-resumable partial reads.

use alloc::vec::Vec;
use core::{fmt, mem};
use std::io::{self, Read};

use crate::block::{BlockHeader, FrameState, decode_block};
use crate::decode::{
    DecodeScratch, FrameHeader, SKIPPABLE_MAGIC_MAX, SKIPPABLE_MAGIC_MIN, ZSTD_MAGIC,
    check_frame_counts, header_body_len, parse_header_body, validate_header,
};
use crate::error::{DecodeLimits, ZstdError, try_reserve_exact_len};
use crate::xxhash64::XxHash64;

#[derive(Clone, Copy)]
struct FrameCounts {
    frames_decoded: usize,
    empty_frames: usize,
    total_emitted: usize,
}

struct FrameCtx {
    header: FrameHeader,
    max_block_size: usize,
    frame_state: FrameState,
    frame_emitted: u64,
    hasher: Option<XxHash64>,
    counts: FrameCounts,
}

enum StreamPhase {
    BetweenFrames {
        counts: FrameCounts,
        magic: [u8; 4],
        filled: usize,
    },
    SkipLen {
        counts: FrameCounts,
        buf: [u8; 4],
        filled: usize,
    },
    SkipBody {
        counts: FrameCounts,
        remaining: u32,
    },
    FrameFhd {
        counts: FrameCounts,
    },
    FrameHeaderBody {
        counts: FrameCounts,
        fhd: u8,
        body: [u8; 13],
        body_len: usize,
        filled: usize,
    },
    BlockHeader {
        ctx: FrameCtx,
        buf: [u8; 3],
        filled: usize,
    },
    BlockPayload {
        ctx: FrameCtx,
        header: BlockHeader,
        filled: usize,
    },
    FrameChecksum {
        ctx: FrameCtx,
        actual: u32,
        buf: [u8; 4],
        filled: usize,
    },
    DrainingFinal,
    Done,
    Failed(io::ErrorKind, Option<ZstdError>),
}

enum Step {
    Continue,
    Eof,
}

#[inline]
fn is_transient(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

#[inline]
fn overread_err() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "reader returned more bytes than requested")
}

fn fill_exact(reader: &mut dyn Read, buf: &mut [u8], filled: &mut usize) -> io::Result<()> {
    while *filled < buf.len() {
        match reader.read(&mut buf[*filled..]) {
            Ok(0) => return Err(ZstdError::UnexpectedEof.into()),
            Ok(n) if n > buf.len() - *filled => return Err(overread_err()),
            Ok(n) => *filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn fill_magic(
    reader: &mut dyn Read,
    buf: &mut [u8; 4],
    filled: &mut usize,
) -> io::Result<Option<u32>> {
    while *filled < 4 {
        match reader.read(&mut buf[*filled..]) {
            Ok(0) if *filled == 0 => return Ok(None),
            Ok(0) => return Err(ZstdError::UnexpectedEof.into()),
            Ok(n) if n > 4 - *filled => return Err(overread_err()),
            Ok(n) => *filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(Some(u32::from_le_bytes(*buf)))
}

fn skip_some(reader: &mut dyn Read, remaining: &mut u32) -> io::Result<()> {
    let mut discard = [0u8; 4096];
    while *remaining > 0 {
        let take = (*remaining as usize).min(discard.len());
        match reader.read(&mut discard[..take]) {
            Ok(0) => return Err(ZstdError::UnexpectedEof.into()),
            Ok(n) if n > take => return Err(overread_err()),
            Ok(n) => *remaining -= n as u32,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn compact_window(window: &mut Vec<u8>, read_pos: &mut usize, window_size: u64) {
    let keep = usize::try_from(window_size).unwrap_or(usize::MAX);
    if window.len() <= keep {
        return;
    }
    let slack = (keep / 2).max(256 * 1024);
    if keep == 0 || window.len() >= keep.saturating_add(slack) {
        let drop_n = window.len() - keep;
        if keep > 0 {
            window.copy_within(drop_n.., 0);
        }
        window.truncate(keep);
        *read_pos = keep;
    }
}

struct DecoderCore {
    limits: DecodeLimits,
    single_frame: bool,
    phase: StreamPhase,
    window: Vec<u8>,
    read_pos: usize,
    block_buf: Vec<u8>,
    scratch: DecodeScratch,
}

impl DecoderCore {
    #[inline(never)]
    fn with_limits(limits: DecodeLimits) -> Self {
        Self {
            limits,
            single_frame: false,
            phase: StreamPhase::BetweenFrames {
                counts: FrameCounts {
                    frames_decoded: 0,
                    empty_frames: 0,
                    total_emitted: 0,
                },
                magic: [0u8; 4],
                filled: 0,
            },
            window: Vec::new(),
            read_pos: 0,
            block_buf: Vec::new(),
            scratch: DecodeScratch::new(),
        }
    }

    #[inline(never)]
    fn window_log_max(&mut self, window_log: u32) -> Result<(), ZstdError> {
        if !matches!(self.phase, StreamPhase::BetweenFrames { filled: 0, .. }) {
            return Err(ZstdError::InvalidParameter);
        }
        self.limits = self.limits.with_window_log_max(window_log)?;
        Ok(())
    }

    fn finish_frame_phase(&self, mut ctx: FrameCtx) -> Result<StreamPhase, ZstdError> {
        check_frame_counts(
            &mut ctx.counts.frames_decoded,
            &mut ctx.counts.empty_frames,
            ctx.frame_emitted,
            self.limits,
        )?;
        Ok(if self.single_frame {
            StreamPhase::DrainingFinal
        } else {
            StreamPhase::BetweenFrames {
                counts: ctx.counts,
                magic: [0u8; 4],
                filled: 0,
            }
        })
    }

    fn step_stream(&mut self, reader: &mut dyn Read) -> io::Result<Step> {
        match &mut self.phase {
            StreamPhase::Done | StreamPhase::DrainingFinal => {
                self.phase = StreamPhase::Done;
                Ok(Step::Eof)
            }
            StreamPhase::Failed(kind, zerr) => Err(match *zerr {
                Some(err) => io::Error::new(*kind, err),
                None => io::Error::new(*kind, "Zstandard decoder failed"),
            }),
            StreamPhase::BetweenFrames {
                counts,
                magic,
                filled,
            } => {
                self.window.clear();
                self.read_pos = 0;
                let Some(val) = fill_magic(reader, magic, filled)? else {
                    if counts.frames_decoded == 0 || self.single_frame {
                        return Err(ZstdError::UnexpectedEof.into());
                    }
                    self.phase = StreamPhase::Done;
                    return Ok(Step::Eof);
                };
                if let Some(limit) = self.limits.max_frames {
                    if counts.frames_decoded >= limit {
                        return Err(ZstdError::TooManyFrames.into());
                    }
                }
                let counts = *counts;
                if (SKIPPABLE_MAGIC_MIN..=SKIPPABLE_MAGIC_MAX).contains(&val) {
                    self.phase = StreamPhase::SkipLen {
                        counts,
                        buf: [0u8; 4],
                        filled: 0,
                    };
                } else if val == ZSTD_MAGIC {
                    self.phase = StreamPhase::FrameFhd { counts };
                } else {
                    return Err(ZstdError::InvalidMagic(val).into());
                }
                Ok(Step::Continue)
            }
            StreamPhase::SkipLen {
                counts,
                buf,
                filled,
            } => {
                fill_exact(reader, buf, filled)?;
                let remaining = u32::from_le_bytes(*buf);
                let counts = *counts;
                self.phase = StreamPhase::SkipBody { counts, remaining };
                Ok(Step::Continue)
            }
            StreamPhase::SkipBody { counts, remaining } => {
                skip_some(reader, remaining)?;
                let mut counts = *counts;
                check_frame_counts(
                    &mut counts.frames_decoded,
                    &mut counts.empty_frames,
                    0,
                    self.limits,
                )?;
                self.phase = StreamPhase::BetweenFrames {
                    counts,
                    magic: [0u8; 4],
                    filled: 0,
                };
                Ok(Step::Continue)
            }
            StreamPhase::FrameFhd { counts } => {
                let mut fhd_buf = [0u8; 1];
                let mut fhd_filled = 0usize;
                fill_exact(reader, &mut fhd_buf, &mut fhd_filled)?;
                let fhd = fhd_buf[0];
                if (fhd & 0x08) != 0 {
                    return Err(ZstdError::ReservedHeaderBit.into());
                }
                let counts = *counts;
                let body_len = header_body_len(fhd);
                self.phase = StreamPhase::FrameHeaderBody {
                    counts,
                    fhd,
                    body: [0u8; 13],
                    body_len,
                    filled: 0,
                };
                Ok(Step::Continue)
            }
            StreamPhase::FrameHeaderBody {
                counts,
                fhd,
                body,
                body_len,
                filled,
            } => {
                fill_exact(reader, &mut body[..*body_len], filled)?;
                let header = parse_header_body(*fhd, &body[..*body_len])?;
                let max_block_size = validate_header(header, counts.total_emitted, self.limits)?;
                let counts = *counts;
                let hasher = header.has_checksum.then(|| XxHash64::new(0));
                self.phase = StreamPhase::BlockHeader {
                    ctx: FrameCtx {
                        header,
                        max_block_size,
                        frame_state: FrameState::new(),
                        frame_emitted: 0,
                        hasher,
                        counts,
                    },
                    buf: [0u8; 3],
                    filled: 0,
                };
                Ok(Step::Continue)
            }
            StreamPhase::BlockHeader { ctx, buf, filled } => {
                compact_window(&mut self.window, &mut self.read_pos, ctx.header.window_size);
                fill_exact(reader, buf, filled)?;
                let bh = BlockHeader::parse(*buf, ctx.max_block_size)?;
                let pay_len = bh.payload_len();
                self.block_buf.clear();
                try_reserve_exact_len(&mut self.block_buf, pay_len)?;
                self.block_buf.resize(pay_len, 0);
                let StreamPhase::BlockHeader { ctx, .. } =
                    mem::replace(&mut self.phase, StreamPhase::Done)
                else {
                    unreachable!();
                };
                self.phase = StreamPhase::BlockPayload {
                    ctx,
                    header: bh,
                    filled: 0,
                };
                Ok(Step::Continue)
            }
            StreamPhase::BlockPayload {
                ctx,
                header,
                filled,
            } => {
                fill_exact(reader, &mut self.block_buf, filled)?;
                let bh = *header;
                let before = self.window.len();
                let emitted = decode_block(
                    bh,
                    &self.block_buf,
                    ctx.header.window_size,
                    ctx.max_block_size,
                    0,
                    ctx.counts.total_emitted,
                    self.limits.max_output_bytes,
                    &mut ctx.frame_state,
                    &mut self.scratch.literals,
                    &mut self.scratch.predef,
                    &mut self.window,
                )?;
                if let Some(ref mut h) = ctx.hasher {
                    h.update(&self.window[before..]);
                }
                ctx.frame_emitted = ctx.frame_emitted.saturating_add(emitted as u64);
                ctx.counts.total_emitted += emitted;
                if let Some(expected) = ctx.header.content_size {
                    if ctx.frame_emitted > expected || (bh.last && ctx.frame_emitted != expected) {
                        return Err(ZstdError::ContentSizeMismatch {
                            expected,
                            actual: ctx.frame_emitted,
                        }
                        .into());
                    }
                }
                let StreamPhase::BlockPayload { mut ctx, .. } =
                    mem::replace(&mut self.phase, StreamPhase::Done)
                else {
                    unreachable!();
                };
                if bh.last {
                    if let Some(h) = ctx.hasher.take() {
                        self.phase = StreamPhase::FrameChecksum {
                            ctx,
                            actual: h.checksum(),
                            buf: [0u8; 4],
                            filled: 0,
                        };
                    } else {
                        let next = self.finish_frame_phase(ctx)?;
                        self.phase = next;
                    }
                } else {
                    self.phase = StreamPhase::BlockHeader {
                        ctx,
                        buf: [0u8; 3],
                        filled: 0,
                    };
                }
                Ok(Step::Continue)
            }
            StreamPhase::FrameChecksum {
                actual,
                buf,
                filled,
                ..
            } => {
                fill_exact(reader, buf, filled)?;
                let expected = u32::from_le_bytes(*buf);
                if *actual != expected {
                    return Err(ZstdError::ChecksumMismatch {
                        expected,
                        actual: *actual,
                    }
                    .into());
                }
                let StreamPhase::FrameChecksum { ctx, .. } =
                    mem::replace(&mut self.phase, StreamPhase::Done)
                else {
                    unreachable!();
                };
                let next = self.finish_frame_phase(ctx)?;
                self.phase = next;
                Ok(Step::Continue)
            }
        }
    }

    #[inline(never)]
    fn read_dyn(&mut self, reader: &mut dyn Read, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if self.read_pos < self.window.len()
                && !matches!(self.phase, StreamPhase::FrameChecksum { .. })
            {
                let n = buf.len().min(self.window.len() - self.read_pos);
                buf[..n].copy_from_slice(&self.window[self.read_pos..self.read_pos + n]);
                self.read_pos += n;
                return Ok(n);
            }
            match self.step_stream(reader) {
                Ok(Step::Continue) => {}
                Ok(Step::Eof) => return Ok(0),
                Err(err) if is_transient(&err) => return Err(err),
                Err(err) => {
                    let zerr = err
                        .get_ref()
                        .and_then(|e| e.downcast_ref::<ZstdError>())
                        .copied();
                    self.phase = StreamPhase::Failed(err.kind(), zerr);
                    self.window.clear();
                    self.read_pos = 0;
                    return Err(err);
                }
            }
        }
    }
}

/// Streaming [`Read`] adapter that decodes RFC 8878 Zstandard frames block-by-block with a
/// bounded sliding window and no read-ahead past frame boundaries.
///
/// Transient [`io::ErrorKind::Interrupted`] reads are retried automatically, and
/// [`io::ErrorKind::WouldBlock`] preserves the exact decoding phase and partial-read buffer so
/// callers can retry [`Read::read`] without losing data. Non-transient errors latch so subsequent
/// reads keep failing instead of returning EOF.
pub struct Decoder<R> {
    reader: R,
    core: DecoderCore,
}

impl<R: Read> Decoder<R> {
    /// Wraps `reader` using default [`DecodeLimits`] (`128 MiB` window, unbounded output).
    pub fn new(reader: R) -> Self {
        Self::with_limits(reader, DecodeLimits::default())
    }

    /// Wraps `reader`, failing if cumulative decompressed output exceeds `max_output_bytes`.
    pub fn with_limit(reader: R, max_output_bytes: usize) -> Self {
        Self::with_limits(reader, DecodeLimits::new(max_output_bytes))
    }

    /// Wraps `reader`, enforcing `limits`.
    pub fn with_limits(reader: R, limits: DecodeLimits) -> Self {
        Self {
            reader,
            core: DecoderCore::with_limits(limits),
        }
    }

    /// Stops after decoding a single Zstandard frame (skipping any leading skippable frames)
    /// without reading trailing bytes from the inner reader.
    pub fn single_frame(mut self) -> Self {
        self.core.single_frame = true;
        self
    }

    /// Caps the maximum accepted frame window size to `1 << window_log` bytes (or `0` to reset
    /// to the default `128 MiB`). Must be called between frames before reading the next header.
    pub fn window_log_max(&mut self, window_log: u32) -> Result<&mut Self, ZstdError> {
        self.core.window_log_max(window_log)?;
        Ok(self)
    }

    /// Consumes the decoder and returns the underlying reader.
    pub fn into_inner(self) -> R {
        self.reader
    }

    /// Alias for [`Self::into_inner`], returning the underlying reader positioned immediately
    /// after the last consumed frame.
    pub fn finish(self) -> R {
        self.reader
    }
}

impl<R: Read> Read for Decoder<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.core.read_dyn(&mut self.reader, buf)
    }
}

impl<R> fmt::Debug for Decoder<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Decoder").finish_non_exhaustive()
    }
}
