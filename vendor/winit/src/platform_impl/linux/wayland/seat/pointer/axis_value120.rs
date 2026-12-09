//! High-resolution Wayland pointer wheel (`wl_pointer::Event::AxisValue120`, `wl_seat` v8+).
//!
//! `smithay-client-toolkit 0.19.2` binds `wl_seat` at version `1..=7` and its `WlPointer`
//! dispatcher does not handle `AxisValue120`. For compositors advertising `wl_seat` >= v8,
//! `HighResAxisState` binds a companion v8 `wl_seat` and `wl_pointer` per seat so top-level
//! windows receive proportional `axis_value120` wheel deltas without double-counting against
//! sctk's v7 `wl_pointer` or disturbing `ThemedPointer` cursor theming.

use std::sync::Mutex;

use ahash::AHashMap;

use sctk::compositor::SurfaceData;
use sctk::reexports::client::backend::ObjectId;
use sctk::reexports::client::globals::GlobalList;
use sctk::reexports::client::protocol::wl_pointer::{self, AxisSource, WlPointer};
use sctk::reexports::client::protocol::wl_seat::{self, WlSeat};
use sctk::reexports::client::protocol::wl_surface::WlSurface;
use sctk::reexports::client::{delegate_dispatch, Connection, Dispatch, Proxy, QueueHandle, WEnum};
use sctk::registry::{ProvidesRegistryState, RegistryHandler};

use crate::dpi::LogicalPosition;
use crate::event::{MouseScrollDelta, TouchPhase, WindowEvent};
use crate::platform_impl::wayland::state::WinitState;
use crate::platform_impl::wayland::{self, DeviceId};

/// Per-axis accumulated data for a single `wl_pointer` frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct AxisFrame {
    pub absolute: f64,
    pub discrete: i32,
    pub value120: i32,
    pub stop: bool,
}

impl AxisFrame {
    fn has_motion(self) -> bool {
        self.value120 != 0 || self.discrete != 0 || self.absolute != 0.0
    }
}

/// Pending axis events accumulated until `wl_pointer.frame`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct PendingAxisFrame {
    pub horizontal: AxisFrame,
    pub vertical: AxisFrame,
    pub source: Option<AxisSource>,
}

/// Converts a Wayland `wl_pointer::axis_value120` delta into winit `LineDelta` detents.
///
/// Wayland's sign convention is the inverse of winit's (positive Wayland axis scrolls down/right;
/// winit positive `LineDelta` moves content down/right). Multiples of `120` divide exactly so
/// whole notches always satisfy `delta.fract() == 0.0`, while fractional detents (`15`, `30`,
/// `60`, etc.) preserve exact proportional scaling.
#[inline]
pub(crate) fn value120_to_lines(value120: i32) -> f32 {
    if value120 == 0 {
        0.0
    } else if value120 % 120 == 0 {
        -(value120 / 120) as f32
    } else {
        -(f64::from(value120) / 120.0) as f32
    }
}

/// Translates one Wayland `wl_pointer` axis frame into a winit `(MouseScrollDelta, TouchPhase)`,
/// updating `stored_phase` in place.
///
/// Returns `None` when the frame carries no motion and does not terminate an active phased scroll
/// gesture.
pub(crate) fn translate_axis_frame(
    frame: PendingAxisFrame,
    scale_factor: f64,
    framed: bool,
    stored_phase: &mut TouchPhase,
) -> Option<(MouseScrollDelta, TouchPhase)> {
    // Chromium 152, wayland_pointer.cc: OnAxis converts surface units by
    // kWheelDelta / kAxisValueScale. Only finger and continuous sources use
    // this gain here: a wheel can send axis-only frames between detents on v7.
    const FINGER_POINTS_PER_AXIS_UNIT: f64 = 120.0 / 10.0;

    let clean = |v: f32| if v == 0.0 { 0.0 } else { v };
    let (h, v) = (frame.horizontal, frame.vertical);
    let has_value120 = h.value120 != 0 || v.value120 != 0;
    let has_discrete = h.discrete != 0 || v.discrete != 0;
    let any_stop = h.stop || v.stop;
    let all_moving_stopped =
        any_stop && (!h.has_motion() || h.stop) && (!v.has_motion() || v.stop);
    let active = matches!(*stored_phase, TouchPhase::Started | TouchPhase::Moved);

    // Prefer `axis_value120` (v8+), then `axis_discrete` (v5..=v7), then continuous `axis`.
    // Never double-count `axis` when `axis_value120` or `axis_discrete` is present in the frame.
    let (delta, moved) = if has_value120 {
        (
            MouseScrollDelta::LineDelta(
                value120_to_lines(h.value120),
                value120_to_lines(v.value120),
            ),
            true,
        )
    } else if has_discrete {
        (
            MouseScrollDelta::LineDelta(
                clean((-i64::from(h.discrete)) as f32),
                clean((-i64::from(v.discrete)) as f32),
            ),
            true,
        )
    } else {
        let gain = match frame.source {
            Some(AxisSource::Finger | AxisSource::Continuous) => FINGER_POINTS_PER_AXIS_UNIT,
            _ => 1.0,
        };
        let dx = -h.absolute * gain;
        let dy = -v.absolute * gain;
        let moved = dx != 0.0 || dy != 0.0;
        (
            MouseScrollDelta::PixelDelta(
                LogicalPosition::new(dx, dy).to_physical(scale_factor),
            ),
            moved,
        )
    };

    if !moved && (!all_moving_stopped || !active) {
        if all_moving_stopped {
            *stored_phase = TouchPhase::Ended;
        }
        return None;
    }

    // Wayland never emits `axis_stop` for `Wheel` / `WheelTilt`, nor for unframed (< v5)
    // pointers, so keep wheel frames unphased (`Moved` emitted, `stored_phase` idle as `Ended`).
    let phased = framed
        && !has_value120
        && !has_discrete
        && !matches!(frame.source, Some(AxisSource::Wheel | AxisSource::WheelTilt));

    let phase = if all_moving_stopped {
        *stored_phase = TouchPhase::Ended;
        TouchPhase::Ended
    } else if !phased {
        *stored_phase = TouchPhase::Ended;
        TouchPhase::Moved
    } else if active {
        *stored_phase = TouchPhase::Moved;
        TouchPhase::Moved
    } else {
        *stored_phase = TouchPhase::Started;
        TouchPhase::Started
    };

    Some((delta, phase))
}

#[derive(Debug)]
pub struct HighResSeatData {
    global_name: u32,
}

#[derive(Debug)]
struct HighResPointerDataInner {
    surface: Option<WlSurface>,
    pending_surface: Option<WlSurface>,
    pending: Option<PendingAxisFrame>,
    phase: TouchPhase,
}

impl Default for HighResPointerDataInner {
    fn default() -> Self {
        Self {
            surface: None,
            pending_surface: None,
            pending: None,
            phase: TouchPhase::Ended,
        }
    }
}

#[derive(Debug, Default)]
pub struct HighResPointerData {
    inner: Mutex<HighResPointerDataInner>,
}

struct HighResSeatEntry {
    v7_seat_id: Option<ObjectId>,
    seat: WlSeat,
    pointer: Option<WlPointer>,
}

impl Drop for HighResSeatEntry {
    fn drop(&mut self) {
        if let Some(pointer) = self.pointer.take() {
            if pointer.version() >= 3 {
                pointer.release();
            }
        }
        if self.seat.version() >= 5 {
            self.seat.release();
        }
    }
}

/// Companion `wl_seat` v8 registry manager providing `wl_pointer::Event::AxisValue120`.
#[derive(Default)]
pub struct HighResAxisState {
    seats: AHashMap<u32, HighResSeatEntry>,
}

impl HighResAxisState {
    pub fn new(
        globals: &GlobalList,
        queue_handle: &QueueHandle<WinitState>,
        v7_seats: &[WlSeat],
    ) -> Self {
        let mut seats = AHashMap::default();
        let seat_iface = WlSeat::interface().name;
        globals.contents().with_list(|list| {
            let seat_globals = list.iter().filter(|g| g.interface == seat_iface);
            for (global, v7_seat) in seat_globals.zip(v7_seats.iter()) {
                if global.version >= 8 {
                    let seat: WlSeat = globals.registry().bind(
                        global.name,
                        8,
                        queue_handle,
                        HighResSeatData { global_name: global.name },
                    );
                    seats.insert(
                        global.name,
                        HighResSeatEntry {
                            v7_seat_id: Some(v7_seat.id()),
                            seat,
                            pointer: None,
                        },
                    );
                }
            }
        });
        Self { seats }
    }
}

impl RegistryHandler<WinitState> for HighResAxisState {
    fn new_global(
        state: &mut WinitState,
        _conn: &Connection,
        qh: &QueueHandle<WinitState>,
        name: u32,
        interface: &str,
        version: u32,
    ) {
        if interface != WlSeat::interface().name || version < 8 {
            return;
        }
        let v7_seat_id = state.seat_state.seats().last().map(|seat| seat.id());
        let Ok(seat) = state.registry().bind_specific::<WlSeat, _, _>(
            qh,
            name,
            8..=8,
            HighResSeatData { global_name: name },
        ) else {
            return;
        };
        state.high_res_axis.seats.insert(
            name,
            HighResSeatEntry { v7_seat_id, seat, pointer: None },
        );
    }

    fn remove_global(
        state: &mut WinitState,
        _conn: &Connection,
        _qh: &QueueHandle<WinitState>,
        name: u32,
        interface: &str,
    ) {
        if interface != WlSeat::interface().name {
            return;
        }
        if let Some(entry) = state.high_res_axis.seats.remove(&name) {
            if let Some(v7_seat_id) = entry.v7_seat_id.as_ref() {
                if let Some(winit_seat) = state.seats.get_mut(v7_seat_id) {
                    winit_seat.has_high_res_pointer = false;
                }
            }
        }
    }
}

impl Dispatch<WlSeat, HighResSeatData, WinitState> for HighResAxisState {
    fn event(
        state: &mut WinitState,
        seat: &WlSeat,
        event: wl_seat::Event,
        data: &HighResSeatData,
        _conn: &Connection,
        qh: &QueueHandle<WinitState>,
    ) {
        let wl_seat::Event::Capabilities { capabilities } = event else {
            return;
        };
        let capabilities = wl_seat::Capability::from_bits_truncate(capabilities.into());
        let has_pointer = capabilities.contains(wl_seat::Capability::Pointer);

        let v7_seat_id = match state.high_res_axis.seats.get_mut(&data.global_name) {
            Some(entry) => {
                if has_pointer && entry.pointer.is_none() {
                    entry.pointer = Some(seat.get_pointer(qh, HighResPointerData::default()));
                } else if !has_pointer {
                    if let Some(pointer) = entry.pointer.take() {
                        if pointer.version() >= 3 {
                            pointer.release();
                        }
                    }
                }
                entry.v7_seat_id.clone()
            },
            None => return,
        };

        if let Some(v7_seat_id) = v7_seat_id {
            if let Some(winit_seat) = state.seats.get_mut(&v7_seat_id) {
                winit_seat.has_high_res_pointer = has_pointer;
            }
        }
    }
}

impl Dispatch<WlPointer, HighResPointerData, WinitState> for HighResAxisState {
    fn event(
        state: &mut WinitState,
        pointer: &WlPointer,
        event: wl_pointer::Event,
        udata: &HighResPointerData,
        _conn: &Connection,
        _qh: &QueueHandle<WinitState>,
    ) {
        match event {
            wl_pointer::Event::Enter { surface, .. } => {
                let mut inner = udata.inner.lock().unwrap();
                inner.surface = Some(surface);
                if inner.pending.is_none() {
                    inner.phase = TouchPhase::Ended;
                }
            },
            wl_pointer::Event::Leave { surface, .. } => {
                let mut inner = udata.inner.lock().unwrap();
                if inner.surface.as_ref() == Some(&surface) {
                    inner.surface = None;
                }
                if inner.pending.is_none() {
                    inner.phase = TouchPhase::Ended;
                }
            },
            wl_pointer::Event::Axis { axis: WEnum::Value(axis), value, .. } => {
                if value.is_finite() {
                    let mut inner = udata.inner.lock().unwrap();
                    if inner.pending.is_none() {
                        inner.pending_surface = inner.surface.clone();
                    }
                    let frame = inner.pending.get_or_insert_with(PendingAxisFrame::default);
                    match axis {
                        wl_pointer::Axis::VerticalScroll => frame.vertical.absolute += value,
                        wl_pointer::Axis::HorizontalScroll => frame.horizontal.absolute += value,
                        _ => {},
                    }
                }
            },
            wl_pointer::Event::AxisSource { axis_source: WEnum::Value(source) } => {
                let mut inner = udata.inner.lock().unwrap();
                if inner.pending.is_none() {
                    inner.pending_surface = inner.surface.clone();
                }
                inner.pending.get_or_insert_with(PendingAxisFrame::default).source = Some(source);
            },
            wl_pointer::Event::AxisStop { axis: WEnum::Value(axis), .. } => {
                let mut inner = udata.inner.lock().unwrap();
                if inner.pending.is_none() {
                    inner.pending_surface = inner.surface.clone();
                }
                let frame = inner.pending.get_or_insert_with(PendingAxisFrame::default);
                match axis {
                    wl_pointer::Axis::VerticalScroll => frame.vertical.stop = true,
                    wl_pointer::Axis::HorizontalScroll => frame.horizontal.stop = true,
                    _ => {},
                }
            },
            wl_pointer::Event::AxisDiscrete { axis: WEnum::Value(axis), discrete } => {
                let mut inner = udata.inner.lock().unwrap();
                if inner.pending.is_none() {
                    inner.pending_surface = inner.surface.clone();
                }
                let frame = inner.pending.get_or_insert_with(PendingAxisFrame::default);
                match axis {
                    wl_pointer::Axis::VerticalScroll => {
                        frame.vertical.discrete = frame.vertical.discrete.saturating_add(discrete);
                    },
                    wl_pointer::Axis::HorizontalScroll => {
                        frame.horizontal.discrete =
                            frame.horizontal.discrete.saturating_add(discrete);
                    },
                    _ => {},
                }
            },
            wl_pointer::Event::AxisValue120 { axis: WEnum::Value(axis), value120 } => {
                let mut inner = udata.inner.lock().unwrap();
                if inner.pending.is_none() {
                    inner.pending_surface = inner.surface.clone();
                }
                let frame = inner.pending.get_or_insert_with(PendingAxisFrame::default);
                match axis {
                    wl_pointer::Axis::VerticalScroll => {
                        frame.vertical.value120 = frame.vertical.value120.saturating_add(value120);
                    },
                    wl_pointer::Axis::HorizontalScroll => {
                        frame.horizontal.value120 =
                            frame.horizontal.value120.saturating_add(value120);
                    },
                    _ => {},
                }
            },
            wl_pointer::Event::Frame => {
                let (surface, frame, surface_changed) = {
                    let mut inner = udata.inner.lock().unwrap();
                    let pending = inner.pending.take();
                    let pending_surface = inner.pending_surface.take();
                    let Some(frame) = pending else {
                        if inner.surface.is_none() {
                            inner.phase = TouchPhase::Ended;
                        }
                        return;
                    };
                    let Some(surface) = pending_surface.or_else(|| inner.surface.clone()) else {
                        inner.phase = TouchPhase::Ended;
                        return;
                    };
                    let surface_changed = inner.surface.as_ref() != Some(&surface);
                    (surface, frame, surface_changed)
                };

                let parent_surface = match surface.data::<SurfaceData>() {
                    Some(data) => data.parent_surface().unwrap_or(&surface),
                    None => {
                        if surface_changed {
                            udata.inner.lock().unwrap().phase = TouchPhase::Ended;
                        }
                        return;
                    },
                };
                let window_id = wayland::make_wid(parent_surface);
                let scale_factor = match state.windows.get_mut().get(&window_id) {
                    Some(window) => window.lock().unwrap().scale_factor(),
                    None => {
                        if surface_changed {
                            udata.inner.lock().unwrap().phase = TouchPhase::Ended;
                        }
                        return;
                    },
                };

                let mut inner = udata.inner.lock().unwrap();
                let wheel = translate_axis_frame(
                    frame,
                    scale_factor,
                    pointer.version() >= 5,
                    &mut inner.phase,
                );
                if surface_changed {
                    inner.phase = TouchPhase::Ended;
                }
                drop(inner);

                if let Some((delta, phase)) = wheel {
                    let device_id =
                        crate::event::DeviceId(crate::platform_impl::DeviceId::Wayland(DeviceId));
                    state.events_sink.push_window_event(
                        WindowEvent::MouseWheel { device_id, delta, phase },
                        window_id,
                    );
                }
            },
            // Motion, Button, AxisRelativeDirection (v9), and unknown variants: cursor/button
            // handling remains on sctk's ThemedPointer.
            _ => {},
        }
    }
}

delegate_dispatch!(WinitState: [WlSeat: HighResSeatData] => HighResAxisState);
delegate_dispatch!(WinitState: [WlPointer: HighResPointerData] => HighResAxisState);

#[cfg(test)]
mod tests {
    use super::{translate_axis_frame, value120_to_lines, AxisFrame, PendingAxisFrame};
    use crate::dpi::PhysicalPosition;
    use crate::event::{MouseScrollDelta, TouchPhase};
    use sctk::reexports::client::protocol::wl_pointer::AxisSource;

    #[test]
    fn value120_fractional_and_whole_detents_scale_proportionally() {
        assert_eq!(value120_to_lines(0), 0.0);
        assert_eq!(value120_to_lines(15), -0.125);
        assert_eq!(value120_to_lines(30), -0.25);
        assert_eq!(value120_to_lines(60), -0.5);
        assert_eq!(value120_to_lines(120), -1.0);
        assert_eq!(value120_to_lines(-120), 1.0);
        assert_eq!(value120_to_lines(240), -2.0);
        assert!(value120_to_lines(i32::MIN).is_finite());

        let mut stored = TouchPhase::Ended;
        for (v120, expected_y) in [(15, -0.125), (30, -0.25), (60, -0.5), (120, -1.0)] {
            let frame = PendingAxisFrame {
                vertical: AxisFrame {
                    absolute: f64::from(v120) / 8.0,
                    value120: v120,
                    ..Default::default()
                },
                source: Some(AxisSource::Wheel),
                ..Default::default()
            };
            let got = translate_axis_frame(frame, 2.0, true, &mut stored);
            assert_eq!(got, Some((MouseScrollDelta::LineDelta(0.0, expected_y), TouchPhase::Moved)));
            assert_eq!(stored, TouchPhase::Ended, "wheel must never stick stored_phase");
        }
    }

    #[test]
    fn v7_discrete_and_sub_detent_wheel_frames_never_stick_phase_or_double_count() {
        let mut stored = TouchPhase::Ended;

        // v7 sub-detent axis-only wheel frame: unphased Moved, stored_phase stays Ended.
        let sub_detent = PendingAxisFrame {
            vertical: AxisFrame { absolute: 1.875, ..Default::default() },
            source: Some(AxisSource::Wheel),
            ..Default::default()
        };
        assert_eq!(
            translate_axis_frame(sub_detent, 2.0, true, &mut stored),
            Some((
                MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -3.75)),
                TouchPhase::Moved,
            )),
        );
        assert_eq!(stored, TouchPhase::Ended);

        // v7 detent frame with both axis and discrete: emits LineDelta once without double-count.
        let discrete = PendingAxisFrame {
            vertical: AxisFrame { absolute: 15.0, discrete: 1, ..Default::default() },
            source: Some(AxisSource::Wheel),
            ..Default::default()
        };
        assert_eq!(
            translate_axis_frame(discrete, 2.0, true, &mut stored),
            Some((MouseScrollDelta::LineDelta(0.0, -1.0), TouchPhase::Moved)),
        );
        assert_eq!(stored, TouchPhase::Ended);

        // Follow-up touchpad scroll begins cleanly with TouchPhase::Started.
        let finger_start = PendingAxisFrame {
            vertical: AxisFrame { absolute: 2.5, ..Default::default() },
            source: Some(AxisSource::Finger),
            ..Default::default()
        };
        assert_eq!(
            translate_axis_frame(finger_start, 1.0, true, &mut stored),
            Some((
                MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -30.0)),
                TouchPhase::Started,
            )),
        );
        assert_eq!(stored, TouchPhase::Started);

        // Partial axis_stop on non-moving horizontal axis keeps vertical gesture Moved.
        let partial_stop = PendingAxisFrame {
            horizontal: AxisFrame { stop: true, ..Default::default() },
            vertical: AxisFrame { absolute: 1.0, ..Default::default() },
            source: Some(AxisSource::Finger),
        };
        assert_eq!(
            translate_axis_frame(partial_stop, 1.0, true, &mut stored),
            Some((
                MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -12.0)),
                TouchPhase::Moved,
            )),
        );
        assert_eq!(stored, TouchPhase::Moved);

        // Final stop ends gesture; duplicate stop while idle emits None.
        let finger_stop = PendingAxisFrame {
            vertical: AxisFrame { stop: true, ..Default::default() },
            source: Some(AxisSource::Finger),
            ..Default::default()
        };
        assert_eq!(
            translate_axis_frame(finger_stop, 1.0, true, &mut stored),
            Some((
                MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 0.0)),
                TouchPhase::Ended,
            )),
        );
        assert_eq!(stored, TouchPhase::Ended);
        assert_eq!(translate_axis_frame(finger_stop, 1.0, true, &mut stored), None);
    }

    #[test]
    fn wheel_tilt_and_pre_v5_unframed_stay_unphased() {
        let mut stored = TouchPhase::Ended;

        let tilt = PendingAxisFrame {
            horizontal: AxisFrame { value120: -120, ..Default::default() },
            source: Some(AxisSource::WheelTilt),
            ..Default::default()
        };
        assert_eq!(
            translate_axis_frame(tilt, 1.0, true, &mut stored),
            Some((MouseScrollDelta::LineDelta(1.0, 0.0), TouchPhase::Moved)),
        );
        assert_eq!(stored, TouchPhase::Ended);

        let pre_v5 = PendingAxisFrame {
            vertical: AxisFrame { absolute: 15.0, ..Default::default() },
            ..Default::default()
        };
        assert_eq!(
            translate_axis_frame(pre_v5, 1.0, false, &mut stored),
            Some((
                MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -15.0)),
                TouchPhase::Moved,
            )),
        );
        assert_eq!(stored, TouchPhase::Ended);
    }
}
