//! Wayland protocol state, global registry bindings, and core `Dispatch` implementations.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rune_core::FxHashMap;
use rune_wayland::backend::ObjectId;
use rune_wayland::protocol::wl_compositor::WlCompositor;
use rune_wayland::protocol::wl_output::WlOutput;
use rune_wayland::protocol::wl_registry::{self, WlRegistry};
use rune_wayland::protocol::wl_seat::WlSeat;
use rune_wayland::protocol::wl_shm::WlShm;
use rune_wayland::protocol::wl_surface::WlSurface;
use rune_wayland::{Connection, Dispatch, Proxy, QueueHandle};
use rune_wayland::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
use rune_wayland::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
#[cfg(feature = "wayland-full")]
use rune_wayland::wp::pointer_constraints::zv1::client::zwp_pointer_constraints_v1::ZwpPointerConstraintsV1;
#[cfg(feature = "wayland-full")]
use rune_wayland::wp::pointer_gestures::zv1::client::zwp_pointer_gestures_v1::ZwpPointerGesturesV1;
#[cfg(feature = "wayland-full")]
use rune_wayland::wp::pointer_warp::v1::client::wp_pointer_warp_v1::WpPointerWarpV1;
#[cfg(feature = "wayland-full")]
use rune_wayland::wp::relative_pointer::zv1::client::zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1;
#[cfg(feature = "wayland-full")]
use rune_wayland::wp::tablet::zv2::client::zwp_tablet_manager_v2::ZwpTabletManagerV2;
#[cfg(feature = "wayland-full")]
use rune_wayland::wp::text_input::zv3::client::zwp_text_input_manager_v3::ZwpTextInputManagerV3;
use rune_wayland::wp::viewporter::client::wp_viewporter::WpViewporter;
use rune_wayland::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use rune_wayland::xdg::decoration::zv1::client::zxdg_decoration_manager_v1::ZxdgDecorationManagerV1;
use rune_wayland::xdg::shell::client::xdg_wm_base::XdgWmBase;
#[cfg(feature = "wayland-full")]
use rune_wayland::xdg::toplevel_icon::v1::client::xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1;
use rune_wayland::xdg::xdg_output::zv1::client::zxdg_output_manager_v1::ZxdgOutputManagerV1;

#[cfg(feature = "wayland-full")]
use crate::event::{DeviceEvents, WindowEvent};
use crate::unix::EventSink;
use crate::unix::poll_loop::{TimerId, TimerQueue};
use crate::window::{AsyncRequestSerial, WindowId};

use super::cursor::apply_pointer_cursor;
use super::output::{OutputData, OutputInfo, remove_monitor, same_output, upsert_monitor};
#[cfg(feature = "wayland-full")]
use super::seat::gestures::{PinchGestureData, PinchState};
use super::seat::serial::WaylandSerialTracker;
#[cfg(feature = "wayland-full")]
use super::seat::teardown_seat_tablet;
use super::seat::{
    SeatData, SeatState, teardown_seat_keyboard, teardown_seat_pointer, teardown_seat_touch,
};
use super::window::WaylandWindowState;
use super::logical_to_physical_rounded;

/// User data for `xdg_activation_token_v1`.
#[derive(Debug, Clone)]
pub(crate) enum ActivationTokenData {
    Request { window_id: WindowId, serial: AsyncRequestSerial },
    Attention(WlSurface),
}

/// User data identifying which [`WindowId`] owns an `xdg_surface`, `xdg_toplevel`, etc.
#[derive(Debug, Clone, Copy)]
pub(crate) struct WindowObjectData(pub(crate) WindowId);

/// Whether a completed Wayland display read should set `dispatched_events = true`.
#[inline]
pub(crate) fn should_mark_dispatched(
    read_ok: bool,
    wake_on_wayland_read: bool,
    has_events: bool,
    has_redraws: bool,
) -> bool {
    read_ok && (wake_on_wayland_read || has_events || has_redraws)
}

/// Returns the maximum clamped integer scale factor (`>= 1`) across a window's currently entered
/// live outputs, or `None` when no live entered outputs remain.
pub(crate) fn max_entered_output_scale(scales: impl IntoIterator<Item = i32>) -> Option<f64> {
    scales.into_iter().map(|s| s.max(1)).max().map(f64::from)
}

/// Resets an active pinch gesture to [`PinchState::Idle`] when its target window closes, leaving
/// gestures targeting other windows untouched.
#[cfg(feature = "wayland-full")]
pub(crate) fn reset_pinch_for_window(data: &PinchGestureData, closed_id: WindowId) {
    let mut guard = data.state.lock().unwrap();
    if matches!(*guard, PinchState::Active { window_id, .. } if window_id == closed_id) {
        *guard = PinchState::Idle;
    }
}

/// Central mutable Wayland protocol state dispatched by `EventQueue<WaylandState>`.
pub(crate) struct WaylandState {
    pub(crate) compositor: Option<WlCompositor>,
    pub(crate) subcompositor_name: Option<u32>,
    pub(crate) has_subcompositor: Arc<AtomicBool>,
    pub(crate) shm: Option<WlShm>,
    pub(crate) xdg_wm_base: Option<XdgWmBase>,
    pub(crate) decoration_manager: Option<ZxdgDecorationManagerV1>,
    pub(crate) fractional_scale_manager: Option<WpFractionalScaleManagerV1>,
    pub(crate) viewporter: Option<WpViewporter>,
    pub(crate) cursor_shape_manager: Option<WpCursorShapeManagerV1>,
    #[cfg(feature = "wayland-full")]
    pub(crate) pointer_constraints: Option<ZwpPointerConstraintsV1>,
    #[cfg(feature = "wayland-full")]
    pub(crate) pointer_warp: Option<WpPointerWarpV1>,
    #[cfg(feature = "wayland-full")]
    pub(crate) relative_pointer_manager: Option<ZwpRelativePointerManagerV1>,
    #[cfg(feature = "wayland-full")]
    pub(crate) pointer_gestures: Option<ZwpPointerGesturesV1>,
    #[cfg(feature = "wayland-full")]
    pub(crate) tablet_manager: Option<(u32, ZwpTabletManagerV2)>,
    #[cfg(feature = "wayland-full")]
    pub(crate) text_input_manager: Option<ZwpTextInputManagerV3>,
    pub(crate) xdg_activation: Option<XdgActivationV1>,
    #[cfg(feature = "wayland-full")]
    pub(crate) toplevel_icon_manager: Option<XdgToplevelIconManagerV1>,
    #[cfg(feature = "wayland-full")]
    pub(crate) color: Arc<Mutex<super::color::ColorManagerShared>>,
    pub(crate) xdg_output_manager: Option<(u32, ZxdgOutputManagerV1)>,

    pub(crate) monitors: Arc<Mutex<Vec<OutputInfo>>>,
    pub(crate) outputs_generation: Arc<AtomicU64>,
    pub(crate) serial_tracker: Arc<Mutex<WaylandSerialTracker>>,
    pub(crate) seats: FxHashMap<ObjectId, SeatState>,
    pub(crate) seats_activated: bool,
    pub(crate) windows: FxHashMap<WindowId, Arc<Mutex<WaylandWindowState>>>,
    pub(crate) closed_flags: FxHashMap<WindowId, Arc<AtomicBool>>,
    pub(crate) redraw_flags: FxHashMap<WindowId, Arc<AtomicBool>>,

    pub(crate) events_sink: EventSink,
    pub(crate) timer_queue: TimerQueue,
    pub(crate) repeat_timer_seats: FxHashMap<TimerId, ObjectId>,
    #[cfg(feature = "wayland-full")]
    pub(crate) device_events: DeviceEvents,
    pub(crate) dispatched_events: bool,
    pub(crate) wake_on_wayland_read: bool,
}

impl WaylandState {
    pub(crate) fn new() -> Self {
        Self {
            compositor: None,
            subcompositor_name: None,
            has_subcompositor: Arc::new(AtomicBool::new(false)),
            shm: None,
            xdg_wm_base: None,
            decoration_manager: None,
            fractional_scale_manager: None,
            viewporter: None,
            cursor_shape_manager: None,
            #[cfg(feature = "wayland-full")]
            pointer_constraints: None,
            #[cfg(feature = "wayland-full")]
            pointer_warp: None,
            #[cfg(feature = "wayland-full")]
            relative_pointer_manager: None,
            #[cfg(feature = "wayland-full")]
            pointer_gestures: None,
            #[cfg(feature = "wayland-full")]
            tablet_manager: None,
            #[cfg(feature = "wayland-full")]
            text_input_manager: None,
            xdg_activation: None,
            #[cfg(feature = "wayland-full")]
            toplevel_icon_manager: None,
            #[cfg(feature = "wayland-full")]
            color: Arc::new(Mutex::new(super::color::ColorManagerShared::default())),
            xdg_output_manager: None,
            monitors: Arc::new(Mutex::new(Vec::new())),
            outputs_generation: Arc::new(AtomicU64::new(1)),
            serial_tracker: Arc::new(Mutex::new(WaylandSerialTracker::default())),
            seats: FxHashMap::default(),
            seats_activated: false,
            windows: FxHashMap::default(),
            closed_flags: FxHashMap::default(),
            redraw_flags: FxHashMap::default(),
            events_sink: EventSink::new(),
            timer_queue: TimerQueue::default(),
            repeat_timer_seats: FxHashMap::default(),
            #[cfg(feature = "wayland-full")]
            device_events: DeviceEvents::default(),
            dispatched_events: true,
            wake_on_wayland_read: false,
        }
    }

    #[cfg(feature = "wayland-full")]
    pub(crate) fn any_window_focused(&self) -> bool {
        self.windows.values().any(|w| w.lock().unwrap().has_focus())
    }

    pub(crate) fn has_pending_redraws(&self) -> bool {
        self.redraw_flags.iter().any(|(wid, f)| {
            f.load(Ordering::Acquire)
                && self.windows.get(wid).is_some_and(|w| {
                    w.lock().unwrap_or_else(std::sync::PoisonError::into_inner).can_redraw()
                })
        })
    }

    /// Collects configured windows with a pending redraw and no in-flight frame callback into
    /// `out` (clearing `out` first), clearing each returned window's redraw flag and consuming any
    /// completed callback latch.
    pub(crate) fn take_ready_redraws_into(&self, out: &mut Vec<WindowId>) {
        out.clear();
        for (&wid, flag) in &self.redraw_flags {
            if !flag.load(Ordering::Acquire) {
                continue;
            }
            let ready = self.windows.get(&wid).is_some_and(|w| {
                w.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take_redraw_ready()
            });
            if ready && flag.swap(false, Ordering::AcqRel) {
                out.push(wid);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn take_ready_redraws(&self) -> Vec<WindowId> {
        let mut ready_windows = Vec::new();
        self.take_ready_redraws_into(&mut ready_windows);
        ready_windows
    }

    /// Destroys Wayland protocol objects for every already-dropped window, returning removed
    /// handles so callers can drop them outside any outer borrows.
    pub(crate) fn take_closed_windows(&mut self) -> Vec<Arc<Mutex<WaylandWindowState>>> {
        let closed_ids: Vec<WindowId> = self
            .closed_flags
            .iter()
            .filter_map(|(&id, flag)| flag.load(Ordering::Acquire).then_some(id))
            .collect();
        let mut removed = Vec::with_capacity(closed_ids.len());
        for id in closed_ids {
            self.closed_flags.remove(&id);
            self.redraw_flags.remove(&id);
            for seat in self.seats.values_mut() {
                if let Some(kb) = seat.keyboard.as_mut() {
                    if kb.focused_window == Some(id) {
                        kb.focused_window = None;
                        kb.stop_repeat(&mut self.timer_queue, &mut self.repeat_timer_seats);
                    }
                }
                if let Some(ptr) = seat.pointer.as_mut() {
                    if ptr.surface == Some(id) {
                        ptr.clear_surface_focus();
                    }
                }
                seat.touch_points.retain(|_, tp| tp.window_id != id);
                #[cfg(feature = "wayland-full")]
                if let Some(pinch) = seat.pinch_gesture.as_ref() {
                    if let Some(pdata) = pinch.data::<PinchGestureData>() {
                        reset_pinch_for_window(pdata, id);
                    }
                }
                #[cfg(feature = "wayland-full")]
                if let Some(ts) = seat.tablet_seat.as_mut() {
                    ts.on_window_closed(id);
                }
                #[cfg(feature = "wayland-full")]
                if let Some(ti) = seat.text_input.as_mut() {
                    ti.on_window_closed(id);
                }
            }
            if let Some(win) = self.windows.remove(&id) {
                let surf_proto_id = {
                    let mut guard = win.lock().unwrap();
                    let pid = guard.wl_surface.id().protocol_id();
                    guard.destroy_wayland_objects();
                    pid
                };
                self.serial_tracker.lock().unwrap().on_surface_destroyed(surf_proto_id);
                removed.push(win);
            }
        }
        removed
    }

    /// Synchronizes dirty window cursor/IME changes onto live pointers and text-inputs, reusing
    /// caller-owned scratch `dirty_wins` across turns.
    pub(crate) fn sync_dirty_window_state_into(
        &mut self,
        qh: &QueueHandle<Self>,
        dirty_wins: &mut Vec<(WindowId, Arc<Mutex<WaylandWindowState>>)>,
    ) {
        dirty_wins.clear();
        for (&id, w) in &self.windows {
            let dirty = {
                let st = w.lock().unwrap();
                #[cfg(feature = "wayland-full")]
                let dirty = st.cursor_dirty || st.ime_config_dirty || st.ime_cursor_dirty;
                #[cfg(not(feature = "wayland-full"))]
                let dirty = st.cursor_dirty;
                dirty
            };
            if dirty {
                dirty_wins.push((id, Arc::clone(w)));
            }
        }
        for (wid, win) in dirty_wins.drain(..) {
            #[cfg(feature = "wayland-full")]
            let (
                cursor_dirty,
                cursor,
                visible,
                scale,
                ime_config_dirty,
                ime_reset_pending,
                ime_cursor_dirty,
                ime_allowed,
                ime_purpose,
                ime_private,
                ime_area,
            ) = {
                let mut st = win.lock().unwrap();
                let cd = std::mem::take(&mut st.cursor_dirty);
                let icd = std::mem::take(&mut st.ime_config_dirty);
                let irp = std::mem::take(&mut st.ime_reset_pending);
                let ird = std::mem::take(&mut st.ime_cursor_dirty);
                (
                    cd,
                    st.cursor.clone(),
                    st.cursor_visible,
                    st.scale_factor,
                    icd,
                    irp,
                    ird,
                    st.ime_allowed,
                    st.ime_purpose,
                    st.ime_private,
                    st.ime_cursor_area,
                )
            };
            #[cfg(not(feature = "wayland-full"))]
            let (cursor_dirty, cursor, visible, scale) = {
                let mut st = win.lock().unwrap();
                (
                    std::mem::take(&mut st.cursor_dirty),
                    st.cursor.clone(),
                    st.cursor_visible,
                    st.scale_factor,
                )
            };
            if cursor_dirty {
                for seat in self.seats.values_mut() {
                    if let Some(ptr) = seat.pointer.as_mut() {
                        if ptr.surface == Some(wid) {
                            if let Some(serial) = ptr.latest_enter_serial {
                                apply_pointer_cursor(
                                    &ptr.pointer,
                                    ptr.shape_device.as_ref(),
                                    ptr.cursor_surface.as_ref(),
                                    ptr.cursor_viewport.as_ref(),
                                    &mut ptr.cursor_buffer,
                                    self.shm.as_ref(),
                                    qh,
                                    serial,
                                    &cursor,
                                    visible,
                                    scale,
                                );
                            }
                        }
                    }
                    #[cfg(feature = "wayland-full")]
                    if let Some(ts) = seat.tablet_seat.as_mut() {
                        ts.sync_cursor_for_window(
                            wid,
                            &cursor,
                            visible,
                            self.cursor_shape_manager.as_ref(),
                            qh,
                        );
                    }
                }
            }
            #[cfg(feature = "wayland-full")]
            if ime_config_dirty {
                for seat in self.seats.values_mut() {
                    if let Some(ti) = seat.text_input.as_mut() {
                        if ti.focused_window() == Some(wid) {
                            for (target, ime) in ti.sync_for_window(
                                ime_allowed,
                                ime_reset_pending,
                                ime_purpose,
                                ime_private,
                                ime_area,
                            ) {
                                self.events_sink.push_window_event(WindowEvent::Ime(ime), target);
                            }
                        }
                    }
                }
            } else if ime_cursor_dirty {
                for seat in self.seats.values_mut() {
                    if let Some(ti) = seat.text_input.as_mut() {
                        if ti.focused_window() == Some(wid) {
                            ti.update_cursor_rectangle(ime_area);
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn update_window_scale(&mut self, window_id: WindowId, new_scale: f64) {
        if !new_scale.is_finite() || new_scale <= 0.0 {
            return;
        }
        let Some(win) = self.windows.get(&window_id) else {
            return;
        };
        let size = {
            let mut st = win.lock().unwrap();
            if (st.scale_factor - new_scale).abs() < 1e-6 {
                return;
            }
            st.scale_factor = new_scale;
            st.cursor_dirty = true;
            st.apply_viewport();
            st.size
        };
        let phys = logical_to_physical_rounded(size, new_scale);
        self.events_sink.push_scale_factor_changed(window_id, new_scale, phys);
    }

    /// Recomputes fallback integer scales from currently entered live outputs for windows that
    /// have neither a `wp_fractional_scale_v1` scale nor a `wl_surface.preferred_buffer_scale`.
    pub(crate) fn resync_entered_output_scales(&mut self) {
        if self.windows.is_empty() {
            return;
        }
        let output_scales: Vec<(WlOutput, i32)> = {
            let monitors = self.monitors.lock().unwrap();
            monitors.iter().map(|m| (m.wl_output.clone(), m.committed_scale_factor)).collect()
        };
        let updates: Vec<(WindowId, f64)> = self
            .windows
            .iter()
            .filter_map(|(&wid, win)| {
                let st = win.lock().unwrap();
                if st.has_fractional_scale
                    || st.preferred_buffer_scale.is_some()
                    || st.entered_outputs.is_empty()
                {
                    return None;
                }
                let scale = max_entered_output_scale(st.entered_outputs.iter().filter_map(|o| {
                    output_scales.iter().find_map(|(mo, s)| (mo == o).then_some(*s))
                }))?;
                Some((wid, scale))
            })
            .collect();
        for (wid, scale) in updates {
            self.update_window_scale(wid, scale);
        }
    }

    /// Removes a destroyed `wl_output` from every window's `entered_outputs` list and resyncs
    /// fallback output scales when any window referenced it.
    pub(crate) fn prune_removed_output(&mut self, removed: &WlOutput) {
        let mut any_pruned = false;
        for win in self.windows.values() {
            let mut st = win.lock().unwrap();
            let before = st.entered_outputs.len();
            st.entered_outputs.retain(|o| o != removed);
            if st.entered_outputs.len() != before {
                any_pruned = true;
            }
        }
        if any_pruned {
            self.resync_entered_output_scales();
        }
    }
}

impl Dispatch<WlRegistry, ()> for WaylandState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global { name, interface, version } => match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_subcompositor" => {
                    state.subcompositor_name = Some(name);
                    state.has_subcompositor.store(true, Ordering::Release);
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "xdg_wm_base" => {
                    state.xdg_wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "zxdg_decoration_manager_v1" => {
                    state.decoration_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wp_fractional_scale_manager_v1" => {
                    state.fractional_scale_manager =
                        Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wp_viewporter" => {
                    let vp: WpViewporter = registry.bind(name, version.min(1), qh, ());
                    for seat in state.seats.values_mut() {
                        if let Some(ptr) = seat.pointer.as_mut() {
                            if ptr.cursor_viewport.is_none() {
                                if let Some(surf) = ptr.cursor_surface.as_ref() {
                                    ptr.cursor_viewport = Some(vp.get_viewport(surf, qh, ()));
                                }
                            }
                        }
                    }
                    state.viewporter = Some(vp);
                }
                "wp_cursor_shape_manager_v1" => {
                    state.cursor_shape_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                #[cfg(feature = "wayland-full")]
                "zwp_pointer_constraints_v1" => {
                    state.pointer_constraints = Some(registry.bind(name, version.min(1), qh, ()));
                }
                #[cfg(feature = "wayland-full")]
                "wp_pointer_warp_v1" => {
                    state.pointer_warp = Some(registry.bind(name, version.min(1), qh, ()));
                }
                #[cfg(feature = "wayland-full")]
                "zwp_relative_pointer_manager_v1" => {
                    state.relative_pointer_manager =
                        Some(registry.bind(name, version.min(1), qh, ()));
                }
                #[cfg(feature = "wayland-full")]
                "zwp_pointer_gestures_v1" => {
                    state.pointer_gestures = Some(registry.bind(name, version.min(3), qh, ()));
                }
                #[cfg(feature = "wayland-full")]
                "zwp_tablet_manager_v2" => {
                    let mgr: ZwpTabletManagerV2 = registry.bind(name, version.min(1), qh, ());
                    if state.seats_activated {
                        for seat in state.seats.values_mut() {
                            seat.ensure_tablet_seat(Some(&mgr), qh);
                        }
                    }
                    if let Some((_, old)) = state.tablet_manager.replace((name, mgr)) {
                        old.destroy();
                    }
                }
                #[cfg(feature = "wayland-full")]
                "zwp_text_input_manager_v3" => {
                    let mgr: ZwpTextInputManagerV3 = registry.bind(name, version.min(1), qh, ());
                    if state.seats_activated {
                        for seat in state.seats.values_mut() {
                            seat.ensure_text_input(Some(&mgr), qh);
                        }
                    }
                    state.text_input_manager = Some(mgr);
                }
                "xdg_activation_v1" => {
                    state.xdg_activation = Some(registry.bind(name, version.min(1), qh, ()));
                }
                #[cfg(feature = "wayland-full")]
                "xdg_toplevel_icon_manager_v1" => {
                    state.toplevel_icon_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                #[cfg(feature = "wayland-full")]
                "wp_color_manager_v1" => {
                    let mgr = registry.bind(name, version.min(1), qh, ());
                    state.color.lock().unwrap_or_else(std::sync::PoisonError::into_inner).bind(name, mgr);
                }
                "zxdg_output_manager_v1" => {
                    let mgr: ZxdgOutputManagerV1 = registry.bind(name, version.min(3), qh, ());
                    {
                        let mut monitors = state.monitors.lock().unwrap();
                        for info in monitors.iter_mut() {
                            if info.xdg_output.is_none() {
                                info.xdg_output = Some(mgr.get_xdg_output(
                                    &info.wl_output,
                                    qh,
                                    OutputData { global_name: info.global_name },
                                ));
                                info.snapshot.set_has_xdg_output(true);
                            }
                        }
                    }
                    state.xdg_output_manager = Some((name, mgr));
                }
                "wl_output" => {
                    let output: WlOutput =
                        registry.bind(name, version.min(4), qh, OutputData { global_name: name });
                    let xdg_output = state.xdg_output_manager.as_ref().map(|(_, mgr)| {
                        mgr.get_xdg_output(&output, qh, OutputData { global_name: name })
                    });
                    let mut monitors = state.monitors.lock().unwrap();
                    upsert_monitor(&mut monitors, OutputInfo::new(name, output, xdg_output), same_output);
                }
                "wl_seat" => {
                    let seat: WlSeat =
                        registry.bind(name, version.min(9), qh, SeatData);
                    let seat_id = seat.id();
                    #[cfg(feature = "wayland-full")]
                    let mut seat_state = SeatState::new(name, seat);
                    #[cfg(not(feature = "wayland-full"))]
                    let seat_state = SeatState::new(name, seat);
                    #[cfg(feature = "wayland-full")]
                    if state.seats_activated {
                        seat_state.ensure_tablet_seat(
                            state.tablet_manager.as_ref().map(|(_, m)| m),
                            qh,
                        );
                        seat_state.ensure_text_input(state.text_input_manager.as_ref(), qh);
                    }
                    state.serial_tracker.lock().unwrap().on_seat_added(name);
                    state.seats.insert(seat_id, seat_state);
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                if state.subcompositor_name == Some(name) {
                    state.subcompositor_name = None;
                    state.has_subcompositor.store(false, Ordering::Release);
                }
                #[cfg(feature = "wayland-full")]
                if state.tablet_manager.as_ref().is_some_and(|(mname, _)| *mname == name)
                    && let Some((_, mgr)) = state.tablet_manager.take()
                {
                    mgr.destroy();
                }
                #[cfg(feature = "wayland-full")]
                state.color.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove_if_matching(name);
                if state.xdg_output_manager.as_ref().is_some_and(|(mname, _)| *mname == name) {
                    if let Some((_, mgr)) = state.xdg_output_manager.take() {
                        mgr.destroy();
                    }
                    let mut bumped = false;
                    {
                        let mut monitors = state.monitors.lock().unwrap();
                        for info in monitors.iter_mut() {
                            if let Some(xdg) = info.xdg_output.take() {
                                xdg.destroy();
                            }
                            bumped |= info.snapshot.set_has_xdg_output(false);
                        }
                    }
                    if bumped {
                        state.outputs_generation.fetch_add(1, Ordering::Release);
                        state.dispatched_events = true;
                    }
                }
                // Remove destroyed output and wake `AboutToWait` even without `wl_surface.leave`.
                let removed_output = {
                    let mut monitors = state.monitors.lock().unwrap();
                    let removed = monitors.iter().find(|m| m.global_name == name).cloned();
                    if let Some(rem) = removed {
                        if remove_monitor(&mut monitors, &rem, same_output) {
                            state.outputs_generation.fetch_add(1, Ordering::Release);
                            state.dispatched_events = true;
                        }
                        Some(rem)
                    } else {
                        None
                    }
                };
                if let Some(rem) = removed_output {
                    state.prune_removed_output(&rem.wl_output);
                    if let Some(xdg) = rem.xdg_output {
                        xdg.destroy();
                    }
                    if rem.wl_output.version() >= 3 {
                        rem.wl_output.release();
                    }
                }
                // Remove destroyed seat via the shared capability teardown helpers and flush IME.
                let dead_seat_id = state
                    .seats
                    .iter()
                    .find_map(|(id, s)| (s.global_name == name).then(|| id.clone()));
                if let Some(seat_id) = dead_seat_id {
                    state.serial_tracker.lock().unwrap().on_seat_removed(name);
                    if let Some(mut seat) = state.seats.remove(&seat_id) {
                        #[cfg(feature = "wayland-full")]
                        if let Some(mut ti) = seat.text_input.take() {
                            for (wid, ime) in ti.on_seat_removed() {
                                if state.windows.contains_key(&wid) {
                                    state.events_sink.push_window_event(WindowEvent::Ime(ime), wid);
                                }
                            }
                            ti.proxy.destroy();
                        }
                        #[cfg(feature = "wayland-full")]
                        teardown_seat_tablet(&mut seat, &state.windows, &mut state.events_sink);
                        teardown_seat_pointer(&mut seat, &state.windows, &mut state.events_sink);
                        teardown_seat_touch(&mut seat, &state.windows, &mut state.events_sink);
                        teardown_seat_keyboard(
                            &mut seat,
                            &seat_id,
                            &mut state.timer_queue,
                            &mut state.repeat_timer_seats,
                            &state.windows,
                            &mut state.events_sink,
                        );
                        if seat.seat.version() >= 5 {
                            seat.seat.release();
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn take_ready_redraws_is_zero_alloc_when_idle_and_tracks_multiple_flags() {
        let mut state = WaylandState::new();
        let w1 = WindowId(1);
        let w2 = WindowId(2);
        let f1 = Arc::new(AtomicBool::new(false));
        let f2 = Arc::new(AtomicBool::new(false));
        state.redraw_flags.insert(w1, Arc::clone(&f1));
        state.redraw_flags.insert(w2, Arc::clone(&f2));
        assert_eq!(state.redraw_flags.len(), 2);
        assert!(state.redraw_flags.contains_key(&w1));
        assert!(state.redraw_flags.contains_key(&w2));

        let idle = state.take_ready_redraws();
        assert!(idle.is_empty());
        assert_eq!(idle.capacity(), 0);
        assert!(!state.has_pending_redraws());

        // A set flag whose window is absent (or not ready) must stay unswapped and not allocate.
        f1.store(true, Ordering::Release);
        let unready = state.take_ready_redraws();
        assert!(unready.is_empty());
        assert_eq!(unready.capacity(), 0);
        assert!(f1.load(Ordering::Acquire));

        let mut scratch = vec![WindowId(99); 4];
        let (cap, ptr) = (scratch.capacity(), scratch.as_ptr());
        state.take_ready_redraws_into(&mut scratch);
        assert!(scratch.is_empty());
        assert_eq!((scratch.capacity(), scratch.as_ptr()), (cap, ptr));

        state.closed_flags.insert(w1, Arc::new(AtomicBool::new(false)));
        assert!(state.closed_flags.remove(&w1).is_some());

        assert!(state.redraw_flags.remove(&w1).is_some());
        assert!(!state.redraw_flags.contains_key(&w1));
        assert!(state.redraw_flags.contains_key(&w2));
        assert_eq!(state.redraw_flags.len(), 1);
    }
}
