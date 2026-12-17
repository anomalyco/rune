//! Wayland `wl_touch` handling with active-touch serial tracking for interactive xdg-shell ops.

use rune_core::linux_wayland::protocol::wl_seat::WlSeat;
use rune_core::linux_wayland::protocol::wl_touch::{self, WlTouch};
use rune_core::linux_wayland::{Connection, Dispatch, Proxy, QueueHandle};

use crate::dpi::LogicalPosition;
use crate::event::{Touch, TouchPhase, WindowEvent};
use crate::window::WindowId;

use super::super::state::WaylandState;
use super::super::{WAYLAND_DEVICE_ID, make_window_id};

/// User data attached to each `WlTouch`.
#[derive(Debug, Clone)]
pub(crate) struct TouchData {
    pub(crate) seat: WlSeat,
}

/// Active touch contact tracked per `(seat, id)`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TouchPoint {
    pub(crate) window_id: WindowId,
    pub(crate) location: LogicalPosition<f64>,
}

impl Dispatch<WlTouch, TouchData> for WaylandState {
    fn event(
        state: &mut Self,
        _proxy: &WlTouch,
        event: wl_touch::Event,
        data: &TouchData,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let seat_id = data.seat.id();
        let seat_global = state.seats.get(&seat_id).map(|s| s.global_name);
        match event {
            wl_touch::Event::Down { serial, surface, id, x, y, .. } => {
                if let Some(seat_name) = seat_global {
                    state.serial_tracker.lock().unwrap().on_touch_down(seat_name, surface.id().protocol_id(), serial);
                }
                let window_id = make_window_id(&surface);
                let Some(win) = state.windows.get(&window_id) else {
                    return;
                };
                let scale = {
                    let mut st = win.lock().unwrap();
                    st.touch_down(id, data.seat.clone(), serial);
                    st.scale_factor
                };
                let loc = LogicalPosition::new(x, y);
                if let Some(seat) = state.seats.get_mut(&seat_id) {
                    seat.touch_points.insert(id, TouchPoint { window_id, location: loc });
                }
                state.events_sink.push_window_event(
                    WindowEvent::Touch(Touch {
                        device_id: WAYLAND_DEVICE_ID,
                        phase: TouchPhase::Started,
                        location: loc.to_physical(scale),
                        force: None,
                        id: id as u64,
                    }),
                    window_id,
                );
            }
            wl_touch::Event::Up { id, .. } => {
                let Some(tp) = state
                    .seats
                    .get_mut(&seat_id)
                    .and_then(|s| s.touch_points.remove(&id))
                else {
                    return;
                };
                let Some(win) = state.windows.get(&tp.window_id) else {
                    return;
                };
                let scale = {
                    let mut st = win.lock().unwrap();
                    st.touch_up(id, &data.seat);
                    st.scale_factor
                };
                state.events_sink.push_window_event(
                    WindowEvent::Touch(Touch {
                        device_id: WAYLAND_DEVICE_ID,
                        phase: TouchPhase::Ended,
                        location: tp.location.to_physical(scale),
                        force: None,
                        id: id as u64,
                    }),
                    tp.window_id,
                );
            }
            wl_touch::Event::Motion { id, x, y, .. } => {
                let loc = LogicalPosition::new(x, y);
                let Some(window_id) = state
                    .seats
                    .get_mut(&seat_id)
                    .and_then(|s| s.touch_points.get_mut(&id))
                    .map(|tp| {
                        tp.location = loc;
                        tp.window_id
                    })
                else {
                    return;
                };
                let Some(win) = state.windows.get(&window_id) else {
                    return;
                };
                let scale = win.lock().unwrap().scale_factor;
                state.events_sink.push_window_event(
                    WindowEvent::Touch(Touch {
                        device_id: WAYLAND_DEVICE_ID,
                        phase: TouchPhase::Moved,
                        location: loc.to_physical(scale),
                        force: None,
                        id: id as u64,
                    }),
                    window_id,
                );
            }
            wl_touch::Event::Cancel => {
                let drained: Vec<(i32, TouchPoint)> = state
                    .seats
                    .get_mut(&seat_id)
                    .map(|s| s.touch_points.drain().collect())
                    .unwrap_or_default();
                for (id, tp) in drained {
                    let Some(win) = state.windows.get(&tp.window_id) else {
                        continue;
                    };
                    let scale = {
                        let mut st = win.lock().unwrap();
                        st.touch_up(id, &data.seat);
                        st.scale_factor
                    };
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
            _ => {}
        }
    }
}