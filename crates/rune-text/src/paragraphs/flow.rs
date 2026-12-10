//! Read queries, hit-testing, caret geometry, and range boxes over a `TextFlow`.

use super::*;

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
            TextFlow::Paragraphs(p) => p.paragraphs.first().map_or(Flow::Ltr, |q| q.flow),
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
                crate::layout::line_metrics::line_height_lag(line.metrics(), cw, scale, multi)
            }
            TextFlow::Paragraphs(p) => {
                let Some(last) = p.paragraphs.last() else { return 0.0 };
                let Some(line) = last.layout.lines().next_back() else { return 0.0 };
                let multi = p.paragraphs.len() > 1 || last.layout.len() > 1;
                crate::layout::line_metrics::line_height_lag(line.metrics(), width, scale, multi)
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
                        q.end > q.start || crate::layout::line_metrics::layout_has_content(&q.layout)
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
            TextFlow::Custom(_) => Pieces { whole: None, paragraphs: [].iter().enumerate(), columns: None, disjoint_spans: false, nowrap_width: None, top, bottom },
            TextFlow::Single(l) => Pieces { whole: Some(Piece::whole(l)), paragraphs: [].iter().enumerate(), columns: None, disjoint_spans: false, nowrap_width: None, top, bottom },
            TextFlow::Columns(c) => Pieces { whole: None, paragraphs: [].iter().enumerate(), columns: Some((c, c.columns.iter().enumerate())), disjoint_spans: false, nowrap_width: None, top, bottom },
            TextFlow::Paragraphs(p) => {
                let from = p.paragraphs.partition_point(|q| q.y + q.height < top);
                let mut paragraphs = p.paragraphs.iter().enumerate();
                if from > 0 { paragraphs.nth(from - 1); }
                Pieces { whole: None, paragraphs, columns: None, disjoint_spans: p.disjoint_spans, nowrap_width: p.nowrap_rtl_width(), top, bottom }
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
                let ci = c.column_index_for_byte(at, parley::layout::Affinity::Downstream).unwrap_or(c.columns.len() - 1);
                Piece::of_column(ci, c, &c.columns[ci])
            }
            TextFlow::Paragraphs(p) => {
                let k = p.paragraphs.partition_point(|q| q.end < at).min(p.paragraphs.len() - 1);
                Piece::of_paragraph(k, &p.paragraphs[k], p.disjoint_spans, p.nowrap_rtl_width())
            }
        }
    }

    /// The piece at device row `y`, the first or last past either end.
    fn piece_at_y(self, y: f32) -> Piece<'a> {
        match self {
            TextFlow::Custom(_) => unreachable!("TextFlow::Custom has no Parley Piece"),
            TextFlow::Single(l) => Piece::whole(l),
            TextFlow::Columns(c) => c.columns.first().map_or_else(|| Piece::whole(&c.layout), |col| Piece::of_column(0, c, col)),
            TextFlow::Paragraphs(p) => {
                let mut k = p.paragraphs.partition_point(|q| q.y + q.height <= y).min(p.paragraphs.len() - 1);
                if k > 0 && y < p.paragraphs[k].y {
                    let prev_bot = p.paragraphs[k - 1].y + p.paragraphs[k - 1].height;
                    if y - prev_bot < p.paragraphs[k].y - y {
                        k -= 1;
                    }
                }
                Piece::of_paragraph(k, &p.paragraphs[k], p.disjoint_spans, p.nowrap_rtl_width())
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
    pub fn caret(self, at: usize, side: parley::layout::Affinity, size: f32) -> parley::BoundingBox {
        if let TextFlow::Custom(c) = self { return c.caret(at, side, size); }
        if let TextFlow::Columns(cl) = self {
            let c = parley::editing::Cursor::from_byte_index(&cl.layout, at, side);
            let mut bb = cursor_geometry(&c, &cl.layout, size);
            if let Some(col) = cl.column_for_byte(at, side) {
                bb.x0 += f64::from(col.x);
                bb.x1 += f64::from(col.x);
                bb.y0 += f64::from(col.y_offset);
                bb.y1 += f64::from(col.y_offset);
            }
            return bb;
        }
        let p = self.piece_at(at);
        if p.is_blank() {
            // An empty line's caret stands at its start: the right edge of a right-to-left one.
            let x = self.blank_start(&p, size) as f64;
            return parley::BoundingBox::new(x, p.y as f64, x + size as f64, (p.y + p.height) as f64);
        }
        let c = parley::editing::Cursor::from_byte_index(p.layout, p.shaped(at), side);
        let mut bb = cursor_geometry(&c, p.layout, size);
        (bb.x0, bb.x1, bb.y0, bb.y1) = (bb.x0 + p.x as f64, bb.x1 + p.x as f64, bb.y0 + p.y as f64, bb.y1 + p.y as f64);
        bb
    }

    /// Vertical line-box extent `(top, bottom)` in device px of the visual line holding content
    /// byte `at` on `side`: `[block_min_coord, block_max_coord]` (or `[p.y, p.y + p.height]` on a
    /// blank or unlined paragraph), matching [`Self::line_span`] and [`Self::block_lines`] so
    /// stacked lines never overlap or protrude above the field when a font has negative
    /// half-leading.
    #[doc(hidden)]
    pub fn line_bounds(self, at: usize, side: parley::layout::Affinity) -> (f32, f32) {
        if let TextFlow::Custom(c) = self { return c.line_bounds(at, side); }
        if let TextFlow::Columns(cl) = self {
            let y_off = cl.column_for_byte(at, side).map_or(0.0, |col| col.y_offset);
            let c = parley::editing::Cursor::from_byte_index(&cl.layout, at, side);
            return match cursor::line_block_bounds(&c, &cl.layout) {
                Some((y0, y1)) => (y_off + y0, y_off + y1),
                None => (0.0, cl.height),
            };
        }
        let p = self.piece_at(at);
        if p.is_blank() {
            return (p.y, p.y + p.height);
        }
        let c = parley::editing::Cursor::from_byte_index(p.layout, p.shaped(at), side);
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
                return Hit { index: 0, side: parley::layout::Affinity::Downstream, before: None };
            };
            let (lx, ly) = (x - col.x, y - col.y_offset);
            let cur = cursor::cursor_from_point_in_lines(&cl.layout, col.lines.clone(), lx, ly);
            let before = cursor::cluster_start_at_point_in_lines(&cl.layout, col.lines.clone(), lx, ly)
                .or_else(|| {
                    (cur.affinity() == parley::layout::Affinity::Upstream)
                        .then(|| cur.index().checked_sub(1).and_then(|b| parley::Cluster::from_byte_index(&cl.layout, b)))
                        .flatten()
                        .filter(|cl| !cl.is_hard_line_break())
                        .map(|cl| cl.text_range().start)
                });
            return Hit { index: cur.index(), side: cur.affinity(), before };
        }
        let p = self.piece_at_y(y);
        if p.is_blank() {
            return Hit { index: p.start, side: parley::layout::Affinity::Downstream, before: None };
        }
        let cur = cursor_from_point(p.layout, x - p.x, y - p.y);
        let before = cursor::cluster_start_at_point(p.layout, x - p.x, y - p.y)
            .map(|b| p.content(b))
            .or_else(|| {
                (cur.affinity() == parley::layout::Affinity::Upstream)
                    .then(|| cur.index().checked_sub(1).and_then(|b| parley::Cluster::from_byte_index(p.layout, b)))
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
        p.content(line_edge(p.layout, p.shaped(at), end))
    }

    /// Like [`Self::line_edge`], preserving affinity for soft-wrapped line ends.
    #[doc(hidden)]
    pub fn line_edge_with_affinity(self, at: usize, side: parley::layout::Affinity, end: bool) -> (usize, parley::layout::Affinity) {
        if let TextFlow::Custom(c) = self { return c.line_edge_with_affinity(at, side, end); }
        let p = self.piece_at(at);
        if p.is_blank() { return (p.start, parley::layout::Affinity::Downstream); }
        let (byte, aff) = cursor::line_edge_with_affinity(p.layout, p.shaped(at), side, end);
        (p.content(byte), aff)
    }

    /// Returns `(line, total)` — the 0-based visual line index (`0..total`) holding content byte
    /// `at` with `side` affinity, and the total visual line count (`total >= 1`).
    ///
    /// At a soft-wrap boundary byte, [`Affinity::Upstream`](parley::layout::Affinity::Upstream)
    /// resolves to the end of the preceding visual line and
    /// [`Affinity::Downstream`](parley::layout::Affinity::Downstream) to the start of the next.
    /// After an explicit line break (`\n`), both affinities resolve to the new line. An empty flow
    /// reports `(0, 1)`.
    pub fn visual_line(self, at: usize, side: parley::layout::Affinity) -> (usize, usize) {
        match self {
            TextFlow::Custom(c) => c.visual_line(at, side),
            TextFlow::Single(l) => single_visual_line(l, at, side),
            TextFlow::Columns(c) => single_visual_line(&c.layout, at, side),
            TextFlow::Paragraphs(pl) => {
                if pl.paragraphs.is_empty() {
                    return (0, 1);
                }
                let p = self.piece_at(at);
                let mut before = 0usize;
                let mut total = 0usize;
                for (k, q) in pl.paragraphs.iter().enumerate() {
                    let count = para_visual_lines(q);
                    if k < p.index {
                        before += count;
                    }
                    total += count;
                }
                let local = para_local_line(pl, &p, at, side);
                let total = total.max(1);
                ((before + local).min(total - 1), total)
            }
        }
    }

    /// Whether content byte `at` (with `side` affinity) lies on the first (`top`) or last
    /// (`!top`) visual line of this flow.
    ///
    /// Equivalent to checking `line == 0` / `line + 1 >= total` on [`Self::visual_line`], without
    /// scanning every paragraph of a multi-paragraph layout.
    pub fn at_visual_edge(self, at: usize, side: parley::layout::Affinity, top: bool) -> bool {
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

    fn move_line_impl(self, pl: &ParagraphLayout, at: usize, side: parley::layout::Affinity, down: bool, goal: Option<f32>, strict: bool) -> Option<(usize, parley::layout::Affinity, f32)> {
        let p = self.piece_at(at);
        let (x, line) = if p.is_blank() || p.layout.is_empty() {
            (self.blank_start(&p, 0.0), 0)
        } else {
            let c = parley::editing::Cursor::from_byte_index(p.layout, p.shaped(at), side);
            let bb = cursor_geometry(&c, p.layout, 0.0);
            let mid = ((bb.y0 + bb.y1) * 0.5) as f32;
            let li = cursor::line_for_offset(p.layout, mid).map_or(p.layout.len() - 1, |(i, _)| i);
            (bb.x0 as f32 + p.x, li)
        };
        let x = goal.unwrap_or(x);
        let lines = p.layout.len().max(1);
        let (k, line) = match down {
            true if line + 1 < lines => (p.index, line + 1),
            true if p.index + 1 < pl.paragraphs.len() => (p.index + 1, 0),
            true => return None,
            false if line > 0 => (p.index, line - 1),
            false if p.index > 0 => (p.index - 1, pl.paragraphs[p.index - 1].layout.len().max(1) - 1),
            false => return (!strict).then_some((0, parley::layout::Affinity::Downstream, x)),
        };
        let t = Piece::of_paragraph(k, &pl.paragraphs[k], pl.disjoint_spans, pl.nowrap_rtl_width());
        let hit = if t.is_blank() { None } else { cursor::hit_line_middle(t.layout, line, x - t.x) };
        let Some(hit) = hit else {
            return Some((t.start, parley::layout::Affinity::Downstream, x));
        };
        Some((t.content(hit.index()), hit.affinity(), x))
    }

    /// Like [`Self::move_line`], preserving affinity and returning `None` at both the top and
    /// bottom visual lines so multi-text navigation can cross to adjacent texts.
    #[doc(hidden)]
    pub fn move_line_strict(self, at: usize, side: parley::layout::Affinity, down: bool, goal: Option<f32>) -> Option<(usize, parley::layout::Affinity, f32)> {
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
    pub fn edge_line_hit(self, x: f32, first: bool) -> (usize, parley::layout::Affinity) {
        match self {
            TextFlow::Custom(c) => c.edge_line_hit(x, first),
            TextFlow::Single(l) => {
                if l.is_empty() { return (0, parley::layout::Affinity::Downstream); }
                let idx = if first { 0 } else { l.len() - 1 };
                let Some(hit) = cursor::hit_line_middle(l, idx, x) else { return (0, parley::layout::Affinity::Downstream) };
                (hit.index(), hit.affinity())
            }
            TextFlow::Columns(cl) => {
                let col = if first { cl.columns.first() } else { cl.columns.last() };
                let Some(col) = col else { return (0, parley::layout::Affinity::Downstream) };
                let idx = if first { col.lines.start } else { col.lines.end - 1 };
                let Some(line) = cl.layout.get(idx) else { return (0, parley::layout::Affinity::Downstream) };
                let m = *line.metrics();
                let hit = cursor::cursor_from_point_in_lines(&cl.layout, col.lines.clone(), x - col.x, (m.block_min_coord + m.block_max_coord) * 0.5);
                (hit.index(), hit.affinity())
            }
            TextFlow::Paragraphs(pl) => {
                if pl.paragraphs.is_empty() { return (0, parley::layout::Affinity::Downstream); }
                let k = if first { 0 } else { pl.paragraphs.len() - 1 };
                let t = Piece::of_paragraph(k, &pl.paragraphs[k], pl.disjoint_spans, pl.nowrap_rtl_width());
                if t.is_blank() || t.layout.is_empty() {
                    return (t.start, parley::layout::Affinity::Downstream);
                }
                let li = if first { 0 } else { t.layout.len() - 1 };
                let Some(hit) = cursor::hit_line_middle(t.layout, li, x - t.x) else { return (t.start, parley::layout::Affinity::Downstream) };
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
            TextFlow::Columns(cl) => return move_line_columns(cl, at, parley::layout::Affinity::Downstream, down, goal, false).map(|(i, _, x)| (i, x)),
            TextFlow::Paragraphs(pl) => pl,
        };
        self.move_line_impl(pl, at, parley::layout::Affinity::Downstream, down, goal, false)
            .map(|(i, _, x)| (i, x))
    }

    /// Extends `p`'s trailing box or appends a newline box when `a..b` crosses `p`'s line break.
    pub(crate) fn push_newline_box(self, pl: &ParagraphLayout, p: &Piece<'_>, a: usize, b: usize, boxes: &mut Vec<(parley::BoundingBox, usize)>) {
        if p.index + 1 >= pl.paragraphs.len() || a > p.end || p.end >= b { return; }
        if let Some((li, line)) = p.layout.lines().enumerate().next_back().filter(|_| !p.is_blank()) {
            let m = line.metrics();
            let (top, bot) = (m.block_min_coord.min(m.content_block_min_coord) as f64, m.block_max_coord.max(m.content_block_max_coord) as f64);
            let (ws, rtl, x) = (cursor::newline_width(&line, pl.newline), p.flow == Flow::Rtl, (m.inline_min_coord + m.offset) as f64);
            let on_line = boxes.iter_mut().filter(|(_, idx)| *idx == li);
            let edge = if rtl { on_line.min_by(|l, r| l.0.x0.total_cmp(&r.0.x0)) } else { on_line.max_by(|l, r| l.0.x1.total_cmp(&r.0.x1)) };
            match (edge, rtl) {
                (Some((bb, _)), false) => bb.x1 += ws,
                (Some((bb, _)), true) => bb.x0 -= ws,
                (None, false) => boxes.push((parley::BoundingBox::new(x + m.advance as f64, top, x + m.advance as f64 + ws, bot), li)),
                (None, true) => boxes.push((parley::BoundingBox::new(x - ws, top, x, bot), li)),
            }
        } else {
            let x = self.blank_start(p, pl.newline) as f64;
            boxes.push((parley::BoundingBox::new(x, 0.0, x + pl.newline as f64, p.height as f64), 0));
        }
    }

    /// 0-based visual line index offset for `piece` within this text flow.
    #[doc(hidden)]
    pub fn piece_line_offset(self, piece: &Piece<'_>) -> usize {
        match self {
            TextFlow::Paragraphs(pl) => pl.paragraph_line_offset(piece.index),
            TextFlow::Single(_) | TextFlow::Columns(_) | TextFlow::Custom(_) => 0,
        }
    }

    /// Boxes covering content bytes `a..b`, each with its line's baseline (see
    /// [`range_boxes`](crate::range_boxes)); a selected line break between paragraphs shows at the
    /// end of the line it ends, on the side its paragraph ends.
    pub fn range_boxes(self, a: usize, b: usize, pill_boxes: bool) -> Vec<(parley::BoundingBox, f32)> {
        self.range_boxes_with_lines(a, b, pill_boxes).into_iter().map(|(bb, base, _)| (bb, base)).collect()
    }

    /// Like [`Self::range_boxes`], returning `(box, baseline, visual_line_index)` per visual line.
    #[doc(hidden)]
    pub fn range_boxes_with_lines(self, a: usize, b: usize, pill_boxes: bool) -> Vec<(parley::BoundingBox, f32, usize)> {
        let baseline = |l: &Layout<Ink>, i: usize| l.get(i).map_or(0.0, |line| line.metrics().baseline);
        let pl = match self {
            TextFlow::Custom(c) => return c.range_boxes_with_lines(a, b),
            TextFlow::Single(l) => return range_boxes(l, a, b, pill_boxes).into_iter().map(|(bb, i)| (bb, baseline(l, i), i)).collect(),
            TextFlow::Columns(cl) => {
                if a >= b { return Vec::new(); }
                let boxes = range_boxes(&cl.layout, a, b, pill_boxes);
                let mut out = Vec::with_capacity(boxes.len());
                for (mut bb, i) in boxes {
                    let Some(col) = cl.column_for_line(i) else { continue };
                    let (x, y) = (f64::from(col.x), f64::from(col.y_offset));
                    bb.x0 += x; bb.x1 += x; bb.y0 += y; bb.y1 += y;
                    out.push((bb, baseline(&cl.layout, i) + col.y_offset, i));
                }
                return out;
            }
            TextFlow::Paragraphs(pl) => pl,
        };
        let mut out = Vec::new();
        if a >= b { return out; }
        for p in pl.paragraph_window(a, b) {
            let (x, y, base_line) = (p.x as f64, p.y as f64, pl.paragraph_line_offset(p.index));
            let mut boxes = p.clip(a, b).map_or_else(Vec::new, |(sa, sb)| range_boxes(p.layout, sa, sb, pill_boxes));
            self.push_newline_box(pl, &p, a, b, &mut boxes);
            let blank = p.is_blank();
            out.extend(boxes.into_iter().map(|(mut bb, i)| {
                bb.x0 += x; bb.x1 += x; bb.y0 += y; bb.y1 += y;
                let base = if blank { pl.blank_box[0] } else { p.layout.get(i).map_or(pl.blank_box[0], |line| line.metrics().baseline) };
                (bb, base + p.y, base_line + i)
            }));
        }
        out
    }

    /// Inline font-metric boxes (`[x0, baseline - ascent, x1, baseline + descent]` in device px)
    /// covering content bytes `a..b`, matching Blink's `Range::getBoundingClientRect()`. Falls
    /// back to the line box when no glyph run overlaps the range.
    pub fn inline_range_boxes(self, a: usize, b: usize) -> Vec<parley::BoundingBox> {
        let piece_boxes = |l: &Layout<Ink>, sa: usize, sb: usize, x_off: f64, y_off: f64, out: &mut Vec<parley::BoundingBox>| {
            let mut pill_lookup = None;
            for (bb, line_idx) in range_boxes(l, sa, sb, false) {
                let (mut y0, mut y1) = (bb.y0, bb.y1);
                if let Some(line) = l.get(line_idx) {
                    let (bx0, bx1) = (bb.x0 as f32, bb.x1 as f32);
                    let (mut min_y, mut max_y) = (f32::INFINITY, f32::NEG_INFINITY);
                    let (mut any_min_y, mut any_max_y) = (f32::INFINITY, f32::NEG_INFINITY);
                    for item in line.items() {
                        let parley::PositionedLayoutItem::GlyphRun(gr) = item else { continue };
                        let run = gr.run();
                        if is_hidden_size(run.font_size()) {
                            continue;
                        }
                        let r = run.text_range();
                        if r.start < sb && sa < r.end {
                            let fm = run.font_metrics();
                            let base = gr.baseline();
                            let (ry0, ry1) = (base - fm.ascent, base + fm.descent.abs());
                            any_min_y = any_min_y.min(ry0);
                            any_max_y = any_max_y.max(ry1);
                            if bx1 <= bx0 || gr.advance() <= 0.0 || (gr.offset() + gr.advance() > bx0 + 1e-3 && gr.offset() < bx1 - 1e-3) {
                                min_y = min_y.min(ry0);
                                max_y = max_y.max(ry1);
                            }
                        }
                    }
                    if min_y > max_y && any_min_y <= any_max_y {
                        (min_y, max_y) = (any_min_y, any_max_y);
                    }
                    cursor::for_each_pill_box_with_lookup(l, &line, true, &mut pill_lookup, |ib, start, end| {
                        if let Some(end) = end && start < sb && sa < end {
                            (min_y, max_y) = (min_y.min(ib.y), max_y.max(ib.y + ib.height));
                        }
                    });
                    if min_y <= max_y {
                        y0 = f64::from(min_y);
                        y1 = f64::from(max_y);
                    }
                }
                out.push(parley::BoundingBox::new(bb.x0 + x_off, y0 + y_off, bb.x1 + x_off, y1 + y_off));
            }
        };
        let mut out = Vec::new();
        if a >= b {
            return out;
        }
        match self {
            TextFlow::Custom(c) => return c.inline_range_boxes(a, b),
            TextFlow::Single(l) => piece_boxes(l, a, b, 0.0, 0.0, &mut out),
            TextFlow::Columns(cl) => {
                let mut raw = Vec::new();
                piece_boxes(&cl.layout, a, b, 0.0, 0.0, &mut raw);
                let line_indices: Vec<usize> = range_boxes(&cl.layout, a, b, false).into_iter().map(|(_, li)| li).collect();
                for (mut bb, li) in raw.into_iter().zip(line_indices) {
                    let Some(col) = cl.column_for_line(li) else { continue };
                    let (x, y) = (f64::from(col.x), f64::from(col.y_offset));
                    bb.x0 += x;
                    bb.x1 += x;
                    bb.y0 += y;
                    bb.y1 += y;
                    out.push(bb);
                }
            }
            TextFlow::Paragraphs(pl) => {
                for p in pl.paragraph_window(a, b) {
                    if let Some((sa, sb)) = p.clip(a, b) {
                        piece_boxes(p.layout, sa, sb, p.x as f64, p.y as f64, &mut out);
                    }
                }
            }
        }
        out
    }

    /// The span its lines cover across, from the leftmost line start to the rightmost end, or
    /// `None` with no lines.
    pub fn extent(self) -> Option<(f32, f32)> {
        if let TextFlow::Custom(c) = self { return c.extent(); }
        let (lo, hi) = self.pieces().flat_map(|p| {
            let x = p.x;
            p.line_range().filter_map(move |li| p.layout.get(li)).map(move |l| {
                let m = l.metrics();
                (x + m.inline_min_coord + m.offset, m.advance)
            })
        })
            .fold((f32::MAX, f32::NEG_INFINITY), |(lo, hi), (start, advance)| (lo.min(start), hi.max(start + advance)));
        (lo <= hi).then_some((lo, hi))
    }

    /// Contiguous vertical extent `(top, bottom)` in device px of all visual lines intersecting
    /// content bytes `start..end`, or `None` when no line intersects it.
    #[doc(hidden)]
    pub fn line_span(self, start: usize, end: usize, line_px: f32) -> Option<(f32, f32)> {
        if start >= end {
            return None;
        }
        let line_bounds = |line: &parley::Line<'_, Ink>| {
            let m = line.metrics();
            let bot = if m.block_max_coord > m.block_min_coord {
                m.block_max_coord
            } else {
                m.block_min_coord + line_px
            };
            (m.block_min_coord, bot)
        };
        match self {
            TextFlow::Custom(c) => c.line_span(start, end, line_px),
            TextFlow::Single(layout) => {
                let mut span: Option<(f32, f32)> = None;
                for line in layout.lines() {
                    let r = line.text_range();
                    if r.start < end && start < r.end {
                        let (t, b) = line_bounds(&line);
                        span = Some(match span {
                            Some((lo, hi)) => (lo.min(t), hi.max(b)),
                            None => (t, b),
                        });
                    }
                }
                span
            }
            TextFlow::Columns(cl) => {
                let mut span: Option<(f32, f32)> = None;
                for col in &cl.columns {
                    for li in col.lines.clone() {
                        let Some(line) = cl.layout.get(li) else { continue };
                        let r = line.text_range();
                        if r.start < end && start < r.end {
                            let (t, b) = line_bounds(&line);
                            let (t, b) = (col.y_offset + t, col.y_offset + b);
                            span = Some(match span {
                                Some((lo, hi)) => (lo.min(t), hi.max(b)),
                                None => (t, b),
                            });
                        }
                    }
                }
                span
            }
            TextFlow::Paragraphs(pl) => {
                let lo = pl.paragraphs.partition_point(|q| q.end < start || (q.end == start && q.start < q.end));
                let hi = pl.paragraphs.partition_point(|q| q.start < end);
                if lo >= hi {
                    return None;
                }
                let para_span = |k: usize, q: &Paragraph| -> (f32, f32) {
                    if !q.shaped || q.start == q.end {
                        return (q.y, q.y + q.height);
                    }
                    let piece = Piece::of_paragraph(k, q, pl.disjoint_spans, pl.nowrap_rtl_width());
                    let Some((sa, sb)) = piece.clip(start, end) else {
                        return (q.y, q.y + q.height);
                    };
                    let mut span: Option<(f32, f32)> = None;
                    for line in piece.layout.lines() {
                        let r = line.text_range();
                        if r.start < sb && sa < r.end {
                            let (t, b) = line_bounds(&line);
                            span = Some(match span {
                                Some((a, c)) => (a.min(t), c.max(b)),
                                None => (t, b),
                            });
                        }
                    }
                    match span {
                        Some((t, b)) => (q.y + t, q.y + b),
                        None => (q.y, q.y + q.height),
                    }
                };
                let (top, bot0) = para_span(lo, &pl.paragraphs[lo]);
                let bot = if hi - 1 == lo { bot0 } else { para_span(hi - 1, &pl.paragraphs[hi - 1]).1 };
                Some((top, bot.max(top)))
            }
        }
    }

    /// Its lines top to bottom, each marked when a paragraph ends with it.
    #[doc(hidden)] pub fn block_lines(self, line_px: f32) -> Vec<BlockLine> {
        if let TextFlow::Custom(c) = self { return c.block_lines(line_px); }
        let mut out = Vec::new();
        for p in self.pieces() {
            let at = out.len();
            for li in p.line_range() {
                let Some(line) = p.layout.get(li) else { continue };
                let m = line.metrics();
                let bottom = if m.block_max_coord > m.block_min_coord { m.block_max_coord } else { m.block_min_coord + line_px };
                out.push(BlockLine { top: p.y + m.block_min_coord, bottom: p.y + bottom, baseline: p.y + m.baseline, last: line.break_reason() == parley::BreakReason::Explicit });
            }
            if !p.whole {
                if out.len() == at {
                    out.push(BlockLine { top: p.y, bottom: p.y + p.height, baseline: p.y + p.height * 0.8, last: false });
                }
                if let Some(l) = out.last_mut() { l.last = true; }
            }
        }
        out
    }
}

fn single_visual_line(
    layout: &Layout<Ink>,
    at: usize,
    side: parley::layout::Affinity,
) -> (usize, usize) {
    let n = layout.len();
    if n == 0 {
        return (0, 1);
    }
    let trailing_explicit = layout
        .get(n - 1)
        .filter(|line| {
            line.break_reason() == parley::BreakReason::Explicit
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

pub(super) fn para_visual_lines(q: &Paragraph) -> usize {
    if q.shaped {
        if q.start == q.end { 1 } else { q.layout.len().max(1) }
    } else {
        (q.lines as usize).max(1)
    }
}

fn para_local_line(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    at: usize,
    side: parley::layout::Affinity,
) -> usize {
    if p.is_blank() {
        return 0;
    }
    let q = &pl.paragraphs[p.index];
    if !q.shaped {
        if q.lines <= 1 {
            return 0;
        }
        let Some(lazy) = pl.lazy.as_deref() else { return 0 };
        let end = at.clamp(q.start, q.end).min(lazy.content.len());
        let start = q.start.min(end);
        return count_newlines(&lazy.content.as_bytes()[start..end])
            .min((q.lines as usize).saturating_sub(1));
    }
    if p.layout.is_empty() {
        return 0;
    }
    cursor::line_for_cursor(p.layout, p.shaped(at), side).map_or(0, |(li, _)| li)
}
