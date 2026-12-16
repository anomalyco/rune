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
    let a = starter as u32;
    let b = combining as u32;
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
    fn flush(&mut self, out: &mut String) {
        let slice = match &mut self.storage {
            MarkBuf::Inline { len: 0, .. } => return,
            MarkBuf::Inline { buf, len } => &mut buf[..*len],
            MarkBuf::Spill(vec) if vec.is_empty() => return,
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
        }
        for &(c, _) in slice.iter() {
            out.push(c);
        }
        match &mut self.storage {
            MarkBuf::Inline { len, .. } => *len = 0,
            MarkBuf::Spill(vec) => vec.clear(),
        }
        self.sorted = true;
        self.last_ccc = 0;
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

/// Clears `out` and writes the UAX #15 NFD (Canonical Decomposition) form of `input`.
pub fn decompose_nfd(input: &str, out: &mut String) {
    out.clear();
    let bytes = input.as_bytes();
    let mut ascii_end = 0usize;
    while ascii_end < bytes.len() && bytes[ascii_end] < 0x80 {
        ascii_end += 1;
    }
    if ascii_end == bytes.len() {
        out.push_str(input);
        return;
    }
    out.reserve(input.len());
    out.push_str(&input[..ascii_end]);
    let mut marks = MarkRun::new();
    let mut buf = ['\0'; 8];
    for ch in input[ascii_end..].chars() {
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
    let mut last_ccc = 0u8;
    for ch in input.chars() {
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

/// Clears `out` and writes the UAX #15 NFC (Canonical Composition) form of `input`.
pub fn normalize_nfc(input: &str, out: &mut String) {
    out.clear();
    if input.chars().all(|c| (c as u32) < 0x0300) {
        out.push_str(input);
        return;
    }
    let mut nfd = String::new();
    decompose_nfd(input, &mut nfd);
    let mut chars: Vec<char> = nfd.chars().collect();
    let mut starter: Option<usize> = None;
    let mut last_ccc = 0u8;
    let mut write = 0usize;
    for read in 0..chars.len() {
        let ch = chars[read];
        let ccc = canonical_combining_class(ch);
        if let Some(si) = starter
            && (last_ccc == 0 || last_ccc < ccc)
            && let Some(composed) = compose_canonical(chars[si], ch)
        {
            chars[si] = composed;
            continue;
        }
        if ccc == 0 {
            starter = Some(write);
            last_ccc = 0;
        } else {
            last_ccc = ccc;
        }
        chars[write] = ch;
        write += 1;
    }
    out.reserve(input.len());
    for &c in &chars[..write] {
        out.push(c);
    }
}

/// Returns the UAX #15 NFC form of `input`, borrowing when already normalized.
pub fn to_nfc(input: &str) -> Cow<'_, str> {
    if input.chars().all(|c| (c as u32) < 0x0300) {
        return Cow::Borrowed(input);
    }
    let mut out = String::new();
    normalize_nfc(input, &mut out);
    if out == input {
        Cow::Borrowed(input)
    } else {
        Cow::Owned(out)
    }
}
