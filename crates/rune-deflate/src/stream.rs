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
    use std::io::{self, Read, Write};

    use alloc::vec::Vec;

    use crate::adler32::Adler32;
    use crate::crc32::Crc32;
    use crate::deflate::{compress_raw_sync_flush_with_scratch, compress_raw_with_scratch};
    use crate::error::DeflateError;
    use crate::gzip::{
        DEFAULT_MAX_CONSECUTIVE_EMPTY_MEMBERS, FLG_FCOMMENT, FLG_FEXTRA, FLG_FHCRC, FLG_FNAME,
        FLG_RESERVED, write_gzip_header,
    };
    use crate::inflate_stream::ZlibInflater;
    use crate::stream::DeflateScratch;
    use crate::zlib::write_zlib_header;

    const DECODER_IN_BUF_CAP: usize = 8_192;
    const MAX_GZIP_HEADER_BYTES: usize = 1_048_576;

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

    #[derive(Clone, Copy)]
    enum DecoderPhase {
        GzipHeader { buf: [u8; 10], len: u8, first: bool },
        GzipExtraLen { buf: [u8; 2], len: u8, flg: u8, hcrc: Option<Crc32> },
        GzipSkipExtra { remaining: u16, flg: u8, hcrc: Option<Crc32> },
        GzipSkipNul { flg: u8, hcrc: Option<Crc32> },
        GzipHcrc { buf: [u8; 2], len: u8, hcrc: Crc32 },
        Inflate { crc: Crc32, member_bytes: u64 },
        GzipTrailer { buf: [u8; 8], len: u8, crc: Crc32, member_bytes: u64 },
        CheckTrailingEof,
        Done,
        Failed(DeflateError),
        FailedIo(io::ErrorKind),
    }

    fn latched_io(kind: io::ErrorKind) -> io::Error {
        io::Error::new(kind, "decoder failed after prior I/O error")
    }

    fn next_gzip_phase(flg: u8, hcrc: Option<Crc32>) -> DecoderPhase {
        if flg & FLG_FEXTRA != 0 {
            DecoderPhase::GzipExtraLen { buf: [0; 2], len: 0, flg: flg & !FLG_FEXTRA, hcrc }
        } else if flg & FLG_FNAME != 0 {
            DecoderPhase::GzipSkipNul { flg: flg & !FLG_FNAME, hcrc }
        } else if flg & FLG_FCOMMENT != 0 {
            DecoderPhase::GzipSkipNul { flg: flg & !FLG_FCOMMENT, hcrc }
        } else if let Some(crc) = hcrc {
            DecoderPhase::GzipHcrc { buf: [0; 2], len: 0, hcrc: crc }
        } else {
            DecoderPhase::Inflate { crc: Crc32::new(), member_bytes: 0 }
        }
    }

    struct DecoderCore {
        format: Format,
        inflater: ZlibInflater,
        in_buf: Vec<u8>,
        in_pos: usize,
        in_len: usize,
        eof: bool,
        empty_members: usize,
        header_seen: usize,
        phase: DecoderPhase,
    }

    impl DecoderCore {
        #[inline(never)]
        fn new(format: Format, max_output_bytes: usize) -> Self {
            let limit = max_output_bytes as u64;
            let (inflater, phase) = match format {
                Format::Raw => (
                    ZlibInflater::new_raw_with_limit(limit),
                    DecoderPhase::Inflate { crc: Crc32::new(), member_bytes: 0 },
                ),
                Format::Zlib => (
                    ZlibInflater::new_with_limit(limit),
                    DecoderPhase::Inflate { crc: Crc32::new(), member_bytes: 0 },
                ),
                Format::Gzip => (
                    ZlibInflater::new_raw_with_limit(limit),
                    DecoderPhase::GzipHeader { buf: [0; 10], len: 0, first: true },
                ),
            };
            Self {
                format,
                inflater,
                in_buf: Vec::new(),
                in_pos: 0,
                in_len: 0,
                eof: false,
                empty_members: 0,
                header_seen: 0,
                phase,
            }
        }

        fn fail(&mut self, err: DeflateError) -> io::Error {
            self.phase = DecoderPhase::Failed(err);
            err.into()
        }

        fn fail_io(&mut self, err: io::Error) -> io::Error {
            self.phase = DecoderPhase::FailedIo(err.kind());
            err
        }

        fn count_header(&mut self, n: usize) -> io::Result<()> {
            self.header_seen = self.header_seen.saturating_add(n);
            if self.header_seen > MAX_GZIP_HEADER_BYTES {
                return Err(self.fail(DeflateError::InvalidHeader));
            }
            Ok(())
        }

        fn copy_header_bytes(&mut self, dst: &mut [u8], len: &mut u8) -> io::Result<()> {
            let start = usize::from(*len);
            let take = (dst.len() - start).min(self.in_len - self.in_pos);
            if take > 0 {
                self.count_header(take)?;
                dst[start..start + take]
                    .copy_from_slice(&self.in_buf[self.in_pos..self.in_pos + take]);
                self.in_pos += take;
                *len += take as u8;
            }
            Ok(())
        }

        fn fill_input(&mut self, reader: &mut dyn Read) -> io::Result<bool> {
            if self.in_pos < self.in_len {
                return Ok(true);
            }
            if self.eof {
                return Ok(false);
            }
            if self.in_buf.is_empty() {
                if self.in_buf.try_reserve_exact(DECODER_IN_BUF_CAP).is_err() {
                    return Err(self.fail(DeflateError::OutOfMemory));
                }
                self.in_buf.resize(DECODER_IN_BUF_CAP, 0);
            }
            self.in_pos = 0;
            self.in_len = 0;
            let requested = self.in_buf.len();
            loop {
                match reader.read(&mut self.in_buf) {
                    Ok(0) => {
                        self.eof = true;
                        return Ok(false);
                    }
                    Ok(n) if n > requested => {
                        return Err(self.fail_io(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "underlying reader returned more bytes than requested",
                        )));
                    }
                    Ok(n) => {
                        self.in_len = n;
                        return Ok(true);
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Err(e),
                    Err(e) => return Err(self.fail_io(e)),
                }
            }
        }

        fn pull_or_eof(
            &mut self,
            reader: &mut dyn Read,
            total_written: usize,
        ) -> io::Result<Option<usize>> {
            if total_written > 0 {
                return Ok(Some(total_written));
            }
            if !self.fill_input(reader)? {
                return Err(self.fail(DeflateError::UnexpectedEof));
            }
            Ok(None)
        }

        #[inline(never)]
        fn read_dyn(&mut self, reader: &mut dyn Read, out: &mut [u8]) -> io::Result<usize> {
            match self.phase {
                DecoderPhase::Failed(err) => return Err(err.into()),
                DecoderPhase::FailedIo(kind) => return Err(latched_io(kind)),
                _ => {}
            }
            if out.is_empty() {
                return Ok(0);
            }
            let mut total_written = 0usize;
            loop {
                match self.phase {
                    DecoderPhase::GzipHeader { mut buf, mut len, first } => {
                        self.copy_header_bytes(&mut buf, &mut len)?;
                        if !first
                            && ((len >= 1 && buf[0] != 0x1f) || (len >= 2 && buf[1] != 0x8b))
                        {
                            return Err(self.fail(DeflateError::TrailingData));
                        }
                        if usize::from(len) < buf.len() {
                            self.phase = DecoderPhase::GzipHeader { buf, len, first };
                            if total_written > 0 {
                                return Ok(total_written);
                            }
                            if !self.fill_input(reader)? {
                                if !first && len == 0 {
                                    self.phase = DecoderPhase::Done;
                                    return Ok(0);
                                }
                                let err = if !first && len == 1 {
                                    DeflateError::TrailingData
                                } else {
                                    DeflateError::UnexpectedEof
                                };
                                return Err(self.fail(err));
                            }
                            continue;
                        }
                        if buf[0] != 0x1f
                            || buf[1] != 0x8b
                            || buf[2] != 8
                            || buf[3] & FLG_RESERVED != 0
                        {
                            return Err(self.fail(DeflateError::InvalidHeader));
                        }
                        if !first {
                            self.inflater.reset_raw_member();
                        }
                        let flg = buf[3];
                        let hcrc = (flg & FLG_FHCRC != 0).then(|| {
                            let mut crc = Crc32::new();
                            crc.update(&buf);
                            crc
                        });
                        self.phase = next_gzip_phase(flg, hcrc);
                    }
                    DecoderPhase::GzipExtraLen { mut buf, mut len, flg, mut hcrc } => {
                        self.copy_header_bytes(&mut buf, &mut len)?;
                        if usize::from(len) < buf.len() {
                            self.phase = DecoderPhase::GzipExtraLen { buf, len, flg, hcrc };
                            if let Some(n) = self.pull_or_eof(reader, total_written)? {
                                return Ok(n);
                            }
                            continue;
                        }
                        if let Some(c) = &mut hcrc {
                            c.update(&buf);
                        }
                        let xlen = u16::from_le_bytes(buf);
                        self.phase = if xlen > 0 {
                            DecoderPhase::GzipSkipExtra { remaining: xlen, flg, hcrc }
                        } else {
                            next_gzip_phase(flg, hcrc)
                        };
                    }
                    DecoderPhase::GzipSkipExtra { mut remaining, flg, mut hcrc } => {
                        let take = usize::from(remaining).min(self.in_len - self.in_pos);
                        if take > 0 {
                            self.count_header(take)?;
                            if let Some(c) = &mut hcrc {
                                c.update(&self.in_buf[self.in_pos..self.in_pos + take]);
                            }
                            self.in_pos += take;
                            remaining -= take as u16;
                        }
                        if remaining > 0 {
                            self.phase = DecoderPhase::GzipSkipExtra { remaining, flg, hcrc };
                            if let Some(n) = self.pull_or_eof(reader, total_written)? {
                                return Ok(n);
                            }
                        } else {
                            self.phase = next_gzip_phase(flg, hcrc);
                        }
                    }
                    DecoderPhase::GzipSkipNul { flg, mut hcrc } => {
                        let avail_len = self.in_len - self.in_pos;
                        let nul =
                            self.in_buf[self.in_pos..self.in_len].iter().position(|&b| b == 0);
                        if let Some(rel) = nul {
                            let take = rel + 1;
                            self.count_header(take)?;
                            if let Some(c) = &mut hcrc {
                                c.update(&self.in_buf[self.in_pos..self.in_pos + take]);
                            }
                            self.in_pos += take;
                            self.phase = next_gzip_phase(flg, hcrc);
                        } else {
                            if avail_len > 0 {
                                self.count_header(avail_len)?;
                                if let Some(c) = &mut hcrc {
                                    c.update(&self.in_buf[self.in_pos..self.in_len]);
                                }
                                self.in_pos = self.in_len;
                            }
                            self.phase = DecoderPhase::GzipSkipNul { flg, hcrc };
                            if let Some(n) = self.pull_or_eof(reader, total_written)? {
                                return Ok(n);
                            }
                        }
                    }
                    DecoderPhase::GzipHcrc { mut buf, mut len, hcrc } => {
                        self.copy_header_bytes(&mut buf, &mut len)?;
                        if usize::from(len) < buf.len() {
                            self.phase = DecoderPhase::GzipHcrc { buf, len, hcrc };
                            if let Some(n) = self.pull_or_eof(reader, total_written)? {
                                return Ok(n);
                            }
                            continue;
                        }
                        if (hcrc.checksum() & 0xffff) as u16 != u16::from_le_bytes(buf) {
                            return Err(self.fail(DeflateError::InvalidHeader));
                        }
                        self.phase = DecoderPhase::Inflate { crc: Crc32::new(), member_bytes: 0 };
                    }
                    DecoderPhase::Inflate { mut crc, mut member_bytes } => {
                        let p = match self.inflater.decompress(
                            &self.in_buf[self.in_pos..self.in_len],
                            &mut out[total_written..],
                        ) {
                            Ok(p) => p,
                            Err(err) => return Err(self.fail(err)),
                        };
                        self.in_pos += p.consumed;
                        if p.written > 0 {
                            if self.format == Format::Gzip {
                                crc.update(&out[total_written..total_written + p.written]);
                                member_bytes = member_bytes.wrapping_add(p.written as u64);
                            }
                            total_written += p.written;
                        }
                        if p.done {
                            self.phase = match self.format {
                                Format::Raw | Format::Zlib => DecoderPhase::CheckTrailingEof,
                                Format::Gzip => DecoderPhase::GzipTrailer {
                                    buf: [0; 8],
                                    len: 0,
                                    crc,
                                    member_bytes,
                                },
                            };
                        } else if total_written == out.len() {
                            self.phase = DecoderPhase::Inflate { crc, member_bytes };
                            return Ok(total_written);
                        } else if p.consumed == 0 && p.written == 0 {
                            self.phase = DecoderPhase::Inflate { crc, member_bytes };
                            if let Some(n) = self.pull_or_eof(reader, total_written)? {
                                return Ok(n);
                            }
                        } else {
                            self.phase = DecoderPhase::Inflate { crc, member_bytes };
                        }
                    }
                    DecoderPhase::GzipTrailer { mut buf, mut len, crc, member_bytes } => {
                        while usize::from(len) < buf.len() {
                            let byte = if let Some(b) = self.inflater.pop_buffered_byte() {
                                b
                            } else if self.in_pos < self.in_len {
                                let b = self.in_buf[self.in_pos];
                                self.in_pos += 1;
                                b
                            } else {
                                break;
                            };
                            buf[usize::from(len)] = byte;
                            len += 1;
                        }
                        if usize::from(len) < buf.len() {
                            self.phase = DecoderPhase::GzipTrailer { buf, len, crc, member_bytes };
                            if let Some(n) = self.pull_or_eof(reader, total_written)? {
                                return Ok(n);
                            }
                            continue;
                        }
                        let expected_crc = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
                        let expected_size = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
                        if crc.checksum() != expected_crc {
                            return Err(self.fail(DeflateError::ChecksumMismatch));
                        }
                        if (member_bytes as u32) != expected_size {
                            return Err(self.fail(DeflateError::LengthMismatch));
                        }
                        if member_bytes == 0 {
                            self.empty_members = self.empty_members.saturating_add(1);
                            if self.empty_members > DEFAULT_MAX_CONSECUTIVE_EMPTY_MEMBERS {
                                return Err(self.fail(DeflateError::TooManyBlocks));
                            }
                        } else {
                            self.empty_members = 0;
                        }
                        self.header_seen = 0;
                        self.phase = DecoderPhase::GzipHeader { buf: [0; 10], len: 0, first: false };
                    }
                    DecoderPhase::CheckTrailingEof => {
                        if self.inflater.buffered_input() > 0 || self.in_pos < self.in_len {
                            return Err(self.fail(DeflateError::TrailingData));
                        }
                        if total_written > 0 {
                            return Ok(total_written);
                        }
                        if !self.fill_input(reader)? {
                            self.phase = DecoderPhase::Done;
                            return Ok(0);
                        }
                        return Err(self.fail(DeflateError::TrailingData));
                    }
                    DecoderPhase::Done => return Ok(total_written),
                    DecoderPhase::Failed(err) => return Err(err.into()),
                    DecoderPhase::FailedIo(kind) => return Err(latched_io(kind)),
                }
            }
        }
    }

    /// Incremental [`Read`] adapter that decompresses a [`Format`] stream with a bounded 8 KiB
    /// input buffer and a configurable output byte cap.
    ///
    /// Preserves the decoder phase and buffered bytes across transient I/O errors (such as
    /// [`io::ErrorKind::WouldBlock`]) so callers can retry [`Read::read`] without losing input;
    /// [`io::ErrorKind::Interrupted`] is retried automatically. Fatal stream and non-transient I/O
    /// errors are latched and returned on subsequent reads.
    pub struct Decoder<R> {
        reader: R,
        core: DecoderCore,
    }

    impl<R: Read> Decoder<R> {
        /// Wraps `reader` using `format` with no explicit output cap.
        pub fn new(reader: R, format: Format) -> Self {
            Self::with_limit(reader, format, usize::MAX)
        }

        /// Wraps `reader` using `format`, failing with `InvalidData` if decompressed output would
        /// exceed `max_output_bytes`.
        pub fn with_limit(reader: R, format: Format, max_output_bytes: usize) -> Self {
            Self { reader, core: DecoderCore::new(format, max_output_bytes) }
        }
    }

    impl<R: Read> Read for Decoder<R> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            self.core.read_dyn(&mut self.reader, out)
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

    #[cold]
    #[inline(never)]
    fn finished_err(msg: &'static str) -> io::Error {
        io::Error::new(io::ErrorKind::BrokenPipe, msg)
    }

    struct EncoderOpen {
        buf: Vec<u8>,
        pending: Vec<u8>,
        pending_pos: usize,
        scratch: DeflateScratch,
        header_written: bool,
        checksum: RunningChecksum,
    }

    struct EncoderCore {
        format: Format,
        level: u8,
        open: Option<EncoderOpen>,
    }

    impl EncoderCore {
        #[inline(never)]
        fn new(format: Format, level: u8) -> Self {
            Self {
                format,
                level: level.min(9),
                open: Some(EncoderOpen {
                    buf: Vec::new(),
                    pending: Vec::new(),
                    pending_pos: 0,
                    scratch: DeflateScratch::new(),
                    header_written: false,
                    checksum: RunningChecksum::for_format(format),
                }),
            }
        }

        #[inline(never)]
        fn finish_dyn(&mut self, writer: &mut dyn Write) -> io::Result<()> {
            let Some(mut open) = self.open.take() else {
                return Err(finished_err("encoder already finished"));
            };
            write_header(self.format, self.level, &mut open.header_written, &mut open.pending);
            open.checksum.update(&open.buf);
            compress_raw_with_scratch(&open.buf, self.level, &mut open.pending, &mut open.scratch);
            open.checksum.write_trailer(&mut open.pending);
            drain_pending(writer, &mut open.pending, &mut open.pending_pos)?;
            writer.flush()
        }

        #[inline(never)]
        fn write_dyn(&mut self, data: &[u8]) -> io::Result<usize> {
            let Some(open) = self.open.as_mut() else {
                return Err(finished_err("write to finished encoder"));
            };
            open.buf.extend_from_slice(data);
            Ok(data.len())
        }

        #[inline(never)]
        fn flush_dyn(&mut self, writer: &mut dyn Write) -> io::Result<()> {
            let Some(open) = self.open.as_mut() else {
                return Err(finished_err("flush on finished encoder"));
            };
            if !open.buf.is_empty() {
                write_header(self.format, self.level, &mut open.header_written, &mut open.pending);
                open.checksum.update(&open.buf);
                compress_raw_sync_flush_with_scratch(
                    &open.buf,
                    self.level,
                    &mut open.pending,
                    &mut open.scratch,
                );
                open.buf.clear();
            }
            drain_pending(writer, &mut open.pending, &mut open.pending_pos)?;
            writer.flush()
        }
    }

    /// [`Write`] adapter that emits a [`Format`] stream.
    ///
    /// Calling [`Write::flush`] emits all buffered bytes as non-final DEFLATE block(s) followed by
    /// a byte-aligned RFC 1951 sync-flush marker (`0x00, 0x00, 0xff, 0xff`), updates the running
    /// checksum, and flushes the inner writer. [`Encoder::finish`] (or best-effort [`Drop`]) emits
    /// the final `BFINAL = 1` block and container trailer.
    pub struct Encoder<W: Write> {
        writer: Option<W>,
        core: EncoderCore,
    }

    impl<W: Write> Encoder<W> {
        /// Creates a new encoder writing compressed `format` output at `level` (`0..=9`).
        pub fn new(writer: W, format: Format, level: u8) -> Self {
            Self { writer: Some(writer), core: EncoderCore::new(format, level) }
        }

        /// Compresses all remaining buffered bytes as `BFINAL = 1`, emits the container trailer,
        /// flushes `writer`, and returns the inner writer.
        pub fn finish(mut self) -> io::Result<W> {
            let Some(mut writer) = self.writer.take() else {
                return Err(finished_err("encoder already finished"));
            };
            self.core.finish_dyn(&mut writer)?;
            Ok(writer)
        }
    }

    impl<W: Write> Write for Encoder<W> {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.core.write_dyn(data)
        }

        fn flush(&mut self) -> io::Result<()> {
            let Some(writer) = self.writer.as_mut() else {
                return Err(finished_err("flush on finished encoder"));
            };
            self.core.flush_dyn(writer)
        }
    }

    impl<W: Write> Drop for Encoder<W> {
        fn drop(&mut self) {
            if let Some(mut writer) = self.writer.take() {
                self.core.finish_dyn(&mut writer).ok();
            }
        }
    }
}

#[cfg(feature = "std")]
pub use io_adapters::{Decoder, Encoder, Format};