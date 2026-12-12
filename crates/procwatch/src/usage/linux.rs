//! Linux and Android `/proc/self/status` memory counters and `getrusage(RUSAGE_SELF)` CPU time.

use std::io::Read;
use std::time::Duration;

use super::Usage;

const LINE_CAP: usize = 256;
const READ_BUF: usize = 4096;

#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn memory_usage() -> Usage {
    memory_usage_with(|| std::fs::File::open("/proc/self/status"))
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn usage() -> Usage {
    usage_with(|| std::fs::File::open("/proc/self/status"), read_cpu_time)
}

/// Reads memory counters from `open`, degrading gracefully to `Usage::default()` on I/O or
/// permission errors (such as restricted Android SELinux `/proc` access).
pub(crate) fn memory_usage_with<R: Read>(open: impl FnOnce() -> std::io::Result<R>) -> Usage {
    match open() {
        Ok(reader) => parse_proc_status_reader(reader),
        Err(_) => Usage::default(),
    }
}

/// Reads memory counters from `open` and CPU time from `cpu` independently so a failure in
/// either source preserves the other.
pub(crate) fn usage_with<R: Read>(
    open: impl FnOnce() -> std::io::Result<R>,
    cpu: impl FnOnce() -> Option<Duration>,
) -> Usage {
    let mut out = memory_usage_with(open);
    out.cpu_time = cpu();
    out
}

#[cfg(any(target_os = "linux", target_os = "android"))]
#[allow(unsafe_code)]
fn read_cpu_time() -> Option<Duration> {
    read_cpu_time_with(|ptr| {
        // SAFETY: `ptr` points to a valid writable `libc::rusage` buffer.
        unsafe { libc::getrusage(libc::RUSAGE_SELF, ptr) }
    })
}

#[cfg(any(target_os = "linux", target_os = "android"))]
#[allow(unsafe_code)]
pub(crate) fn read_cpu_time_with(
    call: impl FnOnce(*mut libc::rusage) -> libc::c_int,
) -> Option<Duration> {
    let mut raw = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    if call(raw.as_mut_ptr()) != 0 {
        return None;
    }
    // SAFETY: `raw` was zero-initialized before the call and `call` returned 0 (success).
    let ru = unsafe { raw.assume_init() };
    duration_from_timevals(
        i128::from(ru.ru_utime.tv_sec),
        i128::from(ru.ru_utime.tv_usec),
        i128::from(ru.ru_stime.tv_sec),
        i128::from(ru.ru_stime.tv_usec),
    )
}

/// Sums user and system `timeval` components into a [`Duration`], rejecting negative values
/// or totals that overflow [`Duration`].
pub(crate) fn duration_from_timevals(
    user_sec: i128,
    user_usec: i128,
    sys_sec: i128,
    sys_usec: i128,
) -> Option<Duration> {
    const USEC_PER_SEC: u128 = 1_000_000;
    let user_sec = u128::try_from(user_sec).ok()?;
    let user_usec = u128::try_from(user_usec).ok()?;
    let sys_sec = u128::try_from(sys_sec).ok()?;
    let sys_usec = u128::try_from(sys_usec).ok()?;
    let total_usec = user_sec
        .checked_mul(USEC_PER_SEC)?
        .checked_add(user_usec)?
        .checked_add(sys_sec.checked_mul(USEC_PER_SEC)?)?
        .checked_add(sys_usec)?;
    let secs = u64::try_from(total_usec / USEC_PER_SEC).ok()?;
    let subsec_nanos = ((total_usec % USEC_PER_SEC) * 1_000) as u32;
    Some(Duration::new(secs, subsec_nanos))
}

/// Parses `VmRSS`, `VmHWM`, and `RssAnon` from a `/proc/self/status` byte stream.
///
/// Uses fixed stack buffers only: lines longer than `LINE_CAP` bytes are skipped cleanly,
/// non-UTF-8 bytes in unrelated lines (such as `Name:`) are ignored, and an unterminated
/// trailing line or I/O failure is rejected.
#[inline]
pub(crate) fn parse_proc_status_reader(mut reader: impl Read) -> Usage {
    parse_proc_status_reader_inner(&mut reader)
}

fn parse_proc_status_reader_inner(reader: &mut dyn Read) -> Usage {
    let mut out = Usage::default();
    let mut read_buf = [0u8; READ_BUF];
    let mut line = [0u8; LINE_CAP];
    let mut line_len = 0usize;
    let mut oversized = false;

    loop {
        let n = match reader.read(&mut read_buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Usage::default(),
        };
        for &b in &read_buf[..n] {
            if b == b'\n' {
                if !oversized {
                    parse_status_line(&line[..line_len], &mut out);
                }
                line_len = 0;
                oversized = false;
            } else if !oversized {
                if line_len < LINE_CAP {
                    line[line_len] = b;
                    line_len += 1;
                } else {
                    oversized = true;
                }
            }
        }
    }
    // Any remaining bytes without a trailing '\n' are an incomplete/truncated line and ignored.
    out
}

fn parse_status_line(mut line: &[u8], out: &mut Usage) {
    if let Some(stripped) = line.strip_suffix(b"\r") {
        line = stripped;
    }
    if let Some(rest) = line.strip_prefix(b"VmRSS:") {
        out.resident = parse_kb_bytes(rest);
    } else if let Some(rest) = line.strip_prefix(b"VmHWM:") {
        out.resident_peak = parse_kb_bytes(rest);
    } else if let Some(rest) = line.strip_prefix(b"RssAnon:") {
        out.anonymous_resident = parse_kb_bytes(rest);
    }
}

fn parse_kb_bytes(rest: &[u8]) -> Option<u64> {
    let trimmed = rest.trim_ascii();
    let digit_end = trimmed.iter().take_while(|b| b.is_ascii_digit()).count();
    if digit_end == 0 {
        return None;
    }
    let digits = &trimmed[..digit_end];
    let rest_after_digits = &trimmed[digit_end..];
    if !rest_after_digits.first().is_some_and(u8::is_ascii_whitespace) {
        return None;
    }
    if rest_after_digits.trim_ascii() != b"kB" {
        return None;
    }
    let mut kib = 0u64;
    for &d in digits {
        kib = kib.checked_mul(10)?.checked_add(u64::from(d - b'0'))?;
    }
    kib.checked_mul(1024)
}