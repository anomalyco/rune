//! Header-divider column resize drag math, active drag queries, and commit reporting for
//! [`TableState`].

use std::rc::Rc;

use rune::{
    BoolHandler, Direction, Drag, DragHandler, El, Key, KeyEvent, KeyHandler, Phase, StateAccess, StepHandler, Tx,
    TxHandler, ValueHandler,
};
use rune_headless::split_drag::{DragDirection, SplitKeyConfig, SplitKeyOutcome, step_key};
use rune_headless::table::{self as htable, ColumnResizeDrag};

use super::fit::ResizeEndFn;
use super::state::FxHashMap;
use super::view::GetMutFn;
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

impl ResizeEnd {
    pub(super) fn is_empty(&self) -> bool {
        self.left.is_none() && self.right.is_none()
    }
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

fn set_width_in_place(widths: &mut FxHashMap<String, f32>, id: &str, w: f32) {
    if let Some(slot) = widths.get_mut(id) {
        *slot = w;
    } else {
        widths.insert(id.to_owned(), w);
    }
}

fn restore_width_in_place(widths: &mut FxHashMap<String, f32>, id: &str, restore: Option<f32>) {
    match restore {
        Some(w) => set_width_in_place(widths, id, w),
        None => {
            widths.remove(id);
        }
    }
}

fn apply_resize_step(
    widths: &mut FxHashMap<String, f32>,
    drag: &ResizeDrag,
    left: &TableColumn,
    right: Option<&TableColumn>,
    dx: f32,
) {
    let r_info = match (&drag.right, right) {
        (Some(r_drag), Some(r_col)) if r_drag.id == r_col.id => {
            Some((r_col, r_drag.from, r_drag.restore))
        }
        _ => None,
    };
    apply_resize_delta(widths, left, drag.left.from, drag.left.restore, r_info, dx);
}

/// Default fine step in points for keyboard and assistive-technology column resizing.
pub(super) const KEYBOARD_RESIZE_STEP: f32 = 16.0;
/// Default coarse (`Shift+Arrow`) step in points for keyboard column resizing.
pub(super) const KEYBOARD_RESIZE_COARSE_STEP: f32 = 64.0;

#[derive(Clone, Debug, PartialEq)]
struct KeyResizeCol {
    id: String,
    focus_restore: Option<f32>,
    committed_restore: Option<f32>,
    from: f32,
}

/// Active keyboard column-resize session tracked while a focused divider is being adjusted.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct KeyResizeSession {
    left: KeyResizeCol,
    right: Option<KeyResizeCol>,
    dirty: bool,
}

#[inline]
fn width_matches(actual: Option<f32>, expected: f32) -> bool {
    actual.is_some_and(|w| (w - expected).abs() <= f32::EPSILON * w.abs().max(1.0))
}

fn session_matches(
    session: &KeyResizeSession,
    left: &TableColumn,
    right: Option<&TableColumn>,
) -> bool {
    if session.left.id != left.id || !left.resizable {
        return false;
    }
    match (&session.right, right) {
        (Some(r_s), Some(r_c)) => r_s.id == r_c.id && r_c.resizable,
        (None, None) => true,
        (Some(_), None) | (None, Some(_)) => false,
    }
}

fn apply_resize_delta(
    widths: &mut FxHashMap<String, f32>,
    left: &TableColumn,
    left_from: f32,
    left_restore: Option<f32>,
    right: Option<(&TableColumn, f32, Option<f32>)>,
    dx: f32,
) {
    match right {
        Some((r_col, right_from, right_restore)) => {
            let delta = pair_resize_delta(
                left_from, left.min, left.max, right_from, r_col.min, r_col.max, dx,
            );
            if delta == 0.0 {
                restore_width_in_place(widths, &left.id, left_restore);
                restore_width_in_place(widths, &r_col.id, right_restore);
                return;
            }
            let (lw, rw) = clamp_pair_resize(
                left_from, left.min, left.max, right_from, r_col.min, r_col.max, delta,
            );
            if lw == left_from && rw == right_from {
                restore_width_in_place(widths, &left.id, left_restore);
                restore_width_in_place(widths, &r_col.id, right_restore);
                return;
            }
            set_width_in_place(widths, &left.id, lw);
            set_width_in_place(widths, &r_col.id, rw);
        }
        None => {
            let dx = if dx.is_finite() { dx } else { 0.0 };
            let lw = htable::clamp_column_width(left_from + dx, left.min, left.max);
            if lw == left_from {
                restore_width_in_place(widths, &left.id, left_restore);
            } else {
                set_width_in_place(widths, &left.id, lw);
            }
        }
    }
}

trait ResizeOps: 'static {
    fn assert_state(&self, s: StateAccess<'_>);
    fn get_mut<'a>(&self, s: StateAccess<'a>) -> Option<&'a mut TableState>;
    fn has_resize_end(&self) -> bool;
    fn on_resize_end(&self, s: StateAccess<'_>, pairs: &[(&str, f32)], tx: &mut Tx);
    fn run_fit(&self, s: StateAccess<'_>, tx: &mut Tx);
}

const _: Option<&dyn ResizeOps> = None;

struct TypedResize<S> {
    get_mut: GetMutFn<S>,
    on_resize_end: Option<ResizeEndFn<S>>,
    run_fit: Rc<dyn Fn(&mut S, &mut Tx)>,
}

impl<S: 'static> ResizeOps for TypedResize<S> {
    fn assert_state(&self, s: StateAccess<'_>) { s.downcast::<S>(); }
    fn get_mut<'a>(&self, s: StateAccess<'a>) -> Option<&'a mut TableState> { (self.get_mut)(s.downcast::<S>()) }
    fn has_resize_end(&self) -> bool { self.on_resize_end.is_some() }
    fn on_resize_end(&self, s: StateAccess<'_>, pairs: &[(&str, f32)], tx: &mut Tx) {
        if let Some(f) = &self.on_resize_end { f(s.downcast::<S>(), pairs, tx); }
    }
    fn run_fit(&self, s: StateAccess<'_>, tx: &mut Tx) { (self.run_fit)(s.downcast::<S>(), tx); }
}

#[derive(Clone)]
struct ResizeTarget {
    columns: Rc<[TableColumn]>,
    left_idx: usize,
    right_idx: Option<usize>,
}

impl ResizeTarget {
    fn pair(&self) -> (&TableColumn, Option<&TableColumn>) {
        (&self.columns[self.left_idx], self.right_idx.map(|ri| &self.columns[ri]))
    }
}

fn emit_resize_end(ops: &dyn ResizeOps, s: StateAccess<'_>, end: &ResizeEnd, tx: &mut Tx) {
    if !ops.has_resize_end() { return; }
    let mut buf: [(&str, f32); 2] = [("", 0.0); 2];
    let mut n = 0;
    if let Some((ref id, w)) = end.left { buf[n] = (id.as_str(), w); n += 1; }
    if let Some((ref id, w)) = end.right { buf[n] = (id.as_str(), w); n += 1; }
    if n > 0 { ops.on_resize_end(s, &buf[..n], tx); }
}

#[inline(never)]
fn run_assistive_resize(
    target: &ResizeTarget,
    ops: &dyn ResizeOps,
    mut s: StateAccess<'_>,
    tx: &mut Tx,
    pick: &dyn Fn((f32, f32, f32)) -> Option<f32>,
) {
    let (left, right) = target.pair();
    let end = {
        let Some(st) = ops.get_mut(s.reborrow()) else { return };
        match pick(st.resize_range(left, right)) {
            Some(t) => st.apply_assistive_resize(left, right, t),
            None => ResizeEnd::default(),
        }
    };
    if end.is_empty() { tx.live_only(); } else { emit_resize_end(ops, s, &end, tx); }
}

#[inline(never)]
fn bind_resize_handle_inner(handle: El, target: ResizeTarget, keyboard_resize: bool, ops: Rc<dyn ResizeOps>) -> El {
    let (t, o) = (target.clone(), Rc::clone(&ops));
    let mut handle = handle.on_drag_handler(DragHandler::from_erased(move |mut s, d: &mut Drag, tx| {
        let (left, right) = t.pair();
        let end = { let Some(st) = o.get_mut(s.reborrow()) else { return }; st.resize_drag(left, right, d) };
        emit_resize_end(o.as_ref(), s, &end, tx);
    }));
    let o = Rc::clone(&ops);
    handle = handle.on_double_press(TxHandler::from_erased(move |s, tx| o.run_fit(s, tx)));
    let (t, o) = (target.clone(), Rc::clone(&ops));
    handle = handle.on_step_handler(StepHandler::from_erased(move |s, steps, tx| {
        run_assistive_resize(&t, o.as_ref(), s, tx, &|(cur, _, _)| Some(cur + steps as f32 * KEYBOARD_RESIZE_STEP));
    }));
    let (t, o) = (target.clone(), Rc::clone(&ops));
    handle = handle.on_step_limit_handler(BoolHandler::from_erased(move |s, to_max, tx| {
        run_assistive_resize(&t, o.as_ref(), s, tx, &|(_, lo, hi)| {
            let v = if to_max { hi } else { lo };
            v.is_finite().then_some(v)
        });
    }));
    let (t, o) = (target.clone(), Rc::clone(&ops));
    handle = handle.on_set_value_handler(ValueHandler::from_erased(move |s, value, tx| {
        run_assistive_resize(&t, o.as_ref(), s, tx, &|_| value.is_finite().then_some(value as f32));
    }));
    if !keyboard_resize { return handle; }
    let (t, o) = (target.clone(), Rc::clone(&ops));
    handle = handle.on_key_handler(KeyHandler::from_erased(move |mut s, ev: &KeyEvent, tx| {
        o.assert_state(s.reborrow());
        let (left, right) = t.pair();
        let no_mods = !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && !ev.mods.logo && !ev.mods.shift;
        if no_mods && (ev.key == Key::Enter || matches!(&ev.key, Key::Text(k) if k == " ")) {
            if tx.key_repeat() {
                tx.live_only();
            } else {
                if let Some(st) = o.get_mut(s.reborrow()) { st.clear_key_resize(&left.id); }
                o.run_fit(s, tx);
            }
            return true;
        }
        if no_mods && ev.key == Key::Escape {
            let Some(st) = o.get_mut(s) else { return false };
            return st.cancel_key_resize(left, right);
        }
        let (stale, moved) = {
            let Some(st) = o.get_mut(s.reborrow()) else { return false };
            let (current, lo, hi) = st.resize_range(left, right);
            let dir = DragDirection::from_reversed(tx.key_direction() == Direction::Rtl);
            let cfg = SplitKeyConfig::horizontal(dir, KEYBOARD_RESIZE_STEP, KEYBOARD_RESIZE_COARSE_STEP, lo, hi)
                .home(lo)
                .end(hi);
            match step_key(current, ev, &cfg) {
                SplitKeyOutcome::Unhandled => return false,
                SplitKeyOutcome::Set { value, changed } => {
                    let stale = st.flush_mismatched_key_resize(left, right);
                    let moved = changed && st.step_key_resize(left, right, value);
                    (stale, moved)
                }
            }
        };
        if !stale.is_empty() { emit_resize_end(o.as_ref(), s, &stale, tx); } else if !moved { tx.live_only(); }
        true
    }));
    let (t, o) = (target.clone(), Rc::clone(&ops));
    handle = handle.on_key_up_handler(KeyHandler::from_erased(move |mut s, ev: &KeyEvent, tx| {
        o.assert_state(s.reborrow());
        if !matches!(ev.key, Key::Left | Key::Right | Key::Home | Key::End) { return false; }
        let (left, right) = t.pair();
        let end = { let Some(st) = o.get_mut(s.reborrow()) else { return false }; st.commit_key_resize(left, right) };
        if end.is_empty() { tx.live_only(); return false; }
        emit_resize_end(o.as_ref(), s, &end, tx);
        true
    }));
    handle.on_focus_change_handler(BoolHandler::from_erased(move |mut s, focused, tx| {
        let (left, right) = target.pair();
        let (end, pin_changed) = {
            let Some(st) = ops.get_mut(s.reborrow()) else { return };
            if focused {
                let pinned = st.set_focused_divider(&left.id, true);
                let stale = st.flush_mismatched_key_resize(left, right);
                st.begin_key_resize(left, right);
                (stale, pinned)
            } else {
                (st.end_key_resize(&left.id), st.set_focused_divider(&left.id, false))
            }
        };
        if end.is_empty() && !pin_changed { tx.live_only(); } else if !end.is_empty() { emit_resize_end(ops.as_ref(), s, &end, tx); }
    }))
}

/// Attaches drag, double-click fit/reset, assistive-technology range actions, and (when
/// `keyboard_resize` is enabled) focusable keyboard resize handlers to a header divider.
#[allow(clippy::too_many_arguments)]
pub(super) fn bind_resize_handle<S: 'static>(
    handle: El,
    columns: Rc<[TableColumn]>,
    left_idx: usize,
    right_idx: Option<usize>,
    keyboard_resize: bool,
    get_mut: GetMutFn<S>,
    on_resize_end: Option<ResizeEndFn<S>>,
    run_fit: Rc<dyn Fn(&mut S, &mut Tx)>,
) -> El {
    let ops: Rc<dyn ResizeOps> = Rc::new(TypedResize { get_mut, on_resize_end, run_fit });
    bind_resize_handle_inner(handle, ResizeTarget { columns, left_idx, right_idx }, keyboard_resize, ops)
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

    pub(super) fn focused_divider(&self) -> Option<&str> {
        self.focused_divider.as_deref()
    }

    fn set_focused_divider(&mut self, left: &str, focused: bool) -> bool {
        let same = self.focused_divider.as_deref() == Some(left);
        if focused && !same {
            self.focused_divider = Some(left.to_owned());
            true
        } else if !focused && same {
            self.focused_divider = None;
            true
        } else {
            false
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

    /// Current width and effective achievable `(min, max)` bounds in points for `left` (accounting
    /// for `right`'s bounds in [`ColumnResizeMode::Pair`]).
    pub(super) fn resize_range(
        &self,
        left: &TableColumn,
        right: Option<&TableColumn>,
    ) -> (f32, f32, f32) {
        let current = self.resize_start_width(left);
        let l_max = left.max.max(left.min);
        let Some(r) = right else {
            return (current, left.min, l_max);
        };
        let r_cur = self.resize_start_width(r);
        let r_max = r.max.max(r.min);
        let min_delta = (left.min - current).max(r_cur - r_max);
        let max_delta = (l_max - current).min(r_cur - r.min);
        if min_delta <= max_delta {
            let lo = htable::clamp_column_width(current + min_delta, left.min, l_max);
            let hi = htable::clamp_column_width(current + max_delta, left.min, l_max);
            (current.clamp(lo, hi), lo, hi)
        } else {
            (current, current, current)
        }
    }

    fn has_key_session(&self, left: &TableColumn, right: Option<&TableColumn>) -> bool {
        self.key_resize
            .as_ref()
            .is_some_and(|s| session_matches(s, left, right))
    }

    pub(super) fn begin_key_resize(&mut self, left: &TableColumn, right: Option<&TableColumn>) {
        if self.resize.is_held() || !left.resizable {
            return;
        }
        let make = |c: &TableColumn| {
            let restore = self.column_width(&c.id);
            KeyResizeCol {
                id: c.id.clone(),
                focus_restore: restore,
                committed_restore: restore,
                from: self.resize_start_width(c),
            }
        };
        self.key_resize = Some(KeyResizeSession { left: make(left), right: right.map(make), dirty: false });
    }

    pub(super) fn step_key_resize(
        &mut self,
        left: &TableColumn,
        right: Option<&TableColumn>,
        target_left: f32,
    ) -> bool {
        if self.resize.is_held() || !left.resizable || !target_left.is_finite() {
            return false;
        }
        if !self.has_key_session(left, right) {
            self.begin_key_resize(left, right);
        }
        let before_l = self.column_width(&left.id);
        let before_r = right.and_then(|r| self.column_width(&r.id));
        let l_cur = self.resize_start_width(left);
        let r_cur = right.map(|r| self.resize_start_width(r));
        let Some(session) = self.key_resize.as_mut() else {
            return false;
        };
        // Refresh the unoverridden baseline when a column reflows before its first override.
        if before_l.is_none() && session.left.focus_restore.is_none() {
            session.left.from = l_cur;
        }
        if let (Some(r_s), Some(rc)) = (&mut session.right, r_cur)
            && before_r.is_none()
            && r_s.focus_restore.is_none()
        {
            r_s.from = rc;
        }
        let (l_base, l_restore) = (session.left.from, session.left.focus_restore);
        let r_base = session.right.as_ref().map(|r| (r.from, r.focus_restore));
        // Step from current widths so viewport reflows while focused keep paired totals intact.
        let r_step = right.zip(r_cur).map(|(rc, rw)| (rc, rw, before_r));
        apply_resize_delta(
            &mut self.widths,
            left,
            l_cur,
            before_l,
            r_step,
            target_left - l_cur,
        );
        let back_to_base = width_matches(self.column_width(&left.id), l_base)
            && match (right, r_base) {
                (Some(r), Some((rf, _))) => width_matches(self.column_width(&r.id), rf),
                (None, None) => true,
                _ => false,
            };
        if back_to_base {
            restore_width_in_place(&mut self.widths, &left.id, l_restore);
            if let (Some(r), Some((_, rr))) = (right, r_base) {
                restore_width_in_place(&mut self.widths, &r.id, rr);
            }
        }
        let changed = self.column_width(&left.id) != before_l
            || right.and_then(|r| self.column_width(&r.id)) != before_r;
        if changed && let Some(session) = self.key_resize.as_mut() {
            session.dirty = true;
        }
        changed
    }

    fn commit_session(widths: &FxHashMap<String, f32>, session: &mut KeyResizeSession) -> ResizeEnd {
        if !session.dirty {
            return ResizeEnd::default();
        }
        session.dirty = false;
        let diff = |col: &mut KeyResizeCol| {
            let after = widths.get(&col.id).copied();
            if after != col.committed_restore {
                col.committed_restore = after;
                Some((col.id.clone(), after.unwrap_or(col.from)))
            } else {
                None
            }
        };
        ResizeEnd { left: diff(&mut session.left), right: session.right.as_mut().and_then(diff) }
    }

    fn flush_mismatched_key_resize(&mut self, left: &TableColumn, right: Option<&TableColumn>) -> ResizeEnd {
        let stale = self.key_resize.as_ref().is_some_and(|s| s.left.id == left.id && !session_matches(s, left, right));
        if stale { self.end_key_resize(&left.id) } else { ResizeEnd::default() }
    }

    pub(super) fn commit_key_resize(&mut self, left: &TableColumn, right: Option<&TableColumn>) -> ResizeEnd {
        if self.has_key_session(left, right) {
            let Some(session) = self.key_resize.as_mut() else { return ResizeEnd::default() };
            Self::commit_session(&self.widths, session)
        } else {
            self.flush_mismatched_key_resize(left, right)
        }
    }

    pub(super) fn end_key_resize(&mut self, left_id: &str) -> ResizeEnd {
        let Some(mut session) = self.key_resize.take_if(|s| s.left.id == left_id) else {
            return ResizeEnd::default();
        };
        Self::commit_session(&self.widths, &mut session)
    }

    pub(super) fn cancel_key_resize(
        &mut self,
        left: &TableColumn,
        right: Option<&TableColumn>,
    ) -> bool {
        let Some(session) = self.key_resize.as_mut() else {
            return false;
        };
        if !session_matches(session, left, right) {
            return false;
        }
        let left_changed = self.widths.get(&session.left.id).copied() != session.left.focus_restore;
        let right_changed = session
            .right
            .as_ref()
            .is_some_and(|r| self.widths.get(&r.id).copied() != r.focus_restore);
        if !left_changed && !right_changed {
            return false;
        }
        restore_width_in_place(
            &mut self.widths,
            &session.left.id,
            session.left.focus_restore,
        );
        session.left.committed_restore = session.left.focus_restore;
        if let Some(r) = &mut session.right {
            restore_width_in_place(&mut self.widths, &r.id, r.focus_restore);
            r.committed_restore = r.focus_restore;
        }
        session.dirty = false;
        true
    }

    pub(super) fn clear_key_resize(&mut self, left_id: &str) {
        if self.key_resize.as_ref().is_some_and(|s| s.left.id == left_id) { self.key_resize = None; }
    }

    pub(super) fn apply_assistive_resize(
        &mut self,
        left: &TableColumn,
        right: Option<&TableColumn>,
        target_left: f32,
    ) -> ResizeEnd {
        if self.resize.is_held() || !left.resizable || !target_left.is_finite() {
            return ResizeEnd::default();
        }
        let l_from = self.resize_start_width(left);
        let l_restore = self.column_width(&left.id);
        let r_info = right.map(|r| (r, self.resize_start_width(r), self.column_width(&r.id)));
        apply_resize_delta(&mut self.widths, left, l_from, l_restore, r_info, target_left - l_from);
        let changed = |id: &str, restore: Option<f32>, from: f32| {
            let after = self.column_width(id);
            if after != restore {
                Some(after.unwrap_or(from))
            } else {
                None
            }
        };
        let left_end = changed(&left.id, l_restore, l_from).map(|w| (left.id.clone(), w));
        let right_end =
            r_info.and_then(|(r, rf, rr)| changed(&r.id, rr, rf).map(|w| (r.id.clone(), w)));
        let end = ResizeEnd {
            left: left_end,
            right: right_end,
        };
        if !end.is_empty() {
            self.clear_key_resize(&left.id);
        }
        end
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
                self.key_resize = None;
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
