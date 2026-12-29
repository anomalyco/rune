//! Cold text fields, their empty defaults, and retained heap accounting.
use crate::cold::{Cold, Empty};
use crate::color::Color;
use crate::el::{Align, HoverOffsetFn, LinkFn, LinkFocusFn, LinkHoverFn, LinkSecondaryFn};
use crate::text::Link;

use super::{LineFill, TextShadow, TextSpec, TextStroke};

/// Authored byte anchor for an `El::inline` box, preserved across `El::live_text` updates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct InlineAnchor {
    pub at: u32,
    /// True when `at == placeholder.len()` on a non-empty placeholder so trailing chips stay at
    /// the end as live text grows or shrinks.
    #[doc(hidden)] pub trailing: bool,
}

/// Trailing child placed on a text element's last line when it fits, or on a new trailing-aligned
/// line below otherwise (`El::trailing_on_last_line`).
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct TrailingLastLine {
    pub gap: f32,
    #[doc(hidden)] pub child: u32,
}

/// Common cold scalars kept inline (<= 96 B) so texts that only set `selection_color`,
/// `copy_breaks`, `copy_prefix`, or `span_radius` avoid allocating [`TextRare`] (`<= 160 B`).
/// Rare fields auto-deref through `rare: Cold<TextRare>` with zero allocation on reads.
#[doc(hidden)] pub struct TextCold {
    pub rare: Cold<TextRare>,
    /// See [`El::selection_color`](crate::El::selection_color).
    #[doc(hidden)] pub selection: Color,
    /// See [`El::copy_prefix`](crate::El::copy_prefix).
    #[doc(hidden)] pub copy_prefix: Option<std::rc::Rc<str>>,
    /// See [`El::span_radius`](crate::El::span_radius), in points.
    #[doc(hidden)] pub span_radius: f32,
    /// First-line indentation in points (negative for hanging indent); see [`El::text_indent`](crate::El::text_indent).
    #[doc(hidden)] pub text_indent: f32,
    /// The `truncate_fade` edge's width in ems (see [`El::truncate_fade_width`](crate::El::truncate_fade_width)).
    #[doc(hidden)] pub fade_em: f32,
    /// See [`El::copy_breaks`](crate::El::copy_breaks): newlines before and after it.
    #[doc(hidden)] pub copy_breaks: [u8; 2],
    /// Vertical alignment of laid-out text inside a taller content box; see [`El::align_y`](crate::El::align_y).
    #[doc(hidden)] pub align_y: Align,
    /// Width of each monospace tab stop in space columns (`El::mono_tab_columns`); defaults to 4.
    #[doc(hidden)] pub mono_tab_columns: std::num::NonZeroU8,
    pub secure_revealed: bool,
    /// Set exclusively by [`TextSpec::conceal`] once `content` has been wiped and replaced with
    /// Rune's static bullet mask; cleared on any content replacement.
    #[doc(hidden)] pub secure_concealed: bool,
    /// [`El::drag_selection`](crate::El::drag_selection)`(false)` on a read-only selectable
    /// [`TextSpec`] (set directly or preserved when a read-only `text_input` is demoted).
    #[doc(hidden)] pub no_drag_selection: bool,
    /// Resolved non-secure content language stamped during flatten (`El::lang`).
    #[doc(hidden)] pub lang: Option<crate::text::Language>,
    /// Pending authored bidi isolates (`El::isolate`), boxed out-of-line so `TextCold` stays
    /// `<= 96 B` (`80 B` on 64-bit) without allocating `TextRare` or `TextExtra`.
    #[doc(hidden)] pub isolates: Option<Box<Vec<(u32, u32, crate::Direction)>>>,
}

impl std::ops::Deref for TextCold {
    type Target = TextRare;
    #[inline(always)]
    fn deref(&self) -> &TextRare { &self.rare }
}

impl std::ops::DerefMut for TextCold {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut TextRare { &mut self.rare }
}

/// Common inline-code, highlight, and link tables (`<= 160 B` on 64-bit) kept behind
/// `TextCold::rare` so Markdown paragraphs with inline code padding, span styles, non-breaking
/// ranges, find highlights, or primary/secondary link handlers avoid allocating the ~1.2 KiB
/// [`TextExtra`] tail. Extra fields auto-deref through `extra: Cold<TextExtra>` with zero
/// allocation on reads.
#[doc(hidden)] pub struct TextRare {
    pub extra: Cold<TextExtra>,
    #[doc(hidden)] pub links: Vec<Link>,
    #[doc(hidden)] pub on_link: Option<LinkFn>,
    pub on_link_secondary: Option<LinkSecondaryFn>,
    pub uncopied: Vec<(u32, u32)>,
    #[doc(hidden)] pub no_wrap_ranges: Vec<(u32, u32)>,
    pub span_styles: Vec<crate::text::SpanStyle>,
    pub highlights: Vec<crate::text::TextHighlight>,
}

impl std::ops::Deref for TextRare {
    type Target = TextExtra;
    #[inline(always)]
    fn deref(&self) -> &TextExtra { &self.extra }
}

impl std::ops::DerefMut for TextRare {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut TextExtra { &mut self.extra }
}

/// Rarely set vectors, auxiliary closures, and rich-editor palettes stored behind
/// `TextRare::extra`.
#[doc(hidden)] pub struct TextExtra {
    pub source: Option<Box<crate::text::CaseSource>>,
    #[doc(hidden)] pub live: Option<crate::LiveText>,
    pub live_reflow: bool,
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub live_source: Option<&'static std::panic::Location<'static>>,
    pub positioned: Option<crate::text::PositionedText>,
    /// See [`El::link_cursor`](crate::El::link_cursor).
    #[doc(hidden)] pub link_cursor: Option<crate::el::Cursor>,
    pub helps: Vec<crate::el::TextHelp>,
    #[doc(hidden)] pub span_hovers: Vec<(u32, u32, crate::text::LinkPaint)>,
    #[doc(hidden)] pub on_link_hover: Option<LinkHoverFn>,
    pub on_link_focus: Option<LinkFocusFn>,
    #[doc(hidden)] pub on_hover_offset: Option<HoverOffsetFn>,
    #[doc(hidden)] pub word_at: Option<std::rc::Rc<dyn Fn(&str, usize) -> Option<std::ops::Range<usize>>>>,
    pub advance_in: Option<(crate::text::Run, usize)>,
    #[doc(hidden)] pub caret: Option<Color>,
    pub caret_style: Option<crate::CaretStyle>,
    #[doc(hidden)] pub selection_style: Option<crate::SelectionStyle>,
    #[doc(hidden)] pub rings: Vec<(u32, u32, Color, f32)>,
    pub hanging_indent: crate::text::HangingIndent,
    #[doc(hidden)] pub line_layouts: Vec<crate::text::LineLayout>,
    pub middle_truncate: Option<crate::text::MiddleTruncate>,
    pub middle_truncate_options: Option<Box<crate::text::MiddleTruncateOptions>>,
    #[doc(hidden)] pub ellipsis: Option<Box<str>>,
    #[doc(hidden)] pub ellipsis_el: Option<u32>,
    #[doc(hidden)] pub strikes: Vec<(u32, u32, Option<Color>)>,
    pub double_strikes: Vec<(u32, u32, Option<Color>)>,
    #[doc(hidden)] pub double_underlines: Vec<(u32, u32, Option<Color>)>,
    pub overlines: Vec<(u32, u32, Option<Color>)>,
    #[doc(hidden)] pub text_decorations: Vec<crate::text::TextDecoration>,
    pub span_boxes: Vec<crate::text::SpanBoxRun>,
    pub case_ranges: Vec<(u32, u32, crate::TextCase)>,
    #[doc(hidden)] pub concealed: Vec<(u32, u32)>,
    pub replacements: Vec<(u32, u32, String)>,
    #[doc(hidden)] pub source_uncopied: Vec<(u32, u32)>,
    pub a11y_replacements: Vec<(u32, u32, String)>,
    #[doc(hidden)] pub source_a11y_replacements: Vec<(u32, u32, String)>,
    #[doc(hidden)] pub font_features: Vec<([u8; 4], u16)>,
    pub line_height_mode: crate::text::LineHeightMode,
    pub word_break: crate::text::WordBreak,
    pub wrap_trailing_spaces: bool,
    pub text_wrap: Option<crate::text::TextWrap>,
    pub text_box_trim: crate::text::TextBoxTrim,
    pub text_box_edge: crate::text::TextBoxEdge,
    pub word_spacing: f32,
    pub font_width: crate::text::FontWidth,
    pub font_synthesis: crate::text::FontSynthesis,
    #[doc(hidden)] pub text_columns: crate::text::TextColumns,
    pub inline_boxes: Vec<crate::text::InlineBoxRun>,
    #[doc(hidden)] pub inline_anchors: Vec<InlineAnchor>,
    pub trailing_last_line: Option<TrailingLastLine>,
    #[doc(hidden)] pub line_widgets: Vec<crate::text::LineWidgetRun>,
    #[doc(hidden)] pub line_fills: Vec<LineFill>,
    pub blocks: Vec<crate::edit::Block>,
    #[doc(hidden)] pub soft_breaks: Vec<u32>,
    pub pills: Vec<crate::text::PillChip>,
    pub pill_colors: Option<(Color, Option<Color>)>,
    #[doc(hidden)] pub rich_style: Option<crate::edit::RichStyle>,
    pub text_stroke: Option<TextStroke>,
    #[doc(hidden)] pub text_shadows: Vec<TextShadow>,
    #[doc(hidden)] pub text_stroke_ranges: Vec<(u32, u32, Option<TextStroke>)>,
    #[doc(hidden)] pub text_shadow_ranges: Vec<(u32, u32, Option<TextShadow>)>,
    pub code_block_style: crate::edit::CodeBlockStyle,
    #[doc(hidden)] pub text_gradient: Option<Box<crate::Gradient>>,
    pub text_path: Option<Box<super::TextPath>>,
    #[doc(hidden)] pub copy_edit: Option<Box<super::RichCopySpec>>,
    /// Optional out-of-line spans and decorations for pinned [`crate::el::grid::GridCell`]s,
    /// keyed by index into `GridRow::cells` and kept sorted by `cell_index`.
    #[doc(hidden)] pub grid_cell_extras: Vec<crate::el::grid::GridCellExtra>,
}

impl Clone for TextCold {
    #[inline(never)]
    fn clone(&self) -> Self {
        Self {
            rare: self.rare.clone(),
            selection: self.selection,
            copy_prefix: self.copy_prefix.clone(),
            span_radius: self.span_radius,
            text_indent: self.text_indent,
            fade_em: self.fade_em,
            copy_breaks: self.copy_breaks,
            align_y: self.align_y,
            mono_tab_columns: self.mono_tab_columns,
            secure_revealed: self.secure_revealed,
            secure_concealed: self.secure_concealed,
            no_drag_selection: self.no_drag_selection,
            lang: self.lang,
            isolates: self.isolates.clone(),
        }
    }
}

impl Clone for TextRare {
    #[inline(never)]
    fn clone(&self) -> Self {
        Self {
            extra: self.extra.clone(),
            links: self.links.clone(),
            on_link: self.on_link.clone(),
            on_link_secondary: self.on_link_secondary.clone(),
            uncopied: self.uncopied.clone(),
            no_wrap_ranges: self.no_wrap_ranges.clone(),
            span_styles: self.span_styles.clone(),
            highlights: self.highlights.clone(),
        }
    }
}

impl Clone for TextExtra {
    #[inline(never)]
    fn clone(&self) -> Self {
        Self {
            source: self.source.clone(),
            live: self.live.clone(),
            live_reflow: self.live_reflow,
            #[cfg(debug_assertions)]
            live_source: self.live_source,
            positioned: self.positioned.clone(),
            link_cursor: self.link_cursor,
            helps: self.helps.clone(),
            span_hovers: self.span_hovers.clone(),
            on_link_hover: self.on_link_hover.clone(),
            on_link_focus: self.on_link_focus.clone(),
            on_hover_offset: self.on_hover_offset.clone(),
            word_at: self.word_at.clone(),
            advance_in: self.advance_in.clone(),
            caret: self.caret,
            caret_style: self.caret_style,
            selection_style: self.selection_style,
            rings: self.rings.clone(),
            hanging_indent: self.hanging_indent,
            line_layouts: self.line_layouts.clone(),
            middle_truncate: self.middle_truncate.clone(),
            middle_truncate_options: self.middle_truncate_options.clone(),
            ellipsis: self.ellipsis.clone(),
            ellipsis_el: self.ellipsis_el,
            strikes: self.strikes.clone(),
            double_strikes: self.double_strikes.clone(),
            double_underlines: self.double_underlines.clone(),
            overlines: self.overlines.clone(),
            text_decorations: self.text_decorations.clone(),
            span_boxes: self.span_boxes.clone(),
            case_ranges: self.case_ranges.clone(),
            concealed: self.concealed.clone(),
            replacements: self.replacements.clone(),
            source_uncopied: self.source_uncopied.clone(),
            a11y_replacements: self.a11y_replacements.clone(),
            source_a11y_replacements: self.source_a11y_replacements.clone(),
            font_features: self.font_features.clone(),
            line_height_mode: self.line_height_mode,
            word_break: self.word_break,
            wrap_trailing_spaces: self.wrap_trailing_spaces,
            text_wrap: self.text_wrap,
            text_box_trim: self.text_box_trim,
            text_box_edge: self.text_box_edge,
            word_spacing: self.word_spacing,
            font_width: self.font_width,
            font_synthesis: self.font_synthesis,
            text_columns: self.text_columns,
            inline_boxes: self.inline_boxes.clone(),
            inline_anchors: self.inline_anchors.clone(),
            trailing_last_line: self.trailing_last_line,
            line_widgets: self.line_widgets.clone(),
            line_fills: self.line_fills.clone(),
            blocks: self.blocks.clone(),
            soft_breaks: self.soft_breaks.clone(),
            pills: self.pills.clone(),
            pill_colors: self.pill_colors,
            rich_style: self.rich_style,
            text_stroke: self.text_stroke,
            text_shadows: self.text_shadows.clone(),
            text_stroke_ranges: self.text_stroke_ranges.clone(),
            text_shadow_ranges: self.text_shadow_ranges.clone(),
            code_block_style: self.code_block_style,
            text_gradient: self.text_gradient.clone(),
            text_path: self.text_path.clone(),
            copy_edit: self.copy_edit.clone(),
            grid_cell_extras: self.grid_cell_extras.clone(),
        }
    }
}

impl TextCold {
    /// Whether any per-source-line layout override has a negative horizontal offset (outdent).
    #[inline]
    #[doc(hidden)] pub fn has_negative_line_layout(&self) -> bool {
        self.line_layouts.iter().any(|ll| ll.has_negative_offset())
    }

    /// Whether any per-source-line layout override disables soft wrapping (`nowrap: true`).
    #[inline]
    #[doc(hidden)] pub fn has_nowrap_line_layout(&self) -> bool {
        self.line_layouts.iter().any(|ll| ll.nowrap)
    }

    /// Pending authored bidi isolates (`&[]` when none are stored).
    #[inline(always)]
    #[doc(hidden)] pub fn isolates_slice(&self) -> &[(u32, u32, crate::Direction)] {
        self.isolates.as_deref().map_or(&[], Vec::as_slice)
    }

    /// Retained heap bytes owned directly by `TextCold::isolates` (excluding `TextCold` itself).
    #[inline]
    pub(crate) fn isolates_heap_bytes(&self) -> usize {
        self.isolates.as_deref().map_or(0, |v| {
            std::mem::size_of::<Vec<(u32, u32, crate::Direction)>>()
                .saturating_add(vec_cap_bytes(v))
        })
    }
}

impl Empty for TextCold {
    const EMPTY: &'static Self = &TextCold {
        rare: Cold::NONE,
        selection: crate::el::DEFAULT_SELECTION,
        copy_prefix: None,
        span_radius: crate::text::SPAN_RADIUS,
        text_indent: 0.0,
        fade_em: crate::el::TRUNCATE_FADE_EM,
        copy_breaks: [1, 1],
        align_y: Align::Start,
        mono_tab_columns: crate::text::DEFAULT_MONO_TAB_COLUMNS,
        secure_revealed: false,
        secure_concealed: false,
        no_drag_selection: false,
        lang: None,
        isolates: None,
    };

    #[inline(never)]
    fn empty_ref() -> &'static Self {
        Self::EMPTY
    }

    #[cold]
    #[inline(never)]
    fn drop_cold_rc(rc: std::rc::Rc<Self>) {
        drop(rc);
    }

    #[cold]
    #[inline(never)]
    fn make_mut_slow(rc: &mut std::rc::Rc<Self>) -> &mut Self {
        std::rc::Rc::make_mut(rc)
    }
}

impl Empty for TextRare {
    const EMPTY: &'static Self = &TextRare {
        extra: Cold::NONE,
        links: Vec::new(),
        on_link: None,
        on_link_secondary: None,
        uncopied: Vec::new(),
        no_wrap_ranges: Vec::new(),
        span_styles: Vec::new(),
        highlights: Vec::new(),
    };

    #[inline(never)]
    fn empty_ref() -> &'static Self {
        Self::EMPTY
    }

    #[cold]
    #[inline(never)]
    fn drop_cold_rc(rc: std::rc::Rc<Self>) {
        drop(rc);
    }

    #[cold]
    #[inline(never)]
    fn make_mut_slow(rc: &mut std::rc::Rc<Self>) -> &mut Self {
        std::rc::Rc::make_mut(rc)
    }
}

impl Empty for TextExtra {
    const EMPTY: &'static Self = &TextExtra {
        source: None, live: None, live_reflow: false,
        #[cfg(debug_assertions)]
        live_source: None,
        positioned: None, link_cursor: None, helps: Vec::new(), span_hovers: Vec::new(),
        on_link_hover: None, on_link_focus: None, on_hover_offset: None, word_at: None,
        advance_in: None, caret: None, caret_style: None, selection_style: None,
        rings: Vec::new(),
        hanging_indent: crate::text::HangingIndent::None, line_layouts: Vec::new(),
        middle_truncate: None, middle_truncate_options: None, ellipsis: None, ellipsis_el: None, strikes: Vec::new(), double_strikes: Vec::new(),
        double_underlines: Vec::new(), overlines: Vec::new(), text_decorations: Vec::new(), span_boxes: Vec::new(),
        case_ranges: Vec::new(), concealed: Vec::new(),
        replacements: Vec::new(), source_uncopied: Vec::new(),
        a11y_replacements: Vec::new(), source_a11y_replacements: Vec::new(),
        font_features: Vec::new(),
        line_height_mode: crate::text::LineHeightMode::Relative,
        word_break: crate::text::WordBreak::Normal,
        wrap_trailing_spaces: false,
        text_wrap: None,
        text_box_trim: crate::text::TextBoxTrim::None,
        text_box_edge: crate::text::TextBoxEdge::TEXT,
        word_spacing: 0.0,
        font_width: crate::text::FontWidth::NORMAL,
        font_synthesis: crate::text::FontSynthesis::ALL,
        text_columns: crate::text::TextColumns::SINGLE,
        inline_boxes: Vec::new(), inline_anchors: Vec::new(),
        trailing_last_line: None, line_widgets: Vec::new(),
        line_fills: Vec::new(), blocks: Vec::new(), soft_breaks: Vec::new(),
        pills: Vec::new(), pill_colors: None,
        rich_style: None, text_stroke: None, text_shadows: Vec::new(),
        text_stroke_ranges: Vec::new(), text_shadow_ranges: Vec::new(),
        code_block_style: crate::edit::CodeBlockStyle::DEFAULT, text_gradient: None,
        text_path: None, copy_edit: None, grid_cell_extras: Vec::new(),
    };

    #[inline(never)]
    fn empty_ref() -> &'static Self {
        Self::EMPTY
    }

    #[cold]
    #[inline(never)]
    fn drop_cold_rc(rc: std::rc::Rc<Self>) {
        drop(rc);
    }

    #[cold]
    #[inline(never)]
    fn make_mut_slow(rc: &mut std::rc::Rc<Self>) -> &mut Self {
        std::rc::Rc::make_mut(rc)
    }
}

#[inline] fn vec_cap_bytes<T>(v: &Vec<T>) -> usize { v.capacity().saturating_mul(std::mem::size_of::<T>()) }
#[inline] fn opt_box_bytes<T>(opt: &Option<Box<T>>) -> usize { if opt.is_some() { std::mem::size_of::<T>() } else { 0 } }
#[inline] fn cow_cap_bytes(c: &std::borrow::Cow<'_, str>) -> usize { match c { std::borrow::Cow::Owned(s) => s.capacity(), std::borrow::Cow::Borrowed(_) => 0 } }

impl TextRare {
    /// Retained heap bytes owned directly by this `TextRare` box (excluding its `Rc` header and
    /// any `TextExtra` tail), used when callers deduplicate shared `Rc<TextExtra>` separately.
    pub(crate) fn own_retained_bytes(&self) -> usize {
        let mut bytes = std::mem::size_of::<Self>()
            + vec_cap_bytes(&self.links)
            + vec_cap_bytes(&self.uncopied)
            + vec_cap_bytes(&self.no_wrap_ranges)
            + vec_cap_bytes(&self.span_styles)
            + vec_cap_bytes(&self.highlights);
        for h in &self.highlights {
            bytes = bytes.saturating_add(h.key.as_ref().map_or(0, crate::text::HighlightKey::heap_bytes));
        }
        for l in &self.links {
            bytes = bytes.saturating_add(l.id.capacity())
                .saturating_add(l.href.as_ref().map_or(0, String::capacity))
                .saturating_add(l.label.as_ref().map_or(0, String::capacity))
                .saturating_add(l.help.as_ref().map_or(0, String::capacity));
        }
        for s in &self.span_styles {
            bytes = bytes.saturating_add(s.heap_bytes());
        }
        bytes
    }

    /// Retained heap bytes owned by this `TextRare` box and any populated `TextExtra` tail
    /// (excluding `TextRare`'s enclosing `Rc` header, including `TextExtra`'s `Rc` header).
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        let mut bytes = self.own_retained_bytes();
        if let Some(ex) = self.extra.get() {
            let rc_hdr = 2 * std::mem::size_of::<usize>();
            bytes = bytes.saturating_add(rc_hdr).saturating_add(ex.retained_bytes());
        }
        bytes
    }
}

impl TextExtra {
    /// Retained heap bytes owned by this `TextExtra` box (excluding the enclosing `Rc` header).
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        let mut bytes = std::mem::size_of::<Self>()
            + vec_cap_bytes(&self.helps) + vec_cap_bytes(&self.span_hovers) + vec_cap_bytes(&self.rings)
            + vec_cap_bytes(&self.line_layouts) + vec_cap_bytes(&self.strikes) + vec_cap_bytes(&self.double_strikes)
            + vec_cap_bytes(&self.double_underlines) + vec_cap_bytes(&self.overlines) + vec_cap_bytes(&self.text_decorations)
            + vec_cap_bytes(&self.span_boxes) + vec_cap_bytes(&self.case_ranges)
            + vec_cap_bytes(&self.concealed) + vec_cap_bytes(&self.replacements) + vec_cap_bytes(&self.source_uncopied)
            + vec_cap_bytes(&self.a11y_replacements) + vec_cap_bytes(&self.source_a11y_replacements)
            + vec_cap_bytes(&self.font_features) + vec_cap_bytes(&self.inline_boxes) + vec_cap_bytes(&self.inline_anchors)
            + vec_cap_bytes(&self.line_widgets) + vec_cap_bytes(&self.line_fills)
            + vec_cap_bytes(&self.blocks) + vec_cap_bytes(&self.soft_breaks) + vec_cap_bytes(&self.pills)
            + vec_cap_bytes(&self.text_shadows)
            + vec_cap_bytes(&self.text_stroke_ranges) + vec_cap_bytes(&self.text_shadow_ranges)
            + self.middle_truncate.as_ref().map_or(0, |m| cow_cap_bytes(&m.ellipsis))
            + opt_box_bytes(&self.middle_truncate_options)
            + self.middle_truncate_options.as_deref().map_or(0, crate::text::MiddleTruncateOptions::retained_bytes)
            + self.ellipsis.as_deref().map_or(0, str::len)
            + opt_box_bytes(&self.text_gradient)
            + opt_box_bytes(&self.text_path)
            + self.text_path.as_deref().map_or(0, super::TextPath::retained_bytes)
            + opt_box_bytes(&self.copy_edit)
            + self.copy_edit.as_deref().map_or(0, super::RichCopySpec::retained_bytes)
            + vec_cap_bytes(&self.grid_cell_extras);
        if let Some(src) = &self.source {
            bytes = bytes.saturating_add(std::mem::size_of_val(src.as_ref())).saturating_add(src.text.capacity());
        }
        for h in &self.helps { bytes = bytes.saturating_add(h.text.capacity()); }
        for (_, _, s) in self.replacements.iter().chain(&self.a11y_replacements).chain(&self.source_a11y_replacements) {
            bytes = bytes.saturating_add(s.capacity());
        }
        for p in &self.pills { bytes = bytes.saturating_add(opt_box_bytes(&p.bare)); }
        for extra in &self.grid_cell_extras {
            bytes = bytes
                .saturating_add(vec_cap_bytes(&extra.spans))
                .saturating_add(vec_cap_bytes(&extra.decorations));
        }
        bytes
    }
}

impl TextSpec {
    /// Retained heap bytes owned by this `TextSpec` (excluding the enclosing `SharedBox` `Rc`
    /// header), deduplicating shared `TextCold`, `TextRare`, `TextExtra`, and `copy_prefix` `Rc`
    /// boxes via `seen` only when `strong_count() > 1`.
    #[doc(hidden)] pub fn retained_bytes(&self, seen: &mut rune_core::HashSet<usize>) -> usize {
        let rc_hdr = 2 * std::mem::size_of::<usize>();
        let mut bytes = std::mem::size_of::<Self>()
            .saturating_add(self.content.retained_bytes(seen))
            .saturating_add(self.spans.retained_bytes(seen));
        if let Some(tc) = self.cold.get()
            && (self.cold.strong_count() == 1 || seen.insert(std::ptr::from_ref(tc).addr()))
        {
            bytes = bytes
                .saturating_add(rc_hdr)
                .saturating_add(std::mem::size_of::<TextCold>())
                .saturating_add(tc.isolates_heap_bytes());
            if let Some(prefix) = &tc.copy_prefix
                && (std::rc::Rc::strong_count(prefix) == 1
                    || seen.insert(std::rc::Rc::as_ptr(prefix).cast::<()>().addr()))
            {
                bytes = bytes.saturating_add(rc_hdr).saturating_add(prefix.len());
            }
            if let Some(tr) = tc.rare.get()
                && (tc.rare.strong_count() == 1 || seen.insert(std::ptr::from_ref(tr).addr()))
            {
                bytes = bytes.saturating_add(rc_hdr).saturating_add(tr.own_retained_bytes());
                if let Some(ex) = tr.extra.get()
                    && (tr.extra.strong_count() == 1 || seen.insert(std::ptr::from_ref(ex).addr()))
                {
                    bytes = bytes.saturating_add(rc_hdr).saturating_add(ex.retained_bytes());
                }
            }
        }
        bytes
    }

    /// Outlined slow path for zeroizing uniquely owned buffers when a redacted [`TextSpec`] drops.
    #[cold]
    #[inline(never)]
    pub(super) fn wipe_redacted(&mut self) {
        self.content.wipe();
        if let Some(extra) = self
            .cold
            .get_mut_unique()
            .and_then(|c| c.rare.get_mut_unique())
            .and_then(|r| r.extra.get_mut_unique())
        {
            if let Some(src) = &mut extra.source {
                super::wipe_string(&mut src.text);
            }
            super::ranges::wipe_replacements(&mut extra.replacements);
            super::ranges::wipe_replacements(&mut extra.a11y_replacements);
            super::ranges::wipe_replacements(&mut extra.source_a11y_replacements);
            if let Some(mut copy_edit) = extra.copy_edit.take() {
                super::wipe_rich_copy_spec(&mut copy_edit);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::el::{TextStr, text};
    use crate::text::{SpanStyle, TextHighlight};

    #[test]
    fn text_rare_tiers_keep_inline_code_and_links_out_of_text_extra() {
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(std::mem::size_of::<TextSpec>(), 112);
            assert!(std::mem::size_of::<TextCold>() <= 96);
            assert!(std::mem::size_of::<TextRare>() <= 160);
            assert_eq!(std::mem::size_of::<Cold<TextExtra>>(), 8);
        }
        assert!(std::mem::size_of::<TextRare>() < std::mem::size_of::<TextExtra>());
        assert!(Cold::<TextRare>::NONE.is_empty());
        assert!(Cold::<TextExtra>::NONE.is_empty());
        assert!(TextRare::EMPTY.extra.is_empty());

        let plain = TextSpec::new(TextStr::from_static("hello world"));
        assert!(plain.cold.is_empty());
        assert!(plain.cold.live.is_none());
        assert!(plain.cold.strikes.is_empty());
        assert!(plain.cold.grid_cell_extras.is_empty());
        assert!(plain.cold.is_empty(), "reading TextExtra fields must not allocate");

        let mut inline = text("hello")
            .uncopied(0..1)
            .span_style(SpanStyle::new(0, 1).letter_spacing(0.5))
            .no_wrap_range(0..1)
            .text_highlight(TextHighlight::new(0..1, Color::WHITE))
            .link(Link::new(0..1, "https://example.com"))
            .on_link(|_: &mut (), _, _| {})
            .on_link_secondary(|_: &mut (), _, _, _| {});
        inline.clear_text_shadows();
        inline.set_text_gradient(None);
        inline.set_text_path(None);

        let mut spec = (**inline.text.as_ref().unwrap()).clone();
        assert!(!spec.cold.rare.is_empty());
        assert!(spec.cold.rare.extra.is_empty(), "inline-code/highlight/link writes must keep TextExtra empty");

        spec.remap_byte_ranges(|s, e| (s, e), |p| p);
        assert!(spec.cold.rare.extra.is_empty(), "remap_byte_ranges must not allocate TextExtra");

        spec.cold.get_mut_if_some().unwrap().clear_content_ranges(false);
        assert!(spec.cold.rare.extra.is_empty(), "clear_content_ranges must not allocate TextExtra");

        let mut redacted = spec.clone();
        redacted.redacted = true;
        redacted.apply_case();
        redacted.conceal();
        assert!(redacted.cold.rare.extra.is_empty(), "redacted apply_case/conceal must not allocate TextExtra");
        drop(redacted);

        let rc_hdr = 2 * std::mem::size_of::<usize>();
        let mut seen = rune_core::HashSet::default();
        let rare_only_bytes = spec.retained_bytes(&mut seen);

        spec.cold.line_fills.push(LineFill::new(0, 1).bg(Color::WHITE));
        assert!(!spec.cold.rare.extra.is_empty(), "line_fills must allocate TextExtra");

        // CoW-clone `TextRare` while keeping the underlying `Rc<TextExtra>` shared.
        let mut shared_extra = spec.clone();
        shared_extra.cold.uncopied.push((1, 2));
        assert_eq!(spec.cold.rare.strong_count(), 1);
        assert_eq!(spec.cold.rare.extra.strong_count(), 2);

        let mut seen = rune_core::HashSet::default();
        let with_extra_bytes = spec.retained_bytes(&mut seen);
        assert!(with_extra_bytes >= rare_only_bytes + rc_hdr + std::mem::size_of::<TextExtra>());
        let second_bytes = shared_extra.retained_bytes(&mut seen);
        let expected_second = std::mem::size_of::<TextSpec>()
            + rc_hdr
            + std::mem::size_of::<TextCold>()
            + rc_hdr
            + shared_extra.cold.rare.own_retained_bytes();
        assert_eq!(
            second_bytes, expected_second,
            "shared Rc<TextExtra> must be deduplicated across CoW-cloned TextRare boxes",
        );
    }

    #[test]
    fn isolate_stays_in_text_cold_and_apply_clears_box_to_none() {
        assert!(std::mem::size_of::<TextCold>() <= 96);
        #[cfg(target_pointer_width = "64")]
        assert_eq!(std::mem::size_of::<TextCold>(), 80);

        let mut iso = text("hello world").isolate(0..5, crate::Direction::Ltr);
        let spec = iso.text.as_deref().unwrap();
        let tc = spec.cold.get().unwrap();
        assert_eq!(tc.isolates_slice(), &[(0, 5, crate::Direction::Ltr)]);
        assert!(tc.rare.get().is_none(), "isolate must not allocate TextRare or TextExtra");

        let rc_hdr = 2 * std::mem::size_of::<usize>();
        let mut seen = rune_core::HashSet::default();
        let expected_iso = std::mem::size_of::<TextSpec>()
            + rc_hdr
            + std::mem::size_of::<TextCold>()
            + tc.isolates_heap_bytes();
        assert!(tc.isolates_heap_bytes() > 0);
        assert_eq!(spec.retained_bytes(&mut seen), expected_iso);

        let spec_mut = iso.text.as_mut().unwrap();
        spec_mut.apply_isolates();
        assert!(spec_mut.cold.get().unwrap().isolates.is_none());
        assert_eq!(spec_mut.cold.get().unwrap().isolates_heap_bytes(), 0);
        assert!(spec_mut.cold.rare.extra.is_empty());

        // Even an empty boxed Vec is cleared back to `None` by `apply_isolates`.
        spec_mut.cold.isolates = Some(Box::new(Vec::new()));
        spec_mut.apply_isolates();
        assert!(spec_mut.cold.get().unwrap().isolates.is_none());
    }
}
