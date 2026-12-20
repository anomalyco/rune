//! Plain-ASCII + admitted punctuation/isolate fast paths for [`super::Analyzer`].

#![forbid(unsafe_code)]

use rune_unicode::line_break_boundaries;

use super::super::ascii_table::{PUNCT_CHARS, decode_punct_at, punct_tok};
use super::super::break_table::chromium_break_override;
use super::super::unicode::{EmojiSegmentationCategory, Whitespace};
use super::super::{BaseDirection, BidiLevel};
use super::{
    ASCII_WB, Analysis, Analyzer, CharInfo, F_CONTRIBUTES, F_GRAPHEME_START, F_L1_RESETTABLE,
    F_L1_X9_TRANSPARENT, F_SOFT_WRAP, F_WORD_BOUNDARY, LineBreakConfig, LineBreakStrictness,
    UnicodeScript, WB_CR, WB_EXTENDNUMLET, WB_LF, WB_MIDLETTER, WB_MIDNUM, WB_MIDNUMLET, WB_OTHER,
    WB_SINGLE_QUOTE, WB_WSEGSPACE, ascii_base_info, ascii_is_word_boundary, line_break_options,
};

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

const UI_PUNCT_INFO: CharInfo = CharInfo {
    script: UnicodeScript::Common,
    whitespace: Whitespace::None,
    emoji_cat: EmojiSegmentationCategory::Other,
    flags: F_CONTRIBUTES,
};

const NNBSP_INFO: CharInfo = CharInfo {
    whitespace: Whitespace::OtherSpaceSeparator,
    ..UI_PUNCT_INFO
};

const ZWSP_INFO: CharInfo = CharInfo {
    flags: F_L1_X9_TRANSPARENT,
    ..UI_PUNCT_INFO
};

const ISOLATE_INFO: CharInfo = CharInfo {
    flags: F_L1_RESETTABLE,
    ..UI_PUNCT_INFO
};

#[inline]
const fn punct_base_info(slot: usize) -> CharInfo {
    match slot {
        SLOT_NNBSP => NNBSP_INFO,
        SLOT_ZWSP => ZWSP_INFO,
        SLOT_LRI | SLOT_PDI => ISOLATE_INFO,
        _ => UI_PUNCT_INFO,
    }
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
const FLB_BA_HY: u8 = 7;
const FLB_IN: u8 = 8;
const FLB_B2: u8 = 9;
const FLB_CLOSE: u8 = 10;
const FLB_CM: u8 = 11;
const FLB_PR_PO: u8 = 12;

const ASCII_FLB: [u8; 128] = {
    let mut t = [FLB_AL_NU; 128];
    t[b' ' as usize] = FLB_BARRIER;
    t[b'\r' as usize] = FLB_BARRIER;
    t[b'\n' as usize] = FLB_BARRIER;
    t[b'(' as usize] = FLB_OP;
    t[b'[' as usize] = FLB_OP;
    t[b'{' as usize] = FLB_OP;
    t[b'"' as usize] = FLB_QU;
    t[b'\'' as usize] = FLB_QU;
    t[b'-' as usize] = FLB_BA_HY;
    t[b'|' as usize] = FLB_BA_HY;
    t[b'!' as usize] = FLB_CLOSE;
    t[b'?' as usize] = FLB_CLOSE;
    t[b')' as usize] = FLB_CLOSE;
    t[b']' as usize] = FLB_CLOSE;
    t[b'}' as usize] = FLB_CLOSE;
    t[b',' as usize] = FLB_CLOSE;
    t[b'.' as usize] = FLB_CLOSE;
    t[b':' as usize] = FLB_CLOSE;
    t[b';' as usize] = FLB_CLOSE;
    t[b'/' as usize] = FLB_CLOSE;
    t[b'$' as usize] = FLB_PR_PO;
    t[b'+' as usize] = FLB_PR_PO;
    t[b'\\' as usize] = FLB_PR_PO;
    t[b'%' as usize] = FLB_PR_PO;
    t
};

#[inline]
const fn punct_flb(slot: usize) -> u8 {
    match slot {
        0..=2 => FLB_AL_NU,            // · (AI->AL), • (AL), × (AI->AL)
        3 => FLB_BA_HY,                // – (HH)
        4 => FLB_B2,                   // — (B2)
        5 => FLB_IN,                   // … (IN)
        6..=9 => FLB_QU,               // ‘, ’, “, ” (QU)
        SLOT_NNBSP => FLB_GL,          // U+202F (GL)
        SLOT_ZWSP => FLB_ZW,           // U+200B (ZW)
        SLOT_LRI | SLOT_PDI => FLB_CM, // U+2066, U+2069 (CM)
        _ => FLB_AL_NU,
    }
}

/// Resolves context-free UAX #14 pairs for the extended ASCII+punct alphabet when
/// `chromium_break_override` returned `None`, `ch != ' '`, `!cur_mand`, `!prev_mand`, and
/// `p_ch.is_some()` (so `eff_lb` is never `FLB_NONE`, `FLB_BARRIER`, or `FLB_CM`).
#[inline]
const fn fast_ext_lb(eff_lb: u8, cur_lb: u8, is_loose: bool) -> Option<bool> {
    match cur_lb {
        FLB_ZW => Some(false),                                          // LB7
        _ if eff_lb == FLB_ZW => Some(true),                            // LB8 (ZW ÷)
        FLB_CM => Some(false),                                          // LB9 (absorbed)
        _ if matches!(eff_lb, FLB_GL | FLB_OP | FLB_QU) => Some(false), // LB12, LB14, LB19/19a (!is_ea)
        FLB_GL => Some(eff_lb == FLB_BA_HY),                            // LB12a (BA|HY|HH ÷ GL)
        FLB_QU | FLB_CLOSE | FLB_BA_HY => Some(false),                  // LB13, LB15d, LB19/19a, LB21
        FLB_IN => Some(is_loose && eff_lb == FLB_IN),                   // LB22 + CSS Loose relax_in
        FLB_B2 => Some(eff_lb != FLB_B2),                               // LB17 / LB31
        _ if eff_lb == FLB_AL_NU => Some(false),                        // LB23/24/25/28/30 (!is_ea)
        _ => None,                                                      // rare contextual -> lazy lb_iter
    }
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
    fn push_ascii(&mut self, b: u8, levels: &mut Vec<BidiLevel>, info: &[CharInfo]) {
        if b == b'\r' || b == b'\n' {
            let ci = levels.len();
            levels.push(BidiLevel::new(0));
            reset_trailing_l1(levels, info, self.para_start, ci);
            self.depth = 0;
            self.overflow_iso = 0;
            self.para_start = ci + 1;
        } else {
            levels.push(BidiLevel::new(self.depth * 2));
        }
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
    fn finish(self, levels: &mut [BidiLevel], info: &[CharInfo]) {
        let end = levels.len();
        reset_trailing_l1(levels, info, self.para_start, end);
    }
}

/// Applies UAX #9 L1 trailing reset (to paragraph base level `0`) and X9/BN re-inheritance over
/// `para_start..end` (which contains no paragraph separators).
#[inline]
fn reset_trailing_l1(levels: &mut [BidiLevel], info: &[CharInfo], para_start: usize, end: usize) {
    let mut saw_x9 = false;
    let mut j = end;
    while j > para_start {
        let idx = j - 1;
        let ci = info[idx];
        if ci.is_l1_x9_transparent() {
            saw_x9 = true;
            j = idx;
        } else if ci.is_l1_resettable() {
            levels[idx] = BidiLevel::new(0);
            j = idx;
        } else {
            break;
        }
    }
    if saw_x9 {
        for k in j..end {
            if info[k].is_l1_x9_transparent() {
                levels[k] = if k == para_start { BidiLevel::new(0) } else { levels[k - 1] };
            }
        }
    }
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
        &mut self,
        text: &str,
        win_offset: usize,
        base_dir: BaseDirection,
        byte_order_ltr: bool,
        line_break: LineBreakConfig,
        no_wrap_ranges: &[(usize, usize)],
        punct_mask: u128,
        out: &mut Analysis,
    ) -> bool {
        let bytes = text.as_bytes();
        self.reserve_ascii_info(out, bytes.len());
        let has_lri = (punct_mask & LRI_VIRTUAL_BIT) != 0;
        let is_loose = line_break.strictness == LineBreakStrictness::Loose;
        let mut iso_state = (!byte_order_ltr && has_lri && base_dir != BaseDirection::Rtl)
            .then(|| LtrIsolateState::new(&mut out.levels, bytes.len()));
        let (mut pp_ch, mut p_ch) = (None, None);
        let (mut pp_wb, mut p_wb) = (WB_OTHER, WB_OTHER);
        let (mut prev_cr, mut prev_mand, mut wseg_clean) = (false, false, false);
        let (mut eff_lb, mut i) = (FLB_NONE, 0_usize);
        let mut lb_iter = None;
        while i < bytes.len() {
            let b = bytes[i];
            let (slot, ch, len, cur_wb, cur_lb, cur_mand, mut info) = if b < 0x80 {
                (
                    0,
                    char::from(b),
                    1,
                    ASCII_WB[usize::from(b)],
                    ASCII_FLB[usize::from(b)],
                    b == b'\n' || b == b'\r',
                    ascii_base_info(b),
                )
            } else if let Some((slot, len)) = decode_punct_at(bytes, i) {
                (
                    slot,
                    PUNCT_CHARS[slot],
                    len,
                    punct_wb(slot),
                    punct_flb(slot),
                    false,
                    punct_base_info(slot),
                )
            } else {
                out.clear();
                return false;
            };
            let is_g = !(prev_cr && ch == '\n');
            let is_w = if cur_wb == WB_FORMAT {
                wseg_clean = false;
                if i == 0 || p_wb == WB_CR || p_wb == WB_LF {
                    pp_wb = WB_OTHER;
                    p_wb = WB_OTHER;
                    true
                } else {
                    false
                }
            } else {
                let boundary = if i == 0
                    || (p_wb == WB_WSEGSPACE && cur_wb == WB_WSEGSPACE && !wseg_clean)
                {
                    true
                } else {
                    let next_wb = if matches!(
                        cur_wb,
                        WB_MIDLETTER | WB_MIDNUMLET | WB_MIDNUM | WB_SINGLE_QUOTE
                    ) {
                        next_non_format_wb(bytes, i + len)
                    } else {
                        WB_OTHER
                    };
                    ascii_is_word_boundary(pp_wb, p_wb, cur_wb, next_wb)
                };
                pp_wb = p_wb;
                p_wb = cur_wb;
                wseg_clean = cur_wb == WB_WSEGSPACE;
                boundary
            };
            let is_sw = if cur_mand || prev_mand {
                false
            } else if let Some(prev) = p_ch {
                match chromium_break_override(pp_ch, prev, ch) {
                    Some(v) => v,
                    None if ch == ' ' => false,
                    None => match fast_ext_lb(eff_lb, cur_lb, is_loose) {
                        Some(v) => v,
                        None => {
                            #[cfg(test)]
                            {
                                self.fast_punct_lb_fallbacks += 1;
                            }
                            let iter = lb_iter.get_or_insert_with(|| {
                                line_break_boundaries(text, line_break_options(line_break))
                                    .peekable()
                            });
                            while iter.peek().is_some_and(|&p| p < i) {
                                iter.next();
                            }
                            iter.peek() == Some(&i)
                        }
                    },
                }
            } else {
                false
            };
            if is_g {
                info.flags |= F_GRAPHEME_START;
            }
            if is_w {
                info.flags |= F_WORD_BOUNDARY;
            }
            if is_sw {
                info.flags |= F_SOFT_WRAP;
            }
            out.info.push(info);
            if let Some(iso) = &mut iso_state {
                if b < 0x80 {
                    iso.push_ascii(b, &mut out.levels, &out.info);
                } else {
                    iso.push_punct(slot, &mut out.levels);
                }
            }
            if cur_lb == FLB_CM {
                if matches!(eff_lb, FLB_NONE | FLB_BARRIER | FLB_ZW) {
                    eff_lb = FLB_AL_NU; // LB10
                }
            } else {
                eff_lb = cur_lb;
            }
            (pp_ch, p_ch, prev_cr, prev_mand) = (p_ch, Some(ch), ch == '\r', cur_mand);
            i += len;
        }
        self.apply_no_wrap_ranges(text, win_offset, false, no_wrap_ranges, &mut out.info);
        if let Some(iso) = iso_state {
            iso.finish(&mut out.levels, &out.info);
        } else if !byte_order_ltr && base_dir == BaseDirection::Rtl {
            self.resolve_bidi(text, base_dir, byte_order_ltr, has_lri, out);
        }
        #[cfg(test)]
        {
            self.fast_punct_hits += 1;
        }
        true
    }
}
