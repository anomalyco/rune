//! Builder setters on [`MarkdownStyle`].

use super::*;

impl MarkdownStyle {
    /// Body, heading (levels 1 to 3 and the muted level 4+) and emphasis colour.
    pub fn text(mut self, c: Color) -> Self {
        self.text = c;
        self
    }
    /// Level 4+ headings and list markers.
    pub fn muted(mut self, c: Color) -> Self {
        self.muted = c;
        self
    }
    /// Link text; the underline is the same colour at 40% unless set with [`Self::link_underline`].
    pub fn link(mut self, c: Color) -> Self {
        self.accent = c;
        self.link_underline = c.alpha(0.4);
        self
    }
    pub fn link_underline(mut self, c: Color) -> Self {
        self.link_underline = c;
        self
    }
    /// The chip behind inline code.
    pub fn inline_code_bg(mut self, c: Color) -> Self {
        self.code_bg = c;
        self
    }
    /// Inline code's text colour (the surrounding text's colour by default); code spans inside
    /// links and [`Markdown::code_link`] spans keep their link colour.
    ///
    /// ```no_run
    /// # use rune_kit::{Kit, MarkdownStyle};
    /// # let k = Kit::neutral(false);
    /// let _s = MarkdownStyle::from_kit(&k).inline_code_bg(k.c.text_accent.alpha(0.12)).inline_code_text(k.c.text_accent);
    /// ```
    pub fn inline_code_text(mut self, c: Color) -> Self {
        self.inline_code_text = Some(c);
        self
    }
    pub fn code_block(mut self, fill: Color, border: Color) -> Self {
        self.code_block_fill = fill;
        self.code_block_border = border;
        self
    }
    /// Room (x, y) inside a code block's frame; 12 by 12 by default.
    pub fn code_block_padding(mut self, x: f32, y: f32) -> Self {
        self.code_block_pad = [x, y];
        self
    }
    /// Corner radius in points of fenced code and diff cards (6 by default; 0 for square corners).
    ///
    /// ```no_run
    /// # use rune_kit::MarkdownStyle;
    /// let _s = MarkdownStyle::neutral(false).code_block_radius(0.0);
    /// ```
    pub fn code_block_radius(mut self, radius: f32) -> Self {
        self.code_block_radius = crate::markdown::table::pts(radius);
        self
    }
    /// The column a list's markers sit centred in (32 by default), and the gap between its
    /// items (4).
    pub fn list(mut self, indent: f32, gap: f32) -> Self {
        self.list_indent = indent;
        self.list_gap = gap;
        self
    }
    pub fn quote_rule(mut self, c: Color) -> Self {
        self.quote_rule = c;
        self
    }
    /// A block quote's rule, `width` points wide in `rule`, `pad` points before its text, and
    /// the text's colour (2, 12 and the body text colour by default).
    pub fn quote(mut self, rule: Color, width: f32, pad: f32, text: Color) -> Self {
        self.quote_rule = rule;
        self.quote = QuoteLook { width: width.max(0.0), pad: pad.max(0.0), text: Some(text) };
        self
    }
    /// The colour of a link under the pointer, underlined in it (the link colour by default).
    pub fn link_hover(mut self, c: Color) -> Self {
        self.link_hover = Some(c);
        self
    }
    /// Code blocks' text where the highlighter leaves it uncoloured (the body text colour by
    /// default).
    pub fn code_block_text(mut self, c: Color) -> Self {
        self.code_text = Some(c);
        self
    }
    /// The text of plain-text code blocks: a fence with no language, or `text`, `txt`, `plain`
    /// or `plaintext` (`code_block_text`'s colour by default).
    pub fn plain_code_text(mut self, c: Color) -> Self {
        self.plain_code_text = Some(c);
        self
    }
    /// Fences in a shell language (`bash`, `sh`, `shell`, `zsh`, `fish`, `console`,
    /// `terminal`) on `fill` with a `border`, their text all in `text` with no syntax colours,
    /// as a web page that styles a command apart from code.
    pub fn shell_code(mut self, fill: Color, border: Color, text: Color) -> Self {
        self.shell = Some(ShellLook { fill, border, text });
        self
    }
    /// List markers end where the item's text starts, numbers and bullets alike, as CSS's
    /// `list-style-position: outside` puts them, rather than centred in the marker column.
    pub fn list_markers_outside(mut self, on: bool) -> Self {
        self.list_outside = on;
        self
    }
    /// The marker column of a list inside a list item: `bullets` for bulleted lists and
    /// `numbers` for numbered ones (the top level's [`Self::list`] indent by default).
    pub fn list_nested_indent(mut self, bullets: f32, numbers: f32) -> Self {
        self.list_nested = Some([bullets.max(0.0), numbers.max(0.0)]);
        self
    }
    pub fn rule(mut self, c: Color) -> Self {
        self.rule = c;
        self
    }
    /// Paragraphs, list items and list markers.
    pub fn body_font(mut self, f: TextStyle) -> Self {
        self.body = f;
        self
    }
    /// The font of heading `level` (1 to 4; level 5 and deeper share 4). Level 3 sets 4 too,
    /// so a style that sets levels 1 to 3 keeps 4 and deeper in level 3's font.
    pub fn heading_font(mut self, level: u8, f: TextStyle) -> Self {
        let i = (level.clamp(1, 4) - 1) as usize;
        self.headings[i] = f;
        if i == 2 {
            self.headings[3] = f;
        }
        self
    }
    /// Heading text colour for all levels (levels 1 to 3 take [`Self::text`] and level 4+ take
    /// [`Self::muted`] by default).
    ///
    /// ```no_run
    /// # use rune_kit::{Kit, MarkdownStyle};
    /// # let k = Kit::neutral(false);
    /// let _s = MarkdownStyle::from_kit(&k).heading_color(k.c.text_accent);
    /// ```
    pub fn heading_color(mut self, c: Color) -> Self {
        self.heading_color = Some(c);
        self
    }
    /// Code blocks and diffs. Inline code is set in the app's mono slot, so keep this on
    /// `Family::Mono` for the two to match; for the platform's monospaced font (SF Mono) in
    /// both, name `ui-monospace` in the mono slot of `AppSpec::families`.
    pub fn code_block_font(mut self, f: TextStyle) -> Self {
        self.code_block = f;
        self
    }
    /// Inline code's size as a multiple of the surrounding text, and its weight (the family is
    /// always the mono slot's).
    pub fn inline_code_font(mut self, scale: f32, weight: f32) -> Self {
        self.inline_code_scale = scale;
        self.inline_code_weight = weight;
        self
    }
    /// Room in points between inline code and the edges of its chip. Up to twice a narrow
    /// space's width; what's left of it is the gap between the chip and the text around it.
    pub fn inline_code_pad(mut self, pad: f32) -> Self {
        self.inline_code_pad = pad;
        self
    }
    /// Whether closed, unlinked inline code spans that name only a keyboard shortcut
    /// (`` `⌘⇧K` ``, `` `⌥⌘K` ``, `` `⌘⏎` ``, `` `Esc` ``, `` `Ctrl+Shift+P` ``) render as
    /// inline keycap chips while keeping their authored text on copy (`true` by default).
    pub fn shortcut_keycaps(mut self, on: bool) -> Self {
        self.shortcut_keycaps = on;
        self
    }
    pub fn strong_weight(mut self, w: f32) -> Self {
        self.strong_weight = w;
        self
    }
    /// Strong (`**bold**`) text colour (the surrounding text's colour by default); links inside or
    /// around strong spans keep their link colour, and [`Self::inline_code_text`] or
    /// [`Markdown::code_link`] keep theirs.
    ///
    /// ```no_run
    /// # use rune_kit::{Kit, MarkdownStyle};
    /// # let k = Kit::neutral(false);
    /// let _s = MarkdownStyle::from_kit(&k).strong_weight(400.0).strong_color(k.c.text_accent);
    /// ```
    pub fn strong_color(mut self, c: Color) -> Self {
        self.strong_color = Some(c);
        self
    }
    /// The width of the column the document lays out in, when the app knows it. With
    /// [`Markdown::scroll_wide`], tables then size their columns as a browser's automatic table
    /// layout does: in proportion to their content when it fits, between their narrowest and
    /// widest when it nearly does, and at their narrowest (each column's longest word), scrolling
    /// sideways, when even that is wider than the text. Lists and quotes take their indent off it.
    pub fn text_width(mut self, points: f32) -> Self {
        self.text_width = (points.is_finite() && points > 0.0).then_some(points);
        self
    }
    /// Caps top-level prose blocks (paragraphs, headings, lists and quotes) at `points` wide while
    /// code blocks, diffs, diagrams, tables, images and rules keep the full column (unless
    /// [`Self::prose_center`] is enabled, which caps non-table top-level blocks to the measure too).
    /// Non-finite or non-positive values clear the cap (off by default).
    ///
    /// ```no_run
    /// # use rune_kit::MarkdownStyle;
    /// let _s = MarkdownStyle::neutral(false).prose_width(480.0);
    /// ```
    pub fn prose_width(mut self, points: f32) -> Self {
        self.prose_width = (points.is_finite() && points > 0.0).then_some(points);
        self
    }
    /// Whether top-level blocks that [`Self::prose_width`] caps stay centred in the wider column
    /// (off by default: they align to the column's start edge). Does nothing without a
    /// `prose_width`. Under [`Self::table_full_width`]`(true)` a table narrower than the prose
    /// width keeps the prose width, so it lines up with the paragraphs above and below; under the
    /// default `table_full_width(false)` it is as wide as its content and centred. Either way, a
    /// table wider than the prose width widens its columns toward the full column and breaks out
    /// evenly on both sides, scrolling with [`Self::table_fade`] only when even its narrowest
    /// columns do not fit. Only top-level tables centre or break out: one in a quote or list stays
    /// at its indent, inside the measure that caps the quote or list.
    ///
    /// ```no_run
    /// # use rune_kit::MarkdownStyle;
    /// let _s = MarkdownStyle::neutral(false).prose_width(696.0).prose_center(true);
    /// ```
    pub fn prose_center(mut self, on: bool) -> Self {
        self.prose_center = on;
        self
    }
    /// How far the sides of a code block that scrolls sideways ([`Markdown::scroll_wide`]) fade
    /// out, in points: 12 by default, 0 for a hard edge as a web page's `overflow: auto` clips.
    pub fn wide_fade(mut self, points: f32) -> Self {
        self.wide_fade = if points.is_finite() { points.max(0.0) } else { 0.0 };
        self
    }
    /// How far the sides of a table that scrolls sideways ([`Markdown::scroll_wide`] with
    /// [`Self::text_width`]) fade out, in points: 24 by default, 0 for a hard edge as a web
    /// page's `overflow: auto` clips. An edge fades only while the table has content hidden under
    /// it, so a table that fits never fades.
    ///
    /// ```no_run
    /// # use rune_kit::MarkdownStyle;
    /// let _s = MarkdownStyle::neutral(false).table_fade(0.0);
    /// ```
    pub fn table_fade(mut self, points: f32) -> Self {
        self.table_fade = if points.is_finite() { points.max(0.0) } else { 0.0 };
        self
    }
    /// Rasterisation pixel scale for display math fences (`math` feature): 2.0 by default; set to
    /// the window's device scale factor for 1:1 physical pixels on 1x, 1.5x and HiDPI screens.
    pub fn math_scale(mut self, scale: f32) -> Self {
        self.math_scale = if scale.is_finite() { scale.clamp(1.0, 3.0) } else { 2.0 };
        self
    }
    /// The space above and below a paragraph (0 and 12 points by default), collapsed with a
    /// neighbour's margin. List-item paragraphs keep their own spacing.
    ///
    /// ```no_run
    /// # use rune_kit::MarkdownStyle;
    /// let _s = MarkdownStyle::neutral(false).paragraph_margin(0.0, 8.0);
    /// ```
    pub fn paragraph_margin(mut self, top: f32, bottom: f32) -> Self {
        self.paragraph_margin = [crate::markdown::table::pts(top), crate::markdown::table::pts(bottom)];
        self
    }
    /// The space above and below heading `level` (1 to 4; level 5 and deeper share 4). Defaults
    /// are (28, 12), (24, 10), and (20, 8) for 3+; level 3 sets 4 too, matching [`Self::heading_font`].
    ///
    /// ```no_run
    /// # use rune_kit::MarkdownStyle;
    /// let _s = MarkdownStyle::neutral(false).heading_margin(1, 16.0, 8.0);
    /// ```
    pub fn heading_margin(mut self, level: u8, top: f32, bottom: f32) -> Self {
        let i = (level.clamp(1, 4) - 1) as usize;
        let pair = [crate::markdown::table::pts(top), crate::markdown::table::pts(bottom)];
        self.heading_margin[i] = pair;
        if i == 2 {
            self.heading_margin[3] = pair;
        }
        self
    }
    /// The space above and below a block image (24 and 24 points by default), collapsed with a
    /// neighbour's margin.
    ///
    /// ```no_run
    /// # use rune_kit::MarkdownStyle;
    /// let _s = MarkdownStyle::neutral(false).image_margin(12.0, 12.0);
    /// ```
    pub fn image_margin(mut self, top: f32, bottom: f32) -> Self {
        self.image_margin = [crate::markdown::table::pts(top), crate::markdown::table::pts(bottom)];
        self
    }
    /// The space above and below a code block, a diff and a diagram (12 and 24 points by
    /// default). Like the other blocks' margins, it collapses with the space a neighbour wants,
    /// taking the larger.
    pub fn code_margin(mut self, top: f32, bottom: f32) -> Self {
        self.code_margin = [crate::markdown::table::pts(top), crate::markdown::table::pts(bottom)];
        self
    }
    /// The tints behind a diff's added and removed lines (full width).
    pub fn diff(mut self, added: Color, removed: Color) -> Self {
        self.diff_add = added;
        self.diff_remove = removed;
        self
    }
    /// The text colours of a diff's added and removed lines (the body text colour by default).
    pub fn diff_text(mut self, added: Color, removed: Color) -> Self {
        self.diff_add_text = added;
        self.diff_remove_text = removed;
        self
    }
    /// Tints added and removed lines' text `amount` (0 to 1) of the way toward the theme's green
    /// and red, from the text colour set so far; around 0.5 reads clearly in both themes.
    pub fn diff_text_tint(mut self, amount: f32) -> Self {
        let t = amount.clamp(0.0, 1.0);
        self.diff_add_text = tint(self.text, self.diff_hues[0], t);
        self.diff_remove_text = tint(self.text, self.diff_hues[1], t);
        self
    }
    /// The text colour of a diff's `@@` hunk headers and file header lines.
    pub fn diff_hunk(mut self, c: Color) -> Self {
        self.diff_hunk = c;
        self
    }
    /// The colour of one kind of token in highlighted code blocks.
    pub fn syntax(mut self, kind: Syntax, c: Color) -> Self {
        self.syntax = self.syntax.with(kind, c);
        self
    }
    /// Every token colour at once (by default [`SyntaxTheme::from_kit`]).
    pub fn syntax_theme(mut self, theme: SyntaxTheme) -> Self {
        self.syntax = theme;
        self
    }
    /// Whether code blocks are coloured (on by default): fences in a language the highlighter
    /// knows (see [`Markdown::highlight`]). Built-in colouring requires the default `syntax`
    /// feature; when `syntax` is disabled without a custom highlighter, this is a no-op and
    /// code blocks draw as plain monospace text. Off, every code block draws in the text colour.
    pub fn syntax_highlight(mut self, on: bool) -> Self {
        self.highlight = on;
        self
    }
    /// The highlight of [`Markdown::selectable`] text (the kit's field selection by default).
    pub fn selection(mut self, c: Color) -> Self {
        self.selection = c;
        self
    }
    /// Diagram nodes (and sequence participants): their fill and outline, and the colour of
    /// edges, arrows and lifelines.
    pub fn diagram(mut self, node_fill: Color, node_border: Color, line: Color) -> Self {
        self.diagram.node_fill = node_fill;
        self.diagram.node_border = node_border;
        self.diagram.line = line;
        self
    }
    /// The card a diagram sits on, and the tint behind flowchart subgraphs. Keep `fill` opaque:
    /// translucent lines and outlines are flattened over it so they don't brighten where they
    /// overlap. For no card, pass the colour behind the diagram with a clear `border`.
    pub fn diagram_surface(mut self, fill: Color, border: Color, subgraph: Color) -> Self {
        self.diagram.surface = fill;
        self.diagram.surface_border = border;
        self.diagram.cluster_fill = subgraph;
        self
    }
    /// Sequence diagram notes.
    pub fn diagram_note(mut self, fill: Color, border: Color) -> Self {
        self.diagram.note_fill = fill;
        self.diagram.note_border = border;
        self
    }
    /// The font of diagram labels (13 points of the body face by default).
    pub fn diagram_font(mut self, f: TextStyle) -> Self {
        self.diagram.font = f;
        self
    }
    /// The widest a diagram draws, in points (680 by default). A left-to-right flowchart that
    /// would have to shrink below 78% to fit is laid out top-down instead, when that comes out
    /// narrower; anything still wider is drawn smaller, down to 60%.
    pub fn diagram_max_width(mut self, points: f32) -> Self {
        self.diagram.max_width = points.max(120.0);
        self
    }
    /// The least a diagram wider than [`Self::diagram_max_width`] shrinks to (0.75 by default).
    /// Past it, the card shows the middle and its sides fade out. `0.0` always fits the whole
    /// diagram in, however small that draws it.
    pub fn diagram_min_scale(mut self, k: f32) -> Self {
        self.diagram.min_scale = k.clamp(0.0, 1.0);
        self
    }
    /// Maximum parsed Mermaid items (nodes, edges, subgraphs) before a fence falls back to its
    /// source block (400 by default, clamped to `1..=1_500`). Directives cannot raise this cap.
    ///
    /// ```no_run
    /// # use rune_kit::MarkdownStyle;
    /// let _s = MarkdownStyle::neutral(false).diagram_max_items(1_000);
    /// ```
    pub fn diagram_max_items(mut self, limit: usize) -> Self {
        self.diagram.max_items = limit.clamp(1, MAX_DIAGRAM_ITEMS);
        self
    }
    /// What lights up while the pointer is over a flowchart or state diagram node: its edges and
    /// their labels in `color` (the text colour by default; transparent turns it off), and with
    /// `neighbours` its outline and the outlines of the nodes they reach. Pointing at an edge or
    /// its label lights that edge and its label.
    pub fn diagram_hover(mut self, color: Color, neighbours: bool) -> Self {
        self.diagram.hover = color;
        self.diagram.hover_neighbours = neighbours;
        self
    }
    /// Background fill of standard [`Markdown::highlights`] matches.
    pub fn highlight_bg(mut self, c: Color) -> Self {
        self.highlight_bg = c;
        self
    }
    /// Optional glyph foreground colour of standard [`Markdown::highlights`] matches.
    pub fn highlight_fg(mut self, c: Option<Color>) -> Self {
        self.highlight_fg = c;
        self
    }
    /// Optional inset border ring `(color, width_pt)` of standard [`Markdown::highlights`] matches.
    pub fn highlight_ring(mut self, ring: Option<(Color, f32)>) -> Self {
        self.highlight_ring = ring;
        self
    }
    /// Background fill of [`Highlight::current`] matches.
    pub fn highlight_current_bg(mut self, c: Color) -> Self {
        self.highlight_current_bg = c;
        self
    }
    /// Optional glyph foreground colour of [`Highlight::current`] matches.
    pub fn highlight_current_fg(mut self, c: Option<Color>) -> Self {
        self.highlight_current_fg = c;
        self
    }
    /// Optional inset border ring `(color, width_pt)` of [`Highlight::current`] matches.
    pub fn highlight_current_ring(mut self, ring: Option<(Color, f32)>) -> Self {
        self.highlight_current_ring = ring;
        self
    }
}
