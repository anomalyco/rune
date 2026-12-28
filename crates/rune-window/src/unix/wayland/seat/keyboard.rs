//! Wayland `wl_keyboard` handling with XKB translation and main-loop `TimerQueue` key repeat.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use rune_core::FxHashMap;
use rune_wayland::backend::ObjectId;
use rune_wayland::protocol::wl_keyboard::{self, KeyState, KeymapFormat, WlKeyboard};
use rune_wayland::protocol::wl_seat::WlSeat;
use rune_wayland::{Connection, Dispatch, Proxy, QueueHandle, WEnum};

use crate::event::{ElementState, Modifiers, WindowEvent};
use crate::keyboard::ModifiersState;
use crate::unix::poll_loop::{TimerId, TimerQueue};
use crate::unix::xkb;
use crate::window::WindowId;

use super::super::state::WaylandState;
use super::super::window::WaylandWindowState;
use super::super::{WAYLAND_DEVICE_ID, make_window_id};

/// Repeat configuration negotiated via `wl_keyboard.repeat_info`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RepeatInfo {
    Repeat { delay: Duration, gap: Duration },
    Disable,
}

impl Default for RepeatInfo {
    fn default() -> Self {
        Self::Repeat { delay: Duration::from_millis(200), gap: Duration::from_millis(40) }
    }
}

/// User data attached to each `WlKeyboard`.
#[derive(Debug, Clone)]
pub(crate) struct KeyboardData {
    pub(crate) seat: WlSeat,
}

/// Per-seat keyboard state including XKB context and active repeat timer.
pub(crate) struct KeyboardState {
    pub(crate) keyboard: WlKeyboard,
    pub(crate) xkb: xkb::KeyboardContext,
    pub(crate) focused_window: Option<WindowId>,
    pub(crate) repeat_info: RepeatInfo,
    pub(crate) current_repeat: Option<u32>,
    pub(crate) repeat_timer: Option<TimerId>,
}

impl KeyboardState {
    pub(crate) fn new(keyboard: WlKeyboard) -> Option<Self> {
        let xkb = match xkb::KeyboardContext::new() {
            Ok(xkb) => xkb,
            Err(err) => {
                crate::diag_log!(warn, "Wayland keyboard disabled: {err:?}");
                static WARNED: Once = Once::new();
                WARNED.call_once(|| {
                    eprintln!(
                        "[rune-window warn] Wayland keyboard disabled: {err:?} \
                         (install libxkbcommon.so.0 / Debian package libxkbcommon0)"
                    );
                });
                return None;
            }
        };
        Some(Self {
            keyboard,
            xkb,
            focused_window: None,
            repeat_info: RepeatInfo::default(),
            current_repeat: None,
            repeat_timer: None,
        })
    }

    pub(crate) fn stop_repeat(
        &mut self,
        timers: &mut TimerQueue,
        repeat_timer_seats: &mut FxHashMap<TimerId, ObjectId>,
    ) {
        self.current_repeat = None;
        if let Some(id) = self.repeat_timer.take() {
            timers.cancel(id);
            repeat_timer_seats.remove(&id);
        }
    }
}

/// Converts a Wayland evdev scancode into an XKB keycode (`evdev + 8`), rejecting overflow.
#[inline]
pub(crate) fn evdev_to_xkb_keycode(key: u32) -> Option<u32> {
    key.checked_add(8)
}

/// Returns whether a `wl_keyboard.leave` for `leaving` should clear the seat's keyboard focus.
#[inline]
pub(crate) fn should_clear_keyboard_focus(
    current: Option<WindowId>,
    leaving: WindowId,
    current_still_open: bool,
) -> bool {
    current.is_some_and(|id| id == leaving || !current_still_open)
}

/// Syncs cached seat modifiers on `wl_keyboard.enter`, returning `Some(mods)` when
/// `WindowEvent::ModifiersChanged` should be emitted to keep the host aligned with XKB state.
#[inline]
pub(crate) fn enter_modifiers_update(
    cached: &mut ModifiersState,
    pending: &mut bool,
    xkb_modifiers: ModifiersState,
) -> Option<ModifiersState> {
    if *pending || xkb_modifiers != *cached {
        *pending = false;
        *cached = xkb_modifiers;
        Some(xkb_modifiers)
    } else {
        None
    }
}

/// Syncs cached seat modifiers after a `wl_keyboard.keymap` reload, returning `Some(mods)` when
/// a focused window should receive `WindowEvent::ModifiersChanged`.
#[inline]
pub(crate) fn keymap_modifiers_update(
    cached: &mut ModifiersState,
    pending: &mut bool,
    xkb_modifiers: ModifiersState,
    focused: bool,
) -> Option<ModifiersState> {
    if xkb_modifiers == *cached {
        return None;
    }
    *cached = xkb_modifiers;
    if focused {
        *pending = false;
        Some(xkb_modifiers)
    } else {
        *pending = true;
        None
    }
}

/// Returns `Some(window_id)` only if the focused window is still live and not closed, clearing
/// stale focus otherwise.
pub(crate) fn focused_window_id(
    windows: &FxHashMap<WindowId, Arc<Mutex<WaylandWindowState>>>,
    closed_flags: &FxHashMap<WindowId, Arc<AtomicBool>>,
    focused: &mut Option<WindowId>,
) -> Option<WindowId> {
    match *focused {
        Some(id)
            if windows.contains_key(&id)
                && !closed_flags.get(&id).is_some_and(|f| f.load(Ordering::Relaxed)) =>
        {
            Some(id)
        }
        Some(_) => {
            *focused = None;
            None
        }
        None => None,
    }
}

/// Fires a due key-repeat timer for `seat_id`, rescheduling if focus and repeat remain live.
pub(crate) fn fire_repeat_timer(state: &mut WaylandState, seat_id: &ObjectId, timer_id: TimerId) {
    let Some(seat) = state.seats.get_mut(seat_id) else {
        return;
    };
    let Some(kb) = seat.keyboard.as_mut() else {
        return;
    };
    if kb.repeat_timer != Some(timer_id) {
        return;
    }
    let focused = focused_window_id(&state.windows, &state.closed_flags, &mut kb.focused_window);
    let (Some(keycode), Some(window_id)) = (kb.current_repeat, focused) else {
        kb.current_repeat = None;
        kb.repeat_timer = None;
        return;
    };
    state.dispatched_events = true;
    if let Some(mut ctx) = kb.xkb.key_context() {
        let event = ctx.process_key_event(keycode, ElementState::Pressed, true);
        state.events_sink.push_window_event(
            WindowEvent::KeyboardInput { device_id: WAYLAND_DEVICE_ID, event, is_synthetic: false, time: None },
            window_id,
        );
    }
    match kb.repeat_info {
        RepeatInfo::Repeat { gap, .. } => {
            if let Some(next) = rune_core::time::now().checked_add(gap) {
                let id = state.timer_queue.insert(next);
                kb.repeat_timer = Some(id);
                state.repeat_timer_seats.insert(id, seat_id.clone());
            } else {
                kb.current_repeat = None;
                kb.repeat_timer = None;
            }
        }
        RepeatInfo::Disable => {
            kb.current_repeat = None;
            kb.repeat_timer = None;
        }
    }
}

impl Dispatch<WlKeyboard, KeyboardData> for WaylandState {
    fn event(
        state: &mut Self,
        _proxy: &WlKeyboard,
        event: wl_keyboard::Event,
        data: &KeyboardData,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let seat_id = data.seat.id();
        let Some(seat_global) = state.seats.get(&seat_id).map(|s| s.global_name) else {
            return;
        };
        let Some(seat) = state.seats.get_mut(&seat_id) else {
            return;
        };
        let Some(kb) = seat.keyboard.as_mut() else {
            return;
        };

        match event {
            wl_keyboard::Event::Keymap { format: WEnum::Value(KeymapFormat::XkbV1), fd, size } => {
                if kb.xkb.set_keymap_from_fd(fd, size as usize) {
                    let focused = focused_window_id(&state.windows, &state.closed_flags, &mut kb.focused_window);
                    let current = kb.xkb.state_mut().map_or(ModifiersState::empty(), |s| s.modifiers());
                    if let Some(mods) = keymap_modifiers_update(&mut seat.modifiers, &mut seat.modifiers_pending, current, focused.is_some())
                        && let Some(window_id) = focused
                    {
                        state.events_sink.push_window_event(WindowEvent::ModifiersChanged(Modifiers::from(mods)), window_id);
                    }
                }
            }
            wl_keyboard::Event::Keymap { format: WEnum::Value(KeymapFormat::NoKeymap), .. } => {
                crate::diag_log!(
                    warn,
                    "Wayland compositor sent KeymapFormat::NoKeymap; loading default XKB keymap"
                );
                if kb.xkb.set_default_keymap() {
                    let focused = focused_window_id(&state.windows, &state.closed_flags, &mut kb.focused_window);
                    let current = kb.xkb.state_mut().map_or(ModifiersState::empty(), |s| s.modifiers());
                    if let Some(mods) = keymap_modifiers_update(&mut seat.modifiers, &mut seat.modifiers_pending, current, focused.is_some())
                        && let Some(window_id) = focused
                    {
                        state.events_sink.push_window_event(WindowEvent::ModifiersChanged(Modifiers::from(mods)), window_id);
                    }
                } else {
                    static WARNED_NO_KEYMAP: Once = Once::new();
                    WARNED_NO_KEYMAP.call_once(|| {
                        eprintln!(
                            "[rune-window warn] Wayland compositor sent KeymapFormat::NoKeymap \
                             and compiling the default XKB keymap failed; keyboard input may be unavailable"
                        );
                    });
                }
            }
            wl_keyboard::Event::Enter { surface, .. } => {
                state.serial_tracker.lock().unwrap().on_keyboard_enter(seat_global, surface.id().protocol_id());
                let window_id = make_window_id(&surface);
                // Always stop any active repeat even when entering a foreign surface (layer_shell).
                kb.stop_repeat(&mut state.timer_queue, &mut state.repeat_timer_seats);

                let Some(win) = state.windows.get(&window_id) else {
                    kb.focused_window = None;
                    return;
                };
                let gained_focus = win.lock().unwrap().add_seat_focus(seat_id.clone());
                kb.focused_window = Some(window_id);
                kb.xkb.sync_active_layout();
                if gained_focus {
                    state.events_sink.push_window_event(WindowEvent::Focused(true), window_id);
                }
                let current = kb.xkb.state_mut().map_or(ModifiersState::empty(), |s| s.modifiers());
                if let Some(mods) = enter_modifiers_update(&mut seat.modifiers, &mut seat.modifiers_pending, current) {
                    state.events_sink.push_window_event(
                        WindowEvent::ModifiersChanged(Modifiers::from(mods)),
                        window_id,
                    );
                }
            }
            wl_keyboard::Event::Leave { surface, .. } => {
                state.serial_tracker.lock().unwrap().on_keyboard_leave(seat_global, surface.id().protocol_id());
                let window_id = make_window_id(&surface);
                let current_still_open =
                    kb.focused_window.is_some_and(|id| state.windows.contains_key(&id));
                if should_clear_keyboard_focus(kb.focused_window, window_id, current_still_open) {
                    kb.stop_repeat(&mut state.timer_queue, &mut state.repeat_timer_seats);
                    kb.focused_window = None;
                }
                if let Some(win) = state.windows.get(&window_id) {
                    let lost_focus = win.lock().unwrap().remove_seat_focus(&seat_id);
                    if lost_focus {
                        seat.modifiers = ModifiersState::empty();
                        state.events_sink.push_window_event(
                            WindowEvent::ModifiersChanged(Modifiers::default()),
                            window_id,
                        );
                        state.events_sink.push_window_event(WindowEvent::Focused(false), window_id);
                    }
                }
            }
            wl_keyboard::Event::Key { serial, time, key, state: WEnum::Value(KeyState::Pressed) } => {
                state.serial_tracker.lock().unwrap().on_keyboard_key(seat_global, serial, true);
                let Some(keycode) = evdev_to_xkb_keycode(key) else {
                    return;
                };
                let Some(window_id) = focused_window_id(
                    &state.windows,
                    &state.closed_flags,
                    &mut kb.focused_window,
                ) else {
                    kb.stop_repeat(&mut state.timer_queue, &mut state.repeat_timer_seats);
                    return;
                };
                if let Some(mut ctx) = kb.xkb.key_context() {
                    let ev = ctx.process_key_event(keycode, ElementState::Pressed, false);
                    state.events_sink.push_window_event(
                        WindowEvent::KeyboardInput {
                            device_id: WAYLAND_DEVICE_ID,
                            event: ev,
                            is_synthetic: false,
                            time: (time != 0).then(|| Duration::from_millis(u64::from(time))),
                        },
                        window_id,
                    );
                }
                let RepeatInfo::Repeat { delay, .. } = kb.repeat_info else {
                    return;
                };
                if !kb.xkb.keymap_mut().is_some_and(|km| km.key_repeats(xkb::Keycode::new(keycode))) {
                    return;
                }
                kb.stop_repeat(&mut state.timer_queue, &mut state.repeat_timer_seats);
                kb.current_repeat = Some(keycode);
                if let Some(deadline) = rune_core::time::now().checked_add(delay) {
                    let id = state.timer_queue.insert(deadline);
                    kb.repeat_timer = Some(id);
                    state.repeat_timer_seats.insert(id, seat_id);
                }
            }
            wl_keyboard::Event::Key { serial, time, key, state: WEnum::Value(KeyState::Released) } => {
                state.serial_tracker.lock().unwrap().on_keyboard_key(seat_global, serial, false);
                let Some(keycode) = evdev_to_xkb_keycode(key) else {
                    return;
                };
                if let Some(window_id) = focused_window_id(
                    &state.windows,
                    &state.closed_flags,
                    &mut kb.focused_window,
                ) {
                    if let Some(mut ctx) = kb.xkb.key_context() {
                        let ev = ctx.process_key_event(keycode, ElementState::Released, false);
                        state.events_sink.push_window_event(
                            WindowEvent::KeyboardInput {
                                device_id: WAYLAND_DEVICE_ID,
                                event: ev,
                                is_synthetic: false,
                                time: (time != 0).then(|| Duration::from_millis(u64::from(time))),
                            },
                            window_id,
                        );
                    }
                }
                if kb.current_repeat == Some(keycode) {
                    kb.stop_repeat(&mut state.timer_queue, &mut state.repeat_timer_seats);
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                let Some(xkb_state) = kb.xkb.state_mut() else {
                    return;
                };
                xkb_state.update_modifiers(
                    mods_depressed,
                    mods_latched,
                    mods_locked,
                    0,
                    0,
                    group,
                );
                seat.modifiers = xkb_state.modifiers();
                match focused_window_id(&state.windows, &state.closed_flags, &mut kb.focused_window)
                {
                    Some(window_id) => {
                        kb.xkb.sync_active_layout();
                        seat.modifiers_pending = false;
                        state.events_sink.push_window_event(
                            WindowEvent::ModifiersChanged(Modifiers::from(seat.modifiers)),
                            window_id,
                        );
                    }
                    None => seat.modifiers_pending = true,
                }
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                kb.repeat_info = if rate <= 0 {
                    kb.stop_repeat(&mut state.timer_queue, &mut state.repeat_timer_seats);
                    RepeatInfo::Disable
                } else {
                    let gap = Duration::from_micros(1_000_000 / rate as u64);
                    let delay = Duration::from_millis(delay.max(0) as u64);
                    RepeatInfo::Repeat { delay, gap }
                };
            }
            _ => {}
        }
    }
}