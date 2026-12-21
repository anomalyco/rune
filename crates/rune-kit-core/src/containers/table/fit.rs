//! Built-in column fit-to-content measurement and commit callbacks for [`Table`].

use std::borrow::Cow;
use std::ops::Range;
use std::rc::Rc;

use rune::{El, Span, StateAccess, TextStyle, Tx};

use super::render::HeaderCellFn;
use super::tree::{NestingFn, TREE_CHROME_BASE, resolve_tree_column_index};
use super::view::{CellFn, GetFn, GetMutFn, LenFn, RowActFn, RowIdFn, Table, TableCore, TableHandlers};
use super::{Cell, CellContent, TableColumn, TableRowNesting, TableState, TableStyle};
use crate::Kit;

/// Callback invoked once when a header-divider resize drag (or built-in double-click fit) commits
/// one or two changed column widths.
pub(super) type ResizeEndFn<S> = Rc<dyn Fn(&mut S, &[(&str, f32)], &mut Tx)>;
/// Callback invoked on header-divider double-click with the measured [`ColumnFit`].
pub(super) type FitWithFn<S> = Rc<dyn Fn(&mut S, &str, ColumnFit, &mut Tx)>;
/// Optional per-cell inner-width override callback for fit measurement.
pub(super) type FitMeasureFn<S> = Rc<dyn Fn(&S, usize, &str) -> Option<f32>>;

/// Maximum UTF-8 bytes shaped per cell or header string during fit measurement.
const MAX_MEASURE_BYTES: usize = 8192;
/// Tables with at most this many rows measure every row; larger tables sample an O(window) slice.
const FULL_SCAN_LIMIT: usize = 128;
/// Maximum mounted-window rows sampled in full by direct [`Table::measure_column_fit`] when no
/// live scroll offset or anchor is available.
const DIRECT_MOUNTED_SAMPLE_CAP: usize = 1024;
/// Default `El::virtual_overscan` viewport multiplier when [`Table::virtual_overscan`] is unset.
pub(super) const DEFAULT_OVERSCAN: f32 = 0.75;
/// Maximum `El::virtual_overscan` viewport multiplier (matching `rune`'s `MAX_OVERSCAN`).
const MAX_OVERSCAN: f32 = 8.0;
/// Hard cap on `row_id` probes while resolving a live virtual-list anchor key back to its index.
const MAX_ANCHOR_PROBES: usize = 512;
/// Extra rows sampled above and below the estimated viewport window on large tables.
const WINDOW_MARGIN: usize = 16;

/// Measured fit-to-content widths for one [`TableColumn`], computed by
/// [`Table::measure_column_fit`] and delivered to [`Table::on_column_fit_with`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct ColumnFit {
    /// Width in points needed to show the column's header without truncation (including horizontal
    /// cell padding and the sort chevron when displayed).
    pub header: f32,
    /// Width in points needed to show the widest sampled body cell without truncation (including
    /// horizontal cell padding and tree disclosure chrome when applicable).
    pub content: f32,
    /// Unclamped natural width in points (`header.max(content)`).
    pub natural: f32,
    /// Suggested width in points after clamping [`Self::natural`] to the column's `[min, max]`
    /// bounds.
    pub suggested: f32,
    /// Number of non-spanned body rows sampled to compute [`Self::content`].
    pub sampled_rows: usize,
}

impl ColumnFit {
    /// The recommended column width in points (`self.suggested`).
    pub const fn width(&self) -> f32 {
        self.suggested
    }
}

/// Per-column measurement metadata captured during header construction for double-click fitting.
#[derive(Clone)]
pub(super) struct FitTarget {
    pub(super) style: TableStyle,
    pub(super) sort_chevron_w: f32,
    pub(super) has_custom_header: bool,
    pub(super) tree_indent: Option<f32>,
    pub(super) rows_path: Option<Rc<str>>,
    pub(super) overscan: f32,
}

/// Handler bundle captured by `on_double_press` when [`Table::fit_on_double_click`] or
/// [`Table::on_column_fit_with`] is active.
pub(super) struct FitDoubleClick<S> {
    get: GetFn<S>,
    get_mut: GetMutFn<S>,
    len: LenFn<S>,
    row_id: RowIdFn<S>,
    cell: Option<CellFn<S>>,
    fit_measure: Option<FitMeasureFn<S>>,
    row_nesting: Option<NestingFn<S>>,
    on_column_fit: Option<RowActFn<S>>,
    on_column_fit_with: Option<FitWithFn<S>>,
    on_column_resize_end: Option<ResizeEndFn<S>>,
    fit_on_double_click: bool,
}

impl<S> Clone for FitDoubleClick<S> {
    fn clone(&self) -> Self {
        Self {
            get: self.get.clone(),
            get_mut: self.get_mut.clone(),
            len: self.len.clone(),
            row_id: self.row_id.clone(),
            cell: self.cell.clone(),
            fit_measure: self.fit_measure.clone(),
            row_nesting: self.row_nesting.clone(),
            on_column_fit: self.on_column_fit.clone(),
            on_column_fit_with: self.on_column_fit_with.clone(),
            on_column_resize_end: self.on_column_resize_end.clone(),
            fit_on_double_click: self.fit_on_double_click,
        }
    }
}

impl<S: 'static> FitDoubleClick<S> {
    pub(super) fn from_handlers(h: &TableHandlers<S>) -> Option<Self> {
        Some(Self {
            get: h.get.clone()?,
            get_mut: h.get_mut.clone()?,
            len: h.len.clone(),
            row_id: h.row_id.clone(),
            cell: h.cell.clone(),
            fit_measure: h.fit_measure.clone(),
            row_nesting: h.row_nesting.clone(),
            on_column_fit: h.on_column_fit.clone(),
            on_column_fit_with: h.on_column_fit_with.clone(),
            on_column_resize_end: h.on_column_resize_end.clone(),
            fit_on_double_click: h.fit_on_double_click,
        })
    }

    fn is_live(&self, s: &mut S) -> bool {
        (self.get_mut)(s).is_some() && (self.get)(s).is_some()
    }

    #[inline]
    pub(super) fn run(self, s: &mut S, left: TableColumn, target: FitTarget, tx: &mut Tx) {
        let rows_path = start_fit_double_click(&mut DirectFitApply { dc: &self, s }, &left, &target, tx);
        if let Some(rows_path) = rows_path {
            schedule_deferred_fit(Rc::new(self), rows_path.as_ref(), left, target, tx);
        }
    }
}

trait DeferredFitOps: 'static {
    fn is_live(&self, s: StateAccess<'_>) -> bool;
    fn apply(
        &self,
        s: StateAccess<'_>,
        left: &TableColumn,
        target: &FitTarget,
        anchor_id: Option<&str>,
        scroll_y: Option<f32>,
        tx: &mut Tx,
    );
}

const _: Option<&dyn DeferredFitOps> = None;

impl<S: 'static> DeferredFitOps for FitDoubleClick<S> {
    fn is_live(&self, s: StateAccess<'_>) -> bool {
        s.cast::<S>().is_some_and(|st| FitDoubleClick::is_live(self, st))
    }
    fn apply(
        &self,
        s: StateAccess<'_>,
        left: &TableColumn,
        target: &FitTarget,
        anchor_id: Option<&str>,
        scroll_y: Option<f32>,
        tx: &mut Tx,
    ) {
        if let Some(st) = s.cast::<S>()
            && FitDoubleClick::is_live(self, st)
        {
            apply_fit_double_click(&mut DirectFitApply { dc: self, s: st }, left, target, anchor_id, scroll_y, tx);
        }
    }
}

#[inline(never)]
fn start_fit_double_click(
    ops: &mut dyn FitApplyOps,
    left: &TableColumn,
    target: &FitTarget,
    tx: &mut Tx,
) -> Option<Rc<str>> {
    if !ops.is_live() {
        return None;
    }
    let count = ops.len();
    if !ops.is_live() {
        return None;
    }
    if count > FULL_SCAN_LIMIT
        && let Some(rows_path) = target.rows_path.clone()
    {
        return Some(rows_path);
    }
    apply_fit_double_click(ops, left, target, None, None, tx);
    None
}

#[inline(never)]
fn schedule_deferred_fit(
    ops: Rc<dyn DeferredFitOps>,
    rows_path: &str,
    left: TableColumn,
    target: FitTarget,
    tx: &mut Tx,
) {
    let scroll_y = Rc::new(std::cell::Cell::new(None::<f32>));
    let sy_write = Rc::clone(&scroll_y);
    let scroll_ops = Rc::clone(&ops);
    tx.live_only();
    tx.read_scroll_offset_erased(rows_path, move |s, pos, tx| {
        if !scroll_ops.is_live(s) {
            return;
        }
        sy_write.set(pos.map(|p| p.offset[1]));
        tx.live_only();
    });
    tx.read_anchor_erased(rows_path, move |s, anchor, tx| {
        ops.apply(s, &left, &target, anchor.as_ref().map(|(id, _)| id.as_str()), scroll_y.get(), tx);
    });
}

trait TableFitOps {
    fn has_get(&self) -> bool;
    fn get(&self) -> Option<&TableState>;
    fn len(&self) -> usize;
    fn header_cell_some(&self, col_id: &str, k: &Kit) -> bool;
    fn has_measure_source(&self) -> bool;
    fn has_row_nesting(&self) -> bool;
    fn row_nesting(&self, row: usize) -> Option<TableRowNesting>;
    fn fit_measure(&self, row: usize, col_id: &str) -> Option<f32>;
    fn cell(&self, row: usize, col_id: &str) -> Option<Cell>;
}

const _: Option<&dyn TableFitOps> = None;

struct DirectFitRead<'a, S> {
    s: &'a S,
    get: Option<&'a GetFn<S>>,
    len: &'a LenFn<S>,
    header_cell: Option<&'a HeaderCellFn<S>>,
    cell: Option<&'a CellFn<S>>,
    fit_measure: Option<&'a FitMeasureFn<S>>,
    row_nesting: Option<&'a NestingFn<S>>,
}

impl<S> TableFitOps for DirectFitRead<'_, S> {
    fn has_get(&self) -> bool { self.get.is_some() }
    fn get(&self) -> Option<&TableState> { self.get.and_then(|g| g(self.s)) }
    fn len(&self) -> usize { (self.len)(self.s) }
    fn header_cell_some(&self, col_id: &str, k: &Kit) -> bool {
        self.header_cell.is_some_and(|f| f(self.s, col_id, k).is_some())
    }
    fn has_measure_source(&self) -> bool { self.cell.is_some() || self.fit_measure.is_some() }
    fn has_row_nesting(&self) -> bool { self.row_nesting.is_some() }
    fn row_nesting(&self, row: usize) -> Option<TableRowNesting> { self.row_nesting.map(|f| f(self.s, row)) }
    fn fit_measure(&self, row: usize, col_id: &str) -> Option<f32> { self.fit_measure.and_then(|f| f(self.s, row, col_id)) }
    fn cell(&self, row: usize, col_id: &str) -> Option<Cell> { self.cell.map(|f| f(self.s, row, col_id)) }
}

trait FitApplyOps {
    fn is_live(&mut self) -> bool;
    fn get(&self) -> Option<&TableState>;
    fn get_mut(&mut self) -> Option<&mut TableState>;
    fn len(&self) -> usize;
    fn row_id(&self, row: usize) -> Cow<'_, str>;
    fn measure_with_range(&self, col: &TableColumn, target: &FitTarget, is_sorted: bool, range: Range<usize>) -> ColumnFit;
    fn fit_on_double_click(&self) -> bool;
    fn has_fit_callbacks(&self) -> bool;
    fn on_column_fit(&mut self, col_id: &str, tx: &mut Tx) -> bool;
    fn on_column_fit_with(&mut self, col_id: &str, fit: ColumnFit, tx: &mut Tx) -> bool;
    fn on_column_resize_end(&mut self, col_id: &str, width: f32, tx: &mut Tx);
}

const _: Option<&dyn FitApplyOps> = None;

struct DirectFitApply<'a, S> {
    dc: &'a FitDoubleClick<S>,
    s: &'a mut S,
}

impl<S: 'static> FitApplyOps for DirectFitApply<'_, S> {
    fn is_live(&mut self) -> bool { self.dc.is_live(self.s) }
    fn get(&self) -> Option<&TableState> { (self.dc.get)(self.s) }
    fn get_mut(&mut self) -> Option<&mut TableState> { (self.dc.get_mut)(self.s) }
    fn len(&self) -> usize { (self.dc.len)(self.s) }
    fn row_id(&self, row: usize) -> Cow<'_, str> { (self.dc.row_id)(self.s, row) }
    fn measure_with_range(&self, col: &TableColumn, target: &FitTarget, is_sorted: bool, range: Range<usize>) -> ColumnFit {
        let read = DirectFitRead {
            s: self.s,
            get: Some(&self.dc.get),
            len: &self.dc.len,
            header_cell: None,
            cell: self.dc.cell.as_ref(),
            fit_measure: self.dc.fit_measure.as_ref(),
            row_nesting: self.dc.row_nesting.as_ref(),
        };
        measure_column_with_range(col, target, is_sorted, range, &read)
    }
    fn fit_on_double_click(&self) -> bool { self.dc.fit_on_double_click }
    fn has_fit_callbacks(&self) -> bool { self.dc.on_column_fit.is_some() || self.dc.on_column_fit_with.is_some() }
    fn on_column_fit(&mut self, col_id: &str, tx: &mut Tx) -> bool {
        let Some(f) = &self.dc.on_column_fit else { return false };
        f(self.s, col_id, tx);
        true
    }
    fn on_column_fit_with(&mut self, col_id: &str, fit: ColumnFit, tx: &mut Tx) -> bool {
        let Some(f) = &self.dc.on_column_fit_with else { return false };
        f(self.s, col_id, fit, tx);
        true
    }
    fn on_column_resize_end(&mut self, col_id: &str, width: f32, tx: &mut Tx) {
        if let Some(f) = &self.dc.on_column_resize_end { f(self.s, &[(col_id, width)], tx); }
    }
}

#[inline(never)]
fn apply_fit_double_click(
    ops: &mut dyn FitApplyOps,
    left: &TableColumn,
    target: &FitTarget,
    anchor_id: Option<&str>,
    scroll_y: Option<f32>,
    tx: &mut Tx,
) {
    if !ops.is_live() {
        return;
    }
    let count = ops.len();
    let (is_sorted, built_window, viewport, row_h) = {
        let Some(st) = ops.get() else {
            return;
        };
        let rh = if st.row_height > 0.0 { st.row_height } else { target.style.row_height };
        (st.sort().is_some_and(|(id, _)| id == left.id), st.built_row_window(count), st.viewport, rh)
    };
    let scroll_row = scroll_row_from_offset(scroll_y, row_h, count);
    let ops_ref: &dyn FitApplyOps = &*ops;
    let anchor_idx = anchor_id.and_then(|id| {
        resolve_anchor_index(id, built_window, count, scroll_row, viewport, row_h, target.overscan, &|i| {
            ops_ref.row_id(i)
        })
    });
    let range = sample_row_range(count, anchor_idx, scroll_row, built_window, viewport, row_h, target.overscan);
    let fit = ops.measure_with_range(left, target, is_sorted, range);
    if ops.fit_on_double_click() {
        if !ops.is_live() {
            return;
        }
        let Some(prev) = ops.get().map(|st| st.column_width(&left.id)) else {
            return;
        };
        if prev != Some(fit.suggested) {
            let Some(st) = ops.get_mut() else {
                return;
            };
            st.set_column_width(left.id.clone(), fit.suggested);
        }
        if ops.on_column_fit(&left.id, tx) && !ops.is_live() {
            return;
        }
        if ops.on_column_fit_with(&left.id, fit, tx) && !ops.is_live() {
            return;
        }
        let Some(final_w) = ops.get().map(|st| st.column_width(&left.id)) else {
            return;
        };
        if final_w != prev {
            if let Some(w) = final_w {
                ops.on_column_resize_end(&left.id, w, tx);
            }
        } else if !ops.has_fit_callbacks() {
            tx.live_only();
        }
    } else {
        if !ops.is_live() {
            return;
        }
        if ops.on_column_fit(&left.id, tx) && !ops.is_live() {
            return;
        }
        ops.on_column_fit_with(&left.id, fit, tx);
    }
}

fn measure_text_slice(s: &str, spans: &[Span], font: TextStyle) -> f32 {
    if s.is_empty() {
        return 0.0;
    }
    let end = s.floor_char_boundary(s.len().min(MAX_MEASURE_BYTES));
    let slice = &s[..end];
    // Drop spans when truncated so span byte ranges cannot exceed `slice.len()`.
    let safe_spans = if end < s.len() { &[] } else { spans };
    let w = rune::text::measure(slice, safe_spans, font, None).0;
    if w.is_finite() { w.max(0.0) } else { 0.0 }
}

fn measure_unwrapped(s: &str, font: TextStyle) -> f32 {
    measure_text_slice(s, &[], font).ceil()
}

fn measure_el_width(el: &El) -> Option<f32> {
    let w = rune::el::layout::intrinsic_width_with(el, &mut |text, spans, font| {
        measure_text_slice(text, spans, font)
    });
    if w.is_finite() && w > 0.0 { Some(w.ceil()) } else { None }
}

fn clamp_overscan(overscan: f32) -> f32 {
    if !overscan.is_finite() || overscan <= 0.0 {
        0.0
    } else {
        overscan.min(MAX_OVERSCAN)
    }
}

fn estimated_visible_rows(viewport_h: f32, row_h: f32, count: usize) -> usize {
    let row_h = if row_h.is_finite() && row_h > 0.0 { row_h } else { 28.0 };
    if viewport_h.is_finite() && viewport_h > 0.0 {
        let raw = (viewport_h / row_h).ceil();
        if raw.is_finite() {
            raw.clamp(1.0, count.max(1) as f32) as usize
        } else {
            count.max(1)
        }
    } else {
        32.min(count.max(1))
    }
}

/// Estimates the top visible row index inside `[first..=last]` given the table's visible row count
/// and `virtual_overscan` multiplier, staying exact even when overscan is asymmetrically clipped at
/// the top or bottom of the list (e.g. `anchor == 200` with `vis == 80` and `8x` overscan).
fn estimate_viewport_top(
    first: usize,
    last: usize,
    count: usize,
    visible: usize,
    overscan: f32,
) -> usize {
    let ov_f = (clamp_overscan(overscan) * visible as f32).ceil();
    let ov = if ov_f.is_finite() && ov_f > 0.0 {
        ov_f.min(count as f32) as usize
    } else {
        0
    };
    let raw = if first > 0 && last.saturating_add(1) < count {
        first.saturating_add((last - first).saturating_sub(visible) / 2)
    } else if last.saturating_add(1) < count {
        last.saturating_add(1).saturating_sub(ov.saturating_add(visible))
    } else if first > 0 {
        first.saturating_add(ov)
    } else {
        0
    };
    raw.clamp(first, last)
}

pub(super) type RowIdAt<'a> = dyn Fn(usize) -> Cow<'a, str> + 'a;

#[inline(never)]
fn probe_radial_from(
    anchor_id: &str,
    center: usize,
    lo_bound: usize,
    hi_bound: usize,
    budget: usize,
    row_id: &RowIdAt<'_>,
) -> Option<usize> {
    if budget == 0 || lo_bound > hi_bound {
        return None;
    }
    let center = center.clamp(lo_bound, hi_bound);
    if row_id(center).as_ref() == anchor_id {
        return Some(center);
    }
    let mut probes = 1usize;
    let max_d = (center - lo_bound).max(hi_bound - center);
    for d in 1..=max_d {
        if let Some(lo) = center.checked_sub(d)
            && lo >= lo_bound
        {
            if probes >= budget {
                break;
            }
            probes += 1;
            if row_id(lo).as_ref() == anchor_id {
                return Some(lo);
            }
        }
        if let Some(hi) = center.checked_add(d)
            && hi <= hi_bound
        {
            if probes >= budget {
                break;
            }
            probes += 1;
            if row_id(hi).as_ref() == anchor_id {
                return Some(hi);
            }
        }
    }
    None
}

fn scroll_row_from_offset(scroll_y: Option<f32>, row_h: f32, count: usize) -> Option<usize> {
    let y = scroll_y.filter(|v| v.is_finite() && *v >= 0.0)?;
    if count == 0 {
        return None;
    }
    let rh = if row_h.is_finite() && row_h > 0.0 { row_h } else { 28.0 };
    let raw = (y / rh).floor();
    let idx = if raw.is_finite() {
        raw.clamp(0.0, (count - 1) as f32) as usize
    } else {
        count - 1
    };
    Some(idx)
}

#[inline(never)]
pub(super) fn resolve_anchor_index(
    anchor_id: &str,
    built_window: Option<(usize, usize)>,
    count: usize,
    scroll_row: Option<usize>,
    viewport_h: f32,
    row_h: f32,
    overscan: f32,
    row_id: &RowIdAt<'_>,
) -> Option<usize> {
    if count == 0 {
        return None;
    }
    if let Some(sr) = scroll_row {
        let center = sr.min(count - 1);
        return probe_radial_from(anchor_id, center, 0, count - 1, MAX_ANCHOR_PROBES, row_id);
    }
    let (first, last) = match built_window {
        Some((f, l)) if f <= l && f < count => (f, l.min(count - 1)),
        _ => {
            let end = count.min(MAX_ANCHOR_PROBES);
            return (0..end).find(|&i| row_id(i).as_ref() == anchor_id);
        }
    };
    let visible = estimated_visible_rows(viewport_h, row_h, count);
    let est_top = estimate_viewport_top(first, last, count, visible, overscan);
    probe_radial_from(anchor_id, est_top, first, last, MAX_ANCHOR_PROBES, row_id)
}

pub(super) fn sample_row_range(
    count: usize,
    anchor_idx: Option<usize>,
    scroll_row: Option<usize>,
    built_window: Option<(usize, usize)>,
    viewport_h: f32,
    row_h: f32,
    overscan: f32,
) -> Range<usize> {
    if count <= FULL_SCAN_LIMIT {
        return 0..count;
    }
    let visible_est = estimated_visible_rows(viewport_h, row_h, count);
    let visible = visible_est.min(FULL_SCAN_LIMIT);
    let span = visible.saturating_add(2usize.saturating_mul(WINDOW_MARGIN)).min(FULL_SCAN_LIMIT);
    let before = WINDOW_MARGIN.min(span.saturating_sub(visible));
    let start = if let Some(anchor) = anchor_idx {
        anchor.saturating_sub(before).min(count.saturating_sub(span))
    } else if let Some(sr) = scroll_row {
        sr.min(count - 1).saturating_sub(before).min(count.saturating_sub(span))
    } else if let Some((first, last)) = built_window {
        let est_top = estimate_viewport_top(first, last, count, visible_est, overscan);
        est_top.saturating_sub(before).min(count.saturating_sub(span))
    } else {
        0
    };
    let end = start.saturating_add(span).min(count);
    start..end
}

pub(super) fn direct_sample_row_range(
    count: usize,
    built_window: Option<(usize, usize)>,
    viewport_h: f32,
    row_h: f32,
    overscan: f32,
) -> Range<usize> {
    if count <= FULL_SCAN_LIMIT {
        return 0..count;
    }
    if let Some((first, last)) = built_window {
        let len = last.saturating_sub(first).saturating_add(1);
        if len <= DIRECT_MOUNTED_SAMPLE_CAP {
            return first..last.saturating_add(1).min(count);
        }
    }
    sample_row_range(count, None, None, built_window, viewport_h, row_h, overscan)
}

#[inline(never)]
fn measure_column_with_range(
    col: &TableColumn,
    target: &FitTarget,
    is_sorted: bool,
    range: Range<usize>,
    ops: &dyn TableFitOps,
) -> ColumnFit {
    let style = &target.style;
    let pad = 2.0 * style.cell_pad.max(0.0);
    let header_inner = col.header_fit_width.unwrap_or_else(|| measure_unwrapped(&col.title, style.header_font));
    let sort_extra = if is_sorted && (!target.has_custom_header || col.sortable) {
        2.0 + target.sort_chevron_w
    } else {
        0.0
    };
    let header = pad + header_inner + sort_extra;

    let mut content = 0.0f32;
    let mut sampled_rows = 0usize;
    if ops.has_measure_source() {
        for i in range {
            let mut tree_extra = 0.0f32;
            if let Some(nest) = ops.row_nesting(i) {
                if nest.is_spanned() {
                    continue;
                }
                if let Some(ind) = target.tree_indent {
                    tree_extra = nest.depth() as f32 * ind + TREE_CHROME_BASE;
                }
            }
            sampled_rows += 1;
            let override_w = ops.fit_measure(i, &col.id).filter(|w| w.is_finite()).map(|w| w.max(0.0));
            let inner = override_w.or_else(|| {
                let c = ops.cell(i, &col.id)?;
                match c.fit_width {
                    Some(w) => Some(w),
                    None => match &c.content {
                        CellContent::Text(t) => Some(measure_unwrapped(t, if c.mono { style.mono } else { style.font })),
                        CellContent::El(e) => measure_el_width(e),
                    },
                }
            });
            if let Some(inner_w) = inner {
                content = content.max(pad + tree_extra + inner_w);
            }
        }
    }
    let natural = header.max(content);
    let suggested = col.clamp(natural);
    ColumnFit { header, content, natural, suggested, sampled_rows }
}

#[inline(never)]
fn measure_column_fit_inner(core: &TableCore, k: &Kit, column: &str, ops: &dyn TableFitOps) -> Option<ColumnFit> {
    let resolved = ops.get();
    let missing = ops.has_get() && resolved.is_none();
    let fallback;
    let state = match resolved {
        Some(st) => st,
        None => {
            fallback = TableState::new();
            &fallback
        }
    };
    let declared = core.columns();
    let visible = state.visible_columns(declared);
    let vis_pos = visible.iter().position(|c| c.id == column);
    let col = vis_pos.map(|i| &visible[i]).or_else(|| declared.iter().find(|c| c.id == column))?;
    let style = core.resolved_style(k);
    let is_sorted = state.sort().is_some_and(|(id, _)| id == col.id);
    let has_custom_header = if missing || !is_sorted || col.sortable {
        false
    } else {
        core.header_els.contains_key(&col.id) || ops.header_cell_some(&col.id, k)
    };
    let tree_indent = if ops.has_row_nesting() {
        vis_pos.and_then(|idx| {
            (resolve_tree_column_index(&visible, core.tree_column.as_deref()) == idx).then_some(core.tree_indent)
        })
    } else {
        None
    };
    let overscan = core.resolved_overscan();
    let target = FitTarget {
        style,
        sort_chevron_w: k.text_size(14.0).ceil(),
        has_custom_header,
        tree_indent,
        rows_path: None,
        overscan,
    };
    let count = if missing { 0 } else { ops.len() };
    let row_h = if state.row_height > 0.0 { state.row_height } else { style.row_height };
    let range = direct_sample_row_range(count, state.built_row_window(count), state.viewport, row_h, overscan);
    Some(measure_column_with_range(col, &target, is_sorted, range, ops))
}

impl<S: 'static> Table<S> {
    /// Fires once when a header-divider resize drag commits (or when [`Self::fit_on_double_click`]
    /// changes a column's width), with the slice of `(column_id, width)` pairs whose explicit width
    /// override changed.
    ///
    /// Never fires during `Phase::Move`, on Escape cancellation, on stationary clicks, on drags
    /// clamped at `min`/`max` with zero movement, or on drags returned to their starting width.
    pub fn on_column_resize_end(
        mut self,
        f: impl Fn(&mut S, &[(&str, f32)], &mut Tx) + 'static,
    ) -> Self {
        self.handlers.on_column_resize_end = Some(Rc::new(f));
        self
    }

    /// Fits a resizable column to its measured header and sampled body content when its right-edge
    /// divider is double-clicked (default `false`).
    ///
    /// When `true`, double-clicking measures the column, updates
    /// [`TableState::set_column_width`](super::TableState::set_column_width) to
    /// [`ColumnFit::suggested`], invokes [`Self::on_column_fit`] and
    /// [`Self::on_column_fit_with`] if attached, and fires [`Self::on_column_resize_end`] if the
    /// column's final override width changed (or calls [`Tx::live_only`] when unchanged with no
    /// fit callbacks attached).
    pub fn fit_on_double_click(mut self, on: bool) -> Self {
        self.handlers.fit_on_double_click = on;
        self
    }

    /// A resizable column header's right edge was double-clicked: delivers the column id alongside
    /// its measured [`ColumnFit`] so the app can apply, clamp, or persist the fitted width.
    ///
    /// Composes with [`Self::fit_on_double_click`]`(true)` (which applies `fit.suggested` first)
    /// and keeps [`Self::on_column_fit`] intact for callers that only need the column id.
    pub fn on_column_fit_with(
        mut self,
        f: impl Fn(&mut S, &str, ColumnFit, &mut Tx) + 'static,
    ) -> Self {
        self.handlers.on_column_fit_with = Some(Rc::new(f));
        self
    }

    /// Supplies an optional per-cell inner width override in points for
    /// [`Self::measure_column_fit`] and [`Self::fit_on_double_click`] (excluding horizontal cell
    /// padding and tree disclosure chrome), keeping [`TableColumn`] non-generic.
    ///
    /// Return an `f32` or `Option<f32>`:
    /// - `Some(w)` (finite, clamped to `>= 0.0`) is used directly without calling [`Self::cell`]
    ///   for that row and column (useful for canvases, deferred `memo` cells, or expensive element
    ///   builders).
    /// - `None` (or non-finite values) falls back to [`Cell::fit_width`](super::Cell::fit_width),
    ///   then text shaping for [`Cell::text`](super::Cell::text) or automatic unwrapped intrinsic
    ///   width measurement for [`Cell::el`](super::Cell::el).
    ///
    /// Spanned tree rows and tables constructed with [`Self::new_opt`] whose state is `None` skip
    /// the callback.
    pub fn fit_measure<W: Into<Option<f32>>>(
        mut self,
        f: impl Fn(&S, usize, &str) -> W + 'static,
    ) -> Self {
        self.handlers.fit_measure = Some(Rc::new(move |s, i, col| f(s, i, col).into()));
        self
    }

    /// Measures the fit-to-content widths of declared `column` (by column id) using the table's
    /// configured style, sort indicator, tree nesting, and an O(window) row sample.
    ///
    /// Returns `None` if `column` is not among the table's declared columns.
    pub fn measure_column_fit(&self, s: &S, k: &Kit, column: &str) -> Option<ColumnFit> {
        let ops = DirectFitRead {
            s,
            get: self.handlers.get.as_ref(),
            len: &self.handlers.len,
            header_cell: self.handlers.header_cell.as_ref(),
            cell: self.handlers.cell.as_ref(),
            fit_measure: self.handlers.fit_measure.as_ref(),
            row_nesting: self.handlers.row_nesting.as_ref(),
        };
        measure_column_fit_inner(&self.core, k, column, &ops)
    }
}
