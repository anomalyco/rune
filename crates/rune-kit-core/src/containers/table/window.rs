//! Horizontal column windowing and frozen leading/trailing columns for wide [`Table`](super::Table)s.
//!
//! When [`Table::scroll_wide`](super::Table::scroll_wide) and
//! [`Table::virtual_columns`](super::Table::virtual_columns) are enabled and the visible columns'
//! total width exceeds the viewport width, every column resolves to its exact fixed or minimum
//! width. [`ColumnPlan`] partitions the visible columns into:
//!
//! - Leading frozen columns (`0..lead`), always mounted with `El::sticky_left(inset)`.
//! - A horizontal window of non-frozen middle columns (`lead..trail_start`) covering the viewport
//!   plus overscan on each side, together with any non-frozen column currently pinned by resize,
//!   reorder, or keyboard focus (including caret browsing).
//! - Trailing frozen columns (`trail_start..n`), always mounted with `El::sticky_right(inset)`.
//! - Fixed-width `a11y_hidden` spacers filling the exact pixel spans of unmounted middle columns
//!   so total scrollable width and every mounted column's x-position stay identical to a
//!   non-virtualised wide table.
//!
//! Horizontal scroll offsets are observed via `content`'s `on_layout_tx` and checked against
//! [`BandParams`]: offsets staying within the hysteresis band call `Tx::live_only()` so vertical
//! scrolls and small sideways scrolls trigger zero `view` rebuilds.

use std::cell::Cell;
use std::rc::Rc;

use rune::{Color, Direction, El, Key, KeyEvent, Shadow, Tx, el};
use rune_core::SmallVec;

use super::{ColumnResizeMode, TableColumn, TableState, Width};

/// Horizontal step in points for Left/Right keys on a `scroll_wide` table, matching Rune's
/// `scroller_key` `LINE` constant and Blink's `kPixelsPerLineStep`.
const HORIZONTAL_KEY_STEP: f32 = 40.0;

/// Assumed viewport width before `viewport` has laid out on frame 0 so very wide tables avoid
/// building every column on launch while narrow tables still mount all columns normally.
const INITIAL_VIEW_W: f32 = 1280.0;
/// Overscan added to each side of the horizontal viewport, as a fraction of viewport width.
const OVERSCAN_RATIO: f32 = 0.5;
/// Minimum horizontal overscan on each side in points.
const MIN_OVERSCAN: f32 = 200.0;
/// Fraction of overscan used as the edge hysteresis trigger (`margin = overscan * (1 - EDGE_RATIO)`).
const EDGE_RATIO: f32 = 0.5;

/// Horizontal column windowing state owned by [`TableState`](super::TableState).
#[derive(Default)]
pub(super) struct ColumnWindow {
    /// Viewport left edge in window points (updated from `viewport`'s `on_layout_tx`).
    /// Never read by `Table::build`, so updating it inside a `live_only` callback never causes
    /// stale-view warnings.
    viewport_x: f32,
    /// Viewport width in window points (updated from `viewport`'s `on_layout_tx`).
    /// Never read by `Table::build`.
    viewport_w: f32,
    /// Live `(offset_x, max_x, rtl)` from `viewport`'s `on_scroll_offset`, updated without view
    /// rebuilds and never read by `Table::build`.
    live_x: Rc<Cell<(f32, f32, bool)>>,
    /// Committed horizontal scroll offset the current column window was built around.
    /// Only updated when `scroll_x` leaves the active [`BandParams`] (which triggers a commit).
    anchor_x: f32,
    /// Column id that currently holds keyboard focus (or caret browsing) inside a body cell,
    /// pinned so horizontal scrolling never unmounts the focused cell.
    focused_column: Option<String>,
}

fn finite_or_zero(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

fn finite_non_neg(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

impl ColumnWindow {
    pub(super) fn set_viewport_bounds(&mut self, x: f32, w: f32) {
        self.viewport_x = finite_or_zero(x);
        self.viewport_w = finite_non_neg(w);
    }

    pub(super) fn live_x_handle(&self) -> Rc<Cell<(f32, f32, bool)>> {
        Rc::clone(&self.live_x)
    }

    /// Scrolls a `scroll_wide` viewport horizontally on plain Left/Right when its columns exceed
    /// the viewport, respecting RTL direction. Returns `false` when the key is not a plain
    /// horizontal arrow or when the table does not overflow horizontally.
    pub(super) fn step_horizontal_key(
        &self,
        ev: &KeyEvent,
        viewport_path: &str,
        total_width: f32,
        tx: &mut Tx,
    ) -> bool {
        if !matches!(ev.key, Key::Left | Key::Right)
            || ev.mods.shift
            || ev.mods.cmd
            || ev.mods.alt
            || ev.mods.ctrl
        {
            return false;
        }
        let (cur_x, live_max, rtl) = self.live_x.get();
        let max_x = if live_max > 0.0 { live_max } else { (total_width - self.viewport_w).max(0.0) };
        if max_x <= 0.5 {
            return false;
        }
        let forward = match tx.key_direction() {
            Direction::Rtl => ev.key == Key::Left,
            Direction::Ltr | Direction::Auto => ev.key == Key::Right,
        };
        let next = if forward {
            (cur_x + HORIZONTAL_KEY_STEP).min(max_x)
        } else {
            (cur_x - HORIZONTAL_KEY_STEP).max(0.0)
        };
        self.live_x.set((next, max_x, rtl));
        tx.scroll_to_x(viewport_path, next);
        tx.live_only();
        true
    }

    pub(super) fn anchor_x(&self) -> f32 {
        self.anchor_x
    }

    pub(super) fn focused_column(&self) -> Option<&str> {
        self.focused_column.as_deref()
    }

    /// Updates the focused column pin from a cell's `on_focus_within_change`.
    /// Calls `tx.live_only()` whenever the change does not alter the set of mounted columns.
    pub(super) fn set_focused_column(
        &mut self,
        id: &str,
        within: bool,
        in_base_window: bool,
        tx: &mut Tx,
    ) {
        if within {
            if self.focused_column.as_deref() == Some(id) || in_base_window {
                self.focused_column = Some(id.to_owned());
                tx.live_only();
            } else {
                self.focused_column = Some(id.to_owned());
            }
        } else if self.focused_column.as_deref() == Some(id) {
            self.focused_column = None;
            if in_base_window {
                tx.live_only();
            }
        } else {
            tx.live_only();
        }
    }

    /// Observes `content`'s laid-out `x` coordinate inside `viewport`. Calls `tx.live_only()`
    /// while logical `scroll_x` stays inside `band`; otherwise updates `anchor_x` and commits
    /// instantly so the column window re-centres around the new logical scroll position.
    pub(super) fn observe_content_x(&mut self, content_x: f32, band: BandParams, tx: &mut Tx) {
        if !content_x.is_finite() {
            tx.live_only();
            return;
        }
        let (_, _, rtl) = self.live_x.get();
        let scroll_x = logical_scroll_x(self.viewport_x, self.viewport_w, content_x, band, rtl);
        if band.contains(scroll_x) {
            tx.live_only();
        } else {
            self.anchor_x = scroll_x;
            tx.instant();
        }
    }
}

/// Maps `content`'s physical laid-out `content_x` to the logical horizontal scroll offset in
/// `[0.0, max_scroll]`. In LTR, `content` starts flush with `viewport_x` (`0.0` at start,
/// `max_scroll` at end); in RTL, `content` starts flush with the viewport's right edge so its
/// physical left edge sits at `viewport_x - max_scroll` at logical start (`0.0`) and reaches
/// `viewport_x` at logical end (`max_scroll`).
fn logical_scroll_x(viewport_x: f32, viewport_w: f32, content_x: f32, band: BandParams, rtl: bool) -> f32 {
    let viewport_x = finite_or_zero(viewport_x);
    let content_x = finite_or_zero(content_x);
    let total = finite_non_neg(band.total);
    let view_w = if viewport_w.is_finite() && viewport_w > 0.0 {
        viewport_w
    } else {
        finite_non_neg(band.effective_w)
    };
    let max_scroll = finite_non_neg(total - view_w);
    let raw = (viewport_x - content_x).clamp(0.0, max_scroll);
    if rtl { finite_non_neg(max_scroll - raw).min(max_scroll) } else { raw }
}

/// Safe horizontal scroll band for the currently mounted column window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct BandParams {
    pub(super) total: f32,
    pub(super) frozen_w: f32,
    pub(super) frozen_trail_w: f32,
    pub(super) effective_w: f32,
    pub(super) anchor_x: f32,
    pub(super) win_start_x: f32,
    pub(super) win_end_x: f32,
    pub(super) at_start: bool,
    pub(super) at_end: bool,
    pub(super) margin: f32,
}

impl BandParams {
    pub(super) fn contains(self, scroll_x: f32) -> bool {
        if !scroll_x.is_finite() || (scroll_x - self.anchor_x).abs() < 1.0 {
            return true;
        }
        let visible_right = (self.effective_w - self.frozen_trail_w).max(self.frozen_w);
        let left_ok = self.at_start || self.win_start_x <= scroll_x + self.frozen_w - self.margin + 0.5;
        let right_ok = self.at_end || self.win_end_x >= scroll_x + visible_right + self.margin - 0.5;
        left_ok && right_ok
    }
}

/// Sticky edge pinning applied to a frozen leading or trailing column.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum FrozenPin {
    Leading { inset: f32, divider: bool },
    Trailing { inset: f32, divider: bool },
}

/// One emitted child of a table header row or body row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ColumnItem {
    /// Fixed-width empty spacer preserving exact total scroll width and column x-positions.
    Spacer { spacer_index: usize, width: f32 },
    /// Visible column `index` (`0..cols.len()`).
    Col {
        index: usize,
        /// When `Some(pin)`, this column is frozen to the leading or trailing viewport edge.
        frozen: Option<FrozenPin>,
        /// True when this column is mounted even without focus pinning (frozen or inside the base
        /// horizontal window), so focusing or blurring it needs no column-window rebuild.
        in_base_window: bool,
    },
}

/// Resolved column mounting plan for a single build of [`Table`](super::Table).
#[derive(Clone, Debug)]
pub(super) struct ColumnPlan {
    pub(super) items: Vec<ColumnItem>,
    pub(super) total_width: f32,
    pub(super) frozen_active: bool,
    pub(super) windowing_active: bool,
    pub(super) band: Option<BandParams>,
}

/// Resolved non-flex width of a column when a wide table overflows its viewport.
pub(super) fn resolved_min_width(c: &TableColumn, w: Width) -> f32 {
    let min = finite_non_neg(c.min);
    let max = if c.max.is_finite() { c.max.max(min) } else { f32::INFINITY };
    match w {
        Width::Fixed(fw) if fw.is_finite() => fw.clamp(min, max),
        Width::Fixed(_) | Width::Flex(_) => min,
    }
}

/// Alpha-composites `top` over opaque `base` so frozen cells never bleed scrolled cells through.
pub(super) fn opaque_over(base: Color, top: Color) -> Color {
    let a = top.a.clamp(0.0, 1.0);
    Color {
        r: base.r + (top.r - base.r) * a,
        g: base.g + (top.g - base.g) * a,
        b: base.b + (top.b - base.b) * a,
        a: 1.0,
    }
}

const SPACER_KEY_PREFIX: &[u8] = b"__rune_sp_";
const SPACER_KEYS: [&str; 16] = [
    "__rune_sp_0",
    "__rune_sp_1",
    "__rune_sp_2",
    "__rune_sp_3",
    "__rune_sp_4",
    "__rune_sp_5",
    "__rune_sp_6",
    "__rune_sp_7",
    "__rune_sp_8",
    "__rune_sp_9",
    "__rune_sp_10",
    "__rune_sp_11",
    "__rune_sp_12",
    "__rune_sp_13",
    "__rune_sp_14",
    "__rune_sp_15",
];

fn format_spacer_key(mut index: usize, buf: &mut [u8; 32]) -> &str {
    let mut pos = buf.len();
    loop {
        pos -= 1;
        buf[pos] = b'0' + (index % 10) as u8;
        index /= 10;
        if index == 0 {
            break;
        }
    }
    pos -= SPACER_KEY_PREFIX.len();
    buf[pos..pos + SPACER_KEY_PREFIX.len()].copy_from_slice(SPACER_KEY_PREFIX);
    core::str::from_utf8(&buf[pos..]).expect("ASCII spacer key")
}

/// Fixed-width invisible spacer standing in for unmounted columns.
pub(super) fn spacer_el(spacer_index: usize, width: f32) -> El {
    let mut buf = [0u8; 32];
    let key = if let Some(&k) = SPACER_KEYS.get(spacer_index) {
        k
    } else {
        format_spacer_key(spacer_index, &mut buf)
    };
    el().key(key).w(width).min_w(width).h(0.0).a11y_hidden()
}

/// 1 pt inward divider faded in while the innermost frozen column is stuck (`1.0` for leading,
/// `-1.0` for trailing; mirrors automatically under `Direction::Rtl`).
pub(super) fn frozen_divider(rule: Color, x: f32) -> Shadow {
    Shadow { x, y: 0.0, blur: 0.0, spread: 0.0, color: rule, inset: false }
}

/// Pins a frozen header or body cell to its leading or trailing edge with an opaque fill and
/// optional stuck divider shadow.
pub(super) fn apply_frozen(el: El, pin: FrozenPin, fill: Color, rule: Color) -> El {
    let (el, divider, shadow_x) = match pin {
        FrozenPin::Leading { inset, divider } => (el.sticky_left(inset), divider, 1.0),
        FrozenPin::Trailing { inset, divider } => (el.sticky_right(inset), divider, -1.0),
    };
    let el = el.fill(fill);
    if divider {
        el.stuck_shadow(frozen_divider(rule, shadow_x))
    } else {
        el
    }
}

/// Visible indices of non-frozen columns that must remain mounted (resizing, reordering, or focused).
pub(super) fn pinned_indices(
    state: &TableState,
    columns: &[TableColumn],
    resize_mode: ColumnResizeMode,
) -> SmallVec<usize, 6> {
    let mut out = SmallVec::new();
    let mut push = |idx: usize| {
        if !out.contains(&idx) {
            out.push(idx);
        }
    };
    for id in state
        .resizing_pair()
        .into_iter()
        .chain([state.held_column_id(), state.columns.focused_column()])
        .flatten()
    {
        if let Some(idx) = columns.iter().position(|c| c.id == id) {
            push(idx);
        }
    }
    if let Some(id) = state.focused_divider()
        && let Some(idx) = columns.iter().position(|c| c.id == id && c.resizable)
    {
        push(idx);
        if resize_mode == ColumnResizeMode::Pair
            && columns.get(idx + 1).is_some_and(|n| n.resizable)
        {
            push(idx + 1);
        }
    }
    out
}

impl ColumnPlan {
    /// Standalone header plan (no `scroll_xy` viewport): mounts every visible column in order.
    pub(super) fn all(columns: &[TableColumn]) -> ColumnPlan {
        let items = (0..columns.len())
            .map(|index| ColumnItem::Col {
                index,
                frozen: None,
                in_base_window: true,
            })
            .collect();
        ColumnPlan {
            items,
            total_width: 0.0,
            frozen_active: false,
            windowing_active: false,
            band: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn compute(
        columns: &[TableColumn],
        sizes: &[Width],
        scroll_wide: bool,
        virtual_columns: bool,
        (frozen_leading, frozen_trailing): (usize, usize),
        view_w: f32,
        anchor_x: f32,
        pinned: &[usize],
    ) -> ColumnPlan {
        let n = columns.len();
        if !scroll_wide || n == 0 {
            return ColumnPlan::all(columns);
        }

        let mut xs = Vec::with_capacity(n + 1);
        xs.push(0.0f32);
        for (c, &w) in columns.iter().zip(sizes) {
            let cw = resolved_min_width(c, w);
            let next = xs.last().copied().unwrap_or(0.0) + cw;
            xs.push(if next.is_finite() { next } else { f32::MAX });
        }
        let total = xs[n];
        let effective_w = if view_w.is_finite() && view_w > 0.0 { view_w } else { INITIAL_VIEW_W };
        let overflowing = total > effective_w + 0.5;
        let lead = frozen_leading.min(n);
        let trail = frozen_trailing.min(n - lead);
        let trail_start = n - trail;
        let frozen_active = overflowing && (lead > 0 || trail > 0);
        let windowing_active = overflowing && virtual_columns && lead < trail_start;

        if !windowing_active {
            let items = (0..n)
                .map(|index| {
                    let frozen = if !frozen_active {
                        None
                    } else if index < lead {
                        Some(FrozenPin::Leading { inset: xs[index], divider: index + 1 == lead })
                    } else if index >= trail_start {
                        Some(FrozenPin::Trailing {
                            inset: (total - xs[index + 1]).max(0.0),
                            divider: index == trail_start,
                        })
                    } else {
                        None
                    };
                    ColumnItem::Col { index, frozen, in_base_window: true }
                })
                .collect();
            return ColumnPlan {
                items,
                total_width: total,
                frozen_active,
                windowing_active: false,
                band: None,
            };
        }

        let overscan = finite_non_neg(effective_w * OVERSCAN_RATIO).max(MIN_OVERSCAN);
        let edge = overscan * EDGE_RATIO;
        let margin = (overscan - edge).max(0.0);
        let max_scroll = finite_non_neg(total - effective_w);
        let clamped_anchor = finite_non_neg(anchor_x).min(max_scroll);
        let frozen_w = xs[lead];
        let mid_end_x = xs[trail_start];
        let frozen_trail_w = (total - mid_end_x).max(0.0);
        let visible_right = (effective_w - frozen_trail_w).max(frozen_w);
        let win_left = (clamped_anchor + frozen_w - overscan).clamp(frozen_w, mid_end_x);
        let win_right = (clamped_anchor + visible_right + overscan).min(mid_end_x).max(win_left);

        // First non-frozen middle column whose right edge exceeds win_left.
        let win_start = (lead + xs[lead + 1..=trail_start].partition_point(|&right| right <= win_left)).min(trail_start);
        // First non-frozen middle column whose left edge is at or past win_right.
        let win_end = (lead + xs[lead..trail_start].partition_point(|&left| left < win_right)).clamp(win_start, trail_start);

        // Merge pinned non-frozen columns (resizing, reordering, focused/caret-browsing) with the
        // contiguous window `win_start..win_end` in strictly increasing column order.
        let mut extra: SmallVec<usize, 6> = pinned
            .iter()
            .copied()
            .filter(|&idx| idx >= lead && idx < trail_start && !(win_start..win_end).contains(&idx))
            .collect();
        rune_core::sort::sort_usize(&mut extra);
        let mut prev = None;
        extra.retain(|&idx| prev.replace(idx) != Some(idx));

        let mut items = Vec::with_capacity(lead + trail + (win_end - win_start) + extra.len() + 4);
        for (index, &left) in xs[..lead].iter().enumerate() {
            items.push(ColumnItem::Col {
                index,
                frozen: Some(FrozenPin::Leading { inset: left, divider: index + 1 == lead }),
                in_base_window: true,
            });
        }

        let split = extra.partition_point(|&e| e < win_start);
        let (before, after) = extra.split_at(split);
        let mounted = before
            .iter()
            .copied()
            .map(|e| (e, false))
            .chain((win_start..win_end).map(|idx| (idx, true)))
            .chain(after.iter().copied().map(|e| (e, false)));

        let mut cur_x = frozen_w;
        let mut spacer_n = 0usize;
        for (index, in_base_window) in mounted {
            let gap = xs[index] - cur_x;
            if gap.is_finite() && gap > 0.01 {
                items.push(ColumnItem::Spacer { spacer_index: spacer_n, width: gap });
                spacer_n += 1;
            }
            items.push(ColumnItem::Col { index, frozen: None, in_base_window });
            cur_x = xs[index + 1];
        }
        let tail = mid_end_x - cur_x;
        if tail.is_finite() && tail > 0.01 {
            items.push(ColumnItem::Spacer { spacer_index: spacer_n, width: tail });
        }

        for index in trail_start..n {
            items.push(ColumnItem::Col {
                index,
                frozen: Some(FrozenPin::Trailing {
                    inset: (total - xs[index + 1]).max(0.0),
                    divider: index == trail_start,
                }),
                in_base_window: true,
            });
        }

        let band = BandParams {
            total,
            frozen_w,
            frozen_trail_w,
            effective_w,
            anchor_x: clamped_anchor,
            win_start_x: xs[win_start],
            win_end_x: xs[win_end],
            at_start: win_start == lead,
            at_end: win_end == trail_start,
            margin,
        };

        ColumnPlan {
            items,
            total_width: total,
            frozen_active,
            windowing_active: true,
            band: Some(band),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed_cols(n: usize, w: f32) -> (Vec<TableColumn>, Vec<Width>) {
        let cols: Vec<_> = (0..n)
            .map(|i| TableColumn::new(format!("c{i}"), format!("C{i}")).width(w))
            .collect();
        let sizes = vec![Width::Fixed(w); n];
        (cols, sizes)
    }

    fn plan_width(plan: &ColumnPlan, widths: &[f32]) -> f32 {
        plan.items
            .iter()
            .map(|it| match it {
                ColumnItem::Spacer { width, .. } => *width,
                ColumnItem::Col { index, .. } => widths[*index],
            })
            .sum()
    }

    #[test]
    fn wide_table_mounts_bounded_window_and_preserves_exact_total_width() {
        let (cols, sizes) = fixed_cols(200, 100.0);
        let widths = vec![100.0; 200];
        let plan = ColumnPlan::compute(&cols, &sizes, true, true, (2, 0), 1000.0, 5000.0, &[]);
        assert!(plan.windowing_active && plan.frozen_active);
        assert_eq!(plan.total_width, 20_000.0);
        assert!((plan_width(&plan, &widths) - 20_000.0).abs() < 0.01);

        let mounted_cols: Vec<usize> = plan
            .items
            .iter()
            .filter_map(|it| match it {
                ColumnItem::Col { index, .. } => Some(*index),
                ColumnItem::Spacer { .. } => None,
            })
            .collect();
        assert!(mounted_cols.len() <= 25, "mounted only window + frozen: {}", mounted_cols.len());
        assert_eq!(&mounted_cols[..2], &[0, 1]);
        assert!(mounted_cols.contains(&55));
        assert!(!mounted_cols.contains(&10));
        assert!(!mounted_cols.contains(&190));

        let band = plan.band.expect("windowing produces a band");
        assert!(band.contains(5000.0));
        assert!(band.contains(5100.0));
        assert!(band.contains(4900.0));
        assert!(!band.contains(5400.0));
        assert!(!band.contains(4600.0));
    }

    #[test]
    fn pinned_out_of_window_column_stays_mounted_at_exact_offset() {
        let (cols, sizes) = fixed_cols(200, 100.0);
        let widths = vec![100.0; 200];
        let plan = ColumnPlan::compute(&cols, &sizes, true, true, (1, 0), 1000.0, 5000.0, &[5, 180]);
        assert!((plan_width(&plan, &widths) - 20_000.0).abs() < 0.01);

        let mut x = 0.0f32;
        let mut seen = Vec::new();
        for item in &plan.items {
            match item {
                ColumnItem::Spacer { width, .. } => x += *width,
                ColumnItem::Col { index, .. } => {
                    assert!((x - (*index as f32) * 100.0).abs() < 0.01, "col {index} landed at {x}");
                    seen.push(*index);
                    x += widths[*index];
                }
            }
        }
        assert!(seen.contains(&0), "frozen col 0");
        assert!(seen.contains(&5), "left pinned col 5");
        assert!(seen.contains(&55), "visible col 55");
        assert!(seen.contains(&180), "right pinned col 180");
    }

    #[test]
    fn fitting_empty_and_all_frozen_tables_do_not_window() {
        let (cols, sizes) = fixed_cols(3, 100.0);
        let fits = ColumnPlan::compute(&cols, &sizes, true, true, (1, 1), 800.0, 0.0, &[]);
        assert!(!fits.windowing_active && !fits.frozen_active);
        assert_eq!(fits.items.len(), 3);

        let all_frozen = ColumnPlan::compute(&cols, &sizes, true, true, (10, 0), 200.0, 0.0, &[]);
        assert!(!all_frozen.windowing_active && all_frozen.frozen_active);
        assert_eq!(all_frozen.items.len(), 3);

        let clamped_pair = ColumnPlan::compute(&cols, &sizes, true, true, (2, 5), 200.0, 0.0, &[]);
        assert!(!clamped_pair.windowing_active && clamped_pair.frozen_active);
        assert_eq!(
            clamped_pair.items,
            vec![
                ColumnItem::Col { index: 0, frozen: Some(FrozenPin::Leading { inset: 0.0, divider: false }), in_base_window: true },
                ColumnItem::Col { index: 1, frozen: Some(FrozenPin::Leading { inset: 100.0, divider: true }), in_base_window: true },
                ColumnItem::Col { index: 2, frozen: Some(FrozenPin::Trailing { inset: 0.0, divider: true }), in_base_window: true },
            ],
        );

        let all_trailing = ColumnPlan::compute(&cols, &sizes, true, true, (0, 10), 200.0, 0.0, &[]);
        assert!(!all_trailing.windowing_active && all_trailing.frozen_active);
        assert_eq!(
            all_trailing.items,
            vec![
                ColumnItem::Col { index: 0, frozen: Some(FrozenPin::Trailing { inset: 200.0, divider: true }), in_base_window: true },
                ColumnItem::Col { index: 1, frozen: Some(FrozenPin::Trailing { inset: 100.0, divider: false }), in_base_window: true },
                ColumnItem::Col { index: 2, frozen: Some(FrozenPin::Trailing { inset: 0.0, divider: false }), in_base_window: true },
            ],
        );

        let empty = ColumnPlan::compute(&[], &[], true, true, (2, 2), 500.0, 0.0, &[]);
        assert!(!empty.windowing_active && empty.items.is_empty());
    }

    #[test]
    fn trailing_frozen_columns_partition_insets_dividers_and_narrow_hysteresis() {
        let (cols, sizes) = fixed_cols(200, 100.0);
        let widths = vec![100.0; 200];
        let plan = ColumnPlan::compute(&cols, &sizes, true, true, (2, 2), 1000.0, 5000.0, &[5, 198, 199]);
        assert!(plan.windowing_active && plan.frozen_active);
        assert_eq!(plan.total_width, 20_000.0);
        assert!((plan_width(&plan, &widths) - 20_000.0).abs() < 0.01);

        let mut x = 0.0f32;
        let mut seen = Vec::new();
        for item in &plan.items {
            match item {
                ColumnItem::Spacer { width, .. } => x += *width,
                ColumnItem::Col { index, .. } => {
                    assert!((x - (*index as f32) * 100.0).abs() < 0.01, "col {index} landed at {x}");
                    seen.push(*index);
                    x += widths[*index];
                }
            }
        }
        assert_eq!(&seen[..2], &[0, 1]);
        assert_eq!(&seen[seen.len() - 2..], &[198, 199]);
        assert!(seen.contains(&5) && seen.contains(&55));
        assert!(!seen.contains(&10) && !seen.contains(&190));

        assert_eq!(
            plan.items[0],
            ColumnItem::Col { index: 0, frozen: Some(FrozenPin::Leading { inset: 0.0, divider: false }), in_base_window: true },
        );
        assert_eq!(
            plan.items[1],
            ColumnItem::Col { index: 1, frozen: Some(FrozenPin::Leading { inset: 100.0, divider: true }), in_base_window: true },
        );
        assert_eq!(
            plan.items[plan.items.len() - 2],
            ColumnItem::Col { index: 198, frozen: Some(FrozenPin::Trailing { inset: 100.0, divider: true }), in_base_window: true },
        );
        assert_eq!(
            plan.items[plan.items.len() - 1],
            ColumnItem::Col { index: 199, frozen: Some(FrozenPin::Trailing { inset: 0.0, divider: false }), in_base_window: true },
        );

        let band = plan.band.expect("windowed trailing plan has band");
        assert_eq!((band.frozen_w, band.frozen_trail_w), (200.0, 200.0));
        assert!(!band.at_start && !band.at_end);
        assert!(band.contains(5000.0) && band.contains(5100.0) && band.contains(4900.0));
        assert!(!band.contains(5400.0) && !band.contains(4600.0));

        // Non-uniform widths compute exact cumulative trailing insets from the right edge.
        let var_w = [80.0, 100.0, 100.0, 100.0, 90.0, 60.0];
        let var_cols: Vec<_> = var_w.iter().enumerate()
            .map(|(i, &w)| TableColumn::new(format!("v{i}"), format!("V{i}")).width(w))
            .collect();
        let var_sizes: Vec<_> = var_w.iter().map(|&w| Width::Fixed(w)).collect();
        let var_plan = ColumnPlan::compute(&var_cols, &var_sizes, true, false, (1, 2), 320.0, 0.0, &[]);
        assert!(var_plan.frozen_active && !var_plan.windowing_active);
        assert_eq!(
            var_plan.items[4],
            ColumnItem::Col { index: 4, frozen: Some(FrozenPin::Trailing { inset: 60.0, divider: true }), in_base_window: true },
        );
        assert_eq!(
            var_plan.items[5],
            ColumnItem::Col { index: 5, frozen: Some(FrozenPin::Trailing { inset: 0.0, divider: false }), in_base_window: true },
        );

        // Narrow viewport where frozen_w + frozen_trail_w > effective_w preserves +-90 pt hysteresis.
        let narrow = ColumnPlan::compute(&cols, &sizes, true, true, (2, 2), 260.0, 5000.0, &[]);
        assert!((plan_width(&narrow, &widths) - 20_000.0).abs() < 0.01);
        let narrow_band = narrow.band.expect("narrow viewport still produces band");
        assert!(narrow_band.contains(5000.0));
        assert!(narrow_band.contains(5090.0), "narrow viewport keeps +90 pt hysteresis");
        assert!(narrow_band.contains(4910.0), "narrow viewport keeps -90 pt hysteresis");
        assert!(!narrow_band.contains(5300.0));
        assert!(!narrow_band.contains(4700.0));
    }

    #[test]
    fn rtl_logical_scroll_x_normalizes_start_mid_and_max_for_band_and_compute() {
        let (cols, sizes) = fixed_cols(40, 100.0);
        let plan = ColumnPlan::compute(&cols, &sizes, true, true, (1, 2), 600.0, 0.0, &[]);
        let band = plan.band.expect("windowed plan has band");
        // Total 4000 pt, viewport 600 pt at viewport_x = 24 pt -> max_scroll = 3400 pt.
        // RTL start: content_x = 24 - 3400 = -3376 -> logical 0.0 (stays in start band).
        assert_eq!(logical_scroll_x(24.0, 600.0, -3376.0, band, true), 0.0);
        assert!(band.contains(logical_scroll_x(24.0, 600.0, -3376.0, band, true)));
        // RTL intermediate (+1500 right): content_x = -1876 -> logical 1500.0.
        assert_eq!(logical_scroll_x(24.0, 600.0, -1876.0, band, true), 1500.0);
        assert!(!band.contains(logical_scroll_x(24.0, 600.0, -1876.0, band, true)));
        // RTL max (+3400 right): content_x = 24 -> logical 3400.0.
        assert_eq!(logical_scroll_x(24.0, 600.0, 24.0, band, true), 3400.0);
        // Frame-0 stale INITIAL_VIEW_W band still normalizes using actual viewport_w = 600.
        let frame0_band = ColumnPlan::compute(&cols, &sizes, true, true, (1, 2), 0.0, 0.0, &[])
            .band
            .expect("frame0 band");
        assert_eq!(logical_scroll_x(0.0, 600.0, -3400.0, frame0_band, true), 0.0);
        assert_eq!(logical_scroll_x(0.0, 600.0, -1900.0, frame0_band, true), 1500.0);
        // LTR remains identical to raw physical left-edge distance.
        assert_eq!(logical_scroll_x(24.0, 600.0, 24.0, band, false), 0.0);
        assert_eq!(logical_scroll_x(24.0, 600.0, -1476.0, band, false), 1500.0);
        assert_eq!(logical_scroll_x(24.0, 600.0, -3376.0, band, false), 3400.0);
    }

    #[test]
    fn non_finite_column_widths_and_scroll_coords_keep_virtual_column_plan_finite_and_settled() {
        let col = TableColumn::new("c", "C")
            .width(120.0)
            .width(f32::NAN)
            .width(f32::INFINITY)
            .width(f32::NEG_INFINITY)
            .min(60.0)
            .min(f32::NAN)
            .min(f32::INFINITY)
            .max(240.0)
            .max(f32::NAN)
            .max(f32::NEG_INFINITY);
        assert_eq!(col.fixed_width(), Some(120.0));
        assert_eq!(col.min_width(), 60.0);
        assert_eq!(col.max_width(), 240.0);
        assert_eq!(col.clone().max(f32::INFINITY).max_width(), f32::INFINITY);
        assert_eq!(TableColumn::new("f", "F").flex(2.0).flex(f32::NAN).flex(f32::INFINITY).flex_weight(), Some(2.0));
        let clamped = TableColumn::new("n", "N").width(-10.0).min(-5.0).max(-1.0);
        assert_eq!((clamped.fixed_width(), clamped.min_width(), clamped.max_width()), (Some(0.0), 0.0, 0.0));

        let mut st = TableState::new();
        st.set_column_width("c", 150.0);
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            st.set_column_width("c", bad);
        }
        assert_eq!(st.column_width("c"), Some(150.0));
        st.set_column_width("c", -20.0);
        assert_eq!(st.column_width("c"), Some(0.0));

        st.columns.set_viewport_bounds(f32::NAN, f32::INFINITY);
        assert_eq!((st.columns.viewport_x, st.columns.viewport_w), (0.0, 0.0));
        st.columns.set_viewport_bounds(f32::NEG_INFINITY, f32::NAN);
        assert_eq!((st.columns.viewport_x, st.columns.viewport_w), (0.0, 0.0));

        let (cols, mut sizes) = fixed_cols(60, 100.0);
        sizes[0] = Width::Fixed(f32::NAN);
        sizes[1] = Width::Fixed(f32::INFINITY);
        sizes[2] = Width::Fixed(f32::NEG_INFINITY);
        for i in 0..3 {
            assert!(resolved_min_width(&cols[i], sizes[i]).is_finite());
        }

        for view_w in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 600.0] {
            for anchor_x in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1500.0] {
                let plan = ColumnPlan::compute(&cols, &sizes, true, true, (1, 1), view_w, anchor_x, &[]);
                assert!(plan.total_width.is_finite() && plan.total_width >= 0.0);
                for item in &plan.items {
                    if let ColumnItem::Spacer { width, .. } = item {
                        assert!(width.is_finite() && *width >= 0.0, "non-finite spacer width: {width}");
                    }
                }
                let band = plan.band.expect("wide virtualized plan produces a band");
                assert!(band.anchor_x.is_finite() && band.total.is_finite() && band.effective_w.is_finite());
                assert!(band.contains(band.anchor_x), "plan band must contain its own anchor so it settles");
                assert!(band.contains(f32::NAN));
                for rtl in [false, true] {
                    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                        let sx = logical_scroll_x(bad, bad, bad, band, rtl);
                        assert!(sx.is_finite() && sx >= 0.0, "non-finite scroll_x: {sx}");
                    }
                    let bad_band = BandParams { total: f32::NAN, effective_w: f32::INFINITY, ..band };
                    assert_eq!(logical_scroll_x(10.0, 600.0, -50.0, bad_band, rtl), 0.0);
                }
            }
        }

        // Prefix-sum overflow stays finite across huge widths.
        let huge_cols = [TableColumn::new("a", "A").width(f32::MAX), TableColumn::new("b", "B").width(f32::MAX)];
        let huge_sizes = [Width::Fixed(f32::MAX), Width::Fixed(f32::MAX)];
        let huge_plan = ColumnPlan::compute(&huge_cols, &huge_sizes, true, true, (0, 0), 600.0, 100.0, &[]);
        assert!(huge_plan.total_width.is_finite());

        // pinned_indices resolves the held column by id rather than its stale press index.
        st.reorder.press(super::super::order::ColumnLift::Pressed { id: "c10".into(), index: 10 }, None);
        assert_eq!(pinned_indices(&st, &cols[2..], ColumnResizeMode::Pair), [8]);
        assert!(pinned_indices(&st, &cols[..5], ColumnResizeMode::Pair).is_empty());
    }

    #[test]
    fn spacer_keys_and_spilled_duplicate_pins_preserve_order_and_indices() {
        for (i, &key) in SPACER_KEYS.iter().enumerate() {
            assert_eq!(key, format!("__rune_sp_{i}"));
            drop(spacer_el(i, 10.0));
        }
        let mut buf = [0u8; 32];
        for idx in [0, 15, 16, 42, 999, usize::MAX] {
            assert_eq!(format_spacer_key(idx, &mut buf), format!("__rune_sp_{idx}"));
        }
        drop(spacer_el(16, 10.0));
        drop(spacer_el(usize::MAX, 10.0));

        let (cols, sizes) = fixed_cols(200, 100.0);
        let pins = [190, 5, 10, 5, 15, 190, 20, 170, 180, 185, 55];
        let plan = ColumnPlan::compute(&cols, &sizes, true, true, (1, 1), 1000.0, 5000.0, &pins);
        let mut expected_spacer = 0usize;
        let mut prev_col = None;
        for &item in &plan.items {
            match item {
                ColumnItem::Spacer { spacer_index, .. } => {
                    assert_eq!(spacer_index, expected_spacer);
                    expected_spacer += 1;
                }
                ColumnItem::Col { index, .. } => {
                    assert!(prev_col.is_none_or(|p| p < index));
                    prev_col = Some(index);
                }
            }
        }
        assert_eq!(expected_spacer, 10);
    }
}
