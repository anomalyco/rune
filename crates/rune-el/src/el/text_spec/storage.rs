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
/// `copy_breaks`, `copy_prefix`, or `span_radius` avoid allocating the ~1.2 KiB [`TextRare`] tables.
/// Rare fields auto-deref through `rare: Cold<TextRare>` with zero allocation on reads.
#[derive(Clone)]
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
    /// Preserves [`El::drag_selection`](crate::El::drag_selection)`(false)` when a read-only
    /// selectable `text_input` is demoted to a selectable [`TextSpec`] leaf.
    #[doc(hidden)] pub no_drag_selection: bool,
    /// Resolved non-secure content language stamped during flatten (`El::lang`).
    #[doc(hidden)] pub lang: Option<crate::text::Language>,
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

/// Rarely set vectors, closures, and rich-editor palettes stored behind `TextCold::rare`.
#[derive(Clone)]
#[doc(hidden)] pub struct TextRare {
    pub source: Option<Box<crate::text::CaseSource>>,
    #[doc(hidden)] pub live: Option<crate::LiveText>,
    pub live_reflow: bool,
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub live_source: Option<&'static std::panic::Location<'static>>,
    pub positioned: Option<crate::text::PositionedText>,
    #[doc(hidden)] pub links: Vec<Link>,
    /// See [`El::link_cursor`](crate::El::link_cursor).
    #[doc(hidden)] pub link_cursor: Option<crate::el::Cursor>,
    pub helps: Vec<crate::el::TextHelp>,
    #[doc(hidden)] pub on_link: Option<LinkFn>,
    pub on_link_secondary: Option<LinkSecondaryFn>,
    #[doc(hidden)] pub on_link_hover: Option<LinkHoverFn>,
    pub on_link_focus: Option<LinkFocusFn>,
    #[doc(hidden)] pub on_hover_offset: Option<HoverOffsetFn>,
    pub advance_in: Option<(crate::text::Run, usize)>,
    #[doc(hidden)] pub caret: Option<Color>,
    pub caret_style: Option<crate::CaretStyle>,
    #[doc(hidden)] pub selection_style: Option<crate::SelectionStyle>,
    pub uncopied: Vec<(u32, u32)>,
    #[doc(hidden)] pub rings: Vec<(u32, u32, Color, f32)>,
    pub hanging_indent: crate::text::HangingIndent,
    #[doc(hidden)] pub line_layouts: Vec<crate::text::LineLayout>,
    pub middle_truncate: Option<crate::text::MiddleTruncate>,
    pub middle_truncate_options: Option<Box<crate::text::MiddleTruncateOptions>>,
    #[doc(hidden)] pub strikes: Vec<(u32, u32, Option<Color>)>,
    pub double_strikes: Vec<(u32, u32, Option<Color>)>,
    #[doc(hidden)] pub double_underlines: Vec<(u32, u32, Option<Color>)>,
    pub overlines: Vec<(u32, u32, Option<Color>)>,
    #[doc(hidden)] pub text_decorations: Vec<crate::text::TextDecoration>,
    pub span_boxes: Vec<crate::text::SpanBoxRun>,
    #[doc(hidden)] pub no_wrap_ranges: Vec<(u32, u32)>,
    pub case_ranges: Vec<(u32, u32, crate::TextCase)>,
    #[doc(hidden)] pub concealed: Vec<(u32, u32)>,
    pub replacements: Vec<(u32, u32, String)>,
    #[doc(hidden)] pub source_uncopied: Vec<(u32, u32)>,
    pub a11y_replacements: Vec<(u32, u32, String)>,
    #[doc(hidden)] pub source_a11y_replacements: Vec<(u32, u32, String)>,
    pub span_styles: Vec<crate::text::SpanStyle>,
    #[doc(hidden)] pub font_features: Vec<([u8; 4], u16)>,
    pub line_height_mode: crate::text::LineHeightMode,
    #[doc(hidden)] pub text_columns: crate::text::TextColumns,
    pub inline_boxes: Vec<crate::text::InlineBoxRun>,
    #[doc(hidden)] pub inline_anchors: Vec<InlineAnchor>,
    pub trailing_last_line: Option<TrailingLastLine>,
    #[doc(hidden)] pub line_widgets: Vec<crate::text::LineWidgetRun>,
    pub highlights: Vec<crate::text::TextHighlight>,
    #[doc(hidden)] pub line_fills: Vec<LineFill>,
    pub blocks: Vec<crate::edit::Block>,
    #[doc(hidden)] pub soft_breaks: Vec<u32>,
    pub pills: Vec<crate::text::PillChip>,
    #[doc(hidden)] pub isolates: Vec<(u32, u32, crate::Direction)>,
    pub pill_colors: Option<(Color, Option<Color>)>,
    #[doc(hidden)] pub rich_style: Option<crate::edit::RichStyle>,
    pub text_stroke: Option<TextStroke>,
    #[doc(hidden)] pub text_shadows: Vec<TextShadow>,
    pub code_block_style: crate::edit::CodeBlockStyle,
    #[doc(hidden)] pub text_gradient: Option<Box<crate::Gradient>>,
    pub text_path: Option<Box<super::TextPath>>,
    #[doc(hidden)] pub copy_edit: Option<Box<super::RichCopySpec>>,
    /// Optional out-of-line spans and decorations for pinned [`crate::el::grid::GridCell`]s,
    /// keyed by index into `GridRow::cells` and kept sorted by `cell_index`.
    #[doc(hidden)] pub grid_cell_extras: Vec<crate::el::grid::GridCellExtra>,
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
    };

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
        source: None, live: None, live_reflow: false,
        #[cfg(debug_assertions)]
        live_source: None,
        positioned: None, links: Vec::new(), link_cursor: None, helps: Vec::new(),
        on_link: None, on_link_secondary: None, on_link_hover: None, on_link_focus: None, on_hover_offset: None,
        advance_in: None, caret: None, caret_style: None, selection_style: None,
        uncopied: Vec::new(), rings: Vec::new(),
        hanging_indent: crate::text::HangingIndent::None, line_layouts: Vec::new(),
        middle_truncate: None, middle_truncate_options: None, strikes: Vec::new(), double_strikes: Vec::new(),
        double_underlines: Vec::new(), overlines: Vec::new(), text_decorations: Vec::new(), span_boxes: Vec::new(),
        no_wrap_ranges: Vec::new(), case_ranges: Vec::new(), concealed: Vec::new(),
        replacements: Vec::new(), source_uncopied: Vec::new(),
        a11y_replacements: Vec::new(), source_a11y_replacements: Vec::new(),
        span_styles: Vec::new(), font_features: Vec::new(),
        line_height_mode: crate::text::LineHeightMode::Relative,
        text_columns: crate::text::TextColumns::SINGLE,
        inline_boxes: Vec::new(), inline_anchors: Vec::new(),
        trailing_last_line: None, line_widgets: Vec::new(), highlights: Vec::new(),
        line_fills: Vec::new(), blocks: Vec::new(), soft_breaks: Vec::new(),
        pills: Vec::new(), isolates: Vec::new(), pill_colors: None,
        rich_style: None, text_stroke: None, text_shadows: Vec::new(),
        code_block_style: crate::edit::CodeBlockStyle::DEFAULT, text_gradient: None,
        text_path: None, copy_edit: None, grid_cell_extras: Vec::new(),
    };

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
    /// Retained heap bytes owned by this `TextRare` box (excluding the enclosing `Rc` header).
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        let mut bytes = std::mem::size_of::<Self>()
            + vec_cap_bytes(&self.links) + vec_cap_bytes(&self.helps) + vec_cap_bytes(&self.uncopied) + vec_cap_bytes(&self.rings)
            + vec_cap_bytes(&self.line_layouts) + vec_cap_bytes(&self.strikes) + vec_cap_bytes(&self.double_strikes)
            + vec_cap_bytes(&self.double_underlines) + vec_cap_bytes(&self.overlines) + vec_cap_bytes(&self.text_decorations)
            + vec_cap_bytes(&self.span_boxes) + vec_cap_bytes(&self.no_wrap_ranges) + vec_cap_bytes(&self.case_ranges)
            + vec_cap_bytes(&self.concealed) + vec_cap_bytes(&self.replacements) + vec_cap_bytes(&self.source_uncopied)
            + vec_cap_bytes(&self.a11y_replacements) + vec_cap_bytes(&self.source_a11y_replacements) + vec_cap_bytes(&self.span_styles)
            + vec_cap_bytes(&self.font_features) + vec_cap_bytes(&self.inline_boxes) + vec_cap_bytes(&self.inline_anchors)
            + vec_cap_bytes(&self.line_widgets) + vec_cap_bytes(&self.highlights) + vec_cap_bytes(&self.line_fills)
            + vec_cap_bytes(&self.blocks) + vec_cap_bytes(&self.soft_breaks) + vec_cap_bytes(&self.pills)
            + vec_cap_bytes(&self.isolates) + vec_cap_bytes(&self.text_shadows)
            + self.middle_truncate.as_ref().map_or(0, |m| cow_cap_bytes(&m.ellipsis))
            + opt_box_bytes(&self.middle_truncate_options)
            + self.middle_truncate_options.as_deref().map_or(0, crate::text::MiddleTruncateOptions::retained_bytes)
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
        for h in &self.highlights { bytes = bytes.saturating_add(h.key.as_ref().map_or(0, crate::text::HighlightKey::heap_bytes)); }
        for l in &self.links {
            bytes = bytes.saturating_add(l.id.capacity())
                .saturating_add(l.href.as_ref().map_or(0, String::capacity))
                .saturating_add(l.label.as_ref().map_or(0, String::capacity))
                .saturating_add(l.help.as_ref().map_or(0, String::capacity));
        }
        for (_, _, s) in self.replacements.iter().chain(&self.a11y_replacements).chain(&self.source_a11y_replacements) {
            bytes = bytes.saturating_add(s.capacity());
        }
        for p in &self.pills { bytes = bytes.saturating_add(opt_box_bytes(&p.bare)); }
        for s in &self.span_styles { bytes = bytes.saturating_add(s.heap_bytes()); }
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
    /// header), deduplicating shared `TextCold`, `TextRare`, and `copy_prefix` `Rc` boxes via
    /// `seen` only when `strong_count() > 1`.
    #[doc(hidden)] pub fn retained_bytes(&self, seen: &mut rune_core::HashSet<usize>) -> usize {
        let rc_hdr = 2 * std::mem::size_of::<usize>();
        let mut bytes = std::mem::size_of::<Self>()
            .saturating_add(self.content.retained_bytes(seen))
            .saturating_add(self.spans.retained_bytes(seen));
        if let Some(tc) = self.cold.get()
            && (self.cold.strong_count() == 1 || seen.insert(std::ptr::from_ref(tc).addr()))
        {
            bytes = bytes.saturating_add(rc_hdr).saturating_add(std::mem::size_of::<TextCold>());
            if let Some(prefix) = &tc.copy_prefix
                && (std::rc::Rc::strong_count(prefix) == 1
                    || seen.insert(std::rc::Rc::as_ptr(prefix).cast::<()>().addr()))
            {
                bytes = bytes.saturating_add(rc_hdr).saturating_add(prefix.len());
            }
            if let Some(tr) = tc.rare.get()
                && (tc.rare.strong_count() == 1 || seen.insert(std::ptr::from_ref(tr).addr()))
            {
                bytes = bytes.saturating_add(rc_hdr).saturating_add(tr.retained_bytes());
            }
        }
        bytes
    }
}
