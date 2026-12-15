//! Cold text fields, their empty defaults, and retained heap accounting.
use crate::cold::{Cold, Empty};
use crate::color::Color;
use crate::el::{Align, HoverOffsetFn, LinkFn, LinkFocusFn, LinkHoverFn, LinkSecondaryFn};
use crate::text::Link;

use super::{LineFill, TextShadow, TextSpec, TextStroke};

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

/// Rich-copy metadata kept on a demoted read-only `text_input` so selection copy preserves
/// display-transformed model bytes, pre-evaluated `El::pill_copy_text` payloads (retaining no
/// closures at rest), and rich HTML markup.
#[derive(Clone)]
pub(crate) struct RichCopySpec {
    pub(crate) edit: crate::edit::TextEdit,
    pub(crate) pill_replacements: Vec<(usize, usize, String)>,
}

impl RichCopySpec {
    pub(crate) fn retained_bytes(&self) -> usize {
        let mut bytes = self
            .edit
            .text
            .capacity()
            .saturating_add(vec_cap_bytes(&self.pill_replacements));
        for (_, _, s) in &self.pill_replacements {
            bytes = bytes.saturating_add(s.capacity());
        }
        bytes
    }
}

/// Common cold scalars kept inline (<= 96 B) so texts that only set `selection_color`,
/// `copy_breaks`, `copy_prefix`, or `span_radius` avoid allocating the ~1.2 KiB [`TextRare`] tables.
/// Rare fields auto-deref through `rare: Cold<TextRare>` with zero allocation on reads.
#[derive(Clone)]
pub(crate) struct TextCold {
    pub(crate) rare: Cold<TextRare>,
    /// See [`El::selection_color`](crate::El::selection_color).
    pub(crate) selection: Color,
    /// See [`El::copy_prefix`](crate::El::copy_prefix).
    pub(crate) copy_prefix: Option<std::rc::Rc<str>>,
    /// See [`El::span_radius`](crate::El::span_radius), in points.
    pub(crate) span_radius: f32,
    /// First-line indentation in points (negative for hanging indent); see [`El::text_indent`](crate::El::text_indent).
    pub(crate) text_indent: f32,
    /// The `truncate_fade` edge's width in ems (see [`El::truncate_fade_width`](crate::El::truncate_fade_width)).
    pub(crate) fade_em: f32,
    /// See [`El::copy_breaks`](crate::El::copy_breaks): newlines before and after it.
    pub(crate) copy_breaks: [u8; 2],
    /// Vertical alignment of laid-out text inside a taller content box; see [`El::align_y`](crate::El::align_y).
    pub(crate) align_y: Align,
    /// Width of each monospace tab stop in space columns (`El::mono_tab_columns`); defaults to 4.
    pub(crate) mono_tab_columns: std::num::NonZeroU8,
    /// See [`El::link_cursor`](crate::El::link_cursor).
    pub(crate) link_cursor: Option<crate::el::Cursor>,
    pub(crate) secure_revealed: bool,
    /// Set exclusively by [`TextSpec::conceal`] once `content` has been wiped and replaced with
    /// Rune's static bullet mask; cleared on any content replacement.
    pub(crate) secure_concealed: bool,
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
pub(crate) struct TextRare {
    pub(crate) source: Option<Box<crate::text::CaseSource>>,
    pub(crate) live: Option<crate::LiveText>,
    pub(crate) live_reflow: bool,
    #[cfg(debug_assertions)]
    pub(crate) live_source: Option<&'static std::panic::Location<'static>>,
    pub(crate) positioned: Option<crate::text::PositionedText>,
    pub(crate) links: Vec<Link>,
    pub(crate) helps: Vec<crate::el::TextHelp>,
    pub(crate) on_link: Option<LinkFn>,
    pub(crate) on_link_secondary: Option<LinkSecondaryFn>,
    pub(crate) on_link_hover: Option<LinkHoverFn>,
    pub(crate) on_link_focus: Option<LinkFocusFn>,
    pub(crate) on_hover_offset: Option<HoverOffsetFn>,
    pub(crate) advance_in: Option<(crate::text::Run, usize)>,
    pub(crate) caret: Option<Color>,
    pub(crate) caret_style: Option<crate::CaretStyle>,
    pub(crate) selection_style: Option<crate::SelectionStyle>,
    pub(crate) uncopied: Vec<(u32, u32)>,
    pub(crate) rings: Vec<(u32, u32, Color, f32)>,
    pub(crate) hanging_indent: crate::text::HangingIndent,
    pub(crate) line_layouts: Vec<crate::text::LineLayout>,
    pub(crate) middle_truncate: Option<crate::text::MiddleTruncate>,
    pub(crate) strikes: Vec<(u32, u32, Option<Color>)>,
    pub(crate) double_strikes: Vec<(u32, u32, Option<Color>)>,
    pub(crate) double_underlines: Vec<(u32, u32, Option<Color>)>,
    pub(crate) overlines: Vec<(u32, u32, Option<Color>)>,
    pub(crate) text_decorations: Vec<crate::text::TextDecoration>,
    pub(crate) span_boxes: Vec<crate::text::SpanBoxRun>,
    pub(crate) no_wrap_ranges: Vec<(u32, u32)>,
    pub(crate) case_ranges: Vec<(u32, u32, crate::TextCase)>,
    pub(crate) concealed: Vec<(u32, u32)>,
    pub(crate) replacements: Vec<(u32, u32, String)>,
    pub(crate) source_uncopied: Vec<(u32, u32)>,
    pub(crate) a11y_replacements: Vec<(u32, u32, String)>,
    pub(crate) source_a11y_replacements: Vec<(u32, u32, String)>,
    pub(crate) span_styles: Vec<crate::text::SpanStyle>,
    pub(crate) font_features: Vec<([u8; 4], u16)>,
    pub(crate) line_height_mode: crate::text::LineHeightMode,
    pub(crate) text_columns: crate::text::TextColumns,
    pub(crate) inline_boxes: Vec<crate::text::InlineBoxRun>,
    pub(crate) inline_anchors: Vec<InlineAnchor>,
    pub(crate) trailing_last_line: Option<TrailingLastLine>,
    pub(crate) line_widgets: Vec<crate::text::LineWidgetRun>,
    pub(crate) highlights: Vec<crate::text::TextHighlight>,
    pub(crate) line_fills: Vec<LineFill>,
    pub(crate) blocks: Vec<crate::edit::Block>,
    pub(crate) soft_breaks: Vec<u32>,
    pub(crate) pills: Vec<crate::text::PillChip>,
    pub(crate) isolates: Vec<(u32, u32, crate::Direction)>,
    pub(crate) pill_colors: Option<(Color, Option<Color>)>,
    pub(crate) rich_style: Option<crate::edit::RichStyle>,
    pub(crate) text_stroke: Option<TextStroke>,
    pub(crate) text_shadows: Vec<TextShadow>,
    pub(crate) code_block_style: crate::edit::CodeBlockStyle,
    pub(crate) text_gradient: Option<Box<crate::Gradient>>,
    pub(crate) text_path: Option<Box<super::TextPath>>,
    pub(crate) copy_edit: Option<Box<super::RichCopySpec>>,
}

impl TextCold {
    /// Whether any per-source-line layout override has a negative horizontal offset (outdent).
    #[inline]
    pub(crate) fn has_negative_line_layout(&self) -> bool {
        self.line_layouts.iter().any(|ll| ll.has_negative_offset())
    }

    /// Whether any per-source-line layout override disables soft wrapping (`nowrap: true`).
    #[inline]
    pub(crate) fn has_nowrap_line_layout(&self) -> bool {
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
        link_cursor: None,
        secure_revealed: false,
        secure_concealed: false,
    };
}

impl Empty for TextRare {
    const EMPTY: &'static Self = &TextRare {
        source: None, live: None, live_reflow: false,
        #[cfg(debug_assertions)]
        live_source: None,
        positioned: None, links: Vec::new(), helps: Vec::new(),
        on_link: None, on_link_secondary: None, on_link_hover: None, on_link_focus: None, on_hover_offset: None,
        advance_in: None, caret: None, caret_style: None, selection_style: None,
        uncopied: Vec::new(), rings: Vec::new(),
        hanging_indent: crate::text::HangingIndent::None, line_layouts: Vec::new(),
        middle_truncate: None, strikes: Vec::new(), double_strikes: Vec::new(),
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
        text_path: None, copy_edit: None,
    };
}

#[inline] fn vec_cap_bytes<T>(v: &Vec<T>) -> usize { v.capacity().saturating_mul(std::mem::size_of::<T>()) }
#[inline] fn opt_box_bytes<T>(opt: &Option<Box<T>>) -> usize { if opt.is_some() { std::mem::size_of::<T>() } else { 0 } }

impl TextRare {
    /// Retained heap bytes owned by this `TextRare` box (excluding the enclosing `Rc` header).
    pub(crate) fn retained_bytes(&self) -> usize {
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
            + vec_cap_bytes(&self.isolates) + vec_cap_bytes(&self.text_shadows) + opt_box_bytes(&self.text_gradient)
            + opt_box_bytes(&self.text_path)
            + self.text_path.as_deref().map_or(0, super::TextPath::retained_bytes)
            + opt_box_bytes(&self.copy_edit)
            + self.copy_edit.as_deref().map_or(0, super::RichCopySpec::retained_bytes);
        if let Some(src) = &self.source {
            bytes = bytes.saturating_add(std::mem::size_of_val(src.as_ref())).saturating_add(src.text.capacity());
        }
        for h in &self.helps { bytes = bytes.saturating_add(h.text.capacity()); }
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
        bytes
    }
}

impl TextSpec {
    /// Retained heap bytes owned by this `TextSpec` (excluding the enclosing `SharedBox` `Rc`
    /// header), deduplicating shared `TextCold`, `TextRare`, and `copy_prefix` `Rc` boxes via
    /// `seen` only when `strong_count() > 1`.
    pub(crate) fn retained_bytes(&self, seen: &mut crate::runtime::HashSet<usize>) -> usize {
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
