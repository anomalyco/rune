//! Wayland single `wl_seat` v1..=9 binding managing keyboard, pointer, touch, pinch gestures, and
//! persistent `zwp_text_input_v3`.

pub(crate) mod axis;
pub(crate) mod gestures;
pub(crate) mod keyboard;
pub(crate) mod pointer;
pub(crate) mod serial;
pub(crate) mod text_input;
pub(crate) mod touch;

use std::collections::HashMap;

use rune_core::linux_wayland::protocol::wl_seat::{self, Capability, WlSeat};
use rune_core::linux_wayland::{Connection, Dispatch, Proxy, QueueHandle, WEnum};
use rune_core::linux_wayland::wp::pointer_gestures::zv1::client::zwp_pointer_gesture_pinch_v1::ZwpPointerGesturePinchV1;

use crate::event::{Modifiers, Touch, TouchPhase, WindowEvent};
use crate::keyboard::ModifiersState;

use super::WAYLAND_DEVICE_ID;

use super::state::WaylandState;
use self::gestures::{PinchGestureData, cancel_pinch_gesture};
use self::keyboard::{KeyboardData, KeyboardState};
use self::pointer::{PointerData, PointerState};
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
    pub(crate) pinch_gesture: Option<ZwpPointerGesturePinchV1>,
    pub(crate) touch: Option<rune_core::linux_wayland::protocol::wl_touch::WlTouch>,
    pub(crate) touch_points: HashMap<i32, TouchPoint>,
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
            pinch_gesture: None,
            touch: None,
            touch_points: HashMap::new(),
            text_input: None,
            modifiers: ModifiersState::empty(),
            modifiers_pending: false,
        }
    }

    /// Ensures `zwp_text_input_v3` is bound for this seat when the manager is present.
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

        let ti_mgr = state.text_input_manager.clone();
        let cursor_shape_mgr = state.cursor_shape_manager.clone();
        let compositor = state.compositor.clone();
        let viewporter = state.viewporter.clone();
        let rel_ptr_mgr = state.relative_pointer_manager.clone();
        let gestures_mgr = state.pointer_gestures.clone();

        let Some(seat_global_name) = state.seats.get(&seat_id).map(|s| s.global_name) else {
            return;
        };
        let Some(seat) = state.seats.get_mut(&seat_id) else {
            return;
        };
        // `zwp_text_input_v3` belongs to the `wl_seat`, not to any individual capability: bind it
        // once and keep it alive across capability changes (destroy only on seat removal).
        seat.ensure_text_input(ti_mgr.as_ref(), qh);

        // Keyboard capability
        if has_kb && seat.keyboard.is_none() {
            let kb_proxy = proxy.get_keyboard(qh, KeyboardData { seat: proxy.clone() });
            seat.keyboard = KeyboardState::new(kb_proxy);
        } else if !has_kb {
            state.serial_tracker.lock().unwrap().on_keyboard_removed(seat_global_name);
            if let Some(mut kb) = seat.keyboard.take() {
                kb.stop_repeat(&mut state.timer_queue, &mut state.repeat_timer_seats);
                if kb.keyboard.version() >= 3 {
                    kb.keyboard.release();
                }
                for (&wid, win) in &state.windows {
                    if win.lock().unwrap().remove_seat_focus(&seat_id) {
                        state.events_sink.push_window_event(
                            WindowEvent::ModifiersChanged(Modifiers::default()),
                            wid,
                        );
                        state.events_sink.push_window_event(WindowEvent::Focused(false), wid);
                    }
                }
            }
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
            let rel_ptr = rel_ptr_mgr.as_ref().map(|m| m.get_relative_pointer(&ptr_proxy, qh, ()));
            seat.pinch_gesture = gestures_mgr
                .as_ref()
                .map(|m| m.get_pinch_gesture(&ptr_proxy, qh, PinchGestureData::default()));
            seat.pointer = Some(PointerState::new(
                ptr_proxy,
                shape_dev,
                cursor_surf,
                cursor_viewport,
                rel_ptr,
            ));
        } else if !has_ptr {
            state.serial_tracker.lock().unwrap().on_pointer_removed(seat_global_name);
            if let Some(pinch) = seat.pinch_gesture.take() {
                if let Some(pdata) = pinch.data::<PinchGestureData>() {
                    cancel_pinch_gesture(&mut state.events_sink, &state.windows, pdata);
                }
                pinch.destroy();
            }
            if let Some(ptr) = seat.pointer.take() {
                for win in state.windows.values() {
                    win.lock().unwrap().pointer_left(&ptr.pointer);
                }
                ptr.destroy();
            }
        }

        // Touch capability
        if has_touch && seat.touch.is_none() {
            seat.touch = Some(proxy.get_touch(qh, TouchData { seat: proxy.clone() }));
        } else if !has_touch {
            state.serial_tracker.lock().unwrap().on_touch_removed(seat_global_name);
            if let Some(touch) = seat.touch.take() {
                if touch.version() >= 3 {
                    touch.release();
                }
            }
            for win in state.windows.values() {
                win.lock().unwrap().clear_touches_for_seat(proxy);
            }
            for (id, tp) in seat.touch_points.drain() {
                if let Some(win) = state.windows.get(&tp.window_id) {
                    let scale = win.lock().unwrap().scale_factor;
                    state.events_sink.push_window_event(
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
    }
}