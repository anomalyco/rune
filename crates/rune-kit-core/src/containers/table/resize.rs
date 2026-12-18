//! Header-divider column resize drag math, active drag queries, and commit reporting for
//! [`TableState`].

use std::collections::HashMap;

use rune::{Drag, Phase};
use rune_headless::table::{self as htable, ColumnResizeDrag};

use super::{TableColumn, TableState};

/// How dragging a resizable column header divider distributes width changes in [`super::Table`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ColumnResizeMode {
    /// Default: an interior divider trades width between this column and its resizable right
    /// neighbour so their combined width stays invariant, resizing this column alone only when
    /// trailing or beside a non-resizable column.
    #[default]
    Pair,
    /// Every divider resizes only its own column (clamped to `[min, max]`). Only the dragged
    /// column receives an explicit width override in [`TableState`], `on_column_resize_end`
    /// reports only that column, and double-clicking without a fit handler resets only that
    /// column. Fixed columns (and overflowing `scroll_wide` tables) shift unchanged and adjust the
    /// scrollable content width; un-overridden flex columns inside a non-overflowing viewport
    /// continue sharing remaining free width until their `min` widths overflow.
    Single,
}

/// Active header-divider resize drag payload held inside a [`Grip`](crate::grip::Grip).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ResizeDrag {
    left: ColumnResizeDrag,
    right: Option<ColumnResizeDrag>,
    moved: bool,
}

/// Final committed `(column_id, width)` pairs produced when a header-divider resize drag finishes
/// without cancellation and at least one column's explicit width override changed.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct ResizeEnd {
    pub(super) left: Option<(String, f32)>,
    pub(super) right: Option<(String, f32)>,
}

fn drag_matches_columns(
    drag: &ResizeDrag,
    left: &TableColumn,
    right: Option<&TableColumn>,
) -> bool {
    if drag.left.id != left.id || !left.resizable {
        return false;
    }
    match (&drag.right, right) {
        (Some(r_drag), Some(r_col)) => r_drag.id == r_col.id && r_col.resizable,
        (None, None) => true,
        (Some(_), None) | (None, Some(_)) => false,
    }
}

fn pair_resize_delta(
    left_from: f32,
    left_min: f32,
    left_max: f32,
    right_from: f32,
    right_min: f32,
    right_max: f32,
    dx: f32,
) -> f32 {
    let left_from = if left_from.is_finite() { left_from } else { left_min };
    let right_from = if right_from.is_finite() { right_from } else { right_min };
    let l_max = left_max.max(left_min);
    let r_max = right_max.max(right_min);
    let min_delta = (left_min - left_from).max(right_from - r_max);
    let max_delta = (l_max - left_from).min(right_from - right_min);
    let dx = if dx.is_finite() { dx } else { 0.0 };
    if min_delta <= max_delta { dx.clamp(min_delta, max_delta) } else { 0.0 }
}

/// Computes the paired `(left, right)` widths for a divider dragged `dx` points horizontally,
/// clamping the shared delta simultaneously to both columns' `[min, max]` bounds so their combined
/// width stays invariant whenever feasible.
pub(super) fn clamp_pair_resize(
    left_from: f32,
    left_min: f32,
    left_max: f32,
    right_from: f32,
    right_min: f32,
    right_max: f32,
    dx: f32,
) -> (f32, f32) {
    let left_from = if left_from.is_finite() { left_from } else { left_min };
    let right_from = if right_from.is_finite() { right_from } else { right_min };
    let l_max = left_max.max(left_min);
    let r_max = right_max.max(right_min);
    let delta = pair_resize_delta(left_from, left_min, left_max, right_from, right_min, right_max, dx);
    (
        htable::clamp_column_width(left_from + delta, left_min, l_max),
        htable::clamp_column_width(right_from - delta, right_min, r_max),
    )
}

fn set_width_in_place(widths: &mut HashMap<String, f32>, id: &str, w: f32) {
    if let Some(slot) = widths.get_mut(id) {
        *slot = w;
    } else {
        widths.insert(id.to_owned(), w);
    }
}

fn restore_width_in_place(widths: &mut HashMap<String, f32>, id: &str, restore: Option<f32>) {
    match restore {
        Some(w) => set_width_in_place(widths, id, w),
        None => {
            widths.remove(id);
        }
    }
}

fn apply_resize_step(
    widths: &mut HashMap<String, f32>,
    drag: &ResizeDrag,
    left: &TableColumn,
    right: Option<&TableColumn>,
    dx: f32,
) {
    match (&drag.right, right) {
        (Some(r_drag), Some(r_col)) if r_drag.id == r_col.id => {
            let delta = pair_resize_delta(
                drag.left.from,
                left.min,
                left.max,
                r_drag.from,
                r_col.min,
                r_col.max,
                dx,
            );
            if delta == 0.0 {
                restore_width_in_place(widths, &drag.left.id, drag.left.restore);
                restore_width_in_place(widths, &r_drag.id, r_drag.restore);
                return;
            }
            let (lw, rw) = clamp_pair_resize(
                drag.left.from,
                left.min,
                left.max,
                r_drag.from,
                r_col.min,
                r_col.max,
                delta,
            );
            if lw == drag.left.from && rw == r_drag.from {
                restore_width_in_place(widths, &drag.left.id, drag.left.restore);
                restore_width_in_place(widths, &r_drag.id, r_drag.restore);
                return;
            }
            set_width_in_place(widths, &drag.left.id, lw);
            set_width_in_place(widths, &r_drag.id, rw);
        }
        _ => {
            let dx = if dx.is_finite() { dx } else { 0.0 };
            let lw = htable::clamp_column_width(drag.left.from + dx, left.min, left.max);
            if lw == drag.left.from {
                restore_width_in_place(widths, &drag.left.id, drag.left.restore);
            } else {
                set_width_in_place(widths, &drag.left.id, lw);
            }
        }
    }
}

impl TableState {
    /// Whether a header divider is currently held for a column resize drag.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::TableState;
    /// assert!(!TableState::new().is_resizing());
    /// ```
    pub fn is_resizing(&self) -> bool {
        self.resize.is_held()
    }

    /// The column(s) currently participating in an active header-divider resize drag:
    /// `Some((left, right))`, where `right` is `Some` for an interior divider between two
    /// resizable columns in [`ColumnResizeMode::Pair`] and `None` for [`ColumnResizeMode::Single`],
    /// a trailing column, or one beside a non-resizable column.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::TableState;
    /// assert_eq!(TableState::new().resizing_columns(), None);
    /// ```
    pub fn resizing_columns(&self) -> Option<(&str, Option<&str>)> {
        self.resize
            .get()
            .map(|d| (d.left.id.as_str(), d.right.as_ref().map(|r| r.id.as_str())))
    }

    pub(super) fn resizing_pair(&self) -> [Option<&str>; 2] {
        match self.resize.get() {
            Some(d) => [Some(d.left.id.as_str()), d.right.as_ref().map(|r| r.id.as_str())],
            None => [None, None],
        }
    }

    fn resize_start_width(&self, c: &TableColumn) -> f32 {
        self.column_width(&c.id)
            .map(|w| c.clamp(w))
            .or_else(|| self.laid_out.get(&c.id).copied())
            .or_else(|| c.fixed_width().map(|w| c.clamp(w)))
            .unwrap_or(c.min)
    }

    fn restore_column_width(&mut self, id: &str, restore: Option<f32>) {
        restore_width_in_place(&mut self.widths, id, restore);
    }

    fn restore_drag(&mut self, drag: &ResizeDrag) {
        self.restore_column_width(&drag.left.id, drag.left.restore);
        if let Some(r) = &drag.right {
            self.restore_column_width(&r.id, r.restore);
        }
    }

    pub(super) fn reset_divider_widths(&mut self, left: &str, right: Option<&str>) {
        self.reset_column_width(left);
        if let Some(right) = right {
            self.reset_column_width(right);
        }
    }

    pub(super) fn resize_drag(
        &mut self,
        left: &TableColumn,
        right: Option<&TableColumn>,
        d: &Drag,
    ) -> ResizeEnd {
        match d.phase {
            Phase::Down => {
                let left_drag = ColumnResizeDrag {
                    id: left.id.clone(),
                    restore: self.column_width(&left.id),
                    from: self.resize_start_width(left),
                };
                let right_drag = right.map(|r| ColumnResizeDrag {
                    id: r.id.clone(),
                    restore: self.column_width(&r.id),
                    from: self.resize_start_width(r),
                });
                self.resize.press(
                    ResizeDrag { left: left_drag, right: right_drag, moved: false },
                    Some(d.window_point()),
                );
                ResizeEnd::default()
            }
            Phase::Move => {
                let Some(drag) = self.resize.moved(d.window_point()) else {
                    return ResizeEnd::default();
                };
                if !drag_matches_columns(drag, left, right) {
                    if let Some(released) = self.resize.release() {
                        self.restore_drag(&released);
                    }
                    return ResizeEnd::default();
                }
                drag.moved = true;
                apply_resize_step(&mut self.widths, drag, left, right, d.dx);
                ResizeEnd::default()
            }
            Phase::Up => {
                let Some(drag) = self.resize.release() else {
                    return ResizeEnd::default();
                };
                if d.cancelled() || !drag_matches_columns(&drag, left, right) {
                    self.restore_drag(&drag);
                    return ResizeEnd::default();
                }
                if drag.moved || (d.dx.is_finite() && d.dx != 0.0) {
                    apply_resize_step(&mut self.widths, &drag, left, right, d.dx);
                }
                let changed = |id: &str, restore: Option<f32>| {
                    let after = self.column_width(id);
                    if after != restore { after } else { None }
                };
                let left_end = changed(&drag.left.id, drag.left.restore);
                let right_end = drag.right.as_ref().and_then(|r| changed(&r.id, r.restore));
                ResizeEnd {
                    left: left_end.map(|w| (drag.left.id, w)),
                    right: drag.right.zip(right_end).map(|(r, w)| (r.id, w)),
                }
            }
        }
    }
}
