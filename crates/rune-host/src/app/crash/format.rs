//! Zero-allocation crash report serializer (for signal and exception handlers) and bounded
//! next-launch parser.

#![cfg_attr(not(any(target_os = "macos", target_os = "linux", target_os = "windows", test)), allow(dead_code))]

use crate::frame::stage::FrameStage;

use super::{CrashFrame, CrashKind, CrashReport};

/// Maximum stack frames captured per crash report.
pub(super) const MAX_FRAMES: usize = 64;
/// Fixed buffer size used to serialize a crash report without allocating.
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows", test))]
pub(super) const REPORT_BUF_LEN: usize = 16 * 1024;
/// Maximum report file size accepted when reading queued reports back on next launch.
pub(super) const MAX_REPORT_FILE_BYTES: u64 = 64 * 1024;
/// Maximum module basename bytes stored in a pre-snapshotted [`ModuleEntry`].
pub(super) const MAX_MODULE_NAME: usize = 96;
/// Maximum ASCII build-ID bytes stored in a pre-snapshotted [`ModuleEntry`].
pub(super) const MAX_BUILD_ID: usize = 64;

const HEADER: &[u8] = b"rune-crash 1\n";
const HEX: &[u8; 16] = b"0123456789abcdef";

/// Pre-snapshotted loaded binary image used for lock-free, async-signal-safe frame lookup.
#[derive(Clone, Copy)]
pub(super) struct ModuleEntry {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) base: usize,
    pub(super) name: [u8; MAX_MODULE_NAME],
    pub(super) name_len: u8,
    pub(super) build_id: [u8; MAX_BUILD_ID],
    pub(super) build_id_len: u8,
}

impl ModuleEntry {
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows", test))]
    pub(super) fn new(
        start: usize,
        end: usize,
        base: usize,
        raw_name: &[u8],
        raw_build_id: &[u8],
    ) -> Self {
        let mut name = [0u8; MAX_MODULE_NAME];
        let name_len = raw_name.len().min(MAX_MODULE_NAME);
        name[..name_len].copy_from_slice(&raw_name[..name_len]);

        let mut build_id = [0u8; MAX_BUILD_ID];
        let build_id_len = raw_build_id.len().min(MAX_BUILD_ID);
        build_id[..build_id_len].copy_from_slice(&raw_build_id[..build_id_len]);

        Self {
            start,
            end,
            base,
            name,
            name_len: name_len as u8,
            build_id,
            build_id_len: build_id_len as u8,
        }
    }

    #[inline]
    pub(super) fn name_bytes(&self) -> &[u8] {
        &self.name[..usize::from(self.name_len)]
    }

    #[inline]
    pub(super) fn build_id_bytes(&self) -> &[u8] {
        &self.build_id[..usize::from(self.build_id_len)]
    }
}

/// Immutable, sorted snapshot of loaded modules published via `AtomicPtr`.
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows", test))]
pub(super) struct ModuleSnapshot {
    entries: Box<[ModuleEntry]>,
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows", test))]
impl ModuleSnapshot {
    pub(super) fn from_vec(mut entries: Vec<ModuleEntry>) -> Self {
        entries.sort_unstable_by_key(|e| e.start);
        Self {
            entries: entries.into_boxed_slice(),
        }
    }

    /// Returns whether any entry in this snapshot has load base `base`.
    #[cfg(any(target_os = "macos", test))]
    pub(super) fn contains_base(&self, base: usize) -> bool {
        self.entries.iter().any(|e| e.base == base)
    }

    /// Finds the module containing `addr` without allocating or locking.
    pub(super) fn find(&self, addr: usize) -> Option<&ModuleEntry> {
        let slice = &*self.entries;
        let mut lo = 0usize;
        let mut hi = slice.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if slice[mid].start <= addr {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo == 0 {
            return None;
        }
        let candidate = &slice[lo - 1];
        if addr >= candidate.start && addr < candidate.end {
            Some(candidate)
        } else {
            // Handle rare overlapping ranges (e.g. non-contiguous segments) by checking backward.
            let mut idx = lo - 1;
            while idx > 0 {
                idx -= 1;
                let entry = &slice[idx];
                if addr >= entry.start && addr < entry.end {
                    return Some(entry);
                }
            }
            None
        }
    }
}

/// Returns the basename slice after the last `/` (or `\` on Windows).
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows", test))]
pub(super) fn basename(path: &[u8]) -> &[u8] {
    let mut start = 0usize;
    let mut i = 0usize;
    while i < path.len() {
        if path[i] == b'/' || path[i] == b'\\' {
            start = i + 1;
        }
        i += 1;
    }
    &path[start..]
}

/// Encodes `src` as lowercase ASCII hex into `dst`, returning the number of bytes written.
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows", test))]
pub(super) fn encode_hex(src: &[u8], dst: &mut [u8]) -> usize {
    let count = src.len().min(dst.len() / 2);
    for i in 0..count {
        let b = src[i];
        dst[i * 2] = HEX[usize::from(b >> 4)];
        dst[i * 2 + 1] = HEX[usize::from(b & 0x0f)];
    }
    count * 2
}

/// Encodes `v` as lowercase ASCII hex without leading zeros into `dst`, returning bytes written.
#[cfg(any(target_os = "windows", test))]
pub(super) fn encode_u32_hex(mut v: u32, dst: &mut [u8]) -> usize {
    let mut tmp = [0u8; 8];
    let mut i = tmp.len();
    loop {
        i -= 1;
        tmp[i] = HEX[(v & 0x0f) as usize];
        v >>= 4;
        if v == 0 {
            break;
        }
    }
    let digits = &tmp[i..];
    let n = digits.len().min(dst.len());
    dst[..n].copy_from_slice(&digits[..n]);
    n
}

/// Small, fixed-capacity ring cache that deduplicates crash-time lookups for libraries loaded
/// after the initial module snapshot, avoiding repeated OS queries across frames of one library.
#[cfg(any(target_os = "linux", target_os = "windows", test))]
pub(super) struct LateModuleCache {
    entries: [Option<ModuleEntry>; 8],
    next: usize,
}

#[cfg(any(target_os = "linux", target_os = "windows", test))]
impl LateModuleCache {
    pub(super) const fn new() -> Self {
        Self {
            entries: [None; 8],
            next: 0,
        }
    }

    pub(super) fn clear(&mut self) {
        self.entries = [None; 8];
        self.next = 0;
    }

    pub(super) fn find(&self, addr: usize) -> Option<ModuleEntry> {
        for slot in &self.entries {
            if let Some(entry) = slot
                && addr >= entry.start
                && addr < entry.end
            {
                return Some(*entry);
            }
        }
        None
    }

    pub(super) fn insert(&mut self, entry: ModuleEntry) {
        self.entries[self.next] = Some(entry);
        self.next = (self.next + 1) % self.entries.len();
    }
}

/// Fixed-capacity, non-allocating byte writer that silently truncates past capacity.
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows", test))]
pub(super) struct BufWriter<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows", test))]
impl<'a> BufWriter<'a> {
    pub(super) fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    pub(super) fn len(&self) -> usize {
        self.pos
    }

    fn push_byte(&mut self, b: u8) {
        if self.pos < self.buf.len() {
            self.buf[self.pos] = b;
            self.pos += 1;
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        let avail = self.buf.len().saturating_sub(self.pos);
        let n = bytes.len().min(avail);
        if n > 0 {
            self.buf[self.pos..self.pos + n].copy_from_slice(&bytes[..n]);
            self.pos += n;
        }
    }

    fn push_escaped(&mut self, bytes: &[u8]) {
        for &b in bytes {
            match b {
                b'\\' => self.push(b"\\\\"),
                b'\n' => self.push(b"\\n"),
                b'\r' => self.push(b"\\r"),
                b'\t' => self.push(b"\\t"),
                0 => {}
                other => self.push_byte(other),
            }
        }
    }

    fn push_u64_dec(&mut self, mut v: u64) {
        let mut tmp = [0u8; 20];
        let mut i = tmp.len();
        loop {
            i -= 1;
            tmp[i] = b'0' + (v % 10) as u8;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        self.push(&tmp[i..]);
    }

    fn push_i32_dec(&mut self, v: i32) {
        if v < 0 {
            self.push_byte(b'-');
            self.push_u64_dec(v.unsigned_abs() as u64);
        } else {
            self.push_u64_dec(v as u64);
        }
    }

    fn push_u64_hex(&mut self, mut v: u64) {
        self.push(b"0x");
        let mut tmp = [0u8; 16];
        let mut i = tmp.len();
        loop {
            i -= 1;
            tmp[i] = HEX[(v & 0x0f) as usize];
            v >>= 4;
            if v == 0 {
                break;
            }
        }
        self.push(&tmp[i..]);
    }
}

/// Crash-time inputs borrowed strictly from registers, stack, and immutable/atomic statics.
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows", test))]
pub(super) struct RawCrash<'a> {
    pub(super) kind: CrashKind,
    pub(super) fault_address: Option<u64>,
    pub(super) backend: Option<&'static str>,
    pub(super) frame_stage: Option<FrameStage>,
    pub(super) exc_name: &'a [u8],
    pub(super) exc_reason: &'a [u8],
    pub(super) pcs: &'a [usize],
    pub(super) modules: Option<&'a ModuleSnapshot>,
}

/// Serializes `raw` into `out` with zero heap allocation, returning the written byte length.
#[cfg(test)]
pub(super) fn write_report(out: &mut [u8], raw: &RawCrash<'_>) -> usize {
    write_report_with(out, raw, |pc| raw.modules.and_then(|m| m.find(pc)).copied())
}

/// Serializes `raw` into `out` with zero heap allocation, resolving each frame address through
/// `resolve` (which must be async-signal-safe on POSIX and non-allocating on all targets).
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows", test))]
pub(super) fn write_report_with(
    out: &mut [u8],
    raw: &RawCrash<'_>,
    mut resolve: impl FnMut(usize) -> Option<ModuleEntry>,
) -> usize {
    let mut w = BufWriter::new(out);
    w.push(HEADER);
    match raw.kind {
        CrashKind::Signal(sig) => {
            w.push(b"kind=signal\ncode=");
            w.push_i32_dec(sig);
            w.push_byte(b'\n');
        }
        CrashKind::Exception(code) => {
            w.push(b"kind=exception\ncode=");
            w.push_u64_hex(u64::from(code));
            w.push_byte(b'\n');
        }
        CrashKind::ObjCException => {
            w.push(b"kind=objc\n");
        }
    }
    if let Some(addr) = raw.fault_address {
        w.push(b"fault=");
        w.push_u64_hex(addr);
        w.push_byte(b'\n');
    }
    w.push(b"version=");
    w.push_escaped(env!("CARGO_PKG_VERSION").as_bytes());
    w.push(b"\nos=");
    w.push_escaped(std::env::consts::OS.as_bytes());
    w.push(b"\narch=");
    w.push_escaped(std::env::consts::ARCH.as_bytes());
    w.push_byte(b'\n');

    if let Some(backend) = raw.backend {
        w.push(b"backend=");
        w.push_escaped(backend.as_bytes());
        w.push_byte(b'\n');
    }
    if let Some(stage) = raw.frame_stage {
        w.push(b"stage=");
        w.push_escaped(stage.breadcrumb_name().as_bytes());
        w.push_byte(b'\n');
    }
    if !raw.exc_name.is_empty() {
        w.push(b"exc_name=");
        w.push_escaped(raw.exc_name);
        w.push_byte(b'\n');
    }
    if !raw.exc_reason.is_empty() {
        w.push(b"exc_reason=");
        w.push_escaped(raw.exc_reason);
        w.push_byte(b'\n');
    }

    let limit = raw.pcs.len().min(MAX_FRAMES);
    for &pc in &raw.pcs[..limit] {
        if pc == 0 {
            continue;
        }
        let saved = w.pos;
        w.push(b"frame=");
        if let Some(module) = resolve(pc) {
            let offset = pc.saturating_sub(module.base) as u64;
            w.push_u64_hex(offset);
            w.push_byte(b'\t');
            w.push_escaped(module.name_bytes());
            w.push_byte(b'\t');
            w.push_escaped(module.build_id_bytes());
        } else {
            w.push_u64_hex(pc as u64);
            w.push(b"\t\t");
        }
        w.push_byte(b'\n');
        // Roll back a partially truncated trailing frame line.
        if w.pos == w.buf.len() && w.buf[w.pos - 1] != b'\n' {
            w.pos = saved;
            break;
        }
    }
    w.len()
}

fn unescape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn parse_u64_hex(s: &str) -> Option<u64> {
    let digits = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))?;
    u64::from_str_radix(digits, 16).ok()
}

/// Parses a serialized crash report written by [`write_report`]. Returns `None` if the header or
/// required `kind` / `code` fields are missing or malformed.
pub(super) fn parse_report(bytes: &[u8]) -> Option<CrashReport> {
    if bytes.len() as u64 > MAX_REPORT_FILE_BYTES {
        return None;
    }
    let text = String::from_utf8_lossy(bytes);
    let mut lines = text.lines();
    if lines.next()? != "rune-crash 1" {
        return None;
    }

    let mut kind_tag: Option<&str> = None;
    let mut code_raw: Option<&str> = None;
    let mut fault_address = None;
    let mut rune_version = String::new();
    let mut os = String::new();
    let mut arch = String::new();
    let mut backend = None;
    let mut frame_stage = None;
    let mut exception_name = None;
    let mut exception_reason = None;
    let mut frames = Vec::new();

    for line in lines {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key {
            "kind" => kind_tag = Some(value),
            "code" => code_raw = Some(value),
            "fault" => fault_address = parse_u64_hex(value),
            "version" => rune_version = unescape(value),
            "os" => os = unescape(value),
            "arch" => arch = unescape(value),
            "backend" if !value.is_empty() => backend = Some(unescape(value)),
            "stage" => frame_stage = FrameStage::from_breadcrumb_name(value),
            "exc_name" if !value.is_empty() => exception_name = Some(unescape(value)),
            "exc_reason" if !value.is_empty() => exception_reason = Some(unescape(value)),
            "frame" if frames.len() < MAX_FRAMES => {
                let mut parts = value.splitn(3, '\t');
                let Some(offset) = parts.next().and_then(parse_u64_hex) else {
                    continue;
                };
                let module = parts.next().map(unescape).unwrap_or_default();
                let build_id = parts
                    .next()
                    .filter(|s| !s.is_empty())
                    .map(unescape);
                frames.push(CrashFrame {
                    module,
                    build_id,
                    offset,
                });
            }
            _ => {}
        }
    }

    let kind = match kind_tag? {
        "signal" => CrashKind::Signal(code_raw?.parse::<i32>().ok()?),
        "exception" => {
            let raw = code_raw?;
            let parsed = parse_u64_hex(raw).or_else(|| raw.parse::<u64>().ok())?;
            CrashKind::Exception(u32::try_from(parsed).ok()?)
        }
        "objc" => CrashKind::ObjCException,
        _ => return None,
    };

    Some(CrashReport {
        kind,
        fault_address,
        frames,
        rune_version,
        os,
        arch,
        backend,
        frame_stage,
        exception_name,
        exception_reason,
    })
}
