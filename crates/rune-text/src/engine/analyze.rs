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
pub enum WordBreakMode { #[default] Normal, BreakAll, KeepAll }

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
    pub levels: Vec<BidiLevel>,
    pub paragraph_level: BidiLevel,
    /// Per-paragraph `(char_start, base_level)` when paragraphs differ in base direction.
    pub para_levels: Vec<(u32, BidiLevel)>,
    /// Per-paragraph `(byte_start, base_level)` preconverted from [`Self::para_levels`] once during analysis.
    pub para_byte_levels: Vec<(u32, BidiLevel)>,
    pub is_plain_ascii: bool,
    analyzed_text_len: Option<usize>,
}

impl Analysis {
    pub fn clear(&mut self) {
        self.info.clear();
        self.levels.clear();
        self.paragraph_level = BidiLevel::new(0);
        self.para_levels.clear();
        self.para_byte_levels.clear();
        self.is_plain_ascii = false;
        self.analyzed_text_len = None;
    }
    #[inline] pub fn char_info(&self) -> &[CharInfo] { &self.info }
    #[inline] pub fn bidi_levels(&self) -> &[BidiLevel] { &self.levels }
    #[inline] pub fn paragraph_level(&self) -> BidiLevel { self.paragraph_level }
    #[inline] pub(crate) const fn analyzed_text_len(&self) -> Option<usize> { self.analyzed_text_len }
    #[inline] pub fn level_at(&self, i: usize) -> BidiLevel {
        self.levels.get(i).copied().unwrap_or(self.paragraph_level)
    }
}

/// Reusable single-pass text analyzer.
pub struct Analyzer {
    bidi: BidiResolver,
    line_bounds: Vec<usize>,
    dict_bounds: Vec<usize>,
    dict_runs: Vec<(usize, usize, bool)>,
    analyze_calls: usize,
    analyzed_bytes: usize,
    edit_headroom_enabled: bool,
}

impl Default for Analyzer {
    fn default() -> Self {
        Self {
            bidi: BidiResolver::default(),
            line_bounds: Vec::new(),
            dict_bounds: Vec::new(),
            dict_runs: Vec::new(),
            analyze_calls: 0,
            analyzed_bytes: 0,
            edit_headroom_enabled: true,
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
    fn reserve_ascii_info(&self, out: &mut Analysis, len: usize) {
        if self.edit_headroom_enabled {
            super::ascii_table::reserve_ascii_edit_headroom(&mut out.info, len);
        } else {
            out.info.reserve(len);
        }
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
    pub fn analyze(
        &mut self,
        text: &str,
        base_direction: BaseDirection,
        mode: AnalysisMode,
        line_break: LineBreakConfig,
        no_wrap_ranges: &[(usize, usize)],
        out: &mut Analysis,
    ) {
        self.analyze_calls = self.analyze_calls.saturating_add(1);
        self.analyzed_bytes = self.analyzed_bytes.saturating_add(text.len());
        out.clear();
        if text.is_empty() {
            if !mode.byte_order_ltr && base_direction == BaseDirection::Rtl {
                out.paragraph_level = BidiLevel::new(1);
            }
            out.analyzed_text_len = Some(0);
            return;
        }
        let is_plain_ascii = text.as_bytes().iter().all(|&b| matches!(b, 0x20..=0x7E | b'\r' | b'\n'));
        out.is_plain_ascii = is_plain_ascii;

        if mode.no_wrap {
            self.analyze_no_wrap(text, base_direction, mode.byte_order_ltr, out);
        } else if !(is_plain_ascii
            && line_break.strictness != LineBreakStrictness::Anywhere
            && line_break.word_break == WordBreakMode::Normal
            && self.try_analyze_ascii_fast(text, base_direction, mode.byte_order_ltr, no_wrap_ranges, out))
        {
            self.analyze_full(text, base_direction, mode.byte_order_ltr, line_break, no_wrap_ranges, out);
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
        let win_text = &new_text[win_byte_range];
        self.analyze_calls = self.analyze_calls.saturating_add(1);
        self.analyzed_bytes = self.analyzed_bytes.saturating_add(win_text.len());
        out.clear();
        if win_text.is_empty() {
            if !mode.byte_order_ltr && base_direction == BaseDirection::Rtl {
                out.paragraph_level = BidiLevel::new(1);
            }
            out.is_plain_ascii = whole_text_is_plain_ascii;
            out.analyzed_text_len = None;
            return;
        }
        let win_is_plain_ascii =
            win_text.as_bytes().iter().all(|&b| matches!(b, 0x20..=0x7E | b'\r' | b'\n'));
        if mode.no_wrap {
            self.analyze_no_wrap(win_text, base_direction, mode.byte_order_ltr, out);
        } else if !(win_is_plain_ascii
            && line_break.strictness != LineBreakStrictness::Anywhere
            && line_break.word_break == WordBreakMode::Normal
            && self.try_analyze_ascii_fast(
                win_text,
                base_direction,
                mode.byte_order_ltr,
                no_wrap_ranges,
                out,
            ))
        {
            self.analyze_full(
                win_text,
                base_direction,
                mode.byte_order_ltr,
                line_break,
                no_wrap_ranges,
                out,
            );
        }
        out.is_plain_ascii = whole_text_is_plain_ascii;
        out.analyzed_text_len = None;
    }

    fn analyze_no_wrap(&mut self, text: &str, base_dir: BaseDirection, byte_order_ltr: bool, out: &mut Analysis) {
        let mut needs_bidi = false;
        if text.is_ascii() {
            self.reserve_ascii_info(out, text.len());
            let mut prev_cr = false;
            for &b in text.as_bytes() {
                let mut info = ascii_base_info(b);
                if !(prev_cr && b == b'\n') {
                    info.flags |= F_GRAPHEME_START;
                }
                prev_cr = b == b'\r';
                out.info.push(info);
            }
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

    fn try_analyze_ascii_fast(
        &mut self,
        text: &str,
        base_dir: BaseDirection,
        byte_order_ltr: bool,
        no_wrap_ranges: &[(usize, usize)],
        out: &mut Analysis,
    ) -> bool {
        let bytes = text.as_bytes();
        self.reserve_ascii_info(out, bytes.len());
        let (mut pp_ch, mut p_ch) = (None, None);
        let (mut pp_wb, mut p_wb) = (WB_OTHER, WB_OTHER);
        let (mut prev_cr, mut prev_mand) = (false, false);

        for (i, &b) in bytes.iter().enumerate() {
            let ch = char::from(b);
            let cur_wb = ASCII_WB[usize::from(b)];
            let cur_mand = b == b'\n' || b == b'\r';
            let is_g = !(prev_cr && b == b'\n');
            let is_w = i == 0 || {
                let next_wb = bytes.get(i + 1).map_or(WB_OTHER, |&nb| ASCII_WB[usize::from(nb)]);
                ascii_is_word_boundary(pp_wb, p_wb, cur_wb, next_wb)
            };
            let is_sw = if cur_mand || prev_mand {
                false
            } else if let Some(prev) = p_ch {
                match chromium_break_override(pp_ch, prev, ch) {
                    Some(v) => v,
                    None if b == b' ' => false,
                    None => { out.clear(); return false; }
                }
            } else {
                false
            };
            let mut info = ascii_base_info(b);
            if is_g { info.flags |= F_GRAPHEME_START; }
            if is_w { info.flags |= F_WORD_BOUNDARY; }
            if is_sw { info.flags |= F_SOFT_WRAP; }
            out.info.push(info);
            pp_ch = p_ch;
            p_ch = Some(ch);
            pp_wb = p_wb;
            p_wb = cur_wb;
            prev_cr = b == b'\r';
            prev_mand = cur_mand;
        }
        apply_no_wrap_ranges(text, no_wrap_ranges, &mut out.info);
        if !byte_order_ltr && base_dir == BaseDirection::Rtl {
            self.resolve_bidi(text, base_dir, byte_order_ltr, false, out);
        }
        true
    }

    fn analyze_full(
        &mut self,
        text: &str,
        base_dir: BaseDirection,
        byte_order_ltr: bool,
        line_break: LineBreakConfig,
        no_wrap_ranges: &[(usize, usize)],
        out: &mut Analysis,
    ) {
        self.analyze_full_with(
            text,
            base_dir,
            byte_order_ltr,
            line_break,
            no_wrap_ranges,
            out,
            &mut crate::segmenter::dictionary_words,
        );
    }

    fn analyze_full_with(
        &mut self,
        text: &str,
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
        for &(start, end, is_sa) in &self.dict_runs {
            if is_sa {
                self.line_bounds.extend(self.dict_bounds.iter().copied().filter(|&b| b > start && b < end));
            }
        }
        if self.line_bounds.len() > before_dict {
            self.line_bounds.sort_unstable();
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
                chromium_break_override(pp_ch, prev, ch).unwrap_or(rule_lb)
            } else {
                false
            };
            needs_bidi |= push_unicode_info(&mut out.info, ch, is_g, is_w, is_sw);
            pp_ch = p_ch;
            p_ch = Some(ch);
            prev_mand = cur_mand;
        }
        apply_no_wrap_ranges(text, no_wrap_ranges, &mut out.info);
        self.resolve_bidi(text, base_dir, byte_order_ltr, needs_bidi, out);
    }

    fn collect_dictionary_runs(
        &mut self,
        text: &str,
        segment_dict: &mut impl FnMut(&str, &str, &mut Vec<usize>) -> bool,
    ) {
        self.dict_runs.clear();
        self.dict_bounds.clear();
        let mut open: Option<(usize, &'static str, bool)> = None;
        let mut scratch = Vec::new();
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
                push_dict_run(text, start, at, lang, sa, &mut scratch, &mut self.dict_runs, &mut self.dict_bounds, segment_dict);
            }
            open = dict_language(script).map(|(lang, sa)| (at, lang, sa));
        }
        if let Some((start, lang, sa)) = open {
            push_dict_run(text, start, text.len(), lang, sa, &mut scratch, &mut self.dict_runs, &mut self.dict_bounds, segment_dict);
        }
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

fn apply_no_wrap_ranges(text: &str, no_wrap_ranges: &[(usize, usize)], info: &mut [CharInfo]) {
    if no_wrap_ranges.is_empty() { return; }
    for (ci, (byte_pos, _)) in text.char_indices().enumerate() {
        if info[ci].is_soft_wrap_before()
            && no_wrap_ranges.iter().any(|&(s, e)| s < byte_pos && byte_pos < e)
        {
            info[ci].set_soft_wrap(false);
        }
    }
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
    if contributes_to_shaping(gc, script) { flags |= F_CONTRIBUTES; }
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
const fn ascii_base_info(b: u8) -> CharInfo {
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
            BaseDirection::Ltr,
            false,
            LineBreakConfig::default(),
            &[],
            &mut out,
            &mut |_, _, _| false,
        );
        assert_eq!(words_of(sample, &out.info), vec!["xx", " ", "日", "本", "語", " ", "yy"]);

        // When the platform ICU backend handles `日本語`, end-to-end `Analyzer::analyze` keeps it unified.
        if crate::segmenter::dictionary_words("日本語", "ja", &mut Vec::new()) {
            analyzer.analyze(
                sample,
                BaseDirection::Ltr,
                AnalysisMode::default(),
                LineBreakConfig::default(),
                &[],
                &mut out,
            );
            assert_eq!(words_of(sample, &out.info), vec!["xx", " ", "日本語", " ", "yy"]);
        }
    }
}