//! [`TextSpec`]: what a text element shows and how it lays out.
use crate::cold::{Cold, Empty};
use crate::color::Color;
use crate::el::{Align, LinkFn, LinkHoverFn, LinkSecondaryFn};
use crate::text::{Link, Span};
use crate::tok::TextStyle;

mod decorations;
mod ranges;

pub use decorations::{LineFill, TextShadow, TextStroke};
pub(crate) use decorations::{Elide, MAX_TEXT_SHADOW_BLUR, MAX_TEXT_STROKE_WIDTH};
pub(crate) use ranges::{Extract, LinkIds, wipe_links, wipe_string};

/// A text element's record. What most texts set stays inline; what few set (links, rings,
/// pills, copy rules, a run to measure in, live text) waits behind `cold`, allocated on the
/// first write, so building a plain text allocates one small block.
#[derive(Clone)]
pub struct TextSpec {
    pub content: String,
    pub style: TextStyle,
    pub color: Color,
    pub spans: Vec<Span>,
    /// Wrapped lines shown before "…" ends the last (see [`El::max_lines`](crate::El::max_lines)); 0 for all.
    pub(crate) max_lines: usize,
    /// The scale's bits and [`crate::text::shape_key`] at it, once the content is final (see
    /// [`TextSpec::key_shape`]).
    pub(crate) shape: Option<(u32, u64)>,
    /// The authored string once `case` has replaced `content` with the drawn one.
    pub(crate) source: Option<Box<crate::text::CaseSource>>,
    pub(crate) cold: Cold<TextCold>,
    /// Streaming word reveal: words that arrive after mount fade in over this many seconds
    /// (negative: no reveal tracking).
    pub reveal: f32,
    pub align: Align,
    /// `color` came from [`El::color`](crate::El::color); without it the text takes the
    /// window's foreground ([`Cx::foreground`](crate::Cx::foreground)) when the view sets one.
    pub(crate) inked: bool,
    /// Wrap at the element's width (its height follows the text).
    pub wrap: bool,
    /// One line, cut with an ellipsis when wider than the element.
    pub truncate: bool,
    /// Which part `truncate` or `max_lines` cuts (see [`El::elide_middle`](crate::El::elide_middle)).
    pub(crate) elide: Elide,
    /// Fade the overflowing trailing edge rather than replacing text with an ellipsis.
    pub truncate_fade: bool,
    /// Spread wrapped lines to fill the width (see [`El::justify`](crate::El::justify)).
    pub justify: bool,
    /// See [`El::text_case`](crate::El::text_case); applied when the element is laid out.
    pub(crate) case: Option<crate::TextCase>,
    /// See [`El::selectable`](crate::El::selectable).
    pub(crate) selectable: bool,
    pub(crate) redacted: bool,
    pub(crate) wrap_anywhere: bool,
    /// Packed internal booleans (`GREEDY`, `SELECTABLE_CURSOR`), keeping `TextSpec` at 224 bytes
    /// without allocating `TextCold` on plain selectable text.
    pub(crate) flags: TextFlags,
    /// See [`El::exact_lines`](crate::El::exact_lines): the height is its lines' own, unrounded,
    /// unless [`El::rounded_lines`](crate::El::rounded_lines) rounds it to device pixels.
    pub(crate) exact_lines: bool,
    /// See [`El::by_line`](crate::El::by_line): one shaped [`Layout`](crate::text::Layout) per line.
    pub(crate) by_line: bool,
    /// The paragraph direction it lays out in (see [`TextDir`]).
    pub(crate) dir: TextDir,
}

/// Packed internal booleans on [`TextSpec`] (one bit each).
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TextFlags(u8);

impl TextFlags {
    /// See [`El::wrap_greedy`](crate::El::wrap_greedy).
    pub(crate) const GREEDY: u8 = 1 << 0;
    /// [`El::selectable`](crate::El::selectable) gave the element its `Cursor::Text`, which an
    /// [`El::selection_enabled`](crate::El::selection_enabled)`(false)` subtree takes back.
    pub(crate) const SELECTABLE_CURSOR: u8 = 1 << 1;
    /// [`El::link_menu`](crate::El::link_menu)`(false)`: suppress Rune's default Open Link / Copy Link
    /// context menu on inline [`Link`] spans.
    pub(crate) const NO_LINK_MENU: u8 = 1 << 2;
    /// [`El::caret_blink`](crate::El::caret_blink)`(false)`: keep the caret steady instead of blinking.
    pub(crate) const NO_CARET_BLINK: u8 = 1 << 3;
    /// See [`El::justify_total_fit`](crate::El::justify_total_fit).
    pub(crate) const TOTAL_FIT: u8 = 1 << 4;

    #[inline(always)]
    pub(crate) const fn has(self, bit: u8) -> bool { self.0 & bit != 0 }

    #[inline(always)]
    pub(crate) fn set(&mut self, bit: u8, on: bool) {
        if on { self.0 |= bit; } else { self.0 &= !bit; }
    }
}

pub(crate) use rune_text::TextDir;

/// What moves a text's [`TextDir`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextDirEvent {
    /// `El::dir_by_paragraph`.
    ByParagraph,
    /// Flattening resolved the element's direction: `None` when nothing above it sets one.
    Flatten(Option<crate::el::Flow>),
}

/// One step of a text's [`TextDir`]: by-paragraph text keeps its own directions whatever
/// direction the element resolves to.
pub(crate) fn step_text_dir(state: TextDir, event: TextDirEvent) -> TextDir {
    match (state, event) {
        (TextDir::ByteOrder, _) => TextDir::ByteOrder,
        (TextDir::Plaintext(flow), TextDirEvent::ByParagraph) => TextDir::Plaintext(flow),
        (_, TextDirEvent::ByParagraph) => TextDir::Plaintext(None),
        (TextDir::Plaintext(_), TextDirEvent::Flatten(flow)) => TextDir::Plaintext(flow),
        (_, TextDirEvent::Flatten(Some(flow))) => TextDir::Fixed(flow),
        (_, TextDirEvent::Flatten(None)) => TextDir::Auto,
    }
}

/// Authored byte anchor for an `El::inline` box, preserved across `El::live_text` updates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct InlineAnchor {
    pub(crate) at: u32,
    /// True when `at == placeholder.len()` on a non-empty placeholder so trailing chips stay at
    /// the end as live text grows or shrinks.
    pub(crate) trailing: bool,
}

/// Trailing child placed on a text element's last line when it fits, or on a new trailing-aligned
/// line below otherwise (`El::trailing_on_last_line`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TrailingLastLine {
    pub(crate) gap: f32,
    pub(crate) child: u32,
}

/// What few texts set: written through `TextSpec::cold`, which allocates it on the first write.
#[derive(Clone)]
pub(crate) struct TextCold {
    /// Plain live run. Layout is measured from the authored placeholder before latching it.
    pub(crate) live: Option<crate::LiveText>,
    /// App-positioned glyph-less text layer (`rune::positioned_text`), shared via `Arc`.
    pub(crate) positioned: Option<crate::text::PositionedText>,
    pub(crate) links: Vec<Link>,
    pub(crate) on_link: Option<LinkFn>,
    pub(crate) on_link_secondary: Option<LinkSecondaryFn>,
    pub(crate) on_link_hover: Option<LinkHoverFn>,
    /// See [`El::link_cursor`](crate::El::link_cursor).
    pub(crate) link_cursor: Option<crate::el::Cursor>,
    /// Measured as its slice at this byte of the run (see [`El::advance_in`](crate::El::advance_in)).
    pub(crate) advance_in: Option<(crate::text::Run, usize)>,
    /// See [`El::caret`](crate::El::caret): caret colour for [`El::caret_browsing`](crate::El::caret_browsing) selectable text.
    pub(crate) caret: Option<Color>,
    /// See [`El::selection_color`](crate::El::selection_color).
    pub(crate) selection: Color,
    /// See [`El::selection_style`](crate::El::selection_style): it takes over `selection`.
    pub(crate) selection_style: Option<crate::SelectionStyle>,
    /// See [`El::uncopied`](crate::El::uncopied): byte ranges of `content`, sorted.
    pub(crate) uncopied: Vec<(u32, u32)>,
    /// See [`El::copy_breaks`](crate::El::copy_breaks): newlines before and after it.
    pub(crate) copy_breaks: [u8; 2],
    /// See [`El::copy_prefix`](crate::El::copy_prefix).
    pub(crate) copy_prefix: Option<std::rc::Rc<str>>,
    /// Inset border rings `(start, end, color, width)` on rounded span backgrounds.
    pub(crate) rings: Vec<(u32, u32, Color, f32)>,
    /// See [`El::span_radius`](crate::El::span_radius), in points.
    pub(crate) span_radius: f32,
    /// First-line indentation in points (negative for hanging indent); see [`El::text_indent`](crate::El::text_indent).
    pub(crate) text_indent: f32,
    /// Continuation-line hanging indent for wrapped paragraphs; see [`El::hanging_indent`](crate::El::hanging_indent).
    pub(crate) hanging_indent: crate::text::HangingIndent,
    /// Vertical alignment of laid-out text inside a taller content box; see [`El::align_y`](crate::El::align_y).
    pub(crate) align_y: Align,
    /// The `truncate_fade` edge's width in ems (see [`El::truncate_fade_width`](crate::El::truncate_fade_width)).
    pub(crate) fade_em: f32,
    /// Strikethrough byte ranges `(start, end, color)` of `content`.
    pub(crate) strikes: Vec<(u32, u32, Option<Color>)>,
    /// Overline byte ranges `(start, end, color)` of `content`.
    pub(crate) overlines: Vec<(u32, u32, Option<Color>)>,
    /// Padded inline boxes over `content` (`El::span_box`), sorted and non-overlapping.
    pub(crate) span_boxes: Vec<crate::text::SpanBoxRun>,
    /// Unbreakable byte ranges over `content` (`El::no_wrap_range`), sorted and non-overlapping.
    pub(crate) no_wrap_ranges: Vec<(u32, u32)>,
    /// Per-range font family and OpenType feature overrides (`El::span_family`, `El::span_features`).
    pub(crate) span_styles: Vec<crate::text::SpanStyle>,
    /// Whole-element dynamic OpenType features (`El::font_features`) layered on top of `TextStyle::features`.
    pub(crate) font_features: Vec<([u8; 4], u16)>,
    /// In-flow inline element slots over `content` (`El::inline`), keeping room for child elements.
    pub(crate) inline_boxes: Vec<crate::text::InlineBoxRun>,
    /// Authored byte anchors for `inline_boxes`, kept in lockstep so `El::live_text` updates
    /// remap offsets cleanly across length, UTF-8, and `El::text_case` changes.
    pub(crate) inline_anchors: Vec<InlineAnchor>,
    /// Trailing element placed on the last line when it fits, or on a new line below (`El::trailing_on_last_line`).
    pub(crate) trailing_last_line: Option<TrailingLastLine>,
    /// Full-width block widgets reserved below visual lines of a text field (`El::line_widget`).
    pub(crate) line_widgets: Vec<crate::text::LineWidgetRun>,
    /// Paint-only highlight byte ranges of `content`.
    pub(crate) highlights: Vec<crate::text::TextHighlight>,
    /// Display-only full-width line fills and left bars over `content` (see [`El::line_fills`](crate::El::line_fills)).
    pub(crate) line_fills: Vec<LineFill>,
    /// Per-paragraph [`Block`](crate::Block) attributes for `content`.
    pub(crate) blocks: Vec<crate::edit::Block>,
    /// Line indices (`> 0`) created by `Shift+Return` (`<br>`).
    pub(crate) soft_breaks: Vec<u32>,
    /// [`Mark::Pill`](crate::Mark::Pill) chips in `content`, sorted.
    pub(crate) pills: Vec<crate::text::PillChip>,
    /// See [`El::isolate`](crate::El::isolate): byte ranges of `content` still to mark, sorted.
    pub(crate) isolates: Vec<(u32, u32, crate::Direction)>,
    /// See [`El::pill_colors`](crate::El::pill_colors).
    pub(crate) pill_colors: Option<(Color, Option<Color>)>,
    /// Visual palette for rich block and inline decorations; the default's when unset.
    pub(crate) rich_style: Option<crate::edit::RichStyle>,
    /// Glyph outline stroke drawn behind fills (`El::text_stroke`).
    pub(crate) text_stroke: Option<TextStroke>,
    /// Glyph drop shadows drawn behind stroke and fills (`El::text_shadow`).
    pub(crate) text_shadows: Vec<TextShadow>,
    pub(crate) code_block_style: crate::edit::CodeBlockStyle,
    /// Linear gradient clipped to this element's glyphs (`El::text_gradient`).
    pub(crate) text_gradient: Option<Box<crate::Gradient>>,
    pub(crate) secure_revealed: bool,
}

impl Empty for TextCold {
    const EMPTY: &'static Self = &TextCold {
        live: None,
        positioned: None,
        links: Vec::new(),
        on_link: None,
        on_link_secondary: None,
        on_link_hover: None,
        link_cursor: None,
        advance_in: None,
        caret: None,
        selection: crate::el::DEFAULT_SELECTION,
        selection_style: None,
        uncopied: Vec::new(),
        copy_breaks: [1, 1],
        copy_prefix: None,
        rings: Vec::new(),
        span_radius: crate::text::SPAN_RADIUS,
        text_indent: 0.0,
        hanging_indent: crate::text::HangingIndent::None,
        align_y: Align::Start,
        fade_em: crate::el::TRUNCATE_FADE_EM,
        strikes: Vec::new(),
        overlines: Vec::new(),
        span_boxes: Vec::new(),
        no_wrap_ranges: Vec::new(),
        span_styles: Vec::new(),
        font_features: Vec::new(),
        inline_boxes: Vec::new(),
        inline_anchors: Vec::new(),
        trailing_last_line: None,
        line_widgets: Vec::new(),
        highlights: Vec::new(),
        line_fills: Vec::new(),
        blocks: Vec::new(),
        soft_breaks: Vec::new(),
        pills: Vec::new(),
        isolates: Vec::new(),
        pill_colors: None,
        rich_style: None,
        text_stroke: None,
        text_shadows: Vec::new(),
        code_block_style: crate::edit::CodeBlockStyle::DEFAULT,
        text_gradient: None,
        secure_revealed: false,
    };
}

impl TextCold {
    /// The hash of the boxes, inline slots, line widgets, unbreakable ranges, per-range styles
    /// and font features laid over this text, mixed into `key`: the one field table both the
    /// shaping key and the measure hash read, so a new decoration can't key one and not the
    /// other.
    pub(crate) fn shape_decorations(&self, key: u64) -> u64 {
        let key = crate::text::mix_span_boxes(key, &self.span_boxes);
        let key = crate::text::mix_inline_boxes(key, &self.inline_boxes);
        let key = crate::text::mix_line_widgets(key, &self.line_widgets);
        let key = crate::text::mix_no_wrap_ranges(key, &self.no_wrap_ranges);
        let key = crate::text::mix_span_styles(key, &self.span_styles);
        crate::text::mix_element_features(key, &self.font_features)
    }

    /// One hash of every field that changes this text's laid-out lines without changing its
    /// words: its decorations, its indents, the run it measures in, its trailing slot, its
    /// paragraph blocks and the code block layout spent around them. The measure hash reads
    /// this, and the shaping key reads the decoration fields through
    /// [`Self::shape_decorations`] (its key is taken before indents can change).
    pub(crate) fn layout_hash(&self) -> u64 {
        let mut key = self.shape_decorations(0);
        key ^= if self.text_indent == 0.0 { 0 } else { u64::from(self.text_indent.to_bits()).wrapping_mul(0x517c_c1b7_2722_0a95) };
        key ^= match self.hanging_indent.hash_bits() {
            (0, 0) => 0,
            (tag, bits) => (u64::from(bits) | (u64::from(tag) << 32)).wrapping_mul(0x9e37_79b9_7f4a_7c15),
        };
        key ^= self.advance_in.as_ref().map_or(0, |(run, at)| run.hash.rotate_left(3) ^ (*at as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        key ^= self.trailing_last_line.map_or(0, |tr| {
            0x7472_6169_6c69_6e67u64 ^ u64::from(tr.gap.to_bits()).wrapping_mul(0x517c_c1b7_2722_0a95) ^ u64::from(tr.child).rotate_left(13)
        });
        // A block changes a paragraph's indent, spacing or gutter without changing a word of it.
        if self.blocks.iter().any(|&b| b != crate::edit::Block::Paragraph) {
            let mut blocks = 0u64;
            for &b in &self.blocks {
                blocks = blocks.rotate_left(9) ^ block_bits(b).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            }
            key ^= blocks;
        }
        // Code block layout spends points before the code and between code runs.
        let code = self.code_block_style.layout();
        if (!code.is_default() || code.digits_override != 0) && self.blocks.contains(&crate::edit::Block::Code) {
            key ^= u64::from(code.line_numbers).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            for pad in [code.pad_x, code.pad_y] {
                if let Some(pad) = pad {
                    key ^= u64::from(pad.to_bits()).wrapping_mul(0x517c_c1b7_2722_0a95);
                }
            }
            key ^= u64::from(code.margin_y.to_bits()).wrapping_mul(0x517c_c1b7_2722_0a95);
            key ^= u64::from(code.digits_override).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        }
        key
    }

    /// Whether a latched live run still fits this text: none of the field-shaped extras a live
    /// run can't draw (links, pills, isolates, rings, strikes, overlines, boxes, highlights,
    /// fills, blocks, soft breaks, copied byte ranges, widgets, an indented or measured layout,
    /// a trailing slot) is set on it.
    pub(crate) fn supports_live(&self) -> bool {
        self.advance_in.is_none()
            && self.links.is_empty()
            && self.pills.is_empty()
            && self.isolates.is_empty()
            && self.rings.is_empty()
            && self.strikes.is_empty()
            && self.overlines.is_empty()
            && self.span_boxes.is_empty()
            && self.no_wrap_ranges.is_empty()
            && self.span_styles.is_empty()
            && self.highlights.is_empty()
            && self.line_fills.is_empty()
            && self.blocks.is_empty()
            && self.soft_breaks.is_empty()
            && self.uncopied.is_empty()
            && self.trailing_last_line.is_none()
            && self.line_widgets.is_empty()
    }

    /// The inks this text draws with when its glyphs take `ink`: its own caret colour, else the
    /// glyph ink as CSS `caret-color: auto` does, and its selection highlight.
    #[inline]
    #[allow(dead_code, reason = "the text painters resolve their caret and selection inks through it")]
    pub(crate) fn resolve_inks(&self, ink: Color) -> (Color, Color) {
        (self.caret.unwrap_or(ink), self.selection)
    }
}

// Every text carries one of these: a field few texts set goes in `TextCold`, not here.
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<TextSpec>() == 224);

impl TextSpec {
    /// A plain text showing `content`, in the body style.
    pub(crate) fn new(content: String) -> TextSpec {
        TextSpec {
            content,
            style: crate::tok::type_::BODY,
            color: Color::WHITE,
            spans: Vec::new(),
            max_lines: 0,
            shape: None,
            source: None,
            cold: Cold::NONE,
            reveal: -1.0,
            align: Align::Start,
            inked: false,
            wrap: false,
            truncate: false,
            elide: Elide::End,
            truncate_fade: false,
            justify: false,
            case: None,
            selectable: false,
            redacted: false,
            wrap_anywhere: false,
            flags: TextFlags::default(),
            exact_lines: true,
            by_line: false,
            dir: TextDir::Auto,
        }
    }

    /// A glyph-less positioned text layer backed by `positioned` (selectable by default,
    /// leaving `content` empty so view builds copy zero bytes).
    pub(crate) fn new_positioned(positioned: crate::text::PositionedText) -> TextSpec {
        let mut spec = TextSpec::new(String::new());
        spec.selectable = true;
        spec.flags.set(TextFlags::SELECTABLE_CURSOR, true);
        spec.cold.positioned = Some(positioned);
        spec
    }

    /// The backing `PositionedText`, when this text was created with `rune::positioned_text`.
    #[inline(always)]
    pub(crate) fn positioned(&self) -> Option<&crate::text::PositionedText> {
        self.cold.positioned.as_ref()
    }

    /// The text's content bytes: `positioned.text()` when backed by `PositionedText`, else
    /// `self.content`.
    #[inline(always)]
    pub(crate) fn content_str(&self) -> &str {
        self.cold.positioned.as_ref().map_or(self.content.as_str(), crate::text::PositionedText::text)
    }

    #[inline(always)]
    pub(crate) const fn greedy(&self) -> bool { self.flags.has(TextFlags::GREEDY) }

    /// Borrowed read-only layout inputs for `rune-text`.
    pub(crate) fn as_text_input(&self, scale: f32, input: bool) -> crate::text::TextInput<'_> {
        crate::text::TextInput {
            content: &self.content,
            spans: &self.spans,
            blocks: &self.cold.blocks,
            code_block: self.cold.code_block_style.layout(),
            pills: &self.cold.pills,
            span_boxes: &self.cold.span_boxes,
            inline_boxes: &self.cold.inline_boxes,
            line_widgets: &self.cold.line_widgets,
            no_wrap_ranges: &self.cold.no_wrap_ranges,
            span_styles: &self.cold.span_styles,
            element_features: &self.cold.font_features,
            text_indent: self.cold.text_indent,
            hanging_indent: self.cold.hanging_indent,
            style: self.style,
            shape_key: self.shape_key(scale),
            wrap_anywhere: self.wrap_anywhere,
            pretty: self.pretty(),
            total_fit: self.total_fit(),
            redacted: self.redacted,
            by_line: self.by_line,
            by_paragraph: self.by_paragraph(input),
            dir: self.dir,
        }
    }

    /// The palette its rich decorations draw in.
    pub(crate) fn rich_style(&self) -> crate::edit::RichStyle {
        self.cold.rich_style.unwrap_or_default()
    }

    /// Hashes what shaping depends on once, so measuring and laying the text out at each width
    /// this commit reuses it. Secure text keeps no content-derived key.
    pub(crate) fn key_shape(&mut self, scale: f32) {
        self.shape = (!self.redacted).then(|| (scale.to_bits(), self.fresh_shape_key(scale)));
    }

    /// The key [`Self::key_shape`] kept at `scale`.
    pub(crate) fn shape_key(&self, scale: f32) -> Option<u64> {
        let (_, key) = self.shape.filter(|s| s.0 == scale.to_bits())?;
        debug_assert_eq!(key, self.fresh_shape_key(scale), "a text changed after its shape key was taken");
        Some(key)
    }

    /// Whether its lines break as Chromium's `text-wrap-style: pretty` does ([`crate::text::set_pretty_wrap`]).
    pub(crate) fn pretty(&self) -> bool {
        crate::text::pretty_wrap() && !self.flags.has(TextFlags::GREEDY) && !self.redacted && !self.justify
    }

    /// Whether its justified lines break total-fit ([`El::justify_total_fit`](crate::El::justify_total_fit)).
    pub(crate) fn total_fit(&self) -> bool {
        self.justify && self.wrap && self.flags.has(TextFlags::TOTAL_FIT)
    }

    /// [`crate::text::shape_key`] of this text in its direction.
    pub(crate) fn fresh_shape_key(&self, scale: f32) -> u64 {
        let key = crate::text::shape_key(&self.content, &self.spans, self.style, scale, self.wrap_anywhere, &self.cold.pills);
        let key = self.cold.get().map_or(key, |c| c.shape_decorations(key));
        let key = if self.total_fit() { key ^ 0x7475_7466_6974_0001 } else { key };
        crate::text::byte_ordered(crate::text::directed(key, self.base()), self.dir == TextDir::ByteOrder)
    }

    /// The paragraph direction it lays out in as one layout.
    pub(crate) fn base(&self) -> parley::BaseDirection {
        match self.dir {
            TextDir::Fixed(flow) => flow.base(),
            TextDir::ByteOrder => parley::BaseDirection::Ltr,
            TextDir::Auto => parley::BaseDirection::Auto,
            // A paragraph with no strong character reads the way the element does.
            TextDir::Plaintext(flow) => match crate::Direction::of(&self.content) {
                Some(crate::Direction::Rtl) => parley::BaseDirection::Rtl,
                Some(_) => parley::BaseDirection::Ltr,
                None => flow.unwrap_or_default().base(),
            },
        }
    }

    /// Whether it lays out one paragraph at a time ([`crate::text::ParagraphLayout`]), so an
    /// edit shapes only the paragraphs it changed: a wrapped, uncut field's text of more than
    /// one paragraph, or of any when each paragraph takes its own direction. Others stay one
    /// layout (a static text splits into one text per paragraph instead).
    pub(crate) fn by_paragraph(&self, input: bool) -> bool {
        (input || self.by_line) && self.wrap && !self.redacted && !self.truncate && !self.truncate_fade
            && self.max_lines == 0 && self.cold.live.is_none() && self.cold.advance_in.is_none()
            && self.cold.inline_boxes.is_empty()
            && self.cold.trailing_last_line.is_none()
            && (self.by_line || (input && !self.cold.line_widgets.is_empty()) || matches!(self.dir, TextDir::Plaintext(_)) || self.content.contains('\n') || (!self.cold.code_block_style.layout().is_default() && self.cold.blocks.contains(&crate::edit::Block::Code)))
    }
}

impl std::fmt::Debug for TextSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextSpec")
            .field("content", &if self.redacted { "[redacted]" } else { self.content_str() })
            .field("style", &self.style)
            .field("color", &self.color)
            .field("align", &self.align)
            .field("spans", &self.spans)
            .field("wrap", &self.wrap)
            .field("reveal", &self.reveal)
            .field("truncate", &self.truncate)
            .field("max_lines", &self.max_lines)
            .field("truncate_fade", &self.truncate_fade)
            .field("justify", &self.justify)
            .field("selectable", &self.selectable)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
#[path = "text_spec_tests.rs"]
mod tests;

/// A paragraph block's bits for the measure hash: its kind and its list or heading level.
fn block_bits(block: crate::edit::Block) -> u64 {
    use crate::edit::Block;
    match block {
        Block::Paragraph => 0,
        Block::Bullet(level) => 1 | (u64::from(level) << 8),
        Block::Numbered(level) => 2 | (u64::from(level) << 8),
        Block::Quote => 3,
        Block::Code => 4,
        Block::Heading(level) => 5 | (u64::from(level) << 8),
        Block::Rule => 6,
    }
}
