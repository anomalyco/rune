//! Optional `std::io::Read` adapter for RFC 7932 Brotli decompression.

use alloc::vec::Vec;
use core::mem;
use std::io::{self, Read};

use crate::decode::decompress_limit;
use crate::error::{BrotliError, DEFAULT_MAX_COMPRESSED_BYTES, DEFAULT_MAX_OUTPUT_BYTES};

const DEFAULT_CHUNK_SIZE: usize = 4_096;
const MAX_STACK_CHUNK_SIZE: usize = 8_192;
const OVERREAD_ERROR_MSG: &str = "underlying reader returned more bytes than requested";
const FAILED_IO_ERROR_MSG: &str = "Brotli input reader failed with invalid data";

#[derive(Debug)]
enum State {
    ReadingInput { compressed: Vec<u8> },
    ReadingOutput { out: Vec<u8>, pos: usize },
    Done,
    Failed(BrotliError),
    FailedIo(io::ErrorKind),
}

enum ReadOutcome {
    Eof,
    Failed(BrotliError),
    Io(io::Error),
}

/// [`Read`] adapter that decompresses a **finite** RFC 7932 Brotli stream with strict input and
/// output byte limits.
///
/// # Buffering model
///
/// Unlike an incremental ring-buffer decoder, `Decompressor` buffers the full compressed stream
/// from the inner reader up to `max_compressed_bytes` (default [`DEFAULT_MAX_COMPRESSED_BYTES`],
/// 64 MiB), decompresses it via [`decompress_limit`] up to `max_output_bytes` (default
/// [`DEFAULT_MAX_OUTPUT_BYTES`], 64 MiB), and then serves decoded bytes incrementally on
/// subsequent [`Read::read`] calls. It is intended for finite payloads such as WOFF2 font streams;
/// callers that already hold the compressed bytes in memory with a known `totalUncompressedSize`
/// can call [`decompress_limit`] directly to avoid the extra input copy.
///
/// # Error and allocation handling
///
/// - [`io::ErrorKind::Interrupted`] is retried automatically.
/// - Transient reader errors (such as [`io::ErrorKind::WouldBlock`]) are returned immediately
///   while preserving all buffered compressed bytes so the caller can retry [`Read::read`].
///   Non-transient [`io::ErrorKind::InvalidData`] errors (including an underlying reader reporting
///   more bytes than the requested buffer length) enter a terminal failed state.
/// - Compressed buffer capacity is reserved with `Vec::try_reserve_exact` **before** calling
///   [`Read::read`]; if reservation, either size limit, or decoding fails, the adapter enters a
///   terminal failed state so subsequent calls keep returning that error without silently skipping
///   a consumed chunk.
#[derive(Debug)]
pub struct Decompressor<R> {
    reader: R,
    buffer_size: usize,
    max_output_bytes: usize,
    max_compressed_bytes: usize,
    state: State,
}

#[inline]
const fn default_compressed_limit(max_output_bytes: usize) -> usize {
    max_output_bytes
        .saturating_add(max_output_bytes / 16)
        .saturating_add(64 * 1024)
}

impl<R> Decompressor<R> {
    /// Wraps `reader` with a read-chunk hint `buffer_size` (matching
    /// `brotli_decompressor::Decompressor::new`) and default bounded limits of
    /// [`DEFAULT_MAX_OUTPUT_BYTES`] (64 MiB) decoded output and [`DEFAULT_MAX_COMPRESSED_BYTES`]
    /// (64 MiB) buffered compressed input.
    pub fn new(reader: R, buffer_size: usize) -> Self {
        Self::with_limits(
            reader,
            buffer_size,
            DEFAULT_MAX_OUTPUT_BYTES,
            DEFAULT_MAX_COMPRESSED_BYTES,
        )
    }

    /// Wraps `reader` with a read-chunk hint `buffer_size` and an explicit decoded-output cap
    /// `max_output_bytes`.
    ///
    /// Also bounds buffered compressed input to `max_output_bytes + max_output_bytes / 16 + 64 KiB`
    /// (saturating) so an unbounded or incompressible stream cannot grow memory without bound; use
    /// [`Self::with_limits`] to set both caps independently.
    pub fn with_limit(reader: R, buffer_size: usize, max_output_bytes: usize) -> Self {
        Self::with_limits(
            reader,
            buffer_size,
            max_output_bytes,
            default_compressed_limit(max_output_bytes),
        )
    }

    /// Wraps `reader` with a read-chunk hint `buffer_size` and explicit independent caps on
    /// decoded output (`max_output_bytes`) and buffered compressed input (`max_compressed_bytes`).
    pub fn with_limits(
        reader: R,
        buffer_size: usize,
        max_output_bytes: usize,
        max_compressed_bytes: usize,
    ) -> Self {
        Self {
            reader,
            buffer_size,
            max_output_bytes,
            max_compressed_bytes,
            state: State::ReadingInput {
                compressed: Vec::new(),
            },
        }
    }

    /// Returns a shared reference to the underlying reader.
    pub fn get_ref(&self) -> &R {
        &self.reader
    }

    /// Returns a mutable reference to the underlying reader.
    pub fn get_mut(&mut self) -> &mut R {
        &mut self.reader
    }

    /// Consumes the adapter and returns the underlying reader.
    pub fn into_inner(self) -> R {
        self.reader
    }
}

fn read_all_bounded<R: Read>(
    reader: &mut R,
    compressed: &mut Vec<u8>,
    buffer_size: usize,
    max_compressed_bytes: usize,
) -> ReadOutcome {
    let mut tmp = [0u8; MAX_STACK_CHUNK_SIZE];
    let chunk_len = if buffer_size == 0 {
        DEFAULT_CHUNK_SIZE
    } else {
        buffer_size.min(tmp.len())
    };
    loop {
        let remaining = max_compressed_bytes.saturating_sub(compressed.len());
        if remaining == 0 {
            let mut probe = [0u8; 1];
            match reader.read(&mut probe) {
                Ok(0) => return ReadOutcome::Eof,
                Ok(n) if n > probe.len() => {
                    return ReadOutcome::Io(io::Error::new(
                        io::ErrorKind::InvalidData,
                        OVERREAD_ERROR_MSG,
                    ));
                }
                Ok(_) => {
                    return ReadOutcome::Failed(BrotliError::InputLimitExceeded {
                        limit: max_compressed_bytes,
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return ReadOutcome::Io(e),
            }
        }
        let want = chunk_len.min(remaining);
        if compressed.capacity() - compressed.len() < want {
            let grow = compressed.capacity().max(chunk_len).min(remaining);
            let reserved = compressed.try_reserve_exact(grow).is_ok()
                || (grow > want && compressed.try_reserve_exact(want).is_ok());
            if !reserved {
                return ReadOutcome::Failed(BrotliError::OutOfMemory);
            }
        }
        match reader.read(&mut tmp[..want]) {
            Ok(0) => return ReadOutcome::Eof,
            Ok(n) if n > want => {
                return ReadOutcome::Io(io::Error::new(
                    io::ErrorKind::InvalidData,
                    OVERREAD_ERROR_MSG,
                ));
            }
            Ok(n) => compressed.extend_from_slice(&tmp[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return ReadOutcome::Io(e),
        }
    }
}

impl<R: Read> Read for Decompressor<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            match &mut self.state {
                State::ReadingInput { compressed } => {
                    match read_all_bounded(
                        &mut self.reader,
                        compressed,
                        self.buffer_size,
                        self.max_compressed_bytes,
                    ) {
                        ReadOutcome::Eof => {}
                        ReadOutcome::Failed(err) => {
                            self.state = State::Failed(err);
                            return Err(err.into());
                        }
                        ReadOutcome::Io(err) => {
                            if err.kind() == io::ErrorKind::InvalidData {
                                self.state = State::FailedIo(err.kind());
                            }
                            return Err(err);
                        }
                    }
                    let State::ReadingInput { compressed } =
                        mem::replace(&mut self.state, State::Done)
                    else {
                        unreachable!();
                    };
                    match decompress_limit(&compressed, self.max_output_bytes) {
                        Ok(out) => {
                            if out.is_empty() {
                                return Ok(0);
                            }
                            self.state = State::ReadingOutput { out, pos: 0 };
                        }
                        Err(err) => {
                            self.state = State::Failed(err);
                            return Err(err.into());
                        }
                    }
                }
                State::ReadingOutput { out, pos } => {
                    let n = buf.len().min(out.len() - *pos);
                    buf[..n].copy_from_slice(&out[*pos..*pos + n]);
                    *pos += n;
                    if *pos == out.len() {
                        self.state = State::Done;
                    }
                    return Ok(n);
                }
                State::Done => return Ok(0),
                State::Failed(err) => return Err((*err).into()),
                State::FailedIo(kind) => return Err(io::Error::new(*kind, FAILED_IO_ERROR_MSG)),
            }
        }
    }
}
