use std::cell::RefCell;
use std::rc::{Rc, Weak};

use rune::{
    AnyPressHandler, BoolHandler, El, Key, KeyHandler, Picked, PointerEvent, PointerHandler,
    StateAccess, Tx, TxHandler, el,
};
use rune_core::FxHashMap;

use super::{MenubarShared, OpenChangeFn, focus_slot_menu};
use crate::headless;
use crate::overlays::menu::access_key::{EnabledSlot, handle_menubar_activation_key};
use crate::overlays::menu::{plain, submenu_arrows};
use crate::overlays::popover::is_outside_dismiss_button;

/// Minimum tracked-entry count before sweeping dead menubars on insertion.
pub(super) const MAX_TRACKED_MENUBARS: usize = 64;

pub(super) struct MenubarStore {
    pub(super) bars: FxHashMap<String, Weak<MenubarShared>>,
    prune_at: usize,
}

impl Default for MenubarStore {
    fn default() -> Self {
        Self { bars: FxHashMap::default(), prune_at: MAX_TRACKED_MENUBARS }
    }
}

impl MenubarStore {
    fn sweep_dead(&mut self) {
        self.bars.retain(|_, shared| shared.strong_count() > 0);
        self.prune_at = self.bars.len().saturating_mul(2).max(MAX_TRACKED_MENUBARS);
    }
}

pub(super) fn rest_menubar_store(store: &mut MenubarStore, _commit_gen: u64) {
    store.sweep_dead();
    if store.bars.is_empty() {
        store.bars.shrink_to_fit();
    } else {
        let cap = store.bars.len().saturating_mul(2).max(8);
        if store.bars.capacity() > crate::budget::hash_usable_cap(cap) {
            store.bars.shrink_to(cap);
        }
    }
}

pub(super) fn menubar_store() -> Rc<RefCell<MenubarStore>> {
    rune::runtime_slot(MenubarStore::default, Some(rest_menubar_store))
}

pub(super) fn menubar_shared(key: &str) -> Rc<MenubarShared> {
    let store = menubar_store();
    let mut store = store.borrow_mut();
    if let Some(existing) = store.bars.get(key).and_then(Weak::upgrade) {
        return existing;
    }
    if store.bars.len() >= store.prune_at {
        store.sweep_dead();
    }
    let created = Rc::new(MenubarShared::default());
    store.bars.insert(key.to_owned(), Rc::downgrade(&created));
    created
}

pub(super) fn clear_menubar_shared(key: &str, commit: u64) {
    let store = menubar_store();
    let store = store.borrow();
    if let Some(shared) = store.bars.get(key).and_then(Weak::upgrade) {
        shared.clear_overlay(commit);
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
    mut s: StateAccess<'_>,
    tx: &mut Tx,
    shared: &MenubarShared,
    set: &OpenChangeFn,
    explicit_focus_return: bool,
) {
    shared.live_open.set(None);
    shared.last_hover_opened.set(None);
    shared.close_submenus(s.reborrow(), tx);
    set(s, None, tx);
    tx.set_keyboard_cues(false);
    tx.clear_menu_return_focus();
    if tx.keyboard_focus_only() && !explicit_focus_return {
        tx.blur();
    }
}

fn dismiss_escape(
    mut s: StateAccess<'_>,
    tx: &mut Tx,
    shared: &MenubarShared,
    set: &OpenChangeFn,
    return_to: &str,
) {
    // Close the innermost open controlled submenu first; otherwise close the menu and return
    // focus to its configured focus-return target (or menubar trigger) with a keyboard ring.
    if !shared.close_innermost_submenu(s.reborrow(), tx) {
        shared.live_open.set(None);
        shared.last_hover_opened.set(None);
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
    set: &OpenChangeFn,
) -> El {
    let press_info = info.clone();
    let press_shared = shared.clone();
    let press_set = set.clone();
    trigger = trigger
        .press_on_down()
        .preserve_focus_on_press(true)
        .on_press(TxHandler::from_erased(move |mut s, tx| {
            let ring = tx.by_keys();
            if !ring {
                tx.set_keyboard_cues(false);
                tx.clear_menu_return_focus();
            }
            let hover_opened = press_shared.last_hover_opened.take();
            if !ring && hover_opened == Some((idx, rune::runtime_commit_generation())) {
                tx.live_only();
            } else if press_shared.live_open.get() == Some(idx) {
                press_shared.live_open.set(None);
                press_shared.close_submenus(s.reborrow(), tx);
                press_set(s, None, tx);
                let target = press_shared.active_return_to().unwrap_or_else(|| return_to.clone());
                tx.return_focus(target, ring);
            } else {
                press_shared.live_open.set(Some(idx));
                press_shared.close_submenus(s.reborrow(), tx);
                press_set(s, Some(&press_info.key), tx);
                focus_slot_menu(tx, &press_info, ring, false);
            }
        }));

    // Always attach `on_hover_change` so a trigger the pointer already rests on when another menu
    // opens programmatically does not fire a spurious enter transition and hijack focus.
    // Checking `live_open` prevents a duplicate `on_open_change` when press and hover-enter drain
    // in the same frame before `Menubar::build` runs again, and recording `last_hover_opened` stops
    // a same-frame pointer press from immediately toggling a just-hover-opened menu closed.
    let hover_info = info.clone();
    let hover_shared = shared.clone();
    let hover_set = set.clone();
    trigger = trigger.on_hover_change_handler(BoolHandler::from_erased(move |mut s, inside, tx| {
        if inside && hover_shared.live_open.get().is_some() && hover_shared.live_open.get() != Some(idx) {
            hover_shared.live_open.set(Some(idx));
            hover_shared.last_hover_opened.set(Some((idx, rune::runtime_commit_generation())));
            hover_shared.close_submenus(s.reborrow(), tx);
            hover_set(s, Some(&hover_info.key), tx);
            focus_slot_menu(tx, &hover_info, false, false);
        } else {
            if !inside && hover_shared.last_hover_opened.get().is_some_and(|(i, _)| i == idx) {
                hover_shared.last_hover_opened.set(None);
            }
            tx.live_only();
        }
    }));

    let key_info = info;
    let key_shared = shared.clone();
    let key_set = set.clone();
    trigger.on_key_handler(KeyHandler::from_erased(move |mut s, ev, tx| {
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
        key_shared.last_hover_opened.set(None);
        key_shared.close_submenus(s.reborrow(), tx);
        key_set(s, Some(&key_info.key), tx);
        focus_slot_menu(tx, &key_info, true, open_last);
        true
    }))
}

pub(super) fn wire_compact_trigger(
    mut trigger: El,
    first_slot: EnabledSlot,
    return_to: String,
    shared: &Rc<MenubarShared>,
    set: &OpenChangeFn,
) -> El {
    let press_info = first_slot.clone();
    let press_shared = shared.clone();
    let press_set = set.clone();
    trigger = trigger
        .press_on_down()
        .preserve_focus_on_press(true)
        .on_press(TxHandler::from_erased(move |mut s, tx| {
            let ring = tx.by_keys();
            if !ring {
                tx.set_keyboard_cues(false);
                tx.clear_menu_return_focus();
            }
            press_shared.last_hover_opened.set(None);
            if press_shared.live_open.replace(None).is_some() {
                press_shared.close_submenus(s.reborrow(), tx);
                press_set(s, None, tx);
                let target = press_shared.active_return_to().unwrap_or_else(|| return_to.clone());
                tx.return_focus(target, ring);
            } else {
                press_shared.live_open.set(Some(press_info.slot_idx));
                press_shared.close_submenus(s.reborrow(), tx);
                press_set(s, Some(&press_info.key), tx);
                focus_slot_menu(tx, &press_info, ring, false);
            }
        }));

    let key_info = first_slot;
    let key_shared = shared.clone();
    let key_set = set.clone();
    trigger.on_key_handler(KeyHandler::from_erased(move |mut s, ev, tx| {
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
        key_shared.last_hover_opened.set(None);
        key_shared.close_submenus(s.reborrow(), tx);
        key_set(s, Some(&key_info.key), tx);
        focus_slot_menu(tx, &key_info, true, open_last);
        true
    }))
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
    set: &OpenChangeFn,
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

    let press_set = set.clone();
    let press_shared = shared.clone();
    scrim = scrim.on_press(TxHandler::from_erased(move |s, tx| {
        let Some(point) = tx.press_point() else {
            dismiss_scrim(s, tx, &press_shared, &press_set, explicit_focus_return);
            return;
        };
        let slots = enabled_slots.clone();
        let active = active_anchor.clone();
        let ret = return_to.clone();
        let shared = press_shared.clone();
        let set = press_set.clone();
        tx.elements_at_in_erased(
            menubar_key.clone(),
            point.window_x,
            point.window_y,
            move |mut s, stack: Vec<Picked>, tx| {
                let hit = stack.iter().find_map(|picked| {
                    let key = picked.key()?;
                    slots.iter().find(|slot| slot.anchor_key == key)
                });
                match hit {
                    Some(slot) if slot.anchor_key == active => {
                        shared.live_open.set(None);
                        shared.last_hover_opened.set(None);
                        shared.close_submenus(s.reborrow(), tx);
                        set(s, None, tx);
                        tx.return_focus(ret.clone(), false);
                    }
                    Some(slot) => {
                        shared.live_open.set(Some(slot.slot_idx));
                        shared.last_hover_opened.set(None);
                        shared.close_submenus(s.reborrow(), tx);
                        set(s, Some(&slot.key), tx);
                        focus_slot_menu(tx, slot, false, false);
                    }
                    None => dismiss_scrim(s, tx, &shared, &set, explicit_focus_return),
                }
            },
        );
    }));

    let sec_set = set.clone();
    let sec_shared = shared.clone();
    scrim = scrim.on_secondary_press_local_handler(PointerHandler::from_erased(move |s, _, tx| {
        dismiss_scrim(s, tx, &sec_shared, &sec_set, explicit_focus_return)
    }));

    let mid_set = set.clone();
    scrim.on_middle_press(TxHandler::from_erased(move |s, tx| {
        dismiss_scrim(s, tx, &shared, &mid_set, explicit_focus_return)
    }))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn wire_popup_layer(
    mut popup_group: El,
    menubar_key: String,
    layer_key: String,
    return_to: String,
    enabled_slots: Rc<[EnabledSlot]>,
    enabled_pos: usize,
    shared: Rc<MenubarShared>,
    non_blocking_dismiss: bool,
    alt_activation: bool,
    set: &OpenChangeFn,
) -> El {
    let esc_shared = shared.clone();
    let esc_set = set.clone();
    let esc_return = return_to.clone();
    popup_group = popup_group.on_escape_handler(TxHandler::from_erased(move |s, tx| {
        dismiss_escape(s, tx, &esc_shared, &esc_set, &esc_return);
    }));

    let key_slots = enabled_slots.clone();
    let key_shared = shared.clone();
    let key_set = set.clone();
    let key_return = return_to;
    let key_layer_id = layer_key.clone();
    popup_group = popup_group.key_layer_handler(KeyHandler::from_erased(move |mut s, ev, tx| {
        if alt_activation
            && handle_menubar_activation_key(
                s.reborrow(),
                ev,
                tx,
                &menubar_key,
                &key_slots,
                &key_shared,
                &key_set,
                false,
            )
        {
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
                key_shared.last_hover_opened.set(None);
                key_shared.close_submenus(s.reborrow(), tx);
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
    }));

    if non_blocking_dismiss {
        let anchors: Rc<[String]> =
            enabled_slots.iter().map(|slot| slot.anchor_key.clone()).collect();
        let any_set = set.clone();
        popup_group = popup_group.on_any_press_handler(AnyPressHandler::any(
            move |btn, p: PointerEvent, tx: &mut Tx| {
                tx.live_only();
                if !is_outside_dismiss_button(btn) {
                    return;
                }
                let layer_id = layer_key.clone();
                let anchors = anchors.clone();
                let shared = shared.clone();
                let set = any_set.clone();
                tx.elements_at_erased(p.window_x, p.window_y, move |mut s, stack: Vec<Picked>, tx| {
                    let hit_popup = stack.iter().any(|picked| {
                        picked.key() != Some(layer_id.as_str())
                            && path_has_segment(picked.path(), &layer_id)
                    });
                    let hit_trigger = stack.iter().any(|picked| {
                        picked.key().is_some_and(|k| anchors.iter().any(|a| a == k))
                    });
                    if !hit_popup && !hit_trigger {
                        shared.live_open.set(None);
                        shared.last_hover_opened.set(None);
                        shared.close_submenus(s.reborrow(), tx);
                        set(s, None, tx);
                        tx.set_keyboard_cues(false);
                        tx.clear_menu_return_focus();
                    } else {
                        tx.live_only();
                    }
                });
            },
        ));
    }

    popup_group
}
