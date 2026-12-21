//! State owned by the app for a [`Table`](super::Table): sort, resized/hidden/reordered columns,
//! row selection, keyboard cursor, and horizontal column windowing.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use rune::{KeyEvent, Tx};
use rune_core::SmallVec;
use rune_headless::table::{self as htable, SortDir};

#[cfg(test)]
pub(super) use super::resize::clamp_pair_resize;
use super::resize::{KeyResizeSession, ResizeDrag};
use super::{TableColumn, Width, order, window};
use crate::grip::Grip;
use crate::list_nav::{NavAction, NavPolicy, page_size};

/// Names row `i`.
type IdAt<'a> = dyn Fn(usize) -> Cow<'a, str> + 'a;

pub(super) enum KeyOutcome {
    Ignored,
    Handled,
    Moved(String),
    Open(String),
}

pub(super) struct ClickPlan {
    id: String,
    anchor_idx: Option<usize>,
    range: Option<(usize, Vec<String>)>,
}

pub(super) enum KeyPlan {
    Ignored,
    Handled,
    Open(String),
    SelectAll(HashSet<String>),
    ResetSelection,
    CollapseTo { row: usize, id: String },
    Select { target: usize, target_id: String, moved: bool },
    Extend { target: usize, target_id: String, set_anchor: bool, selected: HashSet<String>, moved: bool },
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

#[derive(Clone, Copy, Default)]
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
    let mut items: SmallVec<FlexItem, 16> = columns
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
    pub(super) key: Cow<'static, str>,
    /// `key`'s viewport child, built once so a scrolling build needn't format it every frame.
    pub(super) viewport_key: Cow<'static, str>,
    /// `key`'s viewport child when wrapped by [`super::Table::scroll_bar`] (`wrap_scroll_area`).
    pub(super) viewport_bar_key: Cow<'static, str>,
    pub(super) multi: bool,
    pub(super) sort: Option<(String, SortDir)>,
    pub(super) widths: HashMap<String, f32>,
    pub(super) hidden: HashSet<String>,
    /// Column ids in the order the user dragged them into (empty: declared order).
    pub(super) order: Vec<String>,
    /// A header pressed or dragged sideways to move its column.
    pub(super) reorder: Grip<order::ColumnLift>,
    /// Declared column ids (in declared order) captured while `reorder` is held; empty when idle.
    pub(super) drag_declared: Vec<String>,
    /// Non-zero identity of the `Layout::declared` snapshot matching `drag_declared`, or `0`.
    pub(super) drag_declared_id: u64,
    /// Each column's laid-out width, for starting a drag.
    pub(super) laid_out: HashMap<String, f32>,
    /// The header row's last laid-out width, used to preserve fractional-flex free-space ratios
    /// when a sibling flex column becomes fixed (including max-capped flex columns).
    pub(super) header_width: f32,
    pub(super) resize: Grip<ResizeDrag>,
    pub(super) key_resize: Option<KeyResizeSession>,
    pub(super) focused_divider: Option<String>,
    pub(super) selected: HashSet<String>,
    pub(super) cursor: Option<String>,
    /// Where the cursor's row was last seen, to find it again without a scan.
    pub(super) cursor_hint: std::cell::Cell<usize>,
    pub(super) anchor: Option<String>,
    /// Where the anchor's row was last seen, to extend selections without a scan.
    pub(super) anchor_hint: std::cell::Cell<usize>,
    /// Monotonic counter bumped per [`Table::build`](super::Table::build) so `built_window` resets
    /// cleanly on each committed view build without requiring `&mut TableState`.
    built_gen: std::cell::Cell<u64>,
    /// `(build_gen, first_row, last_row)` built by `virtual_rows` for the active build generation
    /// (full `min..=max` range, untruncated), used for midpoint sampling and bounded radial anchor
    /// lookup without attaching per-frame scroll listeners.
    built_window: std::cell::Cell<(u64, usize, usize)>,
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
            key: Cow::Borrowed("table"),
            viewport_key: Cow::Borrowed("table/viewport"),
            viewport_bar_key: Cow::Borrowed("table/viewport-scroll-area/viewport"),
            multi: false,
            sort: None,
            widths: HashMap::new(),
            hidden: HashSet::new(),
            order: Vec::new(),
            reorder: Grip::Idle,
            drag_declared: Vec::new(),
            drag_declared_id: 0,
            laid_out: HashMap::new(),
            header_width: 0.0,
            resize: Grip::Idle,
            key_resize: None,
            focused_divider: None,
            selected: HashSet::new(),
            cursor: None,
            cursor_hint: std::cell::Cell::new(0),
            anchor: None,
            anchor_hint: std::cell::Cell::new(0),
            built_gen: std::cell::Cell::new(0),
            built_window: std::cell::Cell::new((0, usize::MAX, 0)),
            viewport: 0.0,
            row_height: 28.0,
            columns: window::ColumnWindow::default(),
        }
    }
    /// The table's element key (`"table"` by default). Its rows are keyed by id inside it, and
    /// [`Self::reveal`] looks for the row there, so give each table on screen its own.
    pub fn key(mut self, key: impl Into<String>) -> Self {
        let key = key.into();
        // Rewrites owned derived keys in place and allocates once when leaving the static default.
        for (dst, suffix) in [(&mut self.viewport_key, "/viewport"), (&mut self.viewport_bar_key, "/viewport-scroll-area/viewport")] {
            let mut buf = match std::mem::replace(dst, Cow::Borrowed("")) {
                Cow::Owned(mut s) => { s.clear(); s }
                Cow::Borrowed(_) => String::new(),
            };
            buf.reserve(key.len() + suffix.len());
            buf.push_str(&key);
            buf.push_str(suffix);
            *dst = Cow::Owned(buf);
        }
        self.key = Cow::Owned(key);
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
    /// Non-finite values are ignored; negative values clamp to `0.0`.
    pub fn set_column_width(&mut self, column: impl Into<String>, w: f32) {
        if w.is_finite() {
            self.widths.insert(column.into(), w.max(0.0));
        }
    }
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
    pub fn hide_column(&mut self, column: impl Into<String>) {
        let col_id = column.into();
        if self.held_column_id() == Some(col_id.as_str()) {
            self.release_reorder();
        }
        if self.hidden.insert(col_id) {
            self.sync_drag_column();
        }
    }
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
    pub fn show_column(&mut self, column: &str) {
        if self.hidden.remove(column) {
            self.sync_drag_column();
        }
    }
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
            self.hide_column(column);
        } else {
            let col_id = column.into();
            self.show_column(&col_id);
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
    /// The multi-select range anchor row, used when extending selection with `Shift`.
    pub fn anchor(&self) -> Option<&str> { self.anchor.as_deref() }
    /// Selects `id` alone and puts the cursor and range anchor on it.
    pub fn select(&mut self, id: impl Into<String>) {
        let id = id.into();
        self.selected.clear();
        self.selected.insert(id.clone());
        self.cursor = Some(id.clone());
        self.anchor = Some(id);
    }
    /// Clears the selected rows while retaining [`Self::cursor`] and [`Self::anchor`].
    ///
    /// Use [`Self::reset_selection`] to also clear the cursor and range anchor without losing
    /// column widths, order, visibility, sort, or scroll state, or [`Self::clear_cursor`] /
    /// [`Self::clear_anchor`] to clear them individually.
    pub fn clear_selection(&mut self) { self.selected.clear(); }
    /// Clears the keyboard cursor (and its row-index hint) without changing selected rows,
    /// [`Self::anchor`], or column and scroll state.
    ///
    /// See [`Self::reset_selection`] to clear selection, cursor, and range anchor together.
    pub fn clear_cursor(&mut self) {
        self.cursor = None;
        self.cursor_hint.set(0);
    }
    /// Clears the multi-select range anchor (and its row-index hint) so the next `Shift`-extended
    /// click or key move anchors on its target row, without changing selected rows,
    /// [`Self::cursor`], or column and scroll state.
    ///
    /// See [`Self::reset_selection`] to clear selection, cursor, and range anchor together.
    pub fn clear_anchor(&mut self) {
        self.anchor = None;
        self.anchor_hint.set(0);
    }
    /// Clears all selected rows, [`Self::cursor`], and [`Self::anchor`] (including their row-index
    /// hints) while preserving column widths, order, visibility, sort, and scroll/layout state.
    ///
    /// Unlike [`Self::clear_selection`], this also removes the keyboard cursor outline, clears
    /// `aria-activedescendant`, and drops any stale `Shift`-range anchor.
    pub fn reset_selection(&mut self) {
        self.selected.clear();
        self.clear_cursor();
        self.clear_anchor();
    }
    /// Selects `id` and scrolls its row into view.
    pub fn reveal(&mut self, id: impl Into<String>, tx: &mut Tx) {
        let id = id.into();
        tx.scroll_into_view_in(&*self.key, id.clone());
        self.select(id);
    }

    /// Moves the cursor and single selection to row `target` (`id`) and scrolls it into view.
    pub(super) fn move_cursor_to(&mut self, target: usize, id: String, table_key: &str, tx: &mut Tx) {
        self.cursor_hint.set(target);
        self.anchor_hint.set(target);
        self.select(id.clone());
        tx.scroll_into_view_in(table_key.to_owned(), id);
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

    /// Pre-reads row ids for a click on row `i` under a shared borrow so the caller can commit
    /// the selection with a single mutable borrow and no `mem::take` window.
    pub(super) fn plan_click(&self, i: usize, len: usize, mods: rune::Mods, id_at: &IdAt<'_>) -> ClickPlan {
        let id = id_at(i).into_owned();
        if self.multi && mods.shift {
            let anchor_idx = self.anchor_row(len, id_at);
            let a_idx = anchor_idx.unwrap_or(i);
            let (lo, hi) = (a_idx.min(i), a_idx.max(i));
            let range = (lo..=hi).map(|j| id_at(j).into_owned()).collect();
            ClickPlan { id, anchor_idx, range: Some((lo, range)) }
        } else {
            ClickPlan { id, anchor_idx: None, range: None }
        }
    }

    /// Commits a planned click on row `i` and returns the clicked row's id.
    pub(super) fn apply_click(&mut self, i: usize, mods: rune::Mods, plan: ClickPlan) -> String {
        let (cur_idx, anc_idx) = htable::apply_row_click(
            &mut self.selected,
            &mut self.cursor,
            &mut self.anchor,
            plan.anchor_idx,
            i,
            self.multi,
            mods,
            |j| {
                if let Some((lo, ids)) = &plan.range
                    && let Some(id) = j.checked_sub(*lo).and_then(|k| ids.get(k))
                {
                    id.clone()
                } else {
                    plan.id.clone()
                }
            },
        );
        self.cursor_hint.set(cur_idx);
        self.anchor_hint.set(anc_idx);
        plan.id
    }

    /// Pre-reads row ids for a keyboard action under a shared borrow so the caller can apply the
    /// mutation with a single mutable borrow and queue any reveal strictly afterward.
    pub(super) fn plan_key(&self, ev: &KeyEvent, len: usize, key_repeat: bool, id_at: &IdAt<'_>) -> KeyPlan {
        let page = page_size(self.viewport, self.row_height);
        let Some(action) = NavPolicy::list(self.multi).decode(ev, page) else {
            return KeyPlan::Ignored;
        };
        let at = self.cursor_row(len, id_at);
        let (target, extend) = match action {
            NavAction::SelectAll if len == 0 => return KeyPlan::Ignored,
            NavAction::SelectAll => {
                return KeyPlan::SelectAll((0..len).map(|i| id_at(i).into_owned()).collect());
            }
            NavAction::Activate => {
                return match at {
                    Some(_) if key_repeat => KeyPlan::Handled,
                    Some(r) => KeyPlan::Open(id_at(r).into_owned()),
                    None => KeyPlan::Ignored,
                };
            }
            NavAction::Escape => {
                if at.is_none()
                    && (self.cursor.is_some()
                        || (self.anchor.is_some() && self.anchor_row(len, id_at).is_none()))
                {
                    return KeyPlan::ResetSelection;
                }
                if self.multi && self.selected.len() > 1 {
                    return match at {
                        Some(r) => KeyPlan::CollapseTo { row: r, id: id_at(r).into_owned() },
                        None => KeyPlan::ResetSelection,
                    };
                }
                return KeyPlan::Ignored;
            }
            NavAction::Move { step, extend } => match step.target(at, len, false) {
                Some(target) => (target, extend),
                None => return KeyPlan::Ignored,
            },
        };
        let target_id = id_at(target).into_owned();
        let moved = self.cursor.as_deref() != Some(target_id.as_str())
            || !self.selected.contains(target_id.as_str());
        if extend && self.multi {
            let anchor_idx = self.anchor_row(len, id_at);
            let a_idx = anchor_idx.unwrap_or(target);
            let (a, b) = (a_idx.min(target), a_idx.max(target));
            let selected = (a..=b).map(|j| id_at(j).into_owned()).collect();
            KeyPlan::Extend { target, target_id, set_anchor: anchor_idx.is_none(), selected, moved }
        } else {
            KeyPlan::Select { target, target_id, moved }
        }
    }

    /// Commits a planned keyboard action and returns the outcome plus any row id to scroll into view.
    pub(super) fn apply_key(&mut self, plan: KeyPlan) -> (KeyOutcome, Option<String>) {
        match plan {
            KeyPlan::Ignored => (KeyOutcome::Ignored, None),
            KeyPlan::Handled => (KeyOutcome::Handled, None),
            KeyPlan::Open(id) => (KeyOutcome::Open(id), None),
            KeyPlan::SelectAll(selected) => {
                self.selected = selected;
                (KeyOutcome::Handled, None)
            }
            KeyPlan::ResetSelection => {
                self.reset_selection();
                (KeyOutcome::Handled, None)
            }
            KeyPlan::CollapseTo { row, id } => {
                self.cursor_hint.set(row);
                self.anchor_hint.set(row);
                self.select(id);
                (KeyOutcome::Handled, None)
            }
            KeyPlan::Select { target, target_id, moved } => {
                self.cursor_hint.set(target);
                self.anchor_hint.set(target);
                self.select(target_id.clone());
                let out = if moved { KeyOutcome::Moved(target_id.clone()) } else { KeyOutcome::Handled };
                (out, Some(target_id))
            }
            KeyPlan::Extend { target, target_id, set_anchor, selected, moved } => {
                if set_anchor {
                    self.anchor = Some(target_id.clone());
                    self.anchor_hint.set(target);
                }
                self.selected = selected;
                self.cursor = Some(target_id.clone());
                self.cursor_hint.set(target);
                let out = if moved { KeyOutcome::Moved(target_id.clone()) } else { KeyOutcome::Handled };
                (out, Some(target_id))
            }
        }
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
        let width = if width.is_finite() && width > 0.0 { width } else { 0.0 };
        match self.laid_out.get_mut(id) {
            Some(slot) if *slot == width => tx.live_only(),
            Some(slot) => {
                *slot = width;
                if live_only { tx.live_only(); }
            }
            None => {
                self.laid_out.insert(id.to_owned(), width);
                if live_only { tx.live_only(); }
            }
        }
    }

    pub(super) fn sort_click(&mut self, id: &str) -> SortDir {
        if let Some((col, dir)) = &mut self.sort && col.as_str() == id {
            *dir = dir.flip();
            return *dir;
        }
        self.sort = Some((id.to_owned(), SortDir::Ascending));
        SortDir::Ascending
    }

    pub(super) fn handle_horizontal_key(&self, ev: &KeyEvent, viewport_path: &str, total_width: f32, tx: &mut Tx) -> bool {
        self.columns.step_horizontal_key(ev, viewport_path, total_width, tx)
    }

    pub(super) fn update_viewport(&mut self, x: f32, width: f32, height: f32, row_height: f32, tx: &mut Tx) {
        self.columns.set_viewport_bounds(x, width);
        let height = if height.is_finite() && height > 0.0 { height } else { 0.0 };
        let row_height = if row_height.is_finite() && row_height > 0.0 { row_height } else { 28.0 };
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

    pub(super) fn next_built_gen(&self) -> u64 {
        let next = self.built_gen.get().wrapping_add(1);
        self.built_gen.set(next);
        next
    }

    pub(super) fn note_built_row(&self, build_gen: u64, i: usize) {
        let (cur_gen, first, last) = self.built_window.get();
        let next = if cur_gen != build_gen || first == usize::MAX {
            (build_gen, i, i)
        } else {
            (build_gen, first.min(i), last.max(i))
        };
        self.built_window.set(next);
    }

    pub(super) fn built_row_window(&self, count: usize) -> Option<(usize, usize)> {
        if count == 0 {
            return None;
        }
        let (_, first, last) = self.built_window.get();
        if first == usize::MAX || first >= count {
            return None;
        }
        let last = last.min(count - 1);
        (first <= last).then_some((first, last))
    }
}

#[cfg(test)]
#[path = "state_tests.rs"]
mod tests;
