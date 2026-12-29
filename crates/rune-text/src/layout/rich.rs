//! The entry points that lay out rich text: [`TextSystem::layout_rich`] and its aligned,
//! option, block-indented and per-spec variants, all over `layout_blocks_inner`; and the tab
//! stops monospace text widens to.
use std::num::NonZeroU8;

use crate::*;

pub use rune_text_types::{TextBoxEdge, TextBoxOver, TextBoxTrim, TextBoxUnder, TextWrap, WordBreak};
pub use rune_text_types::spec::DEFAULT_MONO_TAB_COLUMNS;
pub(crate) use rune_text_types::spec::text_dir_of;

#[doc(hidden)]
pub type TextInput<'a> = rune_text_types::TextInput<'a, rune_image::pixels::Pixels>;

fn keep_cache(cache: bool) -> Keep {
    if cache { Keep::Cached } else { Keep::Secret }
}

/// How [`TextSystem::layout_rich_with`] lays out a paragraph. The default is
/// [`layout_rich`](TextSystem::layout_rich): start-aligned, breaking only between words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RichLayoutOptions {
    align: Alignment,
    wrap_anywhere: bool,
    wrap_trailing_spaces: bool,
    direction: crate::BaseDirection,
    byte_order: bool,
    mono_tab_columns: NonZeroU8,
    line_height_mode: LineHeightMode,
    word_break: WordBreak,
    text_box_trim: TextBoxTrim,
    text_box_edge: TextBoxEdge,
    word_spacing_bits: u32,
    font_width_bits: u32,
    font_synthesis: FontSynthesis,
    language: Option<Language>,
}

impl Default for RichLayoutOptions {
    fn default() -> Self {
        RichLayoutOptions {
            align: Alignment::Start,
            wrap_anywhere: false,
            wrap_trailing_spaces: false,
            direction: crate::BaseDirection::Auto,
            byte_order: false,
            mono_tab_columns: DEFAULT_MONO_TAB_COLUMNS,
            line_height_mode: LineHeightMode::Relative,
            word_break: WordBreak::Normal,
            text_box_trim: TextBoxTrim::None,
            text_box_edge: TextBoxEdge::TEXT,
            word_spacing_bits: 0,
            font_width_bits: FontWidth::NORMAL.ratio().to_bits(),
            font_synthesis: FontSynthesis::ALL,
            language: None,
        }
    }
}

impl RichLayoutOptions {
    pub fn new() -> Self {
        Self::default()
    }

    /// Aligns each line within the wrap width, as [`layout_aligned`](TextSystem::layout_aligned) does.
    pub fn align(mut self, align: Alignment) -> Self {
        self.align = align;
        self
    }

    /// Breaks inside a word that has no break opportunity and is wider than the wrap width
    /// (a long URL, hash or token) instead of letting it run past the line, as
    /// `El::wrap_anywhere` does. Words that fit still break at spaces.
    pub fn wrap_anywhere(mut self) -> Self {
        self.wrap_anywhere = true;
        self
    }

    /// Wraps overflowing trailing spaces, tabs, and ideographic spaces onto the next line instead
    /// of letting them hang past the wrap width, matching CSS `white-space: break-spaces` and
    /// `El::wrap_trailing_spaces`. Off by default.
    pub fn wrap_trailing_spaces(mut self) -> Self {
        self.wrap_trailing_spaces = true;
        self
    }

    /// The paragraph's direction (its bidi base level), as a text element inside
    /// `El::dir` lays out in: `Rtl` aligns `Start` to the right edge and gives
    /// neutral characters at its ends the right-to-left side, `Auto` takes the first strong
    /// character's. Left to right by default.
    pub fn direction(mut self, direction: crate::Direction) -> Self {
        self.direction = match direction {
            crate::Direction::Ltr => crate::BaseDirection::Ltr,
            crate::Direction::Rtl => crate::BaseDirection::Rtl,
            crate::Direction::Auto => crate::BaseDirection::Auto,
        };
        self
    }

    /// [`Self::direction`] of a resolved flow.
    #[doc(hidden)]
    pub fn flow(mut self, flow: Option<crate::Flow>) -> Self {
        self.direction = flow.map_or(crate::BaseDirection::Auto, crate::Flow::base);
        self
    }

    /// Lays out text strictly left-to-right in logical byte order, bypassing UAX #9
    /// bidirectional reordering and ignoring RTL scripts and explicit bidi controls such as
    /// U+202E. Off by default.
    pub fn byte_order(mut self, enabled: bool) -> Self {
        self.byte_order = enabled;
        self
    }

    /// Sets the width of each monospace tab stop in space columns, matching CSS `tab-size`
    /// (default [`DEFAULT_MONO_TAB_COLUMNS`], `4`). Applies to `Family::Mono`,
    /// `Family::SystemMono`, and inline `Span::mono` runs while keeping raw `\t` bytes intact in
    /// the source string for byte offsets, selection, highlights, and copy.
    pub fn mono_tab_columns(mut self, columns: NonZeroU8) -> Self {
        self.mono_tab_columns = columns;
        self
    }

    /// Sets how Parley resolves line height and vertical run alignment for this paragraph
    /// (default [`LineHeightMode::Relative`]).
    pub fn line_height_mode(mut self, mode: LineHeightMode) -> Self {
        self.line_height_mode = mode;
        self
    }

    #[inline]
    pub(crate) const fn line_height_mode_value(self) -> LineHeightMode { self.line_height_mode }

    /// Sets the word-breaking mode for this paragraph (default [`WordBreak::Normal`]).
    pub fn word_break(mut self, mode: WordBreak) -> Self {
        self.word_break = mode;
        self
    }

    #[inline]
    pub(crate) const fn word_break_value(self) -> WordBreak { self.word_break }

    /// Sets which block edges of this paragraph to trim (default [`TextBoxTrim::None`]).
    pub fn text_box_trim(mut self, trim: TextBoxTrim) -> Self {
        self.text_box_trim = trim;
        self
    }

    /// Sets the over and under font-metric edges used when [`Self::text_box_trim`] is active.
    pub fn text_box_edge(mut self, over: TextBoxOver, under: TextBoxUnder) -> Self {
        self.text_box_edge = TextBoxEdge::new(over, under);
        self
    }

    #[inline]
    pub(crate) const fn text_box_trim_value(self) -> TextBoxTrim { self.text_box_trim }

    #[inline]
    pub(crate) const fn text_box_edge_value(self) -> TextBoxEdge { self.text_box_edge }

    /// Sets extra word spacing in logical points added to each word separator (default `0.0`),
    /// matching CSS `word-spacing`. Non-finite values are treated as `0.0`.
    pub fn word_spacing(mut self, points: f32) -> Self {
        let v = if points.is_finite() && points != 0.0 { points } else { 0.0 };
        self.word_spacing_bits = v.to_bits();
        self
    }

    /// Sets the requested font width for face matching and the variable `wdth` axis (default
    /// [`FontWidth::NORMAL`]). Non-finite or non-positive widths reset to [`FontWidth::NORMAL`].
    pub fn font_width(mut self, width: FontWidth) -> Self {
        self.font_width_bits = width.sanitized().ratio().to_bits();
        self
    }

    /// Controls whether faux bold (`weight`) and faux oblique (`style`) are synthesized when a
    /// family has no matching face (default both `true`).
    pub const fn font_synthesis(mut self, weight: bool, style: bool) -> Self {
        self.font_synthesis = FontSynthesis::new(weight, style);
        self
    }

    #[doc(hidden)]
    pub const fn with_font_synthesis(mut self, synthesis: FontSynthesis) -> Self {
        self.font_synthesis = synthesis;
        self
    }

    #[inline]
    pub(crate) const fn word_spacing_value(self) -> f32 { f32::from_bits(self.word_spacing_bits) }

    #[inline]
    pub(crate) const fn font_width_value(self) -> FontWidth {
        FontWidth::from_ratio(f32::from_bits(self.font_width_bits))
    }

    #[inline]
    pub(crate) const fn font_synthesis_value(self) -> FontSynthesis { self.font_synthesis }

    #[inline]
    pub(crate) const fn has_default_font_extras(self) -> bool {
        self.word_spacing_bits == 0
            && self.font_width_bits == FontWidth::NORMAL.ratio().to_bits()
            && self.font_synthesis.is_all()
    }

    /// Overrides the content language (BCP 47 tag, e.g. `"ja"`, `"zh-Hant"`, `"fr"`).
    /// Empty or whitespace-only tags clear it; malformed tags are ignored.
    pub fn language(mut self, tag: impl AsRef<str>) -> Self {
        let t = tag.as_ref().trim();
        if t.is_empty() { self.language = None; } else if let Ok(l) = Language::parse(t) { self.language = Some(l); }
        self
    }

    #[doc(hidden)]
    pub const fn with_language(mut self, language: Option<Language>) -> Self { self.language = language; self }

    #[inline]
    pub(crate) const fn language_value(self) -> Option<Language> { self.language }

    fn text_dir(self) -> TextDir {
        if self.byte_order {
            TextDir::ByteOrder
        } else {
            text_dir_of(self.direction)
        }
    }

    #[inline]
    pub(crate) fn alignment(self) -> Alignment {
        self.align
    }
    #[inline]
    pub(crate) fn is_wrap_anywhere(self) -> bool {
        self.wrap_anywhere
    }
    #[inline]
    pub(crate) fn is_wrap_trailing_spaces(self) -> bool {
        self.wrap_trailing_spaces
    }
    #[inline]
    pub(crate) fn mono_tab_columns_value(self) -> NonZeroU8 {
        self.mono_tab_columns
    }
    #[inline]
    pub(crate) fn text_dir_value(self) -> TextDir {
        self.text_dir()
    }
}

use super::cache::PlainHitL0;

impl TextSystem {
    /// A layout in device pixels, wrapped at `max_width` device px when given.
    pub fn layout_rich(
        &mut self,
        text: &str,
        spans: &[Span],
        style: TextStyle,
        scale: f32,
        max_width: Option<f32>,
    ) -> Rc<BrokenParagraph> {
        self.layout_rich_inner(text, spans, style, scale, max_width)
    }

    #[inline(never)]
    fn layout_rich_inner(
        &mut self,
        text: &str,
        spans: &[Span],
        style: TextStyle,
        scale: f32,
        max_width: Option<f32>,
    ) -> Rc<BrokenParagraph> {
        if spans.is_empty() {
            self.follow_global_epochs();
            let (raw_sk, shape_key, key) = if text.len() <= 64 {
                if let Some(hit) = self.last_plain_hit.as_deref()
                    && hit.matches(text, style, scale, max_width, self.font_state.family_features_hash)
                {
                    (hit.raw_sk, hit.shape_key, hit.layout_key)
                } else {
                    let (raw_sk, shape_key, key) = super::hash::plain_layout_keys(
                        text,
                        style,
                        scale,
                        max_width,
                        self.font_state.family_features_hash,
                    );
                    if let Some(slot) = self.last_plain_hit.as_deref_mut() {
                        slot.update(
                            text,
                            style,
                            scale,
                            max_width,
                            self.font_state.family_features_hash,
                            raw_sk,
                            shape_key,
                            key,
                        );
                    } else {
                        self.last_plain_hit = Some(Box::new(PlainHitL0::from_keys(
                            text,
                            style,
                            scale,
                            max_width,
                            self.font_state.family_features_hash,
                            raw_sk,
                            shape_key,
                            key,
                        )));
                    }
                    (raw_sk, shape_key, key)
                }
            } else {
                super::hash::plain_layout_keys(
                    text,
                    style,
                    scale,
                    max_width,
                    self.font_state.family_features_hash,
                )
            };
            if let Some(l) = self.layouts.get_hit_rc(key, self.generation) {
                self.layouts.remove_culled_shape(shape_key);
                if self.shape_index.evict_debt() > 0 {
                    self.shape_index.entry(shape_key).or_insert(key);
                }
                return l;
            }
            let input = TextInput {
                shape_key: Some(raw_sk),
                ..TextInput::plain(text, spans, style)
            };
            return self.layout_input(&input, scale, max_width, Alignment::Start, Keep::Cached);
        }
        self.layout_input(
            &TextInput::plain(text, spans, style),
            scale,
            max_width,
            Alignment::Start,
            Keep::Cached,
        )
    }

    /// [`layout_rich`](Self::layout_rich) with each line aligned within `max_width`, so wrapped
    /// centred or end-aligned text lines up per line rather than as one left-aligned block.
    pub fn layout_aligned(
        &mut self,
        text: &str,
        spans: &[Span],
        style: TextStyle,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
    ) -> Rc<BrokenParagraph> {
        self.layout_input(
            &TextInput::plain(text, spans, style),
            scale,
            max_width,
            align,
            Keep::Cached,
        )
    }

    /// [`layout_rich`](Self::layout_rich) with [`RichLayoutOptions`]: line alignment, and
    /// wrapping inside a word wider than `max_width`.
    pub fn layout_rich_with(
        &mut self,
        text: &str,
        spans: &[Span],
        style: TextStyle,
        scale: f32,
        max_width: Option<f32>,
        options: RichLayoutOptions,
    ) -> Rc<BrokenParagraph> {
        self.layout_inline_with(text, spans, &[], style, scale, max_width, options)
    }

    /// [`layout_rich_with`](Self::layout_rich_with) with per-range [`SpanStyle`] font family
    /// and OpenType feature overrides.
    #[allow(clippy::too_many_arguments)]
    pub fn layout_rich_styled(
        &mut self,
        text: &str,
        spans: &[Span],
        span_styles: &[SpanStyle],
        style: TextStyle,
        scale: f32,
        max_width: Option<f32>,
        options: RichLayoutOptions,
    ) -> Rc<BrokenParagraph> {
        self.layout_rich_styled_no_wrap(text, spans, span_styles, &[], style, scale, max_width, options)
    }

    /// [`layout_rich_styled`](Self::layout_rich_styled) with normalized `no_wrap_ranges` kept
    /// whole across soft line breaks.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn layout_rich_styled_no_wrap(
        &mut self,
        text: &str,
        spans: &[Span],
        span_styles: &[SpanStyle],
        no_wrap_ranges: &[(u32, u32)],
        style: TextStyle,
        scale: f32,
        max_width: Option<f32>,
        options: RichLayoutOptions,
    ) -> Rc<BrokenParagraph> {
        self.layout_input(
            &TextInput {
                no_wrap_ranges,
                span_styles,
                mono_tab_columns: options.mono_tab_columns,
                line_height_mode: options.line_height_mode,
                word_break: options.word_break,
                text_box_trim: options.text_box_trim,
                text_box_edge: options.text_box_edge, word_spacing: options.word_spacing_value(), font_width: options.font_width_value(), font_synthesis: options.font_synthesis,
                wrap_anywhere: options.wrap_anywhere,
                wrap_trailing_spaces: options.wrap_trailing_spaces,
                dir: options.text_dir(),
                language: options.language,
                ..TextInput::plain(text, spans, style)
            },
            scale,
            max_width,
            options.align,
            Keep::Cached,
        )
    }

    /// CSS min-content and max-content widths of `text` (with `spans`) in `style` at scale 1.0,
    /// reusing the measured pair without inserting throwaway widths into the display cache.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn content_widths(
        &mut self,
        text: &str,
        spans: &[Span],
        style: TextStyle,
    ) -> (f32, f32) {
        self.content_widths_with(text, spans, style, RichLayoutOptions::default())
    }

    /// Like [`Self::content_widths`], applying [`RichLayoutOptions`].
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn content_widths_with(
        &mut self,
        text: &str,
        spans: &[Span],
        style: TextStyle,
        options: RichLayoutOptions,
    ) -> (f32, f32) {
        self.content_widths_styled(text, spans, &[], style, options)
    }

    /// Like [`Self::content_widths_with`], applying per-range [`SpanStyle`] overrides.
    pub(crate) fn content_widths_styled(
        &mut self,
        text: &str,
        spans: &[Span],
        span_styles: &[SpanStyle],
        style: TextStyle,
        options: RichLayoutOptions,
    ) -> (f32, f32) {
        if self.has_measurer()
            && spans.is_empty()
            && span_styles.is_empty()
            && options.language.is_none()
            && options.word_break == WordBreak::Normal
            && !options.wrap_trailing_spaces
            && options.text_box_trim == TextBoxTrim::None
            && options.has_default_font_extras()
            && options.text_dir() != TextDir::Fixed(Flow::Rtl)
        {
            let wrap = if options.wrap_anywhere {
                PlainWrap::Anywhere
            } else {
                PlainWrap::Word
            };
            if let (Some(min_m), Some(max_m)) = (
                self.try_measure_custom(
                    text,
                    style,
                    TextWidth::MinContent,
                    wrap,
                    options.align,
                    options.line_height_mode,
                    true,
                    options.mono_tab_columns,
                    1.0,
                ),
                self.try_measure_custom(
                    text,
                    style,
                    TextWidth::MaxContent,
                    wrap,
                    options.align,
                    options.line_height_mode,
                    true,
                    options.mono_tab_columns,
                    1.0,
                ),
            ) {
                return (min_m.width(), max_m.width());
            }
        }
        let input = TextInput {
            span_styles,
            mono_tab_columns: options.mono_tab_columns,
            line_height_mode: options.line_height_mode,
            word_break: options.word_break,
            text_box_trim: options.text_box_trim,
            text_box_edge: options.text_box_edge, word_spacing: options.word_spacing_value(), font_width: options.font_width_value(), font_synthesis: options.font_synthesis,
            wrap_anywhere: options.wrap_anywhere,
            wrap_trailing_spaces: options.wrap_trailing_spaces,
            dir: options.text_dir(),
            language: options.language,
            ..TextInput::plain(text, spans, style)
        };
        // Match the display cache's font invalidation before consulting the
        // intrinsic cache. A fallback registered during shaping can clear it.
        self.sync_external_fonts();
        self.follow_lazy_pua_registration();
        self.follow_on_demand();
        let shape = super::hash::mix_family_features_hash(
            input.fresh_shape_key(1.0),
            self.font_state.family_features_hash,
        );
        let key =
            super::hash::break_key(shape, None, options.align, None, 0.0, HangingIndent::None);
        if let Some(widths) = self.layouts.intrinsic_widths(key) {
            return widths;
        }
        let l = self.layout_input_mode(
            &input,
            1.0,
            None,
            options.align,
            Keep::Owned,
            false,
            false,
            true,
        );
        let max = l.width();
        let min = (!options.wrap_trailing_spaces)
            .then(|| super::shape::min_content::scan_min_content_width(&l.shaped, options.wrap_anywhere))
            .flatten()
            .map_or_else(
                || {
                    let params = crate::engine::BreakParams {
                        max_width: Some(0.0),
                        alignment: options.align,
                        alignment_options: crate::AlignmentOptions::default(),
                        wrap_anywhere: options.wrap_anywhere,
                        wrap_trailing_spaces: options.wrap_trailing_spaces,
                        ..crate::engine::BreakParams::default()
                    };
                    self.engine_scratch
                        .break_paragraph(std::sync::Arc::clone(&l.shaped), &params)
                        .width()
                },
                super::shape::min_content::MinTop2::max,
            );
        let widths = (min, max);
        self.layouts.remember_intrinsic(key, widths, l, text.len());
        widths
    }

    /// [`layout_rich_with`](Self::layout_rich_with) reserving in-flow [`InlineBoxRun`] slots.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn layout_inline_with(
        &mut self,
        text: &str,
        spans: &[Span],
        inline_boxes: &[InlineBoxRun],
        style: TextStyle,
        scale: f32,
        max_width: Option<f32>,
        options: RichLayoutOptions,
    ) -> Rc<BrokenParagraph> {
        self.layout_input(
            &TextInput {
                inline_boxes,
                mono_tab_columns: options.mono_tab_columns,
                line_height_mode: options.line_height_mode,
                word_break: options.word_break,
                text_box_trim: options.text_box_trim,
                text_box_edge: options.text_box_edge, word_spacing: options.word_spacing_value(), font_width: options.font_width_value(), font_synthesis: options.font_synthesis,
                wrap_anywhere: options.wrap_anywhere,
                wrap_trailing_spaces: options.wrap_trailing_spaces,
                dir: options.text_dir(),
                language: options.language,
                ..TextInput::plain(text, spans, style)
            },
            scale,
            max_width,
            options.align,
            Keep::Cached,
        )
    }

    /// [`layout_aligned`](Self::layout_aligned) with per-paragraph [`Block`](crate::Block)
    /// indentation applied during line breaking, and room around each pill's label for its
    /// chip. A pill never wraps inside; one that starts a line starts its chip at the line's start.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn layout_blocks(
        &mut self,
        text: &str,
        spans: &[Span],
        blocks: &[crate::Block],
        pills: &[PillChip],
        style: TextStyle,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
    ) -> Rc<BrokenParagraph> {
        self.layout_input(
            &TextInput {
                blocks,
                pills,
                ..TextInput::plain(text, spans, style)
            },
            scale,
            max_width,
            align,
            Keep::Cached,
        )
    }

    /// [`layout_blocks`](Self::layout_blocks) with overflow-wrap, and out of the shared cache
    /// when `cache` is false.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn layout_blocks_inner(
        &mut self,
        text: &str,
        spans: &[Span],
        blocks: &[crate::Block],
        pills: &[PillChip],
        style: TextStyle,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        wrap_anywhere: bool,
        cache: bool,
    ) -> Rc<BrokenParagraph> {
        self.layout_input(
            &TextInput {
                blocks,
                pills,
                wrap_anywhere,
                ..TextInput::plain(text, spans, style)
            },
            scale,
            max_width,
            align,
            keep_cache(cache),
        )
    }

    /// Secure display runs must not enter the shared layout cache or leave character
    /// scratch in the reusable shaping context. Layouts contain glyphs and byte ranges,
    /// not source strings; only the mounted node owns a secure run's layout.
    #[doc(hidden)]
    pub fn layout_for_spec(
        &mut self,
        spec: &TextInput<'_>,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
    ) -> Rc<BrokenParagraph> {
        self.layout_input(spec, scale, max_width, align, keep_cache(!spec.redacted))
    }

    /// Like [`Self::layout_for_spec`], keeping the layout only on the caller so live text
    /// ticks never retain entries in the commit cache.
    #[doc(hidden)]
    pub fn layout_live_spec(
        &mut self,
        spec: &TextInput<'_>,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
    ) -> Rc<BrokenParagraph> {
        let keep = if spec.redacted { Keep::Secret } else { Keep::Owned };
        self.layout_input(
            &TextInput {
                shape_key: None,
                ..*spec
            },
            scale,
            max_width,
            align,
            keep,
        )
    }

    /// Shapes an ephemeral terminal grid row owned by `GridRow::laid`: skips shared `layouts`,
    /// `shapes`, and `layout_ids` insertion, and bypasses ICU line/word/dictionary segmentation
    /// when `max_width` is `None`.
    #[doc(hidden)]
    pub fn layout_grid_spec(
        &mut self,
        spec: &TextInput<'_>,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
    ) -> Rc<BrokenParagraph> {
        let no_wrap =
            max_width.is_none() && !cfg!(all(target_arch = "wasm32", target_os = "unknown"));
        let unkeyed = TextInput {
            shape_key: None,
            ..*spec
        };
        if spec.redacted {
            return self.layout_input_mode(
                &unkeyed,
                scale,
                max_width,
                align,
                Keep::Secret,
                no_wrap,
                false,
                false,
            );
        }
        self.follow_global_epochs();
        let (has_indented_blocks, fit, pretty) = Self::layout_mode_flags(&unkeyed, max_width, align);
        let (_, key) = self.compute_layout_keys(
            &unkeyed,
            scale,
            max_width,
            align,
            has_indented_blocks,
            fit,
            pretty,
        );
        if let Some(l) = self.grid_layouts.get(key) {
            return l;
        }
        let l = self.layout_input_mode(
            &unkeyed,
            scale,
            max_width,
            align,
            Keep::Owned,
            no_wrap,
            false,
            false,
        );
        let min_cost = self.layouts.take_owned_cap(&l);
        self.grid_layouts.insert(key, spec.content.len(), min_cost, l.clone());
        l
    }
}

mod cut;
mod tabs;
mod widths;
pub(super) use tabs::replace_tabs_with_spaces;
pub(crate) use tabs::{mono_tab_stops, mono_tab_stops_with_styles};
pub(crate) use widths::{
    PaddedCodeParams, eval_padded_ascii_code, scan_padded_code_inner, scan_printable_ascii_mask,
};

#[cfg(test)]
#[path = "rich_tests.rs"]
mod tests;
