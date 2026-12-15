//! Pointer-drag, keyboard (per-row when idle, container-owned while keyboard-lifted), focus
//! restoration, and AccessKit custom-action wiring for virtualized
//! [`SortableList`](super::super::SortableList) rows.

use std::collections::HashSet;
use std::rc::Rc;

use rune::machine::Effects;
use rune::{Color, Drag, El, Key, KeyEvent, LiveRegion, Phase, Tx};

use super::super::handlers::{
    DragHandlers, DragTurnOutcome, LiftedKey, alt_arrow_step, decode_lifted_key, is_lift_trigger,
};
use super::super::items::{
    SortableDragPresentation, SortableHandle, apply_slot_focus_ring, apply_slot_focus_ring_color, item_handle_key,
    item_key,
};
use super::super::labels::{SortableLabel, resolve as resolve_label};
use super::super::layout::KeyboardStep;
use super::super::machine::{PointerCommit, SLOP, SortableKeyboardMode, SortablePhase, SortableState};
use super::super::roles::host_item_key;
use super::measure::{VirtualDragSnapshot, multi_move_from_ids};
use super::step::VirtualDragSource;
use super::{RowBuildFn, RowDraggableFn, RowIdFn, RowSelectedFn};
use crate::Kit;

/// Shared handlers and configuration cloned once per virtual list build.
pub(crate) struct VirtualCtx<S: 'static> {
    pub core: DragHandlers<S>,
    pub id_fn: RowIdFn<S>,
    pub build_row: RowBuildFn<S>,
    pub selected: Option<RowSelectedFn<S>>,
    pub draggable: Option<RowDraggableFn<S>>,
    pub omits_container: bool,
}

impl<S: 'static> VirtualCtx<S> {
    #[inline]
    fn access<'a>(&self, s: &'a mut S) -> &'a mut SortableState {
        self.core.access(s)
    }

    fn snapshot(&self, index: usize, item_id: &str) -> VirtualDragSnapshot {
        let (viewport_rect, scroll_offset, max_scroll) = self.core.measure.viewport_snapshot();
        let list_rect = self.core.measure.list_rect_snapshot();
        let dragged_rect = self.core.measure.virtual_measure().item_rect(index, item_id);
        VirtualDragSnapshot { viewport_rect, list_rect, scroll_offset, max_scroll, dragged_rect }
    }

    fn is_move_allowed(&self, s: &mut S) -> bool {
        let Some(pred) = &self.core.can_move else {
            return true;
        };
        let Some((_, ids)) = self.access(s).held_source_and_ids() else {
            return true;
        };
        pred(s, &ids, None)
    }
}

struct VirtualItemRef {
    index: usize,
    item_id: String,
    item_label: String,
    selected: bool,
}

fn resolve_live_index<S>(s: &S, count: usize, hint: usize, item_id: &str, id_fn: &RowIdFn<S>) -> Option<usize> {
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
    let vm = ctx.core.measure.virtual_measure();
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

fn reveal_and_focus_item(list_key: &str, item_id: &str, focus_key: Option<&str>, tx: &mut Tx) {
    let slot_key = item_key(list_key, item_id);
    tx.scroll_into_view(slot_key.clone());
    match focus_key {
        Some(fk) => tx.focus_when_shown_in(slot_key, fk, true),
        None => tx.focus_when_shown(slot_key, true),
    }
}

#[allow(clippy::too_many_arguments)]
fn exec_virtual_direct<S: 'static>(
    s: &mut S,
    ctx: &VirtualCtx<S>,
    item: &VirtualItemRef,
    live_index: usize,
    count: usize,
    up: bool,
    focus_key: Option<&str>,
    tx: &mut Tx,
) {
    if ctx.core.can_move.as_ref().is_some_and(|pred| !pred(s, std::slice::from_ref(&item.item_id), None)) {
        return;
    }
    let next_index = if up { live_index.saturating_sub(1) } else { (live_index + 1).min(count.saturating_sub(1)) };
    if let Some((mv, msg)) = ctx.access(s).keyboard_direct_virtual(
        item.item_id.clone(),
        item.item_label.clone(),
        live_index,
        next_index,
        count,
        ctx.core.labels.as_ref(),
    ) {
        ctx.core.emit_move(s, mv, tx);
        reveal_and_focus_item(&ctx.core.list_key, &item.item_id, focus_key, tx);
        tx.announce(msg, LiveRegion::Polite);
    }
}

/// Handles keyboard input while a virtual list row is keyboard-lifted.
fn handle_lifted_key<S: 'static>(s: &mut S, ev: &KeyEvent, ctx: &VirtualCtx<S>, tx: &mut Tx) -> bool {
    let current_index = match ctx.access(s).phase() {
        SortablePhase::KeyboardLifted { target, .. } => target.index,
        _ => return false,
    };
    let vm = ctx.core.measure.virtual_measure();
    let count = vm.count();
    let max_idx = count.saturating_sub(1);

    let next_index = match decode_lifted_key(ev, tx.key_repeat()) {
        Some(LiftedKey::Step(KeyboardStep::Up)) => current_index.saturating_sub(1),
        Some(LiftedKey::Step(KeyboardStep::Down)) => (current_index + 1).min(max_idx),
        Some(LiftedKey::Step(KeyboardStep::Start)) => 0,
        Some(LiftedKey::Step(KeyboardStep::End)) => max_idx,
        Some(LiftedKey::PageUp) => {
            let (vr, ..) = ctx.core.measure.viewport_snapshot();
            current_index.saturating_sub(vm.page_step(vr.map(|r| r[3])))
        }
        Some(LiftedKey::PageDown) => {
            let (vr, ..) = ctx.core.measure.viewport_snapshot();
            current_index.saturating_add(vm.page_step(vr.map(|r| r[3]))).min(max_idx)
        }
        Some(LiftedKey::Cancel) => {
            vm.clear_suppress_blur_cancel();
            if let Some((item_id, msg)) = ctx.access(s).keyboard_cancel_virtual(ctx.core.labels.as_ref()) {
                let fk = vm.take_lifted_focus_key(&item_id);
                reveal_and_focus_item(&ctx.core.list_key, &item_id, fk.as_deref(), tx);
                tx.announce(msg, LiveRegion::Polite);
            }
            return true;
        }
        Some(LiftedKey::Commit) => {
            vm.clear_suppress_blur_cancel();
            if !ctx.is_move_allowed(s) {
                if let Some((item_id, msg)) = ctx.access(s).keyboard_cancel_virtual(ctx.core.labels.as_ref()) {
                    let fk = vm.take_lifted_focus_key(&item_id);
                    reveal_and_focus_item(&ctx.core.list_key, &item_id, fk.as_deref(), tx);
                    tx.announce(msg, LiveRegion::Polite);
                }
                return true;
            }
            if let Some((item_id, maybe_mv, msg)) =
                ctx.access(s).keyboard_commit_virtual(count, ctx.core.labels.as_ref())
            {
                if let Some(mv) = maybe_mv {
                    ctx.core.emit_move(s, mv, tx);
                }
                let fk = vm.take_lifted_focus_key(&item_id);
                reveal_and_focus_item(&ctx.core.list_key, &item_id, fk.as_deref(), tx);
                tx.announce(msg, LiveRegion::Polite);
            }
            return true;
        }
        None => return false,
    };

    if count == 0 || !ctx.is_move_allowed(s) {
        return true;
    }
    if let Some((next_target, msg)) = ctx.access(s).keyboard_step_virtual(next_index, count, ctx.core.labels.as_ref()) {
        let reveal_idx = next_target.gap.min(count - 1);
        let reveal_id = (ctx.id_fn)(s, reveal_idx);
        let reveal_slot_key = item_key(&ctx.core.list_key, &reveal_id);
        tx.scroll_into_view(reveal_slot_key.clone());
        if ctx.omits_container {
            // Transfer focus onto the revealed target row inside the list as it mounts so offscreen
            // jumps never lose focus to outside focus rescue, and ignore transient rescue during
            // the scroll-mount transition frames.
            vm.set_suppress_blur_cancel_until(rune::runtime_commit_generation().saturating_add(2));
            tx.focus_when_shown(reveal_slot_key, true);
        }
        tx.announce(msg, LiveRegion::Polite);
    }
    true
}

fn resync_virtual_drag_on_scroll<S: 'static>(s: &mut S, tx: &mut Tx, ctx: &VirtualCtx<S>) {
    let Some((from_index, item_id)) = (match ctx.access(s).phase() {
        SortablePhase::PointerDragging { from_index, item_id, .. } => Some((*from_index, item_id.clone())),
        _ => None,
    }) else {
        ctx.core.measure.reset_scroll_resync();
        tx.live_only();
        return;
    };
    let vm = ctx.core.measure.virtual_measure();
    let allowed = ctx.is_move_allowed(s);
    let src = VirtualDragSource { snap: ctx.snapshot(from_index, &item_id), vm, allowed };
    ctx.core.resync_pointer_drag_on_scroll(s, tx, &src, true);
}

/// Attaches container-level scroll-resync (while pointer-dragging) and focus, lifted keyboard
/// handling, and blur cancellation (while keyboard-lifted) so offscreen scrolls and jumps survive
/// unmounting of the original row with zero idle overhead.
pub(crate) fn wire_virtual_container_handlers<S: 'static>(
    mut list: El,
    ctx: &Rc<VirtualCtx<S>>,
    is_kbd_lifted: bool,
    is_pointer_dragging: bool,
    k: &Kit,
) -> El {
    if is_pointer_dragging {
        let ctx = ctx.clone();
        list = list.chain_on_drawn_layout_tx(move |s: &mut S, rect, tx: &mut Tx| {
            ctx.core.measure.refresh_clamped_ghost_if_resized();
            let moved = ctx.core.measure.note_list_drawn_rect(rect);
            let pending = ctx.core.measure.take_scroll_resync_pending();
            if !moved && !pending {
                tx.live_only();
                return;
            }
            resync_virtual_drag_on_scroll(s, tx, &ctx);
        });
    }
    if !is_kbd_lifted || ctx.core.keyboard_mode == SortableKeyboardMode::Disabled {
        return list;
    }
    if ctx.omits_container {
        // Keep the transparent role("none") wrapper non-focusable (no Role::Group promotion) and
        // avoid key_layer (which would trap Tab inside the list). Bubbling chain_on_key handles
        // lifted keys from any mounted host item/handle while Tab cancels and exits normally.
        let ctx_key = ctx.clone();
        list = list.chain_on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
            if ctx_key.access(s).keyboard_lifted_id().is_none() {
                return false;
            }
            if ev.key == Key::Tab {
                let vm = ctx_key.core.measure.virtual_measure();
                vm.clear_suppress_blur_cancel();
                if let Some((_, msg)) = ctx_key.access(s).keyboard_cancel_virtual(ctx_key.core.labels.as_ref()) {
                    vm.clear_lifted_focus_key();
                    tx.announce(msg, LiveRegion::Polite);
                }
                return false;
            }
            handle_lifted_key(s, ev, &ctx_key, tx)
        });
        let ctx_focus = ctx.clone();
        return list.chain_on_focus_within_change(move |s: &mut S, focused_within, tx: &mut Tx| {
            let vm = ctx_focus.core.measure.virtual_measure();
            if focused_within {
                vm.clear_suppress_blur_cancel();
                return;
            }
            if ctx_focus.access(s).keyboard_lifted_id().is_none() {
                return;
            }
            if rune::runtime_commit_generation() <= vm.suppress_blur_cancel_until() {
                return;
            }
            if let Some((_, msg)) = ctx_focus.access(s).keyboard_cancel_virtual(ctx_focus.core.labels.as_ref()) {
                vm.clear_lifted_focus_key();
                tx.announce(msg, LiveRegion::Polite);
            }
        });
    }
    list = apply_slot_focus_ring(list.focusable(true), k);
    {
        let ctx = ctx.clone();
        list = list.on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| handle_lifted_key(s, ev, &ctx, tx));
    }
    {
        let ctx = ctx.clone();
        list = list.on_focus_change(move |s: &mut S, focused, tx: &mut Tx| {
            if focused || ctx.access(s).keyboard_lifted_id().is_none() {
                return;
            }
            if let Some((_, msg)) = ctx.access(s).keyboard_cancel_virtual(ctx.core.labels.as_ref()) {
                ctx.core.measure.virtual_measure().clear_lifted_focus_key();
                tx.announce(msg, LiveRegion::Polite);
            }
        });
    }
    list
}

/// Attaches a post-paint scroll-resync observer to a virtual row slot while a pointer drag is active.
pub(crate) fn wire_virtual_slot_scroll_resync<S: 'static>(slot: El, ctx: &Rc<VirtualCtx<S>>) -> El {
    let ctx = ctx.clone();
    slot.chain_on_drawn_layout_tx(move |s: &mut S, _, tx: &mut Tx| {
        if !ctx.core.measure.take_scroll_resync_pending() {
            tx.live_only();
            return;
        }
        resync_virtual_drag_on_scroll(s, tx, &ctx);
    })
}

/// Attaches only the lost-release pointer guard to a virtual row slot while a drag is held.
pub(crate) fn wire_virtual_handle_slot_guard<S: 'static>(slot: El, ctx: &Rc<VirtualCtx<S>>) -> El {
    let ctx = ctx.clone();
    slot.on_pointer_move_local(move |s: &mut S, p, tx: &mut Tx| {
        let st = ctx.access(s);
        let before = st.is_held();
        st.observe_pointer([p.window_x, p.window_y]);
        if before && !st.is_held() {
            ctx.core.measure.reset_scroll_resync();
            let vm = ctx.core.measure.virtual_measure();
            vm.clear_drag_indices();
            vm.clear_drag_content();
            tx.animated();
        } else {
            tx.live_only();
        }
    })
}

fn attach_virtual_keyboard_and_a11y<S: 'static>(
    mut target: El,
    ctx: &Rc<VirtualCtx<S>>,
    item: &Rc<VirtualItemRef>,
    index: usize,
    count: usize,
    can_move_row: bool,
    focus_key: Option<String>,
) -> El {
    target = target.focusable(true);
    let focus_key: Option<Rc<str>> = focus_key.map(Rc::from);

    {
        let ctx = ctx.clone();
        let item = item.clone();
        let focus_key = focus_key.clone();
        target = target.chain_on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
            if ctx.access(s).keyboard_lifted_id().is_some() {
                if ev.key == Key::Tab && ctx.omits_container {
                    let vm = ctx.core.measure.virtual_measure();
                    vm.clear_suppress_blur_cancel();
                    if let Some((_, msg)) = ctx.access(s).keyboard_cancel_virtual(ctx.core.labels.as_ref()) {
                        vm.clear_lifted_focus_key();
                        tx.announce(msg, LiveRegion::Polite);
                    }
                    return false;
                }
                return handle_lifted_key(s, ev, &ctx, tx);
            }
            let count = ctx.core.measure.virtual_measure().count();
            let Some(live_index) = resolve_live_index(s, count, item.index, &item.item_id, &ctx.id_fn) else {
                return false;
            };
            if ctx.draggable.as_ref().is_some_and(|p| !p(s, live_index)) {
                return false;
            }
            if let Some(step) = alt_arrow_step(ev) {
                exec_virtual_direct(
                    s,
                    &ctx,
                    &item,
                    live_index,
                    count,
                    step == KeyboardStep::Up,
                    focus_key.as_deref(),
                    tx,
                );
                return true;
            }
            if is_lift_trigger(ev, ctx.core.keyboard_mode, tx.key_repeat()) {
                let msg = ctx.access(s).keyboard_lift_virtual(
                    item.item_id.clone(),
                    item.item_label.clone(),
                    live_index,
                    count,
                    ctx.core.labels.as_ref(),
                );
                ctx.core.measure.virtual_measure().set_lifted_focus_key(&item.item_id, focus_key.as_deref());
                if !ctx.omits_container {
                    tx.focus(ctx.core.list_key.clone(), true);
                }
                tx.announce(msg, LiveRegion::Polite);
                return true;
            }
            false
        });
    }

    for (up, action, label_kind) in
        [(true, "move-up", SortableLabel::MoveUp), (false, "move-down", SortableLabel::MoveDown)]
    {
        let can_step = can_move_row && (if up { index > 0 } else { index + 1 < count });
        if !can_step {
            continue;
        }
        let label = resolve_label(ctx.core.labels.as_ref(), label_kind);
        let ctx = ctx.clone();
        let item = item.clone();
        let focus_key = focus_key.clone();
        target = target.a11y_action(action, label, move |s: &mut S, tx: &mut Tx| {
            let count = ctx.core.measure.virtual_measure().count();
            let Some(live_index) = resolve_live_index(s, count, item.index, &item.item_id, &ctx.id_fn) else {
                return;
            };
            if ctx.draggable.as_ref().is_some_and(|p| !p(s, live_index)) {
                return;
            }
            exec_virtual_direct(s, &ctx, &item, live_index, count, up, focus_key.as_deref(), tx);
        });
    }

    target
}

/// Builds a [`SortableHandle`] binder for one mounted virtual row's dedicated drag handle.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_virtual_item_handle<S: 'static>(
    ctx: &Rc<VirtualCtx<S>>,
    index: usize,
    count: usize,
    item_id: String,
    item_label: String,
    selected: bool,
    draggable: bool,
    can_move_row: bool,
    border_focus: Color,
) -> SortableHandle {
    let ctx = ctx.clone();
    let item = Rc::new(VirtualItemRef { index, item_id, item_label, selected });
    SortableHandle::new(move |mut handle: El| {
        let focus_key = match handle.key_ref() {
            Some(existing) if !existing.is_empty() => existing.to_owned(),
            _ => {
                let default_key = item_handle_key(&ctx.core.list_key, &item.item_id);
                handle = handle.key(default_key.clone());
                default_key
            }
        };
        if handle.label_ref().is_none() && !item.item_label.trim().is_empty() {
            handle = handle.label(item.item_label.clone());
        }
        if !draggable {
            return handle;
        }
        {
            let ctx = ctx.clone();
            let item = item.clone();
            handle = handle.claims_drag_axis(false).drag_threshold(SLOP).on_drag(
                move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
                    handle_virtual_drag(s, d, tx, &ctx, &item, true);
                },
            );
        }
        if ctx.core.keyboard_mode == SortableKeyboardMode::Disabled {
            return handle;
        }
        handle = apply_slot_focus_ring_color(handle, border_focus);
        attach_virtual_keyboard_and_a11y(handle, &ctx, &item, index, count, can_move_row, Some(focus_key))
    })
}

/// Attaches pointer-drag, idle per-row keyboard lift / `Alt+Arrow` direct moves, and AccessKit
/// custom actions directly onto a handle-less host-role virtual row's content element.
#[allow(clippy::too_many_arguments)]
pub(crate) fn wire_virtual_host_content_handlers<S: 'static>(
    mut content: El,
    ctx: &Rc<VirtualCtx<S>>,
    index: usize,
    count: usize,
    item_id: String,
    item_label: String,
    selected: bool,
    draggable: bool,
    can_move_row: bool,
) -> El {
    let item = Rc::new(VirtualItemRef { index, item_id, item_label, selected });
    let focus_key = match content.key_ref() {
        Some(existing) if !existing.is_empty() => existing.to_owned(),
        _ => {
            let default_key = host_item_key(&ctx.core.list_key, &item.item_id);
            content = content.key(default_key.clone());
            default_key
        }
    };
    if !draggable {
        if ctx.core.keyboard_mode != SortableKeyboardMode::Disabled {
            content = content.focusable(true);
        }
        return content;
    }
    {
        let ctx = ctx.clone();
        let item = item.clone();
        content = content.claims_drag_axis(false).drag_threshold(SLOP).on_drag(
            move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
                handle_virtual_drag(s, d, tx, &ctx, &item, true);
            },
        );
    }
    if ctx.core.keyboard_mode == SortableKeyboardMode::Disabled {
        return content;
    }
    attach_virtual_keyboard_and_a11y(content, ctx, &item, index, count, can_move_row, Some(focus_key))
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
    is_pointer_dragging: bool,
    can_move_row: bool,
) -> El {
    let item = Rc::new(VirtualItemRef { index, item_id, item_label, selected });

    if is_pointer_dragging {
        slot = wire_virtual_slot_scroll_resync(slot, ctx);
    }

    if held {
        slot = wire_virtual_handle_slot_guard(slot, ctx);
    }

    if !draggable {
        if ctx.core.keyboard_mode != SortableKeyboardMode::Disabled {
            slot = slot.focusable(true);
        }
        return slot;
    }

    {
        let ctx = ctx.clone();
        let item = item.clone();
        slot =
            slot.claims_drag_axis(false).drag_threshold(SLOP).on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
                handle_virtual_drag(s, d, tx, &ctx, &item, false);
            });
    }

    if ctx.core.keyboard_mode == SortableKeyboardMode::Disabled {
        return slot;
    }

    attach_virtual_keyboard_and_a11y(slot, ctx, &item, index, count, can_move_row, None)
}

fn handle_virtual_drag<S: 'static>(
    s: &mut S,
    d: &mut Drag,
    tx: &mut Tx,
    ctx: &VirtualCtx<S>,
    item: &VirtualItemRef,
    use_item_rect_grab: bool,
) {
    let vm = ctx.core.measure.virtual_measure();
    let count = vm.count();
    let turn = match d.phase {
        Phase::Down => {
            ctx.core.measure.reset_scroll_resync();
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
            let wp = d.window_point();
            let grab_offset = if use_item_rect_grab {
                match snap.dragged_rect {
                    Some(r) if r[2] > 0.0 && r[3] > 0.0 => [wp[0] - r[0], wp[1] - r[1]],
                    _ => [d.start_x, d.start_y],
                }
            } else {
                [d.start_x, d.start_y]
            };
            st.begin_pointer_down(
                item.item_id.clone(),
                item.item_label.clone(),
                None,
                live_index,
                wp,
                grab_offset,
                snap.dragged_rect,
                snap.scroll_offset,
            );
            if let Some((indices, ids)) = multi {
                st.set_pressed_drag_ids(&ids);
                vm.set_drag_indices(indices);
            } else {
                vm.clear_drag_indices();
            }
            DragTurnOutcome {
                effects: Effects::none(),
                commit: PointerCommit::None,
                started_drag: false,
                visual_changed: !was_held,
                animate_move: false,
            }
        }
        Phase::Move => {
            let allowed = ctx.is_move_allowed(s);
            let src = VirtualDragSource { snap: ctx.snapshot(item.index, &item.item_id), vm, allowed };
            ctx.core.step_drag_move(s, d.window_point(), tx, &src)
        }
        Phase::Up => {
            let allowed = ctx.is_move_allowed(s);
            let src = VirtualDragSource { snap: ctx.snapshot(item.index, &item.item_id), vm, allowed };
            ctx.core.refresh_before_up(s, d.cancelled(), d.window_point(), &src);
            let multi_query = {
                let st = ctx.access(s);
                if !d.cancelled() && st.drop_onto_target().is_none() && st.dragging_ids().len() > 1 {
                    st.target().map(|t| (t.gap, st.dragging_ids().to_vec()))
                } else {
                    None
                }
            };
            let multi_resolved =
                multi_query.map(|(gap, ids)| multi_move_from_ids(s, count, gap, &ids, ctx.id_fn.as_ref()));
            let (effects, commit) = ctx
                .access(s)
                .finish_pointer_up(d.cancelled(), |target, _| multi_resolved.unwrap_or((target.index, true)));
            vm.clear_drag_indices();
            vm.clear_drag_content();
            DragTurnOutcome { effects, commit, started_drag: false, visual_changed: true, animate_move: false }
        }
    };

    if turn.started_drag
        && matches!(ctx.core.presentation, SortableDragPresentation::Ghost { .. } | SortableDragPresentation::Lift)
        && !vm.has_cached_drag_content(&item.item_id)
        && let Some(idx) = resolve_live_index(s, count, item.index, &item.item_id, &ctx.id_fn)
    {
        let built_item = (ctx.build_row)(s, idx);
        let (drag_el, is_custom) = match (ctx.core.presentation, built_item.ghost) {
            (SortableDragPresentation::Ghost { .. }, Some(custom)) => (custom.into_el(), true),
            _ => (built_item.content.into_el(SortableHandle::inert()), false),
        };
        vm.cache_drag_content(&item.item_id, drag_el, is_custom);
    }

    ctx.core.finish_drag_turn(s, tx, turn, true, true);
}
