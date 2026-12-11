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
}

pub(crate) fn text_dir_of(base: parley::BaseDirection) -> TextDir {
    match base { parley::BaseDirection::Ltr => TextDir::Fixed(Flow::Ltr), parley::BaseDirection::Rtl => TextDir::Fixed(Flow::Rtl), parley::BaseDirection::Auto => TextDir::Auto }
}

fn keep_cache(cache: bool) -> Keep { if cache { Keep::Cached } else { Keep::Secret } }

impl<'a> TextInput<'a> {
    pub(crate) fn plain(content: &'a str, spans: &'a [Span], style: TextStyle) -> Self {
        Self { content, spans, blocks: &[], code_block: CodeBlockLayout::DEFAULT, pills: &[], span_boxes: &[], inline_boxes: &[], line_widgets: &[], no_wrap_ranges: &[], span_styles: &[], element_features: &[], mono_tab_columns: DEFAULT_MONO_TAB_COLUMNS, line_height_mode: LineHeightMode::Relative, text_indent: 0.0, hanging_indent: HangingIndent::None, line_layouts: &[], style, shape_key: None, wrap_anywhere: false, pretty: false, total_fit: false, redacted: false, masked_display: false, by_line: false, by_paragraph: false, dir: TextDir::Auto }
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
        Self { content, spans, pills, span_boxes, inline_boxes, no_wrap_ranges, span_styles, shape_key: None, pretty: false, dir: if spec.is_byte_order() { TextDir::ByteOrder } else { text_dir_of(spec.base()) }, ..*spec }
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
    pub(crate) fn base(&self) -> parley::BaseDirection {
        match self.dir {
            TextDir::Fixed(flow) => flow.base(),
            TextDir::ByteOrder => parley::BaseDirection::Ltr,
            TextDir::Auto => parley::BaseDirection::Auto,
            TextDir::Plaintext(flow) => match Direction::of(self.content) {
                Some(Direction::Rtl) => parley::BaseDirection::Rtl,
                Some(_) => parley::BaseDirection::Ltr,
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
            TextDir::Auto => Some(if Direction::of(self.content) == Some(Direction::Rtl) { Flow::Rtl } else { Flow::Ltr }),
            TextDir::Plaintext(_) => None,
        }
    }

    /// [`shape_key`] of this text in its direction.
    #[allow(dead_code)]
    pub(crate) fn fresh_shape_key(&self, scale: f32) -> u64 {
        self.fresh_shape_key_with_proof(SpanProof::UNCERTIFIED, scale)
    }

    /// Like [`Self::fresh_shape_key`], honoring a proven [`SpanProof`] for `self.spans`.
    pub(crate) fn fresh_shape_key_with_proof(&self, proof: SpanProof, scale: f32) -> u64 {
        let key = super::hash::shape_key_with_proof(self.content, self.spans, proof, self.style, scale, self.wrap_anywhere, self.pills);
        let key = crate::mix_span_boxes(key, self.span_boxes);
        let key = crate::mix_inline_boxes(key, self.inline_boxes);
        let key = crate::mix_line_widgets(key, self.line_widgets);
        let key = crate::mix_no_wrap_ranges(key, self.no_wrap_ranges);
        let key = crate::mix_span_styles(key, self.span_styles);
        let key = crate::mix_element_features(key, self.element_features);
        let key = crate::mix_mono_tab_columns(key, self.mono_tab_columns);
        let key = crate::mix_line_height_mode(key, self.line_height_mode);
        crate::byte_ordered(crate::directed(key, self.base()), self.is_byte_order())
    }
}

/// How [`TextSystem::layout_rich_with`] lays out a paragraph. The default is
/// [`layout_rich`](TextSystem::layout_rich): start-aligned, breaking only between words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RichLayoutOptions {
    align: Alignment,
    wrap_anywhere: bool,
    direction: parley::BaseDirection,
    byte_order: bool,
    mono_tab_columns: NonZeroU8,
    line_height_mode: LineHeightMode,
}

impl Default for RichLayoutOptions {
    fn default() -> Self {
        RichLayoutOptions {
            align: Alignment::Start,
            wrap_anywhere: false,
            direction: parley::BaseDirection::Auto,
            byte_order: false,
            mono_tab_columns: DEFAULT_MONO_TAB_COLUMNS,
            line_height_mode: LineHeightMode::Relative,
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
            crate::Direction::Ltr => parley::BaseDirection::Ltr,
            crate::Direction::Rtl => parley::BaseDirection::Rtl,
            crate::Direction::Auto => parley::BaseDirection::Auto,
        };
        self
    }

    /// [`Self::direction`] of a resolved flow.
    #[doc(hidden)]
    pub fn flow(mut self, flow: Option<crate::Flow>) -> Self {
        self.direction = flow.map_or(parley::BaseDirection::Auto, crate::Flow::base);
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
    pub(crate) const fn line_height_mode_value(self) -> LineHeightMode {
        self.line_height_mode
    }

    fn text_dir(self) -> TextDir {
        if self.byte_order { TextDir::ByteOrder } else { text_dir_of(self.direction) }
    }

    #[inline]
    pub(crate) fn alignment(self) -> Alignment { self.align }
    #[inline]
    pub(crate) fn is_wrap_anywhere(self) -> bool { self.wrap_anywhere }
    #[inline]
    pub(crate) fn mono_tab_columns_value(self) -> NonZeroU8 { self.mono_tab_columns }
    #[inline]
    pub(crate) fn text_dir_value(self) -> TextDir { self.text_dir() }
}

impl TextSystem {
    /// A layout in device pixels, wrapped at `max_width` device px when given.
    pub fn layout_rich(
        &mut self,
        text: &str,
        spans: &[Span],
        style: TextStyle,
        scale: f32,
        max_width: Option<f32>,
    ) -> Rc<Layout<Ink>> {
        self.layout_input(&TextInput::plain(text, spans, style), scale, max_width, Alignment::Start, Keep::Cached)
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
    ) -> Rc<Layout<Ink>> {
        self.layout_input(&TextInput::plain(text, spans, style), scale, max_width, align, Keep::Cached)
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
    ) -> Rc<Layout<Ink>> {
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
    ) -> Rc<Layout<Ink>> {
        self.layout_input(
            &TextInput {
                span_styles,
                mono_tab_columns: options.mono_tab_columns,
                line_height_mode: options.line_height_mode,
                wrap_anywhere: options.wrap_anywhere,
                dir: options.text_dir(),
                ..TextInput::plain(text, spans, style)
            },
            scale,
            max_width,
            options.align,
            Keep::Cached,
        )
    }

    /// CSS min-content and max-content widths of `text` (with `spans`) in `style` at scale 1.0,
    /// shaped once into an uncached `Keep::Owned` layout and broken at `Some(0.0)` and `None` so
    /// zero throwaway layouts enter `self.layouts`.
    pub(crate) fn content_widths(&mut self, text: &str, spans: &[Span], style: TextStyle) -> (f32, f32) {
        self.content_widths_with(text, spans, style, RichLayoutOptions::default())
    }

    /// Like [`Self::content_widths`], applying [`RichLayoutOptions`].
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
            && options.text_dir() != TextDir::Fixed(Flow::Rtl)
        {
            let wrap = if options.wrap_anywhere { PlainWrap::Anywhere } else { PlainWrap::Word };
            if let (Some(min_m), Some(max_m)) = (
                self.try_measure_custom(
                    text, style, TextWidth::MinContent, wrap, options.align,
                    options.line_height_mode, true, options.mono_tab_columns, 1.0,
                ),
                self.try_measure_custom(
                    text, style, TextWidth::MaxContent, wrap, options.align,
                    options.line_height_mode, true, options.mono_tab_columns, 1.0,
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
            ..TextInput::plain(text, spans, style)
        };
        let mut l = self.layout_input(&input, 1.0, Some(0.0), options.align, Keep::Owned);
        let min = l.width();
        let layout = Rc::make_mut(&mut l);
        layout.break_all_lines(None);
        layout.align(options.align, parley::AlignmentOptions::default());
        let max = layout.width();
        self.layout_ids.forget(&l);
        (min, max)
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
    ) -> Rc<Layout<Ink>> {
        self.layout_input(&TextInput { inline_boxes, mono_tab_columns: options.mono_tab_columns, line_height_mode: options.line_height_mode, wrap_anywhere: options.wrap_anywhere, dir: options.text_dir(), ..TextInput::plain(text, spans, style) }, scale, max_width, options.align, Keep::Cached)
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
    ) -> Rc<Layout<Ink>> {
        self.layout_input(&TextInput { blocks, pills, ..TextInput::plain(text, spans, style) }, scale, max_width, align, Keep::Cached)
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
    ) -> Rc<Layout<Ink>> {
        self.layout_input(&TextInput { blocks, pills, wrap_anywhere, ..TextInput::plain(text, spans, style) }, scale, max_width, align, keep_cache(cache))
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
    ) -> Rc<Layout<Ink>> {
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
    ) -> Rc<Layout<Ink>> {
        self.layout_input(&TextInput { shape_key: None, ..*spec }, scale, max_width, align, Keep::Owned)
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
    ) -> Rc<Layout<Ink>> {
        let keep = if spec.redacted { Keep::Secret } else { Keep::Owned };
        let no_wrap = max_width.is_none() && !cfg!(all(target_arch = "wasm32", target_os = "unknown"));
        self.layout_input_mode(&TextInput { shape_key: None, ..*spec }, scale, max_width, align, keep, no_wrap, false, false)
    }

    /// [`Self::layout_blocks_inner`] of a cut of `spec`'s content, in its direction.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn layout_cut(
        &mut self,
        spec: &TextInput<'_>,
        text: &str,
        spans: &[Span],
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        cache: bool,
    ) -> Rc<Layout<Ink>> {
        self.layout_input(&TextInput::cut(spec, text, spans, &[], &[], &[], &[], &[]), scale, max_width, align, keep_cache(cache))
    }

    /// [`Self::layout_cut`] carrying kept [`InlineBoxRun`]s across truncation or line clamping.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn layout_cut_inline(
        &mut self,
        spec: &TextInput<'_>,
        text: &str,
        spans: &[Span],
        inline_boxes: &[InlineBoxRun],
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        cache: bool,
    ) -> Rc<Layout<Ink>> {
        self.layout_input(&TextInput::cut(spec, text, spans, &[], &[], inline_boxes, &[], &[]), scale, max_width, align, keep_cache(cache))
    }

    /// Live text, reusing the shaping context without inserting into the shared layout cache,
    /// carrying kept [`InlineBoxRun`]s across truncation or line clamping.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn layout_cut_live_inline(
        &mut self,
        spec: &TextInput<'_>,
        text: &str,
        spans: &[Span],
        inline_boxes: &[InlineBoxRun],
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
    ) -> Rc<Layout<Ink>> {
        self.layout_input(&TextInput::cut(spec, text, spans, &[], &[], inline_boxes, &[], &[]), scale, max_width, align, Keep::Owned)
    }

    /// [`Self::layout_cut`] carrying kept [`PillChip`]s, [`SpanBoxRun`]s, [`InlineBoxRun`]s
    /// and no-wrap ranges across truncation or line clamping.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn layout_cut_rich(
        &mut self,
        spec: &TextInput<'_>,
        text: &str,
        spans: &[Span],
        pills: &[PillChip],
        span_boxes: &[SpanBoxRun],
        inline_boxes: &[InlineBoxRun],
        no_wrap_ranges: &[(u32, u32)],
        span_styles: &[SpanStyle],
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        cache: bool,
    ) -> Rc<Layout<Ink>> {
        self.layout_input(&TextInput::cut(spec, text, spans, pills, span_boxes, inline_boxes, no_wrap_ranges, span_styles), scale, max_width, align, keep_cache(cache))
    }

    /// Live text, reusing the shaping context without inserting into the shared layout cache,
    /// carrying kept [`PillChip`]s, [`SpanBoxRun`]s, [`InlineBoxRun`]s and no-wrap ranges across
    /// truncation or line clamping.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn layout_cut_live_rich(
        &mut self,
        spec: &TextInput<'_>,
        text: &str,
        spans: &[Span],
        pills: &[PillChip],
        span_boxes: &[SpanBoxRun],
        inline_boxes: &[InlineBoxRun],
        no_wrap_ranges: &[(u32, u32)],
        span_styles: &[SpanStyle],
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
    ) -> Rc<Layout<Ink>> {
        self.layout_input(&TextInput::cut(spec, text, spans, pills, span_boxes, inline_boxes, no_wrap_ranges, span_styles), scale, max_width, align, Keep::Owned)
    }
}

/// Tab stops in monospace text: a tab shapes as a space and widens to the next
/// `tab_columns`-column stop (default 4). Returns the UTF-8 byte index of each tab in monospace
/// text (mono spans, or all of it in a mono style) paired with the columns it fills to reach the
/// next stop. Columns count from the start of the line or of the monospace run, whichever is
/// later.
pub(crate) fn mono_tab_stops(
    text: &str,
    spans: &[Span],
    mono_style: bool,
    tab_columns: NonZeroU8,
) -> Vec<(usize, u32)> {
    mono_tab_stops_with_styles(text, spans, &[], mono_style, tab_columns)
}

/// Like [`mono_tab_stops`], also honoring per-range [`SpanStyle::family`] overrides
/// (`SpanFamily::Mono` / `SpanFamily::SystemMono` enabling monospace tab stops and non-mono
/// overrides disabling them within their range).
pub(crate) fn mono_tab_stops_with_styles(
    text: &str,
    spans: &[Span],
    span_styles: &[SpanStyle],
    mono_style: bool,
    tab_columns: NonZeroU8,
) -> Vec<(usize, u32)> {
    let stop = u32::from(tab_columns.get());
    let mut out = Vec::new();
    let scan_run = |out: &mut Vec<(usize, u32)>, start: usize, run: &str| {
        let mut column = 0u32;
        if run.is_ascii() {
            for (i, ch) in run.char_indices() {
                match ch {
                    '\n' => column = 0,
                    '\t' => {
                        let fill = stop - column % stop;
                        out.push((start + i, fill));
                        column += fill;
                    }
                    _ => column += 1,
                }
            }
        } else {
            for (i, grapheme) in unicode_segmentation::UnicodeSegmentation::grapheme_indices(run, true) {
                match grapheme {
                    "\n" | "\r\n" => column = 0,
                    "\t" => {
                        let fill = stop - column % stop;
                        out.push((start + i, fill));
                        column += fill;
                    }
                    _ => column += super::mono_cells::tab_grapheme_columns(grapheme),
                }
            }
        }
    };
    let len = text.len();
    let has_non_mono_override = span_styles
        .iter()
        .any(|s| s.start() < s.end() && s.span_family().is_some_and(|f| !f.is_mono()));
    if mono_style && !has_non_mono_override {
        scan_run(&mut out, 0, text);
        return out;
    }
    let regions: Vec<(usize, usize)> = if has_non_mono_override {
        let mut entries: Vec<(std::ops::Range<usize>, bool)> = Vec::new();
        if mono_style {
            entries.push((0..len, true));
        }
        for s in spans {
            if s.mono && s.start < s.end {
                entries.push(((s.start as usize).min(len)..(s.end as usize).min(len), true));
            }
        }
        for s in span_styles {
            if let Some(fam) = s.span_family()
                && s.start() < s.end()
            {
                entries.push(((s.start() as usize).min(len)..(s.end() as usize).min(len), fam.is_mono()));
            }
        }
        let map = super::span_map::SpanMap::new(entries);
        let mut merged: Vec<(usize, usize)> = Vec::new();
        map.for_each_in(0..len, |r, is_mono| {
            if is_mono == Some(true) {
                match merged.last_mut() {
                    Some((_, end)) if *end == r.start => *end = r.end,
                    _ => merged.push((r.start, r.end)),
                }
            }
        });
        merged
    } else {
        let mut merged: Vec<(usize, usize)> = spans
            .iter()
            .filter(|s| s.mono && s.start < s.end)
            .map(|s| ((s.start as usize).min(len), (s.end as usize).min(len)))
            .chain(
                span_styles
                    .iter()
                    .filter(|s| s.start() < s.end() && s.span_family().is_some_and(SpanFamily::is_mono))
                    .map(|s| ((s.start() as usize).min(len), (s.end() as usize).min(len))),
            )
            .filter(|&(a, b)| a < b)
            .collect();
        merged.sort_unstable();
        merged.dedup_by(|next, prev| {
            let joined = next.0 <= prev.1;
            if joined {
                prev.1 = prev.1.max(next.1);
            }
            joined
        });
        merged
    };
    for (start, end) in regions {
        let Some(run) = text.get(start..end) else { continue };
        scan_run(&mut out, start, run);
    }
    out
}

impl TextSystem {
    pub(crate) fn mono_tab_widening(
        &mut self,
        tabs: &[(usize, u32)],
        spans: &[Span],
        style: TextStyle,
        scale: f32,
    ) -> Vec<(std::ops::Range<usize>, f32)> {
        self.mono_tab_widening_with_styles(tabs, spans, &[], style, scale)
    }

    pub(crate) fn mono_tab_widening_with_styles(
        &mut self,
        tabs: &[(usize, u32)],
        spans: &[Span],
        span_styles: &[SpanStyle],
        style: TextStyle,
        scale: f32,
    ) -> Vec<(std::ops::Range<usize>, f32)> {
        let mono_style = matches!(style.family, Family::Mono | Family::SystemMono);
        let default_family = if mono_style { style.family } else { Family::Mono };
        let style_families = if span_styles.iter().any(|s| s.span_family().is_some_and(SpanFamily::is_mono)) {
            super::span_map::SpanMap::new(span_styles.iter().filter_map(|s| {
                let fam = match s.span_family()? {
                    SpanFamily::Mono => Family::Mono,
                    SpanFamily::SystemMono => Family::SystemMono,
                    SpanFamily::Sans | SpanFamily::Named(_) => return None,
                };
                Some((s.start() as usize..s.end() as usize, fam))
            }))
        } else {
            super::span_map::SpanMap::empty()
        };
        let sizes = super::span_map::SpanMap::new(spans.iter().filter_map(|s| s.size.map(|v| (s.start as usize..s.end as usize, v))));
        let weights = super::span_map::SpanMap::new(spans.iter().filter_map(|s| s.weight.map(|v| (s.start as usize..s.end as usize, v))));
        let italics = super::span_map::SpanMap::new(spans.iter().filter_map(|s| s.italic.then_some((s.start as usize..s.end as usize, ()))));
        let mut last_probe: Option<((Family, u32, u32, bool), f32)> = None;
        let mut widen: Vec<(std::ops::Range<usize>, f32)> = Vec::with_capacity(tabs.len());
        for &(at, columns) in tabs {
            if columns <= 1 {
                continue;
            }
            let fam = style_families.get(at).unwrap_or(default_family);
            let sz = sizes.get(at).unwrap_or(style.size);
            let wt = weights.get(at).unwrap_or(style.weight);
            let it = style.italic || italics.get(at).is_some();
            let probe_key = (fam, sz.to_bits(), wt.to_bits(), it);
            let col_pt = match last_probe {
                Some((k, v)) if k == probe_key => v,
                _ => {
                    let probe = TextStyle { family: fam, size: sz, weight: wt, italic: it, ..style };
                    let shaped = self.shaped;
                    let l = self.layout_rich(" ", &[], probe, scale, None);
                    self.shaped = shaped;
                    let adv = parley::Cluster::from_byte_index(&l, 0).map_or(0.0, |c| c.advance() / scale);
                    last_probe = Some((probe_key, adv));
                    adv
                }
            };
            if col_pt <= 0.0 {
                continue;
            }
            let add = (columns - 1) as f32 * col_pt;
            match widen.last_mut() {
                Some((r, last_add)) if r.end == at && (*last_add - add).abs() < 1e-4 => r.end = at + 1,
                _ => widen.push((at..at + 1, add)),
            }
        }
        widen
    }
}

/// Replaces every ASCII tab with an ASCII space in a single pass starting at `first_tab`,
/// bulk-copying clean UTF-8 spans into one exact-capacity `String`.
pub(super) fn replace_tabs_with_spaces(text: &str, first_tab: usize) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..first_tab]);
    let mut i = first_tab;
    while i < bytes.len() {
        if bytes[i] == b'\t' {
            out.push(' ');
            i += 1;
        } else {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i] != b'\t' {
                i += 1;
            }
            out.push_str(&text[start..i]);
        }
    }
    out
}

#[cfg(test)]
#[path = "rich_tests.rs"]
mod tests;
