// Copyright 2025 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Text analysis.
//!
//! Analysis is performed prior to shaping and is independent of fonts, turning a `&str` into
//! [`Analysis`].

use alloc::vec::Vec;
use core::ops::Range;

use icu_locale_core::{LanguageIdentifier, langid};
use icu_normalizer::properties::{
    CanonicalComposition, CanonicalCompositionBorrowed, CanonicalDecomposition,
    CanonicalDecompositionBorrowed,
};
use icu_properties::props::{BidiMirroringGlyph, GeneralCategory, GraphemeClusterBreak, Script};
use icu_properties::{
    CodePointMapData, CodePointMapDataBorrowed, PropertyNamesShort, PropertyNamesShortBorrowed,
};
use icu_segmenter::options::{
    LineBreakOptions, LineBreakStrictness, LineBreakWordOption, WordBreakInvariantOptions,
};
use icu_segmenter::{
    GraphemeClusterSegmenter, GraphemeClusterSegmenterBorrowed, LineSegmenter,
    LineSegmenterBorrowed, WordSegmenter, WordSegmenterBorrowed,
};
use parlance::{BaseDirection, BidiLevel, LineBreak, WordBreak};
use parley_data::Properties;

use crate::bidi;
use crate::break_overrides::LineBreakContext;
use crate::{AnalysisOptions, Analyzer, LineBreakConfig};

/// The result of [`Analyzer::analyze`].
#[derive(Debug, Default)]
pub struct Analysis {
    /// Info for each character.
    pub(crate) info: Vec<CharInfo>,

    /// Bidi level for each character, parallel to `info`.
    ///
    /// Empty if the text is all LTR.
    pub(crate) levels: Vec<BidiLevel>,

    /// The base bidi level of the paragraph of text.
    pub(crate) paragraph_level: BidiLevel,
}

impl Analysis {
    /// Create a reusable [`Analysis`].
    ///
    /// Pass this to [`Analyzer::analyze`].
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clear the result while retaining capacity.
    pub(crate) fn clear(&mut self) {
        self.info.clear();
        self.levels.clear();
        self.paragraph_level = BidiLevel::new(0);
    }

    /// The per-character info in source order.
    #[inline(always)]
    pub fn char_info(&self) -> &[CharInfo] {
        &self.info
    }

    /// The bidi level for each character, parallel to [`Self::char_info`].
    ///
    /// Empty when the whole paragraph is left-to-right.
    #[inline(always)]
    pub fn bidi_levels(&self) -> &[BidiLevel] {
        &self.levels
    }

    /// The base bidi level of the paragraph of text.
    #[inline(always)]
    pub fn paragraph_level(&self) -> BidiLevel {
        self.paragraph_level
    }
}

// TODO: Make `pub(crate)` once `parley_engine` owns shaping.
#[doc(hidden)]
#[expect(missing_debug_implementations, reason = "Will become private")]
pub struct AnalysisDataSources;

impl AnalysisDataSources {
    #[expect(clippy::new_without_default, reason = "Will become private")]
    pub fn new() -> Self {
        Self
    }

    #[inline(always)]
    pub fn properties(&self, c: char) -> Properties {
        Properties::get(c)
    }

    #[inline(always)]
    pub fn grapheme_segmenter(&self) -> GraphemeClusterSegmenterBorrowed<'_> {
        const { GraphemeClusterSegmenter::new() }
    }

    #[inline(always)]
    fn word_segmenter(&self) -> WordSegmenterBorrowed<'static> {
        #[cfg(feature = "complex-scripts")]
        {
            WordSegmenter::new_dictionary(WordBreakInvariantOptions::default())
        }
        #[cfg(not(feature = "complex-scripts"))]
        {
            const { WordSegmenter::new_for_non_complex_scripts(WordBreakInvariantOptions::default()) }
        }
    }

    #[inline(always)]
    fn line_segmenter(&self, key: SegmenterKey) -> LineSegmenterBorrowed<'static> {
        // We use Japanese arbitrarily; see `SegmenterKey::ja_zh`.
        static JA: LanguageIdentifier = langid!("ja");

        let mut opt = LineBreakOptions::default();
        opt.word_option = Some(key.word_option);
        opt.strictness = Some(key.strictness);
        opt.content_locale = key.ja_zh.then_some(&JA);
        line_segmenter_impl(opt)
    }

    #[inline(always)]
    pub fn composing_normalizer(&self) -> CanonicalCompositionBorrowed<'_> {
        const { CanonicalComposition::new() }
    }

    #[inline(always)]
    pub fn decomposing_normalizer(&self) -> CanonicalDecompositionBorrowed<'_> {
        const { CanonicalDecomposition::new() }
    }

    #[inline(always)]
    pub fn script_short_name(&self) -> PropertyNamesShortBorrowed<'static, Script> {
        PropertyNamesShort::new()
    }

    #[inline(always)]
    fn brackets(&self) -> CodePointMapDataBorrowed<'_, BidiMirroringGlyph> {
        const { CodePointMapData::new() }
    }
}

/// The segmenters an [`Analyzer`] has made, kept for its next texts (Rune:
/// vendor/parley_engine.patch). Making one looks up its rule data and, with `complex-scripts`,
/// loads the dictionaries; they're `'static` and `Copy`, so a kept one is the same value a new
/// one would be.
#[derive(Default)]
pub(crate) struct Segmenters {
    line: Vec<(SegmenterKey, LineSegmenterBorrowed<'static>)>,
    word: Option<WordSegmenterBorrowed<'static>>,
}

impl Segmenters {
    fn line(&mut self, key: SegmenterKey) -> LineSegmenterBorrowed<'static> {
        if let Some((_, segmenter)) = self.line.iter().find(|(k, _)| *k == key) {
            return *segmenter;
        }
        let segmenter = AnalysisDataSources::new().line_segmenter(key);
        self.line.push((key, segmenter));
        segmenter
    }

    fn word(&mut self) -> WordSegmenterBorrowed<'static> {
        *self
            .word
            .get_or_insert_with(|| AnalysisDataSources::new().word_segmenter())
    }
}

// `line-dictionaries` (Rune: vendor/parley_engine.patch): the line segmenter's Thai, Lao, Khmer and
// Burmese dictionaries without the word segmenter's (Chinese and Japanese words come from the host's
// `dictionary` segmenter instead).
#[cfg(any(feature = "complex-scripts", feature = "line-dictionaries"))]
#[inline(always)]
fn line_segmenter_impl(opt: LineBreakOptions<'_>) -> LineSegmenterBorrowed<'static> {
    LineSegmenter::new_dictionary(opt)
}

#[cfg(not(any(feature = "complex-scripts", feature = "line-dictionaries")))]
#[inline(always)]
fn line_segmenter_impl(opt: LineBreakOptions<'_>) -> LineSegmenterBorrowed<'static> {
    LineSegmenter::new_for_non_complex_scripts(opt)
}

/// The line segmenter configuration for a [`LineBreakConfig`].
///
/// Configurations which result in the same segmentation map to the same key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SegmenterKey {
    word_option: LineBreakWordOption,
    strictness: LineBreakStrictness,
    /// See [`LineBreakConfig::language`]; the only languages which impact segmentation are
    /// Chinese and Japanese. These impact it in the same way, and only under
    /// [`LineBreak::Normal`] and [`LineBreak::Loose`], so we only track whether one of them
    /// applies.
    ja_zh: bool,
}

impl SegmenterKey {
    const DEFAULT: Self = Self {
        word_option: LineBreakWordOption::Normal,
        strictness: LineBreakStrictness::Strict,
        ja_zh: false,
    };

    fn new(config: &LineBreakConfig) -> Self {
        let strictness = match config.line_break {
            LineBreak::Strict => LineBreakStrictness::Strict,
            LineBreak::Normal => LineBreakStrictness::Normal,
            LineBreak::Loose => LineBreakStrictness::Loose,
            // We add opportunities per grapheme ourselves.
            LineBreak::Anywhere => return Self::DEFAULT,
        };
        let word_option = match config.word_break {
            WordBreak::Normal => LineBreakWordOption::Normal,
            WordBreak::BreakAll => LineBreakWordOption::BreakAll,
            WordBreak::KeepAll => LineBreakWordOption::KeepAll,
        };
        let ja_zh = match strictness {
            LineBreakStrictness::Normal | LineBreakStrictness::Loose => config
                .language
                .is_some_and(|language| matches!(language.language(), "ja" | "zh")),
            _ => false,
        };
        Self {
            word_option,
            strictness,
            ja_zh,
        }
    }
}

/// Per-character analysis info.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct CharInfo {
    /// The Unicode script this character belongs to.
    pub script: Script,
    flags: u16,
}

impl CharInfo {
    const VARIATION_SELECTOR_SHIFT: u16 = 0;
    const REGION_INDICATOR_SHIFT: u16 = 1;
    const CONTROL_SHIFT: u16 = 2;
    const EMOJI_OR_PICTOGRAPH_SHIFT: u16 = 3;
    const CONTRIBUTES_TO_SHAPING_SHIFT: u16 = 4;
    const FORCE_NORMALIZE_SHIFT: u16 = 5;
    const GRAPHEME_START_SHIFT: u16 = 6;
    const WORD_BOUNDARY_SHIFT: u8 = 7;
    const SOFT_WRAP_OPPORTUNITY_SHIFT: u16 = 8;
    const EMOJI_SHIFT: u16 = 9;
    const EMOJI_PRESENTATION_SHIFT: u16 = 10;
    const EMOJI_MODIFIER_SHIFT: u16 = 11;
    const EMOJI_MODIFIER_BASE_SHIFT: u16 = 12;

    const VARIATION_SELECTOR_MASK: u16 = 1 << Self::VARIATION_SELECTOR_SHIFT;
    const REGION_INDICATOR_MASK: u16 = 1 << Self::REGION_INDICATOR_SHIFT;
    const CONTROL_MASK: u16 = 1 << Self::CONTROL_SHIFT;
    const EMOJI_OR_PICTOGRAPH_MASK: u16 = 1 << Self::EMOJI_OR_PICTOGRAPH_SHIFT;
    const CONTRIBUTES_TO_SHAPING_MASK: u16 = 1 << Self::CONTRIBUTES_TO_SHAPING_SHIFT;
    const FORCE_NORMALIZE_MASK: u16 = 1 << Self::FORCE_NORMALIZE_SHIFT;
    const GRAPHEME_START_MASK: u16 = 1 << Self::GRAPHEME_START_SHIFT;
    const WORD_BOUNDARY_MASK: u16 = 1 << Self::WORD_BOUNDARY_SHIFT;
    const SOFT_WRAP_OPPORTUNITY_MASK: u16 = 1 << Self::SOFT_WRAP_OPPORTUNITY_SHIFT;
    const EMOJI_MASK: u16 = 1 << Self::EMOJI_SHIFT;
    const EMOJI_PRESENTATION_MASK: u16 = 1 << Self::EMOJI_PRESENTATION_SHIFT;
    const EMOJI_MODIFIER_MASK: u16 = 1 << Self::EMOJI_MODIFIER_SHIFT;
    const EMOJI_MODIFIER_BASE_MASK: u16 = 1 << Self::EMOJI_MODIFIER_BASE_SHIFT;

    const fn new(
        script: Script,
        is_variation_selector: bool,
        is_region_indicator: bool,
        is_control: bool,
        is_emoji_or_pictograph: bool,
        contributes_to_shaping: bool,
        force_normalize: bool,
        is_grapheme_start: bool,
        is_word_boundary: bool,
        is_soft_wrap_opportunity: bool,
        is_emoji: bool,
        is_emoji_presentation: bool,
        is_emoji_modifier: bool,
        is_emoji_modifier_base: bool,
    ) -> Self {
        Self {
            script,
            flags: (is_variation_selector as u16) << Self::VARIATION_SELECTOR_SHIFT
                | (is_region_indicator as u16) << Self::REGION_INDICATOR_SHIFT
                | (is_control as u16) << Self::CONTROL_SHIFT
                | (is_emoji_or_pictograph as u16) << Self::EMOJI_OR_PICTOGRAPH_SHIFT
                | (contributes_to_shaping as u16) << Self::CONTRIBUTES_TO_SHAPING_SHIFT
                | (force_normalize as u16) << Self::FORCE_NORMALIZE_SHIFT
                | (is_grapheme_start as u16) << Self::GRAPHEME_START_SHIFT
                | (is_word_boundary as u16) << Self::WORD_BOUNDARY_SHIFT
                | (is_soft_wrap_opportunity as u16) << Self::SOFT_WRAP_OPPORTUNITY_SHIFT
                | (is_emoji as u16) << Self::EMOJI_SHIFT
                | (is_emoji_presentation as u16) << Self::EMOJI_PRESENTATION_SHIFT
                | (is_emoji_modifier as u16) << Self::EMOJI_MODIFIER_SHIFT
                | (is_emoji_modifier_base as u16) << Self::EMOJI_MODIFIER_BASE_SHIFT,
        }
    }

    /// Whether this character is a variation selector.
    #[inline(always)]
    pub fn is_variation_selector(self) -> bool {
        self.flags & Self::VARIATION_SELECTOR_MASK != 0
    }

    /// Whether this character is a regional indicator symbol.
    #[inline(always)]
    pub fn is_region_indicator(self) -> bool {
        self.flags & Self::REGION_INDICATOR_MASK != 0
    }

    /// Whether this character is a control character.
    #[inline(always)]
    pub fn is_control(self) -> bool {
        self.flags & Self::CONTROL_MASK != 0
    }

    /// Returns whether the character has either of the `Emoji` or`Extended_Pictographic` properties.
    ///
    /// Parley Engine uses this to determine whether a character might be part of an Emoji, and so whether to do
    /// more stringent checks.
    ///
    /// [UTS #51]: https://www.unicode.org/reports/tr51/tr51-29.html#Emoji_Properties
    #[inline(always)]
    pub fn is_emoji_or_pictograph(self) -> bool {
        self.flags & Self::EMOJI_OR_PICTOGRAPH_MASK != 0
    }

    /// Whether this character has the `Emoji` property ([UTS #51][]).
    ///
    /// [UTS #51]: https://www.unicode.org/reports/tr51/tr51-29.html#Emoji_Properties
    #[inline(always)]
    pub fn is_emoji(self) -> bool {
        self.flags & Self::EMOJI_MASK != 0
    }

    /// Whether this character has the `Emoji_Presentation` property ([UTS #51][]), i.e. it is
    /// displayed as an emoji by default.
    ///
    /// [UTS #51]: https://www.unicode.org/reports/tr51/tr51-29.html#Emoji_Properties
    #[inline(always)]
    pub fn is_emoji_presentation(self) -> bool {
        self.flags & Self::EMOJI_PRESENTATION_MASK != 0
    }

    /// Whether this character has the `Emoji_Modifier` property ([UTS #51][]), i.e. it is a
    /// skin tone modifier.
    ///
    /// [UTS #51]: https://www.unicode.org/reports/tr51/tr51-29.html#Emoji_Properties
    #[inline(always)]
    pub fn is_emoji_modifier(self) -> bool {
        self.flags & Self::EMOJI_MODIFIER_MASK != 0
    }

    /// Whether this character has the `Emoji_Modifier_Base` property ([UTS #51][]), i.e. it can
    /// be followed by a skin tone modifier.
    ///
    /// [UTS #51]: https://www.unicode.org/reports/tr51/tr51-29.html#Emoji_Properties
    #[inline(always)]
    pub fn is_emoji_modifier_base(self) -> bool {
        self.flags & Self::EMOJI_MODIFIER_BASE_MASK != 0
    }

    /// Whether this character contributes glyphs to shaping (`false` for control characters and
    /// most format characters).
    #[inline(always)]
    pub fn contributes_to_shaping(self) -> bool {
        self.flags & Self::CONTRIBUTES_TO_SHAPING_MASK != 0
    }

    /// Whether this character should be normalized before glyph mapping during shaping.
    #[inline(always)]
    pub fn force_normalize(self) -> bool {
        self.flags & Self::FORCE_NORMALIZE_MASK != 0
    }

    /// Whether this character begins a grapheme cluster ([UAX #29 § 3][graphemes]).
    ///
    /// [graphemes]: https://www.unicode.org/reports/tr29/#Grapheme_Cluster_Boundaries
    #[inline(always)]
    pub fn is_grapheme_start(self) -> bool {
        self.flags & Self::GRAPHEME_START_MASK != 0
    }

    /// Whether there is a word boundary before this character ([UAX #29 § 4][words]).
    ///
    /// [words]: https://www.unicode.org/reports/tr29/#Word_Boundaries
    #[inline(always)]
    pub fn is_word_boundary(self) -> bool {
        self.flags & Self::WORD_BOUNDARY_MASK != 0
    }

    /// Whether there is a soft wrap opportunity before this character ([UAX #14][line-breaking]).
    ///
    /// Note mandatory breaks (like `\n`) are encoded as [`Whitespace`](crate::shape::Whitespace).
    ///
    /// [line-breaking]: https://www.unicode.org/reports/tr14/
    #[inline(always)]
    pub fn is_soft_wrap_opportunity(self) -> bool {
        self.flags & Self::SOFT_WRAP_OPPORTUNITY_MASK != 0
    }
}

pub(crate) fn analyze_text(
    analyzer: &mut Analyzer,
    text: &str,
    options: &AnalysisOptions<'_>,
    analysis: &mut Analysis,
) {
    if text.is_empty() {
        if crate::is_byte_order_ltr() {
            analysis.paragraph_level = BidiLevel::new(0);
            return;
        }
        analyzer
            .bidi
            .resolve(core::iter::empty(), options.base_direction);
        analysis.paragraph_level = analyzer.bidi.base_level();
        return;
    }

    // Single-line non-wrapping display fast path (Rune: vendor/parley_engine.patch): skips ICU4X
    // LineSegmenter, dictionary::Words, WordSegmenter, and line_break_override while keeping exact
    // Unicode properties, grapheme cluster starts, and bidi resolution.
    if crate::is_no_wrap_analysis() {
        analyze_no_wrap(analyzer, text, options, analysis);
        return;
    }

    // Byte-exact ASCII fast path (Rune: vendor/parley_engine.patch): matches UAX #14 +
    // `line_break_override` (e.g. `CHROMIUM_LINE_BREAK_OVERRIDE`) + UAX #29 grapheme & word
    // boundaries bit-for-bit without invoking ICU4X segmenters or allocating.
    if analyze_ascii_fast(analyzer, text, options, analysis) {
        return;
    }

    analyze_text_icu(analyzer, text, options, analysis);
}

fn analyze_text_icu(
    analyzer: &mut Analyzer,
    text: &str,
    options: &AnalysisOptions<'_>,
    analysis: &mut Analysis,
) {
    struct DenseLineBreaks<'a> {
        line_break: &'a [(Range<usize>, LineBreakConfig)],
        next: usize,
        cursor: usize,
        text_len: usize,
    }

    impl<'a> DenseLineBreaks<'a> {
        fn new(line_break: &'a [(Range<usize>, LineBreakConfig)], text_len: usize) -> Self {
            Self {
                line_break,
                next: 0,
                cursor: 0,
                text_len,
            }
        }
    }

    impl Iterator for DenseLineBreaks<'_> {
        type Item = (Range<usize>, SegmenterKey);

        fn next(&mut self) -> Option<Self::Item> {
            if self.cursor >= self.text_len {
                return None;
            }
            while self
                .line_break
                .get(self.next)
                .is_some_and(|(range, _)| range.is_empty())
            {
                self.next += 1;
            }
            match self.line_break.get(self.next) {
                Some((range, _)) if self.cursor < range.start => {
                    let segment = self.cursor..range.start;
                    self.cursor = range.start;
                    Some((segment, SegmenterKey::DEFAULT))
                }
                Some((range, config)) => {
                    self.cursor = range.end;
                    self.next += 1;
                    Some((range.start..range.end, SegmenterKey::new(config)))
                }
                None => {
                    let segment = self.cursor..self.text_len;
                    self.cursor = self.text_len;
                    Some((segment, SegmenterKey::DEFAULT))
                }
            }
        }
    }

    struct LineBreakSegmentIter<'a, I: Iterator> {
        text: &'a str,
        segments: I,
        char_indices: core::str::CharIndices<'a>,
        current_char: (usize, char),
        building_range_start: usize,
        previous_key: SegmenterKey,
        done: bool,
    }

    impl<'a, I> LineBreakSegmentIter<'a, I>
    where
        I: Iterator<Item = (Range<usize>, SegmenterKey)>,
    {
        fn new(text: &'a str, segments: I, first_segment: (Range<usize>, SegmenterKey)) -> Self {
            let mut char_indices = text.char_indices();
            let current_char_len = char_indices.next().unwrap();

            Self {
                text,
                segments,
                char_indices,
                current_char: current_char_len,
                building_range_start: first_segment.0.start,
                previous_key: first_segment.1,
                done: false,
            }
        }
    }

    impl<'a, I> Iterator for LineBreakSegmentIter<'a, I>
    where
        I: Iterator<Item = (Range<usize>, SegmenterKey)>,
    {
        type Item = (&'a str, SegmenterKey, bool);

        fn next(&mut self) -> Option<Self::Item> {
            if self.done {
                return None;
            }
            for (range, key) in self.segments.by_ref() {
                assert!(range.start < range.end, "Segments must not be empty");
                let style_start_index = range.start;
                let mut prev_char_index = self.current_char;
                while self.current_char.0 < style_start_index {
                    prev_char_index = self.current_char;
                    self.current_char = self.char_indices.next().unwrap();
                }
                let current_key = key;
                if self.previous_key == current_key {
                    continue;
                }
                let prev_size = prev_char_index.1.len_utf8();
                let size = self.current_char.1.len_utf8();
                let substring = &self.text[self.building_range_start..style_start_index + size];
                let result_style = self.previous_key;
                self.building_range_start = style_start_index - prev_size;
                self.previous_key = current_key;
                return Some((substring, result_style, false));
            }
            self.done = true;
            let last_substring = &self.text[self.building_range_start..self.text.len()];
            Some((last_substring, self.previous_key, true))
        }
    }

    // Line boundaries (word break naming refers to the line boundary determination config).
    //
    // This breaks text into sequences with similar line boundary config (part of style
    // information). If this config is consistent for all text, we use a fast path through this.
    let mut segments = DenseLineBreaks::new(options.line_break, text.len());
    // `text` is non-empty (checked above), so there is always at least one segment.
    let first_segment = segments.next().unwrap();
    let contiguous_substrings = LineBreakSegmentIter::new(text, segments, first_segment);

    let mut global_offset = 0;
    let mut line_boundary_positions = core::mem::take(&mut analyzer.line_boundary_positions);
    line_boundary_positions.clear();

    let data_sources = AnalysisDataSources::new();

    for (substring_index, (substring, segmenter_key, last)) in contiguous_substrings.enumerate() {
        // Fast path for text with a single segmenter configuration.
        if substring_index == 0 && last {
            let mut lb_iter = analyzer
                .segmenters
                .line(segmenter_key)
                .segment_str(substring);

            let _first = lb_iter.next();
            let second = lb_iter.next();
            if second.is_none() {
                continue;
            }
            let third = lb_iter.next();
            if third.is_none() {
                continue;
            }

            let iter = [second.unwrap(), third.unwrap()].into_iter().chain(lb_iter);

            line_boundary_positions.extend(iter);
            // Remove the unnecessary boundary at the end added by ICU4X.
            line_boundary_positions.pop();
            break;
        }

        let line_boundaries_iter = analyzer
            .segmenters
            .line(segmenter_key)
            .segment_str(substring);

        let mut substring_chars = substring.chars();
        if substring_index != 0 {
            global_offset -= substring_chars.next().unwrap().len_utf8();
        }
        // There will always be at least two characters if we are not taking the fast path for
        // a single word break style substring.
        let last_len = substring_chars.next_back().unwrap().len_utf8();

        // Mark line boundaries (overriding word boundaries where present).
        for (index, pos) in line_boundaries_iter.enumerate() {
            // icu adds leading and trailing line boundaries, which we don't use.
            if index == 0 || pos == substring.len() {
                continue;
            }

            // For all but the last substring, we ignore line boundaries caused by the last
            // character, as this character is carried back from the next substring, and will be
            // accounted for there.
            if !last && pos == substring.len() - last_len {
                continue;
            }
            line_boundary_positions.push(pos + global_offset);
        }

        if !last {
            global_offset += substring.len() - last_len;
        }
    }

    // Words, and in Thai, Lao, Khmer and Burmese line breaks, that the host's dictionary finds
    // (`dictionary`; Rune: vendor/parley_engine.patch).
    let mut dictionary = crate::dictionary::Words::of(text, |c| data_sources.properties(c));
    let before = line_boundary_positions.len();
    line_boundary_positions.extend(dictionary.line_breaks());
    if line_boundary_positions.len() > before {
        line_boundary_positions.sort_unstable();
        line_boundary_positions.dedup();
    }

    // Collect boundary byte positions compactly
    let mut wb_iter = analyzer.segmenters.word().segment_str(text).peekable();
    let mut gb_iter = data_sources
        .grapheme_segmenter()
        .segment_str(text)
        .peekable();

    // Merge boundaries - line takes precedence over word
    let mut lb_iter = line_boundary_positions.iter().peekable();
    let mut prev_char = None;
    let mut prev_prev_char = None;
    // Whether the preceding character is a mandatory break.
    let mut prev_is_mandatory_linebreak = false;
    // Whether the preceding character is a break-space, i.e. a space, tab or ideographic space in
    // a `break_spaces` range.
    let mut prev_is_break_space = false;
    let mut break_spaces_iter = options.break_spaces.iter().peekable();
    let mut break_anywhere_iter = options
        .line_break
        .iter()
        .filter(|(_, config)| config.line_break == LineBreak::Anywhere)
        .map(|(range, _)| range)
        .peekable();
    let boundary_iter = text.char_indices().map(|(byte_pos, ch)| {
        // advance any stale word boundary positions
        while let Some(&w) = wb_iter.peek() {
            if w < byte_pos {
                _ = wb_iter.next();
            } else {
                break;
            }
        }
        // advance any stale grapheme boundary positions
        while let Some(&g) = gb_iter.peek() {
            if g < byte_pos {
                _ = gb_iter.next();
            } else {
                break;
            }
        }
        // advance any stale line boundary positions
        while let Some(&l) = lb_iter.peek() {
            if *l < byte_pos {
                _ = lb_iter.next();
            } else {
                break;
            }
        }

        let mut is_word = false;
        if let Some(&w) = wb_iter.peek()
            && w == byte_pos
        {
            is_word = true;
            _ = wb_iter.next();
        }
        let mut is_grapheme_start = false;
        if let Some(&g) = gb_iter.peek()
            && g == byte_pos
        {
            is_grapheme_start = true;
            _ = gb_iter.next();
        }
        let properties = data_sources.properties(ch);

        // For characters requiring a dictionary for deciding word boundaries, apply
        // UAX #29 Rule WB999 in case there's no dictionary (because ICU4X does not); inside a run
        // the host's dictionary segmented, its boundaries decide.
        if let Some(bound) = dictionary.word_at(byte_pos) {
            is_word = bound;
        } else if !is_word
            && is_grapheme_start
            && properties.needs_dictionary_word_break()
            && !has_word_dictionary(properties.script())
        {
            is_word = true;
        }

        let is_icu_line = if let Some(&l) = lb_iter.peek()
            && *l == byte_pos
        {
            _ = lb_iter.next();
            true
        } else {
            false
        };

        // CSS Text 4 § 4.3.1 `break-spaces`: a soft wrap opportunity exists after each preserved
        // space or tab (but never directly before a mandatory break, UAX #14 LB6).
        while break_spaces_iter
            .peek()
            .is_some_and(|range| range.end <= byte_pos)
        {
            _ = break_spaces_iter.next();
        }
        let after_break_space = prev_is_break_space;
        prev_is_break_space = break_spaces_iter
            .peek()
            .is_some_and(|range| range.contains(&byte_pos))
            && matches!(ch, ' ' | '\t' | '\u{3000}');

        while break_anywhere_iter
            .peek()
            .is_some_and(|range| range.end <= byte_pos)
        {
            _ = break_anywhere_iter.next();
        }
        let is_break_anywhere = break_anywhere_iter
            .peek()
            .is_some_and(|range| range.contains(&byte_pos));

        let is_mandatory_linebreak = properties.is_mandatory_linebreak();

        // We never have a soft wrap opportunity before a mandatory break (following UAX #14 LB6),
        // and we never have one right after a mandatory break: the mandatory break is handled
        // separately.
        let is_soft_wrap_opportunity = if is_mandatory_linebreak || prev_is_mandatory_linebreak {
            false
        } else {
            let mut opportunity = if is_break_anywhere {
                // `line-break: anywhere`: an opportunity around every grapheme.
                prev_char.is_some() && is_grapheme_start
            } else {
                is_icu_line || after_break_space
            };
            // Consumers can override soft wrap opportunities, except around a mandatory
            // break.
            if let (Some(prev), Some(lb_override)) = (prev_char, options.line_break_override) {
                let forced = lb_override(LineBreakContext {
                    before_before: prev_prev_char,
                    before: prev,
                    after: ch,
                });
                if let Some(forced) = forced {
                    opportunity = forced;
                }
            }
            opportunity
        };

        prev_prev_char = prev_char;
        prev_char = Some(ch);
        prev_is_mandatory_linebreak = is_mandatory_linebreak;

        (
            is_soft_wrap_opportunity,
            is_word,
            is_grapheme_start,
            ch,
            properties,
        )
    });

    let mut needs_bidi_resolution = false;

    analysis.info.reserve(text.len());
    for (is_soft_wrap_opportunity, is_word, is_grapheme_start, ch, properties) in boundary_iter {
        needs_bidi_resolution |= push_char_info(
            &mut analysis.info,
            ch,
            properties,
            is_grapheme_start,
            is_word,
            is_soft_wrap_opportunity,
        );
    }

    analyzer.line_boundary_positions = line_boundary_positions;

    resolve_bidi_if_needed(analyzer, text, options, &data_sources, needs_bidi_resolution, analysis);
}

const fn ascii_base_info(b: u8) -> CharInfo {
    let script = if b.is_ascii_alphabetic() {
        Script::Latin
    } else {
        Script::Common
    };
    let is_control = b < 0x20 || b == 0x7F;
    let is_emoji = b.is_ascii_digit() || b == b'#' || b == b'*';
    CharInfo::new(
        script,
        false,
        false,
        is_control,
        is_emoji,
        !is_control,
        false,
        false,
        false,
        false,
        is_emoji,
        false,
        false,
        false,
    )
}

const ASCII_BASE_INFO: [CharInfo; 128] = {
    let mut table = [ascii_base_info(0); 128];
    let mut i: u8 = 0;
    while i < 128 {
        table[i as usize] = ascii_base_info(i);
        i += 1;
    }
    table
};

const WB_OTHER: u8 = 0;
const WB_CR: u8 = 1;
const WB_LF: u8 = 2;
const WB_SPACE: u8 = 3;
const WB_ALETTER: u8 = 4;
const WB_NUMERIC: u8 = 5;
const WB_EXTEND_NUM_LET: u8 = 6;
const WB_MID_LETTER: u8 = 7;
const WB_MID_NUM: u8 = 8;
const WB_MID_NUM_LET_Q: u8 = 9;

const fn ascii_wb_class(b: u8) -> u8 {
    match b {
        b'\r' => WB_CR,
        b'\n' => WB_LF,
        b' ' => WB_SPACE,
        b'A'..=b'Z' | b'a'..=b'z' => WB_ALETTER,
        b'0'..=b'9' => WB_NUMERIC,
        b'_' => WB_EXTEND_NUM_LET,
        b':' => WB_MID_LETTER,
        b',' | b';' => WB_MID_NUM,
        b'.' | b'\'' => WB_MID_NUM_LET_Q,
        _ => WB_OTHER,
    }
}

const ASCII_WB: [u8; 128] = {
    let mut table = [WB_OTHER; 128];
    let mut i: u8 = 0;
    while i < 128 {
        table[i as usize] = ascii_wb_class(i);
        i += 1;
    }
    table
};

#[inline(always)]
fn ascii_is_word_boundary(pp: u8, p: u8, c: u8, n: u8) -> bool {
    if p == WB_CR && c == WB_LF {
        return false;
    }
    if p == WB_CR || p == WB_LF || c == WB_CR || c == WB_LF {
        return true;
    }
    if p == WB_SPACE && c == WB_SPACE {
        return false;
    }
    let p_alnum = p == WB_ALETTER || p == WB_NUMERIC;
    let c_alnum = c == WB_ALETTER || c == WB_NUMERIC;
    if p_alnum && c_alnum {
        return false;
    }
    if (p_alnum || p == WB_EXTEND_NUM_LET) && c == WB_EXTEND_NUM_LET {
        return false;
    }
    if p == WB_EXTEND_NUM_LET && c_alnum {
        return false;
    }
    if p == WB_ALETTER && (c == WB_MID_LETTER || c == WB_MID_NUM_LET_Q) && n == WB_ALETTER {
        return false;
    }
    if pp == WB_ALETTER && (p == WB_MID_LETTER || p == WB_MID_NUM_LET_Q) && c == WB_ALETTER {
        return false;
    }
    if p == WB_NUMERIC && (c == WB_MID_NUM || c == WB_MID_NUM_LET_Q) && n == WB_NUMERIC {
        return false;
    }
    if pp == WB_NUMERIC && (p == WB_MID_NUM || p == WB_MID_NUM_LET_Q) && c == WB_NUMERIC {
        return false;
    }
    true
}

/// Byte-exact ASCII fast path matching UAX #14 + `line_break_override` (such as
/// `CHROMIUM_LINE_BREAK_OVERRIDE`) + UAX #29 grapheme and word boundaries bit-for-bit without
/// invoking ICU4X segmenters or allocating (Rune: vendor/parley_engine.patch).
fn analyze_ascii_fast(
    analyzer: &mut Analyzer,
    text: &str,
    options: &AnalysisOptions<'_>,
    analysis: &mut Analysis,
) -> bool {
    // Only enter the fast path for the known stateless `CHROMIUM_LINE_BREAK_OVERRIDE` so a custom
    // (potentially stateful) `line_break_override` callback is never invoked twice via fallback.
    let Some(lb_override) = options.line_break_override else {
        return false;
    };
    if !core::ptr::addr_eq(
        core::ptr::from_ref(lb_override),
        core::ptr::from_ref(crate::break_overrides::CHROMIUM_LINE_BREAK_OVERRIDE),
    ) {
        return false;
    }
    if !options.break_spaces.iter().all(Range::is_empty) {
        return false;
    }
    if !options.line_break.iter().all(|(r, c)| {
        r.is_empty()
            || (c.line_break != LineBreak::Anywhere && c.word_break == WordBreak::Normal)
    }) {
        return false;
    }
    let bytes = text.as_bytes();
    if !bytes
        .iter()
        .all(|&b| (0x20..=0x7E).contains(&b) || b == b'\n' || b == b'\r')
    {
        return false;
    }

    let len = bytes.len();
    analysis.info.reserve(len);
    let mut prev_prev_ch: Option<char> = None;
    let mut prev_ch: Option<char> = None;
    let mut prev_prev_wb = WB_OTHER;
    let mut prev_wb = WB_OTHER;
    let mut prev_cr = false;
    let mut prev_mandatory = false;

    for (i, &b) in bytes.iter().enumerate() {
        let ch = char::from(b);
        let cur_wb = ASCII_WB[usize::from(b)];
        let cur_mandatory = b == b'\n' || b == b'\r';
        let is_grapheme_start = !(prev_cr && b == b'\n');
        let is_word = if i == 0 {
            true
        } else {
            let next_wb = if i + 1 < len {
                ASCII_WB[usize::from(bytes[i + 1])]
            } else {
                WB_OTHER
            };
            ascii_is_word_boundary(prev_prev_wb, prev_wb, cur_wb, next_wb)
        };
        let is_soft_wrap = if cur_mandatory || prev_mandatory {
            false
        } else if let Some(prev) = prev_ch {
            let forced = lb_override(LineBreakContext {
                before_before: prev_prev_ch,
                before: prev,
                after: ch,
            });
            match forced {
                Some(v) => v,
                // UAX #14 LB7 (`× SP`): spaces never begin a soft wrap opportunity.
                None if b == b' ' => false,
                None => {
                    analysis.clear();
                    return false;
                }
            }
        } else {
            false
        };
        let mut info = ASCII_BASE_INFO[usize::from(b)];
        info.flags |= (u16::from(is_grapheme_start) << CharInfo::GRAPHEME_START_SHIFT)
            | (u16::from(is_word) << CharInfo::WORD_BOUNDARY_SHIFT)
            | (u16::from(is_soft_wrap) << CharInfo::SOFT_WRAP_OPPORTUNITY_SHIFT);
        analysis.info.push(info);
        prev_prev_ch = prev_ch;
        prev_ch = Some(ch);
        prev_prev_wb = prev_wb;
        prev_wb = cur_wb;
        prev_cr = b == b'\r';
        prev_mandatory = cur_mandatory;
    }

    if !crate::is_byte_order_ltr() && options.base_direction == BaseDirection::Rtl {
        let data_sources = AnalysisDataSources::new();
        resolve_bidi_if_needed(analyzer, text, options, &data_sources, false, analysis);
    }
    true
}

#[inline(always)]
fn push_char_info(
    out: &mut Vec<CharInfo>,
    ch: char,
    properties: Properties,
    is_grapheme_start: bool,
    is_word: bool,
    is_soft_wrap_opportunity: bool,
) -> bool {
    let script = properties.script();
    let grapheme_cluster_break = properties.grapheme_cluster_break();
    let bidi_class = properties.bidi_class();
    let general_category = properties.general_category();
    let is_emoji_or_pictograph = properties.is_emoji_or_pictograph();
    let is_variation_selector = properties.is_variation_selector();
    let is_region_indicator = properties.is_region_indicator();

    let force_normalize = {
        // "Extend" break chars should be normalized first, with two exceptions
        if matches!(grapheme_cluster_break, GraphemeClusterBreak::Extend)
            && ch as u32 != 0x200C // Is not a Zero Width Non-Joiner
            && !is_variation_selector
        {
            true
        } else {
            // All spacing mark break chars should be normalized first.
            matches!(grapheme_cluster_break, GraphemeClusterBreak::SpacingMark)
        }
    };

    out.push(CharInfo::new(
        script,
        is_variation_selector,
        is_region_indicator,
        general_category == GeneralCategory::Control,
        is_emoji_or_pictograph,
        contributes_to_shaping(general_category, script),
        force_normalize,
        is_grapheme_start,
        is_word,
        is_soft_wrap_opportunity,
        properties.is_emoji(),
        properties.is_emoji_presentation(),
        properties.is_emoji_modifier(),
        properties.is_emoji_modifier_base(),
    ));

    bidi::needs_bidi_resolution(bidi_class)
}

#[inline]
fn resolve_bidi_if_needed(
    analyzer: &mut Analyzer,
    text: &str,
    options: &AnalysisOptions<'_>,
    data_sources: &AnalysisDataSources,
    needs_bidi_resolution: bool,
    analysis: &mut Analysis,
) {
    if !crate::is_byte_order_ltr()
        && (needs_bidi_resolution || options.base_direction == BaseDirection::Rtl)
    {
        analyzer.bidi.resolve(
            text.chars().map(|ch| {
                let bidi_class = data_sources.properties(ch).bidi_class();
                // TODO: maybe extend Properties to u64 to fit BidiMirroringGlyph
                let bracket = data_sources.brackets().get(ch);
                (ch, (bidi_class, bracket))
            }),
            options.base_direction,
        );
        core::mem::swap(&mut analysis.levels, &mut analyzer.bidi.levels);
        analysis.paragraph_level = analyzer.bidi.base_level();
    }
}

/// Fast-path analysis for non-wrapping single-line display layouts (Rune:
/// vendor/parley_engine.patch). Leaves `is_word_boundary` and `is_soft_wrap_opportunity` false
/// while matching full `analyze_text` on every shaping property, grapheme start, and bidi level.
fn analyze_no_wrap(
    analyzer: &mut Analyzer,
    text: &str,
    options: &AnalysisOptions<'_>,
    analysis: &mut Analysis,
) {
    let data_sources = AnalysisDataSources::new();
    let mut needs_bidi_resolution = false;
    analysis.info.reserve(text.len());
    if text.is_ascii() {
        let mut prev_cr = false;
        for &b in text.as_bytes() {
            // UAX #29 GB3: in ASCII (0x00..=0x7F), only LF immediately after CR joins a cluster.
            let is_grapheme_start = !(prev_cr && b == b'\n');
            prev_cr = b == b'\r';
            let mut info = ASCII_BASE_INFO[usize::from(b)];
            info.flags |= u16::from(is_grapheme_start) << CharInfo::GRAPHEME_START_SHIFT;
            analysis.info.push(info);
        }
    } else {
        let mut gb_iter = data_sources
            .grapheme_segmenter()
            .segment_str(text)
            .peekable();
        for (byte_pos, ch) in text.char_indices() {
            while gb_iter.peek().is_some_and(|&g| g < byte_pos) {
                _ = gb_iter.next();
            }
            let is_grapheme_start = if gb_iter.peek().is_some_and(|&g| g == byte_pos) {
                _ = gb_iter.next();
                true
            } else {
                false
            };
            let properties = data_sources.properties(ch);
            needs_bidi_resolution |=
                push_char_info(&mut analysis.info, ch, properties, is_grapheme_start, false, false);
        }
    }
    resolve_bidi_if_needed(analyzer, text, options, &data_sources, needs_bidi_resolution, analysis);
}

/// All characters contribute to shaping except:
/// - Control characters
/// - Format characters, unless they use the "Inherited" script
#[inline(always)]
pub(crate) fn contributes_to_shaping(general_category: GeneralCategory, script: Script) -> bool {
    if matches!(
        general_category,
        GeneralCategory::Control
            | GeneralCategory::LineSeparator
            | GeneralCategory::ParagraphSeparator
    ) {
        return false;
    }

    !(general_category == GeneralCategory::Format && script != Script::Inherited)
}

/// Whether ICU4X has a word-segmentation dictionary for this script.
///
/// If it does not, we need to apply UAX #29 Rule WB999 manually, because ICU4X does not.
///
/// This is approximate, because ICU4X actually decides based on a table of code point ranges: e.g.,
/// some Han characters do not get a dictionary check. That's only a problem if there's a run of
/// repeated such characters, which is probably not too likely to be a problem in practice.
///
/// If ICU4X does implement WB999 in the future, we can stop doing it manually (and this method can
/// be removed).
#[inline(always)]
fn has_word_dictionary(script: Script) -> bool {
    cfg!(feature = "complex-scripts")
        && matches!(
            script,
            Script::Han
                | Script::Hiragana
                | Script::Thai
                | Script::Lao
                | Script::Khmer
                | Script::Myanmar
        )
}

#[cfg(test)]
mod test {
    use alloc::vec::Vec;
    use icu_segmenter::WordSegmenter;
    use icu_segmenter::options::WordBreakInvariantOptions;

    /// For some characters, determining word boundaries requires a dictionary lookup.
    ///
    /// Without dictionaries, ICU4X reports such runs as being a single word. But note
    /// UAX #29 Rule WB999 says that, without a dictionary, there should be word boundaries.
    ///
    /// We do that patchup ourselves. Once this test starts failing, it's likely ICU4X now follows
    /// that rule, and we can drop the patchup (the code calling [`super::has_word_dictionary`]).
    /// Once that's the case, [`parley_data::Properties::needs_dictionary_word_break`] can also be
    /// dropped.
    #[test]
    fn icu4x_word_segmentation_patchup_required() {
        let segmenter =
            WordSegmenter::new_for_non_complex_scripts(WordBreakInvariantOptions::default());
        let breaks: Vec<_> = segmenter.segment_str("中文文本测试").collect();
        assert_eq!(breaks, &[0, 18]);
    }

    #[test]
    fn ascii_base_info_matches_unicode_properties_for_all_ascii_bytes() {
        let data_sources = super::AnalysisDataSources::new();
        for b in 0_u8..=127_u8 {
            let ch = char::from(b);
            let props = data_sources.properties(ch);
            let mut expected = Vec::new();
            let needs_bidi =
                super::push_char_info(&mut expected, ch, props, false, false, false);
            assert!(!needs_bidi, "ASCII byte {b:#04x} must not trigger bidi");
            assert_eq!(
                super::ASCII_BASE_INFO[usize::from(b)],
                expected[0],
                "ASCII_BASE_INFO mismatch at byte {b:#04x} ({ch:?})"
            );
        }
    }

    #[test]
    fn ascii_fast_analysis_matches_full_icu_bit_for_bit() {
        use crate::break_overrides::CHROMIUM_LINE_BREAK_OVERRIDE;
        use crate::{Analysis, AnalysisOptions, Analyzer, BaseDirection};

        let samples: &[&str] = &[
            "Hello, world!",
            "The quick brown fox jumps over the lazy dog 0123456789.",
            "Subtract -5 from X, or wrap AAAA-2222 and foo-123-bar.",
            "https://example.com/path/to/resource?foo=1&bar=2#anchor",
            "don't can't it's 'quoted' \"double\" 1,234.56 1'000 a:b:c a::b 1.a",
            "foo_bar_123 __init__ a/b c\\d (a)[b]{c}<d> !?.,;:+=-*/@#$%^&|~`",
            "line one\nline two\r\nline three\rline four\r\n\r\n  leading   spaces  ",
            "a\tb\tc\t123\t-5",
            "123 / 456 - 789",
            "--- --- --1 a--b ?\" ?' -$",
        ];

        let mut all_pairs = alloc::string::String::with_capacity(95 * 95 * 2);
        for a in 0x20_u8..=0x7E_u8 {
            for b in 0x20_u8..=0x7E_u8 {
                all_pairs.push(char::from(a));
                all_pairs.push(char::from(b));
            }
        }

        let mut fast_analyzer = Analyzer::new();
        let mut icu_analyzer = Analyzer::new();
        let mut fast = Analysis::new();
        let mut icu = Analysis::new();

        for base_direction in [BaseDirection::Auto, BaseDirection::Ltr, BaseDirection::Rtl] {
            let options = AnalysisOptions {
                base_direction,
                line_break_override: Some(CHROMIUM_LINE_BREAK_OVERRIDE),
                ..AnalysisOptions::default()
            };
            for sample in samples
                .iter()
                .copied()
                .chain(core::iter::once(all_pairs.as_str()))
            {
                fast.clear();
                icu.clear();
                if !sample.contains('\t') {
                    assert!(
                        super::analyze_ascii_fast(&mut fast_analyzer, sample, &options, &mut fast),
                        "expected ASCII fast path for sample len={}",
                        sample.len()
                    );
                } else {
                    fast_analyzer.analyze(sample, &options, &mut fast);
                }
                super::analyze_text_icu(&mut icu_analyzer, sample, &options, &mut icu);
                assert_eq!(
                    fast.paragraph_level(),
                    icu.paragraph_level(),
                    "paragraph_level mismatch for {base_direction:?} on len={}",
                    sample.len()
                );
                assert_eq!(
                    fast.bidi_levels(),
                    icu.bidi_levels(),
                    "bidi_levels mismatch for {base_direction:?} on len={}",
                    sample.len()
                );
                assert_eq!(
                    fast.char_info(),
                    icu.char_info(),
                    "char_info mismatch for {base_direction:?} on len={}",
                    sample.len()
                );
            }
        }
    }

    #[test]
    fn custom_stateful_line_break_override_is_invoked_exactly_once_per_pair() {
        use core::sync::atomic::{AtomicUsize, Ordering};

        use crate::break_overrides::LineBreakContext;
        use crate::{Analysis, AnalysisOptions, Analyzer};

        let calls = AtomicUsize::new(0);
        let cb = |cx: LineBreakContext| -> Option<bool> {
            calls.fetch_add(1, Ordering::Relaxed);
            (cx.before == '/').then_some(true)
        };
        let mut analyzer = Analyzer::new();
        let mut analysis = Analysis::new();
        let text = "alpha/beta gamma";
        let options = AnalysisOptions {
            line_break_override: Some(&cb),
            ..AnalysisOptions::default()
        };
        analyzer.analyze(text, &options, &mut analysis);
        assert_eq!(
            calls.load(Ordering::Relaxed),
            text.len() - 1,
            "custom override must run exactly once per adjacent pair (never replayed via fallback)"
        );
    }
}
