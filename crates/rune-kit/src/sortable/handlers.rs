//! Pointer-drag, keyboard, focus, and AccessKit custom-action wiring for
//! [`SortableList`](super::SortableList).

use std::rc::Rc;

use rune::{Drag, El, Key, KeyEvent, LiveRegion, Phase, Tx};

use super::layout::{KeyboardStep, SortableLayout, can_step_from};
use super::list::{group_key, item_key};
use super::machine::{
    SortableEffect, SortableEvent, SortableKeyboardMode, SortableMove, SortableReveal,
    SortableState,
};
use super::measure::SortableMeasure;

pub(crate) type StateAccess<S> = Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut SortableState>;
pub(crate) type MoveHandler<S> = Rc<dyn Fn(&mut S, SortableMove, &mut Tx)>;

pub(crate) struct ItemBindCtx<'a, S: 'static> {
    pub list_key: &'a str,
    pub group_id: Option<String>,
    pub index: usize,
    pub item_id: String,
    pub item_label: String,
    pub held: bool,
    pub is_kbd_lifted: bool,
    pub keyboard_mode: SortableKeyboardMode,
    pub access: &'a StateAccess<S>,
    pub on_move: &'a Option<MoveHandler<S>>,
    pub measure: &'a Rc<SortableMeasure>,
    pub scroll_key: &'a Option<String>,
    pub static_layout: &'a SortableLayout,
}

/// Attaches pointer-drag, lost-release guard, keyboard lift/move/drop, direct `Alt+Arrow`,
/// blur-cancel, and AccessKit custom-action handlers to one item slot.
pub(crate) fn wire_item_handlers<S: 'static>(mut slot: El, ctx: ItemBindCtx<'_, S>) -> El {
    let list_key = ctx.list_key.to_owned();

    // Lost-release pointer guard while held.
    if ctx.held {
        let acc = ctx.access.clone();
        let meas = ctx.measure.clone();
        slot = slot.on_pointer_move_local(move |s: &mut S, p, tx: &mut Tx| {
            let st = acc(s);
            let before = st.is_held();
            let layout = meas.snapshot();
            let _ = st.step(
                SortableEvent::ObservePointer { point: [p.window_x, p.window_y] },
                &layout,
            );
            if before && !st.is_held() {
                tx.animated();
            } else {
                tx.live_only();
            }
        });
    }

    // Pointer drag handler (mixed-height midpoints + edge auto-scroll).
    {
        let acc = ctx.access.clone();
        let on_move = ctx.on_move.clone();
        let meas = ctx.measure.clone();
        let lk = list_key.clone();
        let sk = ctx.scroll_key.clone();
        let gid = ctx.group_id.clone();
        let iid = ctx.item_id.clone();
        let ilabel = ctx.item_label.clone();
        let index = ctx.index;

        slot = slot.on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
            let layout = meas.snapshot();
            let (effects, visual_changed) = match d.phase {
                Phase::Down => {
                    let was_held = acc(s).is_held();
                    let fx = acc(s).step(
                        SortableEvent::PointerDown {
                            item_id: iid.clone(),
                            item_label: ilabel.clone(),
                            group: gid.clone(),
                            index,
                            point: d.window_point(),
                            grab_offset: [d.start_x, d.start_y],
                        },
                        &layout,
                    );
                    (fx, !was_held)
                }
                Phase::Move => {
                    let st = acc(s);
                    let prev_active = st.is_active();
                    let prev_target = st.target().cloned();
                    let dt_secs = if tx.drag_repeat() {
                        st.auto_scroll_config().interval.as_secs_f32()
                    } else {
                        1.0 / 60.0
                    };
                    let fx = st.step(
                        SortableEvent::PointerMove {
                            point: d.window_point(),
                            dt_secs,
                            repeat: tx.drag_repeat(),
                        },
                        &layout,
                    );
                    let changed = prev_active != st.is_active() || prev_target.as_ref() != st.target();
                    (fx, changed)
                }
                Phase::Up => {
                    let st = acc(s);
                    if !d.cancelled() && st.is_active() {
                        let _ = st.step(
                            SortableEvent::PointerMove {
                                point: d.window_point(),
                                dt_secs: 0.0,
                                repeat: false,
                            },
                            &layout,
                        );
                    }
                    let fx = st.step(SortableEvent::PointerUp { cancelled: d.cancelled() }, &layout);
                    (fx, true)
                }
            };
            if !visual_changed {
                tx.live_only();
            }
            apply_effects(s, effects, &on_move, &meas, &lk, &sk, tx);
        });
    }

    if ctx.keyboard_mode == SortableKeyboardMode::Disabled {
        return slot;
    }

    slot = slot.focusable(true);

    // Keyboard handler (Space/Enter lift-move-drop + Alt+Arrow direct moves).
    {
        let mode = ctx.keyboard_mode;
        let acc = ctx.access.clone();
        let on_move = ctx.on_move.clone();
        let meas = ctx.measure.clone();
        let lk = list_key.clone();
        let sk = ctx.scroll_key.clone();
        let gid = ctx.group_id.clone();
        let iid = ctx.item_id.clone();
        let ilabel = ctx.item_label.clone();
        let index = ctx.index;

        slot = slot.on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
            let layout = meas.snapshot();
            let st = acc(s);
            let lifted_here = st.keyboard_lifted_id() == Some(iid.as_str());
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
                    item_id: iid.clone(),
                    item_label: ilabel.clone(),
                    group: gid.clone(),
                    index,
                    step: KeyboardStep::Up,
                })
            } else if alt_only && ev.key == Key::Down {
                Some(SortableEvent::KeyboardDirectMove {
                    item_id: iid.clone(),
                    item_label: ilabel.clone(),
                    group: gid.clone(),
                    index,
                    step: KeyboardStep::Down,
                })
            } else if mode == SortableKeyboardMode::Standard
                && plain
                && (is_space || is_enter)
                && !tx.key_repeat()
            {
                Some(SortableEvent::KeyboardLift {
                    item_id: iid.clone(),
                    item_label: ilabel.clone(),
                    group: gid.clone(),
                    index,
                })
            } else {
                None
            };

            let Some(event) = event else { return false };
            let effects = st.step(event, &layout);
            apply_effects(s, effects, &on_move, &meas, &lk, &sk, tx);
            true
        });
    }

    // Cancel keyboard lift cleanly if focus leaves the lifted item.
    if ctx.is_kbd_lifted {
        let acc = ctx.access.clone();
        let on_move = ctx.on_move.clone();
        let meas = ctx.measure.clone();
        let lk = list_key.clone();
        let sk = ctx.scroll_key.clone();
        let iid = ctx.item_id.clone();
        slot = slot.on_focus_change(move |s: &mut S, focused, tx: &mut Tx| {
            if !focused && acc(s).keyboard_lifted_id() == Some(iid.as_str()) {
                let layout = meas.snapshot();
                let effects = acc(s).step(SortableEvent::Cancel, &layout);
                apply_effects(s, effects, &on_move, &meas, &lk, &sk, tx);
            }
        });
    }

    // AccessKit custom actions ("Move up" / "Move down") for screen-reader rotors.
    if can_step_from(ctx.static_layout, ctx.group_id.as_deref(), ctx.index, KeyboardStep::Up) {
        let acc = ctx.access.clone();
        let on_move = ctx.on_move.clone();
        let meas = ctx.measure.clone();
        let lk = list_key.clone();
        let sk = ctx.scroll_key.clone();
        let gid = ctx.group_id.clone();
        let iid = ctx.item_id.clone();
        let ilabel = ctx.item_label.clone();
        let index = ctx.index;
        slot = slot.a11y_action("move-up", "Move up", move |s: &mut S, tx: &mut Tx| {
            let layout = meas.snapshot();
            let effects = acc(s).step(
                SortableEvent::KeyboardDirectMove {
                    item_id: iid.clone(),
                    item_label: ilabel.clone(),
                    group: gid.clone(),
                    index,
                    step: KeyboardStep::Up,
                },
                &layout,
            );
            apply_effects(s, effects, &on_move, &meas, &lk, &sk, tx);
        });
    }

    if can_step_from(ctx.static_layout, ctx.group_id.as_deref(), ctx.index, KeyboardStep::Down) {
        let acc = ctx.access.clone();
        let on_move = ctx.on_move.clone();
        let meas = ctx.measure.clone();
        let lk = list_key;
        let sk = ctx.scroll_key.clone();
        let gid = ctx.group_id;
        let iid = ctx.item_id;
        let ilabel = ctx.item_label;
        let index = ctx.index;
        slot = slot.a11y_action("move-down", "Move down", move |s: &mut S, tx: &mut Tx| {
            let layout = meas.snapshot();
            let effects = acc(s).step(
                SortableEvent::KeyboardDirectMove {
                    item_id: iid.clone(),
                    item_label: ilabel.clone(),
                    group: gid.clone(),
                    index,
                    step: KeyboardStep::Down,
                },
                &layout,
            );
            apply_effects(s, effects, &on_move, &meas, &lk, &sk, tx);
        });
    }

    slot
}

fn apply_effects<S: 'static>(
    s: &mut S,
    effects: rune::machine::Effects<SortableEffect>,
    on_move: &Option<MoveHandler<S>>,
    measure: &Rc<SortableMeasure>,
    list_key: &str,
    scroll_key: &Option<String>,
    tx: &mut Tx,
) {
    for effect in effects {
        match effect {
            SortableEffect::Commit(mv) => {
                if let Some(handler) = on_move {
                    handler(s, mv, tx);
                }
            }
            SortableEffect::ScrollTo(y) => {
                if let Some(sk) = scroll_key {
                    measure.set_scroll_y(y);
                    tx.scroll_to_instant(sk.clone(), 0.0, y);
                }
            }
            SortableEffect::DragRepeatAfter(delay) => {
                tx.drag_repeat_after(delay);
            }
            SortableEffect::ScrollIntoView(reveal) => {
                let target_key = match reveal {
                    SortableReveal::Item(id) => item_key(list_key, &id),
                    SortableReveal::Group(gid) => group_key(list_key, &gid),
                };
                tx.scroll_into_view(target_key);
            }
            SortableEffect::Focus(id) => {
                tx.focus(item_key(list_key, &id), true);
            }
            SortableEffect::Announce(text) => {
                tx.announce(text, LiveRegion::Polite);
            }
        }
    }
}
