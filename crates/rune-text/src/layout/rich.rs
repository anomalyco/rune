//! The entry points that lay out rich text: [`TextSystem::layout_rich`] and its aligned,
//! option, block-indented and per-spec variants, all over `layout_blocks_inner`; and the tab
//! stops monospace text widens to.
use std::num::NonZeroU8;

use crate::*;

/// Default monospace tab stop interval in space columns (`4`), matching CSS `tab-size: 4`.
pub const DEFAULT_MONO_TAB_COLUMNS: NonZeroU8 = NonZeroU8::new(4).unwrap();

/// Borrowed read-only layout inputs for laying out a text element or paragraph stack.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct TextInput<'a> {
    pub content: &'a str,
    pub spans: &'a [Span],
    pub blocks: &'a [Block],
    pub code_block: CodeBlockLayout,
    pub pills: &'a [PillChip],
    pub span_boxes: &'a [SpanBoxRun],
    pub inline_boxes: &'a [InlineBoxRun],
    pub line_widgets: &'a [LineWidgetRun],
    pub no_wrap_ranges: &'a [(u32, u32)],
    pub span_styles: &'a [SpanStyle],
    pub element_features: &'a [([u8; 4], u16)],
    pub mono_tab_columns: NonZeroU8,
    pub line_height_mode: LineHeightMode,
    pub text_indent: f32,
    pub hanging_indent: HangingIndent,
    pub line_layouts: &'a [LineLayout],
    pub style: TextStyle,
    pub shape_key: Option<u64>,
    pub wrap_anywhere: bool,
    pub pretty: bool,
    /// Break and space justified lines total-fit (see `justify`), when the text is aligned
    /// [`Alignment::Justify`] and can be.
    pub total_fit: bool,
    pub redacted: bool,
    /// Explicit Rune-internal proof that `content` was synthesized by Rune's bullet-mask
    /// generator (never raw secret plaintext). Only set by Rune's own masking paths.
    pub masked_display: bool,
    pub by_line: bool,
    pub by_paragraph: bool,
    pub dir: TextDir,
    pub language: Option<Language>,
}

pub(crate) fn text_dir_of(base: crate::BaseDirection) -> TextDir {
    match base {
        crate::BaseDirection::Ltr => TextDir::Fixed(Flow::Ltr),
        crate::BaseDirection::Rtl => TextDir::Fixed(Flow::Rtl),
        crate::BaseDirection::Auto => TextDir::Auto,
    }
}

fn keep_cache(cache: bool) -> Keep {
    if cache { Keep::Cached } else { Keep::Secret }
}

impl<'a> TextInput<'a> {
    #[doc(hidden)]
    pub fn plain(content: &'a str, spans: &'a [Span], style: TextStyle) -> Self {
        Self {
            content,
            spans,
            blocks: &[],
            code_block: CodeBlockLayout::DEFAULT,
            pills: &[],
            span_boxes: &[],
            inline_boxes: &[],
            line_widgets: &[],
            no_wrap_ranges: &[],
            span_styles: &[],
            element_features: &[],
            mono_tab_columns: DEFAULT_MONO_TAB_COLUMNS,
            line_height_mode: LineHeightMode::Relative,
            text_indent: 0.0,
            hanging_indent: HangingIndent::None,
            line_layouts: &[],
            style,
            shape_key: None,
            wrap_anywhere: false,
            pretty: false,
            total_fit: false,
            redacted: false,
            masked_display: false,
            by_line: false,
            by_paragraph: false,
            dir: TextDir::Auto,
            language: None,
        }
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn cut(
        spec: &TextInput<'a>,
        content: &'a str,
        spans: &'a [Span],
        pills: &'a [PillChip],
        span_boxes: &'a [SpanBoxRun],
        inline_boxes: &'a [InlineBoxRun],
        no_wrap_ranges: &'a [(u32, u32)],
        span_styles: &'a [SpanStyle],
    ) -> Self {
        Self {
            content,
            spans,
            pills,
            span_boxes,
            inline_boxes,
            no_wrap_ranges,
            span_styles,
            shape_key: None,
            pretty: false,
            dir: if spec.is_byte_order() {
                TextDir::ByteOrder
            } else {
                text_dir_of(spec.base())
            },
            ..*spec
        }
    }
}

impl TextInput<'_> {
    /// The flow a by-paragraph text's paragraphs with no strong character start from: the
    /// element's, left to right when nothing sets one.
    pub(crate) fn plaintext_flow(&self) -> Flow {
        match self.dir {
            TextDir::Plaintext(flow) => flow.unwrap_or_default(),
            _ => Flow::Ltr,
        }
    }

    /// Whether UAX #9 bidi reordering is bypassed so every run lays out in strict logical
    /// left-to-right byte order.
    #[inline]
    pub(crate) fn is_byte_order(&self) -> bool {
        self.dir == TextDir::ByteOrder
    }

    /// The paragraph direction it lays out in as one layout.
    pub(crate) fn base(&self) -> crate::BaseDirection {
        match self.dir {
            TextDir::Fixed(flow) => flow.base(),
            TextDir::ByteOrder => crate::BaseDirection::Ltr,
            TextDir::Auto => crate::BaseDirection::Auto,
            TextDir::Plaintext(flow) => match Direction::of(self.content) {
                Some(Direction::Rtl) => crate::BaseDirection::Rtl,
                Some(_) => crate::BaseDirection::Ltr,
                None => flow.unwrap_or_default().base(),
            },
        }
    }

    /// The direction every paragraph of a by-paragraph layout takes, or None when each takes
    /// its own (`El::dir_by_paragraph`).
    pub(crate) fn paragraphs_flow(&self) -> Option<Flow> {
        match self.dir {
            TextDir::Fixed(flow) => Some(flow),
            TextDir::ByteOrder => Some(Flow::Ltr),
            TextDir::Auto => Some(if Direction::of(self.content) == Some(Direction::Rtl) {
                Flow::Rtl
            } else {
                Flow::Ltr
            }),
            TextDir::Plaintext(_) => None,
        }
    }


    /// [`shape_key`] of this text in its direction.
    pub(crate) fn fresh_shape_key(&self, scale: f32) -> u64 {
        self.fresh_shape_key_with_proof(SpanProof::UNCERTIFIED, scale)
    }

    /// Like [`Self::fresh_shape_key`], honoring a proven [`SpanProof`] for `self.spans`.
    pub(crate) fn fresh_shape_key_with_proof(&self, proof: SpanProof, scale: f32) -> u64 {
        let key = super::hash::shape_key_with_proof(
            self.content,
            self.spans,
            proof,
            self.style,
            scale,
            self.wrap_anywhere,
            self.pills,
        );
        let key = crate::mix_span_boxes(key, self.span_boxes);
        let key = crate::mix_inline_boxes(key, self.inline_boxes);
        let key = crate::mix_line_widgets(key, self.line_widgets);
        let key = crate::mix_no_wrap_ranges(key, self.no_wrap_ranges);
        let key = crate::mix_span_styles(key, self.span_styles);
        let key = crate::mix_element_features(key, self.element_features);
        let key = crate::mix_mono_tab_columns(key, self.mono_tab_columns);
        let key = crate::mix_line_height_mode(key, self.line_height_mode);
        let key = crate::mix_language(key, self.language);
        crate::byte_ordered(crate::directed(key, self.base()), self.is_byte_order())
    }
}

/// How [`TextSystem::layout_rich_with`] lays out a paragraph. The default is
/// [`layout_rich`](TextSystem::layout_rich): start-aligned, breaking only between words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RichLayoutOptions {
    align: Alignment,
    wrap_anywhere: bool,
    direction: crate::BaseDirection,
    byte_order: bool,
    mono_tab_columns: NonZeroU8,
    line_height_mode: LineHeightMode,
    language: Option<Language>,
}

impl Default for RichLayoutOptions {
    fn default() -> Self {
        RichLayoutOptions {
            align: Alignment::Start,
            wrap_anywhere: false,
            direction: crate::BaseDirection::Auto,
            byte_order: false,
            mono_tab_columns: DEFAULT_MONO_TAB_COLUMNS,
            line_height_mode: LineHeightMode::Relative,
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
    #[inline]
    pub fn layout_rich(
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
                    && hit.matches(text, style, scale, max_width, self.family_features_hash)
                {
                    (hit.raw_sk, hit.shape_key, hit.layout_key)
                } else {
                    let (raw_sk, shape_key, key) = super::hash::plain_layout_keys(
                        text,
                        style,
                        scale,
                        max_width,
                        self.family_features_hash,
                    );
                    if let Some(slot) = self.last_plain_hit.as_deref_mut() {
                        slot.update(
                            text,
                            style,
                            scale,
                            max_width,
                            self.family_features_hash,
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
                            self.family_features_hash,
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
                    self.family_features_hash,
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
        self.layout_input(
            &TextInput {
                span_styles,
                mono_tab_columns: options.mono_tab_columns,
                line_height_mode: options.line_height_mode,
                wrap_anywhere: options.wrap_anywhere,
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
            wrap_anywhere: options.wrap_anywhere,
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
            self.family_features_hash,
        );
        let key =
            super::hash::break_key(shape, None, options.align, None, 0.0, HangingIndent::None);
        if let Some(widths) = self.layouts.intrinsic_widths(key) {
            return widths;
        }
        let mut l = self.layout_input_mode(
            &input,
            1.0,
            Some(0.0),
            options.align,
            Keep::Owned,
            false,
            false,
            true,
        );
        let layout = Rc::get_mut(&mut l).expect("owned probe has no other references");
        let min = layout.width();
        let shaped = std::sync::Arc::clone(&layout.shaped);
        let params = crate::engine::BreakParams {
            max_width: None,
            alignment: options.align,
            alignment_options: crate::AlignmentOptions::default(),
            ..crate::engine::BreakParams::default()
        };
        self.engine_scratch.rebreak_into(layout, shaped, &params);
        let widths = (min, layout.width());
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
                wrap_anywhere: options.wrap_anywhere,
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
        self.layout_input(
            &TextInput {
                shape_key: None,
                ..*spec
            },
            scale,
            max_width,
            align,
            Keep::Owned,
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
pub(super) use tabs::replace_tabs_with_spaces;
pub(crate) use tabs::{mono_tab_stops, mono_tab_stops_with_styles};

#[cfg(test)]
#[path = "rich_tests.rs"]
mod tests;
