//! CSS Grid track expansion (`repeat(auto-fit/auto-fill)`), negative line resolution, implicit
//! tracks, multi-span placement, and sparse/dense occupancy bitset auto-placement.

use crate::geom::Line;
use crate::length::{
    AutoRepeatMode, GridPlacement, GridTrack, LengthPercentage, MAX_GRID_TRACKS, TrackDef,
};
use crate::scratch::{GridItemState, GridTrackState, SolverScratch, sort_by_order_keys};
use crate::solver::aspect::resolve_grid_child_sizing;
use crate::store::{SlotId, SlotMeta};
use crate::style::LayoutStyle;
use crate::types::{AlignSelf, BoxGenerationMode, GridAutoFlow};

const MAX_GRID_TRACKS_I32: i32 = MAX_GRID_TRACKS as i32;
const MAX_OCC_WORDS: usize = (MAX_GRID_TRACKS * MAX_GRID_TRACKS).div_ceil(64);

/// Borrowed or lazily repeated explicit track sequence for one grid axis (zero heap allocation).
#[derive(Clone, Copy)]
pub(super) enum ExpandedTracks<'a> {
    Empty,
    Slice(&'a [GridTrack]),
    Repeat { track: GridTrack, len: usize },
}

impl ExpandedTracks<'_> {
    #[inline]
    pub(super) const fn len(self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Slice(tracks) => tracks.len(),
            Self::Repeat { len, .. } => len,
        }
    }

    #[inline]
    pub(super) fn get(self, index: usize) -> Option<GridTrack> {
        match self {
            Self::Empty => None,
            Self::Slice(tracks) => tracks.get(index).copied(),
            Self::Repeat { track, len } => (index < len).then_some(track),
        }
    }

    #[inline]
    fn truncate(self, max_len: usize) -> Self {
        match self {
            Self::Empty => Self::Empty,
            Self::Slice(tracks) => Self::Slice(&tracks[..tracks.len().min(max_len)]),
            Self::Repeat { track, len } => Self::Repeat { track, len: len.min(max_len) },
        }
    }
}

/// Expanded track list summary for one grid axis before implicit track expansion.
pub(super) struct ExpandedAxis<'a> {
    pub(super) tracks: ExpandedTracks<'a>,
    pub(super) is_auto_fit: bool,
}

/// Expands a [`TrackDef`] into explicit tracks, computing repeat count for `auto-fit`/`auto-fill`.
pub(super) fn expand_axis(
    def: Option<&'_ TrackDef>,
    inner_size: Option<f32>,
    min_inner: Option<f32>,
    max_inner: Option<f32>,
    gap: f32,
) -> ExpandedAxis<'_> {
    match def {
        None => ExpandedAxis { tracks: ExpandedTracks::Empty, is_auto_fit: false },
        Some(TrackDef::Explicit(tracks)) => {
            let len = tracks.len().min(MAX_GRID_TRACKS);
            ExpandedAxis { tracks: ExpandedTracks::Slice(&tracks[..len]), is_auto_fit: false }
        }
        Some(TrackDef::AutoRepeat { mode, min_px, share }) => {
            let track_min = if min_px.is_finite() && *min_px > 0.0 { *min_px } else { 0.0 };
            let count_min = track_min.max(1.0);
            let stride = (count_min + gap.max(0.0)).max(1.0);
            let count = if let Some(avail) = inner_size.or(max_inner) {
                if avail.is_finite() {
                    ((avail + gap.max(0.0)) / stride).floor().max(1.0) as usize
                } else {
                    1
                }
            } else if let Some(mn) = min_inner {
                if mn.is_finite() {
                    ((mn + gap.max(0.0)) / stride).ceil().max(1.0) as usize
                } else {
                    1
                }
            } else {
                1
            };
            let track = GridTrack::from_min_share(track_min, *share);
            ExpandedAxis {
                tracks: ExpandedTracks::Repeat { track, len: count.min(MAX_GRID_TRACKS) },
                is_auto_fit: *mode == AutoRepeatMode::AutoFit,
            }
        }
    }
}

#[inline]
fn clamp_signed_interval(s: i32, e: i32) -> (i32, i32) {
    let e = e.clamp(-MAX_GRID_TRACKS_I32 + 1, MAX_GRID_TRACKS_I32);
    let s = s.clamp(-MAX_GRID_TRACKS_I32, e - 1);
    (s, e)
}

#[inline]
fn clamp_cell_range(s: i32, e: i32, min_line: i32) -> (usize, usize) {
    let raw_start = i64::from(s) - i64::from(min_line);
    let raw_end = i64::from(e) - i64::from(min_line);
    let end = raw_end.clamp(1, MAX_GRID_TRACKS as i64) as usize;
    let start = raw_start.clamp(0, (end - 1) as i64) as usize;
    (start, end)
}

/// Resolves a CSS Grid line placement against `explicit_count` explicit tracks.
/// Returns `Some((start_cell, end_cell))` in signed coordinates where explicit track 0 is `0..1`,
/// clamped to `[-MAX_GRID_TRACKS, MAX_GRID_TRACKS]` with `start < end`, or `None` if auto-placed.
#[inline]
fn resolve_definite_axis(p: Line<GridPlacement>, explicit_count: i32) -> Option<(i32, i32)> {
    let explicit_count = explicit_count.clamp(0, MAX_GRID_TRACKS_I32);
    let resolve_line = |v: i16| -> i32 {
        let v = i32::from(v);
        if v > 0 {
            v - 1
        } else if v < 0 {
            explicit_count.saturating_add(1).saturating_add(v)
        } else {
            0
        }
    };
    let (s, e) = match (p.start, p.end) {
        (GridPlacement::Line(a), GridPlacement::Line(b)) => {
            let s = resolve_line(a.as_i16());
            let e = resolve_line(b.as_i16());
            if s == e {
                (s, s.saturating_add(1))
            } else if s < e {
                (s, e)
            } else {
                (e, s)
            }
        }
        (GridPlacement::Line(a), GridPlacement::Span(n)) => {
            let s = resolve_line(a.as_i16());
            let sp = i32::from(n).clamp(1, MAX_GRID_TRACKS_I32);
            (s, s.saturating_add(sp))
        }
        (GridPlacement::Span(n), GridPlacement::Line(b)) => {
            let e = resolve_line(b.as_i16());
            let sp = i32::from(n).clamp(1, MAX_GRID_TRACKS_I32);
            (e.saturating_sub(sp), e)
        }
        (GridPlacement::Line(a), GridPlacement::Auto) => {
            let s = resolve_line(a.as_i16());
            (s, s.saturating_add(1))
        }
        (GridPlacement::Auto, GridPlacement::Line(b)) => {
            let e = resolve_line(b.as_i16());
            (e.saturating_sub(1), e)
        }
        _ => return None,
    };
    Some(clamp_signed_interval(s, e))
}

#[inline]
fn span_of(p: Line<GridPlacement>) -> usize {
    match (p.start, p.end) {
        (GridPlacement::Span(n), _) | (_, GridPlacement::Span(n)) => {
            usize::from(n).clamp(1, MAX_GRID_TRACKS)
        }
        _ => 1,
    }
}

/// Dynamic 2D occupancy grid stored in `scratch.grid_occ` (`primary` = row when row-flow, col when col-flow).
pub(crate) struct Occupancy<'a> {
    bits: &'a mut Vec<u64>,
    stride: usize,
    rows: usize,
}

fn reserve_occ_words(bits: &mut Vec<u64>, words: usize) {
    let cap = bits.capacity();
    if words > cap {
        let target = words.max(cap.saturating_mul(2)).min(MAX_OCC_WORDS);
        bits.reserve_exact(target - bits.len());
    }
}

/// Returns `(w0, w1, first_mask, last_mask)` for `start..end` (`start < end <= bits.len() * 64`).
/// Shift counts remain in `0..=63`.
#[inline]
fn range_masks(start: usize, end: usize) -> (usize, usize, u64, u64) {
    let last = end - 1;
    (start >> 6, last >> 6, !0u64 << (start & 63), !0u64 >> (63 - (last & 63)))
}

#[inline]
fn range_is_clear(bits: &[u64], start: usize, end: usize) -> bool {
    let (w0, w1, first, last) = range_masks(start, end);
    if w0 == w1 {
        return (bits[w0] & first & last) == 0;
    }
    (bits[w0] & first) == 0 && (bits[w1] & last) == 0 && bits[w0 + 1..w1].iter().all(|&w| w == 0)
}

#[inline]
fn range_set(bits: &mut [u64], start: usize, end: usize) {
    let (w0, w1, first, last) = range_masks(start, end);
    if w0 == w1 {
        bits[w0] |= first & last;
        return;
    }
    bits[w0] |= first;
    bits[w0 + 1..w1].fill(!0u64);
    bits[w1] |= last;
}

#[inline]
fn range_is_full(bits: &[u64], start: usize, end: usize) -> bool {
    let (w0, w1, first, last) = range_masks(start, end);
    if w0 == w1 {
        let mask = first & last;
        return (bits[w0] & mask) == mask;
    }
    // Check the trailing word first so left-to-right fills reject in one word until complete.
    (bits[w1] & last) == last
        && (bits[w0] & first) == first
        && bits[w0 + 1..w1].iter().all(|&w| w == !0u64)
}

impl<'a> Occupancy<'a> {
    pub(crate) fn new(bits: &'a mut Vec<u64>, cols: usize, rows: usize) -> Self {
        bits.clear();
        let stride = cols.clamp(1, MAX_GRID_TRACKS);
        let rows = rows.min(MAX_GRID_TRACKS);
        let words = stride.saturating_mul(rows).div_ceil(64);
        if bits.capacity() > MAX_OCC_WORDS {
            *bits = Vec::new();
        }
        reserve_occ_words(bits, words);
        bits.resize(words, 0);
        Self { bits, stride, rows }
    }

    pub(crate) fn ensure(&mut self, need_cols: usize, need_rows: usize) {
        let (need_cols, need_rows) = (need_cols.min(MAX_GRID_TRACKS), need_rows.min(MAX_GRID_TRACKS));
        if need_cols > self.stride {
            let (old_stride, old_rows) = (self.stride, self.rows);
            let new_stride = need_cols.max(old_stride.saturating_mul(2)).min(MAX_GRID_TRACKS);
            let new_rows = old_rows.max(need_rows);
            let new_words = new_stride.saturating_mul(new_rows).div_ceil(64);
            debug_assert!(new_stride > old_stride);
            if new_words > self.bits.len() {
                reserve_occ_words(self.bits, new_words);
                self.bits.resize(new_words, 0);
            }
            // Row 0 keeps identical indices; for `r >= 1`, `ni > oi`, so clearing each masked word
            // and scattering set bits in reverse word and bit order preserves unread source bits.
            if old_rows > 1 {
                let (w0, w1, first, last) = range_masks(old_stride, old_rows * old_stride);
                let delta = new_stride - old_stride;
                for w in (w0..=w1).rev() {
                    let mut mask = if w == w0 { first } else { !0u64 };
                    if w == w1 { mask &= last; }
                    let mut word = self.bits[w] & mask;
                    if word == 0 { continue; }
                    self.bits[w] &= !word;
                    while word != 0 {
                        let bit = 63 - word.leading_zeros() as usize;
                        word &= !(1u64 << bit);
                        let oi = (w << 6) + bit;
                        let ni = oi + (oi / old_stride) * delta;
                        self.bits[ni >> 6] |= 1u64 << (ni & 63);
                    }
                }
            }
            (self.stride, self.rows) = (new_stride, new_rows);
        } else if need_rows > self.rows {
            self.rows = need_rows;
            let words = self.stride.saturating_mul(self.rows).div_ceil(64);
            if words > self.bits.len() {
                reserve_occ_words(self.bits, words);
                self.bits.resize(words, 0);
            }
        }
    }

    #[inline]
    pub(crate) fn is_free(&self, c0: usize, c1: usize, r0: usize, r1: usize) -> bool {
        let (c_end, r_end) = (c1.min(self.stride), r1.min(self.rows));
        c0 >= c_end
            || r0 >= r_end
            || (r0..r_end)
                .all(|r| range_is_clear(self.bits, r * self.stride + c0, r * self.stride + c_end))
    }

    #[inline]
    pub(crate) fn mark(&mut self, c0: usize, c1: usize, r0: usize, r1: usize) {
        if c0 >= c1 || r0 >= r1 {
            return;
        }
        self.ensure(c1, r1);
        let (c_end, r_end) = (c1.min(self.stride), r1.min(self.rows));
        if c0 < c_end {
            for r in r0..r_end {
                range_set(self.bits, r * self.stride + c0, r * self.stride + c_end);
            }
        }
    }

    /// Smallest free column in `start_c..limit_c` for row `r` (or `limit_c` if all are occupied;
    /// `start_c` when `r >= self.rows` or `start_c >= self.stride` and `start_c < limit_c`).
    #[inline]
    fn next_free_in_row(&self, r: usize, start_c: usize, limit_c: usize) -> usize {
        if start_c >= limit_c || r >= self.rows || start_c >= self.stride {
            return start_c.min(limit_c);
        }
        let base = r * self.stride;
        let (start, end) = (base + start_c, base + limit_c.min(self.stride));
        let (mut w, end_w, mut mask) = (start >> 6, (end - 1) >> 6, !0u64 << (start & 63));
        while w <= end_w {
            let free = (!self.bits[w]) & mask;
            if free != 0 {
                return ((w << 6) + free.trailing_zeros() as usize).min(end) - base;
            }
            w += 1;
            mask = !0u64;
        }
        end - base
    }

    #[inline]
    fn find_free_col(&self, mut c: usize, max_c: usize, sp_c: usize, r0: usize, r1: usize) -> usize {
        while c < max_c {
            c = self.next_free_in_row(r0, c, max_c);
            if c >= max_c || (sp_c == 1 && r1 == r0 + 1) || self.is_free(c, c + sp_c, r0, r1) {
                break;
            }
            c += 1;
        }
        c
    }

    #[inline]
    fn is_row_full(&self, r: usize, limit_c: usize) -> bool {
        limit_c == 0
            || (r < self.rows
                && limit_c <= self.stride
                && range_is_full(self.bits, r * self.stride, r * self.stride + limit_c))
    }

    /// Advances `col_first_free` after marking `(cols, rows)`; skips `r0 > col_first_free[c]`
    /// so interior holes left by multi-track spans remain reachable.
    #[inline]
    fn advance_col_free(&self, cf: &mut Vec<usize>, cols: (usize, usize), rows: (usize, usize)) {
        let (c0, c_end) = (cols.0, cols.1.min(self.stride));
        let (r0, r_end) = (rows.0, rows.1.min(self.rows));
        if c0 >= c_end || r0 >= r_end { return; }
        if r0 == 0 && cf.len() < c_end { cf.resize(c_end, 0); }
        for c in c0..c_end.min(cf.len()) {
            if r0 > cf[c] { continue; }
            let mut r = cf[c].max(r_end);
            let mut idx = r * self.stride + c;
            while r < self.rows && (self.bits[idx >> 6] & (1u64 << (idx & 63))) != 0 {
                (r, idx) = (r + 1, idx + self.stride);
            }
            cf[c] = r;
        }
    }

    #[inline]
    fn sync_open(&self, cur: &mut usize, lim: &mut usize, target: usize, span: (usize, usize), cf: Option<&[usize]>) {
        if target > *lim { (*cur, *lim) = (0, target); }
        let pos = *cur;
        if !(span.0..span.1).contains(&pos) { return; }
        let cap = if cf.is_some() { self.stride } else { self.rows };
        while *cur < cap && cf.map_or_else(|| self.is_row_full(*cur, *lim), |s| s.get(*cur).copied().unwrap_or(0) >= *lim) {
            *cur += 1;
        }
    }

    #[cfg(test)]
    pub(crate) fn stride(&self) -> usize {
        self.stride
    }

    #[cfg(test)]
    pub(crate) fn rows(&self) -> usize {
        self.rows
    }

    #[cfg(test)]
    pub(crate) fn bits(&self) -> &[u64] {
        self.bits
    }
}

pub(super) struct PlacedGridCounts {
    pub(super) col_neg_implicit: u16,
    pub(super) col_explicit: u16,
    pub(super) col_count: u16,
    pub(super) row_neg_implicit: u16,
    pub(super) row_explicit: u16,
    pub(super) row_count: u16,
}

#[inline]
fn col_floor(col_free: &[usize], c0: usize, c1: usize) -> usize {
    col_free.get(c0..c1.min(col_free.len())).and_then(|s| s.iter().copied().max()).unwrap_or(0)
}

#[inline]
fn set_locked(cursors: &mut Vec<usize>, idx: usize, val: usize) {
    if cursors.len() <= idx { cursors.resize(idx + 1, 0); }
    cursors[idx] = val;
}

#[inline]
fn place_item(
    occ: &mut Occupancy<'_>, cursors: &mut Vec<usize>, dense: bool,
    item: &mut GridItemState, totals: &mut (usize, usize), cols: (usize, usize), rows: (usize, usize),
) {
    occ.mark(cols.0, cols.1, rows.0, rows.1);
    if dense { occ.advance_col_free(cursors, cols, rows); }
    (item.col_start, item.col_end) = (cols.0 as u16, cols.1 as u16);
    (item.row_start, item.row_end) = (rows.0 as u16, rows.1 as u16);
    *totals = (totals.0.max(cols.1), totals.1.max(rows.1));
}

/// Collects in-flow grid items, runs CSS Grid §8.5 auto-placement, and emits alternating
/// gutter/content track vectors into `scratch.grid_cols` and `scratch.grid_rows`.
pub(super) fn collect_and_place(
    meta: &[SlotMeta],
    styles: &[LayoutStyle],
    curr_children: &[u32],
    scratch: &mut SolverScratch,
    node: SlotId,
    exp_cols: ExpandedTracks<'_>,
    exp_rows: ExpandedTracks<'_>,
    auto_cols: &[GridTrack],
    auto_rows: &[GridTrack],
    flow: GridAutoFlow,
    col_gap: LengthPercentage,
    row_gap: LengthPercentage,
) -> PlacedGridCounts {
    let m = meta[node.0 as usize];
    let c_start = m.child_start as usize;
    let count = m.child_len() as usize;
    let (align_items, justify_items) = {
        let st = &styles[node.0 as usize];
        (st.align_items(), st.justify_items())
    };
    let item_base = scratch.grid_items.len();
    scratch.grid_items.reserve(count);
    let mut any_order = false;
    for order in 0..count {
        let child = SlotId(curr_children[c_start + order]);
        let cs = &styles[child.0 as usize];
        if cs.position().is_out_of_flow() || cs.box_generation_mode() == BoxGenerationMode::None {
            continue;
        }
        let sizing = resolve_grid_child_sizing(cs);
        let css_order = cs.order();
        if css_order != 0 {
            any_order = true;
        }
        let justify_self = cs.justify_self().unwrap_or(justify_items);
        let align_self = cs.align_self().unwrap_or(align_items);
        scratch.grid_items.push(GridItemState {
            node: child.to_node(),
            order: order as u32,
            css_order,
            col_start: u16::MAX,
            col_end: u16::MAX,
            row_start: u16::MAX,
            row_end: u16::MAX,
            row_place: cs.grid_row(),
            col_place: cs.grid_column(),
            size: sizing.size,
            min_size: sizing.min_size,
            max_size: sizing.max_size,
            aspect_ratio: sizing.aspect_ratio,
            padding: cs.padding(),
            border: cs.border(),
            margin: cs.margin(),
            overflow: cs.overflow(),
            contain: cs.contain(),
            scrollbar_width: cs.scrollbar_width(),
            box_sizing: cs.box_sizing(),
            position: cs.position(),
            justify_self: AlignSelf { keyword: justify_self.keyword, safety: justify_self.safety },
            align_self: AlignSelf { keyword: align_self.keyword, safety: align_self.safety },
            min_content_cache: crate::geom::Size::NONE,
            max_content_cache: crate::geom::Size::NONE,
            minimum_cache: crate::geom::Size::NONE,
            cache_other_size: crate::geom::Size::NONE,
            baseline: None,
            y_position: 0.0,
        });
    }
    let item_end = scratch.grid_items.len();
    if any_order {
        let items = &mut scratch.grid_items[item_base..item_end];
        if !items.is_sorted_by_key(|it| it.css_order) {
            sort_by_order_keys(
                items,
                &mut scratch.order_keys,
                &mut scratch.peak_order_keys,
                |it| u64::from((it.css_order as u32) ^ (1u32 << 31)),
                sort_grid_items_by_keys,
            );
        }
    }

    let exp_cols = exp_cols.truncate(MAX_GRID_TRACKS);
    let exp_rows = exp_rows.truncate(MAX_GRID_TRACKS);
    let n_exp_cols = exp_cols.len() as i32;
    let n_exp_rows = exp_rows.len() as i32;
    let mut min_c = 0i32;
    let mut max_c = n_exp_cols.max(0);
    let mut min_r = 0i32;
    let mut max_r = n_exp_rows.max(0);

    let (items, defs) = (&scratch.grid_items[item_base..item_end], &mut scratch.grid_defs);
    defs.clear();
    defs.reserve(items.len());
    let mut max_col_span = 1usize;
    let mut max_row_span = 1usize;
    for it in items {
        let dc = resolve_definite_axis(it.col_place, n_exp_cols);
        let dr = resolve_definite_axis(it.row_place, n_exp_rows);
        if let Some((s, e)) = dc {
            min_c = min_c.min(s);
            max_c = max_c.max(e);
        } else {
            max_col_span = max_col_span.max(span_of(it.col_place));
        }
        if let Some((s, e)) = dr {
            min_r = min_r.min(s);
            max_r = max_r.max(e);
        } else {
            max_row_span = max_row_span.max(span_of(it.row_place));
        }
        defs.push((dc, dr));
    }

    let neg_c = (-i64::from(min_c)).clamp(0, MAX_GRID_TRACKS as i64) as usize;
    let neg_r = (-i64::from(min_r)).clamp(0, MAX_GRID_TRACKS as i64) as usize;
    let span_c = (i64::from(max_c) - i64::from(min_c)).clamp(0, MAX_GRID_TRACKS as i64) as usize;
    let span_r = (i64::from(max_r) - i64::from(min_r)).clamp(0, MAX_GRID_TRACKS as i64) as usize;
    let mut totals = (
        span_c.max(if items.is_empty() { 0 } else { max_col_span }).min(MAX_GRID_TRACKS),
        span_r.max(if items.is_empty() { 0 } else { max_row_span }).min(MAX_GRID_TRACKS),
    );
    let (is_row, is_dense) = (flow.is_row(), flow.is_dense());
    if !items.is_empty() && is_row && totals.0 == 0 { totals.0 = 1; }
    if !items.is_empty() && !is_row && totals.1 == 0 { totals.1 = 1; }

    // Non-dense mode keeps `cursors` solely for CSS Grid §8.5 Step 2 locked-axis progression;
    // dense mode reuses the same buffer for monotonic per-column `col_first_free` row frontiers.
    let (items, occ_bits, defs, cursors) = (
        &mut scratch.grid_items[item_base..item_end],
        &mut scratch.grid_occ,
        scratch.grid_defs.as_slice(),
        &mut scratch.grid_cursors,
    );
    cursors.clear();
    let mut occ = Occupancy::new(occ_bits, totals.0.max(1), totals.1.max(1));

    // Step 1: items with definite position on both axes.
    for k in 0..items.len() {
        if let (Some((cs, ce)), Some((rs, re))) = defs[k] {
            let (cols, rows) = (clamp_cell_range(cs, ce, min_c), clamp_cell_range(rs, re, min_r));
            place_item(&mut occ, cursors, is_dense, &mut items[k], &mut totals, cols, rows);
        }
    }

    // Step 2: items locked to the primary axis (row in row-flow, col in col-flow).
    for k in 0..items.len() {
        if items[k].col_start != u16::MAX {
            continue;
        }
        if is_row {
            if let Some((rs, re)) = defs[k].1 {
                let (r0, r1) = clamp_cell_range(rs, re, min_r);
                let sp = span_of(items[k].col_place);
                let max_c_pos = MAX_GRID_TRACKS - sp;
                let c0 = if is_dense { 0 } else { cursors.get(r0).copied().unwrap_or(0).min(max_c_pos) };
                let c = occ.find_free_col(c0, max_c_pos, sp, r0, r1);
                place_item(&mut occ, cursors, is_dense, &mut items[k], &mut totals, (c, c + sp), (r0, r1));
                if !is_dense { set_locked(cursors, r0, c + sp); }
            }
        } else if let Some((cs, ce)) = defs[k].0 {
            let (c0, c1) = clamp_cell_range(cs, ce, min_c);
            let sp = span_of(items[k].row_place);
            let max_r_pos = MAX_GRID_TRACKS - sp;
            let mut r = if is_dense { col_floor(cursors, c0, c1) } else { cursors.get(c0).copied().unwrap_or(0) }
                .min(max_r_pos);
            while r < max_r_pos && !occ.is_free(c0, c1, r, r + sp) {
                r += 1;
            }
            place_item(&mut occ, cursors, is_dense, &mut items[k], &mut totals, (c0, c1), (r, r + sp));
            if !is_dense { set_locked(cursors, c0, r + sp); }
        }
    }

    // Step 3: remaining auto-placed items (and secondary-axis-locked items).
    let (mut cur_r, mut cur_c) = (0usize, 0usize);
    let (mut first_open_row, mut row_limit) = (0usize, totals.0);
    let (mut first_open_col, mut col_limit) = (0usize, totals.1);
    if is_dense && is_row {
        occ.sync_open(&mut first_open_row, &mut row_limit, totals.0, (0, occ.rows), None);
    } else if is_dense {
        occ.sync_open(&mut first_open_col, &mut col_limit, totals.1, (0, occ.stride), Some(cursors.as_slice()));
    }
    for k in 0..items.len() {
        if items[k].col_start != u16::MAX {
            continue;
        }
        let (sp_c, sp_r) = (span_of(items[k].col_place), span_of(items[k].row_place));
        if is_row {
            let minor_limit = totals.0.max(sp_c).min(MAX_GRID_TRACKS);
            let max_r_pos = MAX_GRID_TRACKS - sp_r;
            if let Some((cs, ce)) = defs[k].0 {
                let (c0, c1) = clamp_cell_range(cs, ce, min_c);
                if is_dense {
                    cur_r = col_floor(cursors, c0, c1);
                } else if c0 < cur_c {
                    cur_r = cur_r.saturating_add(1);
                }
                cur_r = cur_r.min(max_r_pos);
                while cur_r < max_r_pos && !occ.is_free(c0, c1, cur_r, cur_r + sp_r) {
                    cur_r += 1;
                }
                place_item(&mut occ, cursors, is_dense, &mut items[k], &mut totals, (c0, c1), (cur_r, cur_r + sp_r));
                cur_c = c1;
            } else {
                if is_dense {
                    (cur_r, cur_c) = (if minor_limit <= row_limit { first_open_row } else { 0 }, 0);
                }
                let max_c_start = minor_limit - sp_c;
                loop {
                    if cur_c > max_c_start {
                        (cur_c, cur_r) = (0, cur_r.saturating_add(1));
                    }
                    if cur_r > max_r_pos {
                        (cur_r, cur_c) = (max_r_pos, 0);
                        break;
                    }
                    cur_c = occ.next_free_in_row(cur_r, cur_c, max_c_start + 1);
                    if cur_c > max_c_start {
                        continue;
                    }
                    if (sp_c == 1 && sp_r == 1) || occ.is_free(cur_c, cur_c + sp_c, cur_r, cur_r + sp_r) {
                        break;
                    }
                    cur_c += 1;
                }
                place_item(&mut occ, cursors, is_dense, &mut items[k], &mut totals, (cur_c, cur_c + sp_c), (cur_r, cur_r + sp_r));
                cur_c += sp_c;
            }
            if is_dense {
                occ.sync_open(&mut first_open_row, &mut row_limit, totals.0, (cur_r, cur_r + sp_r), None);
            }
        } else {
            let minor_limit = totals.1.max(sp_r).min(MAX_GRID_TRACKS);
            let max_c_pos = MAX_GRID_TRACKS - sp_c;
            if let Some((rs, re)) = defs[k].1 {
                let (r0, r1) = clamp_cell_range(rs, re, min_r);
                if is_dense {
                    cur_c = if r1 <= col_limit { first_open_col } else { 0 };
                } else if r0 < cur_r {
                    cur_c = cur_c.saturating_add(1);
                }
                cur_c = occ.find_free_col(cur_c.min(max_c_pos), max_c_pos, sp_c, r0, r1);
                place_item(&mut occ, cursors, is_dense, &mut items[k], &mut totals, (cur_c, cur_c + sp_c), (r0, r1));
                cur_r = r1;
            } else {
                if is_dense {
                    (cur_r, cur_c) = (0, if minor_limit <= col_limit { first_open_col } else { 0 });
                }
                let max_r_start = minor_limit - sp_r;
                loop {
                    if cur_r > max_r_start {
                        (cur_r, cur_c) = (0, cur_c.saturating_add(1));
                    }
                    if cur_c > max_c_pos {
                        (cur_c, cur_r) = (max_c_pos, 0);
                        break;
                    }
                    if is_dense && cur_r == 0 {
                        cur_r = col_floor(cursors, cur_c, cur_c + sp_c);
                        if cur_r > max_r_start { continue; }
                    }
                    if (is_dense && sp_c == 1 && sp_r == 1) || occ.is_free(cur_c, cur_c + sp_c, cur_r, cur_r + sp_r) {
                        break;
                    }
                    cur_r += 1;
                }
                place_item(&mut occ, cursors, is_dense, &mut items[k], &mut totals, (cur_c, cur_c + sp_c), (cur_r, cur_r + sp_r));
                cur_r += sp_r;
            }
            if is_dense {
                occ.sync_open(&mut first_open_col, &mut col_limit, totals.1, (cur_c, cur_c + sp_c), Some(cursors.as_slice()));
            }
        }
    }

    scratch.peak_grid_defs = scratch.peak_grid_defs.max(scratch.grid_defs.len());
    scratch.peak_grid_cursors = scratch.peak_grid_cursors.max(scratch.grid_cursors.len());
    scratch.grid_defs.clear();
    scratch.grid_cursors.clear();
    let (total_cols, total_rows) = totals;
    push_track_vec(scratch, true, total_cols, neg_c, exp_cols, auto_cols, col_gap);
    push_track_vec(scratch, false, total_rows, neg_r, exp_rows, auto_rows, row_gap);
    PlacedGridCounts {
        col_neg_implicit: neg_c as u16,
        col_explicit: exp_cols.len() as u16,
        col_count: total_cols as u16,
        row_neg_implicit: neg_r as u16,
        row_explicit: exp_rows.len() as u16,
        row_count: total_rows as u16,
    }
}

fn push_track_vec(
    sc: &mut SolverScratch,
    is_col: bool,
    total: usize,
    neg: usize,
    explicit: ExpandedTracks<'_>,
    auto_tracks: &[GridTrack],
    gap: LengthPercentage,
) {
    let dst = if is_col { &mut sc.grid_cols } else { &mut sc.grid_rows };
    dst.reserve(total * 2 + 1);
    dst.push(GridTrackState::gutter(LengthPercentage::ZERO));
    let auto_len = auto_tracks.len() as isize;
    let explicit_len = explicit.len() as isize;
    for i in 0..total {
        let signed = i as isize - neg as isize;
        let def = if signed >= 0
            && let Some(track) = explicit.get(signed as usize)
        {
            track
        } else if auto_len > 0 {
            let idx = if signed < 0 {
                signed.rem_euclid(auto_len)
            } else {
                (signed - explicit_len).rem_euclid(auto_len)
            };
            auto_tracks[idx as usize]
        } else {
            GridTrack::AUTO
        };
        dst.push(GridTrackState::track(def.min_raw(), def.max_raw()));
        let g = if i + 1 < total { gap } else { LengthPercentage::ZERO };
        dst.push(GridTrackState::gutter(g));
    }
}

/// Reorders `items` in place according to `(key, original_index)` pairs using the shared,
/// non-generic `ipnsort` instantiation in `crate::flex::sort_u64_u32_pairs` (keeps `rune-layout`
/// zero-dependency and avoids monomorphizing `driftsort` over the full `GridItemState` struct).
#[inline(never)]
fn sort_grid_items_by_keys(items: &mut [GridItemState], keys: &mut [(u64, u32)]) {
    debug_assert_eq!(items.len(), keys.len());
    assert!(items.len() < u32::MAX as usize);
    crate::flex::sort_u64_u32_pairs(keys);
    for start in 0..keys.len() {
        if keys[start].1 == u32::MAX {
            continue;
        }
        let mut cur = start;
        loop {
            let src = keys[cur].1 as usize;
            keys[cur].1 = u32::MAX;
            if src == start {
                break;
            }
            items.swap(cur, src);
            cur = src;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ExpandedTracks, GridAutoFlow, GridPlacement, GridTrack, LayoutStyle, LengthPercentage,
        Line, Occupancy, SlotId, collect_and_place,
    };
    use crate::length::{line, span};
    use crate::store::LayoutStore;
    use crate::types::FlexDirection;

    #[test]
    fn occupancy_word_boundaries_and_open_cursors() {
        for cols in [1usize, 3, 63, 64, 65, 128, 129] {
            let mut bits = Vec::new();
            let mut occ = Occupancy::new(&mut bits, cols, 3);
            assert!(occ.is_free(0, cols + 8, 0, 5));
            occ.mark(3, 3, 0, 2);
            occ.mark(0, 2, 2, 2);
            assert_eq!(occ.stride(), cols);
            assert!(occ.is_free(0, cols, 0, 3));
            assert_eq!(occ.next_free_in_row(0, 0, cols), 0);
            assert_eq!(occ.next_free_in_row(5, 2, cols + 4), 2);
            assert_eq!(occ.next_free_in_row(0, cols, cols), cols);

            let last = cols - 1;
            occ.mark(0, last, 0, 1);
            assert_eq!(occ.next_free_in_row(0, 0, cols), last);
            assert!(!occ.is_row_full(0, cols));
            assert!(occ.is_free(last, last + 1, 0, 1));
            assert_eq!(occ.is_free(0, last, 0, 1), last == 0);
            occ.mark(last, cols, 0, 1);
            assert!(occ.is_row_full(0, cols));
            assert_eq!(occ.next_free_in_row(0, 0, cols), cols);
            assert_eq!(occ.next_free_in_row(0, 0, cols + 2), cols);

            // Closing row 0 after row 1 is already full advances `first_open_row` past both rows.
            occ.mark(0, cols, 1, 2);
            let (mut first_open_row, mut row_lim) = (0, cols);
            occ.sync_open(&mut first_open_row, &mut row_lim, cols, (0, 1), None);
            assert_eq!(first_open_row, 2);
            assert!(occ.is_free(0, cols, 2, 3));

            // Widening the minor limit resets `first_open_row` to 0.
            occ.sync_open(&mut first_open_row, &mut row_lim, cols + 1, (2, 3), None);
            assert_eq!((first_open_row, row_lim), (0, cols + 1));
        }

        // Cross-word mark/check/find_free_col across 63/64/65 and 127/128/129.
        let mut bits = Vec::new();
        let mut occ = Occupancy::new(&mut bits, 130, 2);
        occ.mark(62, 66, 0, 1);
        assert!(occ.is_free(0, 62, 0, 1));
        assert!(!occ.is_free(63, 64, 0, 1));
        assert!(!occ.is_free(64, 65, 0, 1));
        assert!(occ.is_free(66, 130, 0, 1));
        assert_eq!(occ.next_free_in_row(0, 62, 130), 66);
        occ.mark(66, 128, 0, 1);
        occ.mark(129, 130, 0, 1);
        assert_eq!(occ.find_free_col(62, 129, 2, 0, 1), 129);
        assert_eq!(occ.find_free_col(62, 129, 1, 0, 1), 128);
        assert_eq!(occ.next_free_in_row(0, 62, 130), 128);

        // Packed non-64 stride: row 21 occupies flat bits 63..66 without bleeding into row 20 or 22.
        let mut pbits = Vec::new();
        let mut pocc = Occupancy::new(&mut pbits, 3, 24);
        pocc.mark(0, 3, 21, 22);
        assert!(pocc.is_free(0, 3, 20, 21));
        assert!(pocc.is_row_full(21, 3));
        assert!(pocc.is_free(0, 3, 22, 23));
        assert_eq!(pocc.next_free_in_row(21, 0, 3), 3);

        // Column cursor advances past fully-occupied prefix columns and resets on row growth.
        let mut cbits = Vec::new();
        let mut cocc = Occupancy::new(&mut cbits, 4, 3);
        let mut cf = Vec::new();
        cocc.mark(0, 2, 0, 2);
        cocc.advance_col_free(&mut cf, (0, 2), (0, 2));
        cocc.mark(1, 2, 2, 3);
        cocc.advance_col_free(&mut cf, (1, 2), (2, 3));
        assert_eq!(cf, [2, 3]);
        let (mut first_open_col, mut col_lim) = (0, 3);
        cocc.sync_open(&mut first_open_col, &mut col_lim, 3, (0, 2), Some(cf.as_slice()));
        assert_eq!(first_open_col, 0);
        cocc.mark(0, 1, 2, 3);
        cocc.advance_col_free(&mut cf, (0, 1), (2, 3));
        assert_eq!(cf, [3, 3]);
        cocc.sync_open(&mut first_open_col, &mut col_lim, 3, (0, 1), Some(cf.as_slice()));
        assert_eq!(first_open_col, 2);
        cocc.sync_open(&mut first_open_col, &mut col_lim, 4, (2, 3), Some(cf.as_slice()));
        assert_eq!((first_open_col, col_lim), (0, 4));
    }

    fn place_grid(
        cols: usize,
        rows: usize,
        flow: GridAutoFlow,
        specs: &[(Line<GridPlacement>, Line<GridPlacement>)],
    ) -> Vec<(u16, u16, u16, u16)> {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let mut kids: Vec<SlotId> = Vec::with_capacity(specs.len());
        for (i, &(col, row)) in specs.iter().enumerate() {
            let m = st.begin_children();
            let mut s = LayoutStyle::rune_base(FlexDirection::Row);
            s.set_grid_column(col);
            s.set_grid_row(row);
            kids.push(st.sync_node(i as u64 + 2, i as u32 + 1, s, None, false, m, false).0);
        }
        let rm = st.begin_children();
        for &c in &kids {
            st.push_child(c);
        }
        let (root, _) =
            st.sync_node(1, 0, LayoutStyle::rune_base(FlexDirection::Row), None, false, rm, false);
        st.finish_flatten();
        collect_and_place(
            &st.meta,
            &st.styles,
            &st.curr_children,
            &mut st.scratch,
            root,
            ExpandedTracks::Repeat { track: GridTrack::AUTO, len: cols },
            ExpandedTracks::Repeat { track: GridTrack::AUTO, len: rows },
            &[],
            &[],
            flow,
            LengthPercentage::ZERO,
            LengthPercentage::ZERO,
        );
        assert!(st.scratch.grid_cursors.is_empty());
        st.scratch.grid_items.iter().map(|it| (it.col_start, it.col_end, it.row_start, it.row_end)).collect()
    }

    #[test]
    fn dense_frontiers_preserve_interior_holes() {
        let auto = Line::new(GridPlacement::Auto, GridPlacement::Auto);
        let c = |a: i16, b: i16| Line::new(line(a), line(b));
        let r_span = |n: u16| Line::new(GridPlacement::Auto, span(n));
        assert_eq!(
            place_grid(
                3,
                1,
                GridAutoFlow::RowDense,
                &[
                    (c(1, 2), auto),
                    (c(2, 3), c(2, 3)),
                    (c(1, 3), auto),
                    (c(1, 2), auto),
                    (c(2, 3), auto),
                    (c(1, 2), auto),
                ],
            ),
            [(0, 1, 0, 1), (1, 2, 1, 2), (0, 2, 2, 3), (0, 1, 1, 2), (1, 2, 0, 1), (0, 1, 3, 4)],
        );
        assert_eq!(
            place_grid(
                1,
                3,
                GridAutoFlow::ColumnDense,
                &[
                    (c(1, 2), c(2, 3)),
                    (auto, r_span(2)),
                    (auto, auto),
                    (auto, auto),
                    (auto, r_span(2)),
                    (auto, auto),
                ],
            ),
            [(0, 1, 1, 2), (1, 2, 0, 2), (0, 1, 0, 1), (0, 1, 2, 3), (2, 3, 0, 2), (1, 2, 2, 3)],
        );
        assert_eq!(
            place_grid(
                1,
                1,
                GridAutoFlow::ColumnDense,
                &[(c(1, 2), c(2, 3)), (c(1, 2), r_span(2)), (c(1, 2), auto), (c(1, 2), auto)],
            ),
            [(0, 1, 1, 2), (0, 1, 2, 4), (0, 1, 0, 1), (0, 1, 4, 5)],
        );
        // Non-dense Step 2 keeps its monotonic locked-axis cursor and does not backfill `(0, 0)`.
        assert_eq!(
            place_grid(
                1,
                1,
                GridAutoFlow::Column,
                &[(c(1, 2), c(2, 3)), (c(1, 2), r_span(2)), (c(1, 2), auto)],
            ),
            [(0, 1, 1, 2), (0, 1, 2, 4), (0, 1, 4, 5)],
        );
    }

    #[test]
    fn occupancy_ensure_repack_preserves_word_boundaries() {
        for old_stride in [1usize, 3, 63, 64, 65, 127, 128] {
            let rows = if old_stride <= 3 { 66 } else { 5 };
            let mut bits = Vec::new();
            let mut occ = Occupancy::new(&mut bits, old_stride, rows);
            let mut want = Vec::new();
            for r in 0..rows {
                for c in [0, 1, old_stride / 2, 62, 63, 64, 65, 126, 127, old_stride - 1] {
                    if c < old_stride && ((r + c) % 2 == 0 || c == 63 || c == 64 || c == 127) {
                        occ.mark(c, c + 1, r, r + 1);
                        want.push((r, c));
                    }
                }
            }
            let new_stride = old_stride * 2;
            occ.ensure(new_stride, rows);
            assert_eq!(occ.stride(), new_stride);
            for r in 0..rows {
                for c in 0..new_stride {
                    assert_eq!(!occ.is_free(c, c + 1, r, r + 1), want.contains(&(r, c)));
                }
            }
            for idx in (new_stride * rows)..(occ.bits().len() * 64) {
                assert_eq!(occ.bits()[idx >> 6] & (1u64 << (idx & 63)), 0);
            }
        }
    }
}
