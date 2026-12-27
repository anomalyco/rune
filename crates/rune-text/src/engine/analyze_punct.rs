//! Plain-ASCII + admitted punctuation/isolate fast paths for [`super::Analyzer`].

#![forbid(unsafe_code)]

use std::iter::Peekable;

use rune_unicode::{LineBreakBoundaries, line_break_boundaries};

use super::super::ascii_table::{PUNCT_CHARS, UI_PUNCT_COUNT, decode_punct_at, punct_tok};
use super::super::break_table::chromium_break_override;
use super::super::unicode::{EmojiSegmentationCategory, Whitespace};
use super::super::{BaseDirection, BidiLevel};
use super::{
    ASCII_WB, Analysis, Analyzer, CharInfo, F_CONTRIBUTES, F_GRAPHEME_START, F_L1_RESETTABLE,
    F_L1_X9_TRANSPARENT, F_SOFT_WRAP, F_WORD_BOUNDARY, FF_GRAPHEME_START, FF_L1_RESETTABLE,
    FF_L1_X9_TRANSPARENT, FF_SOFT_WRAP, FF_WORD_BOUNDARY, LATIN_ASCII_INFO, LineBreakConfig,
    LineBreakStrictness, UnicodeScript, WB_ALETTER, WB_CR, WB_EXTENDNUMLET, WB_LF, WB_MIDLETTER,
    WB_MIDNUM, WB_MIDNUMLET, WB_NUMERIC, WB_OTHER, WB_SINGLE_QUOTE, WB_WSEGSPACE, ascii_base_info,
    ascii_is_word_boundary, compute_ascii_base_info, line_break_options,
};

pub(super) trait AnalysisSink: Copy {
    const DEFAULT_ALPHA: Self;
    fn reserve(analyzer: &Analyzer, out: &mut Vec<Self>, len: usize);
    fn clear_soft_wrap(&mut self);
    fn l1_x9(self) -> bool;
    fn l1_reset(self) -> bool;
    fn from_ascii(b: u8, extra: u8) -> Self;
    fn from_punct(slot: usize, extra: u8) -> Self;
    fn word_start_alpha() -> Self;
    fn space() -> Self;
    fn space_wb() -> Self;
}

impl AnalysisSink for CharInfo {
    const DEFAULT_ALPHA: Self = LATIN_ASCII_INFO;
    #[inline] fn reserve(analyzer: &Analyzer, out: &mut Vec<Self>, len: usize) { analyzer.reserve_ascii_vec(out, len); }
    #[inline] fn clear_soft_wrap(&mut self) { self.set_soft_wrap(false); }
    #[inline] fn l1_x9(self) -> bool { self.is_l1_x9_transparent() }
    #[inline] fn l1_reset(self) -> bool { self.is_l1_resettable() }
    #[inline] fn from_ascii(b: u8, extra: u8) -> Self { let mut i = ascii_base_info(b); i.flags |= u16::from(extra); i }
    #[inline] fn from_punct(slot: usize, extra: u8) -> Self { let mut i = punct_base_info(slot); i.flags |= u16::from(extra); i }
    #[inline] fn word_start_alpha() -> Self { LATIN_WORD_START_INFO }
    #[inline] fn space() -> Self { SPACE_INFO }
    #[inline] fn space_wb() -> Self { SPACE_WB_INFO }
}

impl AnalysisSink for u8 {
    const DEFAULT_ALPHA: Self = FF_GRAPHEME_START;
    #[inline] fn reserve(_analyzer: &Analyzer, out: &mut Vec<Self>, len: usize) { out.reserve(len); }
    #[inline] fn clear_soft_wrap(&mut self) { *self &= !FF_SOFT_WRAP; }
    #[inline] fn l1_x9(self) -> bool { (self & FF_L1_X9_TRANSPARENT) != 0 }
    #[inline] fn l1_reset(self) -> bool { (self & FF_L1_RESETTABLE) != 0 }
    #[inline] fn from_ascii(b: u8, extra: u8) -> Self {
        extra | if matches!(b, b' ' | b'\r' | b'\n') { FF_L1_RESETTABLE } else { 0 }
    }
    #[inline] fn from_punct(slot: usize, extra: u8) -> Self {
        extra | match slot { SLOT_ZWSP => FF_L1_X9_TRANSPARENT, SLOT_LRI | SLOT_PDI => FF_L1_RESETTABLE, _ => 0 }
    }
    #[inline] fn word_start_alpha() -> Self { FF_GRAPHEME_START | FF_WORD_BOUNDARY | FF_SOFT_WRAP }
    #[inline] fn space() -> Self { FF_GRAPHEME_START | FF_L1_RESETTABLE }
    #[inline] fn space_wb() -> Self { FF_GRAPHEME_START | FF_WORD_BOUNDARY | FF_L1_RESETTABLE }
}

struct AsciiBreakTable {
    row_of: [u8; 95],
    rows: [[u64; 2]; 5],
}

static ASCII_BREAK_TABLE: AsciiBreakTable = {
    let mut row_of = [0_u8; 95];
    let mut rows = [[0_u64; 2]; 5];
    let space_row = ((1_u128 << 94) - 1) << 0x21; // `' '` breaks before `0x21..=0x7E`, not `' '`.
    rows[0] = [space_row as u64, (space_row >> 64) as u64];
    let mut len = 1_usize;
    let mut b = 0x21_u8;
    while b <= 0x7E {
        let mut row = 0_u128;
        let mut a = 0x21_u8;
        while a <= 0x7E {
            match chromium_break_override(None, b as char, a as char) {
                Some(true) => row |= 1_u128 << a,
                Some(false) => {}
                None => panic!("chromium_break_override must cover 0x21..=0x7E"),
            }
            a += 1;
        }
        let pair = [row as u64, (row >> 64) as u64];
        let mut idx = 0_usize;
        while idx < len && (rows[idx][0] != pair[0] || rows[idx][1] != pair[1]) {
            idx += 1;
        }
        if idx == len {
            assert!(len < rows.len(), "AsciiBreakTable row overflow");
            rows[len] = pair;
            len += 1;
        }
        row_of[(b - 0x20) as usize] = idx as u8;
        b += 1;
    }
    assert!(len == rows.len(), "unused AsciiBreakTable rows");
    AsciiBreakTable { row_of, rows }
};

/// Returns Chromium/Blink's break override for printable ASCII `before` and `after` (`0x20..=0x7E`),
/// returning `false` when `after == b' '` (UAX #14 LB7).
#[inline]
pub(super) fn chromium_break_override_ascii(pp_alnum: bool, before: u8, after: u8) -> bool {
    debug_assert!((0x20..=0x7E).contains(&before) && (0x20..=0x7E).contains(&after));
    if before == b'-' && after.is_ascii_digit() {
        return pp_alnum;
    }
    let row = ASCII_BREAK_TABLE.rows
        [usize::from(ASCII_BREAK_TABLE.row_of[usize::from(before - 0x20)])];
    (row[usize::from((after >> 6) & 1)] & (1_u64 << (after & 63))) != 0
}

pub(super) const WB_ASCII_COUNT: usize = 11;

/// `0` = never breaks, `1` = always breaks, `2` = breaks iff `pp_wb != cur_wb`,
/// `3` = breaks iff `next_wb != p_wb`.
pub(super) const ASCII_PAIR_WB: [[u8; WB_ASCII_COUNT]; WB_ASCII_COUNT] = {
    const REPS: [u8; 3] = [WB_OTHER, WB_ALETTER, WB_NUMERIC];
    let mut t = [[1_u8; WB_ASCII_COUNT]; WB_ASCII_COUNT];
    let mut p = 0_usize;
    while p < WB_ASCII_COUNT {
        let mut c = 0_usize;
        while c < WB_ASCII_COUNT {
            let (mut saw_t, mut saw_f, mut dep_pp, mut dep_n) = (false, false, false, false);
            let mut i = 0_usize;
            while i < REPS.len() {
                let mut j = 0_usize;
                while j < REPS.len() {
                    let v = ascii_is_word_boundary(REPS[i], p as u8, c as u8, REPS[j]);
                    saw_t |= v;
                    saw_f |= !v;
                    dep_pp |= v != ascii_is_word_boundary(WB_OTHER, p as u8, c as u8, REPS[j]);
                    dep_n |= v != ascii_is_word_boundary(REPS[i], p as u8, c as u8, WB_OTHER);
                    j += 1;
                }
                i += 1;
            }
            t[p][c] = if !saw_f { 1 } else if !saw_t { 0 } else if dep_pp && !dep_n { 2 } else {
                assert!(dep_n && !dep_pp, "ASCII_PAIR_WB entry depends on both neighbors");
                3
            };
            c += 1;
        }
        p += 1;
    }
    t
};

const LATIN_WORD_START_INFO: CharInfo = CharInfo {
    flags: F_CONTRIBUTES | F_GRAPHEME_START | F_WORD_BOUNDARY | F_SOFT_WRAP,
    ..LATIN_ASCII_INFO
};
const SPACE_INFO: CharInfo = {
    let mut info = compute_ascii_base_info(b' ');
    info.flags |= F_GRAPHEME_START;
    info
};
const SPACE_WB_INFO: CharInfo =
    CharInfo { flags: SPACE_INFO.flags | F_WORD_BOUNDARY, ..SPACE_INFO };

/// Returns the byte length of the longest leading printable-ASCII (`0x20..=0x7E`) prefix.
#[inline]
pub(super) fn scan_printable_ascii_prefix(bytes: &[u8]) -> usize {
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;
    let mut i = 0_usize;
    for c in bytes.chunks_exact(8) {
        let w = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        let bad = (w | w.wrapping_add(LO) | w.wrapping_sub(LO * 0x20)) & HI;
        if bad != 0 { return i + (bad.trailing_zeros() >> 3) as usize; }
        i += 8;
    }
    while i < bytes.len() && bytes[i].wrapping_sub(0x20) < 0x5F { i += 1; }
    i
}

#[inline]
fn pair_wb(pp_wb: u8, p_wb: u8, cur_wb: u8, tail: &[u8], off: usize, after_bytes: &[u8]) -> bool {
    match ASCII_PAIR_WB[usize::from(p_wb)][usize::from(cur_wb)] {
        0 => false,
        1 => true,
        2 => pp_wb != cur_wb,
        _ => {
            let next_wb = tail.get(off + 1).map_or_else(
                || next_non_format_wb(after_bytes, 0),
                |&nb| ASCII_WB[usize::from(nb)],
            );
            next_wb != p_wb
        }
    }
}

#[cfg(test)]
pub(super) fn extend_printable_ascii_tail(
    out: &mut Vec<CharInfo>, tail: &[u8], p_b: u8, pp_alnum: bool,
    pp_wb: &mut u8, p_wb: &mut u8, after_bytes: &[u8],
) {
    extend_printable_ascii_tail_into(out, tail, p_b, pp_alnum, pp_wb, p_wb, after_bytes);
}

/// Appends `S` entries for printable-ASCII (`0x20..=0x7E`) `tail` immediately following `p_b`,
/// using a `memset`-friendly fill for `u8` and a borrow-free 8-byte SWAR `non_alpha` skip.
#[inline]
pub(super) fn extend_printable_ascii_tail_into<S: AnalysisSink>(
    out: &mut Vec<S>, tail: &[u8], mut p_b: u8, mut pp_alnum: bool,
    pp_wb: &mut u8, p_wb: &mut u8, after_bytes: &[u8],
) {
    debug_assert!(p_b.wrapping_sub(0x20) < 0x5F && *p_wb == ASCII_WB[usize::from(p_b)]);
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;
    let start = out.len();
    out.resize(start + tail.len(), S::DEFAULT_ALPHA);
    let dst = &mut out[start..];
    let (mut l_pp_wb, mut l_p_wb, mut off, len) = (*pp_wb, *p_wb, 0_usize, tail.len());
    while off < len {
        let tb = tail[off];
        debug_assert!(tb.wrapping_sub(0x20) < 0x5F);
        if l_p_wb == WB_ALETTER && tb.is_ascii_alphabetic() {
            l_pp_wb = WB_ALETTER;
            off += 1;
            while off + 8 <= len {
                let c = &tail[off..off + 8];
                let w = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
                let low7 = w | (LO * 0x20);
                let non_alpha = !((low7.wrapping_add(LO * u64::from(128 - b'a')))
                    & !(low7.wrapping_add(LO * u64::from(127 - b'z')))) & HI;
                if non_alpha != 0 { off += (non_alpha.trailing_zeros() >> 3) as usize; break; }
                off += 8;
            }
            continue;
        }
        if l_p_wb == WB_WSEGSPACE {
            (pp_alnum, p_b, l_pp_wb) = (false, tb, WB_WSEGSPACE);
            dst[off] = if tb.is_ascii_alphabetic() {
                l_p_wb = WB_ALETTER; S::word_start_alpha()
            } else if tb == b' ' {
                S::space()
            } else {
                l_p_wb = ASCII_WB[usize::from(tb)];
                S::from_ascii(tb, FF_GRAPHEME_START | FF_WORD_BOUNDARY | FF_SOFT_WRAP)
            };
        } else if l_p_wb == WB_ALETTER || l_p_wb == WB_NUMERIC {
            if tb == b' ' {
                (pp_alnum, p_b, l_pp_wb, l_p_wb, dst[off]) = (true, b' ', l_p_wb, WB_WSEGSPACE, S::space_wb());
            } else {
                let twb = ASCII_WB[usize::from(tb)];
                let tw = pair_wb(l_pp_wb, l_p_wb, twb, tail, off, after_bytes);
                dst[off] = S::from_ascii(tb, FF_GRAPHEME_START | if tw { FF_WORD_BOUNDARY } else { 0 });
                (pp_alnum, p_b, l_pp_wb, l_p_wb) = (true, tb, l_p_wb, twb);
            }
        } else {
            debug_assert!(!p_b.is_ascii_alphanumeric());
            let twb = ASCII_WB[usize::from(tb)];
            let tw = pair_wb(l_pp_wb, l_p_wb, twb, tail, off, after_bytes);
            let tsw = chromium_break_override_ascii(pp_alnum, p_b, tb);
            dst[off] = S::from_ascii(tb, FF_GRAPHEME_START | if tw { FF_WORD_BOUNDARY } else { 0 } | if tsw { FF_SOFT_WRAP } else { 0 });
            (pp_alnum, p_b, l_pp_wb, l_p_wb) = (false, tb, l_p_wb, twb);
        }
        off += 1;
    }
    (*pp_wb, *p_wb) = (l_pp_wb, l_p_wb);
}

const SLOT_NNBSP: usize = 10;
const SLOT_ZWSP: usize = 11;
const SLOT_LRI: usize = 12;
const SLOT_PDI: usize = 13;

const _: () = {
    assert!(PUNCT_CHARS.len() == 14);
    assert!(PUNCT_CHARS[SLOT_NNBSP] == '\u{202F}');
    assert!(PUNCT_CHARS[SLOT_ZWSP] == '\u{200B}');
    assert!(PUNCT_CHARS[SLOT_LRI] == '\u{2066}');
    assert!(PUNCT_CHARS[SLOT_PDI] == '\u{2069}');
};

const UI_PUNCT_INFO: CharInfo = CharInfo { script: UnicodeScript::Common, whitespace: Whitespace::None, emoji_cat: EmojiSegmentationCategory::Other, flags: F_CONTRIBUTES };
const NNBSP_INFO: CharInfo = CharInfo { whitespace: Whitespace::OtherSpaceSeparator, ..UI_PUNCT_INFO };
const ZWSP_INFO: CharInfo = CharInfo { flags: F_L1_X9_TRANSPARENT, ..UI_PUNCT_INFO };
const ISOLATE_INFO: CharInfo = CharInfo { flags: F_L1_RESETTABLE, ..UI_PUNCT_INFO };

#[inline]
const fn punct_base_info(slot: usize) -> CharInfo {
    match slot { SLOT_NNBSP => NNBSP_INFO, SLOT_ZWSP => ZWSP_INFO, SLOT_LRI | SLOT_PDI => ISOLATE_INFO, _ => UI_PUNCT_INFO }
}

const WB_FORMAT: u8 = 11;

#[inline]
const fn punct_wb(slot: usize) -> u8 {
    match slot {
        0 => WB_MIDLETTER,                // U+00B7 ·
        6 | 7 => WB_MIDNUMLET,            // U+2018 ‘, U+2019 ’
        SLOT_NNBSP => WB_EXTENDNUMLET,    // U+202F NNBSP
        SLOT_LRI | SLOT_PDI => WB_FORMAT, // U+2066 LRI, U+2069 PDI
        _ => WB_OTHER,                    // •, ×, –, —, …, “, ”, ZWSP
    }
}

#[inline]
fn next_non_format_wb(bytes: &[u8], mut pos: usize) -> u8 {
    while let Some(&b) = bytes.get(pos) {
        if b < 0x80 {
            return ASCII_WB[usize::from(b)];
        }
        let Some((slot, len)) = decode_punct_at(bytes, pos) else {
            return WB_OTHER;
        };
        let wb = punct_wb(slot);
        if wb != WB_FORMAT {
            return wb;
        }
        pos += len;
    }
    WB_OTHER
}

const FLB_NONE: u8 = 0;
const FLB_BARRIER: u8 = 1;
const FLB_ZW: u8 = 2;
const FLB_GL: u8 = 3;
const FLB_AL_NU: u8 = 4;
const FLB_OP: u8 = 5;
const FLB_QU: u8 = 6;
const FLB_HY: u8 = 7;
const FLB_IN: u8 = 8;
const FLB_B2: u8 = 9;
const FLB_CLOSE: u8 = 10;
const FLB_CM: u8 = 11;
const FLB_PR_PO: u8 = 12;
const FLB_BA: u8 = 13;
pub(super) const FLB_COUNT: usize = 14;

const FLB_RES_NO: u8 = 0;
const FLB_RES_YES: u8 = 1;
const FLB_RES_LOOSE: u8 = 2;
const FLB_RES_FALLBACK: u8 = 3;

const fn set_all(mut t: [u8; 128], bs: &[u8], v: u8) -> [u8; 128] {
    let mut k = 0;
    while k < bs.len() { t[bs[k] as usize] = v; k += 1; }
    t
}
const ASCII_FLB: [u8; 128] = {
    let t = set_all([FLB_AL_NU; 128], b" \r\n", FLB_BARRIER);
    let t = set_all(set_all(set_all(t, b"([{", FLB_OP), b"\"'", FLB_QU), b"-", FLB_HY);
    let t = set_all(t, b"|", FLB_BA);
    set_all(set_all(t, b"!?)]},.:;/", FLB_CLOSE), b"$+\\%", FLB_PR_PO)
};

#[inline]
const fn punct_flb(slot: usize) -> u8 {
    match slot {
        0 => FLB_CLOSE,                // · (IS in Unicode 18)
        1..=2 => FLB_AL_NU,            // • (AL), × (AI->AL)
        3 => FLB_BA,                   // – (BA in Unicode 18)
        4 => FLB_B2,                   // — (B2)
        5 => FLB_IN,                   // … (IN)
        6..=9 => FLB_QU,               // ‘, ’, “, ” (QU)
        SLOT_NNBSP => FLB_GL,          // U+202F (GL)
        SLOT_ZWSP => FLB_ZW,           // U+200B (ZW)
        SLOT_LRI | SLOT_PDI => FLB_CM, // U+2066, U+2069 (CM)
        _ => FLB_AL_NU,
    }
}

const fn compute_fast_ext_lb(eff_lb: u8, cur_lb: u8) -> u8 {
    match cur_lb {
        FLB_ZW => FLB_RES_NO,                                          // LB7
        _ if eff_lb == FLB_ZW => FLB_RES_YES,                          // LB8 (ZW ÷)
        FLB_CM => FLB_RES_NO,                                          // LB9 (absorbed)
        _ if matches!(eff_lb, FLB_GL | FLB_OP | FLB_QU) => FLB_RES_NO, // LB12, LB14, LB19/19a (!is_ea)
        FLB_GL if eff_lb == FLB_HY => FLB_RES_YES,                     // LB12a (HY ÷ GL; BA × GL in Unicode 18)
        FLB_GL | FLB_QU | FLB_CLOSE | FLB_HY | FLB_BA => FLB_RES_NO,   // LB12a, LB13, LB15d, LB19/19a, LB21
        FLB_IN if eff_lb == FLB_IN => FLB_RES_LOOSE,                   // LB22 + CSS Loose relax_in
        FLB_IN => FLB_RES_NO,                                          // LB22
        FLB_B2 if eff_lb != FLB_B2 => FLB_RES_YES,                     // LB31
        FLB_B2 => FLB_RES_NO,                                          // LB17
        _ if eff_lb == FLB_AL_NU => FLB_RES_NO,                        // LB23/24/25/28/30 (!is_ea)
        _ => FLB_RES_FALLBACK,                                         // rare contextual -> lazy lb_iter
    }
}

static FAST_EXT_LB: [[u8; FLB_COUNT]; FLB_COUNT] = {
    let mut t = [[FLB_RES_FALLBACK; FLB_COUNT]; FLB_COUNT];
    let mut e = 0_usize;
    while e < FLB_COUNT {
        let mut c = 0_usize;
        while c < FLB_COUNT {
            t[e][c] = compute_fast_ext_lb(e as u8, c as u8);
            c += 1;
        }
        e += 1;
    }
    t
};

/// Resolves context-free UAX #14 pairs for the extended ASCII+punct alphabet when
/// `chromium_break_override` returned `None`, `ch != ' '`, `!cur_mand`, `!prev_mand`, and
/// `p_ch.is_some()` (so `eff_lb` is never `FLB_NONE`, `FLB_BARRIER`, or `FLB_CM`).
#[inline]
pub(super) fn fast_ext_lb(eff_lb: u8, cur_lb: u8, is_loose: bool) -> Option<bool> {
    match FAST_EXT_LB[usize::from(eff_lb)][usize::from(cur_lb)] {
        FLB_RES_NO => Some(false),
        FLB_RES_YES => Some(true),
        FLB_RES_LOOSE => Some(is_loose),
        _ => None,
    }
}

type LazyLbIter<'a> = Option<Box<Peekable<LineBreakBoundaries<'a>>>>;

#[cold]
#[inline(never)]
fn query_lb_fallback<'a>(
    lb_iter: &mut LazyLbIter<'a>,
    text: &'a str,
    line_break: LineBreakConfig,
    byte_pos: usize,
) -> bool {
    let iter = lb_iter.get_or_insert_with(|| {
        Box::new(line_break_boundaries(text, line_break_options(line_break)).peekable())
    });
    while iter.peek().is_some_and(|&p| p < byte_pos) {
        iter.next();
    }
    iter.peek() == Some(&byte_pos)
}

const LRI_VIRTUAL_BIT: u128 = 1_u128 << punct_tok(SLOT_LRI);
// `BidiLevel::MAX == 125`; `next_even(124) == 126 > 125`, so at most 62 LTR isolate levels nest.
const MAX_LTR_ISOLATE_DEPTH: u8 = BidiLevel::MAX.to_u8() / 2;

struct LtrIsolateState {
    depth: u8,
    overflow_iso: u32,
    para_start: usize,
}

impl LtrIsolateState {
    #[inline]
    fn new(out_levels: &mut Vec<BidiLevel>, reserve_len: usize) -> Self {
        out_levels.reserve(reserve_len);
        Self { depth: 0, overflow_iso: 0, para_start: 0 }
    }

    #[inline]
    fn push_newline<S: AnalysisSink>(&mut self, levels: &mut Vec<BidiLevel>, info: &[S]) {
        let ci = levels.len();
        levels.push(BidiLevel::new(0));
        reset_trailing_l1(levels, info, self.para_start, ci);
        (self.depth, self.overflow_iso, self.para_start) = (0, 0, ci + 1);
    }

    #[inline]
    fn push_ascii<S: AnalysisSink>(&mut self, b: u8, levels: &mut Vec<BidiLevel>, info: &[S]) {
        if b == b'\r' || b == b'\n' { self.push_newline(levels, info); } else { levels.push(BidiLevel::new(self.depth * 2)); }
    }

    #[inline]
    fn push_punct(&mut self, slot: usize, levels: &mut Vec<BidiLevel>) {
        let lvl = match slot {
            SLOT_LRI => {
                let cur = BidiLevel::new(self.depth * 2);
                if self.depth < MAX_LTR_ISOLATE_DEPTH && self.overflow_iso == 0 {
                    self.depth += 1;
                } else {
                    self.overflow_iso += 1;
                }
                cur
            }
            SLOT_PDI => {
                if self.overflow_iso > 0 {
                    self.overflow_iso -= 1;
                } else {
                    self.depth = self.depth.saturating_sub(1);
                }
                BidiLevel::new(self.depth * 2)
            }
            SLOT_ZWSP => {
                let ci = levels.len();
                if ci == self.para_start { BidiLevel::new(0) } else { levels[ci - 1] }
            }
            _ => BidiLevel::new(self.depth * 2),
        };
        levels.push(lvl);
    }

    #[inline]
    fn finish<S: AnalysisSink>(self, levels: &mut [BidiLevel], info: &[S]) {
        let end = levels.len();
        reset_trailing_l1(levels, info, self.para_start, end);
    }
}

/// Applies UAX #9 L1 trailing reset (to paragraph base level `0`) and X9/BN re-inheritance over
/// `para_start..end` (which contains no paragraph separators).
#[inline]
fn reset_trailing_l1<S: AnalysisSink>(levels: &mut [BidiLevel], info: &[S], para_start: usize, end: usize) {
    let (mut saw_x9, mut j) = (false, end);
    while j > para_start {
        let (idx, ci) = (j - 1, info[j - 1]);
        if ci.l1_x9() { saw_x9 = true; j = idx; }
        else if ci.l1_reset() { levels[idx] = BidiLevel::new(0); j = idx; }
        else { break; }
    }
    if saw_x9 {
        for k in j..end {
            if info[k].l1_x9() {
                levels[k] = if k == para_start { BidiLevel::new(0) } else { levels[k - 1] };
            }
        }
    }
}

/// Lazily expands compact 1-byte `fast_flags` into full `CharInfo` on any slow-path bail-out.
#[cold]
#[inline(never)]
pub(super) fn materialize_info(out: &mut Analysis, text: &str) {
    const KEEP: u8 = FF_GRAPHEME_START | FF_WORD_BOUNDARY | FF_SOFT_WRAP;
    debug_assert!(out.info.is_empty());
    let bytes = text.as_bytes();
    out.info.reserve(out.fast_flags.len());
    if bytes.len() == out.fast_flags.len() {
        for (&b, &ff) in bytes.iter().zip(&out.fast_flags) {
            out.info.push(CharInfo::from_ascii(b, ff & KEEP));
        }
    } else {
        let mut i = 0_usize;
        for &ff in &out.fast_flags {
            let b = bytes[i];
            let info = if b < 0x80 {
                i += 1;
                CharInfo::from_ascii(b, ff & KEEP)
            } else {
                let (slot, len) = decode_punct_at(bytes, i).expect("verified punct scalar");
                i += len;
                CharInfo::from_punct(slot, ff & KEEP)
            };
            out.info.push(info);
        }
        debug_assert_eq!(i, bytes.len());
    }
    out.fast_flags.clear();
}

impl Analyzer {
    pub(super) fn analyze_no_wrap_ascii_punct(
        &mut self,
        text: &str,
        base_dir: BaseDirection,
        byte_order_ltr: bool,
        punct_mask: u128,
        out: &mut Analysis,
    ) {
        let bytes = text.as_bytes();
        self.reserve_ascii_info(out, bytes.len());
        let has_lri = (punct_mask & LRI_VIRTUAL_BIT) != 0;
        let mut iso_state = (!byte_order_ltr && has_lri && base_dir != BaseDirection::Rtl)
            .then(|| LtrIsolateState::new(&mut out.levels, bytes.len()));
        let (mut i, mut prev_cr) = (0_usize, false);
        while i < bytes.len() {
            let b = bytes[i];
            if b < 0x80 {
                let mut info = ascii_base_info(b);
                if !(prev_cr && b == b'\n') {
                    info.flags |= F_GRAPHEME_START;
                }
                prev_cr = b == b'\r';
                out.info.push(info);
                if let Some(iso) = &mut iso_state {
                    iso.push_ascii(b, &mut out.levels, &out.info);
                }
                i += 1;
            } else {
                let (slot, len) = decode_punct_at(bytes, i).expect("verified punct scalar");
                if slot > SLOT_NNBSP {
                    out.l1_count += 1;
                    if slot != SLOT_ZWSP {
                        out.isolate_count += 1;
                    }
                }
                prev_cr = false;
                let mut info = punct_base_info(slot);
                info.flags |= F_GRAPHEME_START;
                out.info.push(info);
                if let Some(iso) = &mut iso_state {
                    iso.push_punct(slot, &mut out.levels);
                }
                i += len;
            }
        }
        if let Some(iso) = iso_state {
            iso.finish(&mut out.levels, &out.info);
        } else if !byte_order_ltr && base_dir == BaseDirection::Rtl {
            self.resolve_bidi(text, base_dir, byte_order_ltr, has_lri, out);
        }
        #[cfg(test)]
        {
            self.fast_punct_hits += 1;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_analyze_ascii_punct_fast(
        &mut self, text: &str, win_offset: usize, base_dir: BaseDirection, byte_order_ltr: bool,
        line_break: LineBreakConfig, no_wrap_ranges: &[(usize, usize)], ext_punct_mask: Option<u16>,
        compact: bool, out: &mut Analysis,
    ) -> bool {
        let (ok, saw_lri, has_iso) = if compact {
            let mut sink = std::mem::take(&mut out.fast_flags);
            let res = self.try_analyze_ascii_punct_into::<u8>(text, win_offset, base_dir, byte_order_ltr, line_break, no_wrap_ranges, ext_punct_mask, &mut sink, out);
            out.fast_flags = sink;
            res
        } else {
            let mut sink = std::mem::take(&mut out.info);
            let res = self.try_analyze_ascii_punct_into::<CharInfo>(text, win_offset, base_dir, byte_order_ltr, line_break, no_wrap_ranges, ext_punct_mask, &mut sink, out);
            out.info = sink;
            res
        };
        if !ok { out.clear(); return false; }
        if !has_iso && !byte_order_ltr && base_dir == BaseDirection::Rtl {
            self.resolve_bidi(text, base_dir, byte_order_ltr, saw_lri, out);
        }
        #[cfg(test)] { self.fast_punct_hits += 1; }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn try_analyze_ascii_punct_into<S: AnalysisSink>(
        &mut self, text: &str, win_offset: usize, base_dir: BaseDirection, byte_order_ltr: bool,
        line_break: LineBreakConfig, no_wrap_ranges: &[(usize, usize)], ext_punct_mask: Option<u16>,
        sink: &mut Vec<S>, out: &mut Analysis,
    ) -> (bool, bool, bool) {
        let bytes = text.as_bytes();
        S::reserve(self, sink, bytes.len());
        let is_loose = line_break.strictness == LineBreakStrictness::Loose;
        let track_iso = !byte_order_ltr && base_dir != BaseDirection::Rtl && ext_punct_mask.is_none_or(|m| (m & (1_u16 << SLOT_LRI)) != 0);
        let mut iso_state: Option<LtrIsolateState> = None;
        let (mut saw_lri, mut saw_ext_punct) = (false, false);
        let mut p_ch: Option<char> = None;
        let (mut pp_wb, mut p_wb) = (WB_OTHER, WB_OTHER);
        let (mut prev_cr, mut prev_mand, mut wseg_clean) = (false, false, false);
        let (mut eff_lb, mut i) = (FLB_NONE, 0_usize);
        let mut lb_iter: LazyLbIter<'_> = None;
        while i < bytes.len() {
            let b = bytes[i];
            if b.wrapping_sub(0x20) < 0x5F {
                let run_end = i + 1 + scan_printable_ascii_prefix(&bytes[i + 1..]);
                let cur_wb = ASCII_WB[usize::from(b)];
                let is_w = if i == 0 || (p_wb == WB_WSEGSPACE && cur_wb == WB_WSEGSPACE && !wseg_clean) {
                    true
                } else {
                    let next_wb = if matches!(cur_wb, WB_MIDLETTER | WB_MIDNUMLET | WB_MIDNUM | WB_SINGLE_QUOTE) {
                        if i + 1 < run_end { ASCII_WB[usize::from(bytes[i + 1])] } else { next_non_format_wb(bytes, run_end) }
                    } else { WB_OTHER };
                    ascii_is_word_boundary(pp_wb, p_wb, cur_wb, next_wb)
                };
                (pp_wb, p_wb) = (p_wb, cur_wb);
                // Printable-ASCII spans are maximal, so `prev` (when `!prev_mand`) is non-ASCII.
                let is_sw = if prev_mand || b == b' ' {
                    false
                } else if let Some(prev) = p_ch {
                    debug_assert!(!prev.is_ascii());
                    fast_ext_lb(eff_lb, ASCII_FLB[usize::from(b)], is_loose).unwrap_or_else(|| {
                        #[cfg(test)] { self.fast_punct_lb_fallbacks += 1; }
                        query_lb_fallback(&mut lb_iter, text, line_break, i)
                    })
                } else { false };
                let extra = FF_GRAPHEME_START | if is_w { FF_WORD_BOUNDARY } else { 0 } | if is_sw { FF_SOFT_WRAP } else { 0 };
                sink.push(S::from_ascii(b, extra));
                if i + 1 < run_end {
                    extend_printable_ascii_tail_into(
                        sink, &bytes[i + 1..run_end], b, p_ch.is_some_and(|c| c.is_ascii_alphanumeric()),
                        &mut pp_wb, &mut p_wb, &bytes[run_end..],
                    );
                }
                if let Some(iso) = &mut iso_state {
                    out.levels.resize(out.levels.len() + (run_end - i), BidiLevel::new(iso.depth * 2));
                }
                let last_b = bytes[run_end - 1];
                (p_ch, eff_lb, wseg_clean, prev_cr, prev_mand, i) = (Some(char::from(last_b)), ASCII_FLB[usize::from(last_b)], p_wb == WB_WSEGSPACE, false, false, run_end);
            } else if b == b'\r' || b == b'\n' {
                let extra = if !(prev_cr && b == b'\n') { FF_GRAPHEME_START } else { 0 }
                    | if !(p_wb == WB_CR && b == b'\n') { FF_WORD_BOUNDARY } else { 0 };
                (pp_wb, p_wb, wseg_clean) = (p_wb, if b == b'\r' { WB_CR } else { WB_LF }, false);
                sink.push(S::from_ascii(b, extra));
                if let Some(iso) = &mut iso_state { iso.push_newline(&mut out.levels, sink); }
                (eff_lb, p_ch, prev_cr, prev_mand, i) = (FLB_BARRIER, Some(char::from(b)), b == b'\r', true, i + 1);
            } else if b < 0x80 {
                return (false, false, false);
            } else if let Some((slot, len)) = decode_punct_at(bytes, i) {
                let (ch, cur_wb, cur_lb) = (PUNCT_CHARS[slot], punct_wb(slot), punct_flb(slot));
                if slot >= UI_PUNCT_COUNT {
                    saw_ext_punct = true;
                    if slot > SLOT_NNBSP {
                        out.l1_count += 1;
                        if slot != SLOT_ZWSP { out.isolate_count += 1; }
                    }
                    if slot == SLOT_LRI {
                        saw_lri = true;
                        if track_iso && iso_state.is_none() {
                            let cur_len = sink.len();
                            out.levels.reserve(bytes.len());
                            out.levels.resize(cur_len, BidiLevel::new(0));
                            iso_state = Some(LtrIsolateState { depth: 0, overflow_iso: 0, para_start: cur_len });
                        }
                    }
                }
                wseg_clean = false;
                let is_w = if cur_wb == WB_FORMAT {
                    if i == 0 || p_wb == WB_CR || p_wb == WB_LF { (pp_wb, p_wb) = (WB_OTHER, WB_OTHER); true } else { false }
                } else {
                    let boundary = i == 0 || {
                        let next_wb = if matches!(cur_wb, WB_MIDLETTER | WB_MIDNUMLET | WB_MIDNUM | WB_SINGLE_QUOTE) {
                            next_non_format_wb(bytes, i + len)
                        } else { WB_OTHER };
                        ascii_is_word_boundary(pp_wb, p_wb, cur_wb, next_wb)
                    };
                    (pp_wb, p_wb) = (p_wb, cur_wb);
                    boundary
                };
                // `ch` is non-ASCII, so `chromium_break_override` yields `Some(true)` only for `prev == ' '`.
                let is_sw = if prev_mand { false } else if let Some(prev) = p_ch {
                    prev == ' ' || fast_ext_lb(eff_lb, cur_lb, is_loose).unwrap_or_else(|| {
                        #[cfg(test)] { self.fast_punct_lb_fallbacks += 1; }
                        query_lb_fallback(&mut lb_iter, text, line_break, i)
                    })
                } else { false };
                let extra = FF_GRAPHEME_START | if is_w { FF_WORD_BOUNDARY } else { 0 } | if is_sw { FF_SOFT_WRAP } else { 0 };
                sink.push(S::from_punct(slot, extra));
                if let Some(iso) = &mut iso_state { iso.push_punct(slot, &mut out.levels); }
                if cur_lb == FLB_CM {
                    if matches!(eff_lb, FLB_NONE | FLB_BARRIER | FLB_ZW) { eff_lb = FLB_AL_NU; } // LB10
                } else { eff_lb = cur_lb; }
                (p_ch, prev_cr, prev_mand, i) = (Some(ch), false, false, i + len);
            } else {
                return (false, false, false);
            }
        }
        (out.is_plain_ascii, out.is_plain_ascii_or_ui_punct) = (false, !saw_ext_punct);
        self.apply_no_wrap_ranges(text, win_offset, false, no_wrap_ranges, sink);
        if let Some(iso) = iso_state { iso.finish(&mut out.levels, sink); return (true, saw_lri, true); }
        (true, saw_lri, false)
    }
}
