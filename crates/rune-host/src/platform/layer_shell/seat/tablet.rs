//! Wayland `tablet-v2` (`zwp_tablet_seat_v2` / `zwp_tablet_tool_v2`) routing for [`SeatRouterState`].
//!
//! Translates frame-batched stylus proximity, motion, tip down/up, barrel buttons, and wheel
//! events into the existing [`RoutedSeatEvent`] pointer stream so layer-shell overlays and
//! outside-press catchers respond to pens on compositors that do not synthesize `wl_pointer`
//! events for tablets. `zwp_tablet_v2` stays alive until `removed` or seat teardown because
//! `proximity_in` references it as an object argument; `zwp_tablet_pad_v2` and its child
//! group/ring/strip/dial objects are destroyed cleanly without leaking.

use rune_core::fx::FxHashMap;
use rune_wayland::backend::ObjectId;
use rune_wayland::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::WpCursorShapeDeviceV1;
use rune_wayland::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
use rune_wayland::wp::tablet::zv2::client::{
    zwp_tablet_pad_dial_v2::ZwpTabletPadDialV2,
    zwp_tablet_pad_group_v2::{self, ZwpTabletPadGroupV2},
    zwp_tablet_pad_ring_v2::ZwpTabletPadRingV2,
    zwp_tablet_pad_strip_v2::ZwpTabletPadStripV2,
    zwp_tablet_pad_v2::{self, ZwpTabletPadV2},
    zwp_tablet_seat_v2::{self, ZwpTabletSeatV2},
    zwp_tablet_tool_v2::{self, ButtonState, Type as ToolType, ZwpTabletToolV2},
    zwp_tablet_v2::{self, ZwpTabletV2},
};
use rune_wayland::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop, event_created_child,
};
use winit::platform::stylus::{PendingStylusAxes, StylusToolKind, TabletToolAxes};
use winit::platform::wayland::WaylandSerialEvent;

use crate::platform::layer_shell_machine::pointer;
use crate::platform::wayland::pointer::stylus_to_pointer_telemetry;
use super::super::shape;
use super::types::{
    PointerTarget, RoutedSeatEvent, SeatGlobal, SurfaceTarget, SurfaceTargetKind,
};
use super::SeatRouterState;

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;
const BTN_STYLUS: u32 = 0x14b;
const BTN_STYLUS2: u32 = 0x14c;

#[inline]
const fn normalize_tool_button(button: u32) -> u32 {
    match button {
        BTN_STYLUS => BTN_RIGHT,
        BTN_STYLUS2 => BTN_MIDDLE,
        other => other,
    }
}

#[derive(Default)]
struct PendingToolFrame {
    leave_before_enter: bool,
    proximity_in: Option<(u32, Option<SurfaceTarget>)>,
    motion: Option<(f64, f64)>,
    axes: PendingStylusAxes,
    /// `(serial, normalized_button, pressed, is_barrel)`.
    buttons: Vec<(Option<u32>, u32, bool, bool)>,
    wheel_degrees: f64,
    wheel_clicks: i32,
    proximity_out: bool,
}

struct TabletToolSlot {
    tool: ZwpTabletToolV2,
    shape: Option<WpCursorShapeDeviceV1>,
    wire_surface: Option<u32>,
    focus: Option<(SurfaceTarget, u32)>,
    last_pos: Option<(f32, f32)>,
    axes: TabletToolAxes,
    last_button_serial: u32,
    pending: PendingToolFrame,
}

impl TabletToolSlot {
    fn reset_focus(&mut self) -> Option<SurfaceTarget> {
        let (prev, _) = self.focus.take()?;
        self.last_pos = None;
        self.axes.reset_proximity();
        Some(prev)
    }

    fn flush_frame(&mut self, seat: u32) -> Vec<(super::SurfaceToken, RoutedSeatEvent)> {
        let mut pending = std::mem::take(&mut self.pending);
        let mut out = Vec::new();
        let pointer_id = u64::from(self.tool.id().protocol_id());
        let mut emitted_telemetry = false;
        let mut entered = false;

        if pending.leave_before_enter
            && let Some(prev) = self.reset_focus()
        {
            out.push(leave_event(seat, prev));
        }

        if let Some((serial, next)) = pending.proximity_in {
            if let Some((prev, _)) = self.focus
                && Some(prev) != next
                && let Some(prev) = self.reset_focus()
            {
                out.push(leave_event(seat, prev));
            }
            if let Some(target) = next {
                self.focus = Some((target, serial));
                entered = true;
                let _ = self.axes.apply(pending.axes);
                // Consume same-frame motion so the enter carries the tool's real initial position
                // instead of a synthetic (0, 0) followed by a duplicate motion event.
                let (x, y) = pending
                    .motion
                    .take()
                    .map_or((0.0, 0.0), |(mx, my)| (pointer::clean_wire(mx), pointer::clean_wire(my)));
                self.last_pos = Some((x, y));
                let ev = match target.kind {
                    SurfaceTargetKind::Overlay => {
                        let tel = stylus_to_pointer_telemetry(self.axes.snapshot(pointer_id));
                        out.push((target.token, RoutedSeatEvent::PointerTelemetry(Some(tel))));
                        emitted_telemetry = true;
                        RoutedSeatEvent::PointerEnterOverlay { seat, serial, x, y }
                    }
                    SurfaceTargetKind::Catcher(output) => {
                        RoutedSeatEvent::PointerEnterCatcher { seat, output, x, y }
                    }
                };
                out.push((target.token, ev));
            } else {
                self.focus = None;
            }
        }

        if let Some((target, _)) = self.focus {
            let is_overlay = target.kind == SurfaceTargetKind::Overlay;
            let pt = match target.kind {
                SurfaceTargetKind::Overlay => PointerTarget::Overlay,
                SurfaceTargetKind::Catcher(output) => PointerTarget::Catcher(output),
            };
            let axes_changed = !entered && self.axes.apply(pending.axes);
            let move_pos = if let Some((mx, my)) = pending.motion {
                let p = (pointer::clean_wire(mx), pointer::clean_wire(my));
                self.last_pos = Some(p);
                Some(p)
            } else if axes_changed && is_overlay {
                self.last_pos
            } else {
                None
            };
            if let Some((x, y)) = move_pos {
                if is_overlay && !emitted_telemetry {
                    let tel = stylus_to_pointer_telemetry(self.axes.snapshot(pointer_id));
                    out.push((target.token, RoutedSeatEvent::PointerTelemetry(Some(tel))));
                    emitted_telemetry = true;
                }
                out.push((target.token, RoutedSeatEvent::PointerMotion { seat, target: pt, x, y }));
            }
            for (serial_opt, button, pressed, is_barrel) in pending.buttons {
                let mut tel_dirty = !emitted_telemetry;
                if is_barrel {
                    self.axes.set_barrel(pressed);
                    tel_dirty = true;
                }
                if button == BTN_LEFT && !pressed {
                    self.axes.on_tip_up();
                    tel_dirty = true;
                }
                if is_overlay && tel_dirty {
                    let tel = stylus_to_pointer_telemetry(self.axes.snapshot(pointer_id));
                    out.push((target.token, RoutedSeatEvent::PointerTelemetry(Some(tel))));
                    emitted_telemetry = true;
                }
                let serial = match serial_opt {
                    Some(s) => {
                        self.last_button_serial = s;
                        s
                    }
                    None => self.last_button_serial,
                };
                out.push((
                    target.token,
                    RoutedSeatEvent::PointerButton { seat, target: pt, serial, button, pressed },
                ));
            }
            if emitted_telemetry {
                out.push((target.token, RoutedSeatEvent::PointerTelemetry(None)));
            }
            if target.kind == SurfaceTargetKind::Overlay {
                if pending.wheel_clicks != 0 {
                    out.push((
                        target.token,
                        RoutedSeatEvent::PointerAxisSource {
                            seat,
                            source: pointer::AxisSource::Wheel,
                        },
                    ));
                    out.push((
                        target.token,
                        RoutedSeatEvent::PointerAxisDiscrete {
                            seat,
                            axis: pointer::Axis::Vertical,
                            discrete: pending.wheel_clicks,
                        },
                    ));
                    out.push((target.token, RoutedSeatEvent::PointerFrame { seat }));
                } else if pending.wheel_degrees.is_finite() && pending.wheel_degrees != 0.0 {
                    out.push((
                        target.token,
                        RoutedSeatEvent::PointerAxisSource {
                            seat,
                            source: pointer::AxisSource::Wheel,
                        },
                    ));
                    out.push((
                        target.token,
                        RoutedSeatEvent::PointerAxis {
                            seat,
                            axis: pointer::Axis::Vertical,
                            value: pending.wheel_degrees,
                            framed: true,
                        },
                    ));
                    out.push((target.token, RoutedSeatEvent::PointerFrame { seat }));
                }
            }
        }

        if pending.proximity_out
            && let Some(prev) = self.reset_focus()
        {
            out.push(leave_event(seat, prev));
        }

        out
    }

    fn destroy(mut self) {
        if let Some(s) = self.shape.take() {
            s.destroy();
        }
        self.tool.destroy();
    }

    fn forget_dead(self) {
        std::mem::forget(self.shape);
        std::mem::forget(self.tool);
    }
}

struct TabletPadSlot {
    pad: ZwpTabletPadV2,
    groups: Vec<ZwpTabletPadGroupV2>,
}

impl TabletPadSlot {
    fn destroy(self) {
        for g in self.groups {
            g.destroy();
        }
        self.pad.destroy();
    }

    fn forget_dead(self) {
        for g in self.groups {
            std::mem::forget(g);
        }
        std::mem::forget(self.pad);
    }
}

/// Per-seat `zwp_tablet_seat_v2` and its live tablet, tool, and pad child proxies.
pub(super) struct TabletSeatSlot {
    proxy: ZwpTabletSeatV2,
    tablets: FxHashMap<ObjectId, ZwpTabletV2>,
    tools: FxHashMap<ObjectId, TabletToolSlot>,
    pads: FxHashMap<ObjectId, TabletPadSlot>,
}

impl TabletSeatSlot {
    pub(super) fn new(proxy: ZwpTabletSeatV2) -> Self {
        Self {
            proxy,
            tablets: FxHashMap::default(),
            tools: FxHashMap::default(),
            pads: FxHashMap::default(),
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub(super) fn protocol_id(&self) -> u32 {
        self.proxy.id().protocol_id()
    }

    pub(super) fn sync_cursor_shapes(
        &mut self,
        want: bool,
        mgr: Option<&WpCursorShapeManagerV1>,
        qh: &QueueHandle<SeatRouterState>,
        tag: SeatGlobal,
    ) -> bool {
        let mut changed = false;
        for tool in self.tools.values_mut() {
            if want {
                if tool.shape.is_none()
                    && let Some(m) = mgr
                {
                    tool.shape = Some(m.get_tablet_tool_v2(&tool.tool, qh, tag));
                    changed = true;
                }
            } else if let Some(s) = tool.shape.take() {
                s.destroy();
                changed = true;
            }
        }
        changed
    }

    pub(super) fn has_any_focus(&self) -> bool {
        self.tools.values().any(|t| t.focus.is_some())
    }

    pub(super) fn clear_focus_where(&mut self, pred: impl Fn(SurfaceTarget) -> bool) {
        for tool in self.tools.values_mut() {
            if tool.focus.is_some_and(|(t, _)| pred(t)) {
                tool.reset_focus();
            }
            if let Some((_, ref mut next)) = tool.pending.proximity_in
                && next.is_some_and(&pred)
            {
                *next = None;
            }
        }
    }

    pub(super) fn set_cursor(
        &self,
        expected: SurfaceTarget,
        serial: u32,
        want: crate::el::Cursor,
    ) -> bool {
        let Some(tool) = self.tools.values().find(|t| t.focus == Some((expected, serial))) else {
            return false;
        };
        match (want, &tool.shape) {
            (crate::el::Cursor::Hidden, _) => tool.tool.set_cursor(serial, None, 0, 0),
            (want, Some(device)) => device.set_shape(serial, shape(want)),
            (_, None) => return false,
        }
        true
    }

    pub(super) fn destroy(mut self) {
        for (_, tool) in self.tools.drain() {
            tool.destroy();
        }
        for (_, pad) in self.pads.drain() {
            pad.destroy();
        }
        for (_, tablet) in self.tablets.drain() {
            tablet.destroy();
        }
        self.proxy.destroy();
    }

    pub(super) fn forget_dead(mut self) {
        for (_, tool) in self.tools.drain() {
            tool.forget_dead();
        }
        for (_, pad) in self.pads.drain() {
            pad.forget_dead();
        }
        for (_, tablet) in self.tablets.drain() {
            std::mem::forget(tablet);
        }
        std::mem::forget(self.proxy);
    }
}

fn leave_event(seat: u32, target: SurfaceTarget) -> (super::SurfaceToken, RoutedSeatEvent) {
    let ev = match target.kind {
        SurfaceTargetKind::Overlay => RoutedSeatEvent::PointerLeaveOverlay { seat },
        SurfaceTargetKind::Catcher(output) => RoutedSeatEvent::PointerLeaveCatcher { seat, output },
    };
    (target.token, ev)
}

fn find_tool_seat(state: &SeatRouterState, tool_id: &ObjectId) -> Option<u32> {
    state.seats.iter().find_map(|(&name, s)| {
        s.tablet_seat
            .as_ref()
            .is_some_and(|ts| ts.tools.contains_key(tool_id))
            .then_some(name)
    })
}

impl Dispatch<ZwpTabletSeatV2, SeatGlobal> for SeatRouterState {
    fn event(
        state: &mut Self,
        proxy: &ZwpTabletSeatV2,
        event: zwp_tablet_seat_v2::Event,
        &SeatGlobal(seat_name): &SeatGlobal,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let want_shape = state.demand().overlay_pointer;
        let shape_mgr = if want_shape { state.cursor_shapes.clone() } else { None };
        let Some(ts) = state
            .seats
            .get_mut(&seat_name)
            .and_then(|s| s.tablet_seat.as_mut())
            .filter(|ts| &ts.proxy == proxy)
        else {
            match event {
                zwp_tablet_seat_v2::Event::TabletAdded { id } => id.destroy(),
                zwp_tablet_seat_v2::Event::ToolAdded { id } => id.destroy(),
                zwp_tablet_seat_v2::Event::PadAdded { id } => id.destroy(),
                _ => return,
            }
            state.needs_flush = true;
            return;
        };
        match event {
            zwp_tablet_seat_v2::Event::TabletAdded { id } => {
                ts.tablets.insert(id.id(), id);
            }
            zwp_tablet_seat_v2::Event::ToolAdded { id } => {
                let shape =
                    shape_mgr.as_ref().map(|m| m.get_tablet_tool_v2(&id, qh, SeatGlobal(seat_name)));
                if shape.is_some() {
                    state.needs_flush = true;
                }
                let tool_id = id.id();
                ts.tools.insert(
                    tool_id,
                    TabletToolSlot {
                        tool: id,
                        shape,
                        wire_surface: None,
                        focus: None,
                        last_pos: None,
                        axes: TabletToolAxes::default(),
                        last_button_serial: 0,
                        pending: PendingToolFrame::default(),
                    },
                );
            }
            zwp_tablet_seat_v2::Event::PadAdded { id } => {
                let pad_id = id.id();
                ts.pads.insert(pad_id, TabletPadSlot { pad: id, groups: Vec::new() });
            }
            _ => {}
        }
    }

    event_created_child!(SeatRouterState, ZwpTabletSeatV2, [
        zwp_tablet_seat_v2::EVT_TABLET_ADDED_OPCODE => (ZwpTabletV2, ()),
        zwp_tablet_seat_v2::EVT_TOOL_ADDED_OPCODE => (ZwpTabletToolV2, ()),
        zwp_tablet_seat_v2::EVT_PAD_ADDED_OPCODE => (ZwpTabletPadV2, ()),
    ]);
}

impl Dispatch<ZwpTabletToolV2, ()> for SeatRouterState {
    fn event(
        state: &mut Self,
        proxy: &ZwpTabletToolV2,
        event: zwp_tablet_tool_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let tool_id = proxy.id();
        let Some(seat_name) = find_tool_seat(state, &tool_id) else {
            return;
        };
        match event {
            zwp_tablet_tool_v2::Event::ProximityIn { serial, surface, .. } => {
                let proto_id = surface.id().protocol_id();
                state.serial_events.push(WaylandSerialEvent::PointerEnter {
                    seat: seat_name,
                    surface: proto_id,
                });
                let next = state.resolve_surface(&surface).filter(|t| state.wants_pointer(*t));
                if let Some(tool) = state
                    .seats
                    .get_mut(&seat_name)
                    .and_then(|s| s.tablet_seat.as_mut())
                    .and_then(|ts| ts.tools.get_mut(&tool_id))
                {
                    tool.wire_surface = Some(proto_id);
                    if tool.pending.proximity_out {
                        tool.pending.leave_before_enter = true;
                        tool.pending.proximity_out = false;
                    }
                    tool.pending.proximity_in = Some((serial, next));
                }
            }
            zwp_tablet_tool_v2::Event::ProximityOut => {
                let prev_wire = state
                    .seats
                    .get_mut(&seat_name)
                    .and_then(|s| s.tablet_seat.as_mut())
                    .and_then(|ts| ts.tools.get_mut(&tool_id))
                    .and_then(|tool| {
                        tool.pending.proximity_out = true;
                        tool.wire_surface.take()
                    });
                if let Some(surface) = prev_wire {
                    state.serial_events.push(WaylandSerialEvent::PointerLeave {
                        seat: seat_name,
                        surface,
                    });
                }
            }
            zwp_tablet_tool_v2::Event::Down { serial } => {
                state.serial_events.push(WaylandSerialEvent::PointerButton {
                    seat: seat_name,
                    serial,
                    pressed: true,
                });
                if let Some(tool) = state
                    .seats
                    .get_mut(&seat_name)
                    .and_then(|s| s.tablet_seat.as_mut())
                    .and_then(|ts| ts.tools.get_mut(&tool_id))
                {
                    tool.pending.buttons.push((Some(serial), BTN_LEFT, true, false));
                }
            }
            zwp_tablet_tool_v2::Event::Up => {
                if let Some(tool) = state.seats.get_mut(&seat_name).and_then(|s| s.tablet_seat.as_mut()).and_then(|ts| ts.tools.get_mut(&tool_id)) {
                    tool.pending.buttons.push((None, BTN_LEFT, false, false));
                }
            }
            zwp_tablet_tool_v2::Event::Type { tool_type: WEnum::Value(kind) } => {
                let mapped = match kind {
                    ToolType::Eraser => StylusToolKind::Eraser,
                    ToolType::Mouse | ToolType::Lens => StylusToolKind::Mouse,
                    _ => StylusToolKind::Pen,
                };
                if let Some(tool) = state.seats.get_mut(&seat_name).and_then(|s| s.tablet_seat.as_mut()).and_then(|ts| ts.tools.get_mut(&tool_id)) {
                    tool.axes.set_tool_kind(mapped);
                }
            }
            zwp_tablet_tool_v2::Event::Motion { x, y } => {
                if x.is_finite()
                    && y.is_finite()
                    && let Some(tool) = state.seats.get_mut(&seat_name).and_then(|s| s.tablet_seat.as_mut()).and_then(|ts| ts.tools.get_mut(&tool_id))
                {
                    tool.pending.motion = Some((x, y));
                }
            }
            zwp_tablet_tool_v2::Event::Pressure { pressure } => {
                if let Some(tool) = state.seats.get_mut(&seat_name).and_then(|s| s.tablet_seat.as_mut()).and_then(|ts| ts.tools.get_mut(&tool_id)) {
                    tool.pending.axes.set_pressure(pressure);
                }
            }
            zwp_tablet_tool_v2::Event::Tilt { tilt_x, tilt_y } => {
                if let Some(tool) = state.seats.get_mut(&seat_name).and_then(|s| s.tablet_seat.as_mut()).and_then(|ts| ts.tools.get_mut(&tool_id)) {
                    tool.pending.axes.set_tilt(tilt_x, tilt_y);
                }
            }
            zwp_tablet_tool_v2::Event::Rotation { degrees } => {
                if let Some(tool) = state.seats.get_mut(&seat_name).and_then(|s| s.tablet_seat.as_mut()).and_then(|ts| ts.tools.get_mut(&tool_id)) {
                    tool.pending.axes.set_rotation(degrees);
                }
            }
            zwp_tablet_tool_v2::Event::Slider { position } => {
                if let Some(tool) = state.seats.get_mut(&seat_name).and_then(|s| s.tablet_seat.as_mut()).and_then(|ts| ts.tools.get_mut(&tool_id)) {
                    tool.pending.axes.set_slider(position);
                }
            }
            zwp_tablet_tool_v2::Event::Wheel { degrees, clicks } => {
                if let Some(tool) = state
                    .seats
                    .get_mut(&seat_name)
                    .and_then(|s| s.tablet_seat.as_mut())
                    .and_then(|ts| ts.tools.get_mut(&tool_id))
                {
                    if degrees.is_finite() {
                        tool.pending.wheel_degrees += degrees;
                    }
                    tool.pending.wheel_clicks = tool.pending.wheel_clicks.saturating_add(clicks);
                }
            }
            zwp_tablet_tool_v2::Event::Button { serial, button, state: WEnum::Value(btn_state) } => {
                let pressed = match btn_state {
                    ButtonState::Pressed => true,
                    ButtonState::Released => false,
                    _ => return,
                };
                state.serial_events.push(WaylandSerialEvent::PointerButton {
                    seat: seat_name,
                    serial,
                    pressed,
                });
                if let Some(tool) = state
                    .seats
                    .get_mut(&seat_name)
                    .and_then(|s| s.tablet_seat.as_mut())
                    .and_then(|ts| ts.tools.get_mut(&tool_id))
                {
                    tool.pending.buttons.push((
                        Some(serial),
                        normalize_tool_button(button),
                        pressed,
                        button == BTN_STYLUS,
                    ));
                }
            }
            zwp_tablet_tool_v2::Event::Frame { .. } => {
                let routed = state
                    .seats
                    .get_mut(&seat_name)
                    .and_then(|s| s.tablet_seat.as_mut())
                    .and_then(|ts| ts.tools.get_mut(&tool_id))
                    .map(|tool| tool.flush_frame(seat_name))
                    .unwrap_or_default();
                for (token, ev) in routed {
                    state.push_event(token, ev);
                }
            }
            zwp_tablet_tool_v2::Event::Removed => {
                let removed = state
                    .seats
                    .get_mut(&seat_name)
                    .and_then(|s| s.tablet_seat.as_mut())
                    .and_then(|ts| ts.tools.remove(&tool_id));
                if let Some(mut tool) = removed {
                    if let Some(surface) = tool.wire_surface.take() {
                        state.serial_events.push(WaylandSerialEvent::PointerLeave {
                            seat: seat_name,
                            surface,
                        });
                    }
                    let prev = tool.focus.take().map(|(t, _)| t);
                    tool.destroy();
                    state.needs_flush = true;
                    if let Some(target) = prev {
                        let (token, ev) = leave_event(seat_name, target);
                        state.push_event(token, ev);
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpTabletV2, ()> for SeatRouterState {
    fn event(
        state: &mut Self,
        proxy: &ZwpTabletV2,
        event: zwp_tablet_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if !matches!(event, zwp_tablet_v2::Event::Removed) {
            return;
        }
        let id = proxy.id();
        for seat in state.seats.values_mut() {
            if let Some(tablet) = seat.tablet_seat.as_mut().and_then(|ts| ts.tablets.remove(&id)) {
                tablet.destroy();
                state.needs_flush = true;
                return;
            }
        }
    }
}

impl Dispatch<ZwpTabletPadV2, ()> for SeatRouterState {
    fn event(
        state: &mut Self,
        proxy: &ZwpTabletPadV2,
        event: zwp_tablet_pad_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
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
                state.needs_flush = true;
            }
            zwp_tablet_pad_v2::Event::Removed => {
                for seat in state.seats.values_mut() {
                    if let Some(pad) =
                        seat.tablet_seat.as_mut().and_then(|ts| ts.pads.remove(&pad_id))
                    {
                        pad.destroy();
                        state.needs_flush = true;
                        return;
                    }
                }
            }
            _ => {}
        }
    }

    event_created_child!(SeatRouterState, ZwpTabletPadV2, [
        zwp_tablet_pad_v2::EVT_GROUP_OPCODE => (ZwpTabletPadGroupV2, ()),
    ]);
}

impl Dispatch<ZwpTabletPadGroupV2, ()> for SeatRouterState {
    fn event(
        state: &mut Self,
        proxy: &ZwpTabletPadGroupV2,
        event: zwp_tablet_pad_group_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_tablet_pad_group_v2::Event::Ring { ring } => {
                ring.destroy();
                state.needs_flush = true;
            }
            zwp_tablet_pad_group_v2::Event::Strip { strip } => {
                strip.destroy();
                state.needs_flush = true;
            }
            zwp_tablet_pad_group_v2::Event::Dial { dial } => {
                dial.destroy();
                state.needs_flush = true;
            }
            zwp_tablet_pad_group_v2::Event::Done => {
                for seat in state.seats.values_mut() {
                    let Some(ts) = seat.tablet_seat.as_mut() else { continue };
                    for pad in ts.pads.values_mut() {
                        if let Some(idx) = pad.groups.iter().position(|g| g == proxy) {
                            pad.groups.swap_remove(idx).destroy();
                            state.needs_flush = true;
                            return;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    event_created_child!(SeatRouterState, ZwpTabletPadGroupV2, [
        zwp_tablet_pad_group_v2::EVT_RING_OPCODE => (ZwpTabletPadRingV2, ()),
        zwp_tablet_pad_group_v2::EVT_STRIP_OPCODE => (ZwpTabletPadStripV2, ()),
        zwp_tablet_pad_group_v2::EVT_DIAL_OPCODE => (ZwpTabletPadDialV2, ()),
    ]);
}

delegate_noop!(SeatRouterState: ignore ZwpTabletPadRingV2);
delegate_noop!(SeatRouterState: ignore ZwpTabletPadStripV2);
delegate_noop!(SeatRouterState: ignore ZwpTabletPadDialV2);
