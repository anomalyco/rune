//! Streaming RFC 9112 section 7.1 chunked transfer-coding `Read` adapter.

use std::fmt;
use std::io::{self, Read};

use crate::headers::{is_field_value_byte, is_ows, is_tchar};

/// Default maximum byte length of a single chunk-size line or trailer line (including `\r\n`).
pub const DEFAULT_MAX_CHUNK_LINE_BYTES: usize = 8 * 1024;

/// Default maximum total byte length of the terminating trailer section (including final `\r\n`).
pub const DEFAULT_MAX_TRAILER_BYTES: usize = 64 * 1024;

const INLINE_BUF_SIZE: usize = 512;

/// Explicit byte-level decoding state for [`ChunkedReader`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    SizeStart,
    SizeDigits { value: u64, len: usize },
    SizeBws { value: u64, len: usize },
    SizeExtNameStart { value: u64, len: usize },
    SizeExtName { value: u64, len: usize },
    SizeExtAfterName { value: u64, len: usize },
    SizeExtValStart { value: u64, len: usize },
    SizeExtToken { value: u64, len: usize },
    SizeExtQuoted { value: u64, len: usize },
    SizeExtQuotedEscape { value: u64, len: usize },
    SizeExtAfterQuoted { value: u64, len: usize },
    SizeLf { value: u64, len: usize },
    Data { remaining: u64 },
    DataCr,
    DataLf,
    TrailerLineStart { total: usize },
    TrailerName { total: usize, line_len: usize },
    TrailerValue { total: usize, line_len: usize },
    TrailerLineLf { total: usize, line_len: usize },
    TrailerEndLf { total: usize },
    Done,
    Failed,
}

/// Streaming decoder for HTTP/1.1 `Transfer-Encoding: chunked` payloads.
///
/// - Allocates zero heap memory; uses a small inline buffer for framing bytes and reads chunk
///   payload bytes directly into the caller's slice once buffered framing bytes are drained.
/// - Skips validated chunk extensions and optional trailer header lines, enforcing configurable
///   per-line and total-trailer byte limits.
/// - Preserves `io::ErrorKind::WouldBlock` and `io::ErrorKind::Interrupted` from the inner reader
///   without advancing or corrupting decoder state, so callers can retry `read` cleanly.
pub struct ChunkedReader<R> {
    inner: R,
    state: State,
    buf: [u8; INLINE_BUF_SIZE],
    pos: usize,
    cap: usize,
    max_chunk_line_bytes: usize,
    max_trailer_bytes: usize,
}

impl<R> fmt::Debug for ChunkedReader<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChunkedReader")
            .field("state", &self.state)
            .field("buffered", &(self.cap - self.pos))
            .field("max_chunk_line_bytes", &self.max_chunk_line_bytes)
            .field("max_trailer_bytes", &self.max_trailer_bytes)
            .finish()
    }
}

impl<R> ChunkedReader<R> {
    /// Creates a decoder with [`DEFAULT_MAX_CHUNK_LINE_BYTES`] and [`DEFAULT_MAX_TRAILER_BYTES`].
    pub fn new(inner: R) -> Self {
        Self::with_limits(
            inner,
            DEFAULT_MAX_CHUNK_LINE_BYTES,
            DEFAULT_MAX_TRAILER_BYTES,
        )
    }

    /// Creates a decoder with explicit per-line and total-trailer byte limits.
    pub fn with_limits(
        inner: R,
        max_chunk_line_bytes: usize,
        max_trailer_bytes: usize,
    ) -> Self {
        Self {
            inner,
            state: State::SizeStart,
            buf: [0u8; INLINE_BUF_SIZE],
            pos: 0,
            cap: 0,
            max_chunk_line_bytes,
            max_trailer_bytes,
        }
    }

    /// Returns `true` once the terminating `0`-size chunk and final trailer `\r\n` are consumed.
    pub fn is_done(&self) -> bool {
        self.state == State::Done
    }

    /// Returns a mutable reference to the underlying reader.
    pub(crate) fn get_mut(&mut self) -> &mut R {
        &mut self.inner
    }

    /// Consumes the adapter and returns the underlying reader.
    pub fn into_inner(self) -> R {
        self.inner
    }
}

impl<R: Read> Read for ChunkedReader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.state == State::Failed {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "chunked stream already failed",
            ));
        }
        if self.state == State::Done || out.is_empty() {
            return Ok(0);
        }

        loop {
            match self.state {
                State::Done => return Ok(0),
                State::Failed => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "chunked stream already failed",
                    ));
                }
                State::Data { remaining } => {
                    let want = remaining.min(out.len() as u64) as usize;
                    let n = if self.pos < self.cap {
                        let take = want.min(self.cap - self.pos);
                        out[..take].copy_from_slice(&self.buf[self.pos..self.pos + take]);
                        self.pos += take;
                        take
                    } else {
                        match self.inner.read(&mut out[..want]) {
                            Ok(0) => {
                                self.state = State::Failed;
                                return Err(io::Error::new(
                                    io::ErrorKind::UnexpectedEof,
                                    "unexpected EOF inside chunk body",
                                ));
                            }
                            Ok(n) if n > want => {
                                self.state = State::Failed;
                                return Err(io::Error::new(
                                    io::ErrorKind::InvalidData,
                                    format!(
                                        "reader reported {n} bytes for a {want}-byte chunk buffer"
                                    ),
                                ));
                            }
                            Ok(n) => n,
                            Err(err) => return Err(err),
                        }
                    };
                    let left = remaining - n as u64;
                    self.state = if left == 0 {
                        State::DataCr
                    } else {
                        State::Data { remaining: left }
                    };
                    return Ok(n);
                }
                _ => {
                    if self.pos == self.cap {
                        match self.inner.read(&mut self.buf) {
                            Ok(0) => {
                                self.state = State::Failed;
                                return Err(io::Error::new(
                                    io::ErrorKind::UnexpectedEof,
                                    "unexpected EOF in chunked framing",
                                ));
                            }
                            Ok(n) if n > self.buf.len() => {
                                self.state = State::Failed;
                                return Err(io::Error::new(
                                    io::ErrorKind::InvalidData,
                                    format!(
                                        "reader reported {n} bytes for a {}-byte framing buffer",
                                        self.buf.len()
                                    ),
                                ));
                            }
                            Ok(n) => {
                                self.pos = 0;
                                self.cap = n;
                            }
                            Err(err) => return Err(err),
                        }
                    }
                    while self.pos < self.cap
                        && !matches!(self.state, State::Data { .. } | State::Done | State::Failed)
                    {
                        let byte = self.buf[self.pos];
                        self.pos += 1;
                        if let Err(msg) = step_byte(
                            &mut self.state,
                            byte,
                            self.max_chunk_line_bytes,
                            self.max_trailer_bytes,
                        ) {
                            self.state = State::Failed;
                            return Err(io::Error::new(io::ErrorKind::InvalidData, msg));
                        }
                    }
                }
            }
        }
    }
}

fn step_byte(
    state: &mut State,
    byte: u8,
    max_line: usize,
    max_trailer: usize,
) -> std::result::Result<(), &'static str> {
    match *state {
        State::SizeStart => {
            if max_line == 0 {
                return Err("chunk-size line exceeds limit");
            }
            let Some(digit) = hex_digit(byte) else {
                return Err("expected hexadecimal chunk size");
            };
            *state = State::SizeDigits {
                value: u64::from(digit),
                len: 1,
            };
        }
        State::SizeDigits { value, len } => {
            if len >= max_line {
                return Err("chunk-size line exceeds limit");
            }
            if let Some(digit) = hex_digit(byte) {
                let next = value
                    .checked_mul(16)
                    .and_then(|v| v.checked_add(u64::from(digit)))
                    .ok_or("chunk size overflows u64")?;
                *state = State::SizeDigits {
                    value: next,
                    len: len + 1,
                };
            } else if byte == b'\r' {
                *state = State::SizeLf {
                    value,
                    len: len + 1,
                };
            } else if byte == b';' {
                *state = State::SizeExtNameStart { value, len: len + 1 };
            } else if is_ows(byte) {
                *state = State::SizeBws { value, len: len + 1 };
            } else {
                return Err("invalid byte in chunk-size line");
            }
        }
        State::SizeBws { value, len } => {
            if len >= max_line {
                return Err("chunk-size line exceeds limit");
            }
            if is_ows(byte) {
                *state = State::SizeBws { value, len: len + 1 };
            } else if byte == b';' {
                *state = State::SizeExtNameStart { value, len: len + 1 };
            } else {
                return Err("unexpected trailing whitespace in chunk-size line");
            }
        }
        State::SizeExtNameStart { value, len } => {
            if len >= max_line {
                return Err("chunk-size line exceeds limit");
            }
            if is_ows(byte) {
                *state = State::SizeExtNameStart { value, len: len + 1 };
            } else if is_tchar(byte) {
                *state = State::SizeExtName { value, len: len + 1 };
            } else {
                return Err("expected chunk extension name");
            }
        }
        State::SizeExtName { value, len } => {
            if len >= max_line {
                return Err("chunk-size line exceeds limit");
            }
            if is_tchar(byte) {
                *state = State::SizeExtName { value, len: len + 1 };
            } else if is_ows(byte) {
                *state = State::SizeExtAfterName { value, len: len + 1 };
            } else if byte == b'=' {
                *state = State::SizeExtValStart { value, len: len + 1 };
            } else if byte == b';' {
                *state = State::SizeExtNameStart { value, len: len + 1 };
            } else if byte == b'\r' {
                *state = State::SizeLf { value, len: len + 1 };
            } else {
                return Err("invalid byte in chunk extension name");
            }
        }
        State::SizeExtAfterName { value, len } => {
            if len >= max_line {
                return Err("chunk-size line exceeds limit");
            }
            if is_ows(byte) {
                *state = State::SizeExtAfterName { value, len: len + 1 };
            } else if byte == b'=' {
                *state = State::SizeExtValStart { value, len: len + 1 };
            } else if byte == b';' {
                *state = State::SizeExtNameStart { value, len: len + 1 };
            } else {
                return Err("unexpected trailing whitespace in chunk extension");
            }
        }
        State::SizeExtValStart { value, len } => {
            if len >= max_line {
                return Err("chunk-size line exceeds limit");
            }
            if is_ows(byte) {
                *state = State::SizeExtValStart { value, len: len + 1 };
            } else if byte == b'"' {
                *state = State::SizeExtQuoted { value, len: len + 1 };
            } else if is_tchar(byte) {
                *state = State::SizeExtToken { value, len: len + 1 };
            } else {
                return Err("expected chunk extension value");
            }
        }
        State::SizeExtToken { value, len } => {
            if len >= max_line {
                return Err("chunk-size line exceeds limit");
            }
            if is_tchar(byte) {
                *state = State::SizeExtToken { value, len: len + 1 };
            } else if is_ows(byte) {
                *state = State::SizeBws { value, len: len + 1 };
            } else if byte == b';' {
                *state = State::SizeExtNameStart { value, len: len + 1 };
            } else if byte == b'\r' {
                *state = State::SizeLf { value, len: len + 1 };
            } else {
                return Err("invalid byte in chunk extension value");
            }
        }
        State::SizeExtQuoted { value, len } => {
            if len >= max_line {
                return Err("chunk-size line exceeds limit");
            }
            if byte == b'"' {
                *state = State::SizeExtAfterQuoted { value, len: len + 1 };
            } else if byte == b'\\' {
                *state = State::SizeExtQuotedEscape { value, len: len + 1 };
            } else if is_field_value_byte(byte) {
                *state = State::SizeExtQuoted { value, len: len + 1 };
            } else {
                return Err("unterminated or invalid quoted chunk extension");
            }
        }
        State::SizeExtQuotedEscape { value, len } => {
            if len >= max_line {
                return Err("chunk-size line exceeds limit");
            }
            if is_field_value_byte(byte) {
                *state = State::SizeExtQuoted { value, len: len + 1 };
            } else {
                return Err("invalid escape in quoted chunk extension");
            }
        }
        State::SizeExtAfterQuoted { value, len } => {
            if len >= max_line {
                return Err("chunk-size line exceeds limit");
            }
            if byte == b';' {
                *state = State::SizeExtNameStart { value, len: len + 1 };
            } else if byte == b'\r' {
                *state = State::SizeLf { value, len: len + 1 };
            } else if is_ows(byte) {
                *state = State::SizeBws { value, len: len + 1 };
            } else {
                return Err("unexpected byte after quoted chunk extension");
            }
        }
        State::SizeLf { value, len } => {
            if len >= max_line {
                return Err("chunk-size line exceeds limit");
            }
            if byte != b'\n' {
                return Err("expected LF after CR in chunk-size line");
            }
            *state = if value == 0 {
                State::TrailerLineStart { total: 0 }
            } else {
                State::Data { remaining: value }
            };
        }
        State::DataCr => {
            if byte != b'\r' {
                return Err("expected CR after chunk body");
            }
            *state = State::DataLf;
        }
        State::DataLf => {
            if byte != b'\n' {
                return Err("expected LF after CR following chunk body");
            }
            *state = State::SizeStart;
        }
        State::TrailerLineStart { total } => {
            if total >= max_trailer {
                return Err("chunked trailer section exceeds limit");
            }
            if byte == b'\r' {
                *state = State::TrailerEndLf { total: total + 1 };
            } else if is_tchar(byte) {
                if max_line == 0 {
                    return Err("chunked trailer line exceeds limit");
                }
                *state = State::TrailerName {
                    total: total + 1,
                    line_len: 1,
                };
            } else {
                return Err("invalid byte starting chunked trailer line");
            }
        }
        State::TrailerName { total, line_len } => {
            if total >= max_trailer {
                return Err("chunked trailer section exceeds limit");
            }
            if line_len >= max_line {
                return Err("chunked trailer line exceeds limit");
            }
            if byte == b':' {
                *state = State::TrailerValue {
                    total: total + 1,
                    line_len: line_len + 1,
                };
            } else if is_tchar(byte) {
                *state = State::TrailerName {
                    total: total + 1,
                    line_len: line_len + 1,
                };
            } else {
                return Err("invalid byte in chunked trailer header name");
            }
        }
        State::TrailerValue { total, line_len } => {
            if total >= max_trailer {
                return Err("chunked trailer section exceeds limit");
            }
            if line_len >= max_line {
                return Err("chunked trailer line exceeds limit");
            }
            if byte == b'\r' {
                *state = State::TrailerLineLf {
                    total: total + 1,
                    line_len: line_len + 1,
                };
            } else if is_field_value_byte(byte) {
                *state = State::TrailerValue {
                    total: total + 1,
                    line_len: line_len + 1,
                };
            } else {
                return Err("invalid control byte in chunked trailer header value");
            }
        }
        State::TrailerLineLf { total, line_len } => {
            if total >= max_trailer {
                return Err("chunked trailer section exceeds limit");
            }
            if line_len >= max_line {
                return Err("chunked trailer line exceeds limit");
            }
            if byte != b'\n' {
                return Err("expected LF after CR in chunked trailer line");
            }
            *state = State::TrailerLineStart { total: total + 1 };
        }
        State::TrailerEndLf { total } => {
            if total >= max_trailer {
                return Err("chunked trailer section exceeds limit");
            }
            if byte != b'\n' {
                return Err("expected LF after CR ending chunked trailers");
            }
            *state = State::Done;
        }
        State::Data { .. } | State::Done | State::Failed => {
            return Err("invalid chunked decoder transition");
        }
    }
    Ok(())
}

const fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
