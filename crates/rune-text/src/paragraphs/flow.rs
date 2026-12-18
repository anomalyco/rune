//! Read queries, hit-testing, caret geometry, and range boxes over a `TextFlow`.

use super::*;

mod bounds;
mod edge_bounds;
mod geometry;
pub(super) mod waiting;
mod waiting_wrap;

#[doc(hidden)] pub use bounds::RangeBoundsCache;
#[doc(hidden)] pub use edge_bounds::RangeEdgeBounds;
#[cfg(test)] pub(super) use bounds::take_range_bounds_para_visits;

impl<'a> TextFlow<'a> {
    /// Whether this flow lays text out across multiple side-by-side columns.
    #[inline]
    pub fn is_multi_column(self) -> bool {
        matches!(self, TextFlow::Columns(_))
    }

    pub fn width(self) -> f32 {
        match self {
            TextFlow::Single(l) => l.width(),
            TextFlow::Columns(c) => c.width,
            TextFlow::Paragraphs(p) => p.width,
            TextFlow::Custom(c) => c.width,
        }
    }

    pub fn full_width(self) -> f32 {
        match self {
            TextFlow::Single(l) => l.full_width(),
            TextFlow::Columns(c) => c.full_width,
            TextFlow::Paragraphs(p) => p.full_width,
            TextFlow::Custom(c) => c.full_width,
        }
    }

    pub fn height(self) -> f32 {
        match self {
            TextFlow::Single(l) => l.height(),
            TextFlow::Columns(c) => c.height,
            TextFlow::Paragraphs(p) => p.height,
            TextFlow::Custom(c) => c.height,
        }
    }

    /// The direction its lines run in, for where an unwrapped line starts: a by-paragraph
    /// field wraps, so each paragraph aligns itself.
    #[doc(hidden)] pub fn flow(self) -> Flow {
        match self {
            TextFlow::Single(l) => Flow::of_layout(l),
            TextFlow::Columns(c) => Flow::of_layout(&c.layout),
            TextFlow::Paragraphs(p) => p.paragraphs.first().map_or(Flow::Ltr, Paragraph::flow),
            TextFlow::Custom(_) => Flow::Ltr,
        }
    }

    /// [`stream_height_lag`](crate::stream_height_lag) of it.
    pub fn stream_height_lag(self, width: f32, scale: f32) -> f32 {
        match self {
            TextFlow::Custom(_) => 0.0,
            TextFlow::Single(l) => crate::stream_height_lag(l, width, scale),
            TextFlow::Columns(c) => {
                let Some(last_col) = c.columns.last() else { return 0.0 };
                let Some(last_ix) = last_col.lines.end.checked_sub(1) else { return 0.0 };
                let Some(line) = c.layout.get(last_ix) else { return 0.0 };
                let multi = last_col.lines.len() > 1 || c.columns.len() > 1;
                let cw = if last_col.col_width > 0.0 { last_col.col_width } else { width };
                crate::layout::line_metrics::line_height_lag(&line.metrics(), cw, scale, multi)
            }
            TextFlow::Paragraphs(p) => {
                let Some(last) = p.paragraphs.last() else { return 0.0 };
                let Some(line) = last.layout.lines().next_back() else { return 0.0 };
                let multi = p.paragraphs.len() > 1 || last.layout.len() > 1;
                crate::layout::line_metrics::line_height_lag(&line.metrics(), width, scale, multi)
            }
        }
    }

    /// [`spec_height`](crate::spec_height) of it.
    #[doc(hidden)] pub fn spec_height(self, style: TextStyle, scale: f32, exact: bool) -> f32 {
        self.spec_height_with_mode(style, scale, exact, crate::LineHeightMode::Relative)
    }

    /// [`spec_height_with_mode`](crate::spec_height_with_mode) of it.
    #[doc(hidden)] pub fn spec_height_with_mode(self, style: TextStyle, scale: f32, exact: bool, mode: crate::LineHeightMode) -> f32 {
        match self {
            TextFlow::Custom(c) => c.spec_height_with_mode(style, scale, exact, mode),
            TextFlow::Single(l) => crate::spec_height_with_mode(l, style, scale, exact, mode),
            TextFlow::Columns(c) => {
                let has_content = crate::layout::line_metrics::layout_has_content(&c.layout);
                let h = if mode.skips_height_floor() && has_content && c.height > 0.0 {
                    c.height
                } else {
                    c.height.max(style.line_px() * scale)
                };
                if exact { (h * 64.0).round() / 64.0 } else { h.ceil() }
            }
            TextFlow::Paragraphs(p) => {
                let has_content = p.paragraphs.len() > 1
                    || !p.line_widgets.is_empty()
                    || p.paragraphs.first().is_some_and(|q| {
                        !q.is_blank() || crate::layout::line_metrics::layout_has_content(&q.layout)
                    });
                let h = if mode.skips_height_floor() && has_content && p.height > 0.0 {
                    p.height
                } else {
                    p.height.max(style.line_px() * scale)
                };
                if exact { (h * 64.0).round() / 64.0 } else { h.ceil() }
            }
        }
    }

    /// Its pieces that meet device rows `top..bottom`, top to bottom (or in column order).
    #[doc(hidden)] pub fn pieces_in(self, top: f32, bottom: f32) -> Pieces<'a> {
        match self {
            TextFlow::Custom(_) => Pieces { whole: None, paragraphs: [].iter().enumerate(), shift_cursor: types::ShiftCursor::empty(), columns: None, disjoint_spans: false, nowrap_width: None, top, bottom },
            TextFlow::Single(l) => Pieces { whole: Some(Piece::whole(l)), paragraphs: [].iter().enumerate(), shift_cursor: types::ShiftCursor::empty(), columns: None, disjoint_spans: false, nowrap_width: None, top, bottom },
            TextFlow::Columns(c) => Pieces { whole: None, paragraphs: [].iter().enumerate(), shift_cursor: types::ShiftCursor::empty(), columns: Some((c, c.columns.iter().enumerate())), disjoint_spans: false, nowrap_width: None, top, bottom },
            TextFlow::Paragraphs(p) => {
                let from = p.partition_point_bottom_lt(top);
                let mut paragraphs = p.paragraphs.iter().enumerate();
                if from > 0 { paragraphs.nth(from - 1); }
                Pieces { whole: None, paragraphs, shift_cursor: p.shift_cursor_at(from), columns: None, disjoint_spans: p.disjoint_spans, nowrap_width: p.nowrap_rtl_width(), top, bottom }
            }
        }
    }

    #[doc(hidden)] pub fn pieces(self) -> Pieces<'a> {
        self.pieces_in(f32::NEG_INFINITY, f32::INFINITY)
    }

    /// The piece holding content byte `at`: a paragraph owns the bytes from its start to its end,
    /// the caret after its last word included.
    #[doc(hidden)] pub fn piece_at(self, at: usize) -> Piece<'a> {
        match self {
            TextFlow::Custom(_) => unreachable!("TextFlow::Custom has no Parley Piece"),
            TextFlow::Single(l) => Piece::whole(l),
            TextFlow::Columns(c) => {
                if c.columns.is_empty() {
                    return Piece::whole(&c.layout);
                }
                let ci = c.column_index_for_byte(at, crate::Affinity::Downstream).unwrap_or(c.columns.len() - 1);
                Piece::of_column(ci, c, &c.columns[ci])
            }
            TextFlow::Paragraphs(p) => p.piece_at(at),
        }
    }

    /// The piece at device row `y`, the first or last past either end.
    fn piece_at_y(self, y: f32) -> Piece<'a> {
        match self {
            TextFlow::Custom(_) => unreachable!("TextFlow::Custom has no Parley Piece"),
            TextFlow::Single(l) => Piece::whole(l),
            TextFlow::Columns(c) => c.columns.first().map_or_else(|| Piece::whole(&c.layout), |col| Piece::of_column(0, c, col)),
            TextFlow::Paragraphs(p) => {
                let mut k = p.partition_point_bottom_le(y).min(p.paragraphs.len() - 1);
                if k > 0 {
                    let cur = p.paragraph(k).expect("k < len");
                    if y < cur.y {
                        let prev = p.paragraph(k - 1).expect("k > 0");
                        if y - (prev.y + prev.height) < cur.y - y {
                            k -= 1;
                        }
                    }
                }
                p.piece_of(k)
            }
        }
    }

    /// Where an empty paragraph's caret or newline box, `size` px wide, starts: after its left
    /// indent when reading left to right, or inside its right padding from the wrap width when
    /// reading right to left.
    #[doc(hidden)]
    pub fn blank_start(self, p: &Piece<'_>, size: f32) -> f32 {
        let indent = match self {
            TextFlow::Paragraphs(pl) => {
                (if p.index == 0 { pl.text_indent_px } else { 0.0 }) + pl.line_layout_first_px(p.index)
            }
            TextFlow::Single(_) | TextFlow::Columns(_) | TextFlow::Custom(_) => 0.0,
        };
        match (p.flow, self) {
            (Flow::Rtl, TextFlow::Paragraphs(pl)) => (pl.max_width.unwrap_or(pl.width) - p.pad[1] - indent - size).max(p.pad[0]),
            _ => p.pad[0] + indent,
        }
    }

    /// Horizontal origin (device px) for a blank paragraph with a non-zero `LineLayout::first_line_x`.
    #[doc(hidden)] #[inline] pub fn blank_line_layout_x(self, p: &Piece<'_>) -> f32 {
        let TextFlow::Paragraphs(pl) = self else { return 0.0 };
        let dx = pl.line_layout_first_px(p.index);
        if dx == 0.0 { 0.0 } else if p.flow == Flow::Rtl { self.blank_start(p, 0.0) } else { p.pad[0] + dx }
    }

    /// The caret's box at content byte `at`, on `side` of it, `size` px wide.
    pub fn caret(self, at: usize, side: crate::Affinity, size: f32) -> BoundingBox {
        if let TextFlow::Custom(c) = self { return c.caret(at, side, size); }
        if let TextFlow::Columns(cl) = self {
            let c = Cursor::from_byte_index(&cl.layout, at, side);
            let mut bb = cursor_geometry(&c, &cl.layout, size);
            if let Some(col) = cl.column_for_byte(at, side) {
                bb.x0 += col.x;
                bb.x1 += col.x;
                bb.y0 += col.y_offset;
                bb.y1 += col.y_offset;
            }
            return bb;
        }
        let p = self.piece_at(at);
        if p.is_blank() {
            // An empty line's caret stands at its start: the right edge of a right-to-left one.
            let x = self.blank_start(&p, size) as f64;
            return BoundingBox::new(x as f32, p.y, x as f32 + size, p.y + p.height);
        }
        if let TextFlow::Paragraphs(pl) = self && !p.shaped
            && let Some(bb) = waiting::caret(pl, &p, at, side, size)
        {
            return bb;
        }
        let c = Cursor::from_byte_index(p.layout, p.shaped(at), side);
        let mut bb = cursor_geometry(&c, p.layout, size);
        (bb.x0, bb.x1, bb.y0, bb.y1) = (bb.x0 + p.x, bb.x1 + p.x, bb.y0 + p.y, bb.y1 + p.y);
        bb
    }

    /// Vertical line-box extent `(top, bottom)` in device px of the visual line holding content
    /// byte `at` on `side`: `[block_min_coord, block_max_coord]` (or `[p.y, p.y + p.height]` on a
    /// blank or unlined paragraph), matching [`Self::line_span`] and [`Self::block_lines`] so
    /// stacked lines never overlap or protrude above the field when a font has negative
    /// half-leading.
    #[doc(hidden)]
    pub fn line_bounds(self, at: usize, side: crate::Affinity) -> (f32, f32) {
        if let TextFlow::Custom(c) = self { return c.line_bounds(at, side); }
        if let TextFlow::Columns(cl) = self {
            let y_off = cl.column_for_byte(at, side).map_or(0.0, |col| col.y_offset);
            let c = Cursor::from_byte_index(&cl.layout, at, side);
            return match cursor::line_block_bounds(&c, &cl.layout) {
                Some((y0, y1)) => (y_off + y0, y_off + y1),
                None => (0.0, cl.height),
            };
        }
        let p = self.piece_at(at);
        if p.is_blank() {
            return (p.y, p.y + p.height);
        }
        if let TextFlow::Paragraphs(pl) = self && !p.shaped
            && let Some(wl) = waiting::line_at(pl, &p, at, side)
        {
            return (wl.box_top, wl.box_bottom);
        }
        let c = Cursor::from_byte_index(p.layout, p.shaped(at), side);
        match cursor::line_block_bounds(&c, p.layout) {
            Some((y0, y1)) => (p.y + y0, p.y + y1),
            None => (p.y, p.y + p.height),
        }
    }

    /// The caret a press at `(x, y)` puts down.
    #[doc(hidden)] pub fn hit(self, x: f32, y: f32) -> Hit {
        if let TextFlow::Custom(c) = self { return c.hit(x, y); }
        if let TextFlow::Columns(cl) = self {
            let Some(col) = cl.column_for_x(x) else {
                return Hit { index: 0, side: crate::Affinity::Downstream, before: None };
            };
            let (lx, ly) = (x - col.x, y - col.y_offset);
            let cur = cursor::cursor_from_point_in_lines(&cl.layout, col.lines.clone(), lx, ly);
            let before = cursor::cluster_start_at_point_in_lines(&cl.layout, col.lines.clone(), lx, ly)
                .or_else(|| {
                    (cur.affinity() == crate::Affinity::Upstream)
                        .then(|| cur.index().checked_sub(1).and_then(|b| cl.layout.cluster_at_byte(b)))
                        .flatten()
                        .filter(|cl| !cl.is_hard_line_break())
                        .map(|cl| cl.text_range().start)
                });
            return Hit { index: cur.index(), side: cur.affinity(), before };
        }
        let p = self.piece_at_y(y);
        if p.is_blank() {
            return Hit { index: p.start, side: crate::Affinity::Downstream, before: None };
        }
        if let TextFlow::Paragraphs(pl) = self && !p.shaped
            && let Some(hit) = waiting::hit_point(pl, &p, x, y)
        {
            return hit;
        }
        let cur = cursor_from_point(p.layout, x - p.x, y - p.y);
        let before = cursor::cluster_start_at_point(p.layout, x - p.x, y - p.y)
            .map(|b| p.content(b))
            .or_else(|| {
                (cur.affinity() == crate::Affinity::Upstream)
                    .then(|| cur.index().checked_sub(1).and_then(|b| p.layout.cluster_at_byte(b)))
                    .flatten()
                    .filter(|cl| !cl.is_hard_line_break())
                    .map(|cl| p.content(cl.text_range().start))
            });
        Hit { index: p.content(cur.index()), side: cur.affinity(), before }
    }

    /// The first (`!end`) or last (`end`) byte of the visual line holding byte `at`.
    pub fn line_edge(self, at: usize, end: bool) -> usize {
        if let TextFlow::Custom(c) = self { return c.line_edge(at, end); }
        let p = self.piece_at(at);
        if p.is_blank() { return p.start; }
        if let TextFlow::Paragraphs(pl) = self && !p.shaped
            && let Some(wl) = waiting::line_at(pl, &p, at, crate::Affinity::Downstream)
        {
            return if end { wl.end } else { wl.start };
        }
        p.content(line_edge(p.layout, p.shaped(at), end))
    }

    /// Like [`Self::line_edge`], preserving affinity for soft-wrapped line ends.
    #[doc(hidden)]
    pub fn line_edge_with_affinity(self, at: usize, side: crate::Affinity, end: bool) -> (usize, crate::Affinity) {
        if let TextFlow::Custom(c) = self { return c.line_edge_with_affinity(at, side, end); }
        let p = self.piece_at(at);
        if p.is_blank() { return (p.start, crate::Affinity::Downstream); }
        if let TextFlow::Paragraphs(pl) = self && !p.shaped
            && let Some(wl) = waiting::line_at(pl, &p, at, side)
        {
            let aff = if end && wl.soft_wrap_end { crate::Affinity::Upstream } else { crate::Affinity::Downstream };
            return (if end { wl.end } else { wl.start }, aff);
        }
        let (byte, aff) = cursor::line_edge_with_affinity(p.layout, p.shaped(at), side, end);
        (p.content(byte), aff)
    }

    /// Returns `(line, total)` — the 0-based visual line index (`0..total`) holding content byte
    /// `at` with `side` affinity, and the total visual line count (`total >= 1`).
    ///
    /// At a soft-wrap boundary byte, [`Affinity::Upstream`](crate::Affinity::Upstream)
    /// resolves to the end of the preceding visual line and
    /// [`Affinity::Downstream`](crate::Affinity::Downstream) to the start of the next.
    /// After an explicit line break (`\n`), both affinities resolve to the new line. An empty flow
    /// reports `(0, 1)`.
    pub fn visual_line(self, at: usize, side: crate::Affinity) -> (usize, usize) {
        match self {
            TextFlow::Custom(c) => c.visual_line(at, side),
            TextFlow::Single(l) => single_visual_line(l, at, side),
            TextFlow::Columns(c) => single_visual_line(&c.layout, at, side),
            TextFlow::Paragraphs(pl) => {
                if pl.paragraphs.is_empty() {
                    return (0, 1);
                }
                let p = self.piece_at(at);
                let before = pl.paragraph_line_offset(p.index);
                let total = pl.total_visual_lines().max(1);
                let local = para_local_line(pl, &p, at, side);
                ((before + local).min(total - 1), total)
            }
        }
    }

    /// Whether content byte `at` (with `side` affinity) lies on the first (`top`) or last
    /// (`!top`) visual line of this flow.
    ///
    /// Equivalent to checking `line == 0` / `line + 1 >= total` on [`Self::visual_line`], without
    /// scanning every paragraph of a multi-paragraph layout.
    pub fn at_visual_edge(self, at: usize, side: crate::Affinity, top: bool) -> bool {
        match self {
            TextFlow::Custom(c) => c.at_visual_edge(at, side, top),
            TextFlow::Single(l) => {
                let (line, total) = single_visual_line(l, at, side);
                if top { line == 0 } else { line + 1 >= total }
            }
            TextFlow::Columns(c) => {
                let (line, total) = single_visual_line(&c.layout, at, side);
                if top { line == 0 } else { line + 1 >= total }
            }
            TextFlow::Paragraphs(pl) => {
                if pl.paragraphs.is_empty() {
                    return true;
                }
                let p = self.piece_at(at);
                if top {
                    p.index == 0 && para_local_line(pl, &p, at, side) == 0
                } else {
                    let last_p = pl.paragraphs.len() - 1;
                    if p.index != last_p {
                        return false;
                    }
                    let count = para_visual_lines(&pl.paragraphs[last_p]);
                    para_local_line(pl, &p, at, side) + 1 >= count
                }
            }
        }
    }

    fn move_line_impl(self, pl: &ParagraphLayout, at: usize, side: crate::Affinity, down: bool, goal: Option<f32>, strict: bool) -> Option<(usize, crate::Affinity, f32)> {
        let p = self.piece_at(at);
        let (x, line) = if p.is_blank() {
            (self.blank_start(&p, 0.0), 0)
        } else if !p.shaped {
            waiting::line_and_x(pl, &p, at, side).map_or((self.blank_start(&p, 0.0), 0), |(li, x)| (x, li))
        } else if p.layout.is_empty() {
            (self.blank_start(&p, 0.0), 0)
        } else {
            let c = Cursor::from_byte_index(p.layout, p.shaped(at), side);
            let bb = cursor_geometry(&c, p.layout, 0.0);
            let mid = (bb.y0 + bb.y1) * 0.5;
            let li = cursor::line_for_offset(p.layout, mid).map_or(p.layout.len() - 1, |(i, _)| i);
            (bb.x0 + p.x, li)
        };
        let x = goal.unwrap_or(x);
        let lines = para_visual_lines(&pl.paragraphs[p.index]).max(1);
        let (k, line) = match down {
            true if line + 1 < lines => (p.index, line + 1),
            true if p.index + 1 < pl.paragraphs.len() => (p.index + 1, 0),
            true => return None,
            false if line > 0 => (p.index, line - 1),
            false if p.index > 0 => (p.index - 1, para_visual_lines(&pl.paragraphs[p.index - 1]).max(1) - 1),
            false => return (!strict).then_some((0, crate::Affinity::Downstream, x)),
        };
        let t = pl.piece_of(k);
        if t.is_blank() {
            return Some((t.start, crate::Affinity::Downstream, x));
        }
        if !t.shaped {
            let (idx, aff) = waiting::hit_line(pl, &t, line, x).unwrap_or((t.start, crate::Affinity::Downstream));
            return Some((idx, aff, x));
        }
        let Some(hit) = cursor::hit_line_middle(t.layout, line, x - t.x) else {
            return Some((t.start, crate::Affinity::Downstream, x));
        };
        Some((t.content(hit.index()), hit.affinity(), x))
    }

    /// Like [`Self::move_line`], preserving affinity and returning `None` at both the top and
    /// bottom visual lines so multi-text navigation can cross to adjacent texts.
    #[doc(hidden)]
    pub fn move_line_strict(self, at: usize, side: crate::Affinity, down: bool, goal: Option<f32>) -> Option<(usize, crate::Affinity, f32)> {
        let pl = match self {
            TextFlow::Custom(c) => return c.move_line_strict(at, side, down, goal),
            TextFlow::Single(l) => return cursor::move_line_strict(l, at, side, down, goal),
            TextFlow::Columns(cl) => return move_line_columns(cl, at, side, down, goal, true),
            TextFlow::Paragraphs(pl) => pl,
        };
        self.move_line_impl(pl, at, side, down, goal, true)
    }

    /// Hit-tests layout x on this flow's first (`first`) or last (`!first`) visual line.
    #[doc(hidden)]
    pub fn edge_line_hit(self, x: f32, first: bool) -> (usize, crate::Affinity) {
        match self {
            TextFlow::Custom(c) => c.edge_line_hit(x, first),
            TextFlow::Single(l) => {
                if l.is_empty() { return (0, crate::Affinity::Downstream); }
                let idx = if first { 0 } else { l.len() - 1 };
                let Some(hit) = cursor::hit_line_middle(l, idx, x) else { return (0, crate::Affinity::Downstream) };
                (hit.index(), hit.affinity())
            }
            TextFlow::Columns(cl) => {
                let col = if first { cl.columns.first() } else { cl.columns.last() };
                let Some(col) = col else { return (0, crate::Affinity::Downstream) };
                let idx = if first { col.lines.start } else { col.lines.end - 1 };
                let Some(line) = cl.layout.get(idx) else { return (0, crate::Affinity::Downstream) };
                let m = line.metrics();
                let hit = cursor::cursor_from_point_in_lines(&cl.layout, col.lines.clone(), x - col.x, (m.block_min_coord + m.block_max_coord) * 0.5);
                (hit.index(), hit.affinity())
            }
            TextFlow::Paragraphs(pl) => {
                if pl.paragraphs.is_empty() { return (0, crate::Affinity::Downstream); }
                let k = if first { 0 } else { pl.paragraphs.len() - 1 };
                let t = pl.piece_of(k);
                if t.is_blank() {
                    return (t.start, crate::Affinity::Downstream);
                }
                if !t.shaped {
                    let li = if first { 0 } else { para_visual_lines(&pl.paragraphs[k]).saturating_sub(1) };
                    return waiting::hit_line(pl, &t, li, x).unwrap_or((t.start, crate::Affinity::Downstream));
                }
                if t.layout.is_empty() {
                    return (t.start, crate::Affinity::Downstream);
                }
                let li = if first { 0 } else { t.layout.len() - 1 };
                let Some(hit) = cursor::hit_line_middle(t.layout, li, x - t.x) else { return (t.start, crate::Affinity::Downstream) };
                (t.content(hit.index()), hit.affinity())
            }
        }
    }

    /// The byte on the visual line above (`!down`) or below (`down`) byte `at`'s, at `goal`'s x
    /// (the column a run of Up and Down keeps) else its own, and that x; the start on the first
    /// line, `None` on the last.
    pub fn move_line(self, at: usize, down: bool, goal: Option<f32>) -> Option<(usize, f32)> {
        let pl = match self {
            TextFlow::Custom(c) => return c.move_line(at, down, goal),
            TextFlow::Single(l) => return move_line(l, at, down, goal),
            TextFlow::Columns(cl) => return move_line_columns(cl, at, crate::Affinity::Downstream, down, goal, false).map(|(i, _, x)| (i, x)),
            TextFlow::Paragraphs(pl) => pl,
        };
        self.move_line_impl(pl, at, crate::Affinity::Downstream, down, goal, false)
            .map(|(i, _, x)| (i, x))
    }
}

fn single_visual_line(
    layout: &BrokenParagraph,
    at: usize,
    side: crate::Affinity,
) -> (usize, usize) {
    let n = layout.len();
    if n == 0 {
        return (0, 1);
    }
    let trailing_explicit = layout
        .get(n - 1)
        .filter(|line| {
            line.break_reason() == BreakReason::Explicit
                && !line.text_range().is_empty()
        })
        .map(|line| line.text_range().end);
    let total = n + usize::from(trailing_explicit.is_some());
    if let Some(end) = trailing_explicit
        && at >= end
    {
        return (n, total);
    }
    let line = cursor::line_for_cursor(layout, at, side).map_or(0, |(li, _)| li);
    (line.min(total - 1), total)
}

#[inline]
pub(super) fn para_visual_lines(q: &Paragraph) -> usize {
    q.visual_lines()
}

fn para_local_line(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    at: usize,
    side: crate::Affinity,
) -> usize {
    if p.is_blank() {
        return 0;
    }
    if !p.shaped {
        return waiting::line_at(pl, p, at, side).map_or(0, |wl| wl.line);
    }
    if p.layout.is_empty() {
        return 0;
    }
    cursor::line_for_cursor(p.layout, p.shaped(at), side).map_or(0, |(li, _)| li)
}

impl rune_text_types::EditFlow for TextFlow<'_> {
    #[inline]
    fn is_custom(&self) -> bool {
        matches!(self, TextFlow::Custom(_))
    }

    fn piece_at(&self, at: usize) -> Option<rune_text_types::EditPiece<'_>> {
        if matches!(self, TextFlow::Custom(_)) {
            return None;
        }
        let p = (*self).piece_at(at);
        Some(rune_text_types::EditPiece::new(p.layout, p.start, p.end, p.flow, p.isolates(), p.is_whole()))
    }

    #[inline]
    fn caret(&self, at: usize, side: crate::Affinity, size: f32) -> BoundingBox {
        (*self).caret(at, side, size)
    }

    #[inline]
    fn line_edge(&self, at: usize, end: bool) -> usize {
        (*self).line_edge(at, end)
    }

    #[inline]
    fn line_edge_with_affinity(&self, at: usize, side: crate::Affinity, end: bool) -> (usize, crate::Affinity) {
        (*self).line_edge_with_affinity(at, side, end)
    }

    #[inline]
    fn move_line(&self, at: usize, down: bool, goal: Option<f32>) -> Option<(usize, f32)> {
        (*self).move_line(at, down, goal)
    }
}

impl rune_text_types::VisualLineLayout for TextLayout {
    #[inline]
    fn visual_line(&self, caret: usize, affinity: crate::Affinity) -> (usize, usize) {
        self.view().visual_line(caret, affinity)
    }

    #[inline]
    fn at_visual_edge(&self, caret: usize, affinity: crate::Affinity, top: bool) -> bool {
        self.view().at_visual_edge(caret, affinity, top)
    }
}

impl Clone for ParagraphLayout {
    fn clone(&self) -> Self {
        let Self {
            id: _, paragraphs, line_widgets, width, full_width, height, max_width, align,
            text_indent, text_indent_px, hanging_indent, line_layouts, scale, code_block, whole,
            shaped_epoch, newline, blank_box, disjoint_spans, span_proof, keyed, lazy,
        } = self;
        Self {
            // Mint a fresh monotonic id on every clone (including `Rc::make_mut`) so mutating the
            // cloned layout can never masquerade under the original snapshot's id. Keep the outer
            // `Rc<Lazy>` clone intact so shared-lazy callers/tests keep their exact refcount.
            id: types::ParagraphLayoutId::next(),
            paragraphs: std::rc::Rc::clone(paragraphs),
            line_widgets: line_widgets.clone(),
            width: *width, full_width: *full_width, height: *height,
            max_width: *max_width, align: *align,
            text_indent: *text_indent, text_indent_px: *text_indent_px,
            hanging_indent: *hanging_indent, line_layouts: line_layouts.clone(),
            scale: *scale, code_block: *code_block, whole: *whole,
            shaped_epoch: shaped_epoch.clone(), newline: *newline, blank_box: *blank_box,
            disjoint_spans: *disjoint_spans, span_proof: *span_proof,
            keyed: keyed.clone(), lazy: lazy.clone(),
        }
    }
}

impl ParagraphLayout {
    /// Compact, ABA-safe geometry stamp `(id, shaped_epoch, whole, width_bits, scale_bits, digest)`
    /// for callers reusing derived line geometry (such as iOS `UITextInput` `FieldLine` lists)
    /// without retaining an `Rc<ParagraphLayout>`. The 128-bit per-paragraph `digest` is mixed
    /// during the redaction scan so unique-owner in-place `Rc::get_mut` / `Rc::make_mut` mutations
    /// that bypass `Clone` (including blank-paragraph height edits) still invalidate reuse.
    /// Returns `None` if the layout or any shaped paragraph is marked `redacted`.
    #[inline]
    #[doc(hidden)]
    pub fn unredacted_geometry_stamp(
        &self,
    ) -> Option<(std::num::NonZeroU64, u64, u64, u32, u32, (u64, u64))> {
        if self.lazy.as_deref().is_some_and(|l| l.redacted)
            || self.keyed.as_ref().and_then(|k| k.lazy_meta.as_deref()).is_some_and(|m| m.redacted)
        {
            return None;
        }
        let (mut h1, mut h2) = (0x9e37_79b9_7f4a_7c15u64, 0xbf58_476d_1ce4_e5b9u64);
        let mut mix = |v: u64| {
            h1 = (h1 ^ v).rotate_left(19).wrapping_mul(0x517c_c1b7_2722_0a95);
            h2 = (h2 ^ v.rotate_left(31)).rotate_left(27).wrapping_mul(0x94d0_49bb_1331_11eb);
        };
        mix(u64::from(self.height.to_bits()) | (u64::from(self.full_width.to_bits()) << 32));
        mix(self.paragraphs.len() as u64);
        mix(self.line_widgets.len() as u64);
        for w in &self.line_widgets {
            mix(u64::from(w.child) | (u64::from(w.y.to_bits()) << 32));
            mix(u64::from(w.height.to_bits()));
        }
        for p in self.paragraphs.iter() {
            let shaped = p.is_shaped();
            if shaped && p.layout.redacted.get() {
                return None;
            }
            let (rs, re, ry) = p.raw_span_y();
            mix(u64::from(p.height.to_bits()) | (u64::from(p.lines) << 32));
            mix(u64::from(p.y_frac.to_bits()) | (u64::from(ry) << 32));
            mix(u64::from(rs) | (u64::from(re) << 32));
            mix(u64::from(p.widths[0].to_bits()) | (u64::from(p.widths[1].to_bits()) << 32));
            mix(u64::from(p.flags));
            mix(std::rc::Rc::as_ptr(&p.layout).addr() as u64);
            if shaped {
                let bp = &*p.layout;
                mix(bp.layout_id.get());
                mix(std::sync::Arc::as_ptr(&bp.shaped).addr() as u64);
                mix(u64::from(bp.height.to_bits()) | (u64::from(bp.width.to_bits()) << 32));
                mix(u64::from(bp.full_width.to_bits()) | ((bp.lines.len() as u64) << 32));
                mix(bp.items.len() as u64);
            }
        }
        h1 = (h1 ^ (h2 >> 29)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h2 = (h2 ^ (h1 >> 31)).wrapping_mul(0x94d0_49bb_1331_11eb);
        Some((
            self.id.get(),
            self.shaped_epoch.get(),
            self.whole,
            self.width.to_bits(),
            self.scale.to_bits(),
            (h1, h2),
        ))
    }
}
