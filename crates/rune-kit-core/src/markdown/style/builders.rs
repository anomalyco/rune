//! Builder setters on [`MarkdownStyle`].

use super::*;

macro_rules! style_setters {
    () => {};
    ($(#[$m:meta])* [set] $f:ident($p:ident: $T:ty) => $($path:ident).+; $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$($path).+ = $p; self.invalidate_digest(); self }
        style_setters!($($rest)*);
    };
    ($(#[$m:meta])* [some] $f:ident($p:ident: $T:ty) => $($path:ident).+; $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$($path).+ = Some($p); self.invalidate_digest(); self }
        style_setters!($($rest)*);
    };
    ($(#[$m:meta])* [pts] $f:ident($p:ident: f32) => $($path:ident).+; $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self, $p: f32) -> Self { self.$($path).+ = crate::markdown::table::pts($p); self.invalidate_digest(); self }
        style_setters!($($rest)*);
    };
    ($(#[$m:meta])* [pos] $f:ident($p:ident: f32) => $($path:ident).+; $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self, $p: f32) -> Self { self.$($path).+ = ($p.is_finite() && $p > 0.0).then_some($p); self.invalidate_digest(); self }
        style_setters!($($rest)*);
    };
    ($(#[$m:meta])* [margin] $f:ident($a:ident: f32, $b:ident: f32) => $($path:ident).+; $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self, $a: f32, $b: f32) -> Self { self.$($path).+ = [crate::markdown::table::pts($a), crate::markdown::table::pts($b)]; self.invalidate_digest(); self }
        style_setters!($($rest)*);
    };
    ($(#[$m:meta])* [pair] $f:ident($a:ident: $A:ty, $b:ident: $B:ty) => ($($pa:ident).+, $($pb:ident).+); $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self, $a: $A, $b: $B) -> Self { self.$($pa).+ = $a; self.$($pb).+ = $b; self.invalidate_digest(); self }
        style_setters!($($rest)*);
    };
    ($(#[$m:meta])* [triple] $f:ident($a:ident: $A:ty, $b:ident: $B:ty, $c:ident: $C:ty) => ($($pa:ident).+, $($pb:ident).+, $($pc:ident).+); $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self, $a: $A, $b: $B, $c: $C) -> Self { self.$($pa).+ = $a; self.$($pb).+ = $b; self.$($pc).+ = $c; self.invalidate_digest(); self }
        style_setters!($($rest)*);
    };
    ($(#[$m:meta])* [val] $f:ident($($p:ident: $T:ty),+) => $($path:ident).+ = $e:expr; $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self, $($p: $T),+) -> Self { self.$($path).+ = $e; self.invalidate_digest(); self }
        style_setters!($($rest)*);
    };
}

fn set_heading<T: Copy>(slots: &mut [T; 6], level: u8, v: T) {
    let i = (level.clamp(1, 6) - 1) as usize;
    slots[i] = v;
    if i == 2 {
        slots[3..6].fill(v);
    } else if i == 3 {
        slots[4..6].fill(v);
    }
}

impl MarkdownStyle {
    style_setters! {
        /// Body, heading (levels 1 to 3 and the muted level 4+) and emphasis colour.
        [set] text(c: Color) => text;
        /// Level 4+ headings and list markers.
        [set] muted(c: Color) => muted;
        [set] link_underline(c: Color) => link_underline;
        /// The chip behind inline code.
        [set] inline_code_bg(c: Color) => code_bg;
        /// Inline code's text colour (the surrounding text's colour by default); code spans inside
        /// links and [`Markdown::code_link`] spans keep their link colour.
        ///
        /// ```no_run
        /// # use rune_kit_core::{Kit, MarkdownStyle};
        /// # let k = Kit::neutral(false);
        /// let _s = MarkdownStyle::from_kit(&k).inline_code_bg(k.c.text_accent.alpha(0.12)).inline_code_text(k.c.text_accent);
        /// ```
        [some] inline_code_text(c: Color) => inline_code_text;
        [pair] code_block(fill: Color, border: Color) => (code_block_fill, code_block_border);
        /// Room (x, y) inside a code block's frame; 12 by 12 by default.
        [val] code_block_padding(x: f32, y: f32) => code_block_pad = [crate::markdown::table::pts(x), crate::markdown::table::pts(y)];
        /// Corner radius in points of fenced code and diff cards (6 by default; 0 for square corners).
        ///
        /// ```no_run
        /// # use rune_kit_core::MarkdownStyle;
        /// let _s = MarkdownStyle::neutral(false).code_block_radius(0.0);
        /// ```
        [pts] code_block_radius(radius: f32) => code_block_radius;
        /// Corner radius in points of a table's outer outline or frame (6 by default; 0 for square
        /// corners). Leaves any inner [`Self::table_body`] card radius unchanged.
        ///
        /// ```no_run
        /// # use rune_kit_core::MarkdownStyle;
        /// let _s = MarkdownStyle::neutral(false).table_radius(0.0);
        /// ```
        [pts] table_radius(radius: f32) => table_radius;
        /// Horizontal scroll bar style for fenced code blocks under [`Markdown::scroll_wide`]
        /// (none by default). The style is oriented horizontally via
        /// [`crate::ScrollBarStyle::horizontal`] when attached; toggling code wrap keeps the
        /// scroll-area wrapper so selection stays intact.
        ///
        /// ```no_run
        /// # use rune_kit_core::{MarkdownStyle, ScrollBarStyle};
        /// let _s = MarkdownStyle::neutral(false).code_scroll_bar(ScrollBarStyle::neutral(false));
        /// ```
        [some] code_scroll_bar(style: crate::ScrollBarStyle) => code_bar;
        [set] quote_rule(c: Color) => quote_rule;
        /// Rule and title colours for GitHub alerts, in order: note, tip, important, warning, caution.
        [set] alert_colors(colors: [Color; 5]) => alert_colors;
        /// The colour of a link under the pointer, underlined in it (the link colour by default).
        [some] link_hover(c: Color) => link_hover;
        /// Code blocks' text where the highlighter leaves it uncoloured (the body text colour by
        /// default).
        [some] code_block_text(c: Color) => code_text;
        /// The text of plain-text code blocks: a fence with no language, or `text`, `txt`, `plain`
        /// or `plaintext` (`code_block_text`'s colour by default).
        [some] plain_code_text(c: Color) => plain_code_text;
        /// Fences in a shell language (`bash`, `sh`, `shell`, `zsh`, `fish`, `console`,
        /// `terminal`) on `fill` with a `border`, their text all in `text` with no syntax colours,
        /// as a web page that styles a command apart from code.
        [val] shell_code(fill: Color, border: Color, text: Color) => shell = Some(ShellLook { fill, border, text });
        /// List markers end where the item's text starts, numbers and bullets alike, as CSS's
        /// `list-style-position: outside` puts them, rather than centred in the marker column.
        [set] list_markers_outside(on: bool) => list_outside;
        /// Bullet shapes for unordered lists at nesting levels 1, 2 and 3+
        /// (`[ListMarker::Disc; 3]` by default).
        [set] list_marker_shapes(shapes: [ListMarker; 3]) => list_marker_shapes;
        /// The marker column of a list inside a list item: `bullets` for bulleted lists and
        /// `numbers` for numbered ones (the top level's [`Self::list`] indent by default).
        [val] list_nested_indent(bullets: f32, numbers: f32) => list_nested = Some([crate::markdown::table::pts(bullets), crate::markdown::table::pts(numbers)]);
        [set] rule(c: Color) => rule;
        /// Paragraphs, list items and list markers.
        [set] body_font(f: TextStyle) => body;
        /// Heading text colour for all levels (levels 1 to 3 take [`Self::text`] and level 4+ take
        /// [`Self::muted`] by default).
        ///
        /// ```no_run
        /// # use rune_kit_core::{Kit, MarkdownStyle};
        /// # let k = Kit::neutral(false);
        /// let _s = MarkdownStyle::from_kit(&k).heading_color(k.c.text_accent);
        /// ```
        [some] heading_color(c: Color) => heading_color;
        /// Whether a heading that opens the document keeps its top margin (`false` by default,
        /// giving the first block 0 top margin).
        ///
        /// ```no_run
        /// # use rune_kit_core::MarkdownStyle;
        /// let _s = MarkdownStyle::neutral(false).lead_heading_margin(true);
        /// ```
        [set] lead_heading_margin(on: bool) => lead_heading_margin;
        /// Line height in points for paragraphs inside lists (and their list markers / task
        /// checkboxes), leaving top-level and quote paragraphs at [`Self::body_font`]'s line height.
        /// Non-finite or non-positive values restore the body line height.
        ///
        /// ```no_run
        /// # use rune_kit_core::MarkdownStyle;
        /// let _s = MarkdownStyle::neutral(false).list_item_line_height(20.0);
        /// ```
        [pos] list_item_line_height(lh: f32) => list_item_line_height;
        /// Background chip behind inline code turned into a link by [`Markdown::code_link`] (none
        /// by default). Uses [`Self::inline_code_pad`] horizontally, `vpad` vertically, and corner
        /// radius `radius` in points (negative or non-finite values clamp to `0.0`).
        ///
        /// ```no_run
        /// # use rune_kit_core::{Kit, MarkdownStyle};
        /// # let k = Kit::neutral(false);
        /// let _s = MarkdownStyle::from_kit(&k).linked_code_chip(k.c.text_accent.alpha(0.12), 1.0, 4.0);
        /// ```
        [val] linked_code_chip(fill: Color, vpad: f32, radius: f32) => linked_code_chip = Some(LinkedCodeChip { fill, vpad: crate::markdown::table::pts(vpad), radius: crate::markdown::table::pts(radius) });
        /// Code blocks and diffs. Inline code is set in the app's mono slot, so keep this on
        /// `Family::Mono` for the two to match; for the platform's monospaced font (SF Mono) in
        /// both, name `ui-monospace` in the mono slot of `AppSpec::families`.
        [set] code_block_font(f: TextStyle) => code_block;
        /// Room in points between inline code and the edges of its chip. Up to twice a narrow
        /// space's width; what's left of it is the gap between the chip and the text around it.
        [pts] inline_code_pad(pad: f32) => inline_code_pad;
        /// Whether hyphenated names inside inline code (such as `` `cargo-mutants` ``) stay on one
        /// line instead of splitting after a hyphen (off by default). Spaces inside inline code
        /// still break, and a name wider than its whole line still wraps so it does not overflow
        /// the column. Applies in paragraphs, headings, lists, quotes and tables.
        ///
        /// ```no_run
        /// # use rune_kit_core::MarkdownStyle;
        /// let _s = MarkdownStyle::neutral(false).inline_code_keep_hyphens(true);
        /// ```
        [set] inline_code_keep_hyphens(on: bool) => inline_code_keep_hyphens;
        /// Whether closed, unlinked inline code spans that name only a keyboard shortcut
        /// (`` `⌘⇧K` ``, `` `⌥⌘K` ``, `` `⌘⏎` ``, `` `Esc` ``, `` `Ctrl+Shift+P` ``) render as
        /// inline keycap chips while keeping their authored text on copy (`true` by default).
        [set] shortcut_keycaps(on: bool) => shortcut_keycaps;
        /// Strong (`**bold**`) text colour (the surrounding text's colour by default); links inside or
        /// around strong spans keep their link colour, and [`Self::inline_code_text`] or
        /// [`Markdown::code_link`] keep theirs.
        ///
        /// ```no_run
        /// # use rune_kit_core::{Kit, MarkdownStyle};
        /// # let k = Kit::neutral(false);
        /// let _s = MarkdownStyle::from_kit(&k).strong_weight(400.0).strong_color(k.c.text_accent);
        /// ```
        [some] strong_color(c: Color) => strong_color;
        /// Emphasis (`*italic*`) text colour (the surrounding text's colour by default); links
        /// inside or around emphasis spans keep their link colour, and [`Self::inline_code_text`]
        /// or [`Markdown::code_link`] keep theirs.
        ///
        /// ```no_run
        /// # use rune_kit_core::{Kit, MarkdownStyle};
        /// # let k = Kit::neutral(false);
        /// let _s = MarkdownStyle::from_kit(&k).emphasis_color(k.c.text_accent);
        /// ```
        [some] emphasis_color(c: Color) => emphasis_color;
        /// Unordered list bullet marker colour — both centred `•` markers and
        /// [`Self::list_markers_outside`] discs ([`Self::muted`] by default).
        ///
        /// ```no_run
        /// # use rune_kit_core::{Kit, MarkdownStyle};
        /// # let k = Kit::neutral(false);
        /// let _s = MarkdownStyle::from_kit(&k).list_bullet_color(k.c.text_accent);
        /// ```
        [some] list_bullet_color(c: Color) => list_bullet_color;
        /// Ordered list number marker colour ([`Self::muted`] by default).
        ///
        /// ```no_run
        /// # use rune_kit_core::{Kit, MarkdownStyle};
        /// # let k = Kit::neutral(false);
        /// let _s = MarkdownStyle::from_kit(&k).list_number_color(k.c.text_accent);
        /// ```
        [some] list_number_color(c: Color) => list_number_color;
    }
    style_setters! {
        /// The width of the column the document lays out in, when the app knows it. With
        /// [`Markdown::scroll_wide`], tables then size their columns as a browser's automatic table
        /// layout does: in proportion to their content when it fits, between their narrowest and
        /// widest when it nearly does, and at their narrowest (each column's longest word), scrolling
        /// sideways, when even that is wider than the text. Lists and quotes take their indent off it.
        [pos] text_width(points: f32) => text_width;
        /// Caps top-level prose blocks (paragraphs, headings, lists and quotes) at `points` wide while
        /// code blocks, diffs, diagrams, tables, images and rules keep the full column (unless
        /// [`Self::prose_center`] is enabled, which caps non-table top-level blocks to the measure too).
        /// Non-finite or non-positive values clear the cap (off by default).
        ///
        /// ```no_run
        /// # use rune_kit_core::MarkdownStyle;
        /// let _s = MarkdownStyle::neutral(false).prose_width(480.0);
        /// ```
        [pos] prose_width(points: f32) => prose_width;
        /// Whether top-level blocks that [`Self::prose_width`] caps stay centred in the wider column
        /// (off by default: they align to the column's start edge). Does nothing without a
        /// `prose_width`. Under [`Self::table_full_width`]`(true)` a table narrower than the prose
        /// width keeps the prose width, so it lines up with the paragraphs above and below; under the
        /// default `table_full_width(false)` it is as wide as its content and, with a known
        /// [`Self::text_width`], starts at the prose width's start edge. Either way, a table wider
        /// than the prose width widens its columns toward the full column and breaks out evenly on
        /// both sides, scrolling with [`Self::table_fade`] only when even its narrowest columns do
        /// not fit. Only top-level tables centre or break out: one in a quote or list stays
        /// at its indent, inside the measure that caps the quote or list.
        ///
        /// ```no_run
        /// # use rune_kit_core::MarkdownStyle;
        /// let _s = MarkdownStyle::neutral(false).prose_width(696.0).prose_center(true);
        /// ```
        [set] prose_center(on: bool) => prose_center;
        /// Under [`Self::prose_center`], whether top-level code blocks, diffs, diagrams, images and
        /// rules keep the full column instead of being capped at [`Self::prose_width`] (off by
        /// default). Top-level paragraphs, headings, lists and quotes remain centred at
        /// `prose_width`, and a top-level image narrower than the column is centred in it. Inside a
        /// top-level list or quote, images, tables and diagrams start at their indent and can run
        /// to the end of the column, while text and code stay within `prose_width` (and under
        /// [`Self::prose_text_width`], only the text is held to the narrower width while code can
        /// use the whole `prose_width`). Does nothing without `prose_center` and `prose_width`.
        ///
        /// ```no_run
        /// # use rune_kit_core::MarkdownStyle;
        /// let _s = MarkdownStyle::neutral(false).prose_width(760.0).prose_center(true).prose_center_wide_blocks(true);
        /// ```
        [set] prose_center_wide_blocks(on: bool) => prose_center_wide_blocks;
        /// Under [`Self::prose_center`], caps paragraphs, headings, lists and quotes at `points` wide
        /// from the start edge of the centred [`Self::prose_width`], while other top-level blocks keep
        /// using the whole `prose_width`. Blocks inside a list or quote stay inside `points`. Does
        /// nothing without `prose_center` and `prose_width`, or when it is wider than `prose_width`.
        /// Non-finite or non-positive values clear the cap (off by default).
        ///
        /// ```no_run
        /// # use rune_kit_core::MarkdownStyle;
        /// let _s = MarkdownStyle::neutral(false).prose_width(696.0).prose_center(true).prose_text_width(560.0);
        /// ```
        [pos] prose_text_width(points: f32) => prose_text_width;
        /// Under [`Self::prose_center`] with a known [`Self::text_width`], whether a top-level table
        /// narrower than the prose width hangs its frame and first-column padding into the start
        /// gutter, so the text in its first column lines up with the prose above and below instead
        /// of its border (off by default: the border lines up). Tables as wide as the prose width or
        /// wider are centred either way.
        ///
        /// ```no_run
        /// # use rune_kit_core::MarkdownStyle;
        /// let _s = MarkdownStyle::neutral(false).prose_width(696.0).prose_center(true).table_hang_text(true);
        /// ```
        [set] table_hang_text(on: bool) => table_hang_text;
        /// How far the sides of a code block that scrolls sideways ([`Markdown::scroll_wide`]) fade
        /// out, in points: 12 by default, 0 for a hard edge as a web page's `overflow: auto` clips.
        [pts] wide_fade(points: f32) => wide_fade;
        /// How far the sides of a table that scrolls sideways ([`Markdown::scroll_wide`] with
        /// [`Self::text_width`]) fade out, in points: 24 by default, 0 for a hard edge as a web
        /// page's `overflow: auto` clips. An edge fades only while the table has content hidden under
        /// it, so a table that fits never fades.
        ///
        /// ```no_run
        /// # use rune_kit_core::MarkdownStyle;
        /// let _s = MarkdownStyle::neutral(false).table_fade(0.0);
        /// ```
        [pts] table_fade(points: f32) => table_fade;
        /// Rasterisation pixel scale for display math fences (`math` feature): 2.0 by default; set to
        /// the window's device scale factor for 1:1 physical pixels on 1x, 1.5x and HiDPI screens.
        [val] math_scale(scale: f32) => math_scale = if scale.is_finite() { scale.clamp(1.0, 3.0) } else { 2.0 };
        /// The space above and below a paragraph (0 and 12 points by default), collapsed with a
        /// neighbour's margin. List-item paragraphs keep their own spacing.
        ///
        /// ```no_run
        /// # use rune_kit_core::MarkdownStyle;
        /// let _s = MarkdownStyle::neutral(false).paragraph_margin(0.0, 8.0);
        /// ```
        [margin] paragraph_margin(top: f32, bottom: f32) => paragraph_margin;
        /// The space above and below a block image (24 and 24 points by default), collapsed with a
        /// neighbour's margin.
        ///
        /// ```no_run
        /// # use rune_kit_core::MarkdownStyle;
        /// let _s = MarkdownStyle::neutral(false).image_margin(12.0, 12.0);
        /// ```
        [margin] image_margin(top: f32, bottom: f32) => image_margin;
        /// The space above and below a code block, a diff and a diagram (12 and 24 points by
        /// default). Like the other blocks' margins, it collapses with the space a neighbour wants,
        /// taking the larger.
        [margin] code_margin(top: f32, bottom: f32) => code_margin;
        /// The tints behind a diff's added and removed lines (full width).
        [pair] diff(added: Color, removed: Color) => (diff_add, diff_remove);
        /// The text colours of a diff's added and removed lines (the body text colour by default).
        [pair] diff_text(added: Color, removed: Color) => (diff_add_text, diff_remove_text);
        /// The text colour of a diff's `@@` hunk headers and file header lines.
        [set] diff_hunk(c: Color) => diff_hunk;
        /// Every token colour at once (by default [`SyntaxTheme::from_kit`]).
        [set] syntax_theme(theme: SyntaxTheme) => syntax;
        /// Whether code blocks are coloured (on by default): fences in a language the highlighter
        /// knows (see [`Markdown::highlight`]). Built-in colouring requires the default `syntax`
        /// feature; when `syntax` is disabled without a custom highlighter, this is a no-op and
        /// code blocks draw as plain monospace text. Off, every code block draws in the text colour.
        [set] syntax_highlight(on: bool) => highlight;
        /// The highlight of [`Markdown::selectable`] text (the kit's field selection by default).
        [set] selection(c: Color) => selection;
        /// Diagram nodes (and sequence participants): their fill and outline, and the colour of
        /// edges, arrows and lifelines.
        [triple] diagram(node_fill: Color, node_border: Color, line: Color) => (diagram.node_fill, diagram.node_border, diagram.line);
        /// The card a diagram sits on, and the tint behind flowchart subgraphs. Keep `fill` opaque:
        /// translucent lines and outlines are flattened over it so they don't brighten where they
        /// overlap. For no card, pass the colour behind the diagram with a clear `border`.
        [triple] diagram_surface(fill: Color, border: Color, subgraph: Color) => (diagram.surface, diagram.surface_border, diagram.cluster_fill);
        /// Sequence diagram notes.
        [pair] diagram_note(fill: Color, border: Color) => (diagram.note_fill, diagram.note_border);
        /// The font of diagram labels (13 points of the body face by default).
        [set] diagram_font(f: TextStyle) => diagram.font;
        /// Maximum parsed Mermaid items (nodes, edges, subgraphs) before a fence falls back to its
        /// source block (400 by default, clamped to `1..=1_500`). Directives cannot raise this cap.
        ///
        /// ```no_run
        /// # use rune_kit_core::MarkdownStyle;
        /// let _s = MarkdownStyle::neutral(false).diagram_max_items(1_000);
        /// ```
        [val] diagram_max_items(limit: usize) => diagram.max_items = limit.clamp(1, MAX_DIAGRAM_ITEMS);
        /// What lights up while the pointer is over a flowchart or state diagram node: its edges and
        /// their labels in `color` (the text colour by default; transparent turns it off), and with
        /// `neighbours` its outline and the outlines of the nodes they reach. Pointing at an edge or
        /// its label lights that edge and its label.
        [pair] diagram_hover(color: Color, neighbours: bool) => (diagram.hover, diagram.hover_neighbours);
        /// Background fill of standard [`Markdown::highlights`] matches.
        [set] highlight_bg(c: Color) => highlight_bg;
        /// Optional glyph foreground colour of standard [`Markdown::highlights`] matches.
        [set] highlight_fg(c: Option<Color>) => highlight_fg;
        /// Optional inset border ring `(color, width_pt)` of standard [`Markdown::highlights`] matches.
        [set] highlight_ring(ring: Option<(Color, f32)>) => highlight_ring;
        /// Background fill of [`Highlight::current`] matches.
        [set] highlight_current_bg(c: Color) => highlight_current_bg;
        /// Optional glyph foreground colour of [`Highlight::current`] matches.
        [set] highlight_current_fg(c: Option<Color>) => highlight_current_fg;
        /// Optional inset border ring `(color, width_pt)` of [`Highlight::current`] matches.
        [set] highlight_current_ring(ring: Option<(Color, f32)>) => highlight_current_ring;
    }
    /// Link text; the underline is the same colour at 40% unless set with [`Self::link_underline`].
    pub fn link(mut self, c: Color) -> Self {
        self.accent = c;
        self.link_underline = c.alpha(0.4);
        self.invalidate_digest();
        self
    }
    /// The column a list's markers sit centred in (32 by default), and the gap between its
    /// items (4).
    pub fn list(mut self, indent: f32, gap: f32) -> Self {
        self.list_indent = crate::markdown::table::pts(indent);
        self.list_gap = crate::markdown::table::pts(gap);
        self.invalidate_digest();
        self
    }
    /// Inline code's size as a multiple of the surrounding text, and its weight (the family is
    /// always the mono slot's).
    pub fn inline_code_font(mut self, scale: f32, weight: f32) -> Self {
        if scale.is_finite() && scale > 0.0 {
            self.inline_code_scale = scale;
            self.invalidate_digest();
        }
        if weight.is_finite() && weight > 0.0 {
            self.inline_code_weight = weight;
            self.invalidate_digest();
        }
        self
    }
    pub fn strong_weight(mut self, w: f32) -> Self {
        if w.is_finite() && w > 0.0 {
            self.strong_weight = w;
            self.invalidate_digest();
        }
        self
    }
    /// The widest a diagram draws, in points (680 by default). A left-to-right flowchart that
    /// would have to shrink below 78% to fit is laid out top-down instead, when that comes out
    /// narrower; anything still wider is drawn smaller, down to 60%.
    pub fn diagram_max_width(mut self, points: f32) -> Self {
        if points.is_finite() {
            self.diagram.max_width = points.max(120.0);
            self.invalidate_digest();
        }
        self
    }
    /// The least a diagram wider than [`Self::diagram_max_width`] shrinks to (0.75 by default).
    /// Past it, the card shows the middle and its sides fade out. `0.0` always fits the whole
    /// diagram in, however small that draws it.
    pub fn diagram_min_scale(mut self, k: f32) -> Self {
        if k.is_finite() {
            self.diagram.min_scale = k.clamp(0.0, 1.0);
            self.invalidate_digest();
        }
        self
    }
    /// A block quote's rule, `width` points wide in `rule`, `pad` points before its text, and
    /// the text's colour (2, 12 and the body text colour by default).
    pub fn quote(mut self, rule: Color, width: f32, pad: f32, text: Color) -> Self {
        self.quote_rule = rule;
        self.quote = QuoteLook {
            width: crate::markdown::table::pts(width),
            pad: crate::markdown::table::pts(pad),
            text: Some(text),
        };
        self.invalidate_digest();
        self
    }
    /// Heading text colour for a single heading `level` (1 to 6; out-of-range values clamp to
    /// `1..=6`), overriding [`Self::heading_color`] and the default `text`/`muted` colours for
    /// that level alone.
    ///
    /// ```no_run
    /// # use rune_kit_core::{Kit, MarkdownStyle};
    /// # let k = Kit::neutral(false);
    /// let _s = MarkdownStyle::from_kit(&k).heading_level_color(1, k.c.text_accent);
    /// ```
    pub fn heading_level_color(mut self, level: u8, c: Color) -> Self {
        let i = (level.clamp(1, 6) - 1) as usize;
        self.heading_level_colors[i] = Some(c);
        self.invalidate_digest();
        self
    }
    /// A 1 pt bottom rule in `color` drawn `pad` points below headings of `level` (1 to 6;
    /// out-of-range values clamp to `1..=6`), matching CSS `border-bottom` + `padding-bottom`.
    /// Negative or non-finite `pad` clamps to `0.0`.
    ///
    /// ```no_run
    /// # use rune_kit_core::{Kit, MarkdownStyle};
    /// # let k = Kit::neutral(false);
    /// let _s = MarkdownStyle::from_kit(&k).heading_rule(1, k.c.border_base, 6.0);
    /// ```
    pub fn heading_rule(mut self, level: u8, color: Color, pad: f32) -> Self {
        let i = (level.clamp(1, 6) - 1) as usize;
        self.heading_rule[i] = Some((color, crate::markdown::table::pts(pad)));
        self.invalidate_digest();
        self
    }
    /// The font of heading `level` (1 to 6; out-of-range values clamp to `1..=6`). Level 3 sets
    /// levels 4 through 6 too, and level 4 sets levels 5 and 6, so styles that configure levels
    /// 1 to 3 or 1 to 4 cascade cleanly while levels 5 and 6 can be overridden independently.
    pub fn heading_font(mut self, level: u8, f: TextStyle) -> Self {
        set_heading(&mut self.headings, level, f);
        self.invalidate_digest();
        self
    }
    /// The space above and below heading `level` (1 to 6; out-of-range values clamp to `1..=6`).
    /// Defaults are (28, 12), (24, 10), and (20, 8) for 3+; level 3 cascades to 4 through 6 and
    /// level 4 cascades to 5 and 6, matching [`Self::heading_font`].
    ///
    /// ```no_run
    /// # use rune_kit_core::MarkdownStyle;
    /// let _s = MarkdownStyle::neutral(false).heading_margin(1, 16.0, 8.0);
    /// ```
    pub fn heading_margin(mut self, level: u8, top: f32, bottom: f32) -> Self {
        set_heading(
            &mut self.heading_margin,
            level,
            [crate::markdown::table::pts(top), crate::markdown::table::pts(bottom)],
        );
        self.invalidate_digest();
        self
    }
    /// Tints added and removed lines' text `amount` (0 to 1) of the way toward the theme's green
    /// and red, from the text colour set so far; around 0.5 reads clearly in both themes.
    pub fn diff_text_tint(mut self, amount: f32) -> Self {
        if !amount.is_finite() {
            return self;
        }
        let t = amount.clamp(0.0, 1.0);
        self.diff_add_text = tint(self.text, self.diff_hues[0], t);
        self.diff_remove_text = tint(self.text, self.diff_hues[1], t);
        self.invalidate_digest();
        self
    }
    /// The colour of one kind of token in highlighted code blocks.
    pub fn syntax(mut self, kind: Syntax, c: Color) -> Self {
        self.syntax = self.syntax.with(kind, c);
        self.invalidate_digest();
        self
    }
}

#[cfg(feature = "mermaid")]
impl MarkdownStyle {
    /// Plain-rectangle sizing, corner radius, and node/rank spacing for Mermaid flowcharts
    /// ([`rune_mermaid::FlowchartGeometry::default`] by default). Other node shapes and diagram
    /// types are unchanged.
    ///
    /// ```no_run
    /// # use rune_kit_core::MarkdownStyle;
    /// # use rune_kit_core::mermaid::FlowchartGeometry;
    /// let _s = MarkdownStyle::neutral(false).diagram_flowchart_geometry(
    ///     FlowchartGeometry::default().rect_min_size([120.0, 28.0]).rect_radius(6.0),
    /// );
    /// ```
    pub fn diagram_flowchart_geometry(
        mut self,
        geometry: rune_mermaid::FlowchartGeometry,
    ) -> Self {
        self.diagram_flowchart = geometry;
        self.invalidate_digest();
        self
    }
}
