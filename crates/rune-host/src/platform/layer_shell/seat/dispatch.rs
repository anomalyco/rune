//! Wayland seat and input-device `Dispatch` implementations for [`SeatRouterState`].

use std::sync::Arc;

use rune_wayland::protocol::wl_keyboard::{self, WlKeyboard};
use rune_wayland::protocol::wl_pointer::{self, WlPointer};
use rune_wayland::protocol::wl_seat::{self, Capability, WlSeat};
use rune_wayland::protocol::wl_surface::WlSurface;
use rune_wayland::protocol::wl_touch::{self, WlTouch};
use rune_wayland::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::WpCursorShapeDeviceV1;
use rune_wayland::wp::pointer_gestures::zv1::client::zwp_pointer_gesture_pinch_v1::{
    self, ZwpPointerGesturePinchV1,
};
use rune_wayland::wp::text_input::zv3::client::zwp_text_input_v3::{self, ZwpTextInputV3};
use rune_wayland::{Connection, Dispatch, Proxy, QueueHandle, WEnum};
use winit::platform::wayland::WaylandSerialEvent;

use crate::platform::layer_shell_machine::{keyboard, pointer};
use super::super::keymap::read_keymap_fd;
use super::{
    KeyPressState, PointerTarget, RoutedSeatEvent, SeatGlobal, SeatRouterState, SurfaceTargetKind,
    SurfaceToken,
};

fn pointer_axis(axis: wl_pointer::Axis) -> Option<pointer::Axis> {
    match axis {
        wl_pointer::Axis::VerticalScroll => Some(pointer::Axis::Vertical),
        wl_pointer::Axis::HorizontalScroll => Some(pointer::Axis::Horizontal),
        _ => None,
    }
}

fn pointer_axis_source(source: wl_pointer::AxisSource) -> Option<pointer::AxisSource> {
    match source {
        wl_pointer::AxisSource::Wheel => Some(pointer::AxisSource::Wheel),
        wl_pointer::AxisSource::Finger => Some(pointer::AxisSource::Finger),
        wl_pointer::AxisSource::Continuous => Some(pointer::AxisSource::Continuous),
        wl_pointer::AxisSource::WheelTilt => Some(pointer::AxisSource::WheelTilt),
        _ => None,
    }
}

fn push_pointer_leave(
    state: &mut SeatRouterState,
    seat: u32,
    token: SurfaceToken,
    kind: SurfaceTargetKind,
) {
    let ev = match kind {
        SurfaceTargetKind::Overlay => RoutedSeatEvent::PointerLeaveOverlay { seat },
        SurfaceTargetKind::Catcher(output) => RoutedSeatEvent::PointerLeaveCatcher { seat, output },
    };
    state.push_event(token, ev);
}

fn disable_shared_text_input(state: &mut SeatRouterState, seat_name: u32) {
    let Some(slot) = state.seats.get_mut(&seat_name) else {
        return;
    };
    if std::mem::take(&mut slot.text_input_enabled)
        && let Some(ti) = &slot.text_input
    {
        ti.disable();
        ti.commit();
        state.needs_flush = true;
    }
}

fn resolve_key_surface(state: &SeatRouterState, surface: &WlSurface) -> Option<SurfaceToken> {
    let target = state.resolve_surface(surface)?;
    if target.kind == SurfaceTargetKind::Overlay
        && state.surfaces.get(&target.token).is_some_and(|s| s.want_keys)
    {
        Some(target.token)
    } else {
        None
    }
}

impl Dispatch<WlSeat, SeatGlobal> for SeatRouterState {
    fn event(
        state: &mut Self,
        proxy: &WlSeat,
        event: wl_seat::Event,
        &SeatGlobal(seat_name): &SeatGlobal,
        conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if !state.seats.get(&seat_name).is_some_and(|s| &s.seat == proxy) { return; }
        let wl_seat::Event::Capabilities { capabilities: WEnum::Value(caps) } = event else { return };
        let Some(slot) = state.seats.get_mut(&seat_name) else { return };
        slot.capabilities = Some(caps);
        if !caps.contains(Capability::Pointer) {
            state.serial_events.push(WaylandSerialEvent::PointerRemoved { seat: seat_name });
        }
        if !caps.contains(Capability::Touch) {
            state.serial_events.push(WaylandSerialEvent::TouchRemoved { seat: seat_name });
        }
        if !caps.contains(Capability::Keyboard) {
            state.serial_events.push(WaylandSerialEvent::KeyboardRemoved { seat: seat_name });
        }
        let demand = state.demand();
        state.reconcile_seat(seat_name, demand, conn, qh);
    }
}

impl Dispatch<WpCursorShapeDeviceV1, SeatGlobal> for SeatRouterState {
    // wp_cursor_shape_device_v1 defines no compositor events.
    fn event(_: &mut Self, _: &WpCursorShapeDeviceV1, _: <WpCursorShapeDeviceV1 as Proxy>::Event, _: &SeatGlobal, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlPointer, SeatGlobal> for SeatRouterState {
    fn event(
        state: &mut Self,
        wl_pointer: &WlPointer,
        event: wl_pointer::Event,
        &SeatGlobal(seat_name): &SeatGlobal,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if !state.seats.get(&seat_name).is_some_and(|s| s.pointer.as_ref() == Some(wl_pointer)) { return; }
        match event {
            wl_pointer::Event::Enter { serial, surface, surface_x, surface_y } => {
                state.serial_events.push(WaylandSerialEvent::PointerEnter {
                    seat: seat_name,
                    surface: surface.id().protocol_id(),
                });
                let next = state.resolve_surface(&surface).filter(|t| state.wants_pointer(*t));
                let prev = state.seats.get_mut(&seat_name).and_then(|s| {
                    let old = s.pointer_focus.map(|(t, _)| t);
                    s.pointer_focus = next.map(|t| (t, serial));
                    old
                });
                if let Some(prev) = prev
                    && Some(prev) != next
                {
                    push_pointer_leave(state, seat_name, prev.token, prev.kind);
                }
                if let Some(target) = next {
                    let (x, y) = (pointer::clean_wire(surface_x), pointer::clean_wire(surface_y));
                    let ev = match target.kind {
                        SurfaceTargetKind::Overlay => {
                            RoutedSeatEvent::PointerEnterOverlay { seat: seat_name, serial, x, y }
                        }
                        SurfaceTargetKind::Catcher(output) => {
                            RoutedSeatEvent::PointerEnterCatcher { seat: seat_name, output, x, y }
                        }
                    };
                    state.push_event(target.token, ev);
                }
            }
            wl_pointer::Event::Leave { surface, .. } => {
                state.serial_events.push(WaylandSerialEvent::PointerLeave {
                    seat: seat_name,
                    surface: surface.id().protocol_id(),
                });
                let leaving = state.resolve_surface(&surface);
                let prev = state.seats.get_mut(&seat_name).and_then(|s| match s.pointer_focus {
                    Some((prev, _)) if leaving == Some(prev) => {
                        s.pointer_focus = None;
                        Some(prev)
                    }
                    _ => None,
                });
                if let Some(prev) = prev {
                    push_pointer_leave(state, seat_name, prev.token, prev.kind);
                }
            }
            wl_pointer::Event::Motion { surface_x, surface_y, .. } => {
                if let Some((target, _)) = state.seats.get(&seat_name).and_then(|s| s.pointer_focus) {
                    let (x, y) = (pointer::clean_wire(surface_x), pointer::clean_wire(surface_y));
                    let pt = match target.kind {
                        SurfaceTargetKind::Overlay => PointerTarget::Overlay,
                        SurfaceTargetKind::Catcher(output) => PointerTarget::Catcher(output),
                    };
                    state.push_event(target.token, RoutedSeatEvent::PointerMotion { seat: seat_name, target: pt, x, y });
                }
            }
            wl_pointer::Event::Button { serial, button, state: WEnum::Value(button_state), .. } => {
                let pressed = button_state == wl_pointer::ButtonState::Pressed;
                state.serial_events.push(WaylandSerialEvent::PointerButton {
                    seat: seat_name,
                    serial,
                    pressed,
                });
                if let Some((target, _)) = state.seats.get(&seat_name).and_then(|s| s.pointer_focus) {
                    let pt = match target.kind {
                        SurfaceTargetKind::Overlay => PointerTarget::Overlay,
                        SurfaceTargetKind::Catcher(output) => PointerTarget::Catcher(output),
                    };
                    state.push_event(
                        target.token,
                        RoutedSeatEvent::PointerButton { seat: seat_name, target: pt, serial, button, pressed },
                    );
                }
            }
            wl_pointer::Event::Axis { axis: WEnum::Value(axis), value, .. } => {
                if let Some(t) = state.overlay_pointer_focus(seat_name) && let Some(axis) = pointer_axis(axis) {
                    state.push_event(t, RoutedSeatEvent::PointerAxis { seat: seat_name, axis, value, framed: wl_pointer.version() >= 5 });
                }
            }
            wl_pointer::Event::AxisSource { axis_source: WEnum::Value(source) } => {
                if let Some(t) = state.overlay_pointer_focus(seat_name) && let Some(source) = pointer_axis_source(source) {
                    state.push_event(t, RoutedSeatEvent::PointerAxisSource { seat: seat_name, source });
                }
            }
            wl_pointer::Event::AxisDiscrete { axis: WEnum::Value(axis), discrete } => {
                if let Some(t) = state.overlay_pointer_focus(seat_name) && let Some(axis) = pointer_axis(axis) {
                    state.push_event(t, RoutedSeatEvent::PointerAxisDiscrete { seat: seat_name, axis, discrete });
                }
            }
            wl_pointer::Event::AxisValue120 { axis: WEnum::Value(axis), value120 } => {
                if let Some(t) = state.overlay_pointer_focus(seat_name) && let Some(axis) = pointer_axis(axis) {
                    state.push_event(t, RoutedSeatEvent::PointerAxisValue120 { seat: seat_name, axis, value120 });
                }
            }
            wl_pointer::Event::AxisStop { axis: WEnum::Value(axis), .. } => {
                if let Some(t) = state.overlay_pointer_focus(seat_name) && let Some(axis) = pointer_axis(axis) {
                    state.push_event(t, RoutedSeatEvent::PointerAxisStop { seat: seat_name, axis });
                }
            }
            wl_pointer::Event::Frame => {
                if let Some(t) = state.overlay_pointer_focus(seat_name) {
                    state.push_event(t, RoutedSeatEvent::PointerFrame { seat: seat_name });
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpPointerGesturePinchV1, SeatGlobal> for SeatRouterState {
    fn event(
        state: &mut Self,
        proxy: &ZwpPointerGesturePinchV1,
        event: zwp_pointer_gesture_pinch_v1::Event,
        &SeatGlobal(seat_name): &SeatGlobal,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if !state.seats.get(&seat_name).is_some_and(|s| s.pinch_gesture.as_ref() == Some(proxy)) { return; }
        match event {
            zwp_pointer_gesture_pinch_v1::Event::Begin { surface, .. } => {
                let next = state
                    .resolve_surface(&surface)
                    .filter(|t| t.kind == SurfaceTargetKind::Overlay && state.wants_pointer(*t))
                    .map(|t| t.token);
                let prev = state.seats.get_mut(&seat_name).and_then(|s| s.pinch_focus.take());
                if let Some(prev) = prev {
                    state.push_event(prev, RoutedSeatEvent::PinchReset);
                }
                if let Some(token) = next {
                    if let Some(slot) = state.seats.get_mut(&seat_name) {
                        slot.pinch_focus = Some(token);
                    }
                    state.push_event(token, RoutedSeatEvent::PinchBegin);
                }
            }
            zwp_pointer_gesture_pinch_v1::Event::Update { scale, rotation, .. } => {
                if let Some(token) = state.seats.get(&seat_name).and_then(|s| s.pinch_focus) {
                    state.push_event(
                        token,
                        RoutedSeatEvent::PinchUpdate { scale, rotation_cw_deg: rotation },
                    );
                }
            }
            zwp_pointer_gesture_pinch_v1::Event::End { cancelled, .. } => {
                if let Some(token) = state.seats.get_mut(&seat_name).and_then(|s| s.pinch_focus.take()) {
                    state.push_event(token, RoutedSeatEvent::PinchEnd { cancelled: cancelled != 0 });
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlTouch, SeatGlobal> for SeatRouterState {
    fn event(
        state: &mut Self,
        proxy: &WlTouch,
        event: wl_touch::Event,
        &SeatGlobal(seat_name): &SeatGlobal,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if !state.seats.get(&seat_name).is_some_and(|s| s.touch.as_ref() == Some(proxy)) { return; }
        match event {
            wl_touch::Event::Down { serial, surface, id, x, y, .. } => {
                state.serial_events.push(WaylandSerialEvent::TouchDown {
                    seat: seat_name,
                    surface: surface.id().protocol_id(),
                    serial,
                });
                let Some(target) = state.resolve_surface(&surface).filter(|t| state.wants_pointer(*t)) else { return };
                if let Some(slot) = state.seats.get_mut(&seat_name) { slot.touch_owners.insert(id, target); }
                let (x, y) = (pointer::clean_wire(x), pointer::clean_wire(y));
                let ev = match target.kind {
                    SurfaceTargetKind::Overlay => RoutedSeatEvent::TouchDownOverlay { seat: seat_name, serial, id, x, y },
                    SurfaceTargetKind::Catcher(output) => RoutedSeatEvent::TouchDownCatcher { seat: seat_name, output, id, x, y },
                };
                state.push_event(target.token, ev);
            }
            wl_touch::Event::Motion { id, x, y, .. } => {
                if let Some(&target) = state.seats.get(&seat_name).and_then(|s| s.touch_owners.get(&id)) {
                    let (x, y) = (pointer::clean_wire(x), pointer::clean_wire(y));
                    state.push_event(target.token, RoutedSeatEvent::TouchMotion { seat: seat_name, id, x, y });
                }
            }
            wl_touch::Event::Up { id, .. } => {
                if let Some(target) = state.seats.get_mut(&seat_name).and_then(|s| s.touch_owners.remove(&id)) {
                    state.push_event(target.token, RoutedSeatEvent::TouchUp { seat: seat_name, id });
                }
            }
            wl_touch::Event::Cancel => {
                let mut targets = Vec::new();
                if let Some(slot) = state.seats.get_mut(&seat_name) {
                    for (_, target) in slot.touch_owners.drain() {
                        if !targets.contains(&target.token) { targets.push(target.token); }
                    }
                }
                for token in targets {
                    state.push_event(token, RoutedSeatEvent::TouchCancel { seat: seat_name });
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlKeyboard, SeatGlobal> for SeatRouterState {
    fn event(
        state: &mut Self,
        proxy: &WlKeyboard,
        event: wl_keyboard::Event,
        &SeatGlobal(seat_name): &SeatGlobal,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if !state.seats.get(&seat_name).is_some_and(|s| s.keyboard.as_ref() == Some(proxy)) { return; }
        match event {
            wl_keyboard::Event::Enter { serial, surface, keys } => {
                state.serial_events.push(WaylandSerialEvent::KeyboardEnter {
                    seat: seat_name,
                    surface: surface.id().protocol_id(),
                });
                let next = resolve_key_surface(state, &surface);
                let mut stale = Vec::new();
                if let Some(slot) = state.seats.get_mut(&seat_name) {
                    for prev in slot.keyboard_notified.drain() {
                        if Some(prev) != next {
                            stale.push(prev);
                        }
                    }
                    slot.keyboard_focus = next;
                    if let Some(token) = next {
                        slot.keyboard_notified.insert(token);
                    }
                }
                for prev in stale {
                    state.push_event(
                        prev,
                        RoutedSeatEvent::KeyboardEnter {
                            seat: seat_name,
                            serial,
                            ours: false,
                            keys: Vec::new(),
                        },
                    );
                }
                if let Some(token) = next {
                    state.push_event(
                        token,
                        RoutedSeatEvent::KeyboardEnter {
                            seat: seat_name,
                            serial,
                            ours: true,
                            keys: keyboard::decode_entered_keys(&keys),
                        },
                    );
                }
            }
            wl_keyboard::Event::Leave { surface, .. } => {
                state.serial_events.push(WaylandSerialEvent::KeyboardLeave {
                    seat: seat_name,
                    surface: surface.id().protocol_id(),
                });
                let Some(token) = resolve_key_surface(state, &surface) else {
                    return;
                };
                if let Some(slot) = state.seats.get_mut(&seat_name) {
                    if slot.keyboard_focus == Some(token) {
                        slot.keyboard_focus = None;
                    }
                    slot.keyboard_notified.remove(&token);
                }
                state.push_event(token, RoutedSeatEvent::KeyboardLeave { seat: seat_name });
            }
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                let Some(map) = read_keymap_fd(fd, size) else {
                    return;
                };
                let src: Arc<str> = Arc::from(map);
                if let Some(slot) = state.seats.get_mut(&seat_name) {
                    slot.keymap_src = Some(Arc::clone(&src));
                }
                for slot in state.surfaces.values_mut() {
                    if slot.want_keys {
                        slot.push(RoutedSeatEvent::KeyboardKeymap { seat: seat_name, map: Arc::clone(&src) });
                    }
                }
            }
            wl_keyboard::Event::Modifiers { mods_depressed, mods_latched, mods_locked, group, .. } => {
                let mods = keyboard::ModState { depressed: mods_depressed, latched: mods_latched, locked: mods_locked, group };
                if let Some(slot) = state.seats.get_mut(&seat_name) { slot.mod_state = Some(mods); }
                for slot in state.surfaces.values_mut() {
                    if slot.want_keys { slot.push(RoutedSeatEvent::KeyboardModifiers { seat: seat_name, mods }); }
                }
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                if let Some(slot) = state.seats.get_mut(&seat_name) { slot.repeat_info = Some((rate, delay)); }
                for slot in state.surfaces.values_mut() {
                    if slot.want_keys { slot.push(RoutedSeatEvent::KeyboardRepeatInfo { seat: seat_name, rate, delay_ms: delay }); }
                }
            }
            wl_keyboard::Event::Key { serial, key, state: WEnum::Value(key_state), .. } => {
                let press = match key_state {
                    wl_keyboard::KeyState::Pressed => {
                        state.serial_events.push(WaylandSerialEvent::KeyboardKey {
                            seat: seat_name,
                            serial,
                            pressed: true,
                        });
                        KeyPressState::Pressed
                    }
                    wl_keyboard::KeyState::Released => {
                        state.serial_events.push(WaylandSerialEvent::KeyboardKey {
                            seat: seat_name,
                            serial,
                            pressed: false,
                        });
                        KeyPressState::Released
                    }
                    wl_keyboard::KeyState::Repeated => KeyPressState::Repeated,
                    _ => return,
                };
                if let Some(token) = state.seats.get(&seat_name).and_then(|s| s.keyboard_focus) {
                    state.push_event(
                        token,
                        RoutedSeatEvent::KeyboardKey { seat: seat_name, serial, key, state: press },
                    );
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpTextInputV3, SeatGlobal> for SeatRouterState {
    fn event(
        state: &mut Self,
        proxy: &ZwpTextInputV3,
        event: zwp_text_input_v3::Event,
        &SeatGlobal(seat_name): &SeatGlobal,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if !state.seats.get(&seat_name).is_some_and(|s| s.text_input.as_ref() == Some(proxy)) { return; }
        match event {
            zwp_text_input_v3::Event::Enter { surface } => {
                let next = resolve_key_surface(state, &surface);
                let prev = state.seats.get(&seat_name).and_then(|s| s.text_input_surface);
                if let Some(prev) = prev
                    && Some(prev) != next
                {
                    if next.is_none() {
                        disable_shared_text_input(state, seat_name);
                    } else if let Some(slot) = state.seats.get_mut(&seat_name) {
                        // Entering another owned surface invalidates server-side state directly;
                        // do not emit `disable` over the new surface's enter.
                        slot.text_input_enabled = false;
                    }
                    state.push_event(prev, RoutedSeatEvent::TextInputLeave { seat: seat_name });
                }
                if let Some(slot) = state.seats.get_mut(&seat_name) {
                    slot.text_input_surface = next;
                }
                if let Some(token) = next {
                    state.push_event(token, RoutedSeatEvent::TextInputEnter { seat: seat_name });
                }
            }
            zwp_text_input_v3::Event::Leave { surface } => {
                let leaving = resolve_key_surface(state, &surface);
                let prev = state.seats.get(&seat_name).and_then(|s| s.text_input_surface);
                if let Some(token) = prev
                    && leaving == Some(token)
                {
                    disable_shared_text_input(state, seat_name);
                    if let Some(slot) = state.seats.get_mut(&seat_name) {
                        slot.text_input_surface = None;
                    }
                    state.push_event(token, RoutedSeatEvent::TextInputLeave { seat: seat_name });
                }
            }
            zwp_text_input_v3::Event::PreeditString { text, cursor_begin, cursor_end } => {
                if let Some(token) = state.seats.get(&seat_name).and_then(|s| s.text_input_surface) {
                    state.push_event(
                        token,
                        RoutedSeatEvent::TextInputPreedit { text, cursor_begin, cursor_end },
                    );
                }
            }
            zwp_text_input_v3::Event::CommitString { text } => {
                if let Some(token) = state.seats.get(&seat_name).and_then(|s| s.text_input_surface) {
                    state.push_event(token, RoutedSeatEvent::TextInputCommit { text });
                }
            }
            zwp_text_input_v3::Event::Done { .. } => {
                if let Some(token) = state.seats.get(&seat_name).and_then(|s| s.text_input_surface) {
                    state.push_event(token, RoutedSeatEvent::TextInputDone);
                }
            }
            _ => {}
        }
    }
}
