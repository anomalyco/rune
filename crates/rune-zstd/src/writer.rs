//! Streaming `std::io::Write` Zstandard encoder with bounded sliding history and retry-safe
//! pending-output draining and finalization.

use alloc::vec::Vec;
use core::{fmt, mem};
use std::io::{self, Write};

use crate::encode::{
    DEFAULT_WINDOW_LOG, EncodeOptions, EncodeScratch, enc_window_for, encode_block,
    write_frame_header,
};
use crate::error::{MAX_BLOCK_SIZE, MAX_WINDOW_LOG, MIN_WINDOW_LOG, ZstdError};
use crate::xxhash64::XxHash64;

#[derive(Clone, Copy)]
enum HeaderState {
    Pending,
    Written {
        effective_window: u64,
        max_block_size: usize,
    },
}

struct OpenEncoder {
    header: HeaderState,
    history: Vec<u8>,
    committed: usize,
    pending: Vec<u8>,
    pending_pos: usize,
    rep: [usize; 3],
    hasher: Option<XxHash64>,
    scratch: EncodeScratch,
}

enum EncoderState {
    Open(OpenEncoder),
    Closing {
        pending: Vec<u8>,
        pending_pos: usize,
    },
    Closed,
    Taken,
}

#[cold]
#[inline(never)]
fn broken_pipe(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, msg)
}

fn drain_pending(
    writer: &mut dyn Write,
    pending: &mut Vec<u8>,
    pos: &mut usize,
) -> io::Result<()> {
    while *pos < pending.len() {
        match writer.write(&pending[*pos..]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "failed to write compressed Zstandard bytes",
                ));
            }
            Ok(n) => *pos += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    pending.clear();
    *pos = 0;
    Ok(())
}

fn flush_retry(writer: &mut dyn Write) -> io::Result<()> {
    loop {
        match writer.flush() {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

fn emit_next_block(
    st: &mut OpenEncoder,
    options: EncodeOptions,
    count: usize,
    last: bool,
) {
    let effective_window = match st.header {
        HeaderState::Pending => {
            let content_size = if last {
                Some((st.history.len() - st.committed) as u64)
            } else {
                None
            };
            let (eff_win, max_blk) = write_frame_header(
                &mut st.pending,
                content_size,
                options.window_log,
                options.checksum,
            );
            st.header = HeaderState::Written {
                effective_window: eff_win,
                max_block_size: max_blk,
            };
            if options.checksum && st.hasher.is_none() {
                st.hasher = Some(XxHash64::new(0));
            }
            eff_win
        }
        HeaderState::Written {
            effective_window, ..
        } => effective_window,
    };
    let end = st.committed + count;
    if let Some(ref mut h) = st.hasher {
        h.update(&st.history[st.committed..end]);
    }
    encode_block(
        &st.history,
        st.committed,
        end,
        last,
        options.level,
        effective_window,
        &mut st.rep,
        &mut st.scratch,
        &mut st.pending,
    );
    st.committed = end;
    let enc_win = enc_window_for(options.level, effective_window);
    if !last && st.committed >= enc_win * 2 {
        let drop_n = (st.committed - enc_win) & !(enc_win - 1);
        if drop_n > 0 {
            st.history.copy_within(drop_n.., 0);
            st.history.truncate(st.history.len() - drop_n);
            st.committed -= drop_n;
            st.scratch.slide(drop_n as u32);
        }
    }
}

struct EncoderCore {
    options: EncodeOptions,
    state: EncoderState,
}

impl EncoderCore {
    #[inline(never)]
    fn with_options(options: EncodeOptions) -> Self {
        Self {
            options,
            state: EncoderState::Open(OpenEncoder {
                header: HeaderState::Pending,
                history: Vec::new(),
                committed: 0,
                pending: Vec::new(),
                pending_pos: 0,
                rep: [1, 4, 8],
                hasher: None,
                scratch: EncodeScratch::new(),
            }),
        }
    }

    #[inline(never)]
    fn window_log(&mut self, window_log: u32) -> Result<(), ZstdError> {
        let EncoderState::Open(ref st) = self.state else {
            return Err(ZstdError::InvalidParameter);
        };
        if !matches!(st.header, HeaderState::Pending) || !st.history.is_empty() {
            return Err(ZstdError::InvalidParameter);
        }
        if window_log == 0 {
            self.options.window_log = DEFAULT_WINDOW_LOG;
        } else if window_log < MIN_WINDOW_LOG || window_log > MAX_WINDOW_LOG {
            return Err(ZstdError::InvalidParameter);
        } else {
            self.options.window_log = window_log;
        }
        Ok(())
    }

    #[inline(never)]
    fn include_checksum(&mut self, enabled: bool) -> Result<(), ZstdError> {
        let EncoderState::Open(ref st) = self.state else {
            return Err(ZstdError::InvalidParameter);
        };
        if !matches!(st.header, HeaderState::Pending) {
            return Err(ZstdError::InvalidParameter);
        }
        self.options.checksum = enabled;
        Ok(())
    }

    #[inline(never)]
    fn try_finish_dyn(&mut self, writer: &mut dyn Write) -> io::Result<()> {
        if matches!(self.state, EncoderState::Open(_)) {
            let max_chunk = self.max_chunk_size();
            let EncoderState::Open(mut st) = mem::replace(&mut self.state, EncoderState::Taken)
            else {
                unreachable!();
            };
            let max_blk = match st.header {
                HeaderState::Pending => max_chunk,
                HeaderState::Written { max_block_size, .. } => max_block_size,
            };
            while st.history.len() - st.committed > max_blk && max_blk > 0 {
                emit_next_block(&mut st, self.options, max_blk, false);
            }
            let rem = st.history.len() - st.committed;
            emit_next_block(&mut st, self.options, rem, true);
            if let Some(h) = st.hasher.take() {
                st.pending.extend_from_slice(&h.checksum().to_le_bytes());
            }
            self.state = EncoderState::Closing {
                pending: st.pending,
                pending_pos: st.pending_pos,
            };
        }
        match &mut self.state {
            EncoderState::Closing {
                pending,
                pending_pos,
            } => {
                drain_pending(writer, pending, pending_pos)?;
                flush_retry(writer)?;
                self.state = EncoderState::Closed;
                Ok(())
            }
            EncoderState::Closed => Ok(()),
            EncoderState::Taken | EncoderState::Open(_) => {
                Err(broken_pipe("encoder already finished"))
            }
        }
    }

    #[inline(never)]
    fn write_dyn(&mut self, writer: &mut dyn Write, data: &[u8]) -> io::Result<usize> {
        let max_blk = self.max_chunk_size();
        let EncoderState::Open(ref mut st) = self.state else {
            return Err(broken_pipe("write to finished encoder"));
        };
        drain_pending(writer, &mut st.pending, &mut st.pending_pos)?;
        if data.is_empty() {
            return Ok(0);
        }
        while st.history.len() - st.committed >= max_blk {
            emit_next_block(st, self.options, max_blk, false);
            drain_pending(writer, &mut st.pending, &mut st.pending_pos)?;
        }
        let space = max_blk - (st.history.len() - st.committed);
        let take = data.len().min(space);
        st.history.extend_from_slice(&data[..take]);
        Ok(take)
    }

    #[inline(never)]
    fn flush_dyn(&mut self, writer: &mut dyn Write) -> io::Result<()> {
        if matches!(self.state, EncoderState::Closing { .. }) {
            return self.try_finish_dyn(writer);
        }
        let max_blk = self.max_chunk_size();
        let EncoderState::Open(ref mut st) = self.state else {
            return Err(broken_pipe("flush on finished encoder"));
        };
        while st.history.len() > st.committed {
            let take = (st.history.len() - st.committed).min(max_blk);
            emit_next_block(st, self.options, take, false);
        }
        drain_pending(writer, &mut st.pending, &mut st.pending_pos)?;
        flush_retry(writer)
    }

    fn needs_finish(&self) -> bool {
        matches!(
            self.state,
            EncoderState::Open(_) | EncoderState::Closing { .. }
        )
    }

    fn max_chunk_size(&self) -> usize {
        let wlog = self.options.window_log.clamp(MIN_WINDOW_LOG, MAX_WINDOW_LOG);
        MAX_BLOCK_SIZE.min(1usize << wlog.min(20))
    }
}

/// Streaming [`Write`] adapter that emits a single RFC 8878 Zstandard frame.
///
/// For non-blocking writers, call [`Self::try_finish`] repeatedly until it returns `Ok(())` (it
/// retains pending trailer bytes across [`io::ErrorKind::WouldBlock`] without duplicating the
/// final block or consuming `self`), then call [`Self::finish`] to recover the inner writer.
pub struct Encoder<W: Write> {
    writer: Option<W>,
    core: EncoderCore,
}

impl<W: Write> Encoder<W> {
    /// Creates a new streaming encoder writing to `writer` at `level`.
    pub fn new(writer: W, level: i32) -> Self {
        Self::with_options(writer, EncodeOptions::new(level))
    }

    /// Creates a new streaming encoder writing to `writer` with `options`.
    pub fn with_options(writer: W, options: EncodeOptions) -> Self {
        Self {
            writer: Some(writer),
            core: EncoderCore::with_options(options),
        }
    }

    /// Sets the frame `window_log` (`10..=31`, or `0` for [`DEFAULT_WINDOW_LOG`]).
    ///
    /// Must be called before any bytes are written or flushed.
    pub fn window_log(&mut self, window_log: u32) -> Result<&mut Self, ZstdError> {
        self.core.window_log(window_log)?;
        Ok(self)
    }

    /// Enables or disables the trailing 32-bit `xxHash64` content checksum.
    ///
    /// Must be called before the frame header has been emitted.
    pub fn include_checksum(&mut self, enabled: bool) -> Result<&mut Self, ZstdError> {
        self.core.include_checksum(enabled)?;
        Ok(self)
    }

    /// Emits the final block and optional content checksum once, then drains and flushes pending
    /// output without consuming `self`.
    ///
    /// Safe to retry after [`io::ErrorKind::WouldBlock`]; [`io::ErrorKind::Interrupted`] is
    /// retried automatically. Idempotent once the frame has finished flushing.
    pub fn try_finish(&mut self) -> io::Result<()> {
        let Some(writer) = self.writer.as_mut() else {
            return Err(broken_pipe("encoder already finished"));
        };
        self.core.try_finish_dyn(writer)
    }

    /// Finalizes the frame (if not already finalized via [`Self::try_finish`]), flushes the inner
    /// writer, and returns it.
    pub fn finish(mut self) -> io::Result<W> {
        self.try_finish()?;
        match (
            mem::replace(&mut self.core.state, EncoderState::Taken),
            self.writer.take(),
        ) {
            (EncoderState::Closed, Some(writer)) => Ok(writer),
            _ => Err(broken_pipe("encoder already finished")),
        }
    }
}

impl<W: Write> Write for Encoder<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let Some(writer) = self.writer.as_mut() else {
            return Err(broken_pipe("write to finished encoder"));
        };
        self.core.write_dyn(writer, data)
    }

    fn flush(&mut self) -> io::Result<()> {
        let Some(writer) = self.writer.as_mut() else {
            return Err(broken_pipe("flush on finished encoder"));
        };
        self.core.flush_dyn(writer)
    }
}

impl<W: Write> Drop for Encoder<W> {
    fn drop(&mut self) {
        if self.core.needs_finish() {
            self.try_finish().ok();
        }
    }
}

impl<W: Write> fmt::Debug for Encoder<W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Encoder").finish_non_exhaustive()
    }
}
