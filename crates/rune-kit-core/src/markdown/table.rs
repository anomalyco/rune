//! GFM tables: columns sized from their content with [`rune::text::measure`], then shared out by
//! flex growth so every row's cells line up without a grid.

use super::style::{TableBody, TableFrame};
use super::*;

#[cfg(test)]
mod budget_tests;
#[cfg(test)]
mod card_tests;
mod controls;
#[cfg(test)]
mod controls_tests;
mod document;
mod measure;
#[cfg(test)]
mod motion_tests;
mod optimal;
#[cfg(test)]
mod optimal_tests;
mod plan;
#[cfg(test)]
mod plan_tests;
mod rows;
mod window;
#[cfg(test)]
mod window_tests;
use measure::Geometry;
pub(super) use measure::{CodeCellTplCache, auto_layout};
#[cfg(test)]
pub(super) use measure::{start_at_measure, widest_first_widths};
pub use optimal::TableBleed;
pub(super) use optimal::latch::maybe_advance_settled_doc;
pub use plan::TablePlan;
pub(super) use window::{WINDOW_TABLE_MIN_ROWS, estimate_table_row_height};
pub(super) use controls::ActiveTable;
use controls::TableRender;
use rows::Rows;

/// A GFM table. Rows may have fewer cells than there are columns.
///
/// **Tables** size each column to its content. A table that doesn't fit shrinks its columns in
/// proportion to their content (wrapping cell text), down to each column's longest word capped at
/// [`MarkdownStyle::table_min_column`]; past that it clips. With [`Markdown::streaming`] on, the
/// first body row sizes the columns as its text arrives. Later rows count at their newline so
/// earlier rows stay still between newlines. Otherwise every row counts, including one at the
/// end of the text without a newline. A trailing `| a | b |` line is already drawn
/// as the header it is about to become; while streaming, a trailing `| a` line that can't be one
/// yet draws nothing until it is a table or the next line shows it isn't.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Table {
    /// One per column: `:--` and none are `Start`, `:-:` is `Center`, `--:` is `End`.
    pub align: Vec<Align>,
    pub head: Vec<Inline>,
    pub rows: Vec<Vec<Inline>>,
    /// The source ends inside the last row (or the header), so it may still grow.
    pub open: bool,
}

/// A setter's points: zero when negative, NaN or infinite, so a width never goes non-finite.
pub(super) fn pts(x: f32) -> f32 {
    if x.is_finite() { x.max(0.0) } else { 0.0 }
}

/// How a Markdown table narrows its columns when they do not all fit on one line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TableShrink {
    /// Every column narrows in proportion to its content (the default), as a browser's
    /// automatic table layout does.
    #[default]
    Proportional,
    /// Every column takes an equal share of the width; a column whose content needs less keeps
    /// its natural width and leaves the rest to the wider columns, so short columns stay on one
    /// line while prose columns wrap first.
    WidestFirst,
    /// Discrete breakpoint solver with semantic cell classification, balanced bottom-aligned
    /// headers, optical seam padding, and sticky first column on horizontal scroll (requires
    /// [`Markdown::scroll_wide`] and [`MarkdownStyle::text_width`]; falls back to [`Self::WidestFirst`]).
    Optimal,
}

/// Default maximum logical body cells (`visible_rows * cols`) materialized eagerly by a
/// non-windowed GFM table before truncating the remaining rows with a summary line. Windowed
/// tables (`Markdown::windowed(true)`) and [`TablePlan`] virtualize rows on demand instead.
pub(in crate::markdown) const MAX_TABLE_RENDERED_CELLS: usize = 4_096;

/// Flex growth on cells under [`TableShrink::WidestFirst`] with `table_full_width`: a power of
/// two (`2^20`, exact in `bf16`) that swamps the `1.0` total growth of the trailing gaps while
/// any cell can still grow, so gaps receive space only after every cell reaches its natural width.
const WIDEST_FIRST_CELL_GROW: f32 = 1_048_576.0;

/// Layout spring shared by a streaming table's outer frame, body card, rules and cells.
const COL_SPRING: rune::Spring = rune::Spring::new(0.20, 0.0);

fn frame_ring(color: Color) -> rune::Shadow {
    rune::Shadow { spread: 0.5, color, inset: true, ..rune::Shadow::default() }
}

fn outer_motion(e: El, live_cols: bool) -> El {
    if live_cols { e.animate_layout().animated_changes().frame_motion(COL_SPRING) } else { e }
}

fn col_motion(e: El, live_cols: bool) -> El {
    if live_cols { e.reflow_motion(COL_SPRING) } else { e }
}

fn table_root_motion(e: El, live_cols: bool) -> El {
    if live_cols { col_motion(e, true).instant_entrances() } else { e }
}

/// `features` with tabular figures on, interned so the result is `'static` like a
/// [`TextStyle`]'s features (a style has few distinct feature lists).
pub(super) fn with_tnum(features: &'static str) -> &'static str {
    if features.is_empty() {
        return "'tnum' 1";
    }
    if features.contains("tnum") {
        return features;
    }
    rune::TextStyle::new(0.0, 0.0)
        .try_intern_features(&format!("{features}, 'tnum' 1"))
        .map_or("'tnum' 1", |s| s.features)
}

impl MarkdownStyle {
    /// A table's outline and row rules, and its header row's fill.
    pub fn table(mut self, border: Color, header_fill: Color) -> Self {
        self.table_outline = Some(border);
        self.table_frame = None;
        self.table_rule = border;
        self.table_head_fill = header_fill;
        self.invalidate_digest();
        self
    }
    /// The rounded outline around a table, or `None` for none; a rule then runs under the
    /// last row too, as on a web page. A [`Self::table_frame`] draws in its place.
    pub fn table_outline(mut self, outline: Option<Color>) -> Self {
        self.table_outline = outline;
        self.table_frame = None;
        self.invalidate_digest();
        self
    }
    /// The hairline under the header and between rows.
    pub fn table_rules(mut self, c: Color) -> Self {
        self.table_rule = c;
        self.invalidate_digest();
        self
    }
    /// A vertical hairline at the leading edge of every column after the first, the full height of
    /// the row (`None` by default). Takes no layout room, so column widths do not change; in a
    /// right-to-left table it stands on each column's right edge.
    pub fn table_column_rules(mut self, c: Option<Color>) -> Self {
        self.table_col_rule = c;
        self.invalidate_digest();
        self
    }
    /// An overlay drawn over a body row while the pointer is over it (`None` by default), as
    /// CSS's `tbody tr:hover`. The header row never takes it.
    pub fn table_row_hover(mut self, c: Option<Color>) -> Self {
        self.table_row_hover = c;
        self.invalidate_digest();
        self
    }
    /// How columns narrow when a table is wider than its text column
    /// ([`TableShrink::Proportional`] by default).
    pub fn table_shrink(mut self, rule: TableShrink) -> Self {
        self.table_shrink = rule;
        self.invalidate_digest();
        self
    }
    /// The header row's text colour (the body text colour by default).
    pub fn table_header_text(mut self, c: Color) -> Self {
        self.table_head_text = c;
        self.invalidate_digest();
        self
    }
    /// The header row's fill alone (`table` sets it with the border).
    pub fn table_header_fill(mut self, c: Color) -> Self {
        self.table_head_fill = c;
        self.invalidate_digest();
        self
    }
    /// The hairline under the header row, when it should stand out from the row rules, as a
    /// web `th { border-bottom }` in a stronger colour than the `td`s'. The row rule colour
    /// by default.
    pub fn table_header_rule(mut self, c: Color) -> Self {
        self.table_head_rule = Some(c);
        self.invalidate_digest();
        self
    }
    /// The header row's weight (the strong weight by default), for a medium-weight `th` beside
    /// bold `strong` text.
    pub fn table_header_weight(mut self, w: f32) -> Self {
        self.table_head_weight = (w.is_finite() && w > 0.0).then_some(w);
        self.invalidate_digest();
        self
    }
    /// Whether cells set figures at one width (OpenType `tnum`) so numbers line up down a
    /// column. On by default; only digits change.
    pub fn table_tabular_figures(mut self, on: bool) -> Self {
        self.table_tabular = on;
        self.invalidate_digest();
        self
    }
    /// The narrowest a column shrinks to when its longest word is wider (120 points by default).
    pub fn table_min_column(mut self, points: f32) -> Self {
        self.table_min_column = pts(points);
        self.invalidate_digest();
        self
    }
    /// The cells' font (the body font by default). The header takes it at the strong weight,
    /// and inline code scales from its size. A web table at `font-size: 0.93em` is the body
    /// style at 0.93 of its size.
    pub fn table_font(mut self, f: TextStyle) -> Self {
        self.table_font = Some(f);
        self.invalidate_digest();
        self
    }
    /// Each cell's padding: `x` on the left and right, `y` above and below (10 and 6 points by
    /// default).
    pub fn table_cell_padding(mut self, x: f32, y: f32) -> Self {
        self.table_pad = [pts(x), pts(y)];
        self.invalidate_digest();
        self
    }
    /// Whether the first column starts at the table's left edge, with no left padding, so its
    /// text lines up with the paragraphs around it, as a web table whose first cells have
    /// `padding-left: 0`. Off by default.
    pub fn table_flush_left(mut self, on: bool) -> Self {
        self.table_flush_left = on;
        self.invalidate_digest();
        self
    }
    /// Tables that read like a data [`Table`](crate::Table) beside them: its cell font, cell
    /// padding (sized so a one-line row is the data table's row height), rules and muted header
    /// text. The outline, when there is one, takes the rule colour.
    pub fn table_like(mut self, t: &crate::TableStyle) -> Self {
        let pos = |x: f32| (x.is_finite() && x > 0.0).then_some(x);
        let prior = self.table_font;
        let body = self.body;
        let mut font = t.font;
        font.size = pos(font.size)
            .or_else(|| prior.and_then(|f| pos(f.size)))
            .or_else(|| pos(body.size))
            .unwrap_or(13.0);
        font.weight = pos(font.weight)
            .or_else(|| prior.and_then(|f| pos(f.weight)))
            .or_else(|| pos(body.weight))
            .unwrap_or(400.0);
        font.line_height = pos(font.line_height)
            .or_else(|| prior.and_then(|f| pos(f.line_height)))
            .or_else(|| pos(body.line_height))
            .unwrap_or_else(|| {
                let d = font.size * 1.25;
                if d.is_finite() { d } else { font.size }
            });
        if !font.tracking.is_finite() {
            font.tracking = prior
                .map(|f| f.tracking)
                .filter(|&v| v.is_finite())
                .or_else(|| body.tracking.is_finite().then_some(body.tracking))
                .unwrap_or(0.0);
        }
        self.table_font = Some(font);
        self.table_pad = [pts(t.cell_pad), pts((t.row_height - font.line_height) / 2.0)];
        self.table_rule = t.rule;
        self.table_head_text = t.header_text;
        self.table_outline = self.table_outline.map(|_| t.rule);
        self.table_frame = None;
        self.table_body = None;
        self.table_head_pad = None;
        self.invalidate_digest();
        self
    }
    /// A rounded frame around the table in place of the outline: filled `fill`, with a
    /// half-point `ring` drawn inside its edge and `pad` points between the edge and the rows.
    pub fn table_frame(mut self, fill: Color, ring: Color, pad: f32) -> Self {
        self.table_frame = Some(TableFrame { fill, ring, pad: pts(pad) });
        self.invalidate_digest();
        self
    }
    /// The body rows on a card of their own inside the frame: filled `fill`, rounded `radius`,
    /// with `shadows` under it (an elevation, e.g. the kit's `elevation.raised`). The header
    /// then sits on the frame with no fill and no rule under it, and rules run between body
    /// rows only.
    pub fn table_body(mut self, fill: Color, radius: f32, shadows: &[rune::Shadow]) -> Self {
        self.table_body = Some(TableBody { fill, radius: pts(radius), shadows: shadows.to_vec() });
        self.invalidate_digest();
        self
    }
    /// The header cells' padding, `x` on the left and right and `y` above and below (the body
    /// cells' [`Self::table_cell_padding`] by default).
    pub fn table_header_pad(mut self, x: f32, y: f32) -> Self {
        self.table_head_pad = Some([pts(x), pts(y)]);
        self.invalidate_digest();
        self
    }
    /// Whether a table fills the text's width (a web table's `width: 100%`), the extra space
    /// shared out to columns in proportion to their content. Off by default: a narrow table is
    /// as wide as its content. A table wider than the text shrinks or scrolls either way.
    pub fn table_full_width(mut self, on: bool) -> Self {
        self.table_full_width = on;
        self.invalidate_digest();
        self
    }
    /// Whether cells follow their column's `:-:` and `--:` alignment (on by default). Off, every
    /// cell starts at its column's left, as a web table whose CSS sets `text-align: start`.
    pub fn table_column_align(mut self, on: bool) -> Self {
        self.table_align = on;
        self.invalidate_digest();
        self
    }
    /// The space above and below a table (12 and 16 points by default). Like the other blocks'
    /// margins, it collapses with the space a neighbour wants, taking the larger.
    pub fn table_margin(mut self, top: f32, bottom: f32) -> Self {
        self.table_margin = [pts(top), pts(bottom)];
        self.invalidate_digest();
        self
    }
    /// A table that scrolls sideways ([`Markdown::scroll_wide`] with [`Self::text_width`]) gets a
    /// floating 4 point overlay pill along its bottom edge (adding no extra height): hidden at
    /// rest, eased in `thumb` while the pointer is over the table or it scrolls, and `thumb_hover`
    /// while the pointer is over the thumb or drags it. None by default.
    pub fn table_scroll_bar(mut self, thumb: Color, thumb_hover: Color) -> Self {
        self.table_bar = Some([thumb, thumb_hover]);
        self.invalidate_digest();
        self
    }
    /// A data table on a card, from the kit's tokens: the body rows on a raised `bg_base` card
    /// inset 2 points in a `layer_01` frame that also holds the faint, medium-weight header;
    /// 13-point cells at weight 440 with tabular figures, padded 12 by 10 (the header 12 by 8),
    /// filling the text's width, 16 points above and below.
    pub fn table_card(mut self, k: &Kit) -> Self {
        let c = &k.c;
        self.table_body = Some(TableBody {
            fill: c.bg_base,
            radius: 4.0,
            shadows: k.shadow_layers(&k.elevation.raised).collect(),
        });
        self.invalidate_digest();
        self.table_frame(c.layer_01, c.border_muted, 2.0)
            .table_rules(c.border_muted)
            .table_header_text(c.text_faint)
            .table_header_weight(500.0)
            .table_header_pad(12.0, 8.0)
            .table_cell_padding(12.0, 10.0)
            .table_font(TextStyle { weight: 440.0, tracking: -0.04, ..k.ty.ui_compact })
            .table_tabular_figures(true)
            .table_full_width(true)
            .table_margin(16.0, 16.0)
    }
}

impl Renderer<'_> {
    pub(super) fn head_font(&self) -> TextStyle {
        self.cell_font(TextStyle {
            weight: self.s.table_head_weight.unwrap_or(self.s.strong_weight),
            ..self.s.table_font.unwrap_or(self.s.body)
        })
    }

    pub(super) fn body_font(&self) -> TextStyle {
        self.cell_font(self.s.table_font.unwrap_or(self.s.body))
    }

    /// Column `j`'s left padding in a row padded `x` on either side.
    pub(super) fn pad_left(&self, j: usize, x: f32) -> f32 {
        if j == 0 && self.s.table_flush_left { 0.0 } else { x }
    }

    pub(super) fn head_pad(&self) -> [f32; 2] {
        self.s.table_head_pad.unwrap_or(self.s.table_pad)
    }

    fn cell_font(&self, f: TextStyle) -> TextStyle {
        if self.s.table_tabular { TextStyle { features: with_tnum(f.features), ..f } } else { f }
    }

    /// Builds one table row (header or body) through the settled-row digest, so a build that
    /// resolves no digest styles and builds directly and one that does reuses the cached element.
    fn memoized_table_row(
        &self,
        settled: bool,
        digest: impl FnOnce() -> Option<(u64, u64)>,
        style: impl FnOnce(El) -> El,
        build: impl FnOnce() -> El,
    ) -> El {
        match (settled && self.allow_inner_memo).then(digest).flatten() {
            Some(digest) => rune::memo::cached(digest, || {
                super::memo::note_block_build();
                style(build())
            }),
            None => style(build()),
        }
    }

    fn table_body(
        &self,
        t: &Table,
        pre_block: Option<&super::memo::PreBlock>,
        head_maps: &[SpanMap],
        row_maps: &[Vec<SpanMap>],
        top_level: bool,
        defer_outer: bool,
    ) -> TableRender {
        let s = &self.s;
        let pre = pre_block.and_then(super::memo::PreBlock::table);
        let data = Rows { t, pre_block, pre, head_maps, row_maps };
        let geom = self.table_geometry(data, top_level);
        let Geometry { ring, fill, inset, center, nudge, total, ref fixed, .. } = geom;
        // A frame's ring is `box-shadow: inset 0 0 0 0.5px`, which keeps its fractional width;
        // an outline is a border, which snaps to whole device pixels.
        let framed = s.table_frame.is_some();
        let ringed = |e: El, c: Color| {
            if framed { e.box_shadow(frame_ring(c)) } else { e.border(0.5, c) }
        };
        let n = geom.cols.natural.len();
        let windowed_body = self.windowed && t.rows.len() > window::WINDOW_TABLE_MIN_ROWS;
        let max_eager_rows = (MAX_TABLE_RENDERED_CELLS / n.max(1)).max(1);
        let visible_rows = if windowed_body { t.rows.len() } else { t.rows.len().min(max_eager_rows) };
        let omitted_rows = t.rows.len() - visible_rows;
        let stationary_body = fixed.is_some() && s.table_body.is_some();
        let mut frame = col().role(if fixed.is_some() { "" } else { "table" }).w_full();
        if !stationary_body {
            frame = frame.padding(inset);
        }
        let mut decor = col().role("table").w_full();
        if stationary_body {
            decor = decor.padding(inset);
        }
        if fixed.is_some() {
            decor = decor.row_count(t.rows.len() + 1).column_count(n);
        } else {
            frame = frame.row_count(t.rows.len() + 1).column_count(n);
        }
        if !s.table_full_width && geom.optimal.is_none() {
            frame = frame.max_w(total + 2.0 * inset);
        }
        if let Some(fill) = fill {
            match fixed {
                Some(_) => decor = decor.radius(s.table_radius).fill(fill),
                None => frame = frame.radius(s.table_radius).fill(fill),
            }
        }
        // Keep horizontal frame/column springs active throughout the entire stream—not only while
        // `t.open` is true—because every `\n`-terminated row and table close sets `t.open = false`
        // right on the commit that widens the table to that finished row.
        let growing = self.has_streaming_motion();
        let live_cols = geom.live_cols(self);
        let is_opt = geom.optimal.is_some();
        let lift_outlines = is_opt && fixed.is_some() && optimal::has_sticky_fills(s);
        let box_motion = |e: El| if is_opt { outer_motion(e, live_cols) } else { col_motion(e, live_cols) };
        if growing {
            match fixed {
                Some(_) => {
                    decor = decor.growth_card(0.0, 38.0);
                    frame = frame.growth_card(0.0, 38.0);
                }
                None => frame = frame.growth_card(0.0, 38.0),
            }
        }
        let round = ring.is_some() || fill.is_some();
        let mut viewport_corners = if round { [s.table_radius; 4] } else { [0.0; 4] };
        if let Some(body) = &s.table_body {
            // The frame doesn't clip, so the card's shadow shows past it; the header row and
            // the card clip their own overflow instead.
            if let Some(ring) = ring {
                match fixed {
                    Some(_) if lift_outlines => decor = decor.radius(s.table_radius),
                    Some(_) => decor = ringed(decor.radius(s.table_radius), ring),
                    None => frame = ringed(frame.radius(s.table_radius), ring),
                }
            }
            // The header's overflow stops at the frame's rounded top corners (handled by the
            // stationary viewport when `fixed` is set).
            let r = if round { (s.table_radius - inset).max(0.0) } else { 0.0 };
            // Keep the header row mounted at the top of the table frame above `vrows` (outside
            // the virtualized body) so it scrolls with the enclosing document.
            let head = data.head(self, &geom, false);
            frame = frame.child(head.row_index(1));
            let bot_r = if t.rows.is_empty() { r } else { body.radius };
            viewport_corners = [r, r, bot_r, bot_r];
            if !t.rows.is_empty() {
                let mut rows = col().key("tbc").w_full().clip_rounded(body.radius);
                if windowed_body {
                    rows = rows
                        .child_exit(rune::Transition::none())
                        .child(self.windowed_table_rows(t, pre_block, pre, row_maps, &geom, top_level));
                } else {
                    rows.reserve_children_pooled(visible_rows + usize::from(omitted_rows > 0));
                    let body_font = self.body_font();
                    for i in 0..visible_rows {
                        rows = rows.child(data.body_with_font(self, &geom, i, body_font, false).row_index(i + 2));
                    }
                    if omitted_rows > 0 {
                        rows = rows.child(self.table_truncation_row(omitted_rows, false, 0.0));
                    }
                }
                let rows = box_motion(if growing { rows.growth_card(inset, 0.0) } else { rows });
                if fixed.is_some() {
                    // Keep the raised `bg_base` body card stationary inside `decor` behind the
                    // horizontal scroll viewport—spanning `tbc`'s exact laid-out vertical bounds—so
                    // `scroll_edge_fade` fades only cell ink and row rules while all four inner
                    // corners, row-hover corner clips and the elevation stay put.
                    let card_bg = el()
                        .key("tb")
                        .pin(Some(inset), Some(0.0), Some(inset), None)
                        .span_y_of("tbc")
                        .radius(body.radius)
                        .fill(body.fill)
                        .a11y_hidden();
                    let card_bg = box_motion(if growing { card_bg.growth_card(inset, 0.0) } else if is_opt && !live_cols { card_bg.instant_changes() } else { card_bg });
                    let card_bg = if lift_outlines { card_bg } else { body.shadows.iter().fold(card_bg, |c, sh| c.box_shadow(*sh)) };
                    decor = decor.child(card_bg);
                    frame = frame.child(rows.clip_in_scroll());
                } else {
                    let card = col().key("tb").w_full().radius(body.radius).fill(body.fill);
                    let card = if live_cols { col_motion(card, true).growth_card(inset, 0.0) } else { card };
                    frame = frame.child(body.shadows.iter().fold(card, |c, sh| c.box_shadow(*sh)).child(rows));
                }
            }
        } else {
            let outline_clipped = ring.is_some() && !framed && fixed.is_none();
            match (ring, fixed.is_some()) {
                (Some(_), true) if lift_outlines => decor = decor.radius(s.table_radius),
                (Some(ring), true) => decor = ringed(decor.radius(s.table_radius), ring),
                (Some(ring), false) => frame = ringed(frame.radius(s.table_radius), ring).clip_rounded(s.table_radius),
                (None, true) => {}
                (None, false) => frame = frame.clip_soft(0.0),
            }
            // Keep the header row mounted at the top of the table frame above `vrows` (outside
            // the virtualized body) so it scrolls with the enclosing document.
            let extra_rows = if windowed_body { 1 } else { (visible_rows + usize::from(omitted_rows > 0)) * 2 };
            frame.reserve_children_pooled(1 + extra_rows + usize::from(ring.is_none()));
            let head = data.head(self, &geom, outline_clipped);
            frame = frame.child(head.row_index(1));
            if windowed_body {
                frame = frame
                    .child_exit(rune::Transition::none())
                    .child(self.windowed_table_rows(t, pre_block, pre, row_maps, &geom, top_level));
            } else {
                let body_font = self.body_font();
                for i in 0..visible_rows {
                    frame = frame
                        .child(self.table_rule(Some(i), false))
                        .child(data.body_with_font(self, &geom, i, body_font, outline_clipped).row_index(i + 2));
                }
                if omitted_rows > 0 {
                    let radius = (s.table_radius - geom.inset).max(0.0);
                    frame = frame.child(self.table_rule(Some(visible_rows), false)).child(
                        self.table_truncation_row(omitted_rows, geom.ring.is_some() && !outline_clipped, radius),
                    );
                }
            }
            if ring.is_none() {
                frame = frame.child(self.table_rule(None, t.rows.is_empty()));
            }
        }
        if let Some((widths, over)) = geom.fixed {
            let total: f32 = widths.iter().sum();
            let opt = geom.optimal.as_deref();
            let card = opt.map_or(total + 2.0 * inset, |o| o.card_w);
            let rows_w = if stationary_body { total } else { total + 2.0 * inset };
            let cap_decor = !s.table_full_width || opt.is_some();
            if cap_decor && !defer_outer { decor = decor.max_w(card); }
            let inner_cap = (center && !defer_outer).then_some(card);
            let unmirror = geom.dir.is_some();
            let sticky = opt.is_some_and(|o| o.sticky_first);
            let outer_live = live_cols && !opt.is_some_and(|o| o.snap_mount);
            let el = self.wide_frame(decor, frame.w(rows_w), over, inner_cap, nudge, unmirror, viewport_corners, live_cols, outer_live, growing, is_opt, sticky);
            let el = if lift_outlines {
                optimal::append_outline_overlays(el, s, ring, inset, !t.rows.is_empty(), growing, live_cols, outer_live)
            } else {
                el
            };
            let outer_cap = (defer_outer && (center || cap_decor)).then_some(card);
            return TableRender { el, cap: outer_cap, center: defer_outer && center, nudge, unmirror, overflows: over, live_cols: outer_live };
        }
        let card = total + 2.0 * inset;
        let prose_cap = s.prose_width.filter(|_| center).map(|pw| if s.table_full_width { card.max(pw) } else { card });
        if self.scroll_wide {
            let frame = if s.table_full_width { frame.max_w(prose_cap.unwrap_or(card)) } else { frame.w(card) };
            let mut viewport = col().w_full().scroll_x();
            if s.table_fade > 0.0 {
                viewport = viewport.scroll_edge_fade(s.table_fade);
            }
            let cap = prose_cap.or_else(|| (!s.table_full_width).then_some(card));
            let el = table_root_motion(viewport, live_cols).child(col_motion(frame, live_cols));
            return TableRender { el, cap, center: prose_cap.is_some(), nudge: 0.0, unmirror: false, overflows: false, live_cols };
        }
        TableRender { el: table_root_motion(frame, live_cols), cap: prose_cap, center: prose_cap.is_some(), nudge: 0.0, unmirror: false, overflows: false, live_cols }
    }

    /// `rows`, a table sized to the text width, scrolling sideways in `decor` when `over` it, with
    /// a floating overlay scroll bar over its bottom edge that adds zero layout height.
    #[allow(clippy::too_many_arguments)]
    fn wide_frame(&self, decor: El, rows: El, over: bool, cap: Option<f32>, nudge: f32, unmirror: bool, corners: [f32; 4], live_cols: bool, outer_live: bool, growing: bool, is_opt: bool, sticky: bool) -> El {
        let decor = match cap {
            Some(cap) => controls::centre_nudged(decor.max_w(cap), nudge, unmirror),
            None => decor,
        };
        let mut viewport = col().key("scroll").w_full().scroll_x();
        viewport = if corners == [0.0; 4] { viewport.clip_soft(0.0) } else { viewport.clip_corners(corners) };
        if growing { viewport = viewport.growth_card(0.0, 38.0); }
        viewport = optimal::apply_scroll_fade(viewport, self.s.table_fade, sticky);
        let mv = |e: El| if is_opt { outer_motion(e, live_cols) } else { col_motion(e, live_cols) };
        let viewport = mv(viewport).child(mv(rows));
        // The surrounding growth track drives the stationary frame's bottom.
        // Only the scrolling contents and their clips should chase line breaks.
        let decor = if live_cols { outer_motion(decor, outer_live).instant_entrances() } else { decor };
        // Keep the `scroll-scroll-area` wrapper in place whenever a scroll bar is configured so
        // crossing `over` (`false -> true`) mid-stream preserves every descendant's key path,
        // active column springs, reveal tracks and text selection without mounting a bar on fitting
        // tables.
        let Some([thumb, hover]) = self.s.table_bar else { return decor.child(viewport) };
        if !over {
            let (_, _, outer, viewport) = viewport.wrap_scroll_area(("markdown/table", 0, 0));
            return decor.child(outer_motion(outer, live_cols).child(viewport));
        }
        let bar = crate::ScrollBarStyle::table_overlay(thumb, hover).horizontal();
        decor.child(outer_motion(crate::ScrollBar::scroll_bar_styled(viewport, bar), live_cols))
    }

    fn table_row(
        &self,
        cells: &[Inline],
        maps: &[SpanMap],
        align: &[Align],
        geom: &Geometry,
        font: TextStyle,
        color: Color,
        [pad_x, pad_y]: [f32; 2],
        cell_role: &'static str,
        keep_trailing: bool,
    ) -> El {
        let empty = Inline::default();
        let (cols, widths, total) = (&geom.cols, geom.widths(), geom.total);
        let live_cols = geom.live_cols(self);
        let is_head = cell_role == "columnheader";
        let is_opt = geom.optimal.is_some();
        let row_mv = |e: El| if is_opt { outer_motion(e, live_cols) } else { col_motion(e, live_cols) };
        let mut r = row_mv(row().role("row").w_full());
        let table_dir = geom.dir;
        let widest_first = widths.is_none() && !self.scroll_wide && self.s.table_shrink != TableShrink::Proportional;
        let full = self.s.table_full_width && total > 0.0;
        let with_col_rule = |e: El, c: Option<Color>| match c {
            Some(c) => e.child(row_mv(el().key("rule").pin(Some(0.0), Some(0.0), None, Some(0.0)).w(0.5).fill(c).a11y_hidden())),
            None => e,
        };
        let col_count = cols.natural.len().min(cols.min.len());
        let rendered_len = if keep_trailing {
            col_count
        } else {
            // Skip absent trailing body cells so sparse wide rows do not materialize an empty cell
            // tree per column; keep at least one cell so all-empty rows retain line height/padding.
            cells
                .iter()
                .take(col_count)
                .rposition(|c| !c.text.is_empty() || !c.spans.is_empty() || !c.links.is_empty())
                .map_or_else(|| usize::from(col_count > 0), |i| i + 1)
        };
        if !(widest_first && full) {
            r.reserve_children_pooled(rendered_len + usize::from(rendered_len < col_count));
        }
        let mut key_buf = [0u8; 24];
        for (j, (natural, min)) in cols.natural[..rendered_len].iter().zip(&cols.min[..rendered_len]).enumerate() {
            let inl = cells.get(j).unwrap_or(&empty);
            let col_align = if self.s.table_align { align.get(j).copied().unwrap_or_default() } else { Align::Start };
            // A cell's words read their own way, and its column keeps the table's alignment: a
            // path in an Arabic table still starts at the column's right.
            let (dir, runs) = super::bidi::inline_dir_and_units(inl);
            let align = match col_align {
                Align::Start if dir.is_some() && dir != table_dir => Align::End,
                Align::End if dir.is_some() && dir != table_dir => Align::Start,
                a => a,
            };
            let images = maps.get(j).map_or(&[][..], |m| &*m.1);
            let child = if inl.spans.is_empty()
                && inl.links.is_empty()
                && images.is_empty()
                && self.inline_text.is_none()
                && self.highlights.is_empty()
                && self.emoji.is_none()
                && inl.text.is_ascii()
            {
                let cell_text = text(inl.text.clone()).wrap().font(font).color(color).align(align).word_break(self.word_break);
                let cell_text = optimal::apply_cell_text(cell_text, geom, self.s, inl, &[], font, j, is_head, live_cols, self.wrap_anywhere);
                let content = row_mv(super::bidi::apply_inline_bidi_with(self.with_reveal(cell_text).w_full(), dir, runs));
                let content = if live_cols && !is_opt && col_align == Align::Start && align == Align::Start {
                    content.glide_wrap()
                } else {
                    content
                };
                self.select(content)
            } else {
                let (resolved, code_ranges) = self.resolve_links_with_code(inl);
                let shortcuts = self.shortcut_hits(&resolved);
                let link_pills = self.resolve_link_pills(&resolved);
                let mut highlights = self.linked_code_chip_highlights(&code_ranges, &link_pills);
                highlights.extend(self.text_highlights_ranked(&inl.text, maps.get(j)));
                let (mut spans, span_styles) = self.spans_resolved_with_shortcuts(&resolved, &code_ranges, &shortcuts, &link_pills, font);
                let kind =
                    if cell_role == "columnheader" { InlineBlockKind::TableHeader } else { InlineBlockKind::TableCell };
                let mut decor = self.inline_decorations(kind, &resolved, images, &shortcuts, font, color);
                if let Some(d) = &mut decor {
                    spans.append(&mut d.spans);
                    highlights.extend(d.highlights.drain(..).map(|th| (th, 0u8)));
                }
                // Only plain start-aligned labels can move independently of line boxes.
                let glide = live_cols && !is_opt && col_align == Align::Start && align == Align::Start
                    && resolved.spans.is_empty() && resolved.links.is_empty() && images.is_empty()
                    && shortcuts.is_empty() && decor.is_none() && highlights.is_empty();
                let mut cell_text = rich(inl.text.clone(), spans).font(font).color(color).align(align).word_break(self.word_break);
                if !span_styles.is_empty() {
                    cell_text = cell_text.span_styles(span_styles);
                }
                let cell_text = render::apply_inline_code_hyphens(cell_text, self.s.inline_code_keep_hyphens, &resolved, &shortcuts);
                let cell_text = optimal::apply_cell_text(cell_text, geom, self.s, &resolved, &shortcuts, font, j, is_head, live_cols, self.wrap_anywhere);
                let cell_text = links::apply_link_pills(cell_text, &link_pills);
                let content = self.with_shortcuts(
                    self.with_emoji(self.with_math(cell_text, inl, font, color), inl, font),
                    &shortcuts,
                    &resolved,
                    &highlights,
                    font,
                    color,
                );
                let content = self.with_inline_decorations(content, decor);
                let content = self.with_reveal(content).w_full();
                let content = super::bidi::apply_inline_bidi_with(content, dir, runs);
                let content = row_mv(content);
                let content = if glide { content.glide_wrap() } else { content };
                self.select_inline_resolved(
                    content,
                    &resolved,
                    &code_ranges,
                    &link_pills,
                    highlights.into_iter().map(|(th, _)| th).collect(),
                )
            };
            // Full width: each column's share of the row is its share of the natural width, so
            // a wider row widens columns in proportion and a narrower one shrinks them as
            // without it. A table that scrolls never shrinks a column below its content.
            // Under WidestFirst, every cell grows from zero at one rate up to its natural width so
            // flex freezing gives short columns their content's width first; in a full-width table,
            // hidden gaps with proportional growth hand out any width left after every cell stops.
            let cell = col().key(render::fmt_prefixed_usize(&mut key_buf, b'c', j)).role(cell_role).column_index(j + 1);
            let cell = match (widths.and_then(|w| w.get(j)), full, self.scroll_wide, widest_first) {
                (Some(w), ..) => cell.w(*w),
                (None, false, _, true) => cell.grow(1.0).min_w(*min).max_w(natural.max(*min)),
                (None, true, false, true) => cell.grow(WIDEST_FIRST_CELL_GROW).min_w(*min).max_w(natural.max(*min)),
                (None, false, _, false) => cell.w(*natural).shrink().min_w(*min),
                (None, true, false, false) => cell.w_frac(natural / total).shrink().min_w(*min),
                (None, true, true, _) => cell.w_frac(natural / total).shrink().min_w(*natural),
            };
            // Clipped: a word wider than a shrunk column (or a row still streaming in) must
            // not run into the next column.
            let (pl, pr) = optimal::cell_pads(geom, j, self.pad_left(j, pad_x), pad_x);
            let cell = optimal::apply_cell_box(cell.pl(pl).pr(pr).py(pad_y).clip_soft(0.0), geom, self.s, j, is_head);
            let cell = row_mv(cell).child(child);
            let cell = if is_head { self.wrap_table_header_cell(cell, j, inl) } else { cell };
            let col_rule = self.s.table_col_rule.filter(|_| j > 0);
            if widest_first && full {
                let share = natural / total;
                let gap = |key: String, g: f32| col_motion(el().key(key).grow(g).a11y_hidden(), live_cols);
                match col_align {
                    Align::Start => r = r.child(with_col_rule(cell, col_rule)).child(gap(format!("g{j}"), share)),
                    Align::End => r = r.child(with_col_rule(gap(format!("g{j}"), share), col_rule)).child(cell),
                    Align::Center => {
                        r = r
                            .child(with_col_rule(gap(format!("g{j}l"), share * 0.5), col_rule))
                            .child(cell)
                            .child(gap(format!("g{j}r"), share * 0.5));
                    }
                }
            } else {
                r = r.child(with_col_rule(cell, col_rule));
            }
        }
        if rendered_len < col_count {
            r = self.append_trailing_cell_spacer(
                r, geom, rendered_len, col_count, pad_x, full, widest_first, live_cols,
            );
        }
        r
    }
}
