//! Wayland single `wl_seat` v1..=9 binding managing keyboard, pointer, touch, pinch gestures, and
//! persistent `zwp_text_input_v3`.

pub(crate) mod axis;
#[cfg(feature = "wayland-full")]
pub(crate) mod gestures;
pub(crate) mod keyboard;
pub(crate) mod pointer;
pub(crate) mod serial;
#[cfg(feature = "wayland-full")]
pub(crate) mod text_input;
pub(crate) mod touch;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rune_core::linux_wayland::backend::ObjectId;
use rune_core::linux_wayland::protocol::wl_seat::{self, Capability, WlSeat};
use rune_core::linux_wayland::{Connection, Dispatch, Proxy, QueueHandle, WEnum};
#[cfg(feature = "wayland-full")]
use rune_core::linux_wayland::wp::pointer_gestures::zv1::client::zwp_pointer_gesture_pinch_v1::ZwpPointerGesturePinchV1;

use crate::event::{Modifiers, Touch, TouchPhase, WindowEvent};
use crate::keyboard::ModifiersState;
use crate::unix::EventSink;
use crate::unix::poll_loop::{TimerId, TimerQueue};
use crate::window::WindowId;

use super::WAYLAND_DEVICE_ID;
use super::state::WaylandState;
use super::window::WaylandWindowState;
#[cfg(feature = "wayland-full")]
use self::gestures::{PinchGestureData, cancel_pinch_gesture};
use self::keyboard::{KeyboardData, KeyboardState};
use self::pointer::{PointerData, PointerState};
#[cfg(feature = "wayland-full")]
use self::text_input::{TextInputData, TextInputState};
use self::touch::{TouchData, TouchPoint};

/// User data attached to each `WlSeat`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SeatData;

/// Per-seat input devices bound on one `wl_seat` (v1..=9).
pub(crate) struct SeatState {
    pub(crate) global_name: u32,
    pub(crate) seat: WlSeat,
    pub(crate) keyboard: Option<KeyboardState>,
    pub(crate) pointer: Option<PointerState>,
    #[cfg(feature = "wayland-full")]
    pub(crate) pinch_gesture: Option<ZwpPointerGesturePinchV1>,
    pub(crate) touch: Option<rune_core::linux_wayland::protocol::wl_touch::WlTouch>,
    pub(crate) touch_points: HashMap<i32, TouchPoint>,
    #[cfg(feature = "wayland-full")]
    pub(crate) text_input: Option<TextInputState>,
    pub(crate) modifiers: ModifiersState,
    pub(crate) modifiers_pending: bool,
}

impl SeatState {
    pub(crate) fn new(global_name: u32, seat: WlSeat) -> Self {
        Self {
            global_name,
            seat,
            keyboard: None,
            pointer: None,
            #[cfg(feature = "wayland-full")]
            pinch_gesture: None,
            touch: None,
            touch_points: HashMap::new(),
            #[cfg(feature = "wayland-full")]
            text_input: None,
            modifiers: ModifiersState::empty(),
            modifiers_pending: false,
        }
    }

    /// Ensures `zwp_text_input_v3` is bound for this seat when the manager is present.
    #[cfg(feature = "wayland-full")]
    pub(crate) fn ensure_text_input(
        &mut self,
        manager: Option<
            &rune_core::linux_wayland::wp::text_input::zv3::client::zwp_text_input_manager_v3::ZwpTextInputManagerV3,
        >,
        qh: &QueueHandle<WaylandState>,
    ) {
        if self.text_input.is_none() {
            if let Some(mgr) = manager {
                let ti = mgr.get_text_input(&self.seat, qh, TextInputData { seat: self.seat.clone() });
                self.text_input = Some(TextInputState::new(ti));
            }
        }
    }
}

/// Releases a seat's `wl_keyboard`, cancels any active key-repeat timer, resets cached modifier
/// state, and clears seat keyboard focus from all open windows (emitting `ModifiersChanged`
/// before `Focused(false)` when a window loses its last focused seat).
pub(crate) fn teardown_seat_keyboard(
    seat: &mut SeatState,
    seat_id: &ObjectId,
    timer_queue: &mut TimerQueue,
    repeat_timer_seats: &mut HashMap<TimerId, ObjectId>,
    windows: &HashMap<WindowId, Arc<Mutex<WaylandWindowState>>>,
    events_sink: &mut EventSink,
) {
    seat.modifiers = ModifiersState::empty();
    seat.modifiers_pending = false;
    if let Some(mut kb) = seat.keyboard.take() {
        kb.stop_repeat(timer_queue, repeat_timer_seats);
        if kb.keyboard.version() >= 3 {
            kb.keyboard.release();
        }
    }
    for (&wid, win) in windows {
        if win.lock().unwrap().remove_seat_focus(seat_id) {
            events_sink.push_window_event(WindowEvent::ModifiersChanged(Modifiers::default()), wid);
            events_sink.push_window_event(WindowEvent::Focused(false), wid);
        }
    }
}

/// Cancels and destroys a seat's pinch gesture, removes the pointer from all windows'
/// `entered_pointers`, emits `CursorLeft` if the cleared surface is still open, and destroys the
/// pointer and its auxiliary protocol objects.
pub(crate) fn teardown_seat_pointer(
    seat: &mut SeatState,
    windows: &HashMap<WindowId, Arc<Mutex<WaylandWindowState>>>,
    events_sink: &mut EventSink,
) {
    #[cfg(feature = "wayland-full")]
    if let Some(pinch) = seat.pinch_gesture.take() {
        if let Some(pdata) = pinch.data::<PinchGestureData>() {
            cancel_pinch_gesture(events_sink, windows, pdata);
        }
        pinch.destroy();
    }
    if let Some(mut ptr) = seat.pointer.take() {
        for win in windows.values() {
            win.lock().unwrap().pointer_left(&ptr.pointer);
        }
        if let Some(window_id) = ptr.clear_surface_focus() {
            if windows.contains_key(&window_id) {
                events_sink.push_window_event(
                    WindowEvent::CursorLeft { device_id: WAYLAND_DEVICE_ID },
                    window_id,
                );
            }
        }
        ptr.destroy();
    }
}

/// Releases a seat's `wl_touch` (v3+), prunes its entries from every window's `active_touches`,
/// and emits `TouchPhase::Cancelled` for all in-flight touch points on open windows.
pub(crate) fn teardown_seat_touch(
    seat: &mut SeatState,
    windows: &HashMap<WindowId, Arc<Mutex<WaylandWindowState>>>,
    events_sink: &mut EventSink,
) {
    if let Some(touch) = seat.touch.take() {
        if touch.version() >= 3 {
            touch.release();
        }
    }
    for win in windows.values() {
        win.lock().unwrap().clear_touches_for_seat(&seat.seat);
    }
    for (id, tp) in seat.touch_points.drain() {
        if let Some(win) = windows.get(&tp.window_id) {
            let scale = win.lock().unwrap().scale_factor;
            events_sink.push_window_event(
                WindowEvent::Touch(Touch {
                    device_id: WAYLAND_DEVICE_ID,
                    phase: TouchPhase::Cancelled,
                    location: tp.location.to_physical(scale),
                    force: None,
                    id: id as u64,
                }),
                tp.window_id,
            );
        }
    }
}

impl Dispatch<WlSeat, SeatData> for WaylandState {
    fn event(
        state: &mut Self,
        proxy: &WlSeat,
        event: wl_seat::Event,
        _data: &SeatData,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_seat::Event::Capabilities { capabilities: WEnum::Value(caps) } = event else {
            return;
        };
        let seat_id = proxy.id();
        let has_kb = caps.contains(Capability::Keyboard);
        let has_ptr = caps.contains(Capability::Pointer);
        let has_touch = caps.contains(Capability::Touch);

        #[cfg(feature = "wayland-full")]
        let ti_mgr = state.text_input_manager.clone();
        let cursor_shape_mgr = state.cursor_shape_manager.clone();
        let compositor = state.compositor.clone();
        let viewporter = state.viewporter.clone();
        #[cfg(feature = "wayland-full")]
        let rel_ptr_mgr = state.relative_pointer_manager.clone();
        #[cfg(feature = "wayland-full")]
        let gestures_mgr = state.pointer_gestures.clone();

        let Some(seat_global_name) = state.seats.get(&seat_id).map(|s| s.global_name) else {
            return;
        };
        let Some(seat) = state.seats.get_mut(&seat_id) else {
            return;
        };
        // `zwp_text_input_v3` belongs to the `wl_seat`, not to any individual capability: bind it
        // once and keep it alive across capability changes (destroy only on seat removal).
        #[cfg(feature = "wayland-full")]
        seat.ensure_text_input(ti_mgr.as_ref(), qh);

        // Keyboard capability
        if has_kb && seat.keyboard.is_none() {
            let kb_proxy = proxy.get_keyboard(qh, KeyboardData { seat: proxy.clone() });
            seat.keyboard = KeyboardState::new(kb_proxy);
        } else if !has_kb {
            state.serial_tracker.lock().unwrap().on_keyboard_removed(seat_global_name);
            teardown_seat_keyboard(
                seat,
                &seat_id,
                &mut state.timer_queue,
                &mut state.repeat_timer_seats,
                &state.windows,
                &mut state.events_sink,
            );
        }

        // Pointer capability
        if has_ptr && seat.pointer.is_none() {
            let ptr_proxy = proxy.get_pointer(qh, PointerData { seat: proxy.clone() });
            let shape_dev = cursor_shape_mgr.as_ref().map(|m| m.get_pointer(&ptr_proxy, qh, ()));
            let cursor_surf = compositor.as_ref().map(|c| c.create_surface(qh, ()));
            let cursor_viewport = cursor_surf
                .as_ref()
                .zip(viewporter.as_ref())
                .map(|(surf, vp)| vp.get_viewport(surf, qh, ()));
            #[cfg(feature = "wayland-full")]
            let rel_ptr = rel_ptr_mgr.as_ref().map(|m| m.get_relative_pointer(&ptr_proxy, qh, ()));
            #[cfg(feature = "wayland-full")]
            {
                seat.pinch_gesture = gestures_mgr
                    .as_ref()
                    .map(|m| m.get_pinch_gesture(&ptr_proxy, qh, PinchGestureData::default()));
            }
            seat.pointer = Some(PointerState::new(
                ptr_proxy,
                shape_dev,
                cursor_surf,
                cursor_viewport,
                #[cfg(feature = "wayland-full")]
                rel_ptr,
            ));
        } else if !has_ptr {
            state.serial_tracker.lock().unwrap().on_pointer_removed(seat_global_name);
            teardown_seat_pointer(seat, &state.windows, &mut state.events_sink);
        }

        // Touch capability
        if has_touch && seat.touch.is_none() {
            seat.touch = Some(proxy.get_touch(qh, TouchData { seat: proxy.clone() }));
        } else if !has_touch {
            state.serial_tracker.lock().unwrap().on_touch_removed(seat_global_name);
            teardown_seat_touch(seat, &state.windows, &mut state.events_sink);
        }
    }
}

#[cfg(test)]
mod tests;