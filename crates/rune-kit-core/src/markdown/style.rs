//! [`MarkdownStyle`]: how markdown looks, and its builders.

use std::sync::OnceLock;

use rune::Anim;

use super::*;
use crate::tokens::palette::tint;

mod builders;
pub(in crate::markdown) mod hash;

/// Bullet shape for an unordered list item at a given nesting level (see
/// [`MarkdownStyle::list_marker_shapes`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ListMarker {
    /// A filled circle (default).
    #[default]
    Disc,
    /// An outlined circle.
    Circle,
    /// A filled square.
    Square,
}

/// How markdown looks. [`MarkdownStyle::from_kit`] takes every colour and font from the kit's
/// tokens, [`MarkdownStyle::neutral`] needs no kit; each builder
/// overrides one thing.
#[derive(Clone, Debug)]
pub struct MarkdownStyle {
    pub(super) text: Color,
    pub(super) muted: Color,
    pub(super) accent: Color,
    pub(super) link_underline: Color,
    pub(super) code_bg: Color,
    /// Inline code's text colour (the surrounding text's colour by default).
    pub(super) inline_code_text: Option<Color>,
    pub(super) code_block_fill: Color,
    pub(super) code_block_border: Color,
    pub(super) quote_rule: Color,
    /// Rule and title colours for GitHub alerts: note, tip, important, warning, caution.
    pub(super) alert_colors: [Color; 5],
    pub(super) quote: QuoteLook,
    pub(super) rule: Color,
    pub(super) body: TextStyle,
    /// Heading text styles for levels 1 through 6.
    pub(super) headings: [TextStyle; 6],
    /// Heading text colour for all levels (levels 1 to 3 use `text` and 4+ use `muted` by default).
    pub(super) heading_color: Option<Color>,
    /// Per-level heading text colour overrides (levels 1 through 6), taking precedence over
    /// `heading_color`.
    pub(super) heading_level_colors: [Option<Color>; 6],
    /// Optional 1 pt bottom rule `(color, pad)` under headings of levels 1 through 6.
    pub(super) heading_rule: [Option<(Color, f32)>; 6],
    /// Whether a heading opening the document keeps its top margin (`false` by default).
    pub(super) lead_heading_margin: bool,
    /// Optional line height in points for list item paragraphs (and markers/tasks).
    pub(super) list_item_line_height: Option<f32>,
    /// Optional background chip behind [`Markdown::code_link`] spans.
    pub(super) linked_code_chip: Option<LinkedCodeChip>,
    pub(super) code_block: TextStyle,
    /// Code blocks' text where the highlighter leaves it (the body text colour by default).
    pub(super) code_text: Option<Color>,
    /// Code blocks no highlighter colours (no language, or one it doesn't know): code_text by default.
    pub(super) plain_code_text: Option<Color>,
    /// Shell fences' own look (see [`MarkdownStyle::shell_code`]).
    pub(super) shell: Option<ShellLook>,
    pub(super) link_hover: Option<Color>,
    pub(super) list_outside: bool,
    /// Unordered list bullet shapes for nesting levels 1, 2 and 3+.
    pub(super) list_marker_shapes: [ListMarker; 3],
    /// Nested lists' indent: bullets, then numbers (`None`: [`MarkdownStyle::list`]'s).
    pub(super) list_nested: Option<[f32; 2]>,
    /// Space above and below a list nested inside a list item.
    pub(super) list_nested_margin: [f32; 2],
    pub(super) table_align: bool,
    pub(super) inline_code_scale: f32,
    pub(super) inline_code_weight: f32,
    pub(super) inline_code_pad: f32,
    /// Whether hyphenated names inside inline code avoid breaking after a hyphen.
    pub(super) inline_code_keep_hyphens: bool,
    pub(super) shortcut_keycaps: bool,
    pub(super) shortcut_border: Option<Color>,
    pub(super) code_block_pad: [f32; 2],
    pub(super) code_block_radius: f32,
    pub(super) list_indent: f32,
    pub(super) list_gap: f32,
    pub(super) strong_weight: f32,
    /// Strong (`**bold**`) text colour (the surrounding text's colour by default).
    pub(super) strong_color: Option<Color>,
    /// Emphasis (`*italic*`) text colour (the surrounding text's colour by default).
    pub(super) emphasis_color: Option<Color>,
    /// Unordered list bullet marker colour ([`Self::muted`] by default).
    pub(super) list_bullet_color: Option<Color>,
    /// Ordered list number marker colour ([`Self::muted`] by default).
    pub(super) list_number_color: Option<Color>,
    pub(super) table_outline: Option<Color>,
    pub(super) table_rule: Color,
    pub(super) table_col_rule: Option<Color>,
    pub(super) table_row_hover: Option<Color>,
    pub(super) hover_motion: Option<(Anim, Anim)>,
    pub(super) table_shrink: TableShrink,
    pub(super) table_bleed: TableBleed,
    pub(super) table_head_fill: Color,
    pub(super) table_head_text: Color,
    pub(super) table_head_rule: Option<Color>,
    pub(super) table_head_weight: Option<f32>,
    pub(super) table_min_column: f32,
    pub(super) table_tabular: bool,
    /// Cells' font before tabular figures and the header's weight (`None`: the body's).
    pub(super) table_font: Option<TextStyle>,
    /// Cell padding (x, y), and whether the first column has none on its left.
    pub(super) table_pad: [f32; 2],
    pub(super) table_flush_left: bool,
    pub(super) table_frame: Option<TableFrame>,
    pub(super) table_body: Option<TableBody>,
    /// Header cell padding (x, y) when it differs from the body's.
    pub(super) table_head_pad: Option<[f32; 2]>,
    pub(super) table_full_width: bool,
    /// Corner radius in points of a table's outer outline or frame (`6.0` by default).
    pub(super) table_radius: f32,
    /// Space above and below paragraphs, headings (levels 1 through 6) and images.
    pub(super) paragraph_margin: [f32; 2],
    pub(super) heading_margin: [[f32; 2]; 6],
    pub(super) image_margin: [f32; 2],
    /// Space above and below a table (collapsed with its neighbours' like CSS margins).
    pub(super) table_margin: [f32; 2],
    /// Space above and below a code block, a diff and a diagram (collapsed like `table_margin`).
    pub(super) code_margin: [f32; 2],
    /// Space above and below a list, a quote and a rule, in that order (see `margin.rs`).
    pub(super) block_margin: [[f32; 2]; 3],
    /// A wide table's scroll bar thumb, at rest and under the pointer (`None`: no bar).
    pub(super) table_bar: Option<[Color; 2]>,
    /// Horizontal scroll bar style for wide fenced code blocks (`None`: no bar).
    pub(super) code_bar: Option<crate::ScrollBarStyle>,
    /// The text column's width, when the app knows it (see [`MarkdownStyle::text_width`]).
    pub(super) text_width: Option<f32>,
    /// Maximum width of top-level prose blocks (see [`MarkdownStyle::prose_width`]).
    pub(super) prose_width: Option<f32>,
    /// Whether top-level blocks capped by `prose_width` stay centred in a wider column.
    pub(super) prose_center: bool,
    /// Under `prose_center`, whether top-level non-prose blocks keep the full column.
    pub(super) prose_center_wide_blocks: bool,
    /// Maximum width of prose inside a centred `prose_width` (see
    /// [`MarkdownStyle::prose_text_width`]).
    pub(super) prose_text_width: Option<f32>,
    /// Whether a table narrower than a centred prose measure hangs its frame into the start gutter
    /// so its cell text, not its border, lines up with the prose (see
    /// [`MarkdownStyle::table_hang_text`]).
    pub(super) table_hang_text: bool,
    /// How far a wide code block's sides fade while it scrolls sideways.
    pub(super) wide_fade: f32,
    /// How far a wide table's sides fade while it scrolls sideways.
    pub(super) table_fade: f32,
    /// Rasterisation scale for display math fences (`math` feature, 2.0 by default).
    pub(super) math_scale: f32,
    /// The icon before a link to a web page: its size and gap (`None`: no icon).
    pub(super) link_icon: Option<[f32; 2]>,
    pub(super) diff_add: Color,
    pub(super) diff_remove: Color,
    pub(super) diff_add_text: Color,
    pub(super) diff_remove_text: Color,
    pub(super) diff_hues: [Color; 2],
    pub(super) diff_hunk: Color,
    pub(super) text_floor: f32,
    pub(super) syntax: SyntaxTheme,
    pub(super) highlight: bool,
    pub(super) selection: Color,
    pub(super) highlight_bg: Color,
    pub(super) highlight_fg: Option<Color>,
    pub(super) highlight_ring: Option<(Color, f32)>,
    pub(super) highlight_current_bg: Color,
    pub(super) highlight_current_fg: Option<Color>,
    pub(super) highlight_current_ring: Option<(Color, f32)>,
    pub(super) task: TaskPaint,
    pub(crate) diagram: DiagramPaint,
    #[cfg(feature = "mermaid")]
    pub(crate) diagram_flowchart: rune_mermaid::FlowchartGeometry,
    /// Cached 128-bit `PairHasher` digest with `include_text_width == false`, cleared by every
    /// mutator via [`Self::invalidate_digest`].
    pub(super) cached_digest: OnceLock<(u64, u64)>,
}

/// A block quote's rule and text (see [`MarkdownStyle::quote`]).
#[derive(Clone, Copy, Debug)]
pub(super) struct QuoteLook {
    pub(super) width: f32,
    pub(super) pad: f32,
    pub(super) text: Option<Color>,
}

/// Background chip behind a [`Markdown::code_link`] span (see [`MarkdownStyle::linked_code_chip`]).
#[derive(Clone, Copy, Debug)]
pub(super) struct LinkedCodeChip {
    pub(super) fill: Color,
    pub(super) vpad: f32,
    pub(super) radius: f32,
}

/// Shell fences' frame and text (see [`MarkdownStyle::shell_code`]).
#[derive(Clone, Copy, Debug, Hash)]
pub(super) struct ShellLook {
    pub(super) fill: Color,
    pub(super) border: Color,
    pub(super) text: Color,
}

/// A table's rounded frame (see [`MarkdownStyle::table_frame`]).
#[derive(Clone, Copy, Debug)]
pub(super) struct TableFrame {
    pub(super) fill: Color,
    pub(super) ring: Color,
    pub(super) pad: f32,
}

/// The card a table's body rows sit on (see [`MarkdownStyle::table_body`]).
#[derive(Clone, Debug)]
pub(super) struct TableBody {
    pub(super) fill: Color,
    pub(super) radius: f32,
    pub(super) shadows: Vec<rune::Shadow>,
}

/// Default maximum parsed items for Mermaid diagrams (mirroring `rune-mermaid`).
pub const DEFAULT_DIAGRAM_MAX_ITEMS: usize = 400;
/// Hard-ceiling maximum parsed items for Mermaid diagrams (mirroring `rune-mermaid`).
pub const MAX_DIAGRAM_ITEMS: usize = 1_500;

/// Colours and sizes diagrams draw with (see [`MarkdownStyle::diagram`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DiagramPaint {
    pub text: Color,
    pub muted: Color,
    pub surface: Color,
    pub surface_border: Color,
    pub node_fill: Color,
    pub node_border: Color,
    pub line: Color,
    pub cluster_fill: Color,
    pub note_fill: Color,
    pub note_border: Color,
    pub font: TextStyle,
    pub max_width: f32,
    pub min_scale: f32,
    pub max_items: usize,
    pub hover: Color,
    pub hover_neighbours: bool,
}

impl MarkdownStyle {
    pub fn from_kit(k: &Kit) -> MarkdownStyle {
        let c = &k.c;
        let link = k.role_color(crate::TextRole::Link);
        let added = k.role_color(crate::TextRole::Added);
        let removed = k.role_color(crate::TextRole::Removed);
        let find_hl = k.find_highlight_colors();
        let body = TextStyle { line_height: k.text_size(22.4), ..k.ty.body };
        let heading = |size, lh| TextStyle { size: k.text_size(size), weight: 600.0, line_height: k.text_size(lh), ..body };
        MarkdownStyle {
            text: c.text_base,
            muted: c.text_muted,
            accent: link,
            link_underline: k.alpha(link, 0.4),
            code_bg: k.alpha(c.text_base, 0.08),
            inline_code_text: k.roles.code,
            code_block_fill: c.layer_01,
            code_block_border: c.border_muted,
            quote_rule: c.layer_03,
            alert_colors: [c.info.fg, c.success.fg, link, c.warning.fg, c.danger.fg],
            quote: QuoteLook { width: 2.0, pad: 12.0, text: None },
            rule: c.border_base,
            body,
            headings: [
                heading(17.0, 24.0),
                heading(15.0, 24.0),
                heading(13.0, 20.0),
                heading(13.0, 20.0),
                heading(13.0, 20.0),
                heading(13.0, 20.0),
            ],
            heading_color: None,
            heading_level_colors: [None; 6],
            heading_rule: [None; 6],
            lead_heading_margin: false,
            list_item_line_height: None,
            linked_code_chip: None,
            code_block: TextStyle { size: k.text_size(13.0), line_height: k.text_size(20.0), ..k.ty.mono },
            code_text: None,
            plain_code_text: None,
            shell: None,
            link_hover: None,
            list_outside: false,
            list_marker_shapes: [ListMarker::Disc; 3],
            list_nested: None,
            list_nested_margin: [4.0, 4.0],
            table_align: true,
            inline_code_scale: 0.9,
            inline_code_weight: 400.0,
            inline_code_pad: 3.5,
            inline_code_keep_hyphens: false,
            shortcut_keycaps: true,
            shortcut_border: k.forced.map(|_| c.text_base),
            code_block_pad: [12.0, 12.0],
            code_block_radius: 6.0,
            list_indent: k.text_size(32.0),
            list_gap: 4.0,
            strong_weight: 670.0,
            strong_color: None,
            emphasis_color: None,
            list_bullet_color: None,
            list_number_color: None,
            table_outline: Some(c.border_muted),
            table_rule: c.border_muted,
            table_col_rule: None,
            table_row_hover: None,
            hover_motion: k.motion.hover,
            table_shrink: TableShrink::Proportional,
            table_bleed: TableBleed::Symmetric,
            table_head_fill: c.layer_01,
            table_head_text: c.text_base,
            table_head_rule: None,
            table_head_weight: None,
            table_min_column: 120.0,
            table_tabular: true,
            table_font: None,
            table_pad: [10.0, 6.0],
            table_flush_left: false,
            table_frame: None,
            table_body: None,
            table_head_pad: None,
            table_full_width: false,
            table_radius: 6.0,
            paragraph_margin: [0.0, 12.0],
            heading_margin: [
                [28.0, 12.0],
                [24.0, 10.0],
                [20.0, 8.0],
                [20.0, 8.0],
                [20.0, 8.0],
                [20.0, 8.0],
            ],
            image_margin: [24.0, 24.0],
            table_margin: [12.0, 16.0],
            code_margin: [12.0, 24.0],
            block_margin: [[8.0, 12.0], [16.0, 16.0], [32.0, 32.0]],
            table_bar: None,
            code_bar: None,
            text_width: None,
            prose_width: None,
            prose_center: false,
            prose_center_wide_blocks: false,
            prose_text_width: None,
            table_hang_text: false,
            wide_fade: 12.0,
            table_fade: 24.0,
            math_scale: 2.0,
            link_icon: None,
            diff_add: k.change_tint(c.layer_01, added, if k.dark { 0.11 } else { 0.14 }),
            diff_remove: k.change_tint(c.layer_01, removed, if k.dark { 0.11 } else { 0.14 }),
            diff_add_text: c.text_base,
            diff_remove_text: c.text_base,
            diff_hues: [added, removed],
            diff_hunk: k.role_color(crate::TextRole::Meta),
            text_floor: k.text_floor(),
            syntax: SyntaxTheme::from_kit(k),
            highlight: true,
            selection: k.selection(),
            highlight_bg: find_hl.bg,
            highlight_fg: find_hl.fg,
            highlight_ring: find_hl.ring,
            highlight_current_bg: find_hl.current_bg,
            highlight_current_fg: find_hl.current_fg,
            highlight_current_ring: find_hl.current_ring,
            task: TaskPaint {
                fill_on: c.surface_weak,
                border_on: c.std_border,
                border_off: c.border_weak,
                fill_off: Color::TRANSPARENT,
                hover: c.surface_hover,
                focus_ring: c.border_focus,
                mark: c.std_icon,
                check: k.glyph.check,
                radius: k.radius.sm,
                motion: k.motion.control,
                hover_motion: k.motion.hover,
                size: k.text_size(16.0),
                left: None,
                top: None,
                active: None,
            },
            diagram: DiagramPaint {
                text: c.text_base,
                muted: c.text_muted,
                surface: c.bg_base,
                surface_border: c.border_muted,
                // Nodes are cards a step up from the subgraphs they sit in: lighter in dark mode,
                // white on the grey wash in light.
                node_fill: if k.dark { c.layer_02 } else { c.bg_base },
                node_border: k.alpha(c.text_base, if k.dark { 0.16 } else { 0.18 }),
                line: k.alpha(c.text_base, 0.5),
                cluster_fill: k.alpha(c.text_base, if k.dark { 0.035 } else { 0.03 }),
                note_fill: c.warning.bg,
                note_border: c.warning.border,
                font: TextStyle { size: k.text_size(13.0), line_height: k.text_size(18.0), ..k.ty.body },
                max_width: 680.0,
                min_scale: 0.75,
                max_items: DEFAULT_DIAGRAM_MAX_ITEMS,
                hover: k.alpha(c.text_base, 0.9),
                hover_neighbours: false,
            },
            #[cfg(feature = "mermaid")]
            diagram_flowchart: rune_mermaid::FlowchartGeometry::default(),
            cached_digest: OnceLock::new(),
        }
    }
    /// Clears the cached style digest after mutating any field.
    #[inline]
    pub(super) fn invalidate_digest(&mut self) {
        self.cached_digest = OnceLock::new();
    }
    /// Rune's neutral light or dark look ([`Kit::neutral`]'s tokens), for apps without a kit.
    pub fn neutral(dark: bool) -> MarkdownStyle {
        MarkdownStyle::from_kit(&Kit::neutral(dark))
    }
    /// The standard and active find-match highlight colours resolved on this style (including any
    /// builder overrides), for matching plain-text [`rune::TextHighlight`] ranges to Markdown.
    pub fn find_highlight_colors(&self) -> crate::FindHighlightColors {
        crate::FindHighlightColors {
            bg: self.highlight_bg,
            fg: self.highlight_fg,
            ring: self.highlight_ring,
            current_bg: self.highlight_current_bg,
            current_fg: self.highlight_current_fg,
            current_ring: self.highlight_current_ring,
        }
    }
    /// Width of a single body space in points, used as the gap between an ordered list marker and
    /// its item text.
    pub(super) fn list_marker_space(&self) -> f32 {
        (rune::text::measure("x x", &[], self.body, None).0
            - rune::text::measure("xx", &[], self.body, None).0)
            .max(0.0)
    }
    /// Marker column width and cached space width (when measured) for a list with `count` real
    /// items. Floored at the style's base indent (scaled by [`Kit::text_scale`] via
    /// [`Self::from_kit`]) and widened for ordered lists so the widest marker
    /// (`start + count - 1` followed by `.`) in the tabular-number body font leaves at least one
    /// space before item text.
    pub(super) fn list_column(&self, start: Option<u64>, count: usize, nested: bool) -> (f32, Option<f32>) {
        let base = table::pts(match self.list_nested {
            Some([bullets, numbers]) if nested => if start.is_some() { numbers } else { bullets },
            _ => self.list_indent,
        });
        let Some(start) = start.filter(|_| count > 0) else {
            return (base, None);
        };
        let widest = format!("{}.", start.saturating_add((count - 1) as u64));
        let font = TextStyle { features: table::with_tnum(self.body.features), ..self.body };
        let marker_w = rune::text::measure(&widest, &[], font, None).0;
        let sp = self.list_marker_space();
        // Outside markers right-align with `pr(sp)`, so they need `marker_w + sp`; centred
        // markers split spare width evenly on both sides, so keeping `sp` before item text needs
        // `marker_w + 2 * sp`.
        let pad = if self.list_outside { sp } else { 2.0 * sp };
        (base.max((marker_w + pad).ceil()), Some(sp))
    }

    /// Resolved heading ink colour for heading `level` (1 to 6).
    #[inline]
    pub(super) fn heading_ink(&self, level: u8) -> Color {
        let idx = (level.clamp(1, 6) - 1) as usize;
        self.heading_level_colors[idx]
            .or(self.heading_color)
            .unwrap_or(if level >= 4 { self.muted } else { self.text })
    }

    /// Resolved body font for paragraphs and markers inside lists.
    #[inline]
    pub(super) fn list_body(&self) -> TextStyle {
        match self.list_item_line_height {
            Some(lh) => TextStyle { line_height: lh, ..self.body },
            None => self.body,
        }
    }

    /// Resolved diagram palette, font, and layout limits (for runtime diagram renderers).
    #[inline]
    pub fn diagram_paint(&self) -> &DiagramPaint {
        &self.diagram
    }

    /// Resolved flowchart plain-rectangle and spacing geometry (for runtime diagram renderers).
    #[cfg(feature = "mermaid")]
    #[inline]
    pub fn diagram_flowchart(&self) -> rune_mermaid::FlowchartGeometry {
        self.diagram_flowchart
    }

    /// Rasterisation pixel scale for math rendering (default `2.0`).
    #[inline]
    pub fn math_raster_scale(&self) -> f32 {
        self.math_scale
    }

    /// Horizontal scroll edge-fade width in points for wide blocks.
    #[inline]
    pub fn wide_edge_fade(&self) -> f32 {
        self.wide_fade
    }

    /// Resolved body text style.
    #[inline]
    pub fn body_text_style(&self) -> TextStyle {
        self.body
    }

    /// Resolved base body text ink colour.
    #[inline]
    pub fn base_text_color(&self) -> Color {
        self.text
    }
}

#[cfg(test)]
mod css_parity_tests;
#[cfg(test)]
mod list_marker_tests;
#[cfg(test)]
mod roles_tests;
