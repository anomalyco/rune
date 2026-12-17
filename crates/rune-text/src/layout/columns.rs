//! Multi-column text flow (CSS `column-count` and `column-gap`) over a single shaped
//! [`BrokenParagraph`].
//!
//! All columns share one underlying Parley layout wrapped at the computed column width so shaping,
//! in-place re-breaking on resize, UTF-8 byte offsets, rich span indices, inline boxes, pills,
//! accessibility text, drag selection, link identity, and clipboard copy remain a single logical
//! text element without synthetic separators.

use std::ops::Range;
use std::rc::Rc;

use crate::{Alignment, BreakReason, BrokenParagraph};

use crate::{Keep, RichLayoutOptions, Span, TextInput, TextSystem};
use rune_core::tok::TextStyle;

/// Rounding slack (in device pixels) absorbed when packing [`ColumnPolicy::Sequential`] lines so
/// `1/64`-px `spec_height` quantization and point-to-device roundtrips never push a line that
/// measured inside the column box into the next column.
const SEQUENTIAL_SLACK_PX: f64 = 1.0 / 32.0;
const MAX_CONSTRAINED_DP_CELLS: usize = 262_144;
#[inline] fn sanitize_scale(s: f32) -> f32 { if s.is_finite() && s > 0.0 { s } else { 1.0 } }
#[inline] fn sanitize_width(w: Option<f32>) -> Option<f32> {
    match w { Some(v) if v.is_nan() || v <= 0.0 => Some(0.0), Some(v) if v.is_finite() => Some(v), _ => None }
}
#[inline] fn clamp_nonneg(v: f32) -> f32 { if v.is_nan() || v <= 0.0 { 0.0 } else { v.min(f32::MAX) } }

/// How wrapped lines distribute across columns in multi-column text flow
/// ([`TextColumns`], `El::text_columns_with`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ColumnPolicy {
    /// Minimize the tallest column's height across the configured columns (CSS
    /// `column-fill: balance`), placing extra lines in earlier columns on ties.
    #[default]
    Balanced,
    /// Fill each column top-to-bottom up to the available height before flowing into the next
    /// column (CSS `column-fill: auto`). Lines past the last column's height remain in the final
    /// column; without a finite height constraint, all lines stay in the first column.
    Sequential,
}

/// Multi-column text flow configuration: column count, horizontal gutter in logical points,
/// breaking [`ColumnPolicy`], and minimum [`orphans`](Self::orphans) / [`widows`](Self::widows)
/// line constraints. A `count <= 1` disables multi-column flow (single-column).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextColumns {
    count: u16,
    gap: f32,
    policy: ColumnPolicy,
    orphans: u16,
    widows: u16,
}

impl Default for TextColumns {
    #[inline]
    fn default() -> Self {
        Self::SINGLE
    }
}

impl Eq for TextColumns {}

impl TextColumns {
    /// Single-column default (`count = 1`, `gap = 0.0`, [`ColumnPolicy::Balanced`],
    /// `orphans = 1`, `widows = 1`).
    pub const SINGLE: Self = Self {
        count: 1,
        gap: 0.0,
        policy: ColumnPolicy::Balanced,
        orphans: 1,
        widows: 1,
    };

    /// Creates a balanced multi-column configuration with `count` columns separated by `gap`
    /// logical points. `count <= 1` produces single-column flow; non-finite or negative `gap`
    /// clamps to `0.0`. Both `orphans` and `widows` default to `1` (unconstrained).
    #[inline]
    pub fn new(count: usize, gap: f32) -> Self {
        let count = count.clamp(1, u16::MAX as usize) as u16;
        let gap = if count > 1 && gap.is_finite() && gap > 0.0 {
            gap
        } else {
            0.0
        };
        Self {
            count,
            gap,
            policy: ColumnPolicy::Balanced,
            orphans: 1,
            widows: 1,
        }
    }

    /// Sets the column breaking [`ColumnPolicy`].
    #[inline]
    pub fn policy(mut self, policy: ColumnPolicy) -> Self {
        if self.count > 1 {
            self.policy = policy;
        }
        self
    }

    /// Sets the minimum number of lines of a paragraph that must remain at the bottom of a column
    /// before a column break (CSS `orphans`). Values of `0` clamp to `1`; ignored when
    /// `count <= 1` so single-column flow stays normalized to [`Self::SINGLE`].
    #[inline]
    pub fn orphans(mut self, min_lines: u16) -> Self {
        if self.count > 1 {
            self.orphans = min_lines.max(1);
        }
        self
    }

    /// Sets the minimum number of lines of a paragraph that must appear at the top of the next
    /// column after a column break (CSS `widows`). Values of `0` clamp to `1`; ignored when
    /// `count <= 1` so single-column flow stays normalized to [`Self::SINGLE`].
    #[inline]
    pub fn widows(mut self, min_lines: u16) -> Self {
        if self.count > 1 {
            self.widows = min_lines.max(1);
        }
        self
    }

    /// Configured column count (`>= 1`).
    #[inline]
    pub const fn count(self) -> usize {
        self.count as usize
    }

    /// Horizontal gutter between adjacent columns in logical points (`>= 0.0`, always finite).
    #[inline]
    pub const fn gap(self) -> f32 {
        self.gap
    }

    /// Column breaking policy.
    #[inline]
    pub const fn column_policy(self) -> ColumnPolicy {
        self.policy
    }

    /// Minimum lines of a paragraph kept at the bottom of a column before a break (`>= 1`).
    #[inline]
    pub const fn orphan_lines(self) -> u16 {
        self.orphans
    }

    /// Minimum lines of a paragraph kept at the top of a column after a break (`>= 1`).
    #[inline]
    pub const fn widow_lines(self) -> u16 {
        self.widows
    }

    /// Whether multi-column flow is enabled (`count > 1`).
    #[inline]
    pub const fn is_active(self) -> bool {
        self.count > 1
    }

    /// Canonical `(count, gap_bits, policy_tag, orphans, widows)` tuple for deterministic hashing
    /// and comparison.
    #[doc(hidden)]
    #[inline]
    pub fn hash_bits(self) -> (u16, u32, u8, u16, u16) {
        if !self.is_active() {
            return (1, 0, 0, 1, 1);
        }
        let gap_bits = if self.gap == 0.0 { 0 } else { self.gap.to_bits() };
        let tag = match self.policy {
            ColumnPolicy::Balanced => 0,
            ColumnPolicy::Sequential => 1,
        };
        (self.count, gap_bits, tag, self.orphans, self.widows)
    }
}

/// One populated visual column slice inside a [`ColumnLayout`], in device pixels relative to the
/// text element's layout origin.
#[derive(Clone, Debug, PartialEq)]
pub struct ColumnSlice {
    /// Non-empty contiguous visual line range inside [`ColumnLayout::layout`].
    pub lines: Range<usize>,
    /// Horizontal offset of this column's start edge from the text layout origin (device px).
    pub x: f32,
    /// Vertical offset added to lines in `lines` (`-block_min_coord` of `lines.start`), placing
    /// the column's first line at `y = 0.0` (device px).
    pub y_offset: f32,
    /// Track width allocated to this column (device px).
    pub col_width: f32,
    /// Rendered vertical span of this column (device px).
    pub height: f32,
    /// Content UTF-8 byte range spanned by `lines` (`0..0` when only inline boxes appear).
    pub byte_range: Range<usize>,
}

/// A single shaped [`Layout`] partitioned across side-by-side visual columns (in device pixels).
pub struct ColumnLayout {
    pub layout: Rc<BrokenParagraph>,
    pub columns: Vec<ColumnSlice>,
    pub config: TextColumns,
    /// Column wrap width in device px.
    pub col_width: f32,
    /// Gutter width in device px.
    pub gap_px: f32,
    pub(crate) width: f32,
    pub(crate) full_width: f32,
    pub(crate) height: f32,
    pub(crate) rtl: bool,
}

impl ColumnLayout {
    /// Per-column wrap width (in device px) for container width `max_width` (in device px).
    #[inline]
    pub fn column_width_for(max_width: Option<f32>, config: TextColumns, scale: f32) -> Option<f32> {
        let w = sanitize_width(max_width)?;
        if !config.is_active() {
            return Some(w);
        }
        let n = config.count() as f32;
        let gap_px = clamp_nonneg(config.gap() * sanitize_scale(scale));
        let gutters = clamp_nonneg(gap_px * (n - 1.0));
        Some(((w - gutters) / n).max(0.0))
    }

    /// Partitions all visual lines of `layout` into columns per `config`.
    ///
    /// `max_width` and `max_height` are in device pixels. `max_width` determines column track
    /// spacing (falling back to `layout.full_width()` when `None`); `max_height` bounds each
    /// column before overflowing to the next when `config.column_policy()` is
    /// [`ColumnPolicy::Sequential`].
    pub fn build(
        layout: Rc<BrokenParagraph>,
        config: TextColumns,
        scale: f32,
        max_width: Option<f32>,
        max_height: Option<f32>,
    ) -> Self {
        Self::build_clamped(layout, config, scale, max_width, max_height, 0)
    }

    /// Like [`Self::build`], considering at most `max_lines` leading lines (`0` means all lines).
    pub fn build_clamped(
        layout: Rc<BrokenParagraph>,
        config: TextColumns,
        scale: f32,
        max_width: Option<f32>,
        max_height: Option<f32>,
        max_lines: usize,
    ) -> Self {
        let count = config.count().max(1);
        let n_f = count as f32;
        let (scale, max_width) = (sanitize_scale(scale), sanitize_width(max_width));
        let gap_px = if count > 1 { clamp_nonneg(config.gap() * scale) } else { 0.0 };
        let gutters = clamp_nonneg(gap_px * (n_f - 1.0));
        // Parley shapes a synthetic space for "" to hold strut metrics; treat contentless
        // layouts as zero-width so empty multi-column text never reports synthetic space + gutters.
        let has_content = super::line_metrics::layout_has_content(&layout);
        let lfw = if has_content { clamp_nonneg(layout.full_width()) } else { 0.0 };
        let lw = if has_content { clamp_nonneg(layout.width()) } else { 0.0 };
        let col_w = match max_width {
            Some(w) => ((w - gutters) / n_f).max(0.0),
            None => lfw,
        };
        let line_count = if max_lines > 0 {
            layout.len().min(max_lines)
        } else {
            layout.len()
        };
        let mut bounds: Vec<(f32, f32)> = Vec::with_capacity(line_count);
        for li in 0..line_count {
            if let Some(line) = layout.get(li) {
                let m = line.metrics();
                bounds.push((m.block_min_coord, m.block_max_coord.max(m.block_min_coord)));
            }
        }
        let orphans = usize::from(config.orphan_lines());
        let widows = usize::from(config.widow_lines());
        let ranges = if bounds.is_empty() {
            Vec::new()
        } else if count <= 1 || bounds.len() <= 1 {
            Vec::from([0..bounds.len()])
        } else if orphans <= 1 && widows <= 1 {
            match config.column_policy() {
                ColumnPolicy::Balanced => partition_balanced(&bounds, count),
                ColumnPolicy::Sequential => partition_sequential(&bounds, count, max_height),
            }
        } else {
            let para = paragraph_bounds(&layout, line_count);
            match config.column_policy() {
                ColumnPolicy::Balanced => {
                    partition_balanced_constrained(&bounds, &para, count, orphans, widows)
                }
                ColumnPolicy::Sequential => partition_sequential_constrained(
                    &bounds, &para, count, max_height, orphans, widows,
                ),
            }
        };
        let rtl = layout.is_rtl();
        let stride = clamp_nonneg(col_w + gap_px);
        let mut columns = Vec::with_capacity(ranges.len());
        let mut max_col_h = 0.0f32;
        for (ci, lines) in ranges.into_iter().enumerate() {
            let top = bounds[lines.start].0;
            let bot = bounds[lines.end - 1].1;
            let h = (bot - top).max(0.0);
            max_col_h = max_col_h.max(h);
            let x = clamp_nonneg((if rtl { count - 1 - ci } else { ci }) as f32 * stride);
            let (mut bs, mut be) = (usize::MAX, 0usize);
            for li in lines.clone() {
                if let Some(line) = layout.get(li) {
                    let r = line.text_range();
                    if r.start <= r.end {
                        bs = bs.min(r.start);
                        be = be.max(r.end);
                    }
                }
            }
            let byte_range = if bs <= be { bs..be } else { 0..0 };
            columns.push(ColumnSlice {
                lines,
                x,
                y_offset: -top,
                col_width: col_w,
                height: h,
                byte_range,
            });
        }
        // Preserve the fixed point `((measured_w - gutters) / N) == layout.width()` so shrink-to-fit
        // measurement never re-wraps column 0 when `lay_out_text` runs at the returned width.
        let width = if columns.is_empty() || (columns.len() == 1 && lw == 0.0) {
            0.0
        } else {
            clamp_nonneg(n_f * lw + gutters)
        };
        let full_width = if columns.is_empty() || (columns.len() == 1 && lfw == 0.0) {
            0.0
        } else {
            let track_w = match max_width {
                Some(_) => col_w.max(lfw),
                None => lfw,
            };
            clamp_nonneg(n_f * track_w + gutters)
        };
        Self {
            layout,
            columns,
            config,
            col_width: col_w,
            gap_px,
            width,
            full_width,
            height: max_col_h,
            rtl,
        }
    }

    /// Number of populated columns (`0..=config.count()`).
    #[inline]
    pub fn column_count(&self) -> usize {
        self.columns.len()
    }

    /// Whether column progression runs right-to-left (`Flow::Rtl`).
    #[inline]
    pub fn is_rtl(&self) -> bool {
        self.rtl
    }

    /// Column slice holding visual line `line_ix`, if within this layout.
    #[inline]
    pub fn column_for_line(&self, line_ix: usize) -> Option<&ColumnSlice> {
        let idx = self.columns.partition_point(|c| c.lines.end <= line_ix);
        self.columns.get(idx).filter(|c| c.lines.contains(&line_ix))
    }

    /// Column index holding content byte `at` with `affinity`.
    pub(crate) fn column_index_for_byte(
        &self,
        at: usize,
        affinity: crate::Affinity,
    ) -> Option<usize> {
        if self.columns.is_empty() {
            return None;
        }
        let (li, _) = super::cursor::line_for_cursor(&self.layout, at, affinity)?;
        let idx = self.columns.partition_point(|c| c.lines.end <= li);
        Some(idx.min(self.columns.len() - 1))
    }

    /// Column slice holding content byte `at` with `affinity`.
    #[inline]
    pub fn column_for_byte(
        &self,
        at: usize,
        affinity: crate::Affinity,
    ) -> Option<&ColumnSlice> {
        self.columns.get(self.column_index_for_byte(at, affinity)?)
    }

    /// Populated column containing horizontal coordinate `x` (device px from layout origin), or
    /// the horizontally nearest populated column when `x` falls in a gutter or past either edge.
    /// Exact gutter midpoints resolve to the leftmost adjacent column.
    pub fn column_for_x(&self, x: f32) -> Option<&ColumnSlice> {
        if self.columns.is_empty() {
            return None;
        }
        if !x.is_finite() {
            return if x.is_nan() {
                Some(&self.columns[0])
            } else if x.is_sign_negative() {
                self.columns.iter().min_by(|a, b| a.x.total_cmp(&b.x))
            } else {
                self.columns.iter().max_by(|a, b| a.x.total_cmp(&b.x))
            };
        }
        if let Some(hit) = self
            .columns
            .iter()
            .find(|c| x >= c.x && x <= c.x + c.col_width)
        {
            return Some(hit);
        }
        let dist = |c: &ColumnSlice| {
            if x < c.x {
                c.x - x
            } else if x > c.x + c.col_width {
                x - (c.x + c.col_width)
            } else {
                0.0
            }
        };
        self.columns
            .iter()
            .min_by(|a, b| dist(a).total_cmp(&dist(b)).then_with(|| a.x.total_cmp(&b.x)))
    }
}

#[inline]
fn span_height(bounds: &[(f32, f32)], start: usize, end: usize) -> f64 {
    (f64::from(bounds[end - 1].1) - f64::from(bounds[start].0)).max(0.0)
}

fn partition_sequential(
    bounds: &[(f32, f32)],
    count: usize,
    max_height: Option<f32>,
) -> Vec<Range<usize>> {
    let len = bounds.len();
    let Some(cap) = max_height.filter(|h| h.is_finite()) else {
        return Vec::from([0..len]);
    };
    let limit = f64::from(cap.max(0.0)) + SEQUENTIAL_SLACK_PX;
    let mut start = 0usize;
    let mut out = Vec::with_capacity(count.min(len));
    for col in 0..count {
        if start >= len {
            break;
        }
        if col + 1 == count {
            out.push(start..len);
            break;
        }
        let mut end = start + 1;
        while end < len && span_height(bounds, start, end + 1) <= limit {
            end += 1;
        }
        out.push(start..end);
        start = end;
    }
    out
}

fn partition_balanced(bounds: &[(f32, f32)], count: usize) -> Vec<Range<usize>> {
    let len = bounds.len();
    let mut lo = (0..len)
        .map(|i| span_height(bounds, i, i + 1))
        .fold(0.0f64, f64::max);
    let mut hi = span_height(bounds, 0, len);
    let fits = |cap: f64| -> bool {
        let mut cols = 0usize;
        let mut start = 0usize;
        while start < len {
            cols += 1;
            if cols > count {
                return false;
            }
            let mut end = start + 1;
            while end < len && span_height(bounds, start, end + 1) <= cap {
                end += 1;
            }
            start = end;
        }
        true
    };
    for _ in 0..48 {
        let mid = lo + (hi - lo) * 0.5;
        if fits(mid) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    let best = hi + 1e-5 * hi.max(1.0);
    let mut start = 0usize;
    let mut out = Vec::with_capacity(count.min(len));
    for col in 0..count {
        if start >= len {
            break;
        }
        if col + 1 == count {
            out.push(start..len);
            break;
        }
        let mut end = start + 1;
        while end < len && span_height(bounds, start, end + 1) <= best {
            end += 1;
        }
        out.push(start..end);
        start = end;
    }
    out
}

/// Maps each visual line in `0..line_count` to its enclosing paragraph range `(p_start, p_end)`
/// using [`BreakReason::Explicit`] to identify paragraph ends.
fn paragraph_bounds(layout: &BrokenParagraph, line_count: usize) -> Vec<(usize, usize)> {
    let mut explicit = Vec::with_capacity(line_count);
    for li in 0..line_count {
        if let Some(line) = layout.get(li) {
            explicit.push(line.break_reason() == BreakReason::Explicit);
        }
    }
    let len = explicit.len();
    let mut para = vec![(0usize, 0usize); len];
    let mut p_start = 0usize;
    while p_start < len {
        let mut p_end = p_start + 1;
        while p_end < len && !explicit[p_end - 1] {
            p_end += 1;
        }
        para[p_start..p_end].fill((p_start, p_end));
        p_start = p_end;
    }
    para
}

/// Exact `O(cols * n)` backward feasibility DP for constrained multi-column partitioning.
///
/// Every column slice `s..e` obeys CSS Fragmentation `orphans` and `widows`: a fragment starting
/// mid-paragraph (`s > p_start`) keeps `>= widows` lines of that paragraph at its top, and a
/// fragment ending mid-paragraph (`e < q_end`) keeps `>= orphans` lines at its bottom. Ties prefer
/// fullest earlier columns.
#[allow(clippy::too_many_arguments)]
fn dp_partition(
    bounds: &[(f32, f32)],
    para: &[(usize, usize)],
    count: usize,
    cap: f64,
    allow_last_overflow: bool,
    orphans: usize,
    widows: usize,
    reconstruct: bool,
) -> Option<Vec<Range<usize>>> {
    let len = bounds.len();
    let cols = count.min(len);
    let cells = cols.checked_mul(len).filter(|&c| c > 0 && c <= MAX_CONSTRAINED_DP_CELLS)?;

    let mut valid_start = vec![false; len + 1];
    for (i, (&(p_start, p_end), slot)) in para.iter().zip(&mut valid_start[..len]).enumerate() {
        *slot = i == p_start || p_end - i >= widows;
    }
    valid_start[len] = true;

    let mut end_ok = vec![false; len + 1];
    for (i, (&(q_start, q_end), slot)) in para.iter().zip(&mut end_ok[1..=len]).enumerate() {
        let e = i + 1;
        *slot = e == q_end || e - q_start >= orphans;
    }

    let mut max_end = vec![0usize; len];
    let mut r = 1usize;
    for (s, slot) in max_end.iter_mut().enumerate() {
        if r <= s {
            r = s + 1;
        }
        while r > s + 1 && span_height(bounds, s, r) > cap {
            r -= 1;
        }
        while r < len && span_height(bounds, s, r + 1) <= cap {
            r += 1;
        }
        *slot = r;
    }

    let mut prev_reach = vec![false; len + 1];
    prev_reach[len] = true;
    let mut cur_reach = vec![false; len + 1];
    let mut prev_good = vec![usize::MAX; len + 1];
    let mut prev_good_ok = vec![usize::MAX; len + 1];
    // `cols >= 1` and `cells <= MAX_CONSTRAINED_DP_CELLS < u32::MAX` guarantee `len <= u32::MAX`.
    let mut next = if reconstruct { vec![0u32; cells] } else { Vec::new() };

    for rem in 1..=cols {
        let mut last_good = usize::MAX;
        let mut last_good_ok = usize::MAX;
        for e in 0..=len {
            if prev_reach[e] && valid_start[e] {
                last_good = e;
                if end_ok[e] {
                    last_good_ok = e;
                }
            }
            prev_good[e] = last_good;
            prev_good_ok[e] = last_good_ok;
        }

        cur_reach.fill(false);
        cur_reach[len] = true;
        let overflow_col = allow_last_overflow && rem == 1;
        let row_off = (rem - 1) * len;

        for s in 0..len {
            if !valid_start[s] {
                continue;
            }
            let (p_start, p_end) = para[s];
            let hi = if overflow_col { len } else { max_end[s] };
            let mut chosen = 0usize;

            if hi >= p_end {
                let e2 = prev_good_ok[hi];
                if e2 != usize::MAX && e2 >= p_end {
                    chosen = e2;
                }
            }
            if chosen == 0 && p_end > 1 {
                let min_step = if s == p_start { orphans } else { orphans.max(widows) };
                let lo1 = s.saturating_add(min_step);
                let hi1 = hi.min(p_end - 1);
                if lo1 <= hi1 {
                    let e1 = prev_good[hi1];
                    if e1 != usize::MAX && e1 >= lo1 {
                        chosen = e1;
                    }
                }
            }

            if chosen > 0 {
                cur_reach[s] = true;
                if reconstruct {
                    next[row_off + s] = chosen as u32;
                }
            }
        }
        std::mem::swap(&mut prev_reach, &mut cur_reach);
    }

    if !prev_reach[0] {
        return None;
    }
    if !reconstruct {
        return Some(Vec::new());
    }

    let mut out = Vec::with_capacity(cols);
    let mut s = 0usize;
    for rem in (1..=cols).rev() {
        if s >= len {
            break;
        }
        let e = next[(rem - 1) * len + s] as usize;
        debug_assert!(e > s && e <= len);
        out.push(s..e);
        s = e;
    }
    Some(out)
}

fn partition_sequential_constrained(
    bounds: &[(f32, f32)],
    para: &[(usize, usize)],
    count: usize,
    max_height: Option<f32>,
    orphans: usize,
    widows: usize,
) -> Vec<Range<usize>> {
    let len = bounds.len();
    let Some(cap) = max_height.filter(|h| h.is_finite()) else {
        return Vec::from([0..len]);
    };
    let limit = f64::from(cap.max(0.0)) + SEQUENTIAL_SLACK_PX;
    dp_partition(bounds, para, count, limit, false, orphans, widows, true)
        .or_else(|| dp_partition(bounds, para, count, limit, true, orphans, widows, true))
        .or_else(|| {
            (widows > 1 && orphans > 1)
                .then(|| {
                    dp_partition(bounds, para, count, limit, false, orphans, 1, true)
                        .or_else(|| dp_partition(bounds, para, count, limit, true, orphans, 1, true))
                })
                .flatten()
        })
        .unwrap_or_else(|| partition_sequential(bounds, count, max_height))
}

fn partition_balanced_constrained(
    bounds: &[(f32, f32)],
    para: &[(usize, usize)],
    count: usize,
    orphans: usize,
    widows: usize,
) -> Vec<Range<usize>> {
    let len = bounds.len();
    if count.min(len).checked_mul(len).is_none_or(|c| c > MAX_CONSTRAINED_DP_CELLS) {
        return partition_balanced(bounds, count);
    }
    let mut lo = (0..len)
        .map(|i| span_height(bounds, i, i + 1))
        .fold(0.0f64, f64::max);
    let mut hi = span_height(bounds, 0, len);
    for _ in 0..48 {
        let mid = lo + (hi - lo) * 0.5;
        if dp_partition(bounds, para, count, mid, false, orphans, widows, false).is_some() {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    let best = hi + 1e-5 * hi.max(1.0);
    dp_partition(bounds, para, count, best, false, orphans, widows, true)
        .unwrap_or_else(|| partition_balanced(bounds, count))
}

impl TextSystem {
    /// Shapes and distributes `text` (with `spans`) across side-by-side columns per `columns`
    /// inside a single [`ColumnLayout`] (in device pixels).
    #[allow(clippy::too_many_arguments)]
    pub fn layout_columns(
        &mut self,
        text: &str,
        spans: &[Span],
        style: TextStyle,
        scale: f32,
        max_width: Option<f32>,
        max_height: Option<f32>,
        columns: TextColumns,
        options: RichLayoutOptions,
    ) -> Rc<ColumnLayout> {
        let scale = sanitize_scale(scale);
        let col_w = ColumnLayout::column_width_for(max_width, columns, scale);
        let input = TextInput {
            mono_tab_columns: options.mono_tab_columns_value(),
            line_height_mode: options.line_height_mode_value(),
            wrap_anywhere: options.is_wrap_anywhere(),
            dir: options.text_dir_value(),
            language: options.language_value(),
            ..TextInput::plain(text, spans, style)
        };
        let layout = self.layout_input(&input, scale, col_w, options.alignment(), Keep::Cached);
        Rc::new(ColumnLayout::build(layout, columns, scale, max_width, max_height))
    }

    /// Lays out `spec` into a [`ColumnLayout`] using `break_width` (which may carry `FIT_SLACK`)
    /// for line breaking and `track_width` (unslacked content width) for column track placement.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn layout_text_columns(
        &mut self,
        spec: &TextInput<'_>,
        columns: TextColumns,
        scale: f32,
        break_width: Option<f32>,
        track_width: Option<f32>,
        max_height: Option<f32>,
        max_lines: usize,
        align: Alignment,
    ) -> Rc<ColumnLayout> {
        let scale = sanitize_scale(scale);
        let col_w = ColumnLayout::column_width_for(break_width, columns, scale);
        let layout = self.layout_for_spec(spec, scale, col_w, align);
        Rc::new(ColumnLayout::build_clamped(
            layout,
            columns,
            scale,
            track_width,
            max_height,
            max_lines,
        ))
    }
}

#[cfg(test)]
#[path = "columns_tests.rs"]
mod tests;