//! Pointer-drag, keyboard (per-row when idle, container-owned while keyboard-lifted), focus
//! restoration, and AccessKit custom-action wiring for virtualized
//! [`SortableList`](super::super::SortableList) rows.

use std::collections::HashSet;
use std::rc::Rc;

use rune::{Drag, El, Key, KeyEvent, LiveRegion, Phase, Tx};

use super::super::auto_scroll::{can_auto_scroll, can_auto_scroll_axis, compute_auto_scroll_axis};
use super::super::handlers::{
    CanDropOntoFn, DragStartHandler, DropOntoHandler, MoveHandler, MultiMoveHandler, StateAccess,
};
use super::super::items::{SortableDragPresentation, apply_slot_focus_ring, item_key};
use super::super::labels::{LabelsFn, SortableLabel, resolve as resolve_label};
use super::super::machine::{
    PointerCommit, SLOP, SortableEffect, SortableKeyboardMode, SortableMove, SortableMultiMove,
    SortablePhase, SortableState,
};
use super::super::measure::SortableMeasure;
use super::measure::{VirtualDragSnapshot, multi_move_from_ids};
use super::{RowBuildFn, RowDraggableFn, RowIdFn, RowSelectedFn};
use crate::Kit;

/// Shared handlers and configuration cloned once per virtual list build.
pub(crate) struct VirtualCtx<S: 'static> {
    pub list_key: String,
    pub state: StateAccess<S>,
    pub id_fn: RowIdFn<S>,
    pub build_row: RowBuildFn<S>,
    pub selected: Option<RowSelectedFn<S>>,
    pub draggable: Option<RowDraggableFn<S>>,
    pub on_move: Option<MoveHandler<S>>,
    pub on_move_multi: Option<MultiMoveHandler<S>>,
    pub on_drop_onto: Option<DropOntoHandler<S>>,
    pub can_drop_onto: Option<CanDropOntoFn<S>>,
    pub on_drag_start: Option<DragStartHandler<S>>,
    pub labels: Option<LabelsFn>,
    pub measure: Rc<SortableMeasure>,
    pub scroll_key: Option<String>,
    pub presentation: SortableDragPresentation,
    pub keyboard_mode: SortableKeyboardMode,
}

impl<S: 'static> VirtualCtx<S> {
    #[inline]
    fn access<'a>(&self, s: &'a mut S) -> &'a mut SortableState {
        (self.state)(s)
    }

    fn snapshot(&self, index: usize, item_id: &str) -> VirtualDragSnapshot {
        let (viewport_rect, scroll_offset, max_scroll) = self.measure.viewport_snapshot();
        let dragged_rect = self.measure.virtual_measure().item_rect(index, item_id);
        VirtualDragSnapshot { viewport_rect, scroll_offset, max_scroll, dragged_rect }
    }
}

struct VirtualItemRef {
    index: usize,
    item_id: String,
    item_label: String,
    selected: bool,
}

fn resolve_live_index<S>(
    s: &S,
    count: usize,
    hint: usize,
    item_id: &str,
    id_fn: &RowIdFn<S>,
) -> Option<usize> {
    if hint < count && id_fn(s, hint) == item_id {
        return Some(hint);
    }
    (0..count).find(|&i| id_fn(s, i) == item_id)
}

fn collect_virtual_selected<S>(
    s: &S,
    count: usize,
    pressed_index: usize,
    item_selected: bool,
    ctx: &VirtualCtx<S>,
) -> Option<(Vec<usize>, Vec<String>)> {
    let pred_selected = ctx.selected.as_ref().is_some_and(|p| p(s, pressed_index));
    if !item_selected && !pred_selected {
        return None;
    }
    let vm = ctx.measure.virtual_measure();
    let (indices, ids) = if let Some(pred) = &ctx.selected {
        let mut indices = Vec::new();
        let mut ids: Vec<String> = Vec::new();
        let mut seen: Option<HashSet<String>> = None;
        for i in 0..count {
            if !pred(s, i) && !(item_selected && i == pressed_index) {
                continue;
            }
            if ctx.draggable.as_ref().is_some_and(|d| !d(s, i)) {
                continue;
            }
            let id = (ctx.id_fn)(s, i).into_owned();
            if !vm.is_mounted_item_draggable(i, &id) {
                continue;
            }
            let unique = if let Some(set) = &mut seen {
                set.insert(id.clone())
            } else if ids.iter().any(|existing| existing == &id) {
                false
            } else {
                if ids.len() >= 15 {
                    let mut set: HashSet<String> = ids.iter().cloned().collect();
                    set.insert(id.clone());
                    seen = Some(set);
                }
                true
            };
            if unique {
                indices.push(i);
                ids.push(id);
            }
        }
        (indices, ids)
    } else {
        vm.selected_mounted_where(|i| ctx.draggable.as_ref().is_none_or(|d| d(s, i)))
    };
    (ids.len() > 1).then_some((indices, ids))
}

fn emit_move<S: 'static>(s: &mut S, mv: SortableMove, ctx: &VirtualCtx<S>, tx: &mut Tx) {
    if let Some(handler) = &ctx.on_move_multi {
        handler(
            s,
            SortableMultiMove {
                item_ids: vec![mv.item_id],
                to_group: mv.to_group,
                to_index: mv.to_index,
            },
            tx,
        );
    } else if let Some(handler) = &ctx.on_move {
        handler(s, mv, tx);
    }
}

fn reveal_and_focus_item(list_key: &str, item_id: &str, tx: &mut Tx) {
    let key = item_key(list_key, item_id);
    tx.scroll_into_view(key.clone());
    tx.focus_when_shown(key, true);
}

/// Handles keyboard input while a virtual list row is keyboard-lifted.
fn handle_lifted_key<S: 'static>(
    s: &mut S,
    ev: &KeyEvent,
    ctx: &VirtualCtx<S>,
    tx: &mut Tx,
) -> bool {
    let current_index = match ctx.access(s).phase() {
        SortablePhase::KeyboardLifted { target, .. } => target.index,
        _ => return false,
    };
    let vm = ctx.measure.virtual_measure();
    let count = vm.count();
    let is_space = matches!(&ev.key, Key::Text(t) if t == " ");
    let is_enter = ev.key == Key::Enter;
    let no_cmd_ctrl = !ev.mods.cmd && !ev.mods.ctrl;

    let step_index = match &ev.key {
        Key::Up if no_cmd_ctrl => Some(current_index.saturating_sub(1)),
        Key::Down if no_cmd_ctrl => Some((current_index + 1).min(count.saturating_sub(1))),
        Key::PageUp if no_cmd_ctrl => {
            let (vr, ..) = ctx.measure.viewport_snapshot();
            let page = vm.page_step(vr.map(|r| r[3]));
            Some(current_index.saturating_sub(page))
        }
        Key::PageDown if no_cmd_ctrl => {
            let (vr, ..) = ctx.measure.viewport_snapshot();
            let page = vm.page_step(vr.map(|r| r[3]));
            Some(current_index.saturating_add(page).min(count.saturating_sub(1)))
        }
        Key::Home => Some(0),
        Key::End => Some(count.saturating_sub(1)),
        Key::Escape => {
            if let Some((item_id, msg)) = ctx.access(s).keyboard_cancel_virtual(ctx.labels.as_ref())
            {
                reveal_and_focus_item(&ctx.list_key, &item_id, tx);
                tx.announce(msg, LiveRegion::Polite);
            }
            return true;
        }
        _ if (is_enter || is_space) && !tx.key_repeat() => {
            if let Some((item_id, maybe_mv, msg)) =
                ctx.access(s).keyboard_commit_virtual(count, ctx.labels.as_ref())
            {
                if let Some(mv) = maybe_mv {
                    emit_move(s, mv, ctx, tx);
                }
                reveal_and_focus_item(&ctx.list_key, &item_id, tx);
                tx.announce(msg, LiveRegion::Polite);
            }
            return true;
        }
        _ => None,
    };

    let Some(next_index) = step_index else {
        return false;
    };
    if count == 0 {
        return true;
    }
    if let Some((next_target, msg)) =
        ctx.access(s).keyboard_step_virtual(next_index, count, ctx.labels.as_ref())
    {
        let reveal_idx = next_target.gap.min(count - 1);
        let reveal_id = (ctx.id_fn)(s, reveal_idx);
        tx.scroll_into_view(item_key(&ctx.list_key, &reveal_id));
        tx.announce(msg, LiveRegion::Polite);
    }
    true
}

/// Attaches container-level focus, lifted keyboard handling, and blur cancellation while a virtual
/// row is keyboard-lifted so offscreen jumps (`PageUp`/`PageDown`/`Home`/`End`/arrows past the
/// mounted window) survive unmounting of the original row.
///
/// When idle, the container is **not** focusable so inline controls inside rows stay directly
/// Tab-reachable without an extra stop.
pub(crate) fn wire_virtual_container_handlers<S: 'static>(
    mut list: El,
    ctx: &Rc<VirtualCtx<S>>,
    is_kbd_lifted: bool,
    k: &Kit,
) -> El {
    if !is_kbd_lifted || ctx.keyboard_mode == SortableKeyboardMode::Disabled {
        return list;
    }
    list = apply_slot_focus_ring(list.focusable(true), k);
    {
        let ctx = ctx.clone();
        list = list.on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
            handle_lifted_key(s, ev, &ctx, tx)
        });
    }
    {
        let ctx = ctx.clone();
        list = list.on_focus_change(move |s: &mut S, focused, tx: &mut Tx| {
            if focused || ctx.access(s).keyboard_lifted_id().is_none() {
                return;
            }
            if let Some((_, msg)) = ctx.access(s).keyboard_cancel_virtual(ctx.labels.as_ref()) {
                tx.announce(msg, LiveRegion::Polite);
            }
        });
    }
    list
}

/// Attaches pointer-drag, lost-release guard, idle per-row keyboard lift / `Alt+Arrow` direct
/// moves, and AccessKit custom actions to one mounted virtual row slot.
#[allow(clippy::too_many_arguments)]
pub(crate) fn wire_virtual_item_handlers<S: 'static>(
    mut slot: El,
    ctx: &Rc<VirtualCtx<S>>,
    index: usize,
    count: usize,
    item_id: String,
    item_label: String,
    selected: bool,
    draggable: bool,
    held: bool,
) -> El {
    let item = Rc::new(VirtualItemRef { index, item_id, item_label, selected });

    // Lost-release pointer guard while held.
    if held {
        let ctx = ctx.clone();
        slot = slot.on_pointer_move_local(move |s: &mut S, p, tx: &mut Tx| {
            let st = ctx.access(s);
            let before = st.is_held();
            st.observe_pointer_virtual([p.window_x, p.window_y]);
            if before && !st.is_held() {
                ctx.measure.virtual_measure().clear_drag_indices();
                ctx.measure.virtual_measure().clear_drag_content();
                tx.animated();
            } else {
                tx.live_only();
            }
        });
    }

    if !draggable {
        if ctx.keyboard_mode != SortableKeyboardMode::Disabled {
            slot = slot.focusable(true);
        }
        return slot;
    }

    // Pointer drag handler (virtual-window midpoints + display-frame-paced edge auto-scroll).
    // Claim vertical drags from pressable descendants (e.g. whole-row on_press/on_double_press)
    // once pointer travel passes SLOP so clicks/double-clicks stay with the child while vertical
    // drags reorder the slot.
    {
        let ctx = ctx.clone();
        let item = item.clone();
        slot = slot
            .claims_drag_axis(false)
            .drag_threshold(SLOP)
            .on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
                handle_virtual_drag(s, d, tx, &ctx, &item);
            });
    }

    if ctx.keyboard_mode == SortableKeyboardMode::Disabled {
        return slot;
    }

    slot = slot.focusable(true);

    // Per-row keyboard handler: lifts focus to the list container on Space/Enter, performs direct
    // Alt+Arrow moves, and delegates already-lifted keys if delivered before focus transfers.
    {
        let ctx = ctx.clone();
        let item = item.clone();
        slot = slot.on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
            let lifted_here = ctx.access(s).keyboard_lifted_id() == Some(item.item_id.as_str());
            if lifted_here {
                return handle_lifted_key(s, ev, &ctx, tx);
            }
            let count = ctx.measure.virtual_measure().count();
            let Some(live_index) =
                resolve_live_index(s, count, item.index, &item.item_id, &ctx.id_fn)
            else {
                return false;
            };
            if ctx.draggable.as_ref().is_some_and(|p| !p(s, live_index)) {
                return false;
            }
            let is_space = matches!(&ev.key, Key::Text(t) if t == " ");
            let is_enter = ev.key == Key::Enter;
            let plain = !ev.mods.alt && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.shift;
            let alt_only = ev.mods.alt && !ev.mods.cmd && !ev.mods.ctrl;

            if alt_only && (ev.key == Key::Up || ev.key == Key::Down) {
                let next_index = if ev.key == Key::Up {
                    live_index.saturating_sub(1)
                } else {
                    (live_index + 1).min(count.saturating_sub(1))
                };
                if let Some((mv, msg)) = ctx.access(s).keyboard_direct_virtual(
                    item.item_id.clone(),
                    item.item_label.clone(),
                    live_index,
                    next_index,
                    count,
                    ctx.labels.as_ref(),
                ) {
                    emit_move(s, mv, &ctx, tx);
                    reveal_and_focus_item(&ctx.list_key, &item.item_id, tx);
                    tx.announce(msg, LiveRegion::Polite);
                }
                return true;
            }

            if ctx.keyboard_mode == SortableKeyboardMode::Standard
                && plain
                && (is_space || is_enter)
                && !tx.key_repeat()
            {
                let msg = ctx.access(s).keyboard_lift_virtual(
                    item.item_id.clone(),
                    item.item_label.clone(),
                    live_index,
                    count,
                    ctx.labels.as_ref(),
                );
                tx.focus(ctx.list_key.clone(), true);
                tx.announce(msg, LiveRegion::Polite);
                return true;
            }
            false
        });
    }

    // AccessKit custom actions ("Move up" / "Move down") for screen-reader rotors.
    for (up, action, label_kind) in [
        (true, "move-up", SortableLabel::MoveUp),
        (false, "move-down", SortableLabel::MoveDown),
    ] {
        let can_step = if up { index > 0 } else { index + 1 < count };
        if !can_step {
            continue;
        }
        let label = resolve_label(ctx.labels.as_ref(), label_kind);
        let ctx = ctx.clone();
        let item = item.clone();
        slot = slot.a11y_action(action, label, move |s: &mut S, tx: &mut Tx| {
            let count = ctx.measure.virtual_measure().count();
            let Some(live_index) =
                resolve_live_index(s, count, item.index, &item.item_id, &ctx.id_fn)
            else {
                return;
            };
            if ctx.draggable.as_ref().is_some_and(|p| !p(s, live_index)) {
                return;
            }
            let next_index = if up {
                live_index.saturating_sub(1)
            } else {
                (live_index + 1).min(count.saturating_sub(1))
            };
            if let Some((mv, msg)) = ctx.access(s).keyboard_direct_virtual(
                item.item_id.clone(),
                item.item_label.clone(),
                live_index,
                next_index,
                count,
                ctx.labels.as_ref(),
            ) {
                emit_move(s, mv, &ctx, tx);
                reveal_and_focus_item(&ctx.list_key, &item.item_id, tx);
                tx.announce(msg, LiveRegion::Polite);
            }
        });
    }

    slot
}

fn handle_virtual_drag<S: 'static>(
    s: &mut S,
    d: &mut Drag,
    tx: &mut Tx,
    ctx: &VirtualCtx<S>,
    item: &VirtualItemRef,
) {
    let vm = ctx.measure.virtual_measure();
    let count = vm.count();
    let (effects, commit, started_drag, visual_changed, animate_move) = match d.phase {
        Phase::Down => {
            let live_index = resolve_live_index(s, count, item.index, &item.item_id, &ctx.id_fn)
                .unwrap_or_else(|| item.index.min(count.saturating_sub(1)));
            if ctx.draggable.as_ref().is_some_and(|p| !p(s, live_index)) {
                tx.live_only();
                return;
            }
            let multi = collect_virtual_selected(s, count, live_index, item.selected, ctx);
            let snap = ctx.snapshot(live_index, &item.item_id);
            let st = ctx.access(s);
            let was_held = st.is_held();
            st.pointer_down_virtual(
                item.item_id.clone(),
                item.item_label.clone(),
                live_index,
                d.window_point(),
                [d.start_x, d.start_y],
                snap.dragged_rect,
                snap.scroll_offset,
            );
            if let Some((indices, ids)) = multi {
                st.set_pressed_drag_ids(&ids);
                vm.set_drag_indices(indices);
            } else {
                vm.clear_drag_indices();
            }
            (rune::machine::Effects::none(), PointerCommit::None, false, !was_held, false)
        }
        Phase::Move => {
            let snap = ctx.snapshot(item.index, &item.item_id);
            let point = d.window_point();
            let (was_pressed, prev_active, prev_target, prev_drop_onto, fx) = {
                let (scroll_x, max_scroll_x) = ctx.measure.scroll_x_bounds();
                let st = ctx.access(s);
                let was_pressed = matches!(st.phase(), SortablePhase::Pressed { .. });
                let prev_active = st.is_active();
                let prev_target = st.target().cloned();
                let prev_drop_onto = st.drop_onto_target().map(str::to_owned);
                let outside_x = st.is_outside_cancel_x(point[0]);
                let in_v_edge = snap.viewport_rect.is_some_and(|vr| {
                    can_auto_scroll(
                        st.auto_scroll_config(),
                        point[1],
                        vr,
                        snap.scroll_offset,
                        snap.max_scroll,
                    )
                });
                let in_h_edge = snap.viewport_rect.is_some_and(|vr| {
                    can_auto_scroll_axis(
                        st.auto_scroll_config(),
                        point[0],
                        vr[0],
                        vr[2],
                        scroll_x,
                        max_scroll_x,
                    )
                });
                let in_edge = !outside_x && (in_v_edge || in_h_edge);
                let dt_secs = if prev_active && in_edge {
                    st.step_auto_scroll_clock(tx.clock(), true)
                } else {
                    let _clock_dt = st.step_auto_scroll_clock(tx.clock(), false);
                    0.0
                };
                let fx = st.step_pointer_move_virtual(
                    point,
                    dt_secs,
                    tx.drag_repeat(),
                    snap,
                    |from_index, primary_id, dragged_ids, py| {
                        vm.resolve_drag_target(
                            from_index,
                            primary_id,
                            dragged_ids,
                            snap.viewport_rect,
                            py,
                            true,
                        )
                    },
                );
                if !prev_active && st.is_active() && in_edge {
                    let _clock_dt = st.step_auto_scroll_clock(tx.clock(), true);
                }
                if st.is_active()
                    && !outside_x
                    && in_h_edge
                    && let (Some(sk), Some(vr)) = (&ctx.scroll_key, snap.viewport_rect)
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
                            ctx.measure.set_scroll_x(x_step.next_offset);
                            tx.scroll_to_x(sk.clone(), x_step.next_offset);
                            tx.drag_repeat_after(x_step.repeat_after);
                        }
                    } else {
                        tx.drag_repeat_after(st.auto_scroll_config().interval);
                    }
                }
                (was_pressed, prev_active, prev_target, prev_drop_onto, fx)
            };
            apply_virtual_can_drop_onto(s, ctx, snap, point[1]);
            let st = ctx.access(s);
            let started =
                was_pressed && matches!(st.phase(), SortablePhase::PointerDragging { .. });
            let is_lift = matches!(ctx.presentation, SortableDragPresentation::Lift);
            let changed = if is_lift {
                prev_active || st.is_active()
            } else {
                prev_active != st.is_active()
                    || prev_target.as_ref() != st.target()
                    || prev_drop_onto.as_deref() != st.drop_onto_target()
            };
            (fx, PointerCommit::None, started, changed, is_lift && st.is_active())
        }
        Phase::Up => {
            let snap = ctx.snapshot(item.index, &item.item_id);
            let point = d.window_point();
            let refreshed = {
                let st = ctx.access(s);
                if !d.cancelled() && st.is_active() {
                    st.refresh_pointer_target_virtual(
                        point,
                        snap,
                        |from_index, primary_id, dragged_ids, py| {
                            vm.resolve_drag_target(
                                from_index,
                                primary_id,
                                dragged_ids,
                                snap.viewport_rect,
                                py,
                                true,
                            )
                        },
                    );
                    true
                } else {
                    false
                }
            };
            if refreshed {
                apply_virtual_can_drop_onto(s, ctx, snap, point[1]);
            }
            let multi_query = {
                let st = ctx.access(s);
                if !d.cancelled()
                    && st.drop_onto_target().is_none()
                    && st.dragging_ids().len() > 1
                {
                    st.target().map(|t| (t.gap, st.dragging_ids().to_vec()))
                } else {
                    None
                }
            };
            let multi_resolved = multi_query
                .map(|(gap, ids)| multi_move_from_ids(s, count, gap, &ids, ctx.id_fn.as_ref()));
            let (fx, commit) = ctx.access(s).commit_pointer_up_virtual(d.cancelled(), multi_resolved);
            vm.clear_drag_indices();
            vm.clear_drag_content();
            (fx, commit, false, true, false)
        }
    };

    if started_drag
        && matches!(
            ctx.presentation,
            SortableDragPresentation::Ghost { .. } | SortableDragPresentation::Lift
        )
        && !vm.has_cached_drag_content(&item.item_id)
        && let Some(idx) = resolve_live_index(s, count, item.index, &item.item_id, &ctx.id_fn)
    {
        vm.cache_drag_content(&item.item_id, (ctx.build_row)(s, idx).content);
    }

    if animate_move {
        tx.animated();
    } else if !visual_changed {
        tx.live_only();
    }
    if started_drag && let Some(handler) = &ctx.on_drag_start {
        handler(s, tx);
    }
    match commit {
        PointerCommit::DropOnto(onto) => {
            if let Some(handler) = &ctx.on_drop_onto {
                handler(s, onto, tx);
            }
        }
        PointerCommit::Move(multi) => {
            if let Some(handler) = &ctx.on_move_multi {
                handler(s, multi, tx);
            } else {
                apply_virtual_effects(s, effects, ctx, tx);
            }
        }
        PointerCommit::None => apply_virtual_effects(s, effects, ctx, tx),
    }
    if matches!(
        ctx.presentation,
        SortableDragPresentation::Ghost { .. } | SortableDragPresentation::Lift
    ) {
        ctx.measure.update_ghost_offset(ctx.access(s).ghost_position());
    }
}

fn apply_virtual_can_drop_onto<S: 'static>(
    s: &mut S,
    ctx: &VirtualCtx<S>,
    snap: VirtualDragSnapshot,
    point_y: f32,
) {
    let Some(pred) = &ctx.can_drop_onto else {
        return;
    };
    let candidate = {
        let st = ctx.access(s);
        st.take_drop_onto_candidate().map(|cand| (cand, st.dragging_ids().to_vec()))
    };
    if let Some((cand, dragged_ids)) = candidate {
        if pred(s, &dragged_ids, &cand.target_id) {
            ctx.access(s).restore_drop_onto_candidate(cand);
        } else {
            let vm = ctx.measure.virtual_measure();
            ctx.access(s).resolve_gap_only_virtual(
                point_y,
                |from_index, primary_id, dragged_ids, py| {
                    vm.resolve_drag_target(
                        from_index,
                        primary_id,
                        dragged_ids,
                        snap.viewport_rect,
                        py,
                        false,
                    )
                },
            );
        }
    }
}

fn apply_virtual_effects<S: 'static>(
    s: &mut S,
    effects: rune::machine::Effects<SortableEffect>,
    ctx: &VirtualCtx<S>,
    tx: &mut Tx,
) {
    for effect in effects {
        match effect {
            SortableEffect::Commit(mv) => emit_move(s, mv, ctx, tx),
            SortableEffect::ScrollTo(y) => {
                if let Some(sk) = &ctx.scroll_key {
                    ctx.measure.set_scroll_y(y);
                    tx.scroll_to_y(sk.clone(), y);
                }
            }
            SortableEffect::DragRepeatAfter(delay) => {
                tx.drag_repeat_after(delay);
            }
            SortableEffect::ScrollIntoView(reveal) => {
                if let super::super::machine::SortableReveal::Item(id) = reveal {
                    tx.scroll_into_view(item_key(&ctx.list_key, &id));
                }
            }
            SortableEffect::Focus(id) => {
                tx.focus_when_shown(item_key(&ctx.list_key, &id), true);
            }
            SortableEffect::Announce(text) => {
                tx.announce(text, LiveRegion::Polite);
            }
        }
    }
}
