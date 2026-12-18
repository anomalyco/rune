//! Pure-Rust RFC 8536 TZif v1–v4 reader and POSIX TZ footer evaluator (plus Android `tzdata`
//! archive lookup).

#![forbid(unsafe_code)]

#[cfg(unix)]
use std::fs::File;
#[cfg(unix)]
use std::io::Read as _;
#[cfg(target_os = "android")]
use std::io::{Seek as _, SeekFrom};
#[cfg(unix)]
use std::path::Path;

use rune_time::{CivilDateTime, days_from_civil, days_in_month, is_leap_year};

use super::{OffsetSpan, TimeZoneError};

/// Upper bound on a single TZif payload (typical IANA files are 1–4 KiB).
const MAX_TZIF_BYTES: usize = 256 * 1024;
/// Upper bound on the Android `tzdata` index section (~25 KiB for ~600 zones).
#[cfg(any(test, target_os = "android"))]
const MAX_ANDROID_INDEX_BYTES: usize = 512 * 1024;
#[cfg(any(test, target_os = "android"))]
const ANDROID_ENTRY_BYTES: usize = 52;
#[cfg(any(test, target_os = "android"))]
const ANDROID_NAME_BYTES: usize = 40;

#[cfg(unix)]
const ZONEINFO_DIRS: &[&str] = &[
    "/usr/share/zoneinfo",
    "/var/db/timezone/zoneinfo",
    "/usr/share/lib/zoneinfo",
    "/etc/zoneinfo",
];

#[cfg(target_os = "android")]
const ANDROID_TZDATA_PATHS: &[&str] = &[
    "/apex/com.android.tzdata/etc/tz/tzdata",
    "/data/misc/zoneinfo/current/tzdata",
    "/system/usr/share/zoneinfo/tzdata",
];

/// Parsed TZif transition table and optional POSIX TZ rule for instants after the last transition.
pub(super) struct TzifData {
    default_offset: i32,
    /// Sorted ascending `(utc_transition_secs, offset_secs_after)`.
    transitions: Box<[(i64, i32)]>,
    footer: Option<PosixRule>,
}

impl TzifData {
    pub(super) fn span_at(&self, utc_secs: i64) -> Result<OffsetSpan, TimeZoneError> {
        if self.transitions.is_empty() {
            return match &self.footer {
                Some(rule) => rule.span_at(utc_secs).ok_or(TimeZoneError::OutOfRange),
                None => Ok(OffsetSpan {
                    start: None,
                    end: None,
                    offset_secs: self.default_offset,
                }),
            };
        }
        let idx = self.transitions.partition_point(|&(t, _)| t <= utc_secs);
        if idx == 0 {
            return Ok(OffsetSpan {
                start: None,
                end: Some(self.transitions[0].0),
                offset_secs: self.default_offset,
            });
        }
        if idx < self.transitions.len() {
            return Ok(OffsetSpan {
                start: Some(self.transitions[idx - 1].0),
                end: Some(self.transitions[idx].0),
                offset_secs: self.transitions[idx - 1].1,
            });
        }
        let (last_t, last_off) = self.transitions[idx - 1];
        if let Some(rule) = &self.footer {
            let mut span = rule.span_at(utc_secs).ok_or(TimeZoneError::OutOfRange)?;
            span.start = Some(span.start.map_or(last_t, |s| s.max(last_t)));
            return Ok(span);
        }
        Ok(OffsetSpan {
            start: Some(last_t),
            end: None,
            offset_secs: last_off,
        })
    }
}

#[cfg(unix)]
pub(super) fn load(id: &str) -> Result<TzifData, TimeZoneError> {
    let mut saw_root = false;
    let env_dir = rune_core::env::var_os("TZDIR").filter(|v| !v.is_empty());
    if let Some(dir) = env_dir.as_deref() {
        let root = Path::new(dir);
        if root.is_dir() {
            saw_root = true;
            if let Some(bytes) = read_zone_file(&root.join(id)) {
                return parse_tzif(&bytes);
            }
        }
    }
    for dir in ZONEINFO_DIRS {
        let root = Path::new(dir);
        if !root.is_dir() {
            continue;
        }
        saw_root = true;
        if let Some(bytes) = read_zone_file(&root.join(id)) {
            return parse_tzif(&bytes);
        }
    }
    #[cfg(target_os = "android")]
    for archive in ANDROID_TZDATA_PATHS {
        let path = Path::new(archive);
        if !path.is_file() {
            continue;
        }
        saw_root = true;
        if let Some(bytes) = read_android_tzdata_file(path, id) {
            return parse_tzif(&bytes);
        }
    }
    Err(if saw_root {
        TimeZoneError::InvalidName
    } else {
        TimeZoneError::Unavailable
    })
}

#[cfg(unix)]
fn read_zone_file(path: &Path) -> Option<Vec<u8>> {
    let file = File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut buf = Vec::new();
    file.take((MAX_TZIF_BYTES as u64) + 1)
        .read_to_end(&mut buf)
        .ok()?;
    (buf.len() <= MAX_TZIF_BYTES).then_some(buf)
}

#[cfg(any(test, target_os = "android"))]
pub(super) fn find_android_entry(index: &[u8], id: &str) -> Option<(u32, u32)> {
    if index.len() % ANDROID_ENTRY_BYTES != 0 {
        return None;
    }
    let want = id.as_bytes();
    for entry in index.chunks_exact(ANDROID_ENTRY_BYTES) {
        let raw = &entry[..ANDROID_NAME_BYTES];
        let nul = raw
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(ANDROID_NAME_BYTES);
        if &raw[..nul] == want {
            let off = u32::from_be_bytes(entry[40..44].try_into().ok()?);
            let len = u32::from_be_bytes(entry[44..48].try_into().ok()?);
            return ((len as usize) <= MAX_TZIF_BYTES).then_some((off, len));
        }
    }
    None
}

#[cfg(target_os = "android")]
fn read_android_tzdata_file(path: &Path, id: &str) -> Option<Vec<u8>> {
    let mut file = File::open(path).ok()?;
    let mut hdr = [0u8; 24];
    file.read_exact(&mut hdr).ok()?;
    if !hdr.starts_with(b"tzdata") {
        return None;
    }
    let index_off = u32::from_be_bytes(hdr[12..16].try_into().ok()?) as usize;
    let data_off = u32::from_be_bytes(hdr[16..20].try_into().ok()?) as u64;
    let index_len = (data_off as usize).checked_sub(index_off)?;
    if index_off < 24 || index_len > MAX_ANDROID_INDEX_BYTES {
        return None;
    }
    file.seek(SeekFrom::Start(index_off as u64)).ok()?;
    let mut index = vec![0u8; index_len];
    file.read_exact(&mut index).ok()?;
    let (off, len) = find_android_entry(&index, id)?;
    file.seek(SeekFrom::Start(data_off.checked_add(u64::from(off))?))
        .ok()?;
    let mut buf = vec![0u8; len as usize];
    file.read_exact(&mut buf).ok()?;
    Some(buf)
}

#[derive(Clone, Copy)]
struct Header {
    version: u8,
    isut: usize,
    isstd: usize,
    leap: usize,
    time: usize,
    ty: usize,
    chars: usize,
}

fn read_u32_be(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn read_i32_be(bytes: &[u8], at: usize) -> Option<i32> {
    Some(i32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn read_i64_be(bytes: &[u8], at: usize) -> Option<i64> {
    Some(i64::from_be_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

fn parse_header(bytes: &[u8]) -> Option<Header> {
    if bytes.len() < 44 || &bytes[..4] != b"TZif" {
        return None;
    }
    let version = bytes[4];
    if !matches!(version, 0 | b'2' | b'3' | b'4') {
        return None;
    }
    let h = Header {
        version,
        isut: read_u32_be(bytes, 20)? as usize,
        isstd: read_u32_be(bytes, 24)? as usize,
        leap: read_u32_be(bytes, 28)? as usize,
        time: read_u32_be(bytes, 32)? as usize,
        ty: read_u32_be(bytes, 36)? as usize,
        chars: read_u32_be(bytes, 40)? as usize,
    };
    (h.ty >= 1).then_some(h)
}

fn body_len(h: Header, time_size: usize) -> Option<usize> {
    let leap_size = time_size + 4;
    let a = h.time.checked_mul(time_size)?.checked_add(h.time)?;
    let b = h.ty.checked_mul(6)?.checked_add(h.chars)?;
    let c = h
        .leap
        .checked_mul(leap_size)?
        .checked_add(h.isstd)?
        .checked_add(h.isut)?;
    a.checked_add(b)?.checked_add(c)
}

/// Parses an RFC 8536 TZif v1–v4 payload under POSIX UTC semantics (no leap seconds).
///
/// Leap-second-aware files (`leapcnt > 0`, such as `right/*` zoneinfo entries) are rejected with
/// [`TimeZoneError::Unavailable`] rather than silently drifting transition timestamps. Malformed
/// files—including duplicate or non-increasing transition timestamps—return
/// [`TimeZoneError::InvalidName`].
pub(super) fn parse_tzif(bytes: &[u8]) -> Result<TzifData, TimeZoneError> {
    let invalid = TimeZoneError::InvalidName;
    if bytes.len() > MAX_TZIF_BYTES {
        return Err(invalid);
    }
    let h1 = parse_header(bytes).ok_or(invalid)?;
    let v1_body = body_len(h1, 4).ok_or(invalid)?;
    let v1_end = 44usize.checked_add(v1_body).ok_or(invalid)?;
    if v1_end > bytes.len() {
        return Err(invalid);
    }
    let (h, body, time_size, footer_bytes) = if h1.version == 0 {
        (h1, &bytes[44..v1_end], 4usize, None)
    } else {
        let rest = &bytes[v1_end..];
        let h2 = parse_header(rest).ok_or(invalid)?;
        if h2.version == 0 {
            return Err(invalid);
        }
        let v2_body = body_len(h2, 8).ok_or(invalid)?;
        let v2_end = 44usize.checked_add(v2_body).ok_or(invalid)?;
        if v2_end > rest.len() {
            return Err(invalid);
        }
        (h2, &rest[44..v2_end], 8usize, Some(&rest[v2_end..]))
    };
    if h.leap > 0 {
        return Err(TimeZoneError::Unavailable);
    }

    let times_len = h.time * time_size;
    let idxs_off = times_len;
    let tt_off = idxs_off + h.time;
    let mut offsets = Vec::with_capacity(h.ty);
    for i in 0..h.ty {
        offsets.push(read_i32_be(body, tt_off + i * 6).ok_or(invalid)?);
    }
    let default_offset = offsets[0];
    let mut transitions = Vec::with_capacity(h.time);
    for i in 0..h.time {
        let t = if time_size == 8 {
            read_i64_be(body, i * 8).ok_or(invalid)?
        } else {
            i64::from(read_i32_be(body, i * 4).ok_or(invalid)?)
        };
        let ti = usize::from(body[idxs_off + i]);
        let off = *offsets.get(ti).ok_or(invalid)?;
        if transitions.last().is_some_and(|&(prev, _)| t <= prev) {
            return Err(invalid);
        }
        transitions.push((t, off));
    }
    let footer = match footer_bytes {
        None => None,
        Some(fb) => {
            if fb.len() < 2 || fb[0] != b'\n' || fb[fb.len() - 1] != b'\n' {
                return Err(invalid);
            }
            let inner = core::str::from_utf8(&fb[1..fb.len() - 1]).map_err(|_| invalid)?;
            if inner.is_empty() {
                None
            } else {
                Some(parse_posix_tz(inner).ok_or(invalid)?)
            }
        }
    };
    Ok(TzifData {
        default_offset,
        transitions: transitions.into_boxed_slice(),
        footer,
    })
}

#[derive(Clone, Copy)]
enum DstRule {
    JulianNoLeap(u16),
    JulianZero(u16),
    MonthWeekDay { month: u8, week: u8, weekday: u8 },
}

#[derive(Clone, Copy)]
struct DstSpec {
    offset: i32,
    start_rule: DstRule,
    start_time: i32,
    end_rule: DstRule,
    end_time: i32,
}

#[derive(Clone, Copy)]
pub(super) struct PosixRule {
    std_offset: i32,
    dst: Option<DstSpec>,
}

impl PosixRule {
    pub(super) fn span_at(&self, utc_secs: i64) -> Option<OffsetSpan> {
        let Some(dst) = self.dst else {
            return Some(OffsetSpan {
                start: None,
                end: None,
                offset_secs: self.std_offset,
            });
        };
        let year = CivilDateTime::from_unix_secs(utc_secs).ok()?.year;
        let mut events: Vec<(i64, i32, i32)> = Vec::with_capacity(6);
        for delta in [-1_i32, 0, 1] {
            let Some(y) = year.checked_add(delta) else {
                continue;
            };
            if let Some(ts) = rule_to_utc(y, dst.start_rule, dst.start_time, self.std_offset) {
                events.push((ts, dst.offset, self.std_offset));
            }
            if let Some(te) = rule_to_utc(y, dst.end_rule, dst.end_time, dst.offset) {
                events.push((te, self.std_offset, dst.offset));
            }
        }
        if events.is_empty() {
            return None;
        }
        rune_core::sort::small_sort_unstable_by(&mut events, |a, b| a.0 < b.0);
        // If two transitions share the exact same instant (e.g. permanent-DST rule), collapse.
        events.dedup_by(|later, earlier| {
            if later.0 == earlier.0 {
                earlier.1 = later.1;
                true
            } else {
                false
            }
        });
        let idx = events.partition_point(|e| e.0 <= utc_secs);
        if idx == 0 {
            Some(OffsetSpan {
                start: None,
                end: Some(events[0].0),
                offset_secs: events[0].2,
            })
        } else if idx < events.len() {
            Some(OffsetSpan {
                start: Some(events[idx - 1].0),
                end: Some(events[idx].0),
                offset_secs: events[idx - 1].1,
            })
        } else {
            Some(OffsetSpan {
                start: Some(events[idx - 1].0),
                end: None,
                offset_secs: events[idx - 1].1,
            })
        }
    }
}

fn rule_to_utc(year: i32, rule: DstRule, time_secs: i32, offset_before: i32) -> Option<i64> {
    let days = match rule {
        DstRule::JulianNoLeap(j) => {
            let jan1 = days_from_civil(year, 1, 1);
            jan1 + i64::from(j - 1) + i64::from(is_leap_year(year) && j >= 60)
        }
        DstRule::JulianZero(j) => days_from_civil(year, 1, 1) + i64::from(j),
        DstRule::MonthWeekDay {
            month,
            week,
            weekday,
        } => {
            let dim = days_in_month(year, month);
            if dim == 0 {
                return None;
            }
            let first = days_from_civil(year, month, 1);
            let first_dow = (first.rem_euclid(7) + 4).rem_euclid(7) as u8;
            let first_match = 1 + (weekday + 7 - first_dow) % 7;
            let day = if week == 5 {
                let d = first_match + 28;
                if d > dim { d - 7 } else { d }
            } else {
                first_match + (week - 1) * 7
            };
            if day > dim {
                return None;
            }
            first + i64::from(day - 1)
        }
    };
    days.checked_mul(86_400)?
        .checked_add(i64::from(time_secs))?
        .checked_sub(i64::from(offset_before))
}

struct Cursor<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Cursor<'a> {
    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    fn take_byte(&mut self, want: u8) -> bool {
        if self.peek() == Some(want) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn skip_name(&mut self) -> Option<()> {
        if self.take_byte(b'<') {
            let start = self.i;
            while let Some(c) = self.peek() {
                if c == b'>' {
                    self.i += 1;
                    return (self.i - 1 - start >= 1).then_some(());
                }
                if !(c.is_ascii_alphanumeric() || c == b'+' || c == b'-') {
                    return None;
                }
                self.i += 1;
            }
            None
        } else {
            let start = self.i;
            while self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
                self.i += 1;
            }
            (self.i - start >= 3).then_some(())
        }
    }

    fn take_u32(&mut self, max_digits: usize) -> Option<u32> {
        let start = self.i;
        let mut val = 0_u32;
        while self.i - start < max_digits
            && let Some(c) = self.peek()
            && c.is_ascii_digit()
        {
            val = val.checked_mul(10)?.checked_add(u32::from(c - b'0'))?;
            self.i += 1;
        }
        (self.i > start).then_some(val)
    }

    fn take_signed_hms(&mut self, max_hours: u32) -> Option<i32> {
        let neg = if self.take_byte(b'-') {
            true
        } else {
            let _ = self.take_byte(b'+');
            false
        };
        let hh = self.take_u32(3)?;
        if hh > max_hours {
            return None;
        }
        let mm = if self.take_byte(b':') {
            let m = self.take_u32(2)?;
            if m >= 60 {
                return None;
            }
            m
        } else {
            0
        };
        let ss = if self.take_byte(b':') {
            let s = self.take_u32(2)?;
            if s >= 60 {
                return None;
            }
            s
        } else {
            0
        };
        let total = i32::try_from(hh * 3_600 + mm * 60 + ss).ok()?;
        Some(if neg { -total } else { total })
    }

    fn take_rule(&mut self) -> Option<(DstRule, i32)> {
        let rule = if self.take_byte(b'M') {
            let month = u8::try_from(self.take_u32(2)?).ok()?;
            if !self.take_byte(b'.') || !(1..=12).contains(&month) {
                return None;
            }
            let week = u8::try_from(self.take_u32(1)?).ok()?;
            if !self.take_byte(b'.') || !(1..=5).contains(&week) {
                return None;
            }
            let weekday = u8::try_from(self.take_u32(1)?).ok()?;
            if weekday > 6 {
                return None;
            }
            DstRule::MonthWeekDay {
                month,
                week,
                weekday,
            }
        } else if self.take_byte(b'J') {
            let j = u16::try_from(self.take_u32(3)?).ok()?;
            if !(1..=365).contains(&j) {
                return None;
            }
            DstRule::JulianNoLeap(j)
        } else {
            let j = u16::try_from(self.take_u32(3)?).ok()?;
            if j > 365 {
                return None;
            }
            DstRule::JulianZero(j)
        };
        let time = if self.take_byte(b'/') {
            self.take_signed_hms(167)?
        } else {
            7_200
        };
        Some((rule, time))
    }
}

pub(super) fn parse_posix_tz(s: &str) -> Option<PosixRule> {
    let mut cur = Cursor {
        b: s.as_bytes(),
        i: 0,
    };
    cur.skip_name()?;
    // POSIX offsets are positive west of UTC; invert to seconds east of UTC.
    let std_offset = -cur.take_signed_hms(24)?;
    if cur.peek().is_none() {
        return Some(PosixRule {
            std_offset,
            dst: None,
        });
    }
    cur.skip_name()?;
    let dst_offset = if matches!(cur.peek(), Some(b',') | None) {
        std_offset.checked_add(3_600)?
    } else {
        -cur.take_signed_hms(24)?
    };
    if !cur.take_byte(b',') {
        return None;
    }
    let (start_rule, start_time) = cur.take_rule()?;
    if !cur.take_byte(b',') {
        return None;
    }
    let (end_rule, end_time) = cur.take_rule()?;
    if cur.peek().is_some() {
        return None;
    }
    Some(PosixRule {
        std_offset,
        dst: Some(DstSpec {
            offset: dst_offset,
            start_rule,
            start_time,
            end_rule,
            end_time,
        }),
    })
}
