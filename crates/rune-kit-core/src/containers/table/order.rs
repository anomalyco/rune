//! Column order in [`TableState`], and dragging a header to move its column.

use std::collections::{HashMap, HashSet};

use rune::{Drag, Phase};
use rune_core::SmallVec;

use super::{TableColumn, TableState};
use crate::grip::Grip;

/// Points the pointer travels before a press on a header becomes a column drag.
const SLOP: f32 = rune_headless::table::COLUMN_DRAG_SLOP;

/// A header held by a press: still a press inside the slop (a click that sorts), then a drag
/// that carries the column from its place `from` among the visible columns, `dx` points sideways
/// from where it was pressed.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum ColumnLift {
    Pressed { id: String, index: usize },
    Dragging { id: String, from: usize, dx: f32 },
}

impl TableState {
    /// The column order the user chose by dragging headers (or [`Self::set_column_order`] set),
    /// as column ids. Empty while the columns stand in the order the table declares them.
    /// Declared columns missing from it follow the listed ones, in declared order.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::TableState;
    /// let mut state = TableState::new();
    /// assert!(state.column_order().is_empty());
    /// state.set_column_order(["size", "name"]);
    /// assert_eq!(state.column_order(), ["size", "name"]);
    /// ```
    pub fn column_order(&self) -> &[String] {
        &self.order
    }
    /// Sets the column order by id, for example one the app saved. Ids the table doesn't declare
    /// are skipped; declared columns not listed follow, in declared order.
    pub fn set_column_order<I, T>(&mut self, order: I)
    where
        I: IntoIterator<Item = T>,
        T: Into<String>,
    {
        self.order = order.into_iter().map(Into::into).collect();
        self.sync_drag_column();
    }
    /// Puts the columns back in their declared order.
    pub fn reset_column_order(&mut self) {
        if !self.order.is_empty() {
            self.order.clear();
            self.sync_drag_column();
        }
    }
    /// The columns the table shows, in the order it shows them: `columns` (as declared) in
    /// [`Self::column_order`], without the hidden ones. Rows an app draws itself under
    /// [`Table::header`](super::Table::header) lay out their cells from these with
    /// [`TableColumn::size_el`] and [`Self::column_width`].
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::{TableColumn, TableState};
    /// let columns = [TableColumn::new("name", "Name"), TableColumn::new("kind", "Kind"), TableColumn::new("size", "Size")];
    /// let mut state = TableState::new();
    /// state.set_column_order(["size"]);
    /// state.hide_column("kind");
    /// let ids: Vec<_> = state.visible_columns(&columns).into_iter().map(|c| c.id().to_owned()).collect();
    /// assert_eq!(ids, ["size", "name"]);
    /// ```
    pub fn visible_columns(&self, columns: &[TableColumn]) -> Vec<TableColumn> {
        let mut visible: Vec<TableColumn> = if self.order.is_empty() {
            if self.hidden.is_empty() {
                columns.to_vec()
            } else {
                columns.iter().filter(|c| !self.is_column_hidden(&c.id)).cloned().collect()
            }
        } else {
            self.ordered_indices(columns)
                .into_iter()
                .filter_map(|i| {
                    let c = &columns[i];
                    (!self.is_column_hidden(&c.id)).then(|| c.clone())
                })
                .collect()
        };
        super::state::normalize_visible_flex_weights(&mut visible, &self.widths, self.header_width);
        visible
    }
    /// Moves the visible column at `from` to `to` (both places among
    /// [`Self::visible_columns`]), as dragging its header does. Hidden columns keep their places
    /// relative to their neighbours. Out of range places change nothing.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::{TableColumn, TableState};
    /// let columns = [TableColumn::new("a", "A"), TableColumn::new("b", "B"), TableColumn::new("c", "C")];
    /// let mut state = TableState::new();
    /// state.move_column(&columns, 0, 2);
    /// assert_eq!(state.column_order(), ["b", "c", "a"]);
    /// ```
    pub fn move_column(&mut self, columns: &[TableColumn], from: usize, to: usize) {
        if from == to || columns.is_empty() {
            return;
        }
        let indices = self.ordered_indices(columns);
        let mut all = Vec::with_capacity(indices.len());
        let mut visible = Vec::with_capacity(indices.len());
        for i in indices {
            let id = &columns[i].id;
            all.push(id.clone());
            if !self.is_column_hidden(id) {
                visible.push(id.clone());
            }
        }
        if let Some(next) = rune_headless::table::reorder_visible_columns(&all, &visible, from, to) {
            self.order = next;
            if self.reorder.is_held() {
                if !self.declared_matches(columns) {
                    self.capture_drag_declared(columns, 0);
                }
                self.sync_drag_column();
            }
        }
    }
    /// The width `column`'s header was last laid out at, in points: what a flex column
    /// resolved to. `None` before the header first lays out.
    pub fn laid_out_width(&self, column: &str) -> Option<f32> {
        self.laid_out.get(column).copied()
    }

    /// Indices of every declared column, hidden ones included, in the current order.
    fn ordered_indices(&self, columns: &[TableColumn]) -> Vec<usize> {
        if self.order.is_empty() || columns.is_empty() {
            return (0..columns.len()).collect();
        }
        let declared: SmallVec<&str, 32> = columns.iter().map(|c| c.id.as_str()).collect();
        rune_headless::table::ordered_column_indices(&declared, &self.order)
    }

    /// The header being dragged sideways to move its column (once it left the press slop): its
    /// place among the visible columns, and how far the pointer has gone in points. Rows an app
    /// draws under [`Table::header`](super::Table::header) can shift that column's cells by it.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::TableState;
    /// assert_eq!(TableState::new().dragged_column(), None);
    /// ```
    pub fn dragged_column(&self) -> Option<(usize, f32)> {
        match self.reorder.get() {
            Some(ColumnLift::Dragging { from, dx, .. }) => Some((*from, *dx)),
            _ => None,
        }
    }

    /// Visible index and horizontal offset of the dragged column resolved against `visible` by id,
    /// so hiding or reordering a sibling column mid-drag never shifts the lift onto another header.
    pub(super) fn dragged_column_in(&self, visible: &[TableColumn]) -> Option<(usize, f32)> {
        let Some(ColumnLift::Dragging { id, dx, .. }) = self.reorder.get() else {
            return None;
        };
        let from = visible.iter().position(|c| c.id == *id)?;
        Some((from, *dx))
    }

    /// Whether a press on a header holds a column (pressed or dragging).
    pub(super) fn holding_column(&self) -> bool {
        self.reorder.is_held()
    }

    /// Id of the column whose header is currently pressed or being dragged.
    pub(super) fn held_column_id(&self) -> Option<&str> {
        match self.reorder.get() {
            Some(ColumnLift::Pressed { id, .. }) | Some(ColumnLift::Dragging { id, .. }) => Some(id.as_str()),
            None => None,
        }
    }

    /// Current index of `id` among the visible columns in `declared`, or `None` if hidden or absent.
    pub(super) fn live_visible_index(&self, declared: &[TableColumn], id: &str) -> Option<usize> {
        visible_index_in(declared, TableColumn::id, &self.order, &self.hidden, id)
    }

    /// Releases the active header reorder grip and drops its declared-column snapshot.
    pub(super) fn release_reorder(&mut self) -> Option<ColumnLift> {
        let lift = self.reorder.release();
        if lift.is_some() {
            self.drag_declared = Vec::new();
            self.drag_declared_id = 0;
        }
        lift
    }

    /// Recomputes the held column's cached visible index after a column visibility or order change,
    /// releasing the reorder grip if the held column is no longer visible.
    pub(super) fn sync_drag_column(&mut self) {
        let Some(id) = self.held_column_id() else {
            return;
        };
        if self.is_column_hidden(id) {
            self.release_reorder();
            return;
        }
        if self.drag_declared.is_empty() {
            return;
        }
        match visible_index_in(&self.drag_declared, String::as_str, &self.order, &self.hidden, id) {
            Some(live_idx) => self.set_held_index(live_idx),
            None => {
                self.release_reorder();
            }
        }
    }

    fn set_held_index(&mut self, live_idx: usize) {
        if let Grip::Held { data, .. } = &mut self.reorder {
            match data {
                ColumnLift::Pressed { index, .. } => *index = live_idx,
                ColumnLift::Dragging { from, .. } => *from = live_idx,
            }
        }
    }

    fn capture_drag_declared(&mut self, columns: &[TableColumn], declared_id: u64) {
        self.drag_declared.clear();
        self.drag_declared.extend(columns.iter().map(|c| c.id.clone()));
        self.drag_declared_id = declared_id;
    }

    fn declared_matches(&self, columns: &[TableColumn]) -> bool {
        self.drag_declared.len() == columns.len()
            && self.drag_declared.iter().zip(columns).all(|(id, c)| *id == c.id)
    }

    /// The pointer moved to `at` while a header is held: true when this shows the drag's release
    /// was lost (its header unmounted), and the column drag ended.
    pub(super) fn column_pointer(&mut self, at: [f32; 2]) -> bool {
        let released = self.reorder.pointer(at).is_some();
        if released {
            self.drag_declared = Vec::new();
            self.drag_declared_id = 0;
        }
        released
    }

    /// A drag on the header of `col_id`. Returns `(moved, visual_changed)`: `moved` is
    /// `Some((from, to))` once a drop moved the column (already applied to [`Self::column_order`]),
    /// and `visual_changed` is `false` when the built view output is unchanged.
    pub(super) fn reorder_drag(
        &mut self,
        columns: &[TableColumn],
        declared_id: u64,
        col_id: &str,
        d: &Drag,
    ) -> (Option<(usize, usize)>, bool) {
        self.step_reorder(
            columns,
            declared_id,
            col_id,
            ColumnDragEvent { phase: d.phase, at: d.window_point(), dx: d.dx, cancelled: d.cancelled() },
        )
    }

    #[cfg(test)]
    fn reorder_step(
        &mut self,
        columns: &[TableColumn],
        col_id: &str,
        d: ColumnDragEvent,
    ) -> (Option<(usize, usize)>, bool) {
        self.step_reorder(columns, 0, col_id, d)
    }

    fn step_reorder(
        &mut self,
        columns: &[TableColumn],
        declared_id: u64,
        col_id: &str,
        d: ColumnDragEvent,
    ) -> (Option<(usize, usize)>, bool) {
        match d.phase {
            Phase::Down => {
                let Some(index) = self.live_visible_index(columns, col_id) else {
                    return (None, self.release_reorder().is_some());
                };
                self.capture_drag_declared(columns, declared_id);
                self.reorder.press(ColumnLift::Pressed { id: col_id.to_owned(), index }, Some(d.at));
                (None, true)
            }
            Phase::Move => {
                let held_idx = match self.reorder.get() {
                    Some(ColumnLift::Pressed { index, .. }) => *index,
                    Some(ColumnLift::Dragging { from, .. }) => *from,
                    None => return (None, false),
                };
                // Reuse the cached index kept current by visibility/order mutators when the layout
                // snapshot is identical (O(1)) or the declared id list is unchanged (O(C), zero
                // allocations), avoiding full column-order resolution on steady-state moves.
                let live_idx = if self.drag_declared_id != 0 && self.drag_declared_id == declared_id {
                    held_idx
                } else if self.declared_matches(columns) && !self.drag_declared.is_empty() {
                    if declared_id != 0 {
                        self.drag_declared_id = declared_id;
                    }
                    held_idx
                } else {
                    let Some(id) = self.held_column_id() else {
                        return (None, false);
                    };
                    let Some(idx) = self.live_visible_index(columns, id) else {
                        self.release_reorder();
                        return (None, true);
                    };
                    self.capture_drag_declared(columns, declared_id);
                    idx
                };
                match self.reorder.moved(d.at) {
                    Some(ColumnLift::Pressed { id, .. }) if d.dx.is_finite() && d.dx.abs() > SLOP => {
                        let id = std::mem::take(id);
                        self.reorder.hold(ColumnLift::Dragging { id, from: live_idx, dx: d.dx });
                        (None, true)
                    }
                    Some(ColumnLift::Pressed { index, .. }) => {
                        *index = live_idx;
                        (None, false)
                    }
                    Some(ColumnLift::Dragging { from, dx, .. }) => {
                        let next_dx = if d.dx.is_finite() { d.dx } else { *dx };
                        let changed = *from != live_idx || next_dx != *dx;
                        *from = live_idx;
                        *dx = next_dx;
                        (None, changed)
                    }
                    None => (None, false),
                }
            }
            Phase::Up => {
                let Some(lift) = self.release_reorder() else {
                    return (None, false);
                };
                let ColumnLift::Dragging { id, dx: last_dx, .. } = lift else {
                    return (None, true);
                };
                if d.cancelled {
                    return (None, true);
                }
                let Some(from) = self.live_visible_index(columns, &id) else {
                    return (None, true);
                };
                let dx = if d.dx.is_finite() { d.dx } else { last_dx };
                if !dx.is_finite() {
                    return (None, true);
                }
                let widths: Vec<f32> = self
                    .ordered_indices(columns)
                    .into_iter()
                    .filter_map(|i| {
                        let c = &columns[i];
                        (!self.is_column_hidden(&c.id)).then(|| {
                            self.laid_out_width(&c.id)
                                .filter(|w| w.is_finite() && *w >= 0.0)
                                .unwrap_or_else(|| {
                                    super::window::resolved_min_width(c, c.resolved_width(self.column_width(&c.id)))
                                })
                        })
                    })
                    .collect();
                if from >= widths.len() {
                    return (None, true);
                }
                let to = target_slot(&widths, from, dx);
                if to == from {
                    return (None, true);
                }
                self.move_column(columns, from, to);
                (Some((from, to)), true)
            }
        }
    }
}

/// What a header's drag reports to [`TableState::step_reorder`].
#[derive(Clone, Copy, Debug)]
struct ColumnDragEvent {
    phase: Phase,
    /// The pointer, in window points.
    at: [f32; 2],
    /// Sideways from the press.
    dx: f32,
    cancelled: bool,
}

/// Returns the index of `target_id` among the visible entries of `declared` in `order` (matching
/// `rune_headless::table::ordered_column_indices`), in O(C) with no allocations when `order` is
/// empty and O(C + order.len()) otherwise.
fn visible_index_in<T>(
    declared: &[T],
    id_of: impl Fn(&T) -> &str,
    order: &[String],
    hidden: &HashSet<String>,
    target_id: &str,
) -> Option<usize> {
    if hidden.contains(target_id) {
        return None;
    }
    if order.is_empty() {
        let mut visible = 0;
        for col in declared {
            let id = id_of(col);
            if id == target_id {
                return Some(visible);
            }
            if !hidden.contains(id) {
                visible += 1;
            }
        }
        return None;
    }
    let len = declared.len();
    let target_pos = declared.iter().position(|col| id_of(col) == target_id)?;
    let mut used = SeenCols::new(len);
    let mut visible = 0;
    if len > 8 && order.len() > 4 {
        let mut first_pos: HashMap<&str, usize> = HashMap::with_capacity(len);
        for (idx, col) in declared.iter().enumerate() {
            first_pos.entry(id_of(col)).or_insert(idx);
        }
        for id in order {
            if let Some(&idx) = first_pos.get(id.as_str()) && used.insert(idx) {
                if idx == target_pos {
                    return Some(visible);
                }
                if !hidden.contains(id.as_str()) {
                    visible += 1;
                }
            }
        }
    } else {
        for id in order {
            let id = id.as_str();
            if let Some(idx) = declared.iter().position(|col| id_of(col) == id) && used.insert(idx) {
                if idx == target_pos {
                    return Some(visible);
                }
                if !hidden.contains(id) {
                    visible += 1;
                }
            }
        }
    }
    for (idx, col) in declared.iter().enumerate() {
        if used.contains(idx) {
            continue;
        }
        if idx == target_pos {
            return Some(visible);
        }
        if !hidden.contains(id_of(col)) {
            visible += 1;
        }
    }
    None
}

enum SeenCols {
    Inline([u64; 2]),
    Heap(Vec<bool>),
}

impl SeenCols {
    fn new(len: usize) -> Self {
        if len <= 128 { Self::Inline([0; 2]) } else { Self::Heap(vec![false; len]) }
    }

    fn contains(&self, idx: usize) -> bool {
        match self {
            Self::Inline(bits) => (bits[idx >> 6] & (1_u64 << (idx & 63))) != 0,
            Self::Heap(seen) => seen[idx],
        }
    }

    fn insert(&mut self, idx: usize) -> bool {
        match self {
            Self::Inline(bits) => {
                let mask = 1_u64 << (idx & 63);
                let word = &mut bits[idx >> 6];
                let fresh = (*word & mask) == 0;
                *word |= mask;
                fresh
            }
            Self::Heap(seen) => {
                let slot = &mut seen[idx];
                let fresh = !*slot;
                *slot = true;
                fresh
            }
        }
    }
}

/// Where the column at `from` lands when its header is dropped `dx` points from where it was
/// pressed: past each neighbour whose middle its own middle crossed.
fn target_slot(widths: &[f32], from: usize, dx: f32) -> usize {
    rune_headless::table::target_column_slot(widths, from, dx)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cols(ids: &[&str]) -> Vec<TableColumn> {
        ids.iter().map(|id| TableColumn::new(*id, id.to_uppercase())).collect()
    }

    fn ids(cols: &[TableColumn]) -> Vec<&str> {
        cols.iter().map(|c| c.id()).collect()
    }

    #[test]
    fn a_dropped_header_lands_past_the_middles_it_crossed() {
        let w = [100.0, 100.0, 100.0];
        assert_eq!(target_slot(&w, 0, 40.0), 0);
        assert_eq!(target_slot(&w, 0, 90.0), 0);
        assert_eq!(target_slot(&w, 0, 110.0), 1);
        assert_eq!(target_slot(&w, 0, 260.0), 2);
        assert_eq!(target_slot(&w, 2, -160.0), 1);
        assert_eq!(target_slot(&w, 2, -210.0), 0);
        assert_eq!(target_slot(&w, 1, -1000.0), 0);
    }

    fn drag(phase: Phase, at: [f32; 2], dx: f32) -> ColumnDragEvent {
        ColumnDragEvent { phase, at, dx, cancelled: false }
    }

    #[test]
    fn a_press_inside_the_slop_never_drags_and_a_lost_release_lets_go() {
        let c = cols(&["a", "b", "c"]);
        let mut st = TableState::new();
        assert_eq!(st.reorder_step(&c, "a", drag(Phase::Down, [50.0, 10.0], 0.0)), (None, true));
        assert_eq!(st.reorder_step(&c, "a", drag(Phase::Move, [53.0, 10.0], 3.0)), (None, false));
        assert!(st.holding_column() && st.dragged_column().is_none(), "still a press inside the slop");
        assert_eq!(st.reorder_step(&c, "a", drag(Phase::Up, [53.0, 10.0], 3.0)), (None, true));
        assert!(!st.holding_column());

        assert_eq!(st.reorder_step(&c, "a", drag(Phase::Down, [50.0, 10.0], 0.0)), (None, true));
        assert_eq!(st.reorder_step(&c, "a", drag(Phase::Move, [90.0, 10.0], 40.0)), (None, true));
        assert_eq!(st.dragged_column(), Some((0, 40.0)));
        // The pointer moves on twice without the drag hearing it: its release was lost.
        assert!(!st.column_pointer([120.0, 10.0]), "one unheard move is normal");
        assert!(st.column_pointer([150.0, 10.0]));
        assert!(!st.holding_column() && st.dragged_column().is_none());
        assert!(st.column_order().is_empty(), "a lost release moves nothing");
    }

    #[test]
    fn order_skips_unknown_ids_and_appends_unlisted_columns() {
        let c = cols(&["a", "b", "c", "d"]);
        let mut st = TableState::new();
        st.set_column_order(["c", "zzz", "a", "c"]);
        assert_eq!(ids(&st.visible_columns(&c)), ["c", "a", "b", "d"]);
        st.reset_column_order();
        assert_eq!(ids(&st.visible_columns(&c)), ["a", "b", "c", "d"]);
    }

    #[test]
    fn moving_a_column_keeps_hidden_ones_beside_their_neighbours() {
        let c = cols(&["a", "b", "c", "d"]);
        let mut st = TableState::new();
        st.hide_column("b");
        st.move_column(&c, 0, 2);
        assert_eq!(ids(&st.visible_columns(&c)), ["c", "d", "a"]);
        assert_eq!(st.column_order(), ["b", "c", "d", "a"]);
        st.show_column("b");
        assert_eq!(ids(&st.visible_columns(&c)), ["b", "c", "d", "a"]);
        st.move_column(&c, 3, 9);
        assert_eq!(st.column_order(), ["b", "c", "d", "a"], "out of range moves nothing");
    }

    #[test]
    fn hiding_columns_mid_reorder_drag_tracks_column_by_id_or_cancels_when_hidden() {
        let c: Vec<TableColumn> = ["a", "b", "c", "d"]
            .iter()
            .map(|id| TableColumn::new(*id, id.to_uppercase()).width(100.0))
            .collect();
        let mut st = TableState::new();

        // Start dragging "c" (visible index 2), then hide "a" and "b" before it.
        assert_eq!(st.reorder_step(&c, "c", drag(Phase::Down, [250.0, 10.0], 0.0)), (None, true));
        assert_eq!(st.held_column_id(), Some("c"));
        assert_eq!(st.reorder_step(&c, "c", drag(Phase::Move, [290.0, 10.0], 40.0)), (None, true));
        assert_eq!(st.dragged_column(), Some((2, 40.0)));

        st.hide_column("a");
        assert_eq!(st.dragged_column(), Some((1, 40.0)));
        st.set_column_hidden("b", true);
        assert_eq!(st.dragged_column(), Some((0, 40.0)));
        let vis = st.visible_columns(&c);
        assert_eq!(ids(&vis), ["c", "d"]);
        assert_eq!(st.held_column_id(), Some("c"));
        assert_eq!(st.dragged_column_in(&vis), Some((0, 40.0)));

        // Releasing without an intervening Move re-resolves "c" to 0 and moves it past "d".
        assert_eq!(st.reorder_step(&c, "c", drag(Phase::Up, [370.0, 10.0], 120.0)), (Some((0, 1)), true));
        assert_eq!(ids(&st.visible_columns(&c)), ["d", "c"]);
        assert!(!st.holding_column() && st.held_column_id().is_none());

        // Hiding the actively held column cancels the reorder immediately.
        assert_eq!(st.reorder_step(&c, "d", drag(Phase::Down, [50.0, 10.0], 0.0)), (None, true));
        assert_eq!(st.reorder_step(&c, "d", drag(Phase::Move, [120.0, 10.0], 70.0)), (None, true));
        st.hide_column("d");
        assert!(!st.holding_column() && st.held_column_id().is_none() && st.dragged_column().is_none());
        assert_eq!(st.reorder_step(&c, "d", drag(Phase::Up, [200.0, 10.0], 150.0)), (None, false));

        assert_eq!(st.reorder_step(&c, "c", drag(Phase::Down, [50.0, 10.0], 0.0)), (None, true));
        assert_eq!(st.reorder_step(&c, "c", drag(Phase::Move, [90.0, 10.0], 40.0)), (None, true));
        st.set_column_hidden("c", true);
        assert!(!st.holding_column() && st.dragged_column().is_none());

        // Dropping the held column from the declared slice releases on the next Move.
        st.show_column("c");
        assert_eq!(st.reorder_step(&c, "c", drag(Phase::Down, [50.0, 10.0], 0.0)), (None, true));
        let without_c = cols(&["a", "b", "d"]);
        assert_eq!(st.reorder_step(&without_c, "c", drag(Phase::Move, [90.0, 10.0], 40.0)), (None, true));
        assert!(!st.holding_column());
    }

    #[test]
    fn nan_dx_during_move_or_release_never_poisons_offset_or_jumps_to_slot_zero() {
        let c: Vec<TableColumn> = ["a", "b", "c", "d"]
            .iter()
            .map(|id| TableColumn::new(*id, id.to_uppercase()).width(100.0))
            .collect();
        let mut st = TableState::new();

        // Non-finite moves while pressed never arm a drag or request a rebuild.
        assert_eq!(st.reorder_step(&c, "b", drag(Phase::Down, [150.0, 10.0], 0.0)), (None, true));
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(st.reorder_step(&c, "b", drag(Phase::Move, [151.0, 10.0], bad)), (None, false));
        }
        assert!(st.holding_column() && st.dragged_column().is_none());

        // Cross slop, then verify non-finite moves keep the prior finite dx with visual_changed = false.
        assert_eq!(st.reorder_step(&c, "b", drag(Phase::Move, [270.0, 10.0], 120.0)), (None, true));
        assert_eq!(st.dragged_column(), Some((1, 120.0)));
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(st.reorder_step(&c, "b", drag(Phase::Move, [275.0, 10.0], bad)), (None, false));
            assert_eq!(st.dragged_column(), Some((1, 120.0)));
        }

        // Releasing with NaN falls back to last finite dx (120.0) instead of jumping to slot 0.
        assert_eq!(st.reorder_step(&c, "b", drag(Phase::Up, [275.0, 10.0], f32::NAN)), (Some((1, 2)), true));
        assert_eq!(ids(&st.visible_columns(&c)), ["a", "c", "b", "d"]);
        assert!(!st.holding_column() && st.dragged_column().is_none());

        // A small drag on the last column released with NaN stays at its current slot.
        assert_eq!(st.reorder_step(&c, "d", drag(Phase::Down, [350.0, 10.0], 0.0)), (None, true));
        assert_eq!(st.reorder_step(&c, "d", drag(Phase::Move, [360.0, 10.0], 10.0)), (None, true));
        assert_eq!(st.reorder_step(&c, "d", drag(Phase::Up, [360.0, 10.0], f32::NAN)), (None, true));
        assert_eq!(ids(&st.visible_columns(&c)), ["a", "c", "b", "d"]);
    }

    #[test]
    fn dragged_column_stays_in_sync_across_mutations_and_clears_snapshot() {
        let c = cols(&["a", "b", "c", "d"]);
        let mut st = TableState::new();
        st.hide_column("a");

        // Start dragging "c" (visible index 1 while "a" is hidden).
        assert_eq!(st.step_reorder(&c, 7, "c", drag(Phase::Down, [150.0, 10.0], 0.0)), (None, true));
        assert_eq!(st.drag_declared_id, 7);
        assert_eq!(st.drag_declared, ["a", "b", "c", "d"]);

        // Sub-slop moves under the same snapshot stay on the cached index without lifting.
        assert_eq!(st.step_reorder(&c, 7, "c", drag(Phase::Move, [152.0, 10.0], 2.0)), (None, false));
        assert_eq!(st.dragged_column(), None);

        // Hiding while still pressed updates the cached index before crossing slop.
        st.hide_column("b");
        assert_eq!(st.step_reorder(&c, 7, "c", drag(Phase::Move, [180.0, 10.0], 30.0)), (None, true));
        assert_eq!(st.dragged_column(), Some((0, 30.0)));

        // Showing previously hidden columns (including one hidden before Down) updates immediately.
        st.show_column("a");
        assert_eq!(st.dragged_column(), Some((1, 30.0)));
        st.set_column_hidden("b", false);
        assert_eq!(st.dragged_column(), Some((2, 30.0)));

        // Reordering via set_column_order, reset_column_order, and move_column updates immediately.
        st.set_column_order(["d", "zzz", "d", "c"]);
        assert_eq!(st.dragged_column(), Some((1, 30.0)));
        st.reset_column_order();
        assert_eq!(st.dragged_column(), Some((2, 30.0)));
        st.move_column(&c, 3, 0);
        assert_eq!(st.dragged_column(), Some((3, 30.0)));
        st.move_column(&c, 3, 1);
        assert_eq!(st.dragged_column(), Some((1, 30.0)));
        st.reset_column_order();
        assert_eq!(st.dragged_column(), Some((2, 30.0)));

        // New layout stamp with identical declared columns refreshes drag_declared_id.
        assert_eq!(st.step_reorder(&c, 9, "c", drag(Phase::Move, [180.0, 10.0], 30.0)), (None, false));
        assert_eq!(st.drag_declared_id, 9);
        assert_eq!(st.dragged_column(), Some((2, 30.0)));

        // Same-length declared reordering and replacement are detected on Move.
        let reordered = cols(&["c", "a", "b", "d"]);
        assert_eq!(st.step_reorder(&reordered, 10, "c", drag(Phase::Move, [180.0, 10.0], 30.0)), (None, true));
        assert_eq!(st.dragged_column(), Some((0, 30.0)));
        let replaced = cols(&["x", "a", "b", "d"]);
        assert_eq!(st.step_reorder(&replaced, 11, "c", drag(Phase::Move, [181.0, 10.0], 31.0)), (None, true));
        assert!(!st.holding_column() && st.dragged_column().is_none());
        assert!(st.drag_declared.is_empty() && st.drag_declared.capacity() == 0 && st.drag_declared_id == 0);

        // Lost release via column_pointer also drops the snapshot.
        assert_eq!(st.step_reorder(&c, 12, "b", drag(Phase::Down, [100.0, 10.0], 0.0)), (None, true));
        assert!(!st.column_pointer([110.0, 10.0]));
        assert!(st.column_pointer([120.0, 10.0]));
        assert!(st.drag_declared.is_empty() && st.drag_declared.capacity() == 0 && st.drag_declared_id == 0);

        // Hiding the held column drops the snapshot.
        assert_eq!(st.step_reorder(&c, 13, "b", drag(Phase::Down, [100.0, 10.0], 0.0)), (None, true));
        st.hide_column("b");
        assert!(st.drag_declared.is_empty() && st.drag_declared.capacity() == 0 && st.drag_declared_id == 0);

        // Normal release via Phase::Up drops the snapshot.
        assert_eq!(st.step_reorder(&c, 14, "a", drag(Phase::Down, [50.0, 10.0], 0.0)), (None, true));
        assert_eq!(st.step_reorder(&c, 14, "a", drag(Phase::Up, [50.0, 10.0], 0.0)), (None, true));
        assert!(st.drag_declared.is_empty() && st.drag_declared.capacity() == 0 && st.drag_declared_id == 0);
    }

    #[test]
    fn visible_index_matches_ordered_indices_with_duplicates_and_hidden() {
        let c = cols(&["a", "b", "a", "c"]);
        let mut st = TableState::new();
        for order in [&[][..], &["b"][..], &["a", "zzz", "b", "a"][..], &["c", "a"][..]] {
            st.set_column_order(order.iter().copied());
            for hide in [None, Some("a"), Some("b"), Some("c")] {
                st.hidden.clear();
                if let Some(h) = hide {
                    st.hidden.insert(h.to_owned());
                }
                for target in ["a", "b", "c", "missing"] {
                    let expected = st
                        .ordered_indices(&c)
                        .into_iter()
                        .filter(|&i| !st.is_column_hidden(&c[i].id))
                        .position(|i| c[i].id == target);
                    assert_eq!(st.live_visible_index(&c, target), expected, "order={order:?} hide={hide:?} target={target}");
                }
            }
        }
    }
}
