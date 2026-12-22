//! UAX #15 canonical normalization (NFD + NFC) and `Canonical_Combining_Class`.

use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec::Vec;

use crate::tables::ccc::CCC_RANGES;
use crate::tables::comp::{COMP_BMP_KEYS, COMP_BMP_VALS, COMP_SUPP};
use crate::tables::decomp::{
    CJK_BMP_END, CJK_BMP_START, CJK_SUPP_END, CJK_SUPP_START, DECOMP_BMP1_KEYS, DECOMP_BMP1_VALS,
    DECOMP_BMP2_KEYS, DECOMP_BMP2_VALS, DECOMP_CJK_BMP, DECOMP_CJK_SUPP, DECOMP_SUPP1,
    DECOMP_SUPP2,
};

const HANGUL_S_BASE: u32 = 0xAC00;
const HANGUL_L_BASE: u32 = 0x1100;
const HANGUL_V_BASE: u32 = 0x1161;
const HANGUL_T_BASE: u32 = 0x11A7;
const HANGUL_L_COUNT: u32 = 19;
const HANGUL_V_COUNT: u32 = 21;
const HANGUL_T_COUNT: u32 = 28;
const HANGUL_N_COUNT: u32 = HANGUL_V_COUNT * HANGUL_T_COUNT;
const HANGUL_S_COUNT: u32 = HANGUL_L_COUNT * HANGUL_N_COUNT;

/// Result of a single non-recursive canonical decomposition step.
///
/// Undecomposable characters and canonical singletons both return `Singleton`;
/// compare the inner `char` against the input when distinguishing the two.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Decomposed {
    Singleton(char),
    Expansion(char, char),
}

#[inline(always)]
fn scalar(cp: u32) -> char {
    char::from_u32(cp).unwrap_or('\u{FFFD}')
}

/// Returns the UAX #15 `Canonical_Combining_Class` (`0..=255`) for `ch`.
#[inline]
pub fn canonical_combining_class(ch: char) -> u8 {
    let cp = ch as u32;
    if cp < 0x0300 {
        return 0;
    }
    let pos = CCC_RANGES.partition_point(|&e| (e & 0x001F_FFFF) <= cp);
    if pos == 0 {
        return 0;
    }
    let entry = CCC_RANGES[pos - 1];
    let lo = entry & 0x001F_FFFF;
    let len_m1 = (entry >> 21) & 0x7;
    if cp <= lo + len_m1 {
        (entry >> 24) as u8
    } else {
        0
    }
}

/// Performs one non-recursive canonical decomposition step (including Hangul).
#[inline]
pub fn decompose_canonical_one(ch: char) -> Decomposed {
    let cp = ch as u32;
    if cp < 0x00C0 {
        return Decomposed::Singleton(ch);
    }
    let s_idx = cp.wrapping_sub(HANGUL_S_BASE);
    if s_idx < HANGUL_S_COUNT {
        let t = s_idx % HANGUL_T_COUNT;
        if t == 0 {
            let l = s_idx / HANGUL_N_COUNT;
            let v = (s_idx % HANGUL_N_COUNT) / HANGUL_T_COUNT;
            return Decomposed::Expansion(scalar(HANGUL_L_BASE + l), scalar(HANGUL_V_BASE + v));
        }
        return Decomposed::Expansion(scalar(cp - t), scalar(HANGUL_T_BASE + t));
    }
    decompose_non_hangul(ch, cp)
}

fn decompose_non_hangul(ch: char, cp: u32) -> Decomposed {
    if cp >= CJK_BMP_START && cp <= CJK_BMP_END {
        let mapped = DECOMP_CJK_BMP[(cp - CJK_BMP_START) as usize];
        if mapped != 0 {
            return Decomposed::Singleton(scalar(u32::from(mapped)));
        }
        // Seven entries in U+FA6C..=U+FAD9 map to Plane 2; check `DECOMP_SUPP1`.
        return lookup_supp1(cp).map_or(Decomposed::Singleton(ch), Decomposed::Singleton);
    }
    if cp >= CJK_SUPP_START && cp <= CJK_SUPP_END {
        let o = ((cp - CJK_SUPP_START) * 3) as usize;
        let mapped = u32::from(DECOMP_CJK_SUPP[o])
            | (u32::from(DECOMP_CJK_SUPP[o + 1]) << 8)
            | (u32::from(DECOMP_CJK_SUPP[o + 2]) << 16);
        if mapped != 0 {
            return Decomposed::Singleton(scalar(mapped));
        }
        return Decomposed::Singleton(ch);
    }
    if cp < 0x10000 {
        let key = cp as u16;
        if let Ok(i) = DECOMP_BMP2_KEYS.binary_search(&key) {
            let v = DECOMP_BMP2_VALS[i];
            return Decomposed::Expansion(scalar(v & 0xFFFF), scalar(v >> 16));
        }
        if let Ok(i) = DECOMP_BMP1_KEYS.binary_search(&key) {
            return Decomposed::Singleton(scalar(u32::from(DECOMP_BMP1_VALS[i])));
        }
        return Decomposed::Singleton(ch);
    }
    if let Ok(i) = DECOMP_SUPP2.binary_search_by_key(&(cp as u64), |&e| e & 0x1F_FFFF) {
        let e = DECOMP_SUPP2[i];
        let a = ((e >> 21) & 0x1F_FFFF) as u32;
        let b = ((e >> 42) & 0x1F_FFFF) as u32;
        return Decomposed::Expansion(scalar(a), scalar(b));
    }
    lookup_supp1(cp).map_or(Decomposed::Singleton(ch), Decomposed::Singleton)
}

#[inline]
fn lookup_supp1(cp: u32) -> Option<char> {
    let i = DECOMP_SUPP1
        .binary_search_by_key(&(cp as u64), |&e| e & 0x1F_FFFF)
        .ok()?;
    Some(scalar(((DECOMP_SUPP1[i] >> 21) & 0x1F_FFFF) as u32))
}

/// Performs canonical pairwise composition (including Hangul), honoring
/// `Full_Composition_Exclusion`.
#[inline]
pub fn compose_canonical(starter: char, combining: char) -> Option<char> {
    let b = combining as u32;
    if b < 0x0300 {
        return None;
    }
    let a = starter as u32;
    let v = b.wrapping_sub(HANGUL_V_BASE);
    if v < HANGUL_V_COUNT {
        let l = a.wrapping_sub(HANGUL_L_BASE);
        if l < HANGUL_L_COUNT {
            return char::from_u32(HANGUL_S_BASE + l * HANGUL_N_COUNT + v * HANGUL_T_COUNT);
        }
        return None;
    }
    let t = b.wrapping_sub(HANGUL_T_BASE + 1);
    if t < HANGUL_T_COUNT - 1 {
        let s = a.wrapping_sub(HANGUL_S_BASE);
        if s < HANGUL_S_COUNT && s % HANGUL_T_COUNT == 0 {
            return char::from_u32(a + t + 1);
        }
        return None;
    }
    if a < 0x10000 && b < 0x10000 {
        let key = (a << 16) | b;
        let i = COMP_BMP_KEYS.binary_search(&key).ok()?;
        return char::from_u32(u32::from(COMP_BMP_VALS[i]));
    }
    let key = (u64::from(a) << 21) | u64::from(b);
    let i = COMP_SUPP.binary_search_by_key(&key, |&e| e >> 21).ok()?;
    char::from_u32((COMP_SUPP[i] & 0x1F_FFFF) as u32)
}

/// Recursively expands `ch` into `buf[..len]` (max canonical expansion in Unicode is 4).
#[inline]
fn expand_recursive(ch: char, buf: &mut [char; 8]) -> usize {
    let mut stack = [ch; 8];
    let mut sp = 1usize;
    let mut len = 0usize;
    while sp > 0 {
        sp -= 1;
        let cur = stack[sp];
        match decompose_canonical_one(cur) {
            Decomposed::Singleton(m) if m == cur => {
                buf[len] = cur;
                len += 1;
            }
            Decomposed::Singleton(m) => {
                stack[sp] = m;
                sp += 1;
            }
            Decomposed::Expansion(a, b) => {
                stack[sp] = b;
                stack[sp + 1] = a;
                sp += 2;
            }
        }
    }
    len
}

enum MarkBuf {
    Inline { buf: [(char, u8); 32], len: usize },
    Spill(Vec<(char, u8)>),
}

struct MarkRun {
    storage: MarkBuf,
    sorted: bool,
    last_ccc: u8,
}

impl MarkRun {
    #[inline]
    fn new() -> Self {
        Self {
            storage: MarkBuf::Inline {
                buf: [('\0', 0); 32],
                len: 0,
            },
            sorted: true,
            last_ccc: 0,
        }
    }

    #[inline]
    fn push(&mut self, ch: char, ccc: u8) {
        if ccc < self.last_ccc {
            self.sorted = false;
        }
        self.last_ccc = ccc;
        match &mut self.storage {
            MarkBuf::Inline { buf, len } if *len < buf.len() => {
                buf[*len] = (ch, ccc);
                *len += 1;
            }
            MarkBuf::Inline { buf, len } => {
                let mut vec = Vec::with_capacity(*len + 16);
                vec.extend_from_slice(&buf[..*len]);
                vec.push((ch, ccc));
                self.storage = MarkBuf::Spill(vec);
            }
            MarkBuf::Spill(vec) => vec.push((ch, ccc)),
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        match &self.storage {
            MarkBuf::Inline { len, .. } => *len == 0,
            MarkBuf::Spill(vec) => vec.is_empty(),
        }
    }

    #[inline]
    fn sorted_mut(&mut self) -> &mut [(char, u8)] {
        let slice = match &mut self.storage {
            MarkBuf::Inline { buf, len } => &mut buf[..*len],
            MarkBuf::Spill(vec) => vec.as_mut_slice(),
        };
        if !self.sorted {
            if slice.len() <= 32 {
                // Stable insertion sort for typical inline combining-mark runs (2–32 scalars).
                for i in 1..slice.len() {
                    let item = slice[i];
                    let mut j = i;
                    while j > 0 && slice[j - 1].1 > item.1 {
                        slice[j] = slice[j - 1];
                        j -= 1;
                    }
                    slice[j] = item;
                }
            } else {
                // Stable O(N + 256) counting sort for long heap-spilled runs.
                counting_sort_marks(slice);
            }
            self.sorted = true;
        }
        slice
    }

    #[inline]
    fn clear(&mut self) {
        match &mut self.storage {
            MarkBuf::Inline { len, .. } => *len = 0,
            MarkBuf::Spill(vec) => vec.clear(),
        }
        self.sorted = true;
        self.last_ccc = 0;
    }

    #[inline]
    fn flush(&mut self, out: &mut String) {
        if self.is_empty() {
            return;
        }
        for &(c, _) in self.sorted_mut().iter() {
            out.push(c);
        }
        self.clear();
    }
}

#[cold]
fn counting_sort_marks(slice: &mut [(char, u8)]) {
    let mut counts = [0usize; 256];
    for &(_, ccc) in slice.iter() {
        counts[usize::from(ccc)] += 1;
    }
    let mut offsets = [0usize; 256];
    let mut total = 0usize;
    for b in 0..256 {
        offsets[b] = total;
        total += counts[b];
    }
    let mut tmp = alloc::vec![('\0', 0u8); slice.len()];
    for &item in slice.iter() {
        let b = usize::from(item.1);
        let dst = offsets[b];
        tmp[dst] = item;
        offsets[b] = dst + 1;
    }
    slice.copy_from_slice(&tmp);
}

/// Returns the byte length of the longest leading ASCII (`< 0x80`) prefix.
#[inline]
fn ascii_prefix_len(bytes: &[u8]) -> usize {
    let (chunks, _) = bytes.as_chunks::<8>();
    let mut i = 0usize;
    for chunk in chunks {
        if (u64::from_ne_bytes(*chunk) & 0x8080_8080_8080_8080) != 0 {
            break;
        }
        i += 8;
    }
    while i < bytes.len() && bytes[i] < 0x80 {
        i += 1;
    }
    i
}

trait CharSink {
    fn push_char(&mut self, ch: char);
}

impl CharSink for String {
    #[inline]
    fn push_char(&mut self, ch: char) {
        self.push(ch);
    }
}

struct VerifySink<'a> {
    bytes: &'a [u8],
    cursor: usize,
    ok: bool,
}

impl VerifySink<'_> {
    #[inline]
    fn push_str(&mut self, s: &str) {
        if !self.ok {
            return;
        }
        let raw = s.as_bytes();
        if self.bytes[self.cursor..].starts_with(raw) {
            self.cursor += raw.len();
        } else {
            self.ok = false;
        }
    }
}

impl CharSink for VerifySink<'_> {
    #[inline]
    fn push_char(&mut self, ch: char) {
        if !self.ok {
            return;
        }
        let mut enc = [0u8; 4];
        self.push_str(ch.encode_utf8(&mut enc));
    }
}

/// Stably composes canonical-ordered `marks` into `starter` in place, returning
/// the count of uncomposed trailing marks retained in `marks[..write]`.
#[inline]
fn compose_marks(starter: &mut char, marks: &mut [(char, u8)]) -> usize {
    let mut write = 0usize;
    let mut last_ccc = 0u8;
    for read in 0..marks.len() {
        let (ch, ccc) = marks[read];
        if (last_ccc == 0 || last_ccc < ccc)
            && let Some(composed) = compose_canonical(*starter, ch)
        {
            *starter = composed;
            continue;
        }
        marks[write] = (ch, ccc);
        write += 1;
        last_ccc = ccc;
    }
    write
}

struct NfcCluster {
    starter: Option<char>,
    marks: MarkRun,
}

impl NfcCluster {
    #[inline]
    fn new(starter: Option<char>) -> Self {
        Self {
            starter,
            marks: MarkRun::new(),
        }
    }

    /// Feeds one recursively decomposed scalar. Returns `true` when `piece` is a
    /// starter that flushed any prior cluster without composing into it.
    #[inline]
    fn push_piece(&mut self, piece: char, sink: &mut impl CharSink) -> bool {
        let ccc = canonical_combining_class(piece);
        if ccc == 0 {
            return self.push_starter(piece, sink);
        }
        self.marks.push(piece, ccc);
        false
    }

    /// Flushes `self.marks` (stably sorted), composing into `self.starter` when
    /// present. Keeps `self.starter` only if every mark composed (`last_ccc == 0`)
    /// so a following starter remains unblocked for composition.
    fn drain_marks(&mut self, sink: &mut impl CharSink) {
        let slice = self.marks.sorted_mut();
        if let Some(mut starter) = self.starter.take() {
            let write = compose_marks(&mut starter, slice);
            if write == 0 {
                self.starter = Some(starter);
            } else {
                sink.push_char(starter);
                for &(c, _) in &slice[..write] {
                    sink.push_char(c);
                }
            }
        } else {
            for &(c, _) in slice.iter() {
                sink.push_char(c);
            }
        }
        self.marks.clear();
    }

    #[inline]
    fn push_starter(&mut self, ch: char, sink: &mut impl CharSink) -> bool {
        if !self.marks.is_empty() {
            self.drain_marks(sink);
        }
        if let Some(starter) = self.starter {
            if let Some(composed) = compose_canonical(starter, ch) {
                self.starter = Some(composed);
                return false;
            }
            sink.push_char(starter);
        }
        self.starter = Some(ch);
        true
    }

    #[inline]
    fn flush(&mut self, sink: &mut impl CharSink) {
        if !self.marks.is_empty() {
            self.drain_marks(sink);
        }
        if let Some(starter) = self.starter.take() {
            sink.push_char(starter);
        }
    }
}

/// Clears `out` and writes the UAX #15 NFD (Canonical Decomposition) form of `input`.
pub fn decompose_nfd(input: &str, out: &mut String) {
    out.clear();
    let bytes = input.as_bytes();
    let ascii_end = ascii_prefix_len(bytes);
    if ascii_end == bytes.len() {
        out.push_str(input);
        return;
    }
    out.reserve(input.len());
    out.push_str(&input[..ascii_end]);
    let mut marks = MarkRun::new();
    let mut buf = ['\0'; 8];
    let mut pos = ascii_end;
    while pos < bytes.len() {
        if bytes[pos] < 0x80 {
            marks.flush(out);
            let run = ascii_prefix_len(&bytes[pos..]);
            out.push_str(&input[pos..pos + run]);
            pos += run;
            continue;
        }
        let Some(ch) = input[pos..].chars().next() else {
            break;
        };
        pos += ch.len_utf8();
        if (ch as u32) < 0x00C0 {
            marks.flush(out);
            out.push(ch);
            continue;
        }
        let n = expand_recursive(ch, &mut buf);
        for &piece in &buf[..n] {
            let ccc = canonical_combining_class(piece);
            if ccc == 0 {
                marks.flush(out);
                out.push(piece);
            } else {
                marks.push(piece, ccc);
            }
        }
    }
    marks.flush(out);
}

/// Returns the UAX #15 NFD form of `input`, borrowing when already normalized.
pub fn to_nfd(input: &str) -> Cow<'_, str> {
    let bytes = input.as_bytes();
    let mut pos = ascii_prefix_len(bytes);
    if pos == bytes.len() {
        return Cow::Borrowed(input);
    }
    let mut last_ccc = 0u8;
    while pos < bytes.len() {
        if bytes[pos] < 0x80 {
            last_ccc = 0;
            pos += ascii_prefix_len(&bytes[pos..]);
            continue;
        }
        let Some(ch) = input[pos..].chars().next() else {
            break;
        };
        pos += ch.len_utf8();
        if (ch as u32) < 0x00C0 {
            last_ccc = 0;
            continue;
        }
        if !matches!(decompose_canonical_one(ch), Decomposed::Singleton(m) if m == ch) {
            let mut out = String::new();
            decompose_nfd(input, &mut out);
            return Cow::Owned(out);
        }
        let ccc = canonical_combining_class(ch);
        if ccc != 0 && ccc < last_ccc {
            let mut out = String::new();
            decompose_nfd(input, &mut out);
            return Cow::Owned(out);
        }
        last_ccc = ccc;
    }
    Cow::Borrowed(input)
}

/// Returns `true` when every byte represents a scalar below U+0300 (always NFC).
///
/// In valid UTF-8, U+0000..=U+02FF consists solely of bytes below `0xCC` (max `0xCB 0xBF`).
#[inline]
fn is_trivial_nfc(bytes: &[u8], ascii_end: usize) -> bool {
    ascii_end == bytes.len() || bytes[ascii_end..].iter().all(|&b| b < 0xCC)
}

/// Clears `out` and writes the UAX #15 NFC (Canonical Composition) form of `input`.
pub fn normalize_nfc(input: &str, out: &mut String) {
    out.clear();
    let bytes = input.as_bytes();
    let ascii_end = ascii_prefix_len(bytes);
    if is_trivial_nfc(bytes, ascii_end) {
        out.push_str(input);
        return;
    }
    out.reserve(input.len());
    normalize_nfc_from(input, ascii_end, out);
}

fn normalize_nfc_from(input: &str, ascii_end: usize, out: &mut String) {
    let bytes = input.as_bytes();
    // Hold back the final ASCII byte as the starter for any trailing combining mark.
    let initial_starter = if ascii_end > 0 {
        out.push_str(&input[..ascii_end - 1]);
        Some(char::from(bytes[ascii_end - 1]))
    } else {
        None
    };
    let mut cluster = NfcCluster::new(initial_starter);
    let mut buf = ['\0'; 8];
    let mut pos = ascii_end;
    while pos < bytes.len() {
        if bytes[pos] < 0x80 {
            cluster.flush(out);
            let end = pos + ascii_prefix_len(&bytes[pos..]);
            if end == bytes.len() {
                out.push_str(&input[pos..]);
                return;
            }
            out.push_str(&input[pos..end - 1]);
            cluster.starter = Some(char::from(bytes[end - 1]));
            pos = end;
            continue;
        }
        let Some(ch) = input[pos..].chars().next() else {
            break;
        };
        pos += ch.len_utf8();
        let n = expand_recursive(ch, &mut buf);
        for &piece in &buf[..n] {
            cluster.push_piece(piece, out);
        }
    }
    cluster.flush(out);
}

/// Returns the UAX #15 NFC form of `input`, borrowing when already normalized.
pub fn to_nfc(input: &str) -> Cow<'_, str> {
    let bytes = input.as_bytes();
    let ascii_end = ascii_prefix_len(bytes);
    if is_trivial_nfc(bytes, ascii_end) {
        return Cow::Borrowed(input);
    }
    let (mut committed, initial_starter) = if ascii_end > 0 {
        (ascii_end - 1, Some(char::from(bytes[ascii_end - 1])))
    } else {
        (0, None)
    };
    let mut sink = VerifySink {
        bytes,
        cursor: committed,
        ok: true,
    };
    let mut cluster = NfcCluster::new(initial_starter);
    let mut buf = ['\0'; 8];
    let mut pos = ascii_end;
    while pos < bytes.len() {
        if bytes[pos] < 0x80 {
            cluster.flush(&mut sink);
            if !sink.ok {
                return finish_owned_nfc(input, committed);
            }
            let end = pos + ascii_prefix_len(&bytes[pos..]);
            if end == bytes.len() {
                if sink.cursor == pos {
                    return Cow::Borrowed(input);
                }
                sink.push_str(&input[pos..]);
                break;
            }
            if sink.cursor == pos {
                committed = end - 1;
                sink.cursor = end - 1;
            } else {
                sink.push_str(&input[pos..end - 1]);
                if !sink.ok {
                    return finish_owned_nfc(input, committed);
                }
            }
            cluster.starter = Some(char::from(bytes[end - 1]));
            pos = end;
            continue;
        }
        let scalar_start = pos;
        let Some(ch) = input[pos..].chars().next() else {
            break;
        };
        pos += ch.len_utf8();
        let n = expand_recursive(ch, &mut buf);
        // Only advance `committed` on an input scalar boundary once the prior cluster
        // flushed byte-identically without composing with `buf[0]`.
        if cluster.push_piece(buf[0], &mut sink) && sink.ok && sink.cursor == scalar_start {
            committed = scalar_start;
        }
        if !sink.ok {
            return finish_owned_nfc(input, committed);
        }
        for &piece in &buf[1..n] {
            cluster.push_piece(piece, &mut sink);
            if !sink.ok {
                return finish_owned_nfc(input, committed);
            }
        }
    }
    cluster.flush(&mut sink);
    if sink.ok && sink.cursor == bytes.len() {
        Cow::Borrowed(input)
    } else {
        finish_owned_nfc(input, committed)
    }
}

#[cold]
#[inline(never)]
fn finish_owned_nfc(input: &str, committed: usize) -> Cow<'_, str> {
    let mut out = String::with_capacity(input.len());
    out.push_str(&input[..committed]);
    let tail = &input[committed..];
    let ascii_end = ascii_prefix_len(tail.as_bytes());
    if ascii_end == tail.len() {
        out.push_str(tail);
    } else {
        normalize_nfc_from(tail, ascii_end, &mut out);
    }
    Cow::Owned(out)
}

#[cfg(test)]
#[path = "normalize_fast_tests.rs"]
mod normalize_fast_tests;
