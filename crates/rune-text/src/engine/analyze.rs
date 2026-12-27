//! Single-pass text [`Analyzer`] with explicit [`AnalysisMode`] (`byte_order_ltr`, `no_wrap`),
//! plain-ASCII fast path, single-lookup `rune-unicode` property queries, zero-allocation
//! segmentation, `no_wrap_ranges`, Chromium line-break overrides, and OS dictionary boundary
//! integration via [`crate::segmenter::dictionary_words`].

#![forbid(unsafe_code)]

use rune_unicode::{
    BidiClass, BidiMirroringGlyph, GeneralCategory, LineBreakOptions,
    LineBreakStrictness as RuStrictness, LineBreakWordOption as RuWordOption,
    Script as UnicodeScript, bidi_mirroring_glyph, grapheme_boundaries, line_break_boundaries,
    lookup, word_break_boundaries,
};

#[path = "analyze_punct.rs"]
mod punct;
#[cfg(test)]
#[path = "analyze_punct_tests.rs"]
mod punct_tests;

use super::ascii_table::{PUNCT_VIRTUAL_MASK, UI_PUNCT_COUNT, punct_tok, scan_plain_ascii_or_punct};
use super::bidi::{BidiResolver, needs_bidi_resolution};
use super::break_table::chromium_break_override;
use super::unicode::{
    EmojiSegmentationCategory, Whitespace, contributes_to_shaping, should_force_normalize,
};
use super::{AnalysisMode, BaseDirection, BidiLevel};

/// CSS `line-break` strictness.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LineBreakStrictness { #[default] Normal, Loose, Strict, Anywhere }

/// CSS `word-break` mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WordBreakMode { #[default] Normal, BreakAll, KeepAll, KeepHangul }

/// Line-breaking configuration for [`Analyzer::analyze`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct LineBreakConfig {
    pub strictness: LineBreakStrictness,
    pub word_break: WordBreakMode,
    pub is_cj: bool,
}

/// Per-character analysis metadata produced by [`Analyzer::analyze`].
#[derive(Clone, Copy, Debug)]
pub struct CharInfo {
    pub script: UnicodeScript,
    pub whitespace: Whitespace,
    pub emoji_cat: EmojiSegmentationCategory,
    flags: u16,
}

const F_GRAPHEME_START: u16 = 1 << 0;
const F_WORD_BOUNDARY: u16 = 1 << 1;
const F_SOFT_WRAP: u16 = 1 << 2;
const F_CONTROL: u16 = 1 << 3;
const F_CONTRIBUTES: u16 = 1 << 4;
const F_FORCE_NORM: u16 = 1 << 5;
const F_EMOJI_PRES: u16 = 1 << 6;
const F_VAR_SEL: u16 = 1 << 7;
const F_REG_IND: u16 = 1 << 8;
const F_L1_RESETTABLE: u16 = 1 << 9;
const F_L1_X9_TRANSPARENT: u16 = 1 << 10;
pub(crate) const FF_GRAPHEME_START: u8 = 1 << 0;
pub(crate) const FF_WORD_BOUNDARY: u8 = 1 << 1;
pub(crate) const FF_SOFT_WRAP: u8 = 1 << 2;
const FF_L1_RESETTABLE: u8 = 1 << 3;
const FF_L1_X9_TRANSPARENT: u8 = 1 << 4;
const _: () = assert!(FF_GRAPHEME_START as u16 == F_GRAPHEME_START && FF_WORD_BOUNDARY as u16 == F_WORD_BOUNDARY && FF_SOFT_WRAP as u16 == F_SOFT_WRAP);

impl CharInfo {
    #[inline] pub const fn is_grapheme_start(self) -> bool { (self.flags & F_GRAPHEME_START) != 0 }
    #[inline] pub const fn is_word_boundary(self) -> bool { (self.flags & F_WORD_BOUNDARY) != 0 }
    #[inline] pub const fn is_soft_wrap_before(self) -> bool { (self.flags & F_SOFT_WRAP) != 0 }
    #[inline] pub const fn is_control(self) -> bool { (self.flags & F_CONTROL) != 0 }
    #[inline] pub const fn contributes_to_shaping(self) -> bool { (self.flags & F_CONTRIBUTES) != 0 }
    #[inline] pub const fn force_normalize(self) -> bool { (self.flags & F_FORCE_NORM) != 0 }
    #[inline] pub const fn is_emoji_presentation(self) -> bool { (self.flags & F_EMOJI_PRES) != 0 }
    #[inline] pub const fn is_variation_selector(self) -> bool { (self.flags & F_VAR_SEL) != 0 }
    #[inline] pub const fn is_region_indicator(self) -> bool { (self.flags & F_REG_IND) != 0 }
    #[inline] pub const fn is_l1_resettable(self) -> bool { (self.flags & F_L1_RESETTABLE) != 0 }
    #[inline] pub const fn is_l1_x9_transparent(self) -> bool { (self.flags & F_L1_X9_TRANSPARENT) != 0 }
    #[inline] fn set_soft_wrap(&mut self, v: bool) {
        if v { self.flags |= F_SOFT_WRAP; } else { self.flags &= !F_SOFT_WRAP; }
    }
}

/// Output of [`Analyzer::analyze`], reusable across paragraphs.
#[derive(Clone, Default)]
pub struct Analysis {
    pub info: Vec<CharInfo>,
    /// Compact 1-byte/char flags (`FF_*`) used instead of `info` when `fast_ltr` can shape directly;
    /// cleared and expanded lazily into `info` via `ensure_info` on any fallback path.
    pub(crate) fast_flags: Vec<u8>,
    pub levels: Vec<BidiLevel>,
    pub paragraph_level: BidiLevel,
    /// Per-paragraph `(char_start, base_level)` when paragraphs differ in base direction.
    pub para_levels: Vec<(u32, BidiLevel)>,
    /// Per-paragraph `(byte_start, base_level)` preconverted from [`Self::para_levels`] once during analysis.
    pub para_byte_levels: Vec<(u32, BidiLevel)>,
    pub is_plain_ascii: bool,
    pub(crate) is_plain_ascii_or_ui_punct: bool,
    pub(crate) l1_count: u32,
    pub(crate) isolate_count: u32,
    analyzed_text_len: Option<usize>,
}

impl Analysis {
    pub fn clear(&mut self) {
        self.info.clear();
        self.fast_flags.clear();
        self.levels.clear();
        self.paragraph_level = BidiLevel::new(0);
        self.para_levels.clear();
        self.para_byte_levels.clear();
        (self.is_plain_ascii, self.is_plain_ascii_or_ui_punct) = (false, false);
        (self.l1_count, self.isolate_count, self.analyzed_text_len) = (0, 0, None);
    }
    #[inline] pub fn char_info(&self) -> &[CharInfo] { &self.info }
    #[inline] pub(crate) fn char_len(&self) -> usize { if self.fast_flags.is_empty() { self.info.len() } else { self.fast_flags.len() } }
    #[inline] pub(crate) fn is_grapheme_start(&self, i: usize) -> bool {
        if self.fast_flags.is_empty() { self.info[i].is_grapheme_start() } else { (self.fast_flags[i] & FF_GRAPHEME_START) != 0 }
    }
    #[inline] pub(crate) fn ensure_info(&mut self, text: &str) { if !self.fast_flags.is_empty() { punct::materialize_info(self, text); } }
    #[inline] pub fn bidi_levels(&self) -> &[BidiLevel] { &self.levels }
    #[inline] pub fn paragraph_level(&self) -> BidiLevel { self.paragraph_level }
    #[inline] pub(crate) const fn analyzed_text_len(&self) -> Option<usize> { self.analyzed_text_len }
    #[inline] pub fn level_at(&self, i: usize) -> BidiLevel { self.levels.get(i).copied().unwrap_or(self.paragraph_level) }
}

/// Maximum element capacity retained in reusable per-call scratch buffers (`dict_scratch`,
/// `no_wrap_scratch`) after a call returns, bounding post-spike retention while keeping
/// steady-state calls allocation-free.
const MAX_RETAINED_SCRATCH_ELEMS: usize = 4_096;

/// Pre-scanned byte classification of the exact `text` passed to [`Analyzer::analyze_with_hint`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AnalysisScanHint {
    pub(crate) is_plain_ascii: bool,
    pub(crate) is_plain_ascii_or_ext_punct: bool,
    pub(crate) has_newline: bool,
    pub(crate) ext_punct_mask: u16,
    pub(crate) compact: bool,
}
impl AnalysisScanHint {
    #[inline] pub(crate) const fn with_compact(mut self, compact: bool) -> Self { self.compact = compact; self }
}

/// Reusable single-pass text analyzer.
pub struct Analyzer {
    bidi: BidiResolver,
    line_bounds: Vec<usize>,
    dict_bounds: Vec<usize>,
    dict_scratch: Vec<usize>,
    dict_runs: Vec<(usize, usize, bool)>,
    no_wrap_scratch: Vec<(usize, usize)>,
    analyze_calls: usize,
    analyzed_bytes: usize,
    edit_headroom_enabled: bool,
    #[cfg(test)]
    pub(super) fast_punct_hits: usize,
    #[cfg(test)]
    pub(super) fast_punct_lb_fallbacks: usize,
}

impl Default for Analyzer {
    fn default() -> Self {
        Self {
            bidi: BidiResolver::default(),
            line_bounds: Vec::new(),
            dict_bounds: Vec::new(),
            dict_scratch: Vec::new(),
            dict_runs: Vec::new(),
            no_wrap_scratch: Vec::new(),
            analyze_calls: 0,
            analyzed_bytes: 0,
            edit_headroom_enabled: true,
            #[cfg(test)]
            fast_punct_hits: 0,
            #[cfg(test)]
            fast_punct_lb_fallbacks: 0,
        }
    }
}

impl Analyzer {
    pub fn new() -> Self { Self::default() }

    #[inline]
    pub(crate) fn set_edit_headroom_enabled(&mut self, enabled: bool) {
        self.edit_headroom_enabled = enabled;
    }

    #[inline]
    fn reserve_ascii_info(&self, out: &mut Analysis, len: usize) { self.reserve_ascii_vec(&mut out.info, len); }
    #[inline]
    fn reserve_ascii_vec<T>(&self, buf: &mut Vec<T>, len: usize) {
        if self.edit_headroom_enabled { super::ascii_table::reserve_ascii_edit_headroom(buf, len); } else { buf.reserve(len); }
    }

    /// Total number of [`Analyzer::analyze`] invocations on this analyzer instance.
    #[doc(hidden)]
    #[inline]
    pub const fn analyze_calls(&self) -> usize { self.analyze_calls }

    /// Total UTF-8 bytes analyzed across all [`Analyzer::analyze`] invocations on this instance.
    #[doc(hidden)]
    #[inline]
    pub const fn analyzed_bytes(&self) -> usize { self.analyzed_bytes }

    /// Analyzes `text` into `out` in a single pass, choosing the ASCII fast path whenever valid.
    pub fn analyze(&mut self, text: &str, base_direction: BaseDirection, mode: AnalysisMode, line_break: LineBreakConfig, no_wrap_ranges: &[(usize, usize)], out: &mut Analysis) {
        self.analyze_with_hint(text, base_direction, mode, line_break, no_wrap_ranges, None, out);
    }

    /// Like [`Self::analyze`], reusing an optional [`AnalysisScanHint`] for the exact `text` slice.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn analyze_with_hint(&mut self, text: &str, base_direction: BaseDirection, mode: AnalysisMode, line_break: LineBreakConfig, no_wrap_ranges: &[(usize, usize)], hint: Option<AnalysisScanHint>, out: &mut Analysis) {
        let bytes = text.as_bytes();
        #[cfg(debug_assertions)]
        if let Some(h) = hint {
            let scanned = scan_plain_ascii_or_punct(bytes);
            debug_assert_eq!(h.is_plain_ascii, is_plain_ascii_bytes(bytes));
            debug_assert_eq!(h.has_newline, bytes.iter().any(|&b| b == b'\r' || b == b'\n'));
            debug_assert_eq!(h.is_plain_ascii_or_ext_punct, scanned.is_some());
            debug_assert!(!h.is_plain_ascii_or_ext_punct || (u128::from(h.ext_punct_mask) << punct_tok(0)) == (scanned.unwrap_or(0) & PUNCT_VIRTUAL_MASK));
        }
        self.analyze_calls = self.analyze_calls.saturating_add(1);
        self.analyzed_bytes = self.analyzed_bytes.saturating_add(text.len());
        out.clear();
        if text.is_empty() {
            if !mode.byte_order_ltr && base_direction == BaseDirection::Rtl { out.paragraph_level = BidiLevel::new(1); }
            out.analyzed_text_len = Some(0);
            return;
        }
        const EXT_PUNCT_VIRTUAL_MASK: u128 = PUNCT_VIRTUAL_MASK & !(((1_u128 << UI_PUNCT_COUNT) - 1) << punct_tok(0));
        let can_fast_wrap = !mode.no_wrap && !super::break_table::unicode_line_breaks()
            && line_break.strictness != LineBreakStrictness::Anywhere
            && line_break.word_break == WordBreakMode::Normal;
        let compact = can_fast_wrap && hint.is_some_and(|h| h.compact) && (mode.byte_order_ltr || base_direction != BaseDirection::Rtl);
        if hint.map_or_else(|| is_plain_ascii_bytes(bytes), |h| h.is_plain_ascii) {
            (out.is_plain_ascii, out.is_plain_ascii_or_ui_punct) = (true, true);
            if mode.no_wrap {
                self.analyze_no_wrap(text, base_direction, mode.byte_order_ltr, None, out);
            } else if can_fast_wrap {
                let has_nl = hint.is_none_or(|h| h.has_newline);
                self.try_analyze_ascii_fast(text, 0, base_direction, mode.byte_order_ltr, no_wrap_ranges, has_nl, compact, out);
            } else {
                self.analyze_full(text, 0, base_direction, mode.byte_order_ltr, line_break, no_wrap_ranges, out);
            }
        } else if can_fast_wrap {
            if hint.is_some_and(|h| !h.is_plain_ascii_or_ext_punct)
                || !self.try_analyze_ascii_punct_fast(text, 0, base_direction, mode.byte_order_ltr, line_break, no_wrap_ranges, hint.map(|h| h.ext_punct_mask), compact, out)
            {
                self.analyze_full(text, 0, base_direction, mode.byte_order_ltr, line_break, no_wrap_ranges, out);
            }
        } else {
            let mask = match hint {
                Some(h) => h.is_plain_ascii_or_ext_punct.then_some(u128::from(h.ext_punct_mask) << punct_tok(0)),
                None if text.is_ascii() => None,
                None => scan_plain_ascii_or_punct(bytes),
            };
            out.is_plain_ascii_or_ui_punct = mask.is_some_and(|m| (m & EXT_PUNCT_VIRTUAL_MASK) == 0);
            if mode.no_wrap {
                self.analyze_no_wrap(text, base_direction, mode.byte_order_ltr, mask, out);
            } else {
                self.analyze_full(text, 0, base_direction, mode.byte_order_ltr, line_break, no_wrap_ranges, out);
            }
        }
        out.analyzed_text_len = Some(text.len());
    }

    /// Analyzes only `win_byte_range` of `new_text` into `out` (`O(window)` work), counting only
    /// `win_byte_range.len()` in [`Self::analyzed_bytes`] while setting `out.is_plain_ascii` to
    /// `whole_text_is_plain_ascii` so downstream `AsciiShapeTable` checks match full-text shaping.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn analyze_window(
        &mut self,
        new_text: &str,
        win_byte_range: std::ops::Range<usize>,
        base_direction: BaseDirection,
        mode: AnalysisMode,
        line_break: LineBreakConfig,
        no_wrap_ranges: &[(usize, usize)],
        whole_text_is_plain_ascii: bool,
        out: &mut Analysis,
    ) {
        let win_offset = win_byte_range.start;
        let win_text = &new_text[win_byte_range];
        self.analyze_calls = self.analyze_calls.saturating_add(1);
        self.analyzed_bytes = self.analyzed_bytes.saturating_add(win_text.len());
        out.clear();
        if win_text.is_empty() {
            if !mode.byte_order_ltr && base_direction == BaseDirection::Rtl {
                out.paragraph_level = BidiLevel::new(1);
            }
            out.is_plain_ascii = whole_text_is_plain_ascii;
            out.is_plain_ascii_or_ui_punct = whole_text_is_plain_ascii;
            out.analyzed_text_len = None;
            return;
        }
        let win_is_plain_ascii = is_plain_ascii_bytes(win_text.as_bytes());
        if mode.no_wrap {
            self.analyze_no_wrap(win_text, base_direction, mode.byte_order_ltr, None, out);
        } else if win_is_plain_ascii && !super::break_table::unicode_line_breaks()
            && line_break.strictness != LineBreakStrictness::Anywhere
            && line_break.word_break == WordBreakMode::Normal
        {
            self.try_analyze_ascii_fast(win_text, win_offset, base_direction, mode.byte_order_ltr, no_wrap_ranges, true, false, out);
        } else {
            self.analyze_full(win_text, win_offset, base_direction, mode.byte_order_ltr, line_break, no_wrap_ranges, out);
        }
        out.is_plain_ascii = whole_text_is_plain_ascii;
        out.is_plain_ascii_or_ui_punct = whole_text_is_plain_ascii;
        out.analyzed_text_len = None;
    }

    fn analyze_no_wrap(&mut self, text: &str, base_dir: BaseDirection, byte_order_ltr: bool, punct_mask: Option<u128>, out: &mut Analysis) {
        let mut needs_bidi = false;
        if text.is_ascii() {
            self.reserve_ascii_info(out, text.len());
            let mut prev_cr = false;
            for &b in text.as_bytes() {
                let mut info = ascii_base_info(b);
                if !(prev_cr && b == b'\n') { info.flags |= F_GRAPHEME_START; }
                prev_cr = b == b'\r';
                out.info.push(info);
            }
        } else if let Some(mask) = punct_mask {
            self.analyze_no_wrap_ascii_punct(text, base_dir, byte_order_ltr, mask, out);
            return;
        } else {
            let mut g_iter = grapheme_boundaries(text).peekable();
            for (byte_pos, ch) in text.char_indices() {
                while g_iter.peek().is_some_and(|&p| p < byte_pos) { g_iter.next(); }
                let is_g = g_iter.peek() == Some(&byte_pos);
                needs_bidi |= push_unicode_info(&mut out.info, ch, is_g, false, false);
            }
        }
        self.resolve_bidi(text, base_dir, byte_order_ltr, needs_bidi, out);
    }

    #[allow(clippy::too_many_arguments)]
    fn try_analyze_ascii_fast(&mut self, text: &str, win_offset: usize, base_dir: BaseDirection, byte_order_ltr: bool, no_wrap_ranges: &[(usize, usize)], has_newline: bool, compact: bool, out: &mut Analysis) {
        if compact {
            self.try_analyze_ascii_fast_into::<u8>(text, win_offset, no_wrap_ranges, has_newline, &mut out.fast_flags);
        } else {
            self.try_analyze_ascii_fast_into::<CharInfo>(text, win_offset, no_wrap_ranges, has_newline, &mut out.info);
            if !byte_order_ltr && base_dir == BaseDirection::Rtl {
                self.resolve_bidi(text, base_dir, byte_order_ltr, false, out);
            }
        }
    }
    fn try_analyze_ascii_fast_into<S: punct::AnalysisSink>(&mut self, text: &str, win_offset: usize, no_wrap_ranges: &[(usize, usize)], has_newline: bool, sink: &mut Vec<S>) {
        let bytes = text.as_bytes();
        S::reserve(self, sink, bytes.len());
        let (mut pp_wb, mut p_wb, mut prev_cr, mut i) = (WB_OTHER, WB_OTHER, false, 0_usize);
        while i < bytes.len() {
            let b = bytes[i];
            if b == b'\r' || b == b'\n' {
                let extra = if !(prev_cr && b == b'\n') { FF_GRAPHEME_START | FF_WORD_BOUNDARY } else { 0 };
                sink.push(S::from_ascii(b, extra));
                (pp_wb, p_wb, prev_cr) = (p_wb, if b == b'\r' { WB_CR } else { WB_LF }, b == b'\r');
                i += 1;
            } else {
                debug_assert!(b.wrapping_sub(0x20) < 0x5F);
                let run_end = if has_newline { i + 1 + punct::scan_printable_ascii_prefix(&bytes[i + 1..]) } else { bytes.len() };
                sink.push(S::from_ascii(b, FF_GRAPHEME_START | FF_WORD_BOUNDARY));
                (pp_wb, p_wb) = (p_wb, ASCII_WB[usize::from(b)]);
                if i + 1 < run_end {
                    punct::extend_printable_ascii_tail_into(sink, &bytes[i + 1..run_end], b, false, &mut pp_wb, &mut p_wb, &bytes[run_end..]);
                }
                (prev_cr, i) = (false, run_end);
            }
        }
        self.apply_no_wrap_ranges(text, win_offset, true, no_wrap_ranges, sink);
    }

    #[allow(clippy::too_many_arguments)]
    fn analyze_full(&mut self, text: &str, win_offset: usize, base_dir: BaseDirection, byte_order_ltr: bool, line_break: LineBreakConfig, no_wrap_ranges: &[(usize, usize)], out: &mut Analysis) {
        self.analyze_full_with(text, win_offset, base_dir, byte_order_ltr, line_break, no_wrap_ranges, out, &mut crate::segmenter::dictionary_words);
    }

    fn analyze_full_with(
        &mut self,
        text: &str,
        win_offset: usize,
        base_dir: BaseDirection,
        byte_order_ltr: bool,
        line_break: LineBreakConfig,
        no_wrap_ranges: &[(usize, usize)],
        out: &mut Analysis,
        segment_dict: &mut impl FnMut(&str, &str, &mut Vec<usize>) -> bool,
    ) {
        self.line_bounds.clear();
        if line_break.strictness != LineBreakStrictness::Anywhere {
            for pos in line_break_boundaries(text, line_break_options(line_break)) {
                if pos > 0 && pos < text.len() {
                    self.line_bounds.push(pos);
                }
            }
        }
        self.collect_dictionary_runs(text, segment_dict);
        let before_dict = self.line_bounds.len();
        // `dict_runs` are disjoint ascending intervals and each run's `dict_bounds` entries lie
        // strictly inside `(start, end)`, so a single monotonic cursor covers all SA runs in O(R + B).
        let mut db_idx = 0_usize;
        for &(start, end, is_sa) in &self.dict_runs {
            if !is_sa {
                continue;
            }
            while db_idx < self.dict_bounds.len() && self.dict_bounds[db_idx] <= start {
                db_idx += 1;
            }
            while db_idx < self.dict_bounds.len() && self.dict_bounds[db_idx] < end {
                self.line_bounds.push(self.dict_bounds[db_idx]);
                db_idx += 1;
            }
        }
        if self.line_bounds.len() > before_dict {
            rune_core::sort::sort_usize(&mut self.line_bounds);
            self.line_bounds.dedup();
        }

        let mut g_iter = grapheme_boundaries(text).peekable();
        let mut w_iter = word_break_boundaries(text).peekable();
        let (mut lb_cur, mut d_run, mut d_bnd) = (0_usize, 0_usize, 0_usize);
        let (mut pp_ch, mut p_ch, mut prev_mand, mut needs_bidi) = (None, None, false, false);

        for (byte_pos, ch) in text.char_indices() {
            while g_iter.peek().is_some_and(|&p| p < byte_pos) { g_iter.next(); }
            let is_g = g_iter.peek() == Some(&byte_pos);
            while w_iter.peek().is_some_and(|&p| p < byte_pos) { w_iter.next(); }
            let mut is_w = w_iter.peek() == Some(&byte_pos);
            if let Some(dw) = dict_word_at(&self.dict_runs, &self.dict_bounds, &mut d_run, &mut d_bnd, byte_pos) {
                is_w = dw;
            }
            while self.line_bounds.get(lb_cur).is_some_and(|&p| p < byte_pos) { lb_cur += 1; }
            let rule_lb = self.line_bounds.get(lb_cur) == Some(&byte_pos);
            let cur_mand = Whitespace::from_char(ch) == Whitespace::Newline;
            let is_sw = if cur_mand || prev_mand || byte_pos == 0 {
                false
            } else if line_break.strictness == LineBreakStrictness::Anywhere {
                is_g
            } else if let Some(prev) = p_ch {
                if super::break_table::unicode_line_breaks() { rule_lb } else { chromium_break_override(pp_ch, prev, ch).unwrap_or(rule_lb) }
            } else {
                false
            };
            needs_bidi |= push_unicode_info(&mut out.info, ch, is_g, is_w, is_sw);
            pp_ch = p_ch;
            p_ch = Some(ch);
            prev_mand = cur_mand;
        }
        self.apply_no_wrap_ranges(text, win_offset, text.is_ascii(), no_wrap_ranges, &mut out.info);
        self.resolve_bidi(text, base_dir, byte_order_ltr, needs_bidi, out);
    }

    fn apply_no_wrap_ranges<S: punct::AnalysisSink>(
        &mut self, text: &str, win_offset: usize, is_ascii: bool, no_wrap_ranges: &[(usize, usize)], info: &mut [S],
    ) {
        if text.is_empty() || no_wrap_ranges.is_empty() {
            return;
        }
        let win_end = win_offset.saturating_add(text.len());
        let scratch = &mut self.no_wrap_scratch;
        scratch.clear();
        for &(raw_s, raw_e) in no_wrap_ranges {
            if raw_e <= win_offset || raw_s >= win_end || raw_s >= raw_e {
                continue;
            }
            let s = raw_s.saturating_sub(win_offset);
            let e = raw_e.min(win_end) - win_offset;
            if s + 1 < e {
                scratch.push((s, e));
            }
        }
        if scratch.is_empty() {
            return;
        }
        rune_core::sort::small_sort_unstable_by(scratch, |a, b| a < b);
        // Merge only strictly overlapping intervals (`s < prev_end`) so touching ranges
        // `(a, b)` and `(b, c)` preserve a wrap opportunity at byte `b`.
        let mut write = 0_usize;
        for i in 0..scratch.len() {
            let (s, e) = scratch[i];
            if write > 0 && s < scratch[write - 1].1 {
                scratch[write - 1].1 = scratch[write - 1].1.max(e);
            } else {
                scratch[write] = (s, e);
                write += 1;
            }
        }
        scratch.truncate(write);

        let ranges = scratch.as_slice();
        if is_ascii {
            debug_assert_eq!(info.len(), text.len());
            for &(s, e) in ranges {
                for ci in &mut info[(s + 1)..e] {
                    ci.clear_soft_wrap();
                }
            }
        } else {
            let mut r_idx = 0_usize;
            for (ci, (byte_pos, _)) in text.char_indices().enumerate() {
                while r_idx < ranges.len() && ranges[r_idx].1 <= byte_pos {
                    r_idx += 1;
                }
                let Some(&(s, _)) = ranges.get(r_idx) else {
                    break;
                };
                if s < byte_pos {
                    info[ci].clear_soft_wrap();
                }
            }
        }
        reset_scratch(scratch);
    }

    fn collect_dictionary_runs(
        &mut self,
        text: &str,
        segment_dict: &mut impl FnMut(&str, &str, &mut Vec<usize>) -> bool,
    ) {
        self.dict_runs.clear();
        self.dict_bounds.clear();
        let mut open: Option<(usize, &'static str, bool)> = None;
        for (at, ch) in text.char_indices() {
            let props = lookup(ch);
            let script = props.script();
            let gc = props.general_category();
            if let Some((start, lang, sa)) = open {
                let continues = script == UnicodeScript::Inherited
                    || gc.is_mark()
                    || matches!(ch, '\u{200C}' | '\u{200D}' | '\u{30FC}')
                    || dict_language(script).is_some_and(|(l, _)| l == lang);
                if continues { continue; }
                push_dict_run(text, start, at, lang, sa, &mut self.dict_scratch, &mut self.dict_runs, &mut self.dict_bounds, segment_dict);
            }
            open = dict_language(script).map(|(lang, sa)| (at, lang, sa));
        }
        if let Some((start, lang, sa)) = open {
            push_dict_run(text, start, text.len(), lang, sa, &mut self.dict_scratch, &mut self.dict_runs, &mut self.dict_bounds, segment_dict);
        }
        reset_scratch(&mut self.dict_scratch);
    }

    fn resolve_bidi(&mut self, text: &str, base_dir: BaseDirection, byte_order_ltr: bool, needs_bidi: bool, out: &mut Analysis) {
        if !byte_order_ltr && (needs_bidi || base_dir == BaseDirection::Rtl) {
            self.bidi.resolve(
                text.chars().map(|ch| {
                    let props = lookup(ch);
                    let bracket = if props.is_bidi_mirrored() {
                        bidi_mirroring_glyph(ch)
                    } else {
                        BidiMirroringGlyph::default()
                    };
                    (ch, props.bidi_class(), bracket)
                }),
                base_dir,
                false,
            );
            std::mem::swap(&mut out.levels, &mut self.bidi.levels);
            std::mem::swap(&mut out.para_levels, &mut self.bidi.para_base_levels);
            out.paragraph_level = self.bidi.base_level();
            if !out.para_levels.is_empty() {
                // Convert per-paragraph char starts to byte offsets once for O(log P) lookup in Stage 2.
                out.para_byte_levels.clear();
                out.para_byte_levels.reserve(out.para_levels.len());
                let mut cur_ci = 0_usize;
                let mut iter = text.char_indices();
                for &(target_ci, lvl) in &out.para_levels {
                    let mut byte_pos = text.len();
                    while cur_ci <= target_ci as usize {
                        if let Some((bi, _)) = iter.next() {
                            if cur_ci == target_ci as usize {
                                byte_pos = bi;
                            }
                            cur_ci += 1;
                        } else {
                            break;
                        }
                    }
                    out.para_byte_levels.push((byte_pos as u32, lvl));
                }
            }
        }
    }
}

#[inline]
fn reset_scratch<T>(buf: &mut Vec<T>) {
    buf.clear();
    if buf.capacity() > MAX_RETAINED_SCRATCH_ELEMS {
        buf.shrink_to(MAX_RETAINED_SCRATCH_ELEMS);
    }
}

#[allow(clippy::too_many_arguments)]
fn push_dict_run(
    text: &str,
    start: usize,
    end: usize,
    lang: &'static str,
    sa: bool,
    scratch: &mut Vec<usize>,
    runs: &mut Vec<(usize, usize, bool)>,
    bounds: &mut Vec<usize>,
    segment_dict: &mut impl FnMut(&str, &str, &mut Vec<usize>) -> bool,
) {
    let run = &text[start..end];
    if run.chars().nth(1).is_none() { return; }
    scratch.clear();
    // Distinguish unavailable backend (`false` -> keep rule-based WB999 fallback) from a backend
    // that succeeded with zero interior breaks (`true` + empty `scratch`, e.g. single word `日本語`).
    if !segment_dict(run, lang, scratch) { return; }
    for &b in scratch.iter() {
        if b > 0 && b < run.len() && run.is_char_boundary(b) {
            bounds.push(start + b);
        }
    }
    runs.push((start, end, sa));
}

pub(crate) fn dict_language(script: UnicodeScript) -> Option<(&'static str, bool)> {
    Some(match script {
        UnicodeScript::Thai => ("th", true),
        UnicodeScript::Lao => ("lo", true),
        UnicodeScript::Khmer => ("km", true),
        UnicodeScript::Myanmar => ("my", true),
        UnicodeScript::Han | UnicodeScript::Hiragana | UnicodeScript::Katakana => ("ja", false),
        _ => return None,
    })
}

fn dict_word_at(runs: &[(usize, usize, bool)], bounds: &[usize], run_idx: &mut usize, bound_idx: &mut usize, at: usize) -> Option<bool> {
    while runs.get(*run_idx).is_some_and(|r| r.1 <= at) { *run_idx += 1; }
    let run = runs.get(*run_idx)?;
    if at <= run.0 { return None; }
    while bounds.get(*bound_idx).is_some_and(|&b| b < at) { *bound_idx += 1; }
    Some(bounds.get(*bound_idx) == Some(&at))
}

#[inline]
fn push_unicode_info(out: &mut Vec<CharInfo>, ch: char, is_g: bool, is_w: bool, is_sw: bool) -> bool {
    let props = lookup(ch);
    let script = props.script();
    let gc = props.general_category();
    let gcb = props.grapheme_cluster_break();
    let is_vs = props.is_variation_selector();
    let is_emoji_pres = props.is_emoji_presentation();
    let is_reg_ind = props.is_regional_indicator();
    let bidi_class = props.bidi_class();
    let mut flags = 0_u16;
    if is_g { flags |= F_GRAPHEME_START; }
    if is_w { flags |= F_WORD_BOUNDARY; }
    if is_sw { flags |= F_SOFT_WRAP; }
    if gc == GeneralCategory::Control { flags |= F_CONTROL; }
    if contributes_to_shaping(gc, script, gcb) { flags |= F_CONTRIBUTES; }
    if should_force_normalize(ch, gcb, is_vs) { flags |= F_FORCE_NORM; }
    if is_emoji_pres { flags |= F_EMOJI_PRES; }
    if is_vs { flags |= F_VAR_SEL; }
    if is_reg_ind { flags |= F_REG_IND; }
    match bidi_class {
        BidiClass::WhiteSpace
        | BidiClass::SegmentSeparator
        | BidiClass::ParagraphSeparator
        | BidiClass::FirstStrongIsolate
        | BidiClass::LeftToRightIsolate
        | BidiClass::RightToLeftIsolate
        | BidiClass::PopDirectionalIsolate => flags |= F_L1_RESETTABLE,
        BidiClass::LeftToRightEmbedding
        | BidiClass::RightToLeftEmbedding
        | BidiClass::LeftToRightOverride
        | BidiClass::RightToLeftOverride
        | BidiClass::PopDirectionalFormat
        | BidiClass::BoundaryNeutral => flags |= F_L1_X9_TRANSPARENT,
        _ => {}
    }
    let emoji_cat = EmojiSegmentationCategory::from_codepoint(
        ch as u32,
        props.is_emoji(),
        is_emoji_pres,
        props.is_emoji_modifier(),
        props.is_emoji_modifier_base(),
        is_reg_ind,
    );
    out.push(CharInfo { script, whitespace: Whitespace::from_char(ch), emoji_cat, flags });
    needs_bidi_resolution(bidi_class)
}

#[inline]
fn is_plain_ascii_bytes(bytes: &[u8]) -> bool {
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;
    let mut chunks = bytes.chunks_exact(8);
    for c in &mut chunks {
        let w = u64::from_ne_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        if ((w | w.wrapping_add(LO) | w.wrapping_sub(LO * 0x20)) & HI) != 0
            && !c.iter().all(|&b| matches!(b, 0x20..=0x7E | b'\r' | b'\n'))
        {
            return false;
        }
    }
    chunks.remainder().iter().all(|&b| matches!(b, 0x20..=0x7E | b'\r' | b'\n'))
}

const LATIN_ASCII_INFO: CharInfo = CharInfo {
    script: UnicodeScript::Latin,
    whitespace: Whitespace::None,
    emoji_cat: EmojiSegmentationCategory::Other,
    flags: F_CONTRIBUTES | F_GRAPHEME_START,
};

const fn compute_ascii_base_info(b: u8) -> CharInfo {
    let is_ctrl = b < 0x20 || b == 0x7F;
    let script = if b.is_ascii_alphabetic() { UnicodeScript::Latin } else { UnicodeScript::Common };
    let emoji_cat = match b {
        b'0'..=b'9' | b'#' | b'*' => EmojiSegmentationCategory::KeycapBase,
        _ => EmojiSegmentationCategory::Other,
    };
    let mut flags = if is_ctrl { F_CONTROL } else { F_CONTRIBUTES };
    match b {
        0x09 | 0x0A | 0x0B | 0x0C | 0x0D | 0x1C..=0x20 => flags |= F_L1_RESETTABLE,
        0x00..=0x08 | 0x0E..=0x1B | 0x7F => flags |= F_L1_X9_TRANSPARENT,
        _ => {}
    }
    CharInfo { script, whitespace: Whitespace::from_char(b as char), emoji_cat, flags }
}

static ASCII_BASE_INFO: [CharInfo; 128] = {
    let mut t = [compute_ascii_base_info(0); 128];
    let mut b = 1_u8;
    while b < 128 { t[b as usize] = compute_ascii_base_info(b); b += 1; }
    t
};

#[inline]
fn ascii_base_info(b: u8) -> CharInfo { ASCII_BASE_INFO[usize::from(b & 0x7F)] }

const WB_OTHER: u8 = 0;
const WB_CR: u8 = 1;
const WB_LF: u8 = 2;
const WB_ALETTER: u8 = 3;
const WB_NUMERIC: u8 = 4;
const WB_EXTENDNUMLET: u8 = 5;
const WB_MIDNUMLET: u8 = 6;
const WB_SINGLE_QUOTE: u8 = 7;
const WB_MIDLETTER: u8 = 8;
const WB_MIDNUM: u8 = 9;
const WB_WSEGSPACE: u8 = 10;

const ASCII_WB: [u8; 128] = {
    let mut t = [WB_OTHER; 128];
    t[b'\r' as usize] = WB_CR;
    t[b'\n' as usize] = WB_LF;
    t[b' ' as usize] = WB_WSEGSPACE;
    t[b'\'' as usize] = WB_SINGLE_QUOTE;
    t[b'.' as usize] = WB_MIDNUMLET;
    t[b':' as usize] = WB_MIDLETTER;
    t[b',' as usize] = WB_MIDNUM;
    t[b';' as usize] = WB_MIDNUM;
    t[b'_' as usize] = WB_EXTENDNUMLET;
    let mut c = b'0'; while c <= b'9' { t[c as usize] = WB_NUMERIC; c += 1; }
    let mut c = b'A'; while c <= b'Z' { t[c as usize] = WB_ALETTER; c += 1; }
    let mut c = b'a'; while c <= b'z' { t[c as usize] = WB_ALETTER; c += 1; }
    t
};

#[inline]
const fn ascii_is_word_boundary(pp: u8, p: u8, c: u8, n: u8) -> bool {
    if p == WB_CR && c == WB_LF { return false; }
    if p == WB_CR || p == WB_LF || c == WB_CR || c == WB_LF { return true; }
    if (p == WB_WSEGSPACE && c == WB_WSEGSPACE) || (p == WB_ALETTER && c == WB_ALETTER) { return false; }
    if p == WB_ALETTER && matches!(c, WB_MIDLETTER | WB_MIDNUMLET | WB_SINGLE_QUOTE) && n == WB_ALETTER { return false; }
    if pp == WB_ALETTER && matches!(p, WB_MIDLETTER | WB_MIDNUMLET | WB_SINGLE_QUOTE) && c == WB_ALETTER { return false; }
    if matches!(p, WB_NUMERIC | WB_ALETTER) && matches!(c, WB_NUMERIC | WB_ALETTER) { return false; }
    if p == WB_NUMERIC && matches!(c, WB_MIDNUM | WB_MIDNUMLET | WB_SINGLE_QUOTE) && n == WB_NUMERIC { return false; }
    if pp == WB_NUMERIC && matches!(p, WB_MIDNUM | WB_MIDNUMLET | WB_SINGLE_QUOTE) && c == WB_NUMERIC { return false; }
    if matches!(p, WB_ALETTER | WB_NUMERIC | WB_EXTENDNUMLET) && c == WB_EXTENDNUMLET { return false; }
    if p == WB_EXTENDNUMLET && matches!(c, WB_ALETTER | WB_NUMERIC) { return false; }
    true
}

#[inline]
const fn line_break_options(cfg: LineBreakConfig) -> LineBreakOptions {
    LineBreakOptions {
        strictness: match cfg.strictness {
            LineBreakStrictness::Strict => RuStrictness::Strict,
            LineBreakStrictness::Loose => RuStrictness::Loose,
            LineBreakStrictness::Normal => RuStrictness::Normal,
            LineBreakStrictness::Anywhere => RuStrictness::Anywhere,
        },
        word_option: match cfg.word_break {
            WordBreakMode::BreakAll => RuWordOption::BreakAll,
            WordBreakMode::KeepAll => RuWordOption::KeepAll,
            WordBreakMode::KeepHangul => RuWordOption::KeepHangul,
            WordBreakMode::Normal => RuWordOption::Normal,
        },
        ja_zh: cfg.is_cj,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words_of<'a>(text: &'a str, info: &[CharInfo]) -> Vec<&'a str> {
        let starts: Vec<usize> = text
            .char_indices()
            .zip(info)
            .filter_map(|((at, _), ci)| ci.is_word_boundary().then_some(at))
            .chain([text.len()])
            .collect();
        starts.windows(2).map(|w| &text[w[0]..w[1]]).collect()
    }

    #[test]
    fn single_word_dictionary_run_stays_unified_while_unavailable_falls_back() {
        let mut analyzer = Analyzer::new();
        let mut out = Analysis::default();

        // Backend succeeded with zero interior breaks (`true`, empty out): `日本語` stays one word.
        let sample = "xx 日本語 yy";
        out.clear();
        analyzer.analyze_full_with(
            sample,
            0,
            BaseDirection::Ltr,
            false,
            LineBreakConfig::default(),
            &[],
            &mut out,
            &mut |run, lang, _| {
                assert_eq!((run, lang), ("日本語", "ja"));
                true
            },
        );
        assert_eq!(words_of(sample, &out.info), vec!["xx", " ", "日本語", " ", "yy"]);

        // Standalone single-word CJK and Thai runs stay unified without spurious interior breaks.
        for (single, expected_lang) in [("日本語", "ja"), ("ไทย", "th")] {
            out.clear();
            analyzer.analyze_full_with(
                single,
                0,
                BaseDirection::Ltr,
                false,
                LineBreakConfig::default(),
                &[],
                &mut out,
                &mut |run, lang, _| {
                    assert_eq!((run, lang), (single, expected_lang));
                    true
                },
            );
            assert_eq!(words_of(single, &out.info), vec![single]);
            if expected_lang == "th" {
                // `SA` scripts stay unbroken under UAX #14 when the dictionary emits no interior breaks;
                // CJK (`ID ÷ ID`) remains a single word while still allowing soft line wraps.
                assert!(out.info.iter().all(|ci| !ci.is_soft_wrap_before()));
            }
        }

        // Adjacent single-word CJK + multi-word Thai: CJK stays unified, Thai splits at 12.
        let mixed = "日本語ภาษาไทย";
        out.clear();
        analyzer.analyze_full_with(
            mixed,
            0,
            BaseDirection::Ltr,
            false,
            LineBreakConfig::default(),
            &[],
            &mut out,
            &mut |_, lang, bounds| {
                if lang == "th" {
                    bounds.push(12);
                }
                true
            },
        );
        assert_eq!(words_of(mixed, &out.info), vec!["日本語", "ภาษา", "ไทย"]);

        // Unavailable backend (`false`): falls back cleanly to UAX #29 WB999 boundaries.
        out.clear();
        analyzer.analyze_full_with(
            sample,
            0,
            BaseDirection::Ltr,
            false,
            LineBreakConfig::default(),
            &[],
            &mut out,
            &mut |_, _, _| false,
        );
        assert_eq!(words_of(sample, &out.info), vec!["xx", " ", "日", "本", "語", " ", "yy"]);

        // When the platform ICU backend handles `日本語`, end-to-end `Analyzer::analyze` keeps it
        // unified; default Apple `CFStringTokenizer` uses MeCab (`["日本", "語"]`).
        if crate::segmenter::dictionary_words("日本語", "ja", &mut Vec::new()) {
            analyzer.analyze(
                sample,
                BaseDirection::Ltr,
                AnalysisMode::default(),
                LineBreakConfig::default(),
                &[],
                &mut out,
            );
            let actual = words_of(sample, &out.info);
            #[cfg(all(target_vendor = "apple", not(feature = "apple-private-apis")))]
            assert!(
                actual == ["xx", " ", "日本語", " ", "yy"]
                    || actual == ["xx", " ", "日本", "語", " ", "yy"],
                "unexpected Apple CFStringTokenizer split for {sample:?}: {actual:?}"
            );
            #[cfg(not(all(target_vendor = "apple", not(feature = "apple-private-apis"))))]
            assert_eq!(actual, vec!["xx", " ", "日本語", " ", "yy"]);
        }
    }

    fn soft_wrap_bytes(text: &str, info: &[CharInfo]) -> Vec<usize> {
        text.char_indices()
            .zip(info)
            .filter_map(|((at, _), ci)| ci.is_soft_wrap_before().then_some(at))
            .collect()
    }

    fn word_boundary_bytes(text: &str, info: &[CharInfo]) -> Vec<usize> {
        text.char_indices()
            .zip(info)
            .filter_map(|((at, _), ci)| ci.is_word_boundary().then_some(at))
            .collect()
    }

    fn naive_apply_no_wrap(
        text: &str,
        win_offset: usize,
        no_wrap_ranges: &[(usize, usize)],
        info: &mut [CharInfo],
    ) {
        for (ci, (byte_pos, _)) in text.char_indices().enumerate() {
            if byte_pos == 0 {
                continue;
            }
            let global = win_offset.saturating_add(byte_pos);
            if no_wrap_ranges.iter().any(|&(s, e)| s < global && global < e) {
                info[ci].set_soft_wrap(false);
            }
        }
    }

    #[test]
    fn no_wrap_ranges_unsorted_overlapping_touching_and_oob_match_naive_oracle() {
        let mut analyzer = Analyzer::new();
        let mut oracle = Analysis::default();
        let mut actual = Analysis::default();
        let default_cfg = LineBreakConfig::default();
        let anywhere_cfg = LineBreakConfig {
            strictness: LineBreakStrictness::Anywhere,
            ..LineBreakConfig::default()
        };

        let ascii = "aa bb cc dd ee ff gg";
        let ascii_cases: &[&[(usize, usize)]] = &[
            &[],
            &[(5, 5), (9, 2), (3, 4), (0, 1)],
            &[(15, 20), (0, 4), (6, 10)],
            &[(2, 7), (5, 10)],
            &[(1, 13), (4, 8), (1, 13)],
            &[(0, 6), (6, 12)],
            &[(6, 12), (0, 6)],
            &[(0, 7), (6, 12)],
            &[(100, 200), (14, usize::MAX), (usize::MAX, usize::MAX), (usize::MAX - 1, usize::MAX)],
            &[(18, 25), (3, 3), (8, 4), (11, 15), (5, 9), (9, 12), (0, 2)],
        ];
        for cfg in [default_cfg, anywhere_cfg] {
            for &ranges in ascii_cases {
                analyzer.analyze(ascii, BaseDirection::Ltr, AnalysisMode::default(), cfg, &[], &mut oracle);
                naive_apply_no_wrap(ascii, 0, ranges, &mut oracle.info);
                analyzer.analyze(ascii, BaseDirection::Ltr, AnalysisMode::default(), cfg, ranges, &mut actual);
                assert_eq!(
                    soft_wrap_bytes(ascii, &actual.info),
                    soft_wrap_bytes(ascii, &oracle.info),
                    "ascii mismatch for cfg={cfg:?}, ranges={ranges:?}",
                );
            }
        }

        // Touching ranges keep the shared boundary `6` wrappable; strictly overlapping ranges do not.
        analyzer.analyze("aa bb cc dd", BaseDirection::Ltr, AnalysisMode::default(), default_cfg, &[(0, 6), (6, 11)], &mut actual);
        assert_eq!(soft_wrap_bytes("aa bb cc dd", &actual.info), [6]);
        analyzer.analyze("aa bb cc dd", BaseDirection::Ltr, AnalysisMode::default(), default_cfg, &[(0, 7), (6, 11)], &mut actual);
        assert!(soft_wrap_bytes("aa bb cc dd", &actual.info).is_empty());

        // Empty `no_wrap_ranges` after a non-empty call must not leak stale scratch entries.
        analyzer.analyze("aa bb cc dd", BaseDirection::Ltr, AnalysisMode::default(), default_cfg, &[], &mut actual);
        assert_eq!(soft_wrap_bytes("aa bb cc dd", &actual.info), [3, 6, 9]);

        // Multi-byte UTF-8 including mid-codepoint, touching, nested, inverted, and OOB ranges.
        let uni = "a é b ü c d";
        let uni_cases: &[&[(usize, usize)]] = &[
            &[],
            &[(3, 8)],
            &[(2, 4), (3, 4)],
            &[(0, 5), (5, 13)],
            &[(5, 13), (0, 5)],
            &[(0, 6), (5, 13)],
            &[(10, 2), (9, 9), (7, 11), (1, 8), (11, usize::MAX)],
            &[(50, 80), (usize::MAX - 2, usize::MAX)],
        ];
        for cfg in [default_cfg, anywhere_cfg] {
            for &ranges in uni_cases {
                analyzer.analyze(uni, BaseDirection::Ltr, AnalysisMode::default(), cfg, &[], &mut oracle);
                naive_apply_no_wrap(uni, 0, ranges, &mut oracle.info);
                analyzer.analyze(uni, BaseDirection::Ltr, AnalysisMode::default(), cfg, ranges, &mut actual);
                assert_eq!(
                    soft_wrap_bytes(uni, &actual.info),
                    soft_wrap_bytes(uni, &oracle.info),
                    "unicode mismatch for cfg={cfg:?}, ranges={ranges:?}",
                );
            }
        }
        analyzer.analyze(uni, BaseDirection::Ltr, AnalysisMode::default(), default_cfg, &[(0, 5), (5, 13)], &mut actual);
        assert_eq!(soft_wrap_bytes(uni, &actual.info), [5]);
    }

    #[test]
    fn analyze_window_projects_global_no_wrap_ranges_across_left_interior_and_right_seams() {
        let mut analyzer = Analyzer::new();
        let mut full_out = Analysis::default();
        let mut win_out = Analysis::default();
        let default_cfg = LineBreakConfig::default();
        let anywhere_cfg = LineBreakConfig {
            strictness: LineBreakStrictness::Anywhere,
            ..LineBreakConfig::default()
        };

        let ascii = "p0 p1 a0 b0 c0 d0 e0 f0 s0 s1";
        let win = 5..24; // " a0 b0 c0 d0 e0 f0 "
        let ascii_cases: &[(&[(usize, usize)], &[usize])] = &[
            (&[(0, 4)], &[6, 9, 12, 15, 18, 21]),
            (&[(0, 5)], &[6, 9, 12, 15, 18, 21]),
            (&[(0, 6)], &[6, 9, 12, 15, 18, 21]),
            (&[(0, 7)], &[9, 12, 15, 18, 21]),
            (&[(5, 7)], &[9, 12, 15, 18, 21]),
            (&[(2, 10)], &[12, 15, 18, 21]),
            (&[(12, 16)], &[6, 9, 12, 18, 21]),
            (&[(11, 15), (15, 19)], &[6, 9, 15, 21]),
            (&[(20, 29)], &[6, 9, 12, 15, 18]),
            (&[(21, 29)], &[6, 9, 12, 15, 18, 21]),
            (&[(24, 29)], &[6, 9, 12, 15, 18, 21]),
            (&[(0, 29)], &[]),
            (&[(0, usize::MAX)], &[]),
            (&[(20, 29), (0, 7), (11, 15), (15, 19), (25, 28), (1, 3)], &[9, 15]),
        ];
        for &(ranges, expected) in ascii_cases {
            analyzer.analyze(ascii, BaseDirection::Ltr, AnalysisMode::default(), default_cfg, ranges, &mut full_out);
            analyzer.analyze_window(ascii, win.clone(), BaseDirection::Ltr, AnalysisMode::default(), default_cfg, ranges, true, &mut win_out);
            assert!(!win_out.info[0].is_soft_wrap_before());
            let got: Vec<usize> = soft_wrap_bytes(&ascii[win.clone()], &win_out.info)
                .into_iter()
                .map(|b| b + win.start)
                .collect();
            let full_slice: Vec<usize> = soft_wrap_bytes(ascii, &full_out.info)
                .into_iter()
                .filter(|&b| b > win.start && b < win.end)
                .collect();
            assert_eq!(got, expected, "ascii window mismatch for ranges={ranges:?}");
            assert_eq!(got, full_slice, "ascii full/window mismatch for ranges={ranges:?}");
        }

        // Byte-exact seam checks under `Anywhere` (`analyze_full` with `is_ascii == true`).
        analyzer.analyze_window(ascii, win.clone(), BaseDirection::Ltr, AnalysisMode::default(), anywhere_cfg, &[(0, 6), (23, 29)], true, &mut win_out);
        assert!(!win_out.info[0].is_soft_wrap_before());
        assert!(win_out.info[1].is_soft_wrap_before());
        assert!(win_out.info[win.len() - 1].is_soft_wrap_before());

        analyzer.analyze_window(ascii, win.clone(), BaseDirection::Ltr, AnalysisMode::default(), anywhere_cfg, &[(0, 7), (22, 29)], true, &mut win_out);
        assert!(!win_out.info[0].is_soft_wrap_before());
        assert!(!win_out.info[1].is_soft_wrap_before());
        assert!(win_out.info[2].is_soft_wrap_before());
        assert!(win_out.info[win.len() - 2].is_soft_wrap_before());
        assert!(!win_out.info[win.len() - 1].is_soft_wrap_before());

        // Multi-byte UTF-8 window (`is_ascii == false`) crossing left, interior, and right seams.
        let uni = "é0 aé b0 cé d0 ü0";
        let uni_win = 3..18; // " aé b0 cé d0 "
        let uni_cases: &[(&[(usize, usize)], &[usize])] = &[
            (&[(0, 4)], &[4, 8, 11, 15]),
            (&[(1, 5)], &[8, 11, 15]),
            (&[(6, 12)], &[4, 15]),
            (&[(6, 11), (11, 16)], &[4, 11]),
            (&[(14, 21)], &[4, 8, 11]),
            (&[(15, 21)], &[4, 8, 11, 15]),
            (&[(17, 21)], &[4, 8, 11, 15]),
        ];
        for &(ranges, expected) in uni_cases {
            analyzer.analyze(uni, BaseDirection::Ltr, AnalysisMode::default(), default_cfg, ranges, &mut full_out);
            analyzer.analyze_window(uni, uni_win.clone(), BaseDirection::Ltr, AnalysisMode::default(), default_cfg, ranges, false, &mut win_out);
            assert!(!win_out.info[0].is_soft_wrap_before());
            let got: Vec<usize> = soft_wrap_bytes(&uni[uni_win.clone()], &win_out.info)
                .into_iter()
                .map(|b| b + uni_win.start)
                .collect();
            let full_slice: Vec<usize> = soft_wrap_bytes(uni, &full_out.info)
                .into_iter()
                .filter(|&b| b > uni_win.start && b < uni_win.end)
                .collect();
            assert_eq!(got, expected, "unicode window mismatch for ranges={ranges:?}");
            assert_eq!(got, full_slice, "unicode full/window mismatch for ranges={ranges:?}");
        }
    }

    #[test]
    fn large_no_wrap_ranges_and_multi_phrase_sa_dictionary_runs_scale_linearly() {
        const PAIRS: usize = 8_000;
        let mut ascii = String::with_capacity(PAIRS * 4);
        let mut ranges = Vec::with_capacity(PAIRS + PAIRS / 4);
        let mut expected_ascii = Vec::with_capacity(PAIRS - 1);
        for i in 0..PAIRS {
            let base = ascii.len();
            ascii.push_str("a b ");
            if i > 0 {
                expected_ascii.push(base);
            }
            ranges.push((base, base + 4));
            if i % 4 == 0 {
                ranges.push((base + 1, base + 3));
            }
        }
        ranges.reverse();

        let mut analyzer = Analyzer::new();
        let mut out = Analysis::default();
        analyzer.analyze(&ascii, BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), &ranges, &mut out);
        assert_eq!(soft_wrap_bytes(&ascii, &out.info), expected_ascii);
        assert!(analyzer.no_wrap_scratch.is_empty());
        assert!(analyzer.no_wrap_scratch.capacity() <= MAX_RETAINED_SCRATCH_ELEMS);

        // Steady-state calls within `MAX_RETAINED_SCRATCH_ELEMS` reuse `no_wrap_scratch` in place.
        let warm_ranges = &ranges[..4_000];
        analyzer.analyze(&ascii, BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), warm_ranges, &mut out);
        let nw_cap = analyzer.no_wrap_scratch.capacity();
        let nw_ptr = analyzer.no_wrap_scratch.as_ptr();
        assert!(nw_cap >= warm_ranges.len() && nw_cap <= MAX_RETAINED_SCRATCH_ELEMS);
        analyzer.analyze(&ascii, BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), warm_ranges, &mut out);
        assert_eq!(analyzer.no_wrap_scratch.capacity(), nw_cap);
        assert_eq!(analyzer.no_wrap_scratch.as_ptr(), nw_ptr);
        assert!(analyzer.no_wrap_scratch.is_empty());

        // Large multi-byte Unicode input exercising the single-pass `r_idx` cursor.
        const UNI_PAIRS: usize = 4_000;
        let mut uni = String::with_capacity(UNI_PAIRS * 5);
        let mut uni_ranges = Vec::with_capacity(UNI_PAIRS);
        let mut expected_uni = Vec::with_capacity(UNI_PAIRS - 1);
        for i in 0..UNI_PAIRS {
            let base = uni.len();
            uni.push_str("é b ");
            if i > 0 {
                expected_uni.push(base);
            }
            uni_ranges.push((base, base + 5));
        }
        uni_ranges.reverse();
        analyzer.analyze(&uni, BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), &uni_ranges, &mut out);
        assert_eq!(soft_wrap_bytes(&uni, &out.info), expected_uni);

        // Multi-phrase SA + non-SA dictionary runs with interleaved empty and unavailable SA runs.
        const RUNS: usize = 2_000;
        let mut dict_text = String::new();
        let mut expected_sa_bounds = Vec::with_capacity(RUNS);
        let mut th_starts = Vec::with_capacity(RUNS);
        let mut ja_starts = Vec::with_capacity(RUNS);
        for i in 0..RUNS {
            if i > 0 {
                dict_text.push(' ');
            }
            let th_start = dict_text.len();
            dict_text.push_str("ภาษาไทย");
            th_starts.push(th_start);
            expected_sa_bounds.push(th_start + 12);
            dict_text.push(' ');
            let ja_start = dict_text.len();
            dict_text.push_str("日本語");
            ja_starts.push(ja_start);
            if i % 5 == 0 {
                dict_text.push_str(" ไทย");
            }
        }

        out.clear();
        analyzer.analyze_full_with(&dict_text, 0, BaseDirection::Ltr, false, LineBreakConfig::default(), &[], &mut out, &mut |_, _, _| false);
        let mut expected_line_bounds = analyzer.line_bounds.clone();
        expected_line_bounds.extend_from_slice(&expected_sa_bounds);
        expected_line_bounds.sort_unstable();
        expected_line_bounds.dedup();

        let mut calls = 0_usize;
        let mut segment = |run: &str, lang: &str, bounds: &mut Vec<usize>| {
            calls += 1;
            match (lang, run) {
                ("th", "ภาษาไทย") => {
                    bounds.push(12);
                    true
                }
                ("th", "ไทย") => calls % 2 == 0,
                ("ja", "日本語") => {
                    bounds.extend_from_slice(&[3, 6]);
                    true
                }
                _ => false,
            }
        };

        out.clear();
        analyzer.analyze_full_with(&dict_text, 0, BaseDirection::Ltr, false, LineBreakConfig::default(), &[], &mut out, &mut segment);
        assert!(analyzer.dict_runs.windows(2).all(|w| w[0].0 < w[0].1 && w[0].1 <= w[1].0));
        assert!(analyzer.dict_bounds.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(analyzer.line_bounds, expected_line_bounds);

        let sw = soft_wrap_bytes(&dict_text, &out.info);
        let wb = word_boundary_bytes(&dict_text, &out.info);
        for &th_start in &th_starts {
            assert!(sw.binary_search(&(th_start + 12)).is_ok());
            assert!(wb.binary_search(&(th_start + 12)).is_ok());
            for delta in [3, 6, 9, 15, 18] {
                assert!(sw.binary_search(&(th_start + delta)).is_err());
            }
        }
        for &ja_start in &ja_starts {
            assert!(wb.binary_search(&(ja_start + 3)).is_ok());
            assert!(wb.binary_search(&(ja_start + 6)).is_ok());
        }

        let dict_cap = analyzer.dict_scratch.capacity();
        let dict_ptr = analyzer.dict_scratch.as_ptr();
        assert!(dict_cap >= 2);

        out.clear();
        analyzer.analyze_full_with(&dict_text, 0, BaseDirection::Ltr, false, LineBreakConfig::default(), &[], &mut out, &mut segment);
        assert_eq!(analyzer.dict_scratch.capacity(), dict_cap);
        assert_eq!(analyzer.dict_scratch.as_ptr(), dict_ptr);
        assert_eq!(analyzer.line_bounds, expected_line_bounds);
        assert_eq!(calls, 2 * (RUNS * 2 + RUNS / 5));

        // Non-SA interior dictionary bounds must never leak into `line_bounds` (combining mark keeps
        // `"日\u{3099}"` in one `"ja"` run where UAX #14 LB9 forbids breaking before `\u{3099}`).
        let ja_mark = "日\u{3099}";
        out.clear();
        analyzer.analyze_full_with(ja_mark, 0, BaseDirection::Ltr, false, LineBreakConfig::default(), &[], &mut out, &mut |_, _, _| false);
        let ja_base = analyzer.line_bounds.clone();
        out.clear();
        analyzer.analyze_full_with(ja_mark, 0, BaseDirection::Ltr, false, LineBreakConfig::default(), &[], &mut out, &mut |_, lang, bounds| {
            assert_eq!(lang, "ja");
            bounds.push(3);
            true
        });
        assert_eq!(analyzer.line_bounds, ja_base);
    }

    #[test]
    fn scratch_buffers_shrink_after_spike_above_retained_cap() {
        const SPIKE: usize = 8_192;
        let mut text = String::with_capacity(SPIKE * 4);
        let mut ranges = Vec::with_capacity(SPIKE);
        let mut expected = Vec::with_capacity(SPIKE - 1);
        for i in 0..SPIKE {
            let base = text.len();
            text.push_str("a b ");
            if i > 0 {
                expected.push(base);
            }
            ranges.push((base, base + 4));
        }

        let mut analyzer = Analyzer::new();
        let mut out = Analysis::default();
        analyzer.analyze(&text, BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), &ranges, &mut out);
        assert_eq!(soft_wrap_bytes(&text, &out.info), expected);
        assert!(analyzer.no_wrap_scratch.is_empty());
        assert!(analyzer.no_wrap_scratch.capacity() <= MAX_RETAINED_SCRATCH_ELEMS);

        // A single dictionary run yielding `SPIKE` interior breaks also bounds `dict_scratch`.
        let dict_run = "日".repeat(SPIKE + 1);
        let mut observed_cap = 0_usize;
        out.clear();
        analyzer.analyze_full_with(
            &dict_run,
            0,
            BaseDirection::Ltr,
            false,
            LineBreakConfig::default(),
            &[],
            &mut out,
            &mut |run, lang, bounds| {
                assert_eq!(lang, "ja");
                assert_eq!(run.len(), (SPIKE + 1) * 3);
                for i in 1..=SPIKE {
                    bounds.push(i * 3);
                }
                observed_cap = bounds.capacity();
                true
            },
        );
        assert!(observed_cap >= SPIKE);
        assert!(analyzer.dict_scratch.is_empty());
        assert!(analyzer.dict_scratch.capacity() <= MAX_RETAINED_SCRATCH_ELEMS);
        assert_eq!(analyzer.dict_bounds.len(), SPIKE);
    }
}
