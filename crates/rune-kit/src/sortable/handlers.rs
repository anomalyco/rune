//! Pointer-drag, keyboard, focus, and AccessKit custom-action wiring for
//! [`SortableList`](super::SortableList).

use std::rc::Rc;

use rune::{Drag, El, Key, KeyEvent, LiveRegion, Phase, Tx};

use super::auto_scroll::{can_auto_scroll, can_auto_scroll_axis, compute_auto_scroll_axis};
use super::labels::{LabelsFn, SortableLabel, resolve as resolve_label};
use super::layout::{KeyboardStep, SortableLayout, can_step_from};
use super::list::{SortableDragPresentation, group_key, item_key};
use super::machine::{
    PointerCommit, SLOP, SortableDropOnto, SortableEffect, SortableEvent, SortableKeyboardMode,
    SortableMove, SortableMultiMove, SortablePhase, SortableReveal, SortableState,
};
use super::measure::SortableMeasure;

pub(crate) type StateAccess<S> = Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut SortableState>;
pub(crate) type MoveHandler<S> = Rc<dyn Fn(&mut S, SortableMove, &mut Tx)>;
pub(crate) type MultiMoveHandler<S> = Rc<dyn Fn(&mut S, SortableMultiMove, &mut Tx)>;
pub(crate) type DropOntoHandler<S> = Rc<dyn Fn(&mut S, SortableDropOnto, &mut Tx)>;
pub(crate) type CanDropOntoFn<S> = Rc<dyn Fn(&S, &[String], &str) -> bool>;
pub(crate) type DragStartHandler<S> = Rc<dyn Fn(&mut S, &mut Tx)>;

pub(crate) struct ItemBindCtx<'a, S: 'static> {
    pub list_key: &'a str,
    pub group_id: Option<String>,
    pub index: usize,
    pub item_id: String,
    pub item_label: String,
    pub drag_ids: Option<Rc<Vec<String>>>,
    pub draggable: bool,
    pub held: bool,
    pub is_kbd_lifted: bool,
    pub keyboard_mode: SortableKeyboardMode,
    pub presentation: SortableDragPresentation,
    pub access: &'a StateAccess<S>,
    pub on_move: &'a Option<MoveHandler<S>>,
    pub on_move_multi: &'a Option<MultiMoveHandler<S>>,
    pub on_drop_onto: &'a Option<DropOntoHandler<S>>,
    pub can_drop_onto: &'a Option<CanDropOntoFn<S>>,
    pub on_drag_start: &'a Option<DragStartHandler<S>>,
    pub labels: &'a Option<LabelsFn>,
    pub measure: &'a Rc<SortableMeasure>,
    pub scroll_key: &'a Option<String>,
    pub static_layout: &'a SortableLayout,
}

/// Handles shared by every handler on one item slot, cloned once into an `Rc` instead of nine
/// times per closure.
struct ItemCtx<S: 'static> {
    list_key: String,
    state: StateAccess<S>,
    on_move: Option<MoveHandler<S>>,
    on_move_multi: Option<MultiMoveHandler<S>>,
    on_drop_onto: Option<DropOntoHandler<S>>,
    can_drop_onto: Option<CanDropOntoFn<S>>,
    on_drag_start: Option<DragStartHandler<S>>,
    labels: Option<LabelsFn>,
    measure: Rc<SortableMeasure>,
    scroll_key: Option<String>,
    presentation: SortableDragPresentation,
    keyboard_mode: SortableKeyboardMode,
}

impl<S: 'static> ItemCtx<S> {
    /// Applies the item's bound state lens.
    fn access<'a>(&self, s: &'a mut S) -> &'a mut SortableState {
        (self.state)(s)
    }
}

/// The one item a slot's handlers act on.
struct ItemRef {
    group_id: Option<String>,
    index: usize,
    item_id: String,
    item_label: String,
    drag_ids: Option<Rc<Vec<String>>>,
}

/// Attaches pointer-drag, lost-release guard, keyboard lift/move/drop, direct `Alt+Arrow`,
/// blur-cancel, and AccessKit custom-action handlers to one item slot.
pub(crate) fn wire_item_handlers<S: 'static>(mut slot: El, bind: ItemBindCtx<'_, S>) -> El {
    let ItemBindCtx {
        list_key,
        group_id,
        index,
        item_id,
        item_label,
        drag_ids,
        draggable,
        held,
        is_kbd_lifted,
        keyboard_mode,
        presentation,
        access,
        on_move,
        on_move_multi,
        on_drop_onto,
        can_drop_onto,
        on_drag_start,
        labels,
        measure,
        scroll_key,
        static_layout,
    } = bind;

    let item = Rc::new(ItemRef { group_id, index, item_id, item_label, drag_ids });
    let ctx = Rc::new(ItemCtx {
        list_key: list_key.to_owned(),
        state: access.clone(),
        on_move: on_move.clone(),
        on_move_multi: on_move_multi.clone(),
        on_drop_onto: on_drop_onto.clone(),
        can_drop_onto: can_drop_onto.clone(),
        on_drag_start: on_drag_start.clone(),
        labels: labels.clone(),
        measure: measure.clone(),
        scroll_key: scroll_key.clone(),
        presentation,
        keyboard_mode,
    });

    // Lost-release pointer guard while held.
    if held {
        let ctx = ctx.clone();
        slot = slot.on_pointer_move_local(move |s: &mut S, p, tx: &mut Tx| {
            let before = ctx.access(s).is_held();
            ctx.measure.with_snapshot(|layout| {
                let _ = ctx.access(s).step(
                    SortableEvent::ObservePointer { point: [p.window_x, p.window_y] },
                    layout,
                );
            });
            if before && !ctx.access(s).is_held() {
                tx.animated();
            } else {
                tx.live_only();
            }
        });
    }

    if !draggable {
        if keyboard_mode != SortableKeyboardMode::Disabled {
            slot = slot.focusable(true);
            if is_kbd_lifted {
                let ctx = ctx.clone();
                let item = item.clone();
                slot = slot.on_focus_change(move |s: &mut S, focused, tx: &mut Tx| {
                    if focused || ctx.access(s).keyboard_lifted_id() != Some(item.item_id.as_str())
                    {
                        return;
                    }
                    let effects = ctx.measure.with_snapshot(|layout| {
                        ctx.access(s).step_with_labels(
                            SortableEvent::Cancel,
                            layout,
                            ctx.labels.as_ref(),
                        )
                    });
                    apply_effects(s, effects, &ctx, tx);
                });
            }
        }
        return slot;
    }

    // Pointer drag handler (mixed-height midpoints + display-frame-paced edge auto-scroll).
    // Claim vertical drags from pressable descendants (e.g. whole-row on_press/on_double_press)
    // once pointer travel passes SLOP so clicks/double-clicks stay with the child while vertical
    // drags reorder the slot without requiring a dedicated grip handle.
    {
        let ctx = ctx.clone();
        let item = item.clone();
        slot = slot
            .claims_drag_axis(false)
            .drag_threshold(SLOP)
            .on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
            let (effects, commit, started_drag, visual_changed, animate_move) =
                ctx.measure.with_drag_snapshot(|layout, drop_onto_flags| match d.phase {
                    Phase::Down => {
                        let st = ctx.access(s);
                        let was_held = st.is_held();
                        let fx = st.step_with_labels(
                            SortableEvent::PointerDown {
                                item_id: item.item_id.clone(),
                                item_label: item.item_label.clone(),
                                group: item.group_id.clone(),
                                index: item.index,
                                point: d.window_point(),
                                grab_offset: [d.start_x, d.start_y],
                            },
                            layout,
                            ctx.labels.as_ref(),
                        );
                        if let Some(ids) = &item.drag_ids {
                            st.set_pressed_drag_ids(ids);
                        }
                        (fx, PointerCommit::None, false, !was_held, false)
                    }
                    Phase::Move => {
                        let point = d.window_point();
                        let (was_pressed, prev_active, prev_target, prev_drop_onto, fx) = {
                            let st = ctx.access(s);
                            let was_pressed = matches!(st.phase(), SortablePhase::Pressed { .. });
                            let prev_active = st.is_active();
                            let prev_target = st.target().cloned();
                            let prev_drop_onto = st.drop_onto_target().map(str::to_owned);
                            let (scroll_x, max_scroll_x) = ctx.measure.scroll_x_bounds();
                            let outside_x = st.is_outside_cancel_x(point[0]);
                            let in_v_edge = layout.viewport_rect.is_some_and(|vr| {
                                can_auto_scroll(
                                    st.auto_scroll_config(),
                                    point[1],
                                    vr,
                                    layout.scroll_offset,
                                    layout.max_scroll,
                                )
                            });
                            let in_h_edge = layout.viewport_rect.is_some_and(|vr| {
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
                            let fx = st.step_pointer_move_with_drop_onto(
                                point,
                                dt_secs,
                                tx.drag_repeat(),
                                layout,
                                drop_onto_flags,
                            );
                            if !prev_active && st.is_active() && in_edge {
                                let _clock_dt = st.step_auto_scroll_clock(tx.clock(), true);
                            }
                            if st.is_active()
                                && !outside_x
                                && in_h_edge
                                && let (Some(sk), Some(vr)) =
                                    (&ctx.scroll_key, layout.viewport_rect)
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
                        apply_can_drop_onto(s, &ctx, point, layout);
                        let st = ctx.access(s);
                        let started = was_pressed
                            && matches!(st.phase(), SortablePhase::PointerDragging { .. });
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
                        let point = d.window_point();
                        let refreshed = {
                            let st = ctx.access(s);
                            if !d.cancelled() && st.is_active() {
                                st.refresh_pointer_target(point, layout, drop_onto_flags);
                                true
                            } else {
                                false
                            }
                        };
                        if refreshed {
                            apply_can_drop_onto(s, &ctx, point, layout);
                        }
                        let (fx, commit) = ctx.access(s).commit_pointer_up(d.cancelled(), layout);
                        (fx, commit, false, true, false)
                    }
                });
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
                        apply_effects(s, effects, &ctx, tx);
                    }
                }
                PointerCommit::None => apply_effects(s, effects, &ctx, tx),
            }
            if matches!(ctx.presentation, SortableDragPresentation::Ghost { .. }) {
                ctx.measure.update_ghost_offset(ctx.access(s).ghost_position());
            }
        });
    }

    if keyboard_mode == SortableKeyboardMode::Disabled {
        return slot;
    }

    slot = slot.focusable(true);

    // Keyboard handler (Space/Enter lift-move-drop + Alt+Arrow direct moves).
    {
        let ctx = ctx.clone();
        let item = item.clone();
        slot = slot.on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
            let effects = ctx.measure.with_snapshot(|layout| {
                let st = ctx.access(s);
                let lifted_here = st.keyboard_lifted_id() == Some(item.item_id.as_str());
                let is_space = matches!(&ev.key, Key::Text(t) if t == " ");
                let is_enter = ev.key == Key::Enter;
                let plain = !ev.mods.alt && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.shift;
                let alt_only = ev.mods.alt && !ev.mods.cmd && !ev.mods.ctrl;

                let event = if lifted_here {
                    match &ev.key {
                        Key::Up if !ev.mods.cmd && !ev.mods.ctrl => {
                            Some(SortableEvent::KeyboardStep(KeyboardStep::Up))
                        }
                        Key::Down if !ev.mods.cmd && !ev.mods.ctrl => {
                            Some(SortableEvent::KeyboardStep(KeyboardStep::Down))
                        }
                        Key::Home => Some(SortableEvent::KeyboardStep(KeyboardStep::Start)),
                        Key::End => Some(SortableEvent::KeyboardStep(KeyboardStep::End)),
                        Key::Escape => Some(SortableEvent::Cancel),
                        _ if (is_enter || is_space) && !tx.key_repeat() => {
                            Some(SortableEvent::KeyboardCommit)
                        }
                        _ => None,
                    }
                } else if alt_only && ev.key == Key::Up {
                    Some(SortableEvent::KeyboardDirectMove {
                        item_id: item.item_id.clone(),
                        item_label: item.item_label.clone(),
                        group: item.group_id.clone(),
                        index: item.index,
                        step: KeyboardStep::Up,
                    })
                } else if alt_only && ev.key == Key::Down {
                    Some(SortableEvent::KeyboardDirectMove {
                        item_id: item.item_id.clone(),
                        item_label: item.item_label.clone(),
                        group: item.group_id.clone(),
                        index: item.index,
                        step: KeyboardStep::Down,
                    })
                } else if ctx.keyboard_mode == SortableKeyboardMode::Standard
                    && plain
                    && (is_space || is_enter)
                    && !tx.key_repeat()
                {
                    Some(SortableEvent::KeyboardLift {
                        item_id: item.item_id.clone(),
                        item_label: item.item_label.clone(),
                        group: item.group_id.clone(),
                        index: item.index,
                    })
                } else {
                    None
                };

                event.map(|event| st.step_with_labels(event, layout, ctx.labels.as_ref()))
            });
            let Some(effects) = effects else { return false };
            apply_effects(s, effects, &ctx, tx);
            true
        });
    }

    // Cancel keyboard lift cleanly if focus leaves the lifted item.
    if is_kbd_lifted {
        let ctx = ctx.clone();
        let item = item.clone();
        slot = slot.on_focus_change(move |s: &mut S, focused, tx: &mut Tx| {
            if focused || ctx.access(s).keyboard_lifted_id() != Some(item.item_id.as_str()) {
                return;
            }
            let effects = ctx.measure.with_snapshot(|layout| {
                ctx.access(s).step_with_labels(SortableEvent::Cancel, layout, ctx.labels.as_ref())
            });
            apply_effects(s, effects, &ctx, tx);
        });
    }

    // AccessKit custom actions ("Move up" / "Move down") for screen-reader rotors.
    for (step, action, label_kind) in [
        (KeyboardStep::Up, "move-up", SortableLabel::MoveUp),
        (KeyboardStep::Down, "move-down", SortableLabel::MoveDown),
    ] {
        if !can_step_from(static_layout, item.group_id.as_deref(), item.index, step) {
            continue;
        }
        let label = resolve_label(ctx.labels.as_ref(), label_kind);
        let ctx = ctx.clone();
        let item = item.clone();
        slot = slot.a11y_action(action, label, move |s: &mut S, tx: &mut Tx| {
            let effects = ctx.measure.with_snapshot(|layout| {
                ctx.access(s).step_with_labels(
                    SortableEvent::KeyboardDirectMove {
                        item_id: item.item_id.clone(),
                        item_label: item.item_label.clone(),
                        group: item.group_id.clone(),
                        index: item.index,
                        step,
                    },
                    layout,
                    ctx.labels.as_ref(),
                )
            });
            apply_effects(s, effects, &ctx, tx);
        });
    }

    slot
}

fn apply_can_drop_onto<S: 'static>(
    s: &mut S,
    ctx: &ItemCtx<S>,
    point: [f32; 2],
    layout: &SortableLayout,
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
            ctx.access(s).resolve_gap_only(point, layout);
        }
    }
}

fn apply_effects<S: 'static>(
    s: &mut S,
    effects: rune::machine::Effects<SortableEffect>,
    ctx: &ItemCtx<S>,
    tx: &mut Tx,
) {
    for effect in effects {
        match effect {
            SortableEffect::Commit(mv) => {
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
                let target_key = match reveal {
                    SortableReveal::Item(id) => item_key(&ctx.list_key, &id),
                    SortableReveal::Group(gid) => group_key(&ctx.list_key, &gid),
                };
                tx.scroll_into_view(target_key);
            }
            SortableEffect::Focus(id) => {
                tx.focus(item_key(&ctx.list_key, &id), true);
            }
            SortableEffect::Announce(text) => {
                tx.announce(text, LiveRegion::Polite);
            }
        }
    }
}
