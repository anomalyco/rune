//! Reusable scratch buffers for zero-allocation steady-state inflate/deflate, plus optional
//! `std::io::{Read, Write}` framing adapters.

use alloc::vec::Vec;

use crate::deflate::{BLOCK_TOKEN_LIMIT, HASH_SIZE, NONE, WINDOW_SIZE};
use crate::huffman::HuffmanTable;
use crate::tables::{MAX_DIST_HEADER_SYMS, MAX_DIST_SYMS, MAX_LITLEN_SYMS};

/// Reusable scratch storage for decompression.
///
/// Passing the same `InflateScratch` to `*_with_scratch` functions reuses its dynamic Huffman
/// lookup table allocations across calls without heap churn after warmup.
#[derive(Clone, Debug)]
pub struct InflateScratch {
    pub(crate) litlen: HuffmanTable,
    pub(crate) dist: HuffmanTable,
    pub(crate) cl: HuffmanTable,
    pub(crate) code_lens: [u8; MAX_LITLEN_SYMS + MAX_DIST_HEADER_SYMS],
}

impl Default for InflateScratch {
    fn default() -> Self {
        Self::new()
    }
}

impl InflateScratch {
    /// Creates an empty scratch buffer (allocates nothing until the first dynamic Huffman block).
    pub fn new() -> Self {
        Self {
            litlen: HuffmanTable::default(),
            dist: HuffmanTable::default(),
            cl: HuffmanTable::default(),
            code_lens: [0u8; MAX_LITLEN_SYMS + MAX_DIST_HEADER_SYMS],
        }
    }

    /// Clears logical table contents while retaining backing capacities.
    pub fn clear(&mut self) {
        self.litlen.clear();
        self.dist.clear();
        self.cl.clear();
    }
}

/// Reusable scratch storage for compression.
///
/// Passing the same `DeflateScratch` to `*_with_scratch` functions reuses its LZ77 hash chains,
/// token buffer, and RLE code-length buffers without heap churn after warmup.
#[derive(Clone, Debug)]
pub struct DeflateScratch {
    pub(crate) head: Vec<u32>,
    pub(crate) prev: Vec<u32>,
    pub(crate) tokens: Vec<u32>,
    pub(crate) litlen_freq: [u32; MAX_LITLEN_SYMS],
    pub(crate) dist_freq: [u32; MAX_DIST_SYMS],
    pub(crate) cl_rle: Vec<u8>,
    pub(crate) cl_extra: Vec<u8>,
}

impl Default for DeflateScratch {
    fn default() -> Self {
        Self::new()
    }
}

impl DeflateScratch {
    /// Creates an empty scratch buffer (allocates nothing until the first level `1..=9` call).
    pub fn new() -> Self {
        Self {
            head: Vec::new(),
            prev: Vec::new(),
            tokens: Vec::new(),
            litlen_freq: [0u32; MAX_LITLEN_SYMS],
            dist_freq: [0u32; MAX_DIST_SYMS],
            cl_rle: Vec::new(),
            cl_extra: Vec::new(),
        }
    }

    /// Clears buffered state while retaining backing capacities.
    pub fn clear(&mut self) {
        self.reset_block();
        self.head.fill(NONE);
        self.prev.fill(NONE);
    }

    pub(crate) fn prepare_lz77(&mut self) {
        if self.head.len() != HASH_SIZE {
            self.head.resize(HASH_SIZE, NONE);
        } else {
            self.head.fill(NONE);
        }
        if self.prev.len() != WINDOW_SIZE {
            self.prev.resize(WINDOW_SIZE, NONE);
        } else {
            self.prev.fill(NONE);
        }
        self.reset_block();
        if self.tokens.capacity() < BLOCK_TOKEN_LIMIT {
            self.tokens.reserve_exact(BLOCK_TOKEN_LIMIT);
        }
    }

    #[inline]
    pub(crate) fn reset_block(&mut self) {
        self.tokens.clear();
        self.litlen_freq.fill(0);
        self.dist_freq.fill(0);
    }
}

#[cfg(feature = "std")]
mod io_adapters {
    use core::mem;
    use std::io::{self, Read, Write};

    use alloc::vec::Vec;

    use crate::adler32::Adler32;
    use crate::crc32::Crc32;
    use crate::deflate::{compress_raw_sync_flush_with_scratch, compress_raw_with_scratch};
    use crate::gzip::{decompress_gzip_with_scratch, write_gzip_header};
    use crate::inflate::{decompress_raw_with_scratch, initial_buffer};
    use crate::stream::{DeflateScratch, InflateScratch};
    use crate::zlib::{decompress_zlib_with_scratch, write_zlib_header};

    /// Framing format handled by [`Decoder`] and [`Encoder`].
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Format {
        /// Raw RFC 1951 DEFLATE stream.
        Raw,
        /// RFC 1950 zlib stream.
        Zlib,
        /// RFC 1952 gzip stream (including concatenated multi-member input on decode).
        Gzip,
    }

    enum DecoderState<R> {
        ReadingInput {
            reader: R,
            compressed: Vec<u8>,
            scratch: InflateScratch,
        },
        ReadingOutput {
            out: Vec<u8>,
            pos: usize,
        },
        Done,
    }

    /// [`Read`] adapter that decompresses a [`Format`] stream with a configurable output byte cap.
    ///
    /// Preserves the inner reader and accumulated compressed bytes across transient I/O errors
    /// (such as [`io::ErrorKind::WouldBlock`]) so callers can retry [`Read::read`] without losing
    /// input; [`io::ErrorKind::Interrupted`] is retried automatically.
    pub struct Decoder<R> {
        format: Format,
        max_output_bytes: usize,
        state: DecoderState<R>,
    }

    impl<R: Read> Decoder<R> {
        /// Wraps `reader` using `format` with no explicit output cap.
        pub fn new(reader: R, format: Format) -> Self {
            Self::with_limit(reader, format, usize::MAX)
        }

        /// Wraps `reader` using `format`, failing with `InvalidData` if decompressed output would
        /// exceed `max_output_bytes`.
        pub fn with_limit(reader: R, format: Format, max_output_bytes: usize) -> Self {
            Self {
                format,
                max_output_bytes,
                state: DecoderState::ReadingInput {
                    reader,
                    compressed: Vec::new(),
                    scratch: InflateScratch::new(),
                },
            }
        }
    }

    impl<R: Read> Read for Decoder<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            loop {
                match &mut self.state {
                    DecoderState::ReadingInput {
                        reader, compressed, ..
                    } => {
                        let mut tmp = [0u8; 8_192];
                        loop {
                            match reader.read(&mut tmp) {
                                Ok(0) => break,
                                Ok(n) => compressed.extend_from_slice(&tmp[..n]),
                                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                                Err(e) => return Err(e),
                            }
                        }
                        let DecoderState::ReadingInput {
                            compressed,
                            mut scratch,
                            ..
                        } = mem::replace(&mut self.state, DecoderState::Done)
                        else {
                            unreachable!();
                        };
                        let mut out = initial_buffer(compressed.len(), self.max_output_bytes);
                        let res = match self.format {
                            Format::Raw => decompress_raw_with_scratch(
                                &compressed,
                                &mut out,
                                self.max_output_bytes,
                                &mut scratch,
                            )
                            .map(|_| ()),
                            Format::Zlib => decompress_zlib_with_scratch(
                                &compressed,
                                &mut out,
                                self.max_output_bytes,
                                &mut scratch,
                            )
                            .and_then(|n| {
                                if n == compressed.len() {
                                    Ok(())
                                } else {
                                    Err(crate::DeflateError::TrailingData)
                                }
                            }),
                            Format::Gzip => decompress_gzip_with_scratch(
                                &compressed,
                                &mut out,
                                self.max_output_bytes,
                                &mut scratch,
                            )
                            .map(|_| ()),
                        };
                        res?;
                        if out.is_empty() {
                            return Ok(0);
                        }
                        self.state = DecoderState::ReadingOutput { out, pos: 0 };
                    }
                    DecoderState::ReadingOutput { out, pos } => {
                        let n = buf.len().min(out.len() - *pos);
                        buf[..n].copy_from_slice(&out[*pos..*pos + n]);
                        *pos += n;
                        if *pos == out.len() {
                            self.state = DecoderState::Done;
                        }
                        return Ok(n);
                    }
                    DecoderState::Done => return Ok(0),
                }
            }
        }
    }

    enum RunningChecksum {
        None,
        Adler(Adler32),
        Crc { crc: Crc32, len: u32 },
    }

    impl RunningChecksum {
        fn for_format(format: Format) -> Self {
            match format {
                Format::Raw => Self::None,
                Format::Zlib => Self::Adler(Adler32::new()),
                Format::Gzip => Self::Crc {
                    crc: Crc32::new(),
                    len: 0,
                },
            }
        }

        fn update(&mut self, data: &[u8]) {
            match self {
                Self::None => {}
                Self::Adler(h) => h.update(data),
                Self::Crc { crc, len } => {
                    crc.update(data);
                    *len = len.wrapping_add(data.len() as u32);
                }
            }
        }

        fn write_trailer(&self, out: &mut Vec<u8>) {
            match self {
                Self::None => {}
                Self::Adler(h) => out.extend_from_slice(&h.checksum().to_be_bytes()),
                Self::Crc { crc, len } => {
                    out.extend_from_slice(&crc.checksum().to_le_bytes());
                    out.extend_from_slice(&len.to_le_bytes());
                }
            }
        }
    }

    fn drain_pending<W: Write>(
        writer: &mut W,
        pending: &mut Vec<u8>,
        pos: &mut usize,
    ) -> io::Result<()> {
        while *pos < pending.len() {
            match writer.write(&pending[*pos..]) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "failed to write compressed bytes",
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

    fn write_header(format: Format, level: u8, header_written: &mut bool, out: &mut Vec<u8>) {
        if !*header_written {
            match format {
                Format::Raw => {}
                Format::Zlib => write_zlib_header(level, out),
                Format::Gzip => write_gzip_header(level, out),
            }
            *header_written = true;
        }
    }

    enum EncoderState<W> {
        Open {
            writer: W,
            buf: Vec<u8>,
            pending: Vec<u8>,
            pending_pos: usize,
            scratch: DeflateScratch,
            header_written: bool,
            checksum: RunningChecksum,
        },
        Finished,
    }

    /// [`Write`] adapter that emits a [`Format`] stream.
    ///
    /// Calling [`Write::flush`] emits all buffered bytes as non-final DEFLATE block(s) followed by
    /// a byte-aligned RFC 1951 sync-flush marker (`0x00, 0x00, 0xff, 0xff`), updates the running
    /// checksum, and flushes the inner writer. [`Encoder::finish`] (or best-effort [`Drop`]) emits
    /// the final `BFINAL = 1` block and container trailer.
    pub struct Encoder<W: Write> {
        format: Format,
        level: u8,
        state: EncoderState<W>,
    }

    impl<W: Write> Encoder<W> {
        /// Creates a new encoder writing compressed `format` output at `level` (`0..=9`).
        pub fn new(writer: W, format: Format, level: u8) -> Self {
            Self {
                format,
                level: level.min(9),
                state: EncoderState::Open {
                    writer,
                    buf: Vec::new(),
                    pending: Vec::new(),
                    pending_pos: 0,
                    scratch: DeflateScratch::new(),
                    header_written: false,
                    checksum: RunningChecksum::for_format(format),
                },
            }
        }

        /// Compresses all remaining buffered bytes as `BFINAL = 1`, emits the container trailer,
        /// flushes `writer`, and returns the inner writer.
        pub fn finish(mut self) -> io::Result<W> {
            self.finish_inner()
        }

        fn finish_inner(&mut self) -> io::Result<W> {
            match mem::replace(&mut self.state, EncoderState::Finished) {
                EncoderState::Open {
                    mut writer,
                    buf,
                    mut pending,
                    mut pending_pos,
                    mut scratch,
                    mut header_written,
                    mut checksum,
                } => {
                    write_header(self.format, self.level, &mut header_written, &mut pending);
                    checksum.update(&buf);
                    compress_raw_with_scratch(&buf, self.level, &mut pending, &mut scratch);
                    checksum.write_trailer(&mut pending);
                    drain_pending(&mut writer, &mut pending, &mut pending_pos)?;
                    writer.flush()?;
                    Ok(writer)
                }
                EncoderState::Finished => Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "encoder already finished",
                )),
            }
        }
    }

    impl<W: Write> Write for Encoder<W> {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            match &mut self.state {
                EncoderState::Open { buf, .. } => {
                    buf.extend_from_slice(data);
                    Ok(data.len())
                }
                EncoderState::Finished => Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "write to finished encoder",
                )),
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            match &mut self.state {
                EncoderState::Open {
                    writer,
                    buf,
                    pending,
                    pending_pos,
                    scratch,
                    header_written,
                    checksum,
                } => {
                    if !buf.is_empty() {
                        write_header(self.format, self.level, header_written, pending);
                        checksum.update(buf);
                        compress_raw_sync_flush_with_scratch(buf, self.level, pending, scratch);
                        buf.clear();
                    }
                    drain_pending(writer, pending, pending_pos)?;
                    writer.flush()
                }
                EncoderState::Finished => Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "flush on finished encoder",
                )),
            }
        }
    }

    impl<W: Write> Drop for Encoder<W> {
        fn drop(&mut self) {
            if matches!(self.state, EncoderState::Open { .. }) {
                self.finish_inner().ok();
            }
        }
    }
}

#[cfg(feature = "std")]
pub use io_adapters::{Decoder, Encoder, Format};