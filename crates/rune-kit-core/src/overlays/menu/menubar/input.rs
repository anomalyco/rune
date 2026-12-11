use std::rc::Rc;

use rune::{El, Key, KeyEvent, Picked, PointerButton, PointerEvent, PointerPress, Tx, el};

use super::{MenubarShared, OpenChangeFn, focus_slot_menu};
use crate::headless;
use crate::overlays::menu::access_key::{EnabledSlot, handle_menubar_activation_key};
use crate::overlays::menu::{AnyState, Bind, HoverFn, KeyFn, plain, submenu_arrows};

type PressFn = Rc<dyn Fn(&mut AnyState, &mut Tx)>;
type SecondaryPressFn = Rc<dyn Fn(&mut AnyState, PointerPress, &mut Tx)>;
type AnyPressFn = Rc<dyn Fn(&mut AnyState, PointerButton, PointerEvent, &mut Tx)>;
type PickStackFn = Rc<dyn Fn(&mut AnyState, Vec<Picked>, &mut Tx)>;

/// State-type-erased handler binder for [`Menubar::on_open_change_tx`](super::Menubar::on_open_change_tx), matching [`super::super::wiring::SubToggle`]
/// so [`Menubar`](super::Menubar) stays non-generic over app state.
#[derive(Clone)]
pub(super) struct ChangeBind {
    pub(super) set: OpenChangeFn,
    press: Rc<dyn Fn(El, PressFn) -> El>,
    secondary: Rc<dyn Fn(El, SecondaryPressFn) -> El>,
    middle: Rc<dyn Fn(El, PressFn) -> El>,
    hover: Bind<HoverFn>,
    pub(super) key: Bind<KeyFn>,
    key_layer: Bind<KeyFn>,
    pub(super) menu_bar_key: Bind<KeyFn>,
    escape: Rc<dyn Fn(El, PressFn) -> El>,
    any_press: Rc<dyn Fn(El, AnyPressFn) -> El>,
    elements_at: Rc<dyn Fn(&mut Tx, f32, f32, PickStackFn)>,
    elements_at_in: Rc<dyn Fn(&mut Tx, String, f32, f32, PickStackFn)>,
}

impl ChangeBind {
    pub(super) fn new<S: 'static>(f: impl Fn(&mut S, Option<&str>, &mut Tx) + 'static) -> Self {
        Self {
            set: Rc::new(move |s: &mut AnyState, open, tx| {
                if let Some(s) = s.downcast_mut::<S>() { f(s, open, tx); }
            }),
            press: Rc::new(|e, h| e.on_press(move |s: &mut S, tx: &mut Tx| h(s as &mut AnyState, tx))),
            secondary: Rc::new(|e, h| e.on_secondary_press(move |s: &mut S, p, tx| h(s as &mut AnyState, p, tx))),
            middle: Rc::new(|e, h| e.on_middle_press(move |s: &mut S, tx: &mut Tx| h(s as &mut AnyState, tx))),
            hover: Rc::new(|e, h| e.on_hover_change(move |s: &mut S, inside, tx| h(s as &mut AnyState, inside, tx))),
            key: Rc::new(|e, h| e.on_key(move |s: &mut S, ev, tx| h(s as &mut AnyState, ev, tx))),
            key_layer: Rc::new(|e, h| e.key_layer(move |s: &mut S, ev, tx| h(s as &mut AnyState, ev, tx))),
            menu_bar_key: Rc::new(|e, h| e.on_menu_bar_key(move |s: &mut S, ev, tx| h(s as &mut AnyState, ev, tx))),
            escape: Rc::new(|e, h| e.on_escape(move |s: &mut S, tx| h(s as &mut AnyState, tx))),
            any_press: Rc::new(|e, h| e.on_any_press(move |s: &mut S, b, p, tx| h(s as &mut AnyState, b, p, tx))),
            elements_at: Rc::new(|tx, x, y, h| {
                tx.elements_at(x, y, move |s: &mut S, stack, tx| h(s as &mut AnyState, stack, tx));
            }),
            elements_at_in: Rc::new(|tx, within, x, y, h| {
                tx.elements_at_in(within, x, y, move |s: &mut S, stack, tx| h(s as &mut AnyState, stack, tx));
            }),
        }
    }
}

/// Wraps around `count` enabled slots when stepping forward or backward; returns `None` when
/// there is no distinct sibling to move to.
fn step_enabled(count: usize, current: usize, forward: bool) -> Option<usize> {
    if count <= 1 || current >= count {
        return None;
    }
    let step = if forward { crate::list_nav::NavStep::Down } else { crate::list_nav::NavStep::Up };
    headless::RovingFocus::horizontal().wrap(true).active(Some(current)).step(step, count, |_| false)
}

fn dismiss_scrim(
    s: &mut AnyState,
    tx: &mut Tx,
    shared: &MenubarShared,
    set: &OpenChangeFn,
    explicit_focus_return: bool,
) {
    shared.live_open.set(None);
    shared.close_submenus(s, tx);
    set(s, None, tx);
    tx.set_keyboard_cues(false);
    tx.clear_menu_return_focus();
    if tx.keyboard_focus_only() && !explicit_focus_return {
        tx.blur();
    }
}

fn dismiss_escape(
    s: &mut AnyState,
    tx: &mut Tx,
    shared: &MenubarShared,
    set: &OpenChangeFn,
    return_to: &str,
) {
    // Close the innermost open controlled submenu first; otherwise close the menu and return
    // focus to its configured focus-return target (or menubar trigger) with a keyboard ring.
    if !shared.close_innermost_submenu(s, tx) {
        shared.live_open.set(None);
        set(s, None, tx);
        tx.return_focus(return_to.to_owned(), true);
    }
}

fn path_has_segment(path: &str, segment: &str) -> bool {
    path.split('/').any(|part| part == segment)
}

pub(super) fn wire_trigger(
    mut trigger: El,
    info: EnabledSlot,
    return_to: String,
    idx: usize,
    shared: &Rc<MenubarShared>,
    bind: &ChangeBind,
) -> El {
    let is_open = shared.live_open.get() == Some(idx);
    let press_info = info.clone();
    let press_shared = shared.clone();
    let press_set = bind.set.clone();
    trigger = (bind.press)(
        trigger.press_on_down().preserve_focus_on_press(true),
        Rc::new(move |s: &mut AnyState, tx: &mut Tx| {
            let ring = tx.by_keys();
            if !ring { tx.set_keyboard_cues(false); tx.clear_menu_return_focus(); }
            if is_open {
                if press_shared.live_open.replace(None).is_some() {
                    press_shared.close_submenus(s, tx);
                    press_set(s, None, tx);
                    let target = press_shared.active_return_to().unwrap_or_else(|| return_to.clone());
                    tx.return_focus(target, ring);
                } else {
                    tx.live_only();
                }
            } else if press_shared.live_open.replace(Some(idx)) != Some(idx) {
                press_shared.close_submenus(s, tx);
                press_set(s, Some(&press_info.key), tx);
                focus_slot_menu(tx, &press_info, ring, false);
            } else {
                tx.live_only();
            }
        }),
    );

    // Always attach `on_hover_change` so a trigger the pointer already rests on when another menu
    // opens programmatically does not fire a spurious enter transition and hijack focus.
    // Checking `live_open` prevents a duplicate `on_open_change` when press and hover-enter drain
    // in the same frame before `Menubar::build` runs again.
    let hover_info = info.clone();
    let hover_shared = shared.clone();
    let hover_set = bind.set.clone();
    trigger = (bind.hover)(
        trigger,
        Rc::new(move |s: &mut AnyState, inside: bool, tx: &mut Tx| {
            if inside && hover_shared.live_open.get().is_some() && hover_shared.live_open.get() != Some(idx) {
                hover_shared.live_open.set(Some(idx));
                hover_shared.close_submenus(s, tx);
                hover_set(s, Some(&hover_info.key), tx);
                focus_slot_menu(tx, &hover_info, false, false);
            } else {
                tx.live_only();
            }
        }),
    );

    let key_info = info;
    let key_shared = shared.clone();
    let key_set = bind.set.clone();
    (bind.key)(
        trigger,
        Rc::new(move |s: &mut AnyState, ev: &KeyEvent, tx: &mut Tx| {
            if !plain(ev) || key_shared.live_open.get() == Some(idx) {
                return false;
            }
            let open_last = match &ev.key {
                Key::Enter | Key::Down => false,
                Key::Text(t) if t == " " => false,
                Key::Up => true,
                _ => return false,
            };
            key_shared.live_open.set(Some(idx));
            key_shared.close_submenus(s, tx);
            key_set(s, Some(&key_info.key), tx);
            focus_slot_menu(tx, &key_info, true, open_last);
            true
        }),
    )
}

pub(super) fn wire_compact_trigger(
    mut trigger: El,
    first_slot: EnabledSlot,
    return_to: String,
    shared: &Rc<MenubarShared>,
    bind: &ChangeBind,
) -> El {
    let press_info = first_slot.clone();
    let press_shared = shared.clone();
    let press_set = bind.set.clone();
    trigger = (bind.press)(
        trigger.press_on_down().preserve_focus_on_press(true),
        Rc::new(move |s: &mut AnyState, tx: &mut Tx| {
            let ring = tx.by_keys();
            if !ring {
                tx.set_keyboard_cues(false);
                tx.clear_menu_return_focus();
            }
            if press_shared.live_open.replace(None).is_some() {
                press_shared.close_submenus(s, tx);
                press_set(s, None, tx);
                let target = press_shared.active_return_to().unwrap_or_else(|| return_to.clone());
                tx.return_focus(target, ring);
            } else {
                press_shared.live_open.set(Some(press_info.slot_idx));
                press_shared.close_submenus(s, tx);
                press_set(s, Some(&press_info.key), tx);
                focus_slot_menu(tx, &press_info, ring, false);
            }
        }),
    );

    let key_info = first_slot;
    let key_shared = shared.clone();
    let key_set = bind.set.clone();
    (bind.key)(
        trigger,
        Rc::new(move |s: &mut AnyState, ev: &KeyEvent, tx: &mut Tx| {
            if !plain(ev) || key_shared.live_open.get().is_some() {
                return false;
            }
            let open_last = match &ev.key {
                Key::Enter | Key::Down => false,
                Key::Text(t) if t == " " => false,
                Key::Up => true,
                _ => return false,
            };
            key_shared.live_open.set(Some(key_info.slot_idx));
            key_shared.close_submenus(s, tx);
            key_set(s, Some(&key_info.key), tx);
            focus_slot_menu(tx, &key_info, true, open_last);
            true
        }),
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_scrim(
    key: String,
    menubar_key: String,
    active_anchor: String,
    return_to: String,
    explicit_focus_return: bool,
    enabled_slots: Rc<[EnabledSlot]>,
    shared: Rc<MenubarShared>,
    wheel_dismiss_outside: bool,
    bind: &ChangeBind,
) -> El {
    let mut scrim = el()
        .key(key)
        .role("none")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .hover_passes_below()
        .press_on_down();
    if wheel_dismiss_outside {
        scrim = scrim.wheel_dismiss_below(true);
    }

    let pick = bind.elements_at_in.clone();
    let set = bind.set.clone();
    let press_shared = shared.clone();
    scrim = (bind.press)(
        scrim,
        Rc::new(move |s: &mut AnyState, tx: &mut Tx| {
            let Some(point) = tx.press_point() else {
                dismiss_scrim(s, tx, &press_shared, &set, explicit_focus_return);
                return;
            };
            let slots = enabled_slots.clone();
            let active = active_anchor.clone();
            let ret = return_to.clone();
            let shared = press_shared.clone();
            let set = set.clone();
            pick(
                tx,
                menubar_key.clone(),
                point.window_x,
                point.window_y,
                Rc::new(move |s: &mut AnyState, stack: Vec<Picked>, tx: &mut Tx| {
                    let hit = stack.iter().find_map(|picked| {
                        let key = picked.key()?;
                        slots.iter().find(|slot| slot.anchor_key == key)
                    });
                    match hit {
                        Some(slot) if slot.anchor_key == active => {
                            shared.live_open.set(None);
                            shared.close_submenus(s, tx);
                            set(s, None, tx);
                            tx.return_focus(ret.clone(), false);
                        }
                        Some(slot) => {
                            shared.live_open.set(Some(slot.slot_idx));
                            shared.close_submenus(s, tx);
                            set(s, Some(&slot.key), tx);
                            focus_slot_menu(tx, slot, false, false);
                        }
                        None => dismiss_scrim(s, tx, &shared, &set, explicit_focus_return),
                    }
                }),
            );
        }),
    );

    let sec_set = bind.set.clone();
    let sec_shared = shared.clone();
    scrim = (bind.secondary)(
        scrim,
        Rc::new(move |s: &mut AnyState, _, tx: &mut Tx| {
            dismiss_scrim(s, tx, &sec_shared, &sec_set, explicit_focus_return)
        }),
    );

    let mid_set = bind.set.clone();
    (bind.middle)(
        scrim,
        Rc::new(move |s: &mut AnyState, tx: &mut Tx| {
            dismiss_scrim(s, tx, &shared, &mid_set, explicit_focus_return)
        }),
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn wire_popup_layer(
    mut popup_group: El, menubar_key: String, layer_key: String, return_to: String,
    enabled_slots: Rc<[EnabledSlot]>, enabled_pos: usize, shared: Rc<MenubarShared>,
    non_blocking_dismiss: bool, alt_activation: bool, bind: &ChangeBind,
) -> El {
    let esc_shared = shared.clone();
    let esc_set = bind.set.clone();
    let esc_return = return_to.clone();
    popup_group = (bind.escape)(
        popup_group,
        Rc::new(move |s: &mut AnyState, tx: &mut Tx| {
            dismiss_escape(s, tx, &esc_shared, &esc_set, &esc_return);
        }),
    );

    let key_slots = enabled_slots.clone();
    let key_shared = shared.clone();
    let key_set = bind.set.clone();
    let key_return = return_to;
    let key_layer_id = layer_key.clone();
    popup_group = (bind.key_layer)(
        popup_group,
        Rc::new(move |s: &mut AnyState, ev: &KeyEvent, tx: &mut Tx| {
            if alt_activation && handle_menubar_activation_key(s, ev, tx, &menubar_key, &key_slots, &key_shared, &key_set, false) {
                return true;
            }
            if !plain(ev) {
                return false;
            }
            if ev.key == Key::Escape {
                if !tx.key_repeat() {
                    dismiss_escape(s, tx, &key_shared, &key_set, &key_return);
                }
                return true;
            }
            let (forward, backward) = submenu_arrows(tx);
            if ev.key == forward || ev.key == backward {
                if let Some(next) = step_enabled(key_slots.len(), enabled_pos, ev.key == forward) {
                    let target = &key_slots[next];
                    key_shared.live_open.set(Some(target.slot_idx));
                    key_shared.close_submenus(s, tx);
                    key_set(s, Some(&target.key), tx);
                    focus_slot_menu(tx, target, true, false);
                }
                return true;
            }
            if matches!(ev.key, Key::Down | Key::Up) && !tx.focus_within(&key_layer_id) {
                focus_slot_menu(tx, &key_slots[enabled_pos], true, ev.key == Key::Up);
                return true;
            }
            false
        }),
    );

    if non_blocking_dismiss {
        let pick = bind.elements_at.clone();
        let anchors: Rc<[String]> =
            enabled_slots.iter().map(|slot| slot.anchor_key.clone()).collect();
        let any_set = bind.set.clone();
        popup_group = (bind.any_press)(
            popup_group,
            Rc::new(move |_: &mut AnyState, _, p: PointerEvent, tx: &mut Tx| {
                let layer_id = layer_key.clone();
                let anchors = anchors.clone();
                let shared = shared.clone();
                let set = any_set.clone();
                pick(
                    tx,
                    p.window_x,
                    p.window_y,
                    Rc::new(move |s: &mut AnyState, stack: Vec<Picked>, tx: &mut Tx| {
                        let hit_popup = stack.iter().any(|picked| {
                            picked.key() != Some(layer_id.as_str())
                                && path_has_segment(picked.path(), &layer_id)
                        });
                        let hit_trigger = stack.iter().any(|picked| {
                            picked.key().is_some_and(|k| anchors.iter().any(|a| a == k))
                        });
                        if !hit_popup && !hit_trigger {
                            shared.live_open.set(None);
                            shared.close_submenus(s, tx);
                            set(s, None, tx);
                            tx.set_keyboard_cues(false);
                            tx.clear_menu_return_focus();
                        }
                    }),
                );
            }),
        );
    }

    popup_group
}
