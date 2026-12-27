//! Pointer-drag, keyboard, focus, and AccessKit custom-action wiring shared by eager and
//! virtualized [`SortableList`](super::SortableList) rows.

use std::rc::Rc;

use rune::machine::Effects;
use rune::{
    BoolHandler, Color, Drag, DragHandler, El, KeyEvent, KeyHandler, LayoutHandler, LiveRegion, Phase, PointerEvent,
    PointerHandler, StateAccess, StateRef, Tx, TxHandler,
};

use super::auto_scroll::{can_auto_scroll, can_auto_scroll_axis, compute_auto_scroll_axis};
use super::confinement::{CanMoveFn, Confinement, StateView, allowed_groups_for};
use super::items::{SortableHandle, apply_slot_focus_ring_color, item_handle_key};
use super::keyboard::{LiftedKey, decode_lifted_key_axis, direct_arrow_step_axis, is_lift_trigger};
use super::labels::{LabelsFn, SortableLabel, resolve as resolve_label};
use super::layout::{KeyboardStep, SortableLayout, find_item_rect};
use super::list::{SortableDragPresentation, group_key, item_key};
use super::machine::{
    DragSource, LayoutDragSource, PointerCommit, SLOP, SortableDropOnto, SortableEffect, SortableEvent,
    SortableKeyboardMode, SortableMove, SortableMultiMove, SortablePhase, SortableReveal, SortableState,
};
use super::measure::SortableMeasure;
use super::roles::host_item_key;

pub(crate) type StateLens = Rc<dyn for<'a> Fn(StateAccess<'a>) -> &'a mut SortableState>;
pub(crate) type MoveHandler = Rc<dyn Fn(StateAccess<'_>, SortableMove, &mut Tx)>;
pub(crate) type MultiMoveHandler = Rc<dyn Fn(StateAccess<'_>, SortableMultiMove, &mut Tx)>;
pub(crate) type DropOntoHandler = Rc<dyn Fn(StateAccess<'_>, SortableDropOnto, &mut Tx)>;
pub(crate) type CanDropOntoFn = Rc<dyn Fn(StateRef<'_>, &[String], &str) -> bool>;
pub(crate) type DragStartHandler = Rc<dyn Fn(StateAccess<'_>, &mut Tx)>;

pub(crate) struct ItemBindCtx<'a> {
    pub list_key: &'a str,
    pub group_id: Option<String>,
    pub index: usize,
    pub item_id: String,
    pub item_label: String,
    pub drag_ids: Option<Rc<[String]>>,
    pub draggable: bool,
    pub held: bool,
    pub is_kbd_lifted: bool,
    pub keyboard_mode: SortableKeyboardMode,
    pub presentation: SortableDragPresentation,
    pub access: &'a StateLens,
    pub on_move: &'a Option<MoveHandler>,
    pub on_move_multi: &'a Option<MultiMoveHandler>,
    pub on_drop_onto: &'a Option<DropOntoHandler>,
    pub can_drop_onto: &'a Option<CanDropOntoFn>,
    pub can_move: &'a Option<CanMoveFn>,
    pub on_drag_start: &'a Option<DragStartHandler>,
    pub labels: &'a Option<LabelsFn>,
    pub measure: &'a Rc<SortableMeasure>,
    pub scroll_key: &'a Option<String>,
    pub can_move_up: bool,
    pub can_move_down: bool,
    pub horizontal: bool,
    pub long_press_lift: bool,
}

/// Handles shared by every handler on one item slot or virtual list build.
pub(crate) struct DragHandlers {
    pub list_key: String,
    pub state: StateLens,
    pub on_move: Option<MoveHandler>,
    pub on_move_multi: Option<MultiMoveHandler>,
    pub on_drop_onto: Option<DropOntoHandler>,
    pub can_drop_onto: Option<CanDropOntoFn>,
    pub can_move: Option<CanMoveFn>,
    pub on_drag_start: Option<DragStartHandler>,
    pub labels: Option<LabelsFn>,
    pub measure: Rc<SortableMeasure>,
    pub scroll_key: Option<String>,
    pub presentation: SortableDragPresentation,
    pub keyboard_mode: SortableKeyboardMode,
    pub horizontal: bool,
    pub long_press_lift: bool,
}

pub(crate) struct DragTurnOutcome {
    pub effects: Effects<SortableEffect>,
    pub commit: PointerCommit,
    pub started_drag: bool,
    pub visual_changed: bool,
    pub animate_move: bool,
}

impl DragTurnOutcome {
    /// A press or release turn: never starts a drag and never animates a lifted move.
    fn settled(effects: Effects<SortableEffect>, commit: PointerCommit, visual_changed: bool) -> Self {
        Self { effects, commit, started_drag: false, visual_changed, animate_move: false }
    }
}

impl DragHandlers {
    #[inline]
    pub(crate) fn access<'a>(&self, s: StateAccess<'a>) -> &'a mut SortableState {
        (self.state)(s)
    }

    pub(crate) fn compute_allowed_groups(
        &self,
        mut s: StateAccess<'_>,
        layout: &SortableLayout,
        cross_group: bool,
        group_locked: &[bool],
    ) -> Option<Vec<bool>> {
        let held = self.access(s.reborrow()).held_source_and_ids()?;
        allowed_groups_for(
            StateView::Erased(s.as_state_ref()),
            layout,
            Confinement { from_group: held.0.as_deref(), cross_group, group_locked },
            &held.1,
            self.can_move.as_ref(),
        )
    }

    pub(crate) fn emit_move(&self, s: StateAccess<'_>, mv: SortableMove, tx: &mut Tx) {
        if let Some(handler) = &self.on_move_multi {
            let multi = SortableMultiMove { item_ids: vec![mv.item_id], to_group: mv.to_group, to_index: mv.to_index };
            handler(s, multi, tx);
        } else if let Some(handler) = &self.on_move {
            handler(s, mv, tx);
        }
    }

    pub(crate) fn apply_can_drop_onto(&self, mut s: StateAccess<'_>, point_y: f32, src: &dyn DragSource) {
        let Some(pred) = &self.can_drop_onto else {
            return;
        };
        let candidate = {
            let st = self.access(s.reborrow());
            st.take_drop_onto_candidate().map(|cand| (cand, st.dragging_ids().to_vec()))
        };
        if let Some((cand, dragged_ids)) = candidate {
            if pred(s.as_state_ref(), &dragged_ids, &cand.target_id) {
                self.access(s).restore_drop_onto_candidate(cand);
            } else {
                self.access(s).resolve_gap_only(point_y, src);
            }
        }
    }

    #[inline(never)]
    pub(crate) fn step_drag_move(
        &self,
        mut s: StateAccess<'_>,
        point: [f32; 2],
        tx: &mut Tx,
        src: &dyn DragSource,
    ) -> DragTurnOutcome {
        let (was_pressed, prev_active, prev_target, prev_drop_onto, effects) = {
            let (scroll_x, max_scroll_x) = self.measure.scroll_x_bounds();
            let viewport_rect = src.viewport_rect();
            let bounds_x = src.horizontal_bounds();
            let scroll_offset = src.scroll_offset();
            let max_scroll = src.max_scroll();
            let st = self.access(s.reborrow());
            let was_pressed = matches!(st.phase(), SortablePhase::Pressed { .. });
            let prev_active = st.is_active();
            let prev_target = st.target().cloned();
            let prev_drop_onto = st.drop_onto_target().map(str::to_owned);
            let outside_x = !self.horizontal && st.is_outside_cancel_x(point[0], bounds_x);
            let in_v_edge = !self.horizontal && viewport_rect
                .is_some_and(|vr| can_auto_scroll(st.auto_scroll_config(), point[1], vr, scroll_offset, max_scroll));
            let in_h_edge = viewport_rect.is_some_and(|vr| {
                can_auto_scroll_axis(st.auto_scroll_config(), point[0], vr[0], vr[2], scroll_x, max_scroll_x)
            });
            let in_edge = !outside_x && (in_v_edge || in_h_edge);
            let dt_secs = if prev_active && in_edge {
                st.step_auto_scroll_clock(tx.clock(), true)
            } else {
                let _clock_dt = st.step_auto_scroll_clock(tx.clock(), false);
                0.0
            };
            let fx = st.step_pointer_drag_move(point, dt_secs, tx.drag_repeat(), src);
            if !prev_active && st.is_active() && in_edge {
                let _clock_dt = st.step_auto_scroll_clock(tx.clock(), true);
            }
            if st.is_active()
                && !outside_x
                && in_h_edge
                && let (Some(sk), Some(vr)) = (&self.scroll_key, viewport_rect)
            {
                if dt_secs > 0.0 {
                    if let Some(x_step) = compute_auto_scroll_axis(
                        st.auto_scroll_config(),
                        point[0],
                        vr[0],
                        vr[2],
                        scroll_x,
                        max_scroll_x,
                        dt_secs,
                    ) {
                        self.measure.set_scroll_x(x_step.next_offset);
                        tx.scroll_to_x(sk.clone(), x_step.next_offset);
                        tx.drag_repeat_after(x_step.repeat_after);
                    }
                } else {
                    tx.drag_repeat_after(st.auto_scroll_config().interval);
                }
            }
            (was_pressed, prev_active, prev_target, prev_drop_onto, fx)
        };
        self.apply_can_drop_onto(s.reborrow(), if self.horizontal { point[0] } else { point[1] }, src);
        let st = self.access(s);
        let started_drag = was_pressed && matches!(st.phase(), SortablePhase::PointerDragging { .. });
        let is_lift = matches!(self.presentation, SortableDragPresentation::Lift);
        let visual_changed = if is_lift {
            prev_active || st.is_active()
        } else {
            prev_active != st.is_active()
                || prev_target.as_ref() != st.target()
                || prev_drop_onto.as_deref() != st.drop_onto_target()
        };
        let animate_move = is_lift && st.is_active();
        DragTurnOutcome { effects, commit: PointerCommit::None, started_drag, visual_changed, animate_move }
    }

    pub(crate) fn refresh_before_up(
        &self,
        mut s: StateAccess<'_>,
        cancelled: bool,
        point: [f32; 2],
        src: &dyn DragSource,
    ) {
        let st = self.access(s.reborrow());
        if !cancelled && st.is_active() {
            st.refresh_pointer_target(point, src);
            self.apply_can_drop_onto(s, if self.horizontal { point[0] } else { point[1] }, src);
        }
    }

    /// Resyncs an active pointer drag's landing target and `Lift`/`Ghost` offset when the scroll
    /// viewport moves while the pointer stays stationary.
    #[inline(never)]
    pub(crate) fn resync_pointer_drag_on_scroll(
        &self,
        mut s: StateAccess<'_>,
        tx: &mut Tx,
        src: &dyn DragSource,
        track_lift_ghost: bool,
    ) {
        let (prev_target, prev_noop, prev_drop_onto, prev_scroll, prev_dragged_rect, point) = {
            let st = self.access(s.reborrow());
            let prev_target = st.target().cloned();
            let prev_noop = st.is_target_noop();
            let prev_drop_onto = st.drop_onto_target().map(str::to_owned);
            let prev_scroll = st.current_scroll_offset();
            let prev_dragged_rect = st.dragged_rect();
            let point = st.refresh_pointer_target_on_scroll(src);
            (prev_target, prev_noop, prev_drop_onto, prev_scroll, prev_dragged_rect, point)
        };
        let Some(point) = point else {
            self.measure.reset_scroll_resync();
            tx.live_only();
            return;
        };
        self.apply_can_drop_onto(s.reborrow(), if self.horizontal { point[0] } else { point[1] }, src);
        let st = self.access(s);
        let is_lift = matches!(self.presentation, SortableDragPresentation::Lift);
        let visual_changed = prev_target.as_ref() != st.target()
            || prev_noop != st.is_target_noop()
            || prev_drop_onto.as_deref() != st.drop_onto_target()
            || prev_dragged_rect != st.dragged_rect()
            || (is_lift && (prev_scroll - st.current_scroll_offset()).abs() > 1e-3);
        let update_ghost = match self.presentation {
            SortableDragPresentation::Ghost { .. } => true,
            SortableDragPresentation::Lift => track_lift_ghost,
            SortableDragPresentation::Indicator => false,
        };
        if update_ghost {
            self.measure.update_ghost_offset(st.ghost_anchor());
        }
        if !visual_changed {
            tx.live_only();
        } else if is_lift {
            tx.animated();
        }
    }

    pub(crate) fn apply_effects(
        &self,
        s: StateAccess<'_>,
        effects: Effects<SortableEffect>,
        tx: &mut Tx,
        focus_when_shown: bool,
    ) {
        self.apply_effects_with_focus(s, effects, tx, focus_when_shown, None);
    }

    #[inline(never)]
    pub(crate) fn apply_effects_with_focus(
        &self,
        mut s: StateAccess<'_>,
        effects: Effects<SortableEffect>,
        tx: &mut Tx,
        focus_when_shown: bool,
        focus_key_override: Option<(&str, &str)>,
    ) {
        for effect in effects {
            match effect {
                SortableEffect::Commit(mv) => self.emit_move(s.reborrow(), mv, tx),
                SortableEffect::ScrollTo(y) => {
                    if let Some(sk) = &self.scroll_key {
                        self.measure.set_scroll_y(y);
                        tx.scroll_to_y(sk.clone(), y);
                    }
                }
                SortableEffect::DragRepeatAfter(delay) => tx.drag_repeat_after(delay),
                SortableEffect::ScrollIntoView(reveal) => {
                    let target_key = match reveal {
                        SortableReveal::Item(id) => item_key(&self.list_key, &id),
                        SortableReveal::Group(gid) => group_key(&self.list_key, &gid),
                    };
                    tx.scroll_into_view(target_key);
                }
                SortableEffect::Focus(id) => {
                    let slot_key = item_key(&self.list_key, &id);
                    match focus_key_override {
                        Some((item_id, focus_key)) if item_id == id => {
                            if focus_when_shown {
                                tx.focus_when_shown_in(slot_key, focus_key, true);
                            } else {
                                tx.focus_in(slot_key, focus_key, true);
                            }
                        }
                        _ => {
                            if focus_when_shown {
                                tx.focus_when_shown(slot_key, true);
                            } else {
                                tx.focus(slot_key, true);
                            }
                        }
                    }
                }
                SortableEffect::Announce(text) => tx.announce(text, LiveRegion::Polite),
            }
        }
    }

    #[inline(never)]
    pub(crate) fn finish_drag_turn(
        &self,
        mut s: StateAccess<'_>,
        tx: &mut Tx,
        turn: DragTurnOutcome,
        focus_when_shown: bool,
        track_lift_ghost: bool,
    ) {
        if turn.animate_move {
            tx.animated();
        } else if !turn.visual_changed {
            tx.live_only();
        }
        if turn.started_drag
            && let Some(handler) = &self.on_drag_start
        {
            handler(s.reborrow(), tx);
        }
        match turn.commit {
            PointerCommit::DropOnto(onto) => {
                if let Some(handler) = &self.on_drop_onto {
                    handler(s.reborrow(), onto, tx);
                }
            }
            PointerCommit::Move(multi) => {
                if let Some(handler) = &self.on_move_multi {
                    handler(s.reborrow(), multi, tx);
                } else {
                    self.apply_effects(s.reborrow(), turn.effects, tx, focus_when_shown);
                }
            }
            PointerCommit::None => self.apply_effects(s.reborrow(), turn.effects, tx, focus_when_shown),
        }
        let is_pointer_dragging = matches!(self.access(s.reborrow()).phase(), SortablePhase::PointerDragging { .. });
        self.measure.set_pointer_dragging(is_pointer_dragging);
        let update_ghost = match self.presentation {
            SortableDragPresentation::Ghost { .. } => true,
            SortableDragPresentation::Lift => track_lift_ghost,
            SortableDragPresentation::Indicator => false,
        };
        if update_ghost {
            let st = self.access(s);
            self.measure.update_ghost_offset(st.ghost_anchor());
        }
    }
}

/// The one item a slot's handlers act on.
struct ItemRef {
    group_id: Option<String>,
    index: usize,
    item_id: String,
    item_label: String,
    drag_ids: Option<Rc<[String]>>,
}

impl ItemRef {
    /// Direct `Alt+Arrow` or AccessKit move of this item by one `step`.
    fn direct_move(&self, step: KeyboardStep) -> SortableEvent {
        SortableEvent::KeyboardDirectMove {
            item_id: self.item_id.clone(),
            item_label: self.item_label.clone(),
            group: self.group_id.clone(),
            index: self.index,
            step,
        }
    }
}

/// Attaches a post-paint drawn-layout observer to the eager list container only while a pointer
/// drag is active so wheel, trackpad, or programmatic scrolling under a stationary pointer
/// resyncs `SortableState::target` and `Lift`/`Ghost` visuals with zero idle overhead.
#[inline(never)]
pub(crate) fn wire_scroll_resync_handler(list: El, handlers: DragHandlers) -> El {
    let ctx = Rc::new(handlers);
    list.chain_on_drawn_layout_handler(LayoutHandler::from_erased(move |mut s: StateAccess<'_>, rect, tx: &mut Tx| {
        ctx.measure.refresh_clamped_ghost_if_resized();
        let moved = ctx.measure.note_list_drawn_rect(rect);
        let pending = ctx.measure.take_scroll_resync_pending();
        if !moved && !pending {
            tx.live_only();
            return;
        }
        ctx.measure.with_confinement_snapshot(|layout, drop_onto_flags, cross_group, group_locked| {
            let allowed = ctx.compute_allowed_groups(s.reborrow(), layout, cross_group, group_locked);
            let src = LayoutDragSource { layout, drop_onto_flags, allowed_groups: allowed.as_deref(), horizontal: ctx.horizontal, scroll_x: ctx.measure.scroll_x_bounds().0 };
            ctx.resync_pointer_drag_on_scroll(s.reborrow(), tx, &src, false);
        });
    }))
}

fn build_drag_handlers(bind: &ItemBindCtx<'_>) -> Rc<DragHandlers> {
    Rc::new(DragHandlers {
        list_key: bind.list_key.to_owned(),
        state: bind.access.clone(),
        on_move: bind.on_move.clone(),
        on_move_multi: bind.on_move_multi.clone(),
        on_drop_onto: bind.on_drop_onto.clone(),
        can_drop_onto: bind.can_drop_onto.clone(),
        can_move: bind.can_move.clone(),
        on_drag_start: bind.on_drag_start.clone(),
        labels: bind.labels.clone(),
        measure: bind.measure.clone(),
        scroll_key: bind.scroll_key.clone(),
        presentation: bind.presentation,
        keyboard_mode: bind.keyboard_mode,
        horizontal: bind.horizontal,
        long_press_lift: bind.long_press_lift,
    })
}

fn attach_blur_cancel(target: El, ctx: &Rc<DragHandlers>, item: &Rc<ItemRef>) -> El {
    let ctx = ctx.clone();
    let item = item.clone();
    target.chain_on_focus_change_handler(BoolHandler::from_erased(move |mut s: StateAccess<'_>, focused, tx: &mut Tx| {
        if focused || ctx.access(s.reborrow()).keyboard_lifted_id() != Some(item.item_id.as_str()) {
            return;
        }
        let effects = ctx.measure.with_snapshot(|layout| {
            ctx.access(s.reborrow()).step_with_labels(SortableEvent::Cancel, layout, ctx.labels.as_ref())
        });
        ctx.apply_effects(s, effects, tx, false);
    }))
}

#[inline(never)]
fn attach_drag_handler(target: El, ctx: &Rc<DragHandlers>, item: &Rc<ItemRef>, use_item_rect_grab: bool) -> El {
    let (horizontal, long_press_lift) = (ctx.horizontal, ctx.long_press_lift);
    let ctx = ctx.clone();
    let item = item.clone();
    let handler = DragHandler::from_erased(
        move |mut s: StateAccess<'_>, d: &mut Drag, tx: &mut Tx| {
            let turn = ctx.measure.with_confinement_snapshot(|layout, drop_onto_flags, cross_group, group_locked| {
                match d.phase {
                    Phase::Down => {
                        ctx.measure.reset_scroll_resync();
                        let rect = find_item_rect(layout, item.group_id.as_deref(), item.index, &item.item_id);
                        let wp = d.window_point();
                        let grab_offset = if use_item_rect_grab {
                            match rect {
                                Some(r) if r[2] > 0.0 && r[3] > 0.0 => [wp[0] - r[0], wp[1] - r[1]],
                                _ => [d.start_x, d.start_y],
                            }
                        } else {
                            [d.start_x, d.start_y]
                        };
                        let st = ctx.access(s.reborrow());
                        let was_held = st.is_held();
                        st.begin_pointer_down(
                            item.item_id.clone(),
                            item.item_label.clone(),
                            item.group_id.clone(),
                            item.index,
                            wp,
                            grab_offset,
                            rect,
                            if ctx.horizontal { ctx.measure.scroll_x_bounds().0 } else { layout.scroll_offset },
                        );
                        if let Some(ids) = &item.drag_ids {
                            st.set_pressed_drag_ids(ids);
                        }
                        let lifted = ctx.long_press_lift && st.lift_pressed_immediately();
                        DragTurnOutcome { effects: Effects::none(), commit: PointerCommit::None, started_drag: lifted, visual_changed: !was_held || lifted, animate_move: false }
                    }
                    Phase::Move => {
                        let allowed = ctx.compute_allowed_groups(s.reborrow(), layout, cross_group, group_locked);
                        let src = LayoutDragSource { layout, drop_onto_flags, allowed_groups: allowed.as_deref(), horizontal: ctx.horizontal, scroll_x: ctx.measure.scroll_x_bounds().0 };
                        ctx.step_drag_move(s.reborrow(), d.window_point(), tx, &src)
                    }
                    Phase::Up => {
                        let allowed = ctx.compute_allowed_groups(s.reborrow(), layout, cross_group, group_locked);
                        let src = LayoutDragSource { layout, drop_onto_flags, allowed_groups: allowed.as_deref(), horizontal: ctx.horizontal, scroll_x: ctx.measure.scroll_x_bounds().0 };
                        ctx.refresh_before_up(s.reborrow(), d.cancelled(), d.window_point(), &src);
                        let (effects, commit) = ctx.access(s.reborrow()).commit_pointer_up(d.cancelled(), layout);
                        DragTurnOutcome::settled(effects, commit, true)
                    }
                }
            });
            ctx.finish_drag_turn(s, tx, turn, false, false);
        },
    );
    if long_press_lift {
        target.on_long_press_drag_handler(handler)
    } else {
        target.claims_drag_axis(horizontal).drag_threshold(SLOP).on_drag_handler(handler)
    }
}

#[inline(never)]
fn attach_keyboard_and_a11y(
    mut target: El,
    ctx: &Rc<DragHandlers>,
    item: &Rc<ItemRef>,
    is_kbd_lifted: bool,
    can_move_up: bool,
    can_move_down: bool,
    focus_key: Option<String>,
) -> El {
    target = target.focusable(true);
    let focus_key: Option<Rc<str>> = focus_key.map(Rc::from);

    {
        let ctx = ctx.clone();
        let item = item.clone();
        let focus_key = focus_key.clone();
        target = target.chain_on_key_handler(KeyHandler::from_erased(
            move |mut s: StateAccess<'_>, ev: &KeyEvent, tx: &mut Tx| {
                let effects = ctx.measure.with_confinement_snapshot(|layout, _, cross_group, group_locked| {
                    let lifted_here = ctx.access(s.reborrow()).keyboard_lifted_id() == Some(item.item_id.as_str());
                    let event = if lifted_here {
                        match decode_lifted_key_axis(ev, tx.key_repeat(), ctx.horizontal) {
                            Some(LiftedKey::Step(step)) => Some(SortableEvent::KeyboardStep(step)),
                            Some(LiftedKey::Commit) => Some(SortableEvent::KeyboardCommit),
                            Some(LiftedKey::Cancel) => Some(SortableEvent::Cancel),
                            Some(LiftedKey::PageUp | LiftedKey::PageDown) | None => None,
                        }
                    } else if let Some(step) = direct_arrow_step_axis(
                        ev,
                        ctx.keyboard_mode,
                        tx.focused() == Some(focus_key.as_deref().unwrap_or(&item_key(&ctx.list_key, &item.item_id))),
                        ctx.horizontal,
                    ) {
                        Some(item.direct_move(step))
                    } else if is_lift_trigger(ev, ctx.keyboard_mode, tx.key_repeat()) {
                        Some(SortableEvent::KeyboardLift {
                            item_id: item.item_id.clone(),
                            item_label: item.item_label.clone(),
                            group: item.group_id.clone(),
                            index: item.index,
                        })
                    } else {
                        None
                    }?;
                    let allowed = match &event {
                        SortableEvent::KeyboardStep(_) | SortableEvent::KeyboardCommit => {
                            ctx.compute_allowed_groups(s.reborrow(), layout, cross_group, group_locked)
                        }
                        SortableEvent::KeyboardDirectMove { .. } => allowed_groups_for(
                            StateView::Erased(s.as_state_ref()),
                            layout,
                            Confinement { from_group: item.group_id.as_deref(), cross_group, group_locked },
                            std::slice::from_ref(&item.item_id),
                            ctx.can_move.as_ref(),
                        ),
                        _ => None,
                    };
                    Some(
                        ctx.access(s.reborrow())
                            .step_with_confinement(event, layout, ctx.labels.as_ref(), allowed.as_deref()),
                    )
                });
                let Some(effects) = effects else { return false };
                let override_pair = focus_key.as_deref().map(|fk| (item.item_id.as_str(), fk));
                ctx.apply_effects_with_focus(s, effects, tx, false, override_pair);
                true
            },
        ));
    }

    if is_kbd_lifted {
        target = attach_blur_cancel(target, ctx, item);
    }

    for (step, can_step, action, label_kind) in [
        (KeyboardStep::Up, can_move_up, "move-up", SortableLabel::MoveUp),
        (KeyboardStep::Down, can_move_down, "move-down", SortableLabel::MoveDown),
    ] {
        if !can_step {
            continue;
        }
        let label = resolve_label(ctx.labels.as_ref(), label_kind);
        let ctx = ctx.clone();
        let item = item.clone();
        let focus_key = focus_key.clone();
        target = target.a11y_action_handler(
            action,
            label,
            TxHandler::from_erased(move |mut s: StateAccess<'_>, tx: &mut Tx| {
                let effects = ctx.measure.with_confinement_snapshot(|layout, _, cross_group, group_locked| {
                    let allowed = allowed_groups_for(
                        StateView::Erased(s.as_state_ref()),
                        layout,
                        Confinement { from_group: item.group_id.as_deref(), cross_group, group_locked },
                        std::slice::from_ref(&item.item_id),
                        ctx.can_move.as_ref(),
                    );
                    ctx.access(s.reborrow()).step_with_confinement(
                        item.direct_move(step),
                        layout,
                        ctx.labels.as_ref(),
                        allowed.as_deref(),
                    )
                });
                let override_pair = focus_key.as_deref().map(|fk| (item.item_id.as_str(), fk));
                ctx.apply_effects_with_focus(s, effects, tx, false, override_pair);
            }),
        );
    }

    target
}

/// Attaches the lost-release pointer guard to an item slot while any pointer drag is held.
pub(crate) fn wire_handle_slot_guard(slot: El, access: &StateLens, measure: &Rc<SortableMeasure>) -> El {
    let state = access.clone();
    let measure = measure.clone();
    slot.on_pointer_move_local_handler(PointerHandler::from_erased(
        move |s: StateAccess<'_>, p: PointerEvent, tx: &mut Tx| {
            let st = state(s);
            let before = st.is_held();
            st.observe_pointer([p.window_x, p.window_y]);
            if before && !st.is_held() {
                measure.reset_scroll_resync();
                tx.animated();
            } else {
                tx.live_only();
            }
        },
    ))
}

/// Builds a [`SortableHandle`] binder for a [`SortableItem::with_handle`](super::SortableItem::with_handle)
/// item, attaching pointer drag capture, keyboard reorder handlers, focus, focus ring, and
/// AccessKit custom actions strictly onto the bound handle element.
#[inline(never)]
pub(crate) fn build_item_handle(bind: ItemBindCtx<'_>, border_focus: Color) -> SortableHandle {
    let ctx = build_drag_handlers(&bind);
    let (can_move_up, can_move_down) = (bind.can_move_up, bind.can_move_down);
    let draggable = bind.draggable;
    let is_kbd_lifted = bind.is_kbd_lifted;
    let keyboard_mode = bind.keyboard_mode;
    let item = Rc::new(ItemRef {
        group_id: bind.group_id,
        index: bind.index,
        item_id: bind.item_id,
        item_label: bind.item_label,
        drag_ids: bind.drag_ids,
    });

    SortableHandle::new(move |mut handle: El| {
        let focus_key = match handle.key_ref() {
            Some(existing) if !existing.is_empty() => existing.to_owned(),
            _ => {
                let default_key = item_handle_key(&ctx.list_key, &item.item_id);
                handle = handle.key(default_key.clone());
                default_key
            }
        };
        if handle.label_ref().is_none() && !item.item_label.trim().is_empty() {
            handle = handle.label(item.item_label.clone());
        }
        if !draggable {
            if keyboard_mode != SortableKeyboardMode::Disabled && is_kbd_lifted {
                handle = attach_blur_cancel(handle, &ctx, &item);
            }
            return handle;
        }
        handle = attach_drag_handler(handle, &ctx, &item, true);
        if keyboard_mode == SortableKeyboardMode::Disabled {
            return handle;
        }
        handle = apply_slot_focus_ring_color(handle, border_focus);
        attach_keyboard_and_a11y(handle, &ctx, &item, is_kbd_lifted, can_move_up, can_move_down, Some(focus_key))
    })
}

#[inline(never)]
fn wire_reorder_target(mut target: El, bind: ItemBindCtx<'_>, host_content: bool) -> El {
    let ctx = build_drag_handlers(&bind);
    let (can_move_up, can_move_down) = (bind.can_move_up, bind.can_move_down);
    let (draggable, held, is_kbd_lifted, keyboard_mode) =
        (bind.draggable, bind.held, bind.is_kbd_lifted, bind.keyboard_mode);
    let item = Rc::new(ItemRef {
        group_id: bind.group_id,
        index: bind.index,
        item_id: bind.item_id,
        item_label: bind.item_label,
        drag_ids: bind.drag_ids,
    });
    let focus_key = if host_content {
        Some(match target.key_ref() {
            Some(existing) if !existing.is_empty() => existing.to_owned(),
            _ => {
                let default_key = host_item_key(&ctx.list_key, &item.item_id);
                target = target.key(default_key.clone());
                default_key
            }
        })
    } else {
        if held {
            target = wire_handle_slot_guard(target, &ctx.state, &ctx.measure);
        }
        None
    };
    if !draggable {
        if keyboard_mode != SortableKeyboardMode::Disabled {
            target = target.focusable(true);
            if is_kbd_lifted {
                target = attach_blur_cancel(target, &ctx, &item);
            }
        }
        return target;
    }
    target = attach_drag_handler(target, &ctx, &item, host_content);
    if keyboard_mode == SortableKeyboardMode::Disabled {
        return target;
    }
    attach_keyboard_and_a11y(target, &ctx, &item, is_kbd_lifted, can_move_up, can_move_down, focus_key)
}

/// Attaches pointer-drag, keyboard lift/move/drop, direct `Alt+Arrow`, blur-cancel, and AccessKit
/// custom-action handlers directly onto a handle-less host-role row's content element so the outer
/// `role("none")` slot stays unfocusable and is never promoted to `Role::Group`.
pub(crate) fn wire_host_content_handlers(content: El, bind: ItemBindCtx<'_>) -> El {
    wire_reorder_target(content, bind, true)
}

/// Attaches pointer-drag, lost-release guard, keyboard lift/move/drop, direct `Alt+Arrow`,
/// blur-cancel, and AccessKit custom-action handlers to one item slot.
pub(crate) fn wire_item_handlers(slot: El, bind: ItemBindCtx<'_>) -> El {
    wire_reorder_target(slot, bind, false)
}
