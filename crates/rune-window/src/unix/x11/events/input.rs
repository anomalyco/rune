//! X11 keyboard, XInput2 pointer/scroll/focus/touch, and raw device event handlers.

use std::sync::Weak;
use std::time::Duration;

use rune_core::{FxHashMap, FxHashSet};
use rune_x11::{Event as XrbEvent, xinput, xproto};

use crate::dpi::PhysicalPosition;
use crate::event::{
    DeviceEvent, DeviceId, ElementState, Modifiers, MouseScrollDelta, MouseScrollSource, Touch,
    TouchPhase,
    WindowEvent,
};
use crate::keyboard::ModifiersState;
use crate::unix::EventSink;
use crate::unix::xkb::KeyboardContext;

use super::super::input::{
    DeviceValuators, ScrollAxis, fp1616_to_f64, fp3232_to_f64, ignores_core_focus,
    ignores_xinput2_focus, x11_button_to_mouse,
};
use super::super::make_window_id;
use super::super::window::X11WindowInner;
use super::X11EventProcessor;

fn record_x11_window_press(
    windows: &FxHashMap<u32, Weak<X11WindowInner>>,
    xwin: u32,
    kind: crate::platform::x11::X11PressKind,
) {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT_PRESS_SERIAL: AtomicU32 = AtomicU32::new(1);
    let Some(inner) = windows.get(&xwin).and_then(Weak::upgrade) else {
        return;
    };
    let mut serial = NEXT_PRESS_SERIAL.fetch_add(1, Ordering::Relaxed);
    if serial == 0 {
        serial = NEXT_PRESS_SERIAL.fetch_add(1, Ordering::Relaxed);
    }
    inner.last_press_serial.store(
        crate::platform::x11::pack_x11_press_serial(serial, kind),
        Ordering::Relaxed,
    );
}
impl X11EventProcessor {
    pub(super) fn on_key_event(
        &mut self,
        ev: &xproto::KeyPressEvent,
        pressed: bool,
        windows: &FxHashMap<u32, Weak<X11WindowInner>>,
    ) {
        self.xconn.set_timestamp(ev.time);
        if !windows.contains_key(&ev.event) {
            return;
        }
        if pressed && ev.detail != 0 {
            record_x11_window_press(windows, ev.event, crate::platform::x11::X11PressKind::Keyboard);
        }
        // Drain XIM replies/fabricated events queued during an earlier synchronous Xlib call (such
        // as `XSetICValues` in `process_ime_requests`) before passing a real key to
        // `XFilterEvent`; on `libX11 <= 1.8.7`, a real key would otherwise consume the single-bit
        // `IS_FABRICATED` flag and cause a queued `keycode == 0` commit to be filtered out.
        if self.xim_needs_poll
            || self.xim.as_ref().is_some_and(super::super::xim::XimManager::has_queued_events)
        {
            self.collect_xim_queue();
        }
        if self.xim.as_mut().is_some_and(|xim| xim.filter_key_event(ev, pressed)) {
            if pressed {
                self.ime_spots.on_filtered_key_press(ev.event, rune_core::time::now());
            }
            return;
        }
        if ev.detail != 0 && !self.composing_windows.contains(&ev.event) {
            let time_ms = ev.time;
            let sink = &mut self.events_sink;
            emit_xkb_key_event_with_state(
                &mut self.xkb,
                &mut self.pressed_keys,
                self.active_window,
                ev.event,
                u32::from(ev.detail),
                pressed,
                u16::from(ev.state),
                |wid, event| sink.push_window_event(stamp_key_time(event, time_ms), wid),
            );
        }
    }

    pub(super) fn on_core_pointer(
        &mut self,
        event: &XrbEvent,
        windows: &FxHashMap<u32, Weak<X11WindowInner>>,
    ) {
        let xi2_active = self.xconn.xi2_opcode().is_some();
        let Some(meta) = push_core_pointer_event(
            event,
            xi2_active,
            |xwin| windows.contains_key(&xwin),
            &mut self.events_sink,
        ) else {
            return;
        };
        self.xconn.set_timestamp(meta.time);
        if meta.record_press {
            record_x11_window_press(
                windows,
                meta.window,
                crate::platform::x11::X11PressKind::Pointer,
            );
        }
    }

    pub(super) fn on_xi_button(
        &mut self,
        ev: &xinput::ButtonPressEvent,
        pressed: bool,
        windows: &FxHashMap<u32, Weak<X11WindowInner>>,
    ) {
        self.xconn.set_timestamp(ev.time);
        if ev.flags.contains(xinput::PointerEventFlags::POINTER_EMULATED)
            || !windows.contains_key(&ev.event)
        {
            return;
        }
        if let Some((win_ev, record_press)) =
            translate_x11_button(DeviceId(u64::from(ev.deviceid)), ev.detail, pressed, ev.time)
        {
            if record_press {
                record_x11_window_press(
                    windows,
                    ev.event,
                    crate::platform::x11::X11PressKind::Pointer,
                );
            }
            self.events_sink.push_window_event(win_ev, make_window_id(ev.event));
        }
    }

    pub(super) fn on_xi_motion(
        &mut self,
        ev: &xinput::MotionEvent,
        windows: &FxHashMap<u32, Weak<X11WindowInner>>,
    ) {
        self.xconn.set_timestamp(ev.time);
        if ev.flags.contains(xinput::PointerEventFlags::POINTER_EMULATED)
            || !windows.contains_key(&ev.event)
        {
            return;
        }
        let wid = make_window_id(ev.event);
        let device_id = DeviceId(u64::from(ev.deviceid));
        self.events_sink.push_window_event(
            WindowEvent::CursorMoved {
                device_id,
                position: PhysicalPosition::new(fp1616_to_f64(ev.event_x), fp1616_to_f64(ev.event_y)),
                time: Some(Duration::from_millis(u64::from(ev.time))),
            },
            wid,
        );

        // Decode smooth XI2 scroll valuators when present.
        let (scroll_x, scroll_y) = decode_xi_scroll_valuators(
            ev.sourceid,
            &ev.valuator_mask,
            &ev.axisvalues,
            &mut self.valuators,
        );
        if scroll_x != 0.0 || scroll_y != 0.0 {
            self.events_sink.push_window_event(
                WindowEvent::MouseWheel {
                    device_id,
                    delta: MouseScrollDelta::LineDelta(scroll_x, scroll_y),
                    phase: TouchPhase::Moved,
                    source: self.valuators.source_of(ev.sourceid),
                    inverted: None,
                    momentum: None,
                    may_begin: None,
                    momentum_follows: None,
                    time: Some(Duration::from_millis(u64::from(ev.time))),
                },
                wid,
            );
        }
    }

    fn unfocus_window_ime(&mut self, window: u32) {
        self.collect_ime_events();
        self.composing_windows.remove(&window);
        self.ime_spots.on_unfocused(window);
        if let Some(xim) = self.xim.as_mut() {
            xim.unfocus(window);
        }
        self.collect_ime_events();
        self.bump_ime_generation(window);
    }

    pub(crate) fn on_window_destroyed(&mut self, xwin: u32) {
        clear_destroyed_window_focus(
            &mut self.active_window,
            &mut self.pressed_keys,
            &mut self.composing_windows,
            xwin,
        );
        self.ime_spots.remove_window(xwin);
    }

    pub(super) fn on_core_focus_in(
        &mut self,
        ev: &xproto::FocusInEvent,
        windows: &FxHashMap<u32, Weak<X11WindowInner>>,
    ) {
        if ignores_core_focus(ev.mode, ev.detail) {
            return;
        }
        self.handle_focus_in(ev.event, windows);
    }

    pub(super) fn on_core_focus_out(
        &mut self,
        ev: &xproto::FocusOutEvent,
        windows: &FxHashMap<u32, Weak<X11WindowInner>>,
    ) {
        if ignores_core_focus(ev.mode, ev.detail) {
            return;
        }
        self.handle_focus_out(ev.event, windows);
    }

    pub(super) fn on_xi_focus_in(
        &mut self,
        ev: &xinput::FocusInEvent,
        windows: &FxHashMap<u32, Weak<X11WindowInner>>,
    ) {
        self.xconn.set_timestamp(ev.time);
        if ignores_xinput2_focus(ev.mode, ev.detail) {
            return;
        }
        self.handle_focus_in(ev.event, windows);
    }

    pub(super) fn on_xi_focus_out(
        &mut self,
        ev: &xinput::FocusOutEvent,
        windows: &FxHashMap<u32, Weak<X11WindowInner>>,
    ) {
        self.xconn.set_timestamp(ev.time);
        if ignores_xinput2_focus(ev.mode, ev.detail) {
            return;
        }
        self.handle_focus_out(ev.event, windows);
    }

    fn handle_focus_in(
        &mut self,
        window: u32,
        windows: &FxHashMap<u32, Weak<X11WindowInner>>,
    ) {
        let Some(win) = windows.get(&window).and_then(Weak::upgrade) else {
            return;
        };
        if let Some(prev_win) = self.active_window.filter(|&w| w != window) {
            self.unfocus_window_ime(prev_win);
        }
        let handoff = apply_focus_in(
            &mut self.active_window,
            &mut self.pressed_keys,
            &mut self.composing_windows,
            &mut self.events_sink,
            window,
        );
        if let Some(prev_win) = handoff.prev_win {
            if let Some(prev) = windows.get(&prev_win).and_then(Weak::upgrade) {
                prev.state.lock().unwrap().has_focus = false;
            }
        }
        if let Some(xim) = self.xim.as_mut() {
            xim.focus(window);
        }
        if handoff.activate_new {
            win.state.lock().unwrap().has_focus = true;
            if let Some(st) = self.xkb.state_mut() {
                self.events_sink.push_window_event(
                    WindowEvent::ModifiersChanged(Modifiers::from(st.modifiers())),
                    make_window_id(window),
                );
            }
        }
    }

    fn handle_focus_out(
        &mut self,
        window: u32,
        windows: &FxHashMap<u32, Weak<X11WindowInner>>,
    ) {
        if !windows.contains_key(&window) {
            return;
        }
        self.unfocus_window_ime(window);
        if apply_focus_out(
            &mut self.active_window,
            &mut self.pressed_keys,
            &mut self.events_sink,
            window,
        ) {
            if let Some(win) = windows.get(&window).and_then(Weak::upgrade) {
                win.state.lock().unwrap().has_focus = false;
            }
        }
    }

    pub(super) fn on_xi_touch(
        &mut self,
        ev: &xinput::TouchBeginEvent,
        phase: TouchPhase,
        windows: &FxHashMap<u32, Weak<X11WindowInner>>,
    ) {
        self.xconn.set_timestamp(ev.time);
        if !windows.contains_key(&ev.event) {
            return;
        }
        if phase == TouchPhase::Started {
            record_x11_window_press(windows, ev.event, crate::platform::x11::X11PressKind::Touch);
        }
        self.events_sink.push_window_event(
            WindowEvent::Touch(Touch {
                device_id: DeviceId(u64::from(ev.deviceid)),
                phase,
                location: PhysicalPosition::new(fp1616_to_f64(ev.event_x), fp1616_to_f64(ev.event_y)),
                force: None,
                id: u64::from(ev.detail),
            }),
            make_window_id(ev.event),
        );
    }

    pub(super) fn on_xi_raw_motion(&mut self, ev: &xinput::RawMotionEvent) {
        if !self.allows_raw_device_events() {
            return;
        }
        let device_id = DeviceId(u64::from(ev.deviceid));
        let (dx, dy) =
            decode_xi_raw_valuators(&ev.valuator_mask, &ev.axisvalues_raw, |axis, value| {
                self.events_sink.push_device_event(DeviceEvent::Motion { axis, value }, device_id);
            });
        if dx != 0.0 || dy != 0.0 {
            self.events_sink
                .push_device_event(DeviceEvent::MouseMotion { delta: (dx, dy) }, device_id);
        }
    }
}

/// Device identifier reported for core X11 pointer events when XInput2 is unavailable.
pub(crate) const CORE_POINTER_DEVICE_ID: DeviceId = DeviceId(2);

/// Metadata returned by [`push_core_pointer_event`] for connection/window side effects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CorePointerMeta {
    pub(crate) window: u32,
    pub(crate) time: u32,
    pub(crate) record_press: bool,
}

/// Translates an X11 button number (including scroll wheel buttons `4..=7`) into a [`WindowEvent`]
/// and whether a pointer press serial should be recorded on the target window.
pub(crate) fn translate_x11_button(
    device_id: DeviceId,
    detail: u32,
    pressed: bool,
    time_ms: u32,
) -> Option<(WindowEvent, bool)> {
    let time = Some(Duration::from_millis(u64::from(time_ms)));
    if let Some(button) = x11_button_to_mouse(detail) {
        let state = if pressed { ElementState::Pressed } else { ElementState::Released };
        Some((WindowEvent::MouseInput { device_id, state, button, time }, pressed))
    } else if pressed {
        let (dx, dy) = match detail {
            4 => (0.0, 1.0),
            5 => (0.0, -1.0),
            6 => (1.0, 0.0),
            7 => (-1.0, 0.0),
            _ => return None,
        };
        Some((
            WindowEvent::MouseWheel {
                device_id,
                delta: MouseScrollDelta::LineDelta(dx, dy),
                phase: TouchPhase::Moved,
                source: MouseScrollSource::Wheel,
                inverted: None,
                momentum: None,
                may_begin: None,
                momentum_follows: None,
                time,
            },
            false,
        ))
    } else {
        None
    }
}

/// Translates a core X11 pointer event into `events_sink` when XInput2 is inactive.
///
/// Returns `None` when `xi2_active` is `true` (preventing duplicate delivery alongside XI2,
/// including during core pointer grabs) or when `event` is not a core pointer event.
pub(crate) fn push_core_pointer_event(
    event: &XrbEvent,
    xi2_active: bool,
    has_window: impl FnOnce(u32) -> bool,
    events_sink: &mut EventSink,
) -> Option<CorePointerMeta> {
    if xi2_active {
        return None;
    }
    let (window, time) = match event {
        XrbEvent::ButtonPress(ev) | XrbEvent::ButtonRelease(ev) | XrbEvent::MotionNotify(ev) => {
            (ev.event, ev.time)
        }
        XrbEvent::EnterNotify(ev) | XrbEvent::LeaveNotify(ev) => (ev.event, ev.time),
        _ => return None,
    };
    if !has_window(window) {
        return Some(CorePointerMeta { window, time, record_press: false });
    }
    let wid = make_window_id(window);
    let mut record_press = false;
    match event {
        XrbEvent::ButtonPress(ev) => {
            if let Some((win_ev, is_press)) =
                translate_x11_button(CORE_POINTER_DEVICE_ID, u32::from(ev.detail), true, ev.time)
            {
                record_press = is_press;
                events_sink.push_window_event(win_ev, wid);
            }
        }
        XrbEvent::ButtonRelease(ev) => {
            if let Some((win_ev, _)) =
                translate_x11_button(CORE_POINTER_DEVICE_ID, u32::from(ev.detail), false, ev.time)
            {
                events_sink.push_window_event(win_ev, wid);
            }
        }
        XrbEvent::MotionNotify(ev) => {
            events_sink.push_window_event(
                WindowEvent::CursorMoved {
                    device_id: CORE_POINTER_DEVICE_ID,
                    position: PhysicalPosition::new(f64::from(ev.event_x), f64::from(ev.event_y)),
                    time: Some(Duration::from_millis(u64::from(ev.time))),
                },
                wid,
            );
        }
        XrbEvent::EnterNotify(ev) => {
            events_sink.push_window_event(
                WindowEvent::CursorEntered { device_id: CORE_POINTER_DEVICE_ID },
                wid,
            );
            events_sink.push_window_event(
                WindowEvent::CursorMoved {
                    device_id: CORE_POINTER_DEVICE_ID,
                    position: PhysicalPosition::new(f64::from(ev.event_x), f64::from(ev.event_y)),
                    time: Some(Duration::from_millis(u64::from(ev.time))),
                },
                wid,
            );
        }
        XrbEvent::LeaveNotify(_) => {
            events_sink.push_window_event(
                WindowEvent::CursorLeft { device_id: CORE_POINTER_DEVICE_ID },
                wid,
            );
        }
        _ => {}
    }
    Some(CorePointerMeta { window, time, record_press })
}

fn build_xkb_key_event_inner(
    xkb: &mut KeyboardContext,
    pressed_keys: &mut FxHashSet<u32>,
    keycode: u32,
    pressed: bool,
) -> Option<WindowEvent> {
    let repeat = if pressed {
        !pressed_keys.insert(keycode)
    } else {
        pressed_keys.remove(&keycode);
        false
    };
    let state = if pressed { ElementState::Pressed } else { ElementState::Released };
    let mut ctx = xkb.key_context()?;
    let event = ctx.process_key_event(keycode, state, repeat);
    Some(WindowEvent::KeyboardInput {
        device_id: DeviceId(1),
        event,
        is_synthetic: false,
        time: None,
    })
}

/// Attaches a non-zero X11 server timestamp (in 32-bit wrapping milliseconds) to a
/// `KeyboardInput` event, leaving `0` (`CurrentTime`) and bracketing modifier events untouched.
pub(super) fn stamp_key_time(mut event: WindowEvent, time_ms: u32) -> WindowEvent {
    if time_ms != 0
        && let WindowEvent::KeyboardInput { time, .. } = &mut event
    {
        *time = Some(Duration::from_millis(u64::from(time_ms)));
    }
    event
}

/// Decodes `keycode` under `ev_state`'s effective 8-bit X11 modifier mask when it diverges from
/// `xkb`'s live state, and brackets the emitted `KeyboardInput` with `ModifiersChanged` whenever
/// the event's modifiers differ from what `window` is currently assumed to hold (`live_mods` while
/// `active_window == Some(window)`, otherwise `ModifiersState::empty()`). Restores `xkb`'s exact
/// depressed/latched/locked masks and layout groups immediately after decoding.
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_xkb_key_event_with_state(
    xkb: &mut KeyboardContext,
    pressed_keys: &mut FxHashSet<u32>,
    active_window: Option<u32>,
    window: u32,
    keycode: u32,
    pressed: bool,
    ev_state: u16,
    mut emit: impl FnMut(crate::window::WindowId, WindowEvent),
) {
    let Some(st) = xkb.state_mut() else {
        return;
    };
    let live_mods = st.modifiers();
    let snapshot = st.snapshot_and_apply_x11_state(ev_state);
    let event_mods = st.modifiers();
    let win_ev = build_xkb_key_event_inner(xkb, pressed_keys, keycode, pressed);
    if let (Some(snap), Some(st)) = (snapshot, xkb.state_mut()) {
        st.restore_x11_state(snap);
    }
    let Some(win_ev) = win_ev else {
        return;
    };
    let wid = make_window_id(window);
    let assumed_host_mods =
        if active_window == Some(window) { live_mods } else { ModifiersState::empty() };
    if event_mods != assumed_host_mods {
        emit(wid, WindowEvent::ModifiersChanged(Modifiers::from(event_mods)));
        emit(wid, win_ev);
        emit(wid, WindowEvent::ModifiersChanged(Modifiers::from(assumed_host_mods)));
    } else {
        emit(wid, win_ev);
    }
}

/// Pushes the key event (and any bracketing `ModifiersChanged`) produced by
/// [`emit_xkb_key_event_with_state`] into `events_sink`.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn push_xkb_key_event_with_state(
    xkb: &mut KeyboardContext,
    pressed_keys: &mut FxHashSet<u32>,
    active_window: Option<u32>,
    events_sink: &mut EventSink,
    window: u32,
    keycode: u32,
    pressed: bool,
    ev_state: u16,
) {
    emit_xkb_key_event_with_state(
        xkb, pressed_keys, active_window, window, keycode, pressed, ev_state,
        |wid, ev| events_sink.push_window_event(ev, wid),
    );
}

/// Emits `ModifiersChanged` for `active_window` matching `xkb`'s current state (or empty if `xkb`
/// has no active state), keeping the host synchronized after a keymap reload replaces `XkbState`.
pub(super) fn sync_active_window_modifiers(
    xkb: &mut KeyboardContext,
    active_window: Option<u32>,
    events_sink: &mut EventSink,
) {
    let Some(active) = active_window else {
        return;
    };
    let mods = xkb.state_mut().map_or(ModifiersState::empty(), |st| st.modifiers());
    events_sink.push_window_event(
        WindowEvent::ModifiersChanged(Modifiers::from(mods)),
        make_window_id(active),
    );
}

/// Outcome of applying an X11 `FocusIn` transition onto `active_window`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FocusHandoff {
    /// Previously active window defocused during handoff before activating the new window.
    pub(super) prev_win: Option<u32>,
    /// Whether the target window transitioned from unfocused to focused.
    pub(super) activate_new: bool,
}

/// Applies an X11 `FocusIn` handoff, first clearing any distinct previously active window's
/// composition entry, active state, and pressed keys (emitting default modifiers followed by
/// `WindowEvent::Focused(false)`) before activating `new_win` and emitting
/// `WindowEvent::Focused(true)`.
pub(super) fn apply_focus_in(
    active_window: &mut Option<u32>,
    pressed_keys: &mut FxHashSet<u32>,
    composing_windows: &mut FxHashSet<u32>,
    events_sink: &mut EventSink,
    new_win: u32,
) -> FocusHandoff {
    if *active_window == Some(new_win) {
        return FocusHandoff { prev_win: None, activate_new: false };
    }
    let prev_win = *active_window;
    if let Some(prev) = prev_win {
        composing_windows.remove(&prev);
        apply_focus_out(active_window, pressed_keys, events_sink, prev);
    }
    *active_window = Some(new_win);
    events_sink.push_window_event(WindowEvent::Focused(true), make_window_id(new_win));
    FocusHandoff { prev_win, activate_new: true }
}

/// Clears `active_window` and `pressed_keys` and emits default modifiers followed by
/// `WindowEvent::Focused(false)` when `window` is currently active.
pub(super) fn apply_focus_out(
    active_window: &mut Option<u32>,
    pressed_keys: &mut FxHashSet<u32>,
    events_sink: &mut EventSink,
    window: u32,
) -> bool {
    if *active_window != Some(window) {
        return false;
    }
    *active_window = None;
    pressed_keys.clear();
    let wid = make_window_id(window);
    events_sink.push_window_event(WindowEvent::ModifiersChanged(Modifiers::default()), wid);
    events_sink.push_window_event(WindowEvent::Focused(false), wid);
    true
}

/// Removes `xwin` from `composing_windows` and clears `active_window` and `pressed_keys` when
/// `xwin` is currently focused.
pub(super) fn clear_destroyed_window_focus(
    active_window: &mut Option<u32>,
    pressed_keys: &mut FxHashSet<u32>,
    composing_windows: &mut FxHashSet<u32>,
    xwin: u32,
) -> bool {
    composing_windows.remove(&xwin);
    if *active_window == Some(xwin) {
        *active_window = None;
        pressed_keys.clear();
        true
    } else {
        false
    }
}

/// Computes an XI2 valuator index from `(word_idx, bit)` without overflowing or wrapping `T`.
#[inline]
pub(super) fn xi_valuator_index<T: TryFrom<usize>>(word_idx: usize, bit: usize) -> Option<T> {
    word_idx.checked_mul(32).and_then(|base| base.checked_add(bit)).and_then(|i| T::try_from(i).ok())
}

/// Decodes XI2 smooth-scroll valuators for `sourceid`, consuming one `axisvalues` entry per set
/// mask bit before skipping indices outside `0..=u16::MAX` or unregistered valuators.
pub(super) fn decode_xi_scroll_valuators(
    sourceid: u16,
    valuator_mask: &[u32],
    axisvalues: &[xinput::Fp3232],
    valuators: &mut DeviceValuators,
) -> (f32, f32) {
    let mut val_idx = 0usize;
    let mut scroll_x = 0.0f32;
    let mut scroll_y = 0.0f32;
    'words: for (word_idx, &mask_word) in valuator_mask.iter().enumerate() {
        if mask_word == 0 {
            continue;
        }
        for bit in 0..32usize {
            if (mask_word & (1u32 << bit)) == 0 {
                continue;
            }
            let Some(&raw) = axisvalues.get(val_idx) else {
                break 'words;
            };
            val_idx += 1;
            let Some(val_num) = xi_valuator_index::<u16>(word_idx, bit) else {
                continue;
            };
            let value = fp3232_to_f64(raw);
            if let Some(info) = valuators.scroll.get_mut(&(sourceid, val_num)) {
                if info.increment.is_finite() && info.increment != 0.0 {
                    if let Some(prev) = info.last_value {
                        let delta = -((value - prev) / info.increment) as f32;
                        if delta.is_finite() && delta != 0.0 {
                            match info.axis {
                                ScrollAxis::Horizontal => scroll_x += delta,
                                ScrollAxis::Vertical => scroll_y += delta,
                            }
                        }
                    }
                }
                info.last_value = Some(value);
            }
        }
    }
    (scroll_x, scroll_y)
}

/// Decodes XI2 raw-motion valuators, consuming one `axisvalues_raw` entry per set mask bit before
/// skipping indices outside `0..=u32::MAX`, and returns `(dx, dy)` for axes `0` and `1`.
pub(super) fn decode_xi_raw_valuators(
    valuator_mask: &[u32],
    axisvalues_raw: &[xinput::Fp3232],
    mut emit: impl FnMut(u32, f64),
) -> (f64, f64) {
    let mut dx = 0.0;
    let mut dy = 0.0;
    let mut idx = 0usize;
    'words: for (word_idx, &mask_word) in valuator_mask.iter().enumerate() {
        if mask_word == 0 {
            continue;
        }
        for bit in 0..32usize {
            if (mask_word & (1u32 << bit)) == 0 {
                continue;
            }
            let Some(&raw) = axisvalues_raw.get(idx) else {
                break 'words;
            };
            idx += 1;
            let Some(axis) = xi_valuator_index::<u32>(word_idx, bit) else {
                continue;
            };
            let v = fp3232_to_f64(raw);
            if axis == 0 {
                dx = v;
            } else if axis == 1 {
                dy = v;
            }
            emit(axis, v);
        }
    }
    (dx, dy)
}