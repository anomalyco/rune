//! State owned by the app for a [`Table`](super::Table): sort, resized/hidden/reordered columns,
//! row selection, keyboard cursor, and horizontal column windowing.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use rune::{Drag, KeyEvent, Phase, Tx};
use rune_headless::table::{self as htable, ColumnResizeDrag, SortDir};

use super::{TableColumn, Width, order, window};
use crate::grip::Grip;
use crate::list_nav::{NavAction, NavPolicy, page_size};

/// Names row `i`.
type IdAt<'a> = dyn Fn(usize) -> Cow<'a, str> + 'a;

pub(super) enum KeyOutcome {
    Ignored,
    Handled,
    Moved,
    Open(usize),
}

/// Active header-divider resize drag payload held inside a [`Grip`].
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ResizeDrag {
    left: ColumnResizeDrag,
    right: Option<ColumnResizeDrag>,
    moved: bool,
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
        (Some(r_drag), Some(r_col)) => {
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

/// Computes a uniform scale factor for un-overridden `Width::Flex` columns when one or more
/// sibling flex columns carry explicit width overrides, preserving CSS flexbox's pre-override
/// free-space distribution across both full-fill and partial-fill / max-capped fractional-flex
/// tables. Stored on each column's `layout_flex` so `Table::build`, `Table::header`, and custom
/// rows using `visible_columns` + `TableColumn::size_el` resolve identically.
pub(super) fn normalize_visible_flex_weights(
    columns: &mut [TableColumn],
    widths: &HashMap<String, f32>,
    container_w: f32,
) {
    for col in columns.iter_mut() {
        col.layout_flex = None;
    }
    if widths.is_empty() {
        return;
    }

    let mut remaining_flex = 0.0f32;
    let mut overridden_flex = 0.0f32;
    let mut min_remaining = f32::INFINITY;
    let mut fixed_now = 0.0f32;
    let mut any_overridden_capped = false;

    for col in columns.iter() {
        let ov = widths.get(&col.id).copied();
        match (col.width, ov) {
            (Width::Flex(g), None) if g.is_finite() && g > 0.0 => {
                remaining_flex += g;
                min_remaining = min_remaining.min(g);
            }
            (Width::Flex(g), Some(w)) if g.is_finite() && g > 0.0 => {
                overridden_flex += g;
                fixed_now += col.clamp(w);
                if col.max.is_finite() {
                    any_overridden_capped = true;
                }
            }
            (Width::Flex(_), None) => {
                fixed_now += col.min;
            }
            (Width::Flex(_), Some(w)) | (Width::Fixed(_), Some(w)) => {
                fixed_now += col.clamp(w);
            }
            (Width::Fixed(w), None) => {
                fixed_now += col.clamp(w);
            }
        }
    }

    if overridden_flex <= 0.0 || remaining_flex <= 0.0 {
        return;
    }

    let declared_flex = remaining_flex + overridden_flex;
    let full_fill_scale = || -> Option<f32> {
        if min_remaining >= 1.0 {
            return None;
        }
        let by_min = 1.0 / min_remaining;
        if by_min.is_finite() && (remaining_flex * by_min).is_finite() && by_min <= 1e6 {
            Some(by_min)
        } else if remaining_flex < 1.0 {
            let s = 2.0 / remaining_flex;
            (s.is_finite() && s > 1.0).then_some(s)
        } else {
            None
        }
    };

    let scale = if container_w.is_finite() && container_w > 0.0 {
        let free_now = container_w - fixed_now;
        if free_now <= 0.0 {
            return;
        }
        solve_flex_scale(columns, widths, free_now, full_fill_scale)
    } else if declared_flex >= 1.0 {
        if any_overridden_capped { None } else { full_fill_scale() }
    } else {
        let denom = 1.0 - overridden_flex;
        (denom > 0.0).then_some(1.0 / denom)
    };

    let Some(scale) = scale else { return };
    if !scale.is_finite() || scale <= 1.0 {
        return;
    }

    for col in columns.iter_mut() {
        if widths.contains_key(&col.id) {
            continue;
        }
        if let Width::Flex(g) = col.width
            && g.is_finite()
            && g > 0.0
        {
            let scaled = g * scale;
            if scaled.is_finite() && scaled > 0.0 {
                col.layout_flex = Some(scaled);
            }
        }
    }
}

/// Freezes min/max-violating items per CSS Flexbox §9.7 given each unfrozen item's target width.
/// Returns `true` if at least one item was frozen, or `false` when all unfrozen items fit cleanly.
fn freeze_violating_items(items: &mut [FlexItem], target_of: impl Fn(&FlexItem) -> f32) -> bool {
    const EPS: f32 = 1e-4;
    let mut total_violation = 0.0f32;
    let mut any_violation = false;
    for it in items.iter() {
        if it.frozen.is_some() {
            continue;
        }
        let target = target_of(it);
        let v = target.clamp(it.min, it.max) - target;
        if v.abs() > EPS {
            any_violation = true;
            total_violation += v;
        }
    }
    if !any_violation {
        return false;
    }
    let mut froze_any = false;
    for it in items.iter_mut() {
        if it.frozen.is_some() {
            continue;
        }
        let target = target_of(it);
        let clamped = target.clamp(it.min, it.max);
        let v = clamped - target;
        let freeze = if total_violation > EPS {
            v > EPS
        } else if total_violation < -EPS {
            v < -EPS
        } else {
            v.abs() > EPS
        };
        if freeze {
            it.frozen = Some(clamped);
            froze_any = true;
        }
    }
    froze_any
}

struct FlexItem {
    weight: f32,
    min: f32,
    max: f32,
    overridden: bool,
    frozen: Option<f32>,
}

/// Solves CSS Flexbox §9.7's free-space ratio `F_0 / free_now` for the un-overridden flex columns
/// given the remaining free space `free_now`, freezing any overridden or remaining flex column
/// that would violate its `[min, max]` bounds in the un-overridden layout.
fn solve_flex_scale(
    columns: &[TableColumn],
    widths: &HashMap<String, f32>,
    free_now: f32,
    full_fill_scale: impl Fn() -> Option<f32>,
) -> Option<f32> {
    let mut items: Vec<FlexItem> = columns
        .iter()
        .filter_map(|col| match col.width {
            Width::Flex(g) if g.is_finite() && g > 0.0 => {
                let min = if col.min.is_finite() { col.min.max(0.0) } else { 0.0 };
                let max = if col.max.is_nan() { f32::INFINITY } else { col.max.max(min) };
                Some(FlexItem { weight: g, min, max, overridden: widths.contains_key(&col.id), frozen: None })
            }
            _ => None,
        })
        .collect();

    for _ in 0..=items.len() {
        let mut active_u = 0.0f32;
        let mut active_o = 0.0f32;
        let mut frozen_u_w = 0.0f32;
        let mut frozen_o_w = 0.0f32;
        for it in &items {
            if let Some(w) = it.frozen {
                if it.overridden { frozen_o_w += w; } else { frozen_u_w += w; }
            } else if it.overridden {
                active_o += it.weight;
            } else {
                active_u += it.weight;
            }
        }
        let active_total = active_u + active_o;
        let rem_u = free_now - frozen_u_w;

        if active_total >= 1.0 {
            if active_u <= 0.0 || rem_u <= 0.0 {
                return None;
            }
            let unit = rem_u / active_u;
            if !unit.is_finite() {
                return None;
            }
            if !freeze_violating_items(&mut items, |it| it.weight * unit) {
                return full_fill_scale();
            }
        } else {
            let denom = 1.0 - active_o;
            if denom <= 0.0 {
                return None;
            }
            let f0 = (free_now + frozen_o_w) / denom;
            if !f0.is_finite() {
                return None;
            }
            let u_pool = if active_u > 0.0 { (f0 * active_u).min(rem_u.max(0.0)) } else { 0.0 };
            let froze = freeze_violating_items(&mut items, |it| {
                if it.overridden {
                    it.weight * f0
                } else if active_u > 0.0 {
                    (it.weight / active_u) * u_pool
                } else {
                    0.0
                }
            });
            if !froze {
                let scale = f0 / free_now;
                return (scale.is_finite() && scale > 1.0).then_some(scale.min(1e6));
            }
        }
    }
    None
}

/// What the table adds to the app's rows, kept in the app's state: the sort, resized, hidden
/// and reordered columns, the selection and the keyboard cursor. Rows are named by the ids
/// [`super::Table::new`]'s `row_id` gives, so the selection follows a row through a re-sort.
pub struct TableState {
    pub(super) key: String,
    /// `key`'s viewport child, built once so a scrolling build needn't format it every frame.
    pub(super) viewport_key: String,
    /// `key`'s viewport child when wrapped by [`super::Table::scroll_bar`] (`wrap_scroll_area`).
    pub(super) viewport_bar_key: String,
    pub(super) multi: bool,
    pub(super) sort: Option<(String, SortDir)>,
    pub(super) widths: HashMap<String, f32>,
    pub(super) hidden: HashSet<String>,
    /// Column ids in the order the user dragged them into (empty: declared order).
    pub(super) order: Vec<String>,
    /// A header pressed or dragged sideways to move its column.
    pub(super) reorder: Grip<order::ColumnLift>,
    /// Each column's laid-out width, for starting a drag.
    pub(super) laid_out: HashMap<String, f32>,
    /// The header row's last laid-out width, used to preserve fractional-flex free-space ratios
    /// when a sibling flex column becomes fixed (including max-capped flex columns).
    pub(super) header_width: f32,
    pub(super) resize: Grip<ResizeDrag>,
    pub(super) selected: HashSet<String>,
    pub(super) cursor: Option<String>,
    /// Where the cursor's row was last seen, to find it again without a scan.
    pub(super) cursor_hint: std::cell::Cell<usize>,
    pub(super) anchor: Option<String>,
    /// Where the anchor's row was last seen, to extend selections without a scan.
    pub(super) anchor_hint: std::cell::Cell<usize>,
    pub(super) viewport: f32,
    pub(super) row_height: f32,
    pub(super) columns: window::ColumnWindow,
}

impl Default for TableState {
    fn default() -> Self { Self::new() }
}

impl TableState {
    pub fn new() -> TableState {
        TableState {
            key: "table".into(),
            viewport_key: "table/viewport".into(),
            viewport_bar_key: "table/viewport-scroll-area/viewport".into(),
            multi: false,
            sort: None,
            widths: HashMap::new(),
            hidden: HashSet::new(),
            order: Vec::new(),
            reorder: Grip::Idle,
            laid_out: HashMap::new(),
            header_width: 0.0,
            resize: Grip::Idle,
            selected: HashSet::new(),
            cursor: None,
            cursor_hint: std::cell::Cell::new(0),
            anchor: None,
            anchor_hint: std::cell::Cell::new(0),
            viewport: 0.0,
            row_height: 28.0,
            columns: window::ColumnWindow::default(),
        }
    }
    /// The table's element key (`"table"` by default). Its rows are keyed by id inside it, and
    /// [`Self::reveal`] looks for the row there, so give each table on screen its own.
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = key.into();
        // Rewrites the derived keys in their existing buffers instead of allocating new ones.
        for (dst, suffix) in [(&mut self.viewport_key, "/viewport"), (&mut self.viewport_bar_key, "/viewport-scroll-area/viewport")] {
            dst.clear();
            dst.reserve(self.key.len() + suffix.len());
            dst.push_str(&self.key);
            dst.push_str(suffix);
        }
        self
    }
    /// Several rows can be selected (Shift, Cmd-click, Cmd-A).
    pub fn multi_select(mut self, on: bool) -> Self { self.multi = on; self }

    /// The sort the header shows: a column id and direction.
    pub fn sort(&self) -> Option<(&str, SortDir)> { self.sort.as_ref().map(|(c, d)| (c.as_str(), *d)) }
    pub fn set_sort(&mut self, column: impl Into<String>, dir: SortDir) { self.sort = Some((column.into(), dir)); }
    pub fn clear_sort(&mut self) { self.sort = None; }
    /// What a click on `column`'s header sorts by: the other way if it's the sort column,
    /// otherwise ascending.
    pub fn next_sort(&self, column: &str) -> SortDir { htable::next_sort(self.sort(), column) }

    /// The width the user gave `column` by dragging, if any.
    pub fn column_width(&self, column: &str) -> Option<f32> { self.widths.get(column).copied() }
    /// Sets `column`'s width as a drag does (the table clamps it to the column's bounds).
    pub fn set_column_width(&mut self, column: impl Into<String>, w: f32) { self.widths.insert(column.into(), w); }
    /// Puts `column` back to its declared width.
    pub fn reset_column_width(&mut self, column: &str) { self.widths.remove(column); }

    /// Hides `column` from the table's header, rows, and wide scroll width while preserving any
    /// resized width in [`Self::column_width`].
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::TableState;
    /// let mut state = TableState::new();
    /// state.set_column_width("size", 140.0);
    /// state.hide_column("size");
    /// assert!(state.is_column_hidden("size"));
    /// assert_eq!(state.column_width("size"), Some(140.0));
    /// ```
    pub fn hide_column(&mut self, column: impl Into<String>) { self.hidden.insert(column.into()); }
    /// Shows a previously hidden `column`, restoring any resized width it had before hiding.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::TableState;
    /// let mut state = TableState::new();
    /// state.hide_column("size");
    /// state.show_column("size");
    /// assert!(!state.is_column_hidden("size"));
    /// ```
    pub fn show_column(&mut self, column: &str) { self.hidden.remove(column); }
    /// Sets whether `column` is hidden (`true`) or visible (`false`), preserving any resized
    /// width in [`Self::column_width`].
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::TableState;
    /// let mut state = TableState::new();
    /// state.set_column_hidden("kind", true);
    /// assert!(state.is_column_hidden("kind"));
    /// state.set_column_hidden("kind", false);
    /// assert!(!state.is_column_hidden("kind"));
    /// ```
    pub fn set_column_hidden(&mut self, column: impl Into<String>, hidden: bool) {
        if hidden {
            self.hidden.insert(column.into());
        } else {
            self.hidden.remove(&column.into());
        }
    }
    /// Whether `column` is currently hidden.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::TableState;
    /// assert!(!TableState::new().is_column_hidden("name"));
    /// let mut state = TableState::new();
    /// state.hide_column("name");
    /// assert!(state.is_column_hidden("name"));
    /// ```
    pub fn is_column_hidden(&self, column: &str) -> bool { self.hidden.contains(column) }

    pub fn selected(&self) -> impl Iterator<Item = &str> { self.selected.iter().map(String::as_str) }
    pub fn selected_len(&self) -> usize { self.selected.len() }
    pub fn is_selected(&self, id: &str) -> bool { self.selected.contains(id) }
    /// The keyboard cursor's row.
    pub fn cursor(&self) -> Option<&str> { self.cursor.as_deref() }
    /// Selects `id` alone and puts the cursor on it.
    pub fn select(&mut self, id: impl Into<String>) {
        let id = id.into();
        self.selected.clear();
        self.selected.insert(id.clone());
        self.cursor = Some(id.clone());
        self.anchor = Some(id);
    }
    pub fn clear_selection(&mut self) { self.selected.clear(); }
    /// Selects `id` and scrolls its row into view.
    pub fn reveal(&mut self, id: impl Into<String>, tx: &mut Tx) {
        let id = id.into();
        tx.scroll_into_view_in(self.key.clone(), id.clone());
        self.select(id);
    }

    /// Moves the cursor and single selection to row `target` (`id`) and scrolls it into view.
    pub(super) fn move_cursor_to(&mut self, target: usize, id: String, tx: &mut Tx) {
        self.cursor_hint.set(target);
        self.anchor_hint.set(target);
        self.select(id.clone());
        tx.scroll_into_view_in(self.key.clone(), id);
    }

    fn find_at(id: &str, hint: &std::cell::Cell<usize>, len: usize, id_at: &IdAt<'_>) -> Option<usize> {
        let h = hint.get();
        if h < len && id_at(h) == id {
            return Some(h);
        }
        let i = (0..len).find(|&i| id_at(i) == id)?;
        hint.set(i);
        Some(i)
    }

    /// The cursor's row index among `len` rows.
    pub(super) fn cursor_row(&self, len: usize, id_at: &IdAt<'_>) -> Option<usize> {
        Self::find_at(self.cursor.as_deref()?, &self.cursor_hint, len, id_at)
    }

    fn anchor_row(&self, len: usize, id_at: &IdAt<'_>) -> Option<usize> {
        Self::find_at(self.anchor.as_deref()?, &self.anchor_hint, len, id_at)
    }

    /// A click on row `i` with `mods`, as [`super::Table`] handles it.
    pub(super) fn click(&mut self, i: usize, len: usize, mods: rune::Mods, id_at: &IdAt<'_>) {
        let anchor_idx = if self.multi && mods.shift { self.anchor_row(len, id_at) } else { None };
        let (cur_idx, anc_idx) = htable::apply_row_click(
            &mut self.selected,
            &mut self.cursor,
            &mut self.anchor,
            anchor_idx,
            i,
            self.multi,
            mods,
            |j| id_at(j).into_owned(),
        );
        self.cursor_hint.set(cur_idx);
        self.anchor_hint.set(anc_idx);
    }

    /// Selects from the anchor to row `i`.
    fn extend(&mut self, i: usize, len: usize, id_at: &IdAt<'_>) {
        let anchor = self.anchor_row(len, id_at).unwrap_or_else(|| {
            self.anchor = Some(id_at(i).into_owned());
            self.anchor_hint.set(i);
            i
        });
        let (a, b) = (anchor.min(i), anchor.max(i));
        self.selected.clear();
        self.selected.reserve(b - a + 1);
        for j in a..=b {
            self.selected.insert(id_at(j).into_owned());
        }
        self.cursor = Some(id_at(i).into_owned());
        self.cursor_hint.set(i);
    }

    /// Applies a key to `len` rows named by `id_at`. Returns `Some(row)` for Return on a row.
    pub(super) fn handle_key(&mut self, ev: &KeyEvent, len: usize, id_at: &IdAt<'_>, tx: &mut Tx) -> KeyOutcome {
        if len == 0 {
            return KeyOutcome::Ignored;
        }
        let at = self.cursor_row(len, id_at);
        let page = page_size(self.viewport, self.row_height);
        let Some(action) = NavPolicy::list(self.multi).decode(ev, page) else {
            return KeyOutcome::Ignored;
        };
        let (target, extend) = match action {
            NavAction::SelectAll => {
                self.selected.clear();
                self.selected.reserve(len);
                for i in 0..len {
                    self.selected.insert(id_at(i).into_owned());
                }
                return KeyOutcome::Handled;
            }
            NavAction::Activate => {
                return match at {
                    Some(_) if tx.key_repeat() => KeyOutcome::Handled,
                    Some(r) => KeyOutcome::Open(r),
                    None => KeyOutcome::Ignored,
                };
            }
            NavAction::Escape if self.multi && self.selected.len() > 1 => {
                if let Some(r) = at {
                    self.cursor_hint.set(r);
                    self.anchor_hint.set(r);
                    self.select(id_at(r).into_owned());
                } else {
                    self.clear_selection();
                }
                return KeyOutcome::Handled;
            }
            NavAction::Escape => return KeyOutcome::Ignored,
            NavAction::Move { step, extend } => match step.target(at, len, false) {
                Some(target) => (target, extend),
                None => return KeyOutcome::Ignored,
            },
        };
        let target_id = id_at(target);
        let moved = self.cursor.as_deref() != Some(target_id.as_ref());
        if extend && self.multi {
            self.extend(target, len, id_at);
            tx.scroll_into_view_in(self.key.clone(), target_id.into_owned());
        } else {
            self.cursor_hint.set(target);
            self.anchor_hint.set(target);
            let id = target_id.into_owned();
            tx.scroll_into_view_in(self.key.clone(), id.clone());
            self.select(id);
        }
        if moved { KeyOutcome::Moved } else { KeyOutcome::Handled }
    }

    pub(super) fn report_header_width(&mut self, width: f32, tx: &mut Tx) {
        let width = if width.is_finite() && width > 0.0 { width } else { 0.0 };
        if self.header_width == width {
            tx.live_only();
        } else {
            self.header_width = width;
            if self.widths.is_empty() {
                tx.live_only();
            }
        }
    }

    pub(super) fn report_column_width(&mut self, id: &str, width: f32, live_only: bool, tx: &mut Tx) {
        if self.laid_out.get(id).copied() == Some(width) {
            tx.live_only();
        } else {
            self.laid_out.insert(id.to_owned(), width);
            if live_only {
                tx.live_only();
            }
        }
    }

    pub(super) fn sort_click(&mut self, id: &str) -> SortDir {
        let dir = self.next_sort(id);
        self.set_sort(id, dir);
        dir
    }

    pub(super) fn handle_horizontal_key(&self, ev: &KeyEvent, viewport_path: &str, total_width: f32, tx: &mut Tx) -> bool {
        self.columns.step_horizontal_key(ev, viewport_path, total_width, tx)
    }

    pub(super) fn update_viewport(&mut self, x: f32, width: f32, height: f32, row_height: f32, tx: &mut Tx) {
        self.columns.set_viewport_bounds(x, width);
        if self.viewport == height && self.row_height == row_height {
            tx.live_only();
        }
        self.viewport = height;
        self.row_height = row_height;
    }

    pub(super) fn update_scroll_x(&mut self, content_x: f32, band: window::BandParams, tx: &mut Tx) {
        self.columns.observe_content_x(content_x, band, tx);
    }

    pub(super) fn set_focused_column(&mut self, id: &str, within: bool, in_base_window: bool, tx: &mut Tx) {
        self.columns.set_focused_column(id, within, in_base_window, tx);
    }

    pub(super) fn resizing_columns(&self) -> [Option<&str>; 2] {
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

    pub(super) fn reset_divider_widths(&mut self, left: &str, right: Option<&str>) {
        self.reset_column_width(left);
        if let Some(right) = right {
            self.reset_column_width(right);
        }
    }

    pub(super) fn resize_drag(&mut self, left: &TableColumn, right: Option<&TableColumn>, d: &Drag) {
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
            }
            Phase::Move => {
                let Some(drag) = self.resize.moved(d.window_point()) else { return };
                drag.moved = true;
                apply_resize_step(&mut self.widths, drag, left, right, d.dx);
            }
            Phase::Up => {
                let Some(drag) = self.resize.release() else { return };
                if d.cancelled() {
                    self.restore_column_width(&drag.left.id, drag.left.restore);
                    if let Some(r) = &drag.right {
                        self.restore_column_width(&r.id, r.restore);
                    }
                } else if drag.moved || (d.dx.is_finite() && d.dx != 0.0) {
                    apply_resize_step(&mut self.widths, &drag, left, right, d.dx);
                }
            }
        }
    }
}