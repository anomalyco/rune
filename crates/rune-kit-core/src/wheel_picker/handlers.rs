//! Pointer drag, wheel/trackpad, keyboard, typeahead, and AccessKit handlers for
//! [`WheelPicker`](super::WheelPicker).

use std::rc::Rc;

use rune::{
    Drag, DragHandler, El, Haptic, Key, KeyEvent, KeyHandler, Phase, StateAccess, StepHandler, Tx, ValueHandler,
    WheelEvent, WheelHandler,
};

use super::math::{edge_enabled_index, snap_nearest_index, step_enabled_index};
use super::{WheelOption, WheelPhase, WheelPickerState, WheelRole, is_unmodified_text};

pub(crate) type StateLens = Rc<dyn for<'a> Fn(StateAccess<'a>) -> Option<&'a mut WheelPickerState>>;
pub(crate) type ValueCallback<T> = Rc<dyn Fn(StateAccess<'_>, T, &mut Tx)>;
pub(crate) type IndexCallback = Rc<dyn Fn(StateAccess<'_>, usize, &mut Tx)>;
pub(crate) type HorizontalKeyFn = Rc<dyn Fn(i32, &mut Tx) -> bool>;

/// Returns a horizontal-key handler that moves keyboard focus to the previous (`dir < 0`) or next
/// (`dir > 0`) sibling column in `keys`.
pub(crate) fn wire_adjacent_column_focus(keys: &[String], col_idx: usize) -> HorizontalKeyFn {
    let prev_key = col_idx.checked_sub(1).and_then(|i| keys.get(i)).cloned();
    let next_key = keys.get(col_idx + 1).cloned();
    Rc::new(move |dir, tx| {
        let target = match dir.cmp(&0) {
            std::cmp::Ordering::Less => prev_key.as_ref(),
            std::cmp::Ordering::Greater => next_key.as_ref(),
            std::cmp::Ordering::Equal => None,
        };
        if let Some(k_str) = target {
            tx.focus(k_str.clone(), true);
            true
        } else {
            false
        }
    })
}

/// Type-erased read-only view of a [`WheelOption`] slice so non-generic rendering, handlers, and
/// typeahead inspect labels and disabled flags without cloning them per build.
pub(crate) trait OptionSlice {
    fn len(&self) -> usize;
    fn label(&self, idx: usize) -> &str;
    fn disabled(&self, idx: usize) -> bool;
}

const _: Option<&dyn OptionSlice> = None;

impl<T> OptionSlice for &[WheelOption<T>] {
    #[inline]
    fn len(&self) -> usize {
        <[WheelOption<T>]>::len(self)
    }

    #[inline]
    fn label(&self, idx: usize) -> &str {
        self[idx].label.as_str()
    }

    #[inline]
    fn disabled(&self, idx: usize) -> bool {
        self[idx].disabled
    }
}

impl<T> OptionSlice for Rc<[WheelOption<T>]> {
    #[inline]
    fn len(&self) -> usize {
        <[WheelOption<T>]>::len(self)
    }

    #[inline]
    fn label(&self, idx: usize) -> &str {
        self[idx].label.as_str()
    }

    #[inline]
    fn disabled(&self, idx: usize) -> bool {
        self[idx].disabled
    }
}

#[derive(Clone)]
pub(crate) struct SharedItems(Rc<dyn OptionSlice>);

impl SharedItems {
    #[inline]
    pub(crate) fn from_rc<T: 'static>(items: Rc<[WheelOption<T>]>) -> Self {
        Self(Rc::new(items))
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    #[inline]
    pub(crate) fn as_slice(&self) -> &dyn OptionSlice {
        self.0.as_ref()
    }

    #[inline]
    pub(crate) fn is_disabled(&self, idx: usize) -> bool {
        idx >= self.0.len() || self.0.disabled(idx)
    }
}

pub(crate) struct HandlerSpec {
    pub(crate) shared: SharedItems,
    pub(crate) lens: Option<StateLens>,
    pub(crate) on_change: Option<IndexCallback>,
    pub(crate) on_live_change: Option<IndexCallback>,
    pub(crate) on_horizontal_key: Option<HorizontalKeyFn>,
    pub(crate) focus_key: Option<String>,
    pub(crate) item_h: f32,
    pub(crate) page_step: i32,
    pub(crate) looping: bool,
    pub(crate) haptics: bool,
    pub(crate) animate_poll: bool,
    pub(crate) initial_offset: f64,
    pub(crate) initial_idx: Option<usize>,
    pub(crate) controlled_idx: Option<usize>,
    pub(crate) role: WheelRole,
}

#[derive(Clone, Copy)]
struct CommitCtx<'a> {
    shared: &'a SharedItems,
    lens: Option<&'a StateLens>,
    on_change: Option<&'a IndexCallback>,
    looping: bool,
    haptics: bool,
    animate_poll: bool,
}

#[inline(never)]
fn commit_index(mut s: StateAccess<'_>, tx: &mut Tx, idx: usize, prev: Option<usize>, ctx: CommitCtx<'_>) {
    let len = ctx.shared.len();
    if idx >= len || ctx.shared.is_disabled(idx) {
        return;
    }
    let changed = prev != Some(idx);
    if let Some(l) = ctx.lens
        && let Some(st) = l(s.reborrow())
    {
        st.sync_context(len, ctx.looping, ctx.haptics);
        if ctx.animate_poll && changed {
            st.start_glide(idx, len, ctx.looping, tx.clock());
            WheelPickerState::schedule_wake(tx.clock(), tx);
        } else {
            st.snap_to_index(idx);
        }
    }
    if changed && ctx.haptics {
        tx.haptic(Haptic::Selection);
    }
    if changed && let Some(cb) = ctx.on_change {
        cb(s, idx, tx);
    }
}

fn current_index(
    s: &mut StateAccess<'_>,
    lens: &Option<StateLens>,
    fallback: Option<usize>,
    controlled_idx: Option<usize>,
    len: usize,
) -> Option<usize> {
    if let Some(l) = lens
        && let Some(st) = l(s.reborrow())
    {
        if st.phase() == WheelPhase::Idle
            && let Some(ctrl) = controlled_idx
            && ctrl < len
        {
            let raw = st.offset();
            let mid_scroll = (raw - raw.round()).abs() > 1e-4;
            if !mid_scroll && st.selected_index() != Some(ctrl) {
                return Some(ctrl);
            }
        }
        if let Some(sel) = st.selected_index()
            && sel < len
        {
            return Some(sel);
        }
    }
    fallback
}

#[inline(never)]
pub(crate) fn attach_handlers(mut root: El, spec: HandlerSpec) -> El {
    let HandlerSpec {
        shared,
        lens,
        on_change,
        on_live_change,
        on_horizontal_key,
        focus_key,
        item_h,
        page_step,
        looping,
        haptics,
        animate_poll,
        initial_offset,
        initial_idx,
        controlled_idx,
        role,
    } = spec;

    // Vertical drag & momentum release.
    {
        let (sh, ln, oc, ol, fk) =
            (shared.clone(), lens.clone(), on_change.clone(), on_live_change.clone(), focus_key.clone());
        root = root.on_drag_handler(DragHandler::from_erased(move |mut s: StateAccess<'_>, d: &mut Drag, tx: &mut Tx| {
            let len = sh.len();
            match d.phase {
                Phase::Down => {
                    if let Some(k) = &fk {
                        tx.focus(k.clone(), false);
                    }
                    if let Some(l) = &ln
                        && let Some(st) = l(s.reborrow())
                    {
                        let out_of_sync = st.phase() == WheelPhase::Idle
                            && controlled_idx.is_some_and(|c| c < len && st.selected_index() != Some(c))
                            && (st.offset() - st.offset().round()).abs() <= 1e-4;
                        let cur_off = if !st.is_initialized() || out_of_sync { initial_offset } else { st.offset() };
                        let cur_sel = if out_of_sync {
                            controlled_idx
                        } else {
                            st.selected_index().filter(|&i| i < len).or(initial_idx)
                        };
                        st.sync_context(len, looping, haptics);
                        st.begin_drag(cur_off, cur_sel);
                    }
                }
                Phase::Move => {
                    let (live, crossed) = if let Some(l) = &ln
                        && let Some(st) = l(s.reborrow())
                    {
                        st.update_drag(d.dy, item_h, len, looping, |i| sh.is_disabled(i))
                    } else {
                        (None, false)
                    };
                    if crossed && haptics {
                        tx.haptic(Haptic::Selection);
                    }
                    if crossed
                        && let Some(idx) = live
                        && let Some(cb) = &ol
                    {
                        cb(s, idx, tx);
                    }
                }
                Phase::Up => {
                    if d.cancelled() {
                        if let Some(l) = &ln
                            && let Some(st) = l(s.reborrow())
                        {
                            st.sync_context(len, looping, haptics);
                            st.cancel_drag_inner(animate_poll, d.time(), &|i| sh.is_disabled(i));
                            if st.is_settling() {
                                WheelPickerState::schedule_wake(d.time(), tx);
                            }
                        }
                        return;
                    }
                    let (start_sel, landing, crossed, settling) = if let Some(l) = &ln
                        && let Some(st) = l(s.reborrow())
                    {
                        let start = st.drag_start_selected();
                        let now = d.time();
                        let (land, tick) =
                            st.finish_drag(d.velocity()[1], item_h, len, looping, animate_poll, now, |i| {
                                sh.is_disabled(i)
                            });
                        (start, land, tick, st.is_settling())
                    } else {
                        let projected = super::math::project_landing_offset(
                            initial_offset - f64::from(d.dy) / f64::from(item_h),
                            -f64::from(d.velocity()[1]) / f64::from(item_h),
                        );
                        let land = snap_nearest_index(projected, len, looping, |i| sh.is_disabled(i));
                        (initial_idx, land, land != initial_idx, false)
                    };
                    if crossed && haptics {
                        tx.haptic(Haptic::Selection);
                    }
                    if settling {
                        WheelPickerState::schedule_wake(d.time(), tx);
                    } else if let Some(idx) = landing
                        && Some(idx) != start_sel
                        && let Some(cb) = &oc
                    {
                        cb(s, idx, tx);
                    }
                }
            }
        }));
    }

    // Mouse wheel notches & precise trackpad scrolling.
    {
        let (sh, ln, oc, ol) = (shared.clone(), lens.clone(), on_change.clone(), on_live_change.clone());
        root = root.on_wheel_handler(WheelHandler::from_erased(
            move |mut s: StateAccess<'_>, ev: WheelEvent, tx: &mut Tx| {
                let len = sh.len();
                let now = ev.time.unwrap_or_else(|| tx.clock());
                let cur = current_index(&mut s, &ln, initial_idx, controlled_idx, sh.len());
                let outcome = if let Some(l) = &ln
                    && let Some(st) = l(s.reborrow())
                {
                    st.sync_context(len, looping, haptics);
                    st.apply_wheel(ev, item_h, len, looping, animate_poll, now, cur, |i| sh.is_disabled(i))
                } else {
                    let mut tmp = WheelPickerState::at(cur.unwrap_or(0));
                    tmp.apply_wheel(ev, item_h, len, looping, false, now, cur, |i| sh.is_disabled(i))
                };
                if !outcome.consumed {
                    return false;
                }
                if outcome.haptic && haptics {
                    tx.haptic(Haptic::Selection);
                }
                if outcome.needs_wake {
                    WheelPickerState::schedule_wake(now, tx);
                }
                if outcome.haptic
                    && outcome.committed.is_none()
                    && let Some(idx) = outcome.live
                    && let Some(cb) = &ol
                {
                    cb(s.reborrow(), idx, tx);
                }
                if let Some(idx) = outcome.committed
                    && let Some(cb) = &oc
                {
                    cb(s, idx, tx);
                }
                true
            },
        ));
    }

    // Keyboard stepping + prefix typeahead.
    {
        let (sh, ln, oc, oh) = (shared.clone(), lens.clone(), on_change.clone(), on_horizontal_key);
        root = root.on_key_handler(KeyHandler::from_erased(
            move |mut s: StateAccess<'_>, ev: &KeyEvent, tx: &mut Tx| {
                if !is_unmodified_text(ev.mods) {
                    return false;
                }
                let len = sh.len();
                let cur = current_index(&mut s, &ln, initial_idx, controlled_idx, sh.len());
                let ctx = CommitCtx {
                    shared: &sh,
                    lens: ln.as_ref(),
                    on_change: oc.as_ref(),
                    looping,
                    haptics,
                    animate_poll,
                };
                let target = match &ev.key {
                    Key::Up => step_enabled_index(cur, -1, len, looping, |i| sh.is_disabled(i)),
                    Key::Down => step_enabled_index(cur, 1, len, looping, |i| sh.is_disabled(i)),
                    Key::PageUp => step_enabled_index(cur, -page_step, len, looping, |i| sh.is_disabled(i)),
                    Key::PageDown => step_enabled_index(cur, page_step, len, looping, |i| sh.is_disabled(i)),
                    Key::Home => edge_enabled_index(false, len, |i| sh.is_disabled(i)),
                    Key::End => edge_enabled_index(true, len, |i| sh.is_disabled(i)),
                    Key::Left => {
                        return oh.as_ref().is_some_and(|f| f(-1, tx));
                    }
                    Key::Right => {
                        return oh.as_ref().is_some_and(|f| f(1, tx));
                    }
                    Key::Text(fragment) => {
                        let now = tx.clock();
                        let found = if let Some(l) = &ln
                            && let Some(st) = l(s.reborrow())
                        {
                            st.apply_typeahead_options(fragment, now, sh.as_slice())
                        } else {
                            let mut tmp = WheelPickerState::at(cur.unwrap_or(0));
                            tmp.apply_typeahead_options(fragment, now, sh.as_slice())
                        };
                        if let Some(idx) = found {
                            commit_index(s, tx, idx, cur, ctx);
                            return true;
                        }
                        return false;
                    }
                    _ => return false,
                };
                if let Some(idx) = target {
                    commit_index(s, tx, idx, cur, ctx);
                }
                true
            },
        ));
    }

    // AccessKit spinbutton adjustable actions (Increment / Decrement / SetValue).
    if role == WheelRole::SpinButton {
        let (sh, ln, oc) = (shared.clone(), lens.clone(), on_change.clone());
        root = root.on_step_handler(StepHandler::from_erased(move |mut s: StateAccess<'_>, delta: i32, tx: &mut Tx| {
            let cur = current_index(&mut s, &ln, initial_idx, controlled_idx, sh.len());
            if let Some(idx) = step_enabled_index(cur, delta, sh.len(), looping, |i| sh.is_disabled(i)) {
                let ctx = CommitCtx {
                    shared: &sh,
                    lens: ln.as_ref(),
                    on_change: oc.as_ref(),
                    looping,
                    haptics,
                    animate_poll,
                };
                commit_index(s, tx, idx, cur, ctx);
            }
        }));

        let (sh, ln, oc) = (shared, lens, on_change);
        root = root.on_set_value_handler(ValueHandler::from_erased(
            move |mut s: StateAccess<'_>, val: f64, tx: &mut Tx| {
                let cur = current_index(&mut s, &ln, initial_idx, controlled_idx, sh.len());
                if let Some(idx) = snap_nearest_index(val, sh.len(), looping, |i| sh.is_disabled(i)) {
                    let ctx = CommitCtx {
                        shared: &sh,
                        lens: ln.as_ref(),
                        on_change: oc.as_ref(),
                        looping,
                        haptics,
                        animate_poll,
                    };
                    commit_index(s, tx, idx, cur, ctx);
                }
            },
        ));
    }

    root
}
