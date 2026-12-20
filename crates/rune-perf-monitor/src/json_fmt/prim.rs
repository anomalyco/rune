//! Escaping, integer, float and timestamp writers for the capture JSON.

use std::io::{self, Write};

const SCRATCH_CAP: usize = 4_096;

/// Stack-buffered adapter over `&mut dyn Write` that coalesces small JSON writes
/// into 4 KiB chunks so internal formatters stay non-generic.
///
/// Callers must call [`Self::finish`] on every `Ok` path so flush errors are
/// propagated instead of discarded by `Drop`.
pub(crate) struct ScratchWriter<'a> {
    inner: &'a mut dyn Write,
    buf: [u8; SCRATCH_CAP],
    len: usize,
}

impl<'a> ScratchWriter<'a> {
    pub(crate) fn new(inner: &'a mut dyn Write) -> Self {
        Self {
            inner,
            buf: [0; SCRATCH_CAP],
            len: 0,
        }
    }

    #[inline(never)]
    fn flush_buf(&mut self) -> io::Result<()> {
        if self.len > 0 {
            let len = self.len;
            self.len = 0;
            self.inner.write_all(&self.buf[..len])?;
        }
        Ok(())
    }

    /// Flushes any remaining buffered bytes to the underlying writer.
    pub(crate) fn finish(mut self) -> io::Result<()> {
        self.flush_buf()
    }
}

impl Write for ScratchWriter<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() >= self.buf.len() {
            if self.len > 0 {
                self.flush_buf()?;
            }
            return self.inner.write(data);
        }
        if data.len() > self.buf.len() - self.len {
            self.flush_buf()?;
        }
        let end = self.len + data.len();
        self.buf[self.len..end].copy_from_slice(data);
        self.len = end;
        Ok(data.len())
    }

    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        if data.len() >= self.buf.len() {
            if self.len > 0 {
                self.flush_buf()?;
            }
            return self.inner.write_all(data);
        }
        if data.len() > self.buf.len() - self.len {
            self.flush_buf()?;
        }
        let end = self.len + data.len();
        self.buf[self.len..end].copy_from_slice(data);
        self.len = end;
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_buf()?;
        self.inner.flush()
    }
}

impl Drop for ScratchWriter<'_> {
    fn drop(&mut self) {
        if self.len > 0 {
            self.flush_buf().ok();
        }
    }
}

#[inline]
pub(crate) fn write_json_str(out: &mut impl Write, s: &str) -> io::Result<()> {
    write_json_str_inner(out, s)
}

fn write_json_str_inner(out: &mut dyn Write, s: &str) -> io::Result<()> {
    out.write_all(b"\"")?;
    write_json_escaped_inner(out, s)?;
    out.write_all(b"\"")
}

pub(super) fn write_json_pair_key(
    out: &mut ScratchWriter<'_>,
    stage: &str,
    span: &str,
) -> io::Result<()> {
    out.write_all(b"\"")?;
    write_json_escaped_inner(out, stage)?;
    out.write_all(b"/")?;
    write_json_escaped_inner(out, span)?;
    out.write_all(b"\"")
}

fn write_json_escaped_inner(out: &mut dyn Write, s: &str) -> io::Result<()> {
    let bytes = s.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let esc: Option<&[u8]> = match b {
            b'"' => Some(b"\\\""),
            b'\\' => Some(b"\\\\"),
            0x08 => Some(b"\\b"),
            0x0C => Some(b"\\f"),
            b'\n' => Some(b"\\n"),
            b'\r' => Some(b"\\r"),
            b'\t' => Some(b"\\t"),
            0x00..=0x1F => None,
            _ => continue,
        };
        if start < i {
            out.write_all(&bytes[start..i])?;
        }
        if let Some(seq) = esc {
            out.write_all(seq)?;
        } else {
            write!(out, "\\u{b:04x}")?;
        }
        start = i + 1;
    }
    if start < bytes.len() {
        out.write_all(&bytes[start..])?;
    }
    Ok(())
}

pub(super) fn write_f32(out: &mut ScratchWriter<'_>, v: f32) -> io::Result<()> {
    if !v.is_finite() {
        out.write_all(b"null")
    } else {
        write!(out, "{}", if v == 0.0 { 0.0 } else { v })
    }
}

pub(crate) fn write_f64(out: &mut ScratchWriter<'_>, v: f64) -> io::Result<()> {
    if !v.is_finite() {
        out.write_all(b"null")
    } else {
        write!(out, "{}", if v == 0.0 { 0.0 } else { v })
    }
}

#[inline]
fn fmt_u64_tail(buf: &mut [u8], mut pos: usize, mut n: u64) -> usize {
    loop {
        pos -= 1;
        buf[pos] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            return pos;
        }
    }
}

#[inline]
pub(crate) fn write_u64(out: &mut ScratchWriter<'_>, n: u64) -> io::Result<()> {
    let mut buf = [0u8; 20];
    let pos = fmt_u64_tail(&mut buf, 20, n);
    out.write_all(&buf[pos..])
}

#[inline]
pub(super) fn write_comma_u64(out: &mut ScratchWriter<'_>, n: u64) -> io::Result<()> {
    let mut buf = [0u8; 21];
    let pos = fmt_u64_tail(&mut buf, 21, n);
    buf[pos - 1] = b',';
    out.write_all(&buf[pos - 1..])
}

#[inline]
pub(super) fn write_i128(out: &mut ScratchWriter<'_>, n: i128) -> io::Result<()> {
    let (mut buf, mut v, mut i) = ([0u8; 40], n.unsigned_abs(), 40);
    loop {
        i -= 1;
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    if n < 0 {
        i -= 1;
        buf[i] = b'-';
    }
    out.write_all(&buf[i..])
}

#[inline]
pub(super) fn write_comma_opt_u64(out: &mut ScratchWriter<'_>, v: Option<u64>) -> io::Result<()> {
    match v {
        Some(n) => write_comma_u64(out, n),
        None => out.write_all(b",null"),
    }
}

#[inline]
pub(super) fn write_comma_opt_i64(out: &mut ScratchWriter<'_>, v: Option<i64>) -> io::Result<()> {
    match v {
        Some(n) => {
            out.write_all(b",")?;
            write_i128(out, i128::from(n))
        }
        None => out.write_all(b",null"),
    }
}

#[inline]
pub(crate) fn write_ns_as_us(out: &mut ScratchWriter<'_>, ns: u64) -> io::Result<()> {
    write_us_as_ms(out, ns)
}

pub(super) fn write_us_as_ms(out: &mut ScratchWriter<'_>, us: u64) -> io::Result<()> {
    let mut buf = [0u8; 24];
    let (whole, frac) = (us / 1_000, (us % 1_000) as u16);
    let mut pos = buf.len();
    if frac != 0 {
        let mut f = frac;
        let mut n = 3;
        while f % 10 == 0 {
            f /= 10;
            n -= 1;
        }
        for _ in 0..n {
            pos -= 1;
            buf[pos] = b'0' + (f % 10) as u8;
            f /= 10;
        }
        pos -= 1;
        buf[pos] = b'.';
    }
    pos = fmt_u64_tail(&mut buf, pos, whole);
    out.write_all(&buf[pos..])
}

pub(super) fn write_signed_us_as_ms(out: &mut ScratchWriter<'_>, us: i128) -> io::Result<()> {
    if us < 0 {
        out.write_all(b"-")?;
    }
    write_us_as_ms(out, us.unsigned_abs().min(u128::from(u64::MAX)) as u64)
}

/// Pure-integer proleptic Gregorian UTC RFC 3339 formatter (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
/// Writes `null` when the computed year exceeds 4 digits (`> 9999`).
pub(super) fn format_utc_iso8601_ms(out: &mut ScratchWriter<'_>, ms: u64) -> io::Result<()> {
    let (total_secs, millis) = (ms / 1_000, ms % 1_000);
    let secs_of_day = total_secs % 86_400;
    let days = (total_secs / 86_400) as i64;
    let (hour, minute, second) = (
        secs_of_day / 3_600,
        (secs_of_day % 3_600) / 60,
        secs_of_day % 60,
    );

    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    if !(0..=9_999).contains(&year) {
        return out.write_all(b"null");
    }

    write!(
        out,
        "\"{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z\""
    )
}
