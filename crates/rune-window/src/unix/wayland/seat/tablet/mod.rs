//! Wayland `tablet-v2` (`zwp_tablet_manager_v2` / `zwp_tablet_seat_v2` / `zwp_tablet_tool_v2`)
//! stylus input, frame-batched into pointer, button, and wheel [`WindowEvent`]s.
//!
//! `zwp_tablet_v2` proxies stay alive until `removed` or seat teardown because
//! `zwp_tablet_tool_v2.proximity_in` references them as an object argument. `zwp_tablet_pad_v2`
//! and its child group/ring/strip/dial objects are accepted and destroyed cleanly without leaking.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rune_core::FxHashMap;
use rune_wayland::backend::ObjectId;
use rune_wayland::protocol::wl_seat::WlSeat;
use rune_wayland::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::WpCursorShapeDeviceV1;
use rune_wayland::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
use rune_wayland::wp::tablet::zv2::client::{
    zwp_tablet_manager_v2::{self, ZwpTabletManagerV2},
    zwp_tablet_pad_dial_v2::ZwpTabletPadDialV2,
    zwp_tablet_pad_group_v2::{self, ZwpTabletPadGroupV2},
    zwp_tablet_pad_ring_v2::ZwpTabletPadRingV2,
    zwp_tablet_pad_strip_v2::ZwpTabletPadStripV2,
    zwp_tablet_pad_v2::{self, ZwpTabletPadV2},
    zwp_tablet_seat_v2::{self, ZwpTabletSeatV2},
    zwp_tablet_tool_v2::{self, ButtonState, Type as ToolType, ZwpTabletToolV2},
    zwp_tablet_v2::{self, ZwpTabletV2},
};
use rune_wayland::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop, event_created_child};

use crate::cursor::Cursor;
use crate::event::{
    ElementState, MouseScrollSource, TouchPhase, WindowEvent,
};
use crate::platform::stylus::StylusToolKind;
use crate::unix::EventSink;
use crate::window::WindowId;

use super::super::cursor::cursor_icon_to_shape;
use super::super::state::WaylandState;
use super::super::window::WaylandWindowState;
use super::super::{WAYLAND_DEVICE_ID, make_window_id};
use super::SeatState;
mod machine;

use self::machine::{TabletToolMachine, ToolAction, tablet_button_to_mouse};

/// User data attached to each `ZwpTabletSeatV2`.
#[derive(Debug, Clone)]
pub(crate) struct TabletSeatData {
    pub(crate) seat: WlSeat,
}

struct TabletToolState {
    tool: ZwpTabletToolV2,
    shape_device: Option<WpCursorShapeDeviceV1>,
    /// Last `wl_surface` protocol ID seen in `proximity_in` (including foreign surfaces) for
    /// balanced `WaylandSerialTracker` enter/leave updates.
    wire_surface: Option<u32>,
    machine: TabletToolMachine,
}

impl TabletToolState {
    fn ensure_shape_device(
        &mut self,
        mgr: Option<&WpCursorShapeManagerV1>,
        qh: &QueueHandle<WaylandState>,
    ) {
        if self.shape_device.is_none()
            && let Some(mgr) = mgr
        {
            self.shape_device = Some(mgr.get_tablet_tool_v2(&self.tool, qh, ()));
        }
    }

    fn destroy(mut self) {
        if let Some(shape) = self.shape_device.take() {
            shape.destroy();
        }
        self.tool.destroy();
    }
}

struct TabletPadState {
    pad: ZwpTabletPadV2,
    groups: Vec<ZwpTabletPadGroupV2>,
}

impl TabletPadState {
    fn destroy(self) {
        for group in self.groups {
            group.destroy();
        }
        self.pad.destroy();
    }
}

/// Per-seat `zwp_tablet_seat_v2` and its live tablet, tool, and pad child proxies.
pub(crate) struct TabletSeatState {
    proxy: ZwpTabletSeatV2,
    tablets: FxHashMap<ObjectId, ZwpTabletV2>,
    tools: FxHashMap<ObjectId, TabletToolState>,
    pads: FxHashMap<ObjectId, TabletPadState>,
}

impl TabletSeatState {
    pub(crate) fn new(proxy: ZwpTabletSeatV2) -> Self {
        Self {
            proxy,
            tablets: FxHashMap::default(),
            tools: FxHashMap::default(),
            pads: FxHashMap::default(),
        }
    }

    pub(crate) fn on_window_closed(&mut self, window_id: WindowId) {
        for tool in self.tools.values_mut() {
            tool.machine.on_window_closed(window_id);
        }
    }

    pub(crate) fn sync_cursor_for_window(
        &mut self,
        window_id: WindowId,
        cursor: &Cursor,
        visible: bool,
        cursor_shape_mgr: Option<&WpCursorShapeManagerV1>,
        qh: &QueueHandle<WaylandState>,
    ) {
        for tool in self.tools.values_mut() {
            if let Some((wid, serial)) = tool.machine.focused_window()
                && wid == window_id
            {
                tool.ensure_shape_device(cursor_shape_mgr, qh);
                apply_tablet_tool_cursor(
                    &tool.tool,
                    tool.shape_device.as_ref(),
                    serial,
                    cursor,
                    visible,
                );
            }
        }
    }

    fn destroy(mut self) -> Vec<(WindowId, bool)> {
        let mut leaves = Vec::new();
        for (_, mut tool) in self.tools.drain() {
            if let Some(leave) = tool.machine.on_removed() {
                leaves.push(leave);
            }
            tool.destroy();
        }
        for (_, pad) in self.pads.drain() {
            pad.destroy();
        }
        for (_, tablet) in self.tablets.drain() {
            tablet.destroy();
        }
        self.proxy.destroy();
        leaves
    }
}

/// Applies the window's cursor icon or hidden state to a `zwp_tablet_tool_v2`.
pub(crate) fn apply_tablet_tool_cursor(
    tool: &ZwpTabletToolV2,
    shape_device: Option<&WpCursorShapeDeviceV1>,
    enter_serial: u32,
    cursor: &Cursor,
    visible: bool,
) {
    if !visible {
        tool.set_cursor(enter_serial, None, 0, 0);
        return;
    }
    if let (Cursor::Icon(icon), Some(device)) = (cursor, shape_device) {
        device.set_shape(enter_serial, cursor_icon_to_shape(*icon));
    }
}

/// Destroys a seat's `zwp_tablet_seat_v2` and all child proxies, clearing any active tablet press
/// serial on open windows and emitting `CaptureLost` / `CursorLeft` for tools still in proximity.
pub(crate) fn teardown_seat_tablet(
    seat: &mut SeatState,
    windows: &FxHashMap<WindowId, Arc<Mutex<WaylandWindowState>>>,
    events_sink: &mut EventSink,
) {
    let Some(ts) = seat.tablet_seat.take() else {
        return;
    };
    for win in windows.values() {
        win.lock().unwrap_or_else(PoisonError::into_inner).clear_tablet_press_for_seat(&seat.seat);
    }
    for (window_id, lost_capture) in ts.destroy() {
        if windows.contains_key(&window_id) {
            if lost_capture {
                events_sink.push_window_event(WindowEvent::CaptureLost, window_id);
            }
            events_sink.push_window_event(
                WindowEvent::CursorLeft { device_id: WAYLAND_DEVICE_ID },
                window_id,
            );
        }
    }
}

fn find_tool_seat(state: &WaylandState, tool_id: &ObjectId) -> Option<(ObjectId, u32, WlSeat)> {
    state.seats.iter().find_map(|(sid, s)| {
        s.tablet_seat
            .as_ref()
            .is_some_and(|ts| ts.tools.contains_key(tool_id))
            .then(|| (sid.clone(), s.global_name, s.seat.clone()))
    })
}

fn emit_tool_leave(
    state: &mut WaylandState,
    tool_id: &ObjectId,
    window_id: WindowId,
    lost_capture: bool,
) {
    let Some(win) = state.windows.get(&window_id) else {
        return;
    };
    win.lock().unwrap_or_else(PoisonError::into_inner).clear_tablet_press_for_tool(tool_id);
    if lost_capture {
        state.events_sink.push_window_event(WindowEvent::CaptureLost, window_id);
    }
    state.events_sink.push_window_event(
        WindowEvent::CursorLeft { device_id: WAYLAND_DEVICE_ID },
        window_id,
    );
}

fn apply_tool_actions(
    state: &mut WaylandState,
    seat_id: &ObjectId,
    seat_proxy: &WlSeat,
    tool_id: &ObjectId,
    actions: Vec<ToolAction>,
    qh: &QueueHandle<WaylandState>,
) {
    for action in actions {
        match action {
            ToolAction::Leave { window_id, lost_capture } => {
                emit_tool_leave(state, tool_id, window_id, lost_capture);
            }
            ToolAction::Enter { window_id, serial } => {
                let Some(win) = state.windows.get(&window_id) else {
                    continue;
                };
                let (cursor, visible) = {
                    let st = win.lock().unwrap_or_else(PoisonError::into_inner);
                    (st.cursor.clone(), st.cursor_visible)
                };
                let shape_mgr = state.cursor_shape_manager.clone();
                if let Some(tool) = state
                    .seats
                    .get_mut(seat_id)
                    .and_then(|s| s.tablet_seat.as_mut())
                    .and_then(|ts| ts.tools.get_mut(tool_id))
                {
                    tool.ensure_shape_device(shape_mgr.as_ref(), qh);
                    apply_tablet_tool_cursor(
                        &tool.tool,
                        tool.shape_device.as_ref(),
                        serial,
                        &cursor,
                        visible,
                    );
                }
                state.events_sink.push_window_event(
                    WindowEvent::CursorEntered { device_id: WAYLAND_DEVICE_ID },
                    window_id,
                );
            }
            ToolAction::Motion { window_id, position, time_ms, stylus } => {
                let Some(win) = state.windows.get(&window_id) else {
                    continue;
                };
                let scale = win.lock().unwrap_or_else(PoisonError::into_inner).scale_factor;
                state.events_sink.push_window_event_with_stylus(
                    WindowEvent::CursorMoved {
                        device_id: WAYLAND_DEVICE_ID,
                        position: position.to_physical(scale),
                        time: Some(Duration::from_millis(u64::from(time_ms))),
                    },
                    window_id,
                    stylus,
                );
            }
            ToolAction::Button { window_id, serial, button, pressed, time_ms, stylus } => {
                let Some(win) = state.windows.get(&window_id) else {
                    continue;
                };
                {
                    let mut st = win.lock().unwrap_or_else(PoisonError::into_inner);
                    if pressed {
                        if let Some(serial) = serial {
                            st.set_tablet_press(tool_id.clone(), seat_proxy.clone(), serial);
                        }
                    } else {
                        let still_held = state
                            .seats
                            .get(seat_id)
                            .and_then(|s| s.tablet_seat.as_ref())
                            .and_then(|ts| ts.tools.get(tool_id))
                            .is_some_and(|t| t.machine.has_held_buttons());
                        if !still_held {
                            st.clear_tablet_press_for_tool(tool_id);
                        }
                    }
                }
                let el_state =
                    if pressed { ElementState::Pressed } else { ElementState::Released };
                state.events_sink.push_window_event_with_stylus(
                    WindowEvent::MouseInput {
                        device_id: WAYLAND_DEVICE_ID,
                        state: el_state,
                        button: tablet_button_to_mouse(button),
                        time: Some(Duration::from_millis(u64::from(time_ms))),
                    },
                    window_id,
                    stylus,
                );
            }
            ToolAction::Wheel { window_id, delta, time_ms } => {
                if !state.windows.contains_key(&window_id) {
                    continue;
                }
                state.events_sink.push_window_event(
                    WindowEvent::MouseWheel {
                        device_id: WAYLAND_DEVICE_ID,
                        delta,
                        phase: TouchPhase::Moved,
                        source: MouseScrollSource::Wheel,
                        inverted: None,
                        momentum: None,
                        may_begin: None,
                        momentum_follows: None,
                        time: Some(Duration::from_millis(u64::from(time_ms))),
                    },
                    window_id,
                );
            }
        }
    }
}

impl Dispatch<ZwpTabletManagerV2, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &ZwpTabletManagerV2,
        _event: zwp_tablet_manager_v2::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpTabletSeatV2, TabletSeatData> for WaylandState {
    fn event(
        state: &mut Self,
        proxy: &ZwpTabletSeatV2,
        event: zwp_tablet_seat_v2::Event,
        data: &TabletSeatData,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let seat_id = data.seat.id();
        let shape_mgr = state.cursor_shape_manager.clone();
        let Some(ts) = state
            .seats
            .get_mut(&seat_id)
            .and_then(|s| s.tablet_seat.as_mut())
            .filter(|ts| &ts.proxy == proxy)
        else {
            match event {
                zwp_tablet_seat_v2::Event::TabletAdded { id } => id.destroy(),
                zwp_tablet_seat_v2::Event::ToolAdded { id } => id.destroy(),
                zwp_tablet_seat_v2::Event::PadAdded { id } => id.destroy(),
                _ => {}
            }
            return;
        };
        match event {
            zwp_tablet_seat_v2::Event::TabletAdded { id } => {
                ts.tablets.insert(id.id(), id);
            }
            zwp_tablet_seat_v2::Event::ToolAdded { id } => {
                let shape_device = shape_mgr.as_ref().map(|m| m.get_tablet_tool_v2(&id, qh, ()));
                let tool_id = id.id();
                let pointer_id = u64::from(tool_id.protocol_id());
                ts.tools.insert(
                    tool_id,
                    TabletToolState {
                        tool: id,
                        shape_device,
                        wire_surface: None,
                        machine: TabletToolMachine::with_pointer_id(pointer_id),
                    },
                );
            }
            zwp_tablet_seat_v2::Event::PadAdded { id } => {
                let pad_id = id.id();
                ts.pads.insert(pad_id, TabletPadState { pad: id, groups: Vec::new() });
            }
            _ => {}
        }
    }

    event_created_child!(WaylandState, ZwpTabletSeatV2, [
        zwp_tablet_seat_v2::EVT_TABLET_ADDED_OPCODE => (ZwpTabletV2, ()),
        zwp_tablet_seat_v2::EVT_TOOL_ADDED_OPCODE => (ZwpTabletToolV2, ()),
        zwp_tablet_seat_v2::EVT_PAD_ADDED_OPCODE => (ZwpTabletPadV2, ()),
    ]);
}

impl Dispatch<ZwpTabletToolV2, ()> for WaylandState {
    fn event(
        state: &mut Self,
        proxy: &ZwpTabletToolV2,
        event: zwp_tablet_tool_v2::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let tool_id = proxy.id();
        let Some((seat_id, seat_global, seat_proxy)) = find_tool_seat(state, &tool_id) else {
            return;
        };
        match event {
            zwp_tablet_tool_v2::Event::ProximityIn { serial, surface, .. } => {
                let proto_id = surface.id().protocol_id();
                state
                    .serial_tracker
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .on_pointer_enter(seat_global, proto_id);
                let wid = make_window_id(&surface);
                let known = state.windows.contains_key(&wid).then_some(wid);
                if let Some(tool) = state
                    .seats
                    .get_mut(&seat_id)
                    .and_then(|s| s.tablet_seat.as_mut())
                    .and_then(|ts| ts.tools.get_mut(&tool_id))
                {
                    tool.wire_surface = Some(proto_id);
                    tool.machine.on_proximity_in(serial, known);
                }
            }
            zwp_tablet_tool_v2::Event::ProximityOut => {
                let prev_wire = state
                    .seats
                    .get_mut(&seat_id)
                    .and_then(|s| s.tablet_seat.as_mut())
                    .and_then(|ts| ts.tools.get_mut(&tool_id))
                    .and_then(|tool| {
                        tool.machine.on_proximity_out();
                        tool.wire_surface.take()
                    });
                if let Some(proto_id) = prev_wire {
                    state
                        .serial_tracker
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .on_pointer_leave(seat_global, proto_id);
                }
            }
            zwp_tablet_tool_v2::Event::Down { serial } => {
                state
                    .serial_tracker
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .on_pointer_button(seat_global, serial, true);
                if let Some(tool) = state
                    .seats
                    .get_mut(&seat_id)
                    .and_then(|s| s.tablet_seat.as_mut())
                    .and_then(|ts| ts.tools.get_mut(&tool_id))
                {
                    tool.machine.on_down(serial);
                }
            }
            zwp_tablet_tool_v2::Event::Up => {
                if let Some(tool) = state
                    .seats
                    .get_mut(&seat_id)
                    .and_then(|s| s.tablet_seat.as_mut())
                    .and_then(|ts| ts.tools.get_mut(&tool_id))
                {
                    tool.machine.on_up();
                }
            }
            zwp_tablet_tool_v2::Event::Type { tool_type: WEnum::Value(kind) } => {
                let mapped = match kind {
                    ToolType::Eraser => StylusToolKind::Eraser,
                    ToolType::Mouse | ToolType::Lens => StylusToolKind::Mouse,
                    _ => StylusToolKind::Pen,
                };
                if let Some(tool) = state.seats.get_mut(&seat_id).and_then(|s| s.tablet_seat.as_mut()).and_then(|ts| ts.tools.get_mut(&tool_id)) {
                    tool.machine.on_tool_kind(mapped);
                }
            }
            zwp_tablet_tool_v2::Event::Motion { x, y } => {
                if let Some(tool) = state.seats.get_mut(&seat_id).and_then(|s| s.tablet_seat.as_mut()).and_then(|ts| ts.tools.get_mut(&tool_id)) {
                    tool.machine.on_motion(x, y);
                }
            }
            zwp_tablet_tool_v2::Event::Pressure { pressure } => {
                if let Some(tool) = state.seats.get_mut(&seat_id).and_then(|s| s.tablet_seat.as_mut()).and_then(|ts| ts.tools.get_mut(&tool_id)) {
                    tool.machine.on_pressure(pressure);
                }
            }
            zwp_tablet_tool_v2::Event::Tilt { tilt_x, tilt_y } => {
                if let Some(tool) = state.seats.get_mut(&seat_id).and_then(|s| s.tablet_seat.as_mut()).and_then(|ts| ts.tools.get_mut(&tool_id)) {
                    tool.machine.on_tilt(tilt_x, tilt_y);
                }
            }
            zwp_tablet_tool_v2::Event::Rotation { degrees } => {
                if let Some(tool) = state.seats.get_mut(&seat_id).and_then(|s| s.tablet_seat.as_mut()).and_then(|ts| ts.tools.get_mut(&tool_id)) {
                    tool.machine.on_rotation(degrees);
                }
            }
            zwp_tablet_tool_v2::Event::Slider { position } => {
                if let Some(tool) = state.seats.get_mut(&seat_id).and_then(|s| s.tablet_seat.as_mut()).and_then(|ts| ts.tools.get_mut(&tool_id)) {
                    tool.machine.on_slider(position);
                }
            }
            zwp_tablet_tool_v2::Event::Wheel { degrees, clicks } => {
                if let Some(tool) = state
                    .seats
                    .get_mut(&seat_id)
                    .and_then(|s| s.tablet_seat.as_mut())
                    .and_then(|ts| ts.tools.get_mut(&tool_id))
                {
                    tool.machine.on_wheel(degrees, clicks);
                }
            }
            zwp_tablet_tool_v2::Event::Button { serial, button, state: WEnum::Value(btn_state) } => {
                let pressed = match btn_state {
                    ButtonState::Pressed => true,
                    ButtonState::Released => false,
                    _ => return,
                };
                state
                    .serial_tracker
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .on_pointer_button(seat_global, serial, pressed);
                if let Some(tool) = state
                    .seats
                    .get_mut(&seat_id)
                    .and_then(|s| s.tablet_seat.as_mut())
                    .and_then(|ts| ts.tools.get_mut(&tool_id))
                {
                    tool.machine.on_button(serial, button, pressed);
                }
            }
            zwp_tablet_tool_v2::Event::Frame { time } => {
                let actions = state
                    .seats
                    .get_mut(&seat_id)
                    .and_then(|s| s.tablet_seat.as_mut())
                    .and_then(|ts| ts.tools.get_mut(&tool_id))
                    .map(|tool| tool.machine.flush_frame(time))
                    .unwrap_or_default();
                apply_tool_actions(state, &seat_id, &seat_proxy, &tool_id, actions, qh);
            }
            zwp_tablet_tool_v2::Event::Removed => {
                let removed = state
                    .seats
                    .get_mut(&seat_id)
                    .and_then(|s| s.tablet_seat.as_mut())
                    .and_then(|ts| ts.tools.remove(&tool_id));
                if let Some(mut tool) = removed {
                    if let Some(proto_id) = tool.wire_surface.take() {
                        state
                            .serial_tracker
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .on_pointer_leave(seat_global, proto_id);
                    }
                    let leave = tool.machine.on_removed();
                    tool.destroy();
                    if let Some((window_id, lost_capture)) = leave {
                        emit_tool_leave(state, &tool_id, window_id, lost_capture);
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpTabletV2, ()> for WaylandState {
    fn event(
        state: &mut Self,
        proxy: &ZwpTabletV2,
        event: zwp_tablet_v2::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if !matches!(event, zwp_tablet_v2::Event::Removed) {
            return;
        }
        let id = proxy.id();
        for seat in state.seats.values_mut() {
            if let Some(tablet) = seat.tablet_seat.as_mut().and_then(|ts| ts.tablets.remove(&id)) {
                tablet.destroy();
                return;
            }
        }
    }
}

impl Dispatch<ZwpTabletPadV2, ()> for WaylandState {
    fn event(
        state: &mut Self,
        proxy: &ZwpTabletPadV2,
        event: zwp_tablet_pad_v2::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let pad_id = proxy.id();
        match event {
            zwp_tablet_pad_v2::Event::Group { pad_group } => {
                for seat in state.seats.values_mut() {
                    if let Some(pad) =
                        seat.tablet_seat.as_mut().and_then(|ts| ts.pads.get_mut(&pad_id))
                    {
                        pad.groups.push(pad_group);
                        return;
                    }
                }
                pad_group.destroy();
            }
            zwp_tablet_pad_v2::Event::Removed => {
                for seat in state.seats.values_mut() {
                    if let Some(pad) =
                        seat.tablet_seat.as_mut().and_then(|ts| ts.pads.remove(&pad_id))
                    {
                        pad.destroy();
                        return;
                    }
                }
            }
            _ => {}
        }
    }

    event_created_child!(WaylandState, ZwpTabletPadV2, [
        zwp_tablet_pad_v2::EVT_GROUP_OPCODE => (ZwpTabletPadGroupV2, ()),
    ]);
}

impl Dispatch<ZwpTabletPadGroupV2, ()> for WaylandState {
    fn event(
        state: &mut Self,
        proxy: &ZwpTabletPadGroupV2,
        event: zwp_tablet_pad_group_v2::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            zwp_tablet_pad_group_v2::Event::Ring { ring } => ring.destroy(),
            zwp_tablet_pad_group_v2::Event::Strip { strip } => strip.destroy(),
            zwp_tablet_pad_group_v2::Event::Dial { dial } => dial.destroy(),
            zwp_tablet_pad_group_v2::Event::Done => {
                for seat in state.seats.values_mut() {
                    let Some(ts) = seat.tablet_seat.as_mut() else { continue };
                    for pad in ts.pads.values_mut() {
                        if let Some(idx) = pad.groups.iter().position(|g| g == proxy) {
                            pad.groups.swap_remove(idx).destroy();
                            return;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    event_created_child!(WaylandState, ZwpTabletPadGroupV2, [
        zwp_tablet_pad_group_v2::EVT_RING_OPCODE => (ZwpTabletPadRingV2, ()),
        zwp_tablet_pad_group_v2::EVT_STRIP_OPCODE => (ZwpTabletPadStripV2, ()),
        zwp_tablet_pad_group_v2::EVT_DIAL_OPCODE => (ZwpTabletPadDialV2, ()),
    ]);
}

delegate_noop!(WaylandState: ignore ZwpTabletPadRingV2);
delegate_noop!(WaylandState: ignore ZwpTabletPadStripV2);
delegate_noop!(WaylandState: ignore ZwpTabletPadDialV2);

#[cfg(test)]
mod tests;
