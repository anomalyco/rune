//! Wayland `wl_pointer` (v1..=9 with `AxisValue120`), relative pointer, and pointer constraints.

use std::time::Duration;

use rune_wayland::protocol::wl_pointer::{self, Axis, ButtonState, WlPointer};
use rune_wayland::protocol::wl_seat::WlSeat;
use rune_wayland::protocol::wl_surface::WlSurface;
use rune_wayland::{Connection, Dispatch, Proxy, QueueHandle, WEnum};
use rune_wayland::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::WpCursorShapeDeviceV1;
#[cfg(feature = "wayland-full")]
use rune_wayland::wp::pointer_constraints::zv1::client::zwp_confined_pointer_v1::{
    self, ZwpConfinedPointerV1,
};
#[cfg(feature = "wayland-full")]
use rune_wayland::wp::pointer_constraints::zv1::client::zwp_locked_pointer_v1::{
    self, ZwpLockedPointerV1,
};
#[cfg(feature = "wayland-full")]
use rune_wayland::wp::pointer_constraints::zv1::client::zwp_pointer_constraints_v1::{
    self, ZwpPointerConstraintsV1,
};
#[cfg(feature = "wayland-full")]
use rune_wayland::wp::pointer_warp::v1::client::wp_pointer_warp_v1::{
    self, WpPointerWarpV1,
};
#[cfg(feature = "wayland-full")]
use rune_wayland::wp::relative_pointer::zv1::client::zwp_relative_pointer_manager_v1::{
    self, ZwpRelativePointerManagerV1,
};
#[cfg(feature = "wayland-full")]
use rune_wayland::wp::relative_pointer::zv1::client::zwp_relative_pointer_v1::{
    self, ZwpRelativePointerV1,
};
use rune_wayland::wp::viewporter::client::wp_viewport::WpViewport;

use crate::dpi::LogicalPosition;
#[cfg(feature = "wayland-full")]
use crate::event::{DeviceEvent, DeviceEvents};
use crate::event::{ElementState, MouseButton, TouchPhase, WindowEvent};
use crate::window::WindowId;

use super::super::cursor::{CursorBufferCache, apply_pointer_cursor};
use super::super::state::WaylandState;
use super::super::window::WindowPointerRef;
use super::super::{WAYLAND_DEVICE_ID, make_window_id};
use super::axis::{PendingAxisFrame, translate_axis_frame};

/// User data attached to each `WlPointer`.
#[derive(Debug, Clone)]
pub(crate) struct PointerData {
    pub(crate) seat: WlSeat,
}

/// Per-seat pointer state.
pub(crate) struct PointerState {
    pub(crate) pointer: WlPointer,
    pub(crate) shape_device: Option<WpCursorShapeDeviceV1>,
    pub(crate) cursor_surface: Option<WlSurface>,
    pub(crate) cursor_viewport: Option<WpViewport>,
    pub(crate) cursor_buffer: CursorBufferCache,
    #[cfg(feature = "wayland-full")]
    pub(crate) relative_pointer: Option<ZwpRelativePointerV1>,
    pub(crate) surface: Option<WindowId>,
    pub(crate) position: LogicalPosition<f64>,
    pub(crate) latest_enter_serial: Option<u32>,
    pub(crate) latest_button_serial: u32,
    pub(crate) held_buttons: Vec<u32>,
    pub(crate) pending_axis: PendingAxisFrame,
    pub(crate) pending_axis_time_ms: Option<u32>,
    pub(crate) has_pending_axis: bool,
    pub(crate) scroll_phase: TouchPhase,
}

impl PointerState {
    pub(crate) fn new(
        pointer: WlPointer,
        shape_device: Option<WpCursorShapeDeviceV1>,
        cursor_surface: Option<WlSurface>,
        cursor_viewport: Option<WpViewport>,
        #[cfg(feature = "wayland-full")] relative_pointer: Option<ZwpRelativePointerV1>,
    ) -> Self {
        Self {
            pointer,
            shape_device,
            cursor_surface,
            cursor_viewport,
            cursor_buffer: CursorBufferCache::new(),
            #[cfg(feature = "wayland-full")]
            relative_pointer,
            surface: None,
            position: LogicalPosition::new(0.0, 0.0),
            latest_enter_serial: None,
            latest_button_serial: 0,
            held_buttons: Vec::new(),
            pending_axis: PendingAxisFrame::default(),
            pending_axis_time_ms: None,
            has_pending_axis: false,
            scroll_phase: TouchPhase::Ended,
        }
    }

    pub(crate) fn record_button(&mut self, button: u32, pressed: bool) {
        record_pointer_button(&mut self.held_buttons, button, pressed);
    }

    pub(crate) fn take_held_buttons(&mut self) -> bool {
        take_held_pointer_buttons(&mut self.held_buttons)
    }

    pub(crate) fn clear_surface_focus(&mut self) -> Option<WindowId> {
        let prev = self.surface.take();
        self.latest_enter_serial = None;
        self.held_buttons.clear();
        self.scroll_phase = TouchPhase::Ended;
        self.pending_axis = PendingAxisFrame::default();
        self.pending_axis_time_ms = None;
        self.has_pending_axis = false;
        self.cursor_buffer.clear();
        prev
    }

    pub(crate) fn destroy(mut self) {
        #[cfg(feature = "wayland-full")]
        if let Some(rel) = self.relative_pointer.take() {
            rel.destroy();
        }
        if let Some(shape) = self.shape_device.take() {
            shape.destroy();
        }
        if let Some(vp) = self.cursor_viewport.take() {
            vp.destroy();
        }
        self.cursor_buffer.clear();
        if let Some(surf) = self.cursor_surface.take() {
            surf.destroy();
        }
        if self.pointer.version() >= 3 {
            self.pointer.release();
        }
    }
}

/// Returns whether a `wl_pointer.leave` for `leaving` should clear the pointer's current surface.
#[inline]
pub(crate) fn should_clear_pointer_surface(
    current: Option<WindowId>,
    leaving: WindowId,
    current_still_open: bool,
) -> bool {
    current.is_some_and(|id| id == leaving || !current_still_open)
}

/// Updates the set of pointer button codes currently held on the focused Wayland surface.
#[inline]
pub(crate) fn record_pointer_button(held: &mut Vec<u32>, button: u32, pressed: bool) {
    if pressed {
        if !held.contains(&button) {
            held.push(button);
        }
    } else {
        held.retain(|&b| b != button);
    }
}

/// Clears tracked held pointer buttons and returns whether any button was still down.
#[inline]
pub(crate) fn take_held_pointer_buttons(held: &mut Vec<u32>) -> bool {
    let had = !held.is_empty();
    held.clear();
    had
}

/// Maps a Linux `input-event-codes.h` pointer button code to [`MouseButton`], mapping both the
/// standard thumb-button codes (`BTN_SIDE` / `BTN_EXTRA`) and dedicated navigation codes
/// (`BTN_BACK` / `BTN_FORWARD`) to `Back` / `Forward`.
#[inline]
pub(crate) const fn wayland_button_to_mouse(button: u32) -> MouseButton {
    const BTN_LEFT: u32 = 0x110;
    const BTN_RIGHT: u32 = 0x111;
    const BTN_MIDDLE: u32 = 0x112;
    const BTN_SIDE: u32 = 0x113;
    const BTN_EXTRA: u32 = 0x114;
    const BTN_FORWARD: u32 = 0x115;
    const BTN_BACK: u32 = 0x116;

    match button {
        BTN_LEFT => MouseButton::Left,
        BTN_RIGHT => MouseButton::Right,
        BTN_MIDDLE => MouseButton::Middle,
        BTN_SIDE | BTN_BACK => MouseButton::Back,
        BTN_EXTRA | BTN_FORWARD => MouseButton::Forward,
        other => MouseButton::Other(other as u16),
    }
}

fn flush_axis_frame(state: &mut WaylandState, seat_id: &rune_wayland::backend::ObjectId) {
    let Some(seat) = state.seats.get_mut(seat_id) else {
        return;
    };
    let Some(ptr) = seat.pointer.as_mut() else {
        return;
    };
    if !ptr.has_pending_axis {
        return;
    }
    ptr.has_pending_axis = false;
    let frame = std::mem::take(&mut ptr.pending_axis);
    let time = ptr.pending_axis_time_ms.take().map(|ms| Duration::from_millis(u64::from(ms)));
    let Some(window_id) = ptr.surface else {
        return;
    };
    let Some(win) = state.windows.get(&window_id) else {
        return;
    };
    let scale = win.lock().unwrap().scale_factor;
    let framed = ptr.pointer.version() >= 5;
    if let Some((delta, phase, source)) =
        translate_axis_frame(frame, scale, framed, &mut ptr.scroll_phase)
    {
        state.events_sink.push_window_event(
            WindowEvent::MouseWheel { device_id: WAYLAND_DEVICE_ID, delta, phase, source, inverted: None, momentum: None, may_begin: None, momentum_follows: None, time },
            window_id,
        );
    }
}

impl Dispatch<WlPointer, PointerData> for WaylandState {
    fn event(
        state: &mut Self,
        proxy: &WlPointer,
        event: wl_pointer::Event,
        data: &PointerData,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let seat_id = data.seat.id();
        let seat_global = state.seats.get(&seat_id).map(|s| s.global_name);
        let framed = proxy.version() >= 5;

        match event {
            wl_pointer::Event::Enter { serial, surface, surface_x, surface_y } => {
                if let Some(seat_name) = seat_global {
                    state.serial_tracker.lock().unwrap().on_pointer_enter(seat_name, surface.id().protocol_id());
                }
                let window_id = make_window_id(&surface);
                let position = LogicalPosition::new(surface_x, surface_y);
                let prev_surface = state
                    .seats
                    .get(&seat_id)
                    .and_then(|s| s.pointer.as_ref())
                    .and_then(|p| p.surface);
                if let Some(prev_id) = prev_surface
                    && prev_id != window_id
                {
                    let lost_capture = state
                        .seats
                        .get_mut(&seat_id)
                        .and_then(|s| s.pointer.as_mut())
                        .is_some_and(PointerState::take_held_buttons);
                    if let Some(prev_win) = state.windows.get(&prev_id) {
                        prev_win.lock().unwrap().pointer_left(proxy);
                        if lost_capture {
                            state.events_sink.push_window_event(WindowEvent::CaptureLost, prev_id);
                        }
                    }
                }
                let Some(win) = state.windows.get(&window_id).cloned() else {
                    if let Some(ptr) = state.seats.get_mut(&seat_id).and_then(|s| s.pointer.as_mut())
                    {
                        ptr.clear_surface_focus();
                    }
                    return;
                };
                let (scale, cursor, visible) = {
                    let mut st = win.lock().unwrap();
                    let latest_button_serial = state
                        .seats
                        .get(&seat_id)
                        .and_then(|s| s.pointer.as_ref())
                        .map_or(0, |p| p.latest_button_serial);
                    st.pointer_entered(WindowPointerRef {
                        pointer: proxy.clone(),
                        seat: data.seat.clone(),
                        position,
                        needs_cursor_resync: false,
                        #[cfg(feature = "wayland-full")]
                        latest_enter_serial: Some(serial),
                        latest_button_serial,
                    });
                    st.cursor_dirty = false;
                    (st.scale_factor, st.cursor.clone(), st.cursor_visible)
                };
                if let Some(ptr) = state.seats.get_mut(&seat_id).and_then(|s| s.pointer.as_mut()) {
                    ptr.surface = Some(window_id);
                    ptr.position = position;
                    ptr.latest_enter_serial = Some(serial);
                    ptr.scroll_phase = TouchPhase::Ended;
                    apply_pointer_cursor(
                        &ptr.pointer,
                        ptr.shape_device.as_ref(),
                        ptr.cursor_surface.as_ref(),
                        ptr.cursor_viewport.as_ref(),
                        &mut ptr.cursor_buffer,
                        state.shm.as_ref(),
                        qh,
                        serial,
                        &cursor,
                        visible,
                        scale,
                    );
                }
                state.events_sink.push_window_event(
                    WindowEvent::CursorEntered { device_id: WAYLAND_DEVICE_ID },
                    window_id,
                );
                state.events_sink.push_window_event(
                    WindowEvent::CursorMoved {
                        device_id: WAYLAND_DEVICE_ID,
                        position: position.to_physical(scale),
                        time: None,
                    },
                    window_id,
                );
            }
            wl_pointer::Event::Leave { surface, .. } => {
                if let Some(seat_name) = seat_global {
                    state.serial_tracker.lock().unwrap().on_pointer_leave(seat_name, surface.id().protocol_id());
                }
                let window_id = make_window_id(&surface);
                let (cleared, lost_capture) = if let Some(ptr) =
                    state.seats.get_mut(&seat_id).and_then(|s| s.pointer.as_mut())
                {
                    let current_still_open =
                        ptr.surface.is_some_and(|id| state.windows.contains_key(&id));
                    if should_clear_pointer_surface(ptr.surface, window_id, current_still_open) {
                        let had_held = ptr.take_held_buttons();
                        let prev = ptr.clear_surface_focus();
                        (prev, had_held && prev == Some(window_id))
                    } else {
                        (None, false)
                    }
                } else {
                    (None, false)
                };
                if let Some(win) = state.windows.get(&window_id) {
                    let was_entered = {
                        let mut st = win.lock().unwrap();
                        let before = st.entered_pointers.len();
                        st.pointer_left(proxy);
                        st.entered_pointers.len() != before
                    };
                    if was_entered || cleared == Some(window_id) {
                        // Wayland keeps an implicit grab while a button is held, so a leave with a
                        // button still down means the grab is gone and no release will follow.
                        if lost_capture {
                            state.events_sink.push_window_event(WindowEvent::CaptureLost, window_id);
                        }
                        state.events_sink.push_window_event(
                            WindowEvent::CursorLeft { device_id: WAYLAND_DEVICE_ID },
                            window_id,
                        );
                    }
                }
            }
            wl_pointer::Event::Motion { time, surface_x, surface_y } => {
                let position = LogicalPosition::new(surface_x, surface_y);
                let window_id = state
                    .seats
                    .get_mut(&seat_id)
                    .and_then(|s| s.pointer.as_mut())
                    .and_then(|p| {
                        p.position = position;
                        p.surface
                    });
                let Some(window_id) = window_id else {
                    return;
                };
                let Some(win) = state.windows.get(&window_id) else {
                    return;
                };
                let scale = {
                    let mut st = win.lock().unwrap();
                    st.update_pointer_position(proxy, position);
                    st.scale_factor
                };
                state.events_sink.push_window_event(
                    WindowEvent::CursorMoved {
                        device_id: WAYLAND_DEVICE_ID,
                        position: position.to_physical(scale),
                        time: Some(Duration::from_millis(u64::from(time))),
                    },
                    window_id,
                );
            }
            wl_pointer::Event::Button { serial, time, button, state: WEnum::Value(btn_state) } => {
                let pressed = matches!(btn_state, ButtonState::Pressed);
                if let Some(seat_name) = seat_global {
                    state.serial_tracker.lock().unwrap().on_pointer_button(seat_name, serial, pressed);
                }
                let window_id = state
                    .seats
                    .get_mut(&seat_id)
                    .and_then(|s| s.pointer.as_mut())
                    .and_then(|p| {
                        p.latest_button_serial = serial;
                        p.surface
                    });
                let Some(window_id) = window_id else {
                    return;
                };
                let resync_move = if let Some(win) = state.windows.get(&window_id) {
                    win.lock().unwrap().update_pointer_button_serial(proxy, serial, pressed)
                } else {
                    return;
                };
                let el_state = match btn_state {
                    ButtonState::Pressed => ElementState::Pressed,
                    ButtonState::Released => ElementState::Released,
                    _ => return,
                };
                if let Some(ptr) = state.seats.get_mut(&seat_id).and_then(|s| s.pointer.as_mut()) {
                    ptr.record_button(button, pressed);
                }
                if let Some((position, scale)) = resync_move {
                    state.events_sink.push_window_event(
                        WindowEvent::CursorMoved {
                            device_id: WAYLAND_DEVICE_ID,
                            position: position.to_physical(scale),
                            time: None,
                        },
                        window_id,
                    );
                }
                state.events_sink.push_window_event(
                    WindowEvent::MouseInput {
                        device_id: WAYLAND_DEVICE_ID,
                        state: el_state,
                        button: wayland_button_to_mouse(button),
                        time: Some(Duration::from_millis(u64::from(time))),
                    },
                    window_id,
                );
            }
            wl_pointer::Event::Axis { time, axis: WEnum::Value(axis), value } => {
                if let Some(ptr) = state.seats.get_mut(&seat_id).and_then(|s| s.pointer.as_mut()) {
                    match axis {
                        Axis::HorizontalScroll => ptr.pending_axis.horizontal.add_absolute(value),
                        Axis::VerticalScroll => ptr.pending_axis.vertical.add_absolute(value),
                        _ => {}
                    }
                    ptr.pending_axis_time_ms = Some(time);
                    ptr.has_pending_axis = true;
                }
                if !framed {
                    flush_axis_frame(state, &seat_id);
                }
            }
            wl_pointer::Event::AxisSource { axis_source: WEnum::Value(source) } => {
                if let Some(ptr) = state.seats.get_mut(&seat_id).and_then(|s| s.pointer.as_mut()) {
                    ptr.pending_axis.source = Some(source);
                    ptr.has_pending_axis = true;
                }
            }
            wl_pointer::Event::AxisStop { time, axis: WEnum::Value(axis) } => {
                if let Some(ptr) = state.seats.get_mut(&seat_id).and_then(|s| s.pointer.as_mut()) {
                    match axis {
                        Axis::HorizontalScroll => ptr.pending_axis.horizontal.stop = true,
                        Axis::VerticalScroll => ptr.pending_axis.vertical.stop = true,
                        _ => {}
                    }
                    ptr.pending_axis_time_ms = Some(time);
                    ptr.has_pending_axis = true;
                }
            }
            wl_pointer::Event::AxisDiscrete { axis: WEnum::Value(axis), discrete } => {
                if let Some(ptr) = state.seats.get_mut(&seat_id).and_then(|s| s.pointer.as_mut()) {
                    match axis {
                        Axis::HorizontalScroll => {
                            ptr.pending_axis.horizontal.add_discrete(discrete);
                        }
                        Axis::VerticalScroll => ptr.pending_axis.vertical.add_discrete(discrete),
                        _ => {}
                    }
                    ptr.has_pending_axis = true;
                }
            }
            wl_pointer::Event::AxisValue120 { axis: WEnum::Value(axis), value120 } => {
                if let Some(ptr) = state.seats.get_mut(&seat_id).and_then(|s| s.pointer.as_mut()) {
                    match axis {
                        Axis::HorizontalScroll => {
                            ptr.pending_axis.horizontal.add_value120(value120);
                        }
                        Axis::VerticalScroll => ptr.pending_axis.vertical.add_value120(value120),
                        _ => {}
                    }
                    ptr.has_pending_axis = true;
                }
            }
            wl_pointer::Event::Frame => flush_axis_frame(state, &seat_id),
            _ => {}
        }
    }
}

#[cfg(feature = "wayland-full")]
impl Dispatch<ZwpRelativePointerManagerV1, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &ZwpRelativePointerManagerV1,
        _event: zwp_relative_pointer_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

#[cfg(feature = "wayland-full")]
impl Dispatch<ZwpRelativePointerV1, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _proxy: &ZwpRelativePointerV1,
        event: zwp_relative_pointer_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let zwp_relative_pointer_v1::Event::RelativeMotion { dx_unaccel, dy_unaccel, .. } = event
        {
            let allow = match state.device_events {
                DeviceEvents::Always => true,
                DeviceEvents::WhenFocused => state.any_window_focused(),
                DeviceEvents::Never => false,
            };
            if allow {
                state.events_sink.push_device_event(
                    DeviceEvent::MouseMotion { delta: (dx_unaccel, dy_unaccel) },
                    WAYLAND_DEVICE_ID,
                );
                if dx_unaccel != 0.0 {
                    state.events_sink.push_device_event(
                        DeviceEvent::Motion { axis: 0, value: dx_unaccel },
                        WAYLAND_DEVICE_ID,
                    );
                }
                if dy_unaccel != 0.0 {
                    state.events_sink.push_device_event(
                        DeviceEvent::Motion { axis: 1, value: dy_unaccel },
                        WAYLAND_DEVICE_ID,
                    );
                }
            }
        }
    }
}

#[cfg(feature = "wayland-full")]
impl Dispatch<ZwpPointerConstraintsV1, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &ZwpPointerConstraintsV1,
        _event: zwp_pointer_constraints_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

#[cfg(feature = "wayland-full")]
impl Dispatch<ZwpLockedPointerV1, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &ZwpLockedPointerV1,
        _event: zwp_locked_pointer_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

#[cfg(feature = "wayland-full")]
impl Dispatch<ZwpConfinedPointerV1, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &ZwpConfinedPointerV1,
        _event: zwp_confined_pointer_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

#[cfg(feature = "wayland-full")]
impl Dispatch<WpPointerWarpV1, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &WpPointerWarpV1,
        _event: wp_pointer_warp_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}