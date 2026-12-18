//! Incremental and zero-list device-pixel bounding-box queries over a [`TextFlow`].

use super::edge_bounds::RangeEdgeBounds;
use super::{
    Alignment, BoundingBox, BreakReason, Flow, ParagraphLayout, Piece, TextFlow, cursor,
    range_boxes,
};

/// Paragraph span per aligned interior summary slot inside [`RangeBoundsCache`].
const GROUP_SIZE: usize = 128;

/// Maximum one-sided paragraph delta handled incrementally before a single-pass rebuild avoids
/// scanning newly completed aligned groups twice.
const MAX_INCREMENTAL_GROW: usize = GROUP_SIZE * 4;

#[cfg(test)]
thread_local! {
    static RANGE_BOUNDS_PARA_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[inline]
fn note_para_visit() {
    RANGE_BOUNDS_PARA_VISITS.with(|c| c.set(c.get().saturating_add(1)));
}

#[cfg(not(test))]
#[inline(always)]
fn note_para_visit() {}

/// Returns and resets the number of paragraph records inspected by `range_bounds*` on this thread.
#[cfg(test)]
pub(in crate::paragraphs) fn take_range_bounds_para_visits() -> usize {
    RANGE_BOUNDS_PARA_VISITS.with(|c| c.replace(0))
}

/// Union result for a contiguous sequence of visual lines or paragraphs in ascending line order.
///
/// `Bounds(bb)` holds the invariant that every emitted box is finite with `y0 <= y1`, `bb.y0` is
/// the first line group's minimum `y0` (and `<=` every later line group's `y0`), and `bb.y1` is
/// the last line group's maximum `y1` (and `>=` every earlier line group's `y1`). Because
/// adjacent-line overlap clamping never decreases any `y0`, never increases any `y1`, and leaves
/// the first line's `y0` and last line's `y1` untouched, `bb` matches the clamped union
/// bit-for-bit even across fractional-scale 1 px line overlaps. Any violation yields `Complex`,
/// which falls back to folding [`TextFlow::range_boxes_with_lines`].
#[derive(Clone, Copy, Debug)]
enum SpanResult {
    Empty,
    Bounds(RangeEdgeBounds),
    Complex,
}

impl SpanResult {
    #[inline]
    fn from_line(bb: BoundingBox) -> Self {
        if bb.x0.is_finite() && bb.y0.is_finite() && bb.x1.is_finite() && bb.y1.is_finite() && bb.y0 <= bb.y1 {
            Self::Bounds(RangeEdgeBounds::single_line(bb))
        } else {
            Self::Complex
        }
    }

    #[inline]
    fn merge(self, next: Self) -> Self {
        match (self, next) {
            (Self::Empty, other) | (other, Self::Empty) => other,
            (Self::Complex, _) | (_, Self::Complex) => Self::Complex,
            (Self::Bounds(l), Self::Bounds(r)) if l.bounds.y0 <= r.bounds.y0 && l.bounds.y1 <= r.bounds.y1 => {
                Self::Bounds(l.merge_line_group(r))
            }
            _ => Self::Complex,
        }
    }
}

/// Reusable scratch buffers and shared waiting-line shaping budget across paragraph visits.
struct WaitingScratch {
    out: Vec<(BoundingBox, f32, usize)>,
    tops: Vec<f64>,
    boxes: Vec<(BoundingBox, usize)>,
    intervals: Vec<(f64, f64, f64, f64)>,
    budget: usize,
    budget_used: bool,
}

impl WaitingScratch {
    #[inline]
    fn new(budget: usize) -> Self {
        Self {
            out: Vec::new(),
            tops: Vec::new(),
            boxes: Vec::new(),
            intervals: Vec::new(),
            budget,
            budget_used: false,
        }
    }
}

#[inline]
fn fold_boxes(boxes: impl IntoIterator<Item = BoundingBox>) -> Option<RangeEdgeBounds> {
    RangeEdgeBounds::from_boxes(boxes)
}

fn fold_line_boxes(boxes: impl IntoIterator<Item = (BoundingBox, usize)>) -> SpanResult {
    let mut acc = SpanResult::Empty;
    let mut cur: Option<(usize, RangeEdgeBounds)> = None;
    for (bb, li) in boxes {
        if !bb.x0.is_finite() || !bb.y0.is_finite() || !bb.x1.is_finite() || !bb.y1.is_finite() || bb.y0 > bb.y1 {
            return SpanResult::Complex;
        }
        match cur {
            Some((cli, ref mut cbb)) if cli == li => cbb.push_same_line(bb),
            Some((cli, cbb)) => {
                if li < cli { return SpanResult::Complex; }
                acc = acc.merge(SpanResult::Bounds(cbb));
                if matches!(acc, SpanResult::Complex) { return SpanResult::Complex; }
                cur = Some((li, RangeEdgeBounds::single_line(bb)));
            }
            None => cur = Some((li, RangeEdgeBounds::single_line(bb))),
        }
    }
    if let Some((_, cbb)) = cur {
        acc = acc.merge(SpanResult::Bounds(cbb));
    }
    acc
}

fn para_boxes_fallback(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    a: usize,
    b: usize,
    pill_boxes: bool,
    ws: &mut WaitingScratch,
) -> SpanResult {
    let flow = TextFlow::Paragraphs(pl);
    if let Some((sa, sb)) = p.clip(a, b) {
        cursor::range_boxes_into(p.layout, sa, sb, pill_boxes, &mut ws.boxes, &mut ws.intervals);
    } else {
        ws.boxes.clear();
    }
    flow.push_newline_box(pl, p, a, b, &mut ws.boxes);
    fold_line_boxes(ws.boxes.drain(..).map(|(mut bb, li)| {
        bb.x0 += p.x;
        bb.x1 += p.x;
        bb.y0 += p.y;
        bb.y1 += p.y;
        (bb, li)
    }))
}

fn para_full_plain_shaped(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    nl_selected: bool,
) -> Option<SpanResult> {
    if !p.is_shaped_identity_paragraph()
        || p.layout.inline_boxes().next().is_some()
        || p.layout.alignment() == Alignment::Justify
    {
        return None;
    }
    let n = p.layout.len();
    if n == 0 {
        return None;
    }
    let sb = p.end - p.start;
    let last_li = n - 1;
    let mut acc = SpanResult::Empty;
    let mut nl_applied = false;
    for line_ix in 0..n {
        let line = p.layout.get(line_ix)?;
        let lr = line.text_range();
        if lr.start > lr.end || lr.end == 0 {
            continue;
        }
        if lr.start >= sb {
            break;
        }
        if lr.end > sb
            || (line.break_reason() == BreakReason::Explicit
                && lr.end > lr.start
                && lr.end - 1 < sb)
        {
            return None;
        }
        let m = line.metrics();
        let line_min = m.block_min_coord.min(m.content_block_min_coord) as f64;
        let line_max = m.block_max_coord.max(m.content_block_max_coord) as f64;
        let start = (m.inline_min_coord + m.offset) as f64;
        let end = start + m.advance as f64;
        if end > start {
            let (mut bx0, mut bx1) = (start as f32, end as f32);
            if nl_selected && line_ix == last_li {
                let ws = cursor::newline_width(&line, pl.newline) as f32;
                if p.flow == Flow::Rtl {
                    bx0 -= ws;
                } else {
                    bx1 += ws;
                }
                nl_applied = true;
            }
            let bb = BoundingBox::new(
                bx0 + p.x,
                line_min as f32 + p.y,
                bx1 + p.x,
                line_max as f32 + p.y,
            );
            acc = acc.merge(SpanResult::from_line(bb));
            if matches!(acc, SpanResult::Complex) {
                return Some(SpanResult::Complex);
            }
        }
    }
    if nl_selected && !nl_applied {
        let line = p.layout.get(last_li)?;
        let m = line.metrics();
        let top = m.block_min_coord.min(m.content_block_min_coord) as f64;
        let bot = m.block_max_coord.max(m.content_block_max_coord) as f64;
        let (ws, x) = (
            cursor::newline_width(&line, pl.newline),
            (m.inline_min_coord + m.offset) as f64,
        );
        let (bx0, bx1) = if p.flow == Flow::Rtl {
            ((x - ws) as f32, x as f32)
        } else {
            (
                (x + m.advance as f64) as f32,
                (x + m.advance as f64 + ws) as f32,
            )
        };
        let bb = BoundingBox::new(bx0 + p.x, top as f32 + p.y, bx1 + p.x, bot as f32 + p.y);
        acc = acc.merge(SpanResult::from_line(bb));
    }
    Some(acc)
}

fn para_bounds(
    pl: &ParagraphLayout,
    k: usize,
    a: usize,
    b: usize,
    pill_boxes: bool,
    ws: &mut WaitingScratch,
) -> SpanResult {
    note_para_visit();
    let p = pl.piece_of(k);
    if !p.shaped && !p.is_blank() {
        ws.out.clear();
        ws.tops.clear();
        let before = ws.budget;
        super::waiting::push_range_boxes(pl, &p, a, b, &mut ws.out, &mut ws.tops, &mut ws.budget);
        if ws.budget != before {
            ws.budget_used = true;
        }
        return fold_line_boxes(ws.out.drain(..).map(|(bb, _, li)| (bb, li)));
    }
    let nl_selected = k + 1 < pl.paragraphs.len() && a <= p.end && p.end < b;
    if p.is_blank() {
        if !nl_selected {
            return SpanResult::Empty;
        }
        let x = TextFlow::Paragraphs(pl).blank_start(&p, pl.newline) as f64;
        return SpanResult::from_line(BoundingBox::new(
            x as f32 + p.x,
            p.y,
            (x as f32 + pl.newline) + p.x,
            p.height + p.y,
        ));
    }
    if a <= p.start
        && p.end <= b
        && let Some(res) = para_full_plain_shaped(pl, &p, nl_selected)
    {
        return res;
    }
    para_boxes_fallback(pl, &p, a, b, pill_boxes, ws)
}

#[inline]
fn scan_group(
    pl: &ParagraphLayout,
    g: usize,
    pill_boxes: bool,
    ws: &mut WaitingScratch,
) -> SpanResult {
    scan_full_range(pl, g * GROUP_SIZE, (g + 1) * GROUP_SIZE, pill_boxes, ws)
}

fn scan_full_range(
    pl: &ParagraphLayout,
    start: usize,
    end: usize,
    pill_boxes: bool,
    ws: &mut WaitingScratch,
) -> SpanResult {
    let mut acc = SpanResult::Empty;
    for k in start..end {
        acc = acc.merge(para_bounds(pl, k, 0, usize::MAX, pill_boxes, ws));
    }
    acc
}

fn finish_span(
    pl: &ParagraphLayout,
    a: usize,
    b: usize,
    pill_boxes: bool,
    span: SpanResult,
) -> Option<RangeEdgeBounds> {
    match span {
        SpanResult::Empty => None,
        SpanResult::Bounds(bb) => Some(bb),
        SpanResult::Complex => fold_boxes(
            TextFlow::Paragraphs(pl)
                .range_boxes_with_lines(a, b, pill_boxes)
                .into_iter()
                .map(|(bb, _, _)| bb),
        ),
    }
}

#[inline]
fn layout_stamp(pl: &ParagraphLayout) -> (std::num::NonZeroU64, u64, u64, u32, u32) {
    let (w, s) = (pl.width.to_bits(), pl.scale.to_bits());
    (pl.id(), pl.shaped_epoch.get(), pl.whole, w, s)
}

/// Non-owning interior summary for incremental single-range [`TextFlow::range_bounds_with_cache`]
/// updates on a fixed [`ParagraphLayout`].
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct RangeBoundsCache {
    layout_stamp: (std::num::NonZeroU64, u64, u64, u32, u32),
    a: usize,
    b: usize,
    pill_boxes: bool,
    from: usize,
    to: usize,
    head: SpanResult,
    tail: SpanResult,
    mid_start: usize,
    mid_end: usize,
    mid: SpanResult,
    /// Aligned `GROUP_SIZE`-paragraph full-bounds summaries for `group_base..group_base + len`
    /// covering every aligned block strictly inside `mid_start..mid_end` when `!budget_sensitive`.
    group_base: usize,
    groups: Vec<SpanResult>,
    mid_end_budget: usize,
    budget_sensitive: bool,
}

impl RangeBoundsCache {
    /// Heap bytes owned by this cache's aligned paragraph-group table.
    #[inline]
    #[doc(hidden)]
    pub fn heap_bytes(&self) -> usize {
        self.groups
            .capacity()
            .saturating_mul(std::mem::size_of::<SpanResult>())
    }

    #[inline]
    fn finish(&self, pl: &ParagraphLayout) -> Option<RangeEdgeBounds> {
        finish_span(
            pl,
            self.a,
            self.b,
            self.pill_boxes,
            self.head.merge(self.mid).merge(self.tail),
        )
    }

    fn build(
        pl: &ParagraphLayout,
        a: usize,
        b: usize,
        from: usize,
        to: usize,
        pill_boxes: bool,
    ) -> (Self, Option<RangeEdgeBounds>) {
        let mut ws = WaitingScratch::new(super::waiting::MAX_RANGE_SHAPED_LINES);
        let head = para_bounds(pl, from, a, b, pill_boxes, &mut ws);
        let (mid_start, mid_end) = (from + 1, to - 1);
        let g_lo = mid_start.div_ceil(GROUP_SIZE);
        let g_hi = mid_end / GROUP_SIZE;
        let (mid, group_base, groups) = if g_lo < g_hi {
            let mut acc = scan_full_range(pl, mid_start, g_lo * GROUP_SIZE, pill_boxes, &mut ws);
            let mut groups = Vec::with_capacity(g_hi - g_lo);
            for g in g_lo..g_hi {
                let gb = scan_group(pl, g, pill_boxes, &mut ws);
                acc = acc.merge(gb);
                groups.push(gb);
            }
            acc = acc.merge(scan_full_range(
                pl,
                g_hi * GROUP_SIZE,
                mid_end,
                pill_boxes,
                &mut ws,
            ));
            if ws.budget_used {
                groups.clear();
            }
            (acc, g_lo, groups)
        } else {
            (
                scan_full_range(pl, mid_start, mid_end, pill_boxes, &mut ws),
                0,
                Vec::new(),
            )
        };
        let mid_end_budget = ws.budget;
        let budget_sensitive = ws.budget_used;
        let mut tail_ws = WaitingScratch::new(mid_end_budget);
        let tail = para_bounds(pl, to - 1, a, b, pill_boxes, &mut tail_ws);
        let cache = Self {
            layout_stamp: layout_stamp(pl),
            a,
            b,
            pill_boxes,
            from,
            to,
            head,
            tail,
            mid_start,
            mid_end,
            mid,
            group_base,
            groups,
            mid_end_budget,
            budget_sensitive,
        };
        let res = cache.finish(pl);
        (cache, res)
    }

    fn rebuild(
        &mut self,
        pl: &ParagraphLayout,
        a: usize,
        b: usize,
        from: usize,
        to: usize,
        pill_boxes: bool,
    ) -> Option<RangeEdgeBounds> {
        let (next, res) = Self::build(pl, a, b, from, to, pill_boxes);
        *self = next;
        res
    }

    fn update_same_mid(
        &mut self,
        pl: &ParagraphLayout,
        a: usize,
        b: usize,
        from: usize,
        to: usize,
        pill_boxes: bool,
    ) -> Option<RangeEdgeBounds> {
        if a != self.a {
            let mut hws = WaitingScratch::new(super::waiting::MAX_RANGE_SHAPED_LINES);
            let head = para_bounds(pl, from, a, b, pill_boxes, &mut hws);
            if hws.budget_used {
                return self.rebuild(pl, a, b, from, to, pill_boxes);
            }
            self.head = head;
        }
        if b != self.b {
            let mut tws = WaitingScratch::new(self.mid_end_budget);
            self.tail = para_bounds(pl, to - 1, a, b, pill_boxes, &mut tws);
        }
        self.a = a;
        self.b = b;
        self.finish(pl)
    }

    fn grow_mid_end(
        &mut self,
        pl: &ParagraphLayout,
        a: usize,
        b: usize,
        from: usize,
        to: usize,
        pill_boxes: bool,
    ) -> Option<RangeEdgeBounds> {
        if a != self.a {
            let mut hws = WaitingScratch::new(super::waiting::MAX_RANGE_SHAPED_LINES);
            let head = para_bounds(pl, from, a, b, pill_boxes, &mut hws);
            if hws.budget_used {
                return self.rebuild(pl, a, b, from, to, pill_boxes);
            }
            self.head = head;
        }
        let (mid_start, mid_end) = (from + 1, to - 1);
        let mut ws = WaitingScratch::new(self.mid_end_budget);
        let added = scan_full_range(pl, self.mid_end, mid_end, pill_boxes, &mut ws);
        self.mid = self.mid.merge(added);
        self.mid_end = mid_end;
        self.mid_end_budget = ws.budget;
        if ws.budget_used {
            self.budget_sensitive = true;
            self.groups.clear();
        } else if !self.budget_sensitive {
            let g_lo = mid_start.div_ceil(GROUP_SIZE);
            let new_g_hi = mid_end / GROUP_SIZE;
            if g_lo < new_g_hi {
                let mut gws = WaitingScratch::new(super::waiting::MAX_RANGE_SHAPED_LINES);
                let fill_start = if self.groups.is_empty() {
                    self.group_base = g_lo;
                    g_lo
                } else {
                    self.group_base + self.groups.len()
                };
                for g in fill_start..new_g_hi {
                    self.groups.push(scan_group(pl, g, pill_boxes, &mut gws));
                }
                if gws.budget_used {
                    self.budget_sensitive = true;
                    self.groups.clear();
                }
            }
        }
        let mut tws = WaitingScratch::new(self.mid_end_budget);
        self.tail = para_bounds(pl, to - 1, a, b, pill_boxes, &mut tws);
        self.a = a;
        self.b = b;
        self.to = to;
        self.finish(pl)
    }

    fn grow_mid_start(
        &mut self,
        pl: &ParagraphLayout,
        a: usize,
        b: usize,
        from: usize,
        to: usize,
        pill_boxes: bool,
    ) -> Option<RangeEdgeBounds> {
        let (mid_start, mid_end) = (from + 1, to - 1);
        let mut ws = WaitingScratch::new(super::waiting::MAX_RANGE_SHAPED_LINES);
        let head = para_bounds(pl, from, a, b, pill_boxes, &mut ws);
        let prefix = scan_full_range(pl, mid_start, self.mid_start, pill_boxes, &mut ws);
        if ws.budget_used {
            return self.rebuild(pl, a, b, from, to, pill_boxes);
        }
        let new_g_lo = mid_start.div_ceil(GROUP_SIZE);
        let g_hi = mid_end / GROUP_SIZE;
        if new_g_lo < g_hi {
            if self.groups.is_empty() {
                let mut groups = Vec::with_capacity(g_hi - new_g_lo);
                for g in new_g_lo..g_hi {
                    groups.push(scan_group(pl, g, pill_boxes, &mut ws));
                }
                if ws.budget_used {
                    return self.rebuild(pl, a, b, from, to, pill_boxes);
                }
                self.group_base = new_g_lo;
                self.groups = groups;
            } else if new_g_lo < self.group_base {
                let mut leading = Vec::with_capacity(self.group_base - new_g_lo);
                for g in new_g_lo..self.group_base {
                    leading.push(scan_group(pl, g, pill_boxes, &mut ws));
                }
                if ws.budget_used {
                    return self.rebuild(pl, a, b, from, to, pill_boxes);
                }
                self.groups.splice(0..0, leading);
                self.group_base = new_g_lo;
            }
        }
        if b != self.b {
            let mut tws = WaitingScratch::new(self.mid_end_budget);
            self.tail = para_bounds(pl, to - 1, a, b, pill_boxes, &mut tws);
        }
        self.head = head;
        self.mid = prefix.merge(self.mid);
        self.mid_start = mid_start;
        self.a = a;
        self.b = b;
        self.from = from;
        self.finish(pl)
    }

    fn shrink_mid(
        &mut self,
        pl: &ParagraphLayout,
        a: usize,
        b: usize,
        from: usize,
        to: usize,
        pill_boxes: bool,
    ) -> Option<RangeEdgeBounds> {
        let (mid_start, mid_end) = (from + 1, to - 1);
        let new_g_lo = mid_start.div_ceil(GROUP_SIZE);
        let new_g_hi = mid_end / GROUP_SIZE;
        let mut ws = WaitingScratch::new(super::waiting::MAX_RANGE_SHAPED_LINES);
        let new_mid = if new_g_lo < new_g_hi {
            let mut acc =
                scan_full_range(pl, mid_start, new_g_lo * GROUP_SIZE, pill_boxes, &mut ws);
            let lo_idx = new_g_lo - self.group_base;
            let hi_idx = new_g_hi - self.group_base;
            for &gb in &self.groups[lo_idx..hi_idx] {
                acc = acc.merge(gb);
            }
            acc.merge(scan_full_range(
                pl,
                new_g_hi * GROUP_SIZE,
                mid_end,
                pill_boxes,
                &mut ws,
            ))
        } else {
            scan_full_range(pl, mid_start, mid_end, pill_boxes, &mut ws)
        };
        if ws.budget_used {
            return self.rebuild(pl, a, b, from, to, pill_boxes);
        }
        if from != self.from || a != self.a {
            let mut hws = WaitingScratch::new(super::waiting::MAX_RANGE_SHAPED_LINES);
            let head = para_bounds(pl, from, a, b, pill_boxes, &mut hws);
            if hws.budget_used {
                return self.rebuild(pl, a, b, from, to, pill_boxes);
            }
            self.head = head;
        }
        if to != self.to || b != self.b {
            let mut tws = WaitingScratch::new(self.mid_end_budget);
            self.tail = para_bounds(pl, to - 1, a, b, pill_boxes, &mut tws);
        }
        if new_g_lo < new_g_hi {
            let lo_idx = new_g_lo - self.group_base;
            let hi_idx = new_g_hi - self.group_base;
            self.groups.truncate(hi_idx);
            if lo_idx > 0 {
                self.groups.drain(..lo_idx);
            }
            self.group_base = new_g_lo;
        } else {
            self.groups.clear();
        }
        self.mid = new_mid;
        self.mid_start = mid_start;
        self.mid_end = mid_end;
        self.a = a;
        self.b = b;
        self.from = from;
        self.to = to;
        self.finish(pl)
    }

    fn update(
        &mut self,
        pl: &ParagraphLayout,
        a: usize,
        b: usize,
        from: usize,
        to: usize,
        pill_boxes: bool,
    ) -> Option<RangeEdgeBounds> {
        if layout_stamp(pl) != self.layout_stamp {
            return self.rebuild(pl, a, b, from, to, pill_boxes);
        }
        if a == self.a && b == self.b && pill_boxes == self.pill_boxes {
            return self.finish(pl);
        }
        if pill_boxes != self.pill_boxes
            || (self.budget_sensitive && (from != self.from || a != self.a || to < self.to))
        {
            return self.rebuild(pl, a, b, from, to, pill_boxes);
        }
        let (mid_start, mid_end) = (from + 1, to - 1);
        if mid_start == self.mid_start && mid_end == self.mid_end {
            self.update_same_mid(pl, a, b, from, to, pill_boxes)
        } else if mid_start == self.mid_start
            && mid_end > self.mid_end
            && mid_end - self.mid_end < MAX_INCREMENTAL_GROW
        {
            self.grow_mid_end(pl, a, b, from, to, pill_boxes)
        } else if mid_start < self.mid_start
            && mid_end == self.mid_end
            && self.mid_start - mid_start < MAX_INCREMENTAL_GROW
        {
            self.grow_mid_start(pl, a, b, from, to, pill_boxes)
        } else if mid_start >= self.mid_start && mid_end <= self.mid_end && !self.groups.is_empty()
        {
            self.shrink_mid(pl, a, b, from, to, pill_boxes)
        } else {
            self.rebuild(pl, a, b, from, to, pill_boxes)
        }
    }
}

impl TextFlow<'_> {
    /// Axis-aligned bounding box in device pixels covering the union of every box returned by
    /// [`Self::range_boxes`], or `None` when empty (including `a >= b`).
    pub fn range_bounds(self, a: usize, b: usize, pill_boxes: bool) -> Option<BoundingBox> {
        self.range_bounds_with_cache(a, b, pill_boxes, None)
    }

    /// Like [`Self::range_bounds`], updating an optional caller-owned [`RangeBoundsCache`] so
    /// repeated endpoint moves on the same [`ParagraphLayout`] reuse the unchanged interior.
    #[doc(hidden)]
    pub fn range_bounds_with_cache(
        self, a: usize, b: usize, pill_boxes: bool, cache: Option<&mut Option<Box<RangeBoundsCache>>>,
    ) -> Option<BoundingBox> {
        self.range_edge_bounds_with_cache(a, b, pill_boxes, cache).map(|e| e.bounds)
    }

    /// Like [`Self::range_bounds_with_cache`], retaining boundary-interval metadata for exact
    /// 0-ULP per-rect window-space projection.
    #[doc(hidden)]
    pub fn range_edge_bounds_with_cache(
        self, a: usize, b: usize, pill_boxes: bool, cache: Option<&mut Option<Box<RangeBoundsCache>>>,
    ) -> Option<RangeEdgeBounds> {
        if a >= b {
            if let Some(slot) = cache {
                *slot = None;
            }
            return None;
        }
        let pl = match self {
            TextFlow::Single(l) => {
                if let Some(slot) = cache {
                    *slot = None;
                }
                return fold_boxes(
                    range_boxes(l, a, b, pill_boxes)
                        .into_iter()
                        .map(|(bb, _)| bb),
                );
            }
            TextFlow::Columns(_) | TextFlow::Custom(_) => {
                if let Some(slot) = cache {
                    *slot = None;
                }
                return fold_boxes(
                    self.range_boxes_with_lines(a, b, pill_boxes)
                        .into_iter()
                        .map(|(bb, _, _)| bb),
                );
            }
            TextFlow::Paragraphs(pl) => pl,
        };
        let from = pl.partition_point_end_byte_lt(a);
        let to = pl.partition_point_start_byte_lt(b);
        if from >= to {
            if let Some(slot) = cache {
                *slot = None;
            }
            return None;
        }
        if to - from < 3 {
            if let Some(slot) = cache {
                *slot = None;
            }
            let mut ws = WaitingScratch::new(super::waiting::MAX_RANGE_SHAPED_LINES);
            let mut acc = SpanResult::Empty;
            for k in from..to {
                acc = acc.merge(para_bounds(pl, k, a, b, pill_boxes, &mut ws));
            }
            return finish_span(pl, a, b, pill_boxes, acc);
        }
        match cache {
            Some(Some(existing)) => existing.update(pl, a, b, from, to, pill_boxes),
            Some(slot @ None) => {
                let (built, res) = RangeBoundsCache::build(pl, a, b, from, to, pill_boxes);
                *slot = Some(Box::new(built));
                res
            }
            None => {
                let mut ws = WaitingScratch::new(super::waiting::MAX_RANGE_SHAPED_LINES);
                let mut acc = SpanResult::Empty;
                for k in from..to {
                    acc = acc.merge(para_bounds(pl, k, a, b, pill_boxes, &mut ws));
                }
                finish_span(pl, a, b, pill_boxes, acc)
            }
        }
    }
}
