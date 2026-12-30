//! Wayland registry state, protocol dispatchers, and queue drain helpers for `SharedGlobals`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use rune_core::fx::{FxHashMap, FxHashSet};
use rune_wayland::globals::{GlobalList, GlobalListContents};
use rune_wayland::protocol::wl_compositor::WlCompositor;
use rune_wayland::protocol::wl_data_device_manager::WlDataDeviceManager;
use rune_wayland::protocol::wl_output::{self, WlOutput};
use rune_wayland::protocol::wl_region::WlRegion;
use rune_wayland::protocol::wl_registry::{self, WlRegistry};
use rune_wayland::protocol::wl_seat::WlSeat;
use rune_wayland::protocol::wl_shm::WlShm;
use rune_wayland::protocol::wl_subcompositor::WlSubcompositor;
use rune_wayland::protocol::wl_subsurface::WlSubsurface;
use rune_wayland::protocol::wl_surface::WlSurface;
use rune_wayland::{Connection, Dispatch, DispatchError, EventQueue, Proxy, QueueHandle, WEnum};
use rune_wayland::ext::background_effect::v1::client::ext_background_effect_manager_v1::{
    self, ExtBackgroundEffectManagerV1,
};
use rune_wayland::ext::background_effect::v1::client::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1;
use rune_wayland::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1;
use rune_wayland::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
use rune_wayland::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use rune_wayland::wp::idle_inhibit::zv1::client::zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1;
use rune_wayland::wp::idle_inhibit::zv1::client::zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1;
use rune_wayland::wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1;
use rune_wayland::wp::pointer_gestures::zv1::client::zwp_pointer_gestures_v1::ZwpPointerGesturesV1;
use rune_wayland::wp::single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1;
use rune_wayland::wp::tablet::zv2::client::zwp_tablet_manager_v2::ZwpTabletManagerV2;
use rune_wayland::wp::text_input::zv3::client::zwp_text_input_manager_v3::ZwpTextInputManagerV3;
use rune_wayland::wp::viewporter::client::wp_viewporter::WpViewporter;
use rune_wayland::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use rune_wayland::plasma::appmenu::client::org_kde_kwin_appmenu::OrgKdeKwinAppmenu;
use rune_wayland::plasma::appmenu::client::org_kde_kwin_appmenu_manager::OrgKdeKwinAppmenuManager;
#[cfg(feature = "kde-blur")]
use rune_wayland::plasma::blur::client::org_kde_kwin_blur::OrgKdeKwinBlur;
#[cfg(feature = "kde-blur")]
use rune_wayland::plasma::blur::client::org_kde_kwin_blur_manager::OrgKdeKwinBlurManager;
use rune_wayland::wlr::layer_shell::v1::client::zwlr_layer_shell_v1::ZwlrLayerShellV1;

use super::super::seat::{SeatGlobal, SeatRegistryEvent, SeatRouterState};
use crate::platform::wayland::backdrop::policy::ext_capabilities_has_blur;

const MAX_RELEASED_OUTPUTS: usize = 16;

/// Bounded `(wl_output protocol_id, global_name)` history for outputs released on `GlobalRemove`
/// while a peer surface's queue still holds `wl_surface.enter` / `wl_surface.leave`.
#[derive(Default)]
#[doc(hidden)] pub struct ReleasedOutputs(Mutex<VecDeque<(u32, u32)>>);

impl ReleasedOutputs {
    #[doc(hidden)] pub fn note(&self, proto_id: u32, name: u32) {
        let mut ring = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        ring.retain(|&(id, _)| id != proto_id);
        if ring.len() >= MAX_RELEASED_OUTPUTS {
            ring.pop_front();
        }
        ring.push_back((proto_id, name));
    }

    #[doc(hidden)] pub fn lookup(&self, proto_id: u32) -> Option<u32> {
        let ring = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        ring.iter().rev().find_map(|&(id, name)| (id == proto_id).then_some(name))
    }
}

/// Backing protocol used to allocate the outside-press catcher's 1x1 transparent pixel.
#[doc(hidden)] pub enum OutsidePixelSource {
    SinglePixel(WpSinglePixelBufferManagerV1),
    Shm(WlShm),
}

#[doc(hidden)] pub fn release_shm(conn: &Connection, shm: WlShm) {
    if shm.version() >= 2 {
        shm.release();
    } else {
        conn.backend().destroy_object(&shm.id()).ok();
    }
}

#[doc(hidden)] pub fn release_pointer_gestures(conn: &Connection, pg: ZwpPointerGesturesV1) {
    if pg.version() >= 2 {
        pg.release();
    } else {
        conn.backend().destroy_object(&pg.id()).ok();
    }
}

#[doc(hidden)] pub fn release_kde_appmenu_manager(conn: &Connection, mgr: OrgKdeKwinAppmenuManager) {
    if mgr.version() >= 2 {
        mgr.release();
    } else {
        conn.backend().destroy_object(&mgr.id()).ok();
    }
}

/// User data tag on `WlOutput` proxies bound by `SharedGlobals` so any `LayerSurface` can
/// identify an output's registry global name from `wl_surface.enter` / `wl_surface.leave`
/// without locking `SharedGlobals` or colliding with winit's own `WlOutput` proxies.
#[doc(hidden)] pub struct OutputGlobal(#[doc(hidden)] pub u32);

#[derive(Default)]
#[doc(hidden)] pub struct GlobalsState {
    #[doc(hidden)] pub outputs: FxHashMap<u32, WlOutput>,
    /// Current `wl_output.mode` refresh rate in millihertz per bound `wl_output` global name.
    #[doc(hidden)] pub output_refresh_mhz: FxHashMap<u32, u32>,
    #[doc(hidden)] pub released_outputs: Arc<ReleasedOutputs>,
    /// Set once a surface created with no explicit output asks to follow `wl_surface.enter` /
    /// `wl_surface.leave`, so hot-plugged `wl_output` globals are bound automatically.
    #[doc(hidden)] pub bind_all_outputs: bool,
    /// Queue handle for binding shared `wl_seat` globals onto `SeatRouter`'s queue.
    #[doc(hidden)] pub seat_qh: Option<QueueHandle<SeatRouterState>>,
    /// Set once any surface or guard demands a `wl_seat`, so hot-plugged seats bind automatically.
    #[doc(hidden)] pub bind_all_seats: bool,
    /// Registry global names of currently bound `wl_seat` proxies owned by `SeatRouter`.
    #[doc(hidden)] pub bound_seat_names: FxHashSet<u32>,
    /// FIFO `wl_seat` / seat-manager registry events drained into `SeatRouter` by `SharedGlobals`.
    #[doc(hidden)] pub pending_seat_events: Vec<SeatRegistryEvent>,
    #[doc(hidden)] pub shell: Option<(u32, ZwlrLayerShellV1)>,
    #[doc(hidden)] pub subcompositor: Option<(u32, WlSubcompositor)>,
    #[doc(hidden)] pub cursor_shapes: Option<(u32, WpCursorShapeManagerV1)>,
    #[doc(hidden)] pub pointer_gestures: Option<(u32, ZwpPointerGesturesV1)>,
    #[doc(hidden)] pub tablet_manager: Option<(u32, ZwpTabletManagerV2)>,
    #[doc(hidden)] pub fractional_scale_manager: Option<(u32, WpFractionalScaleManagerV1)>,
    #[doc(hidden)] pub viewporter: Option<(u32, WpViewporter)>,
    #[doc(hidden)] pub single_pixel_buffer_manager: Option<(u32, WpSinglePixelBufferManagerV1)>,
    #[doc(hidden)] pub shm: Option<(u32, WlShm)>,
    #[doc(hidden)] pub data_device_manager: Option<(u32, WlDataDeviceManager)>,
    #[doc(hidden)] pub idle_inhibit_manager: Option<(u32, ZwpIdleInhibitManagerV1)>,
    #[doc(hidden)] pub shortcuts_inhibit_manager: Option<(u32, ZwpKeyboardShortcutsInhibitManagerV1)>,
    #[doc(hidden)] pub text_input_manager: Option<(u32, ZwpTextInputManagerV3)>,
    #[doc(hidden)] pub activation: Option<(u32, XdgActivationV1)>,
    #[doc(hidden)] pub session_lock_manager: Option<(u32, ExtSessionLockManagerV1)>,
    #[doc(hidden)] pub session_lock: Arc<crate::platform::session_lock::SharedSessionLock>,
    #[doc(hidden)] pub blur_initialized: bool,
    #[doc(hidden)] pub ext_blur: Option<(u32, ExtBackgroundEffectManagerV1)>,
    #[doc(hidden)] pub ext_blur_capable: bool,
    #[cfg(feature = "kde-blur")]
    #[doc(hidden)] pub kde_blur: Option<(u32, OrgKdeKwinBlurManager)>,
    #[doc(hidden)] pub kde_appmenu: Option<(u32, OrgKdeKwinAppmenuManager)>,
    #[doc(hidden)] pub blur_capability_gen: u64,
}

/// The value `slot` holds when it was bound from the registry global `name`, taken out so the
/// caller can destroy it. A removal for another global leaves the binding alone.
fn take_bound<T>(slot: &mut Option<(u32, T)>, name: u32) -> Option<T> {
    if slot.as_ref().is_some_and(|(bound, _)| *bound == name) {
        slot.take().map(|(_, value)| value)
    } else {
        None
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for GlobalsState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global { name, interface, version }
                if interface == "wl_output" && state.bind_all_outputs =>
            {
                state.outputs.entry(name).or_insert_with(|| {
                    registry.bind::<WlOutput, _, _>(name, version.min(4), qh, OutputGlobal(name))
                });
            }
            wl_registry::Event::Global { name, interface, version }
                if interface == "wl_seat"
                    && version >= 1
                    && state.bind_all_seats
                    && !state.bound_seat_names.contains(&name) =>
            {
                if let Some(seat_qh) = &state.seat_qh {
                    let seat = registry.bind::<WlSeat, _, _>(
                        name,
                        version.min(8),
                        seat_qh,
                        SeatGlobal(name),
                    );
                    state.bound_seat_names.insert(name);
                    state.pending_seat_events.push(SeatRegistryEvent::Bound { name, seat });
                }
            }
            wl_registry::Event::GlobalRemove { name } => {
                state.output_refresh_mhz.remove(&name);
                state.session_lock.note_output_removed(name);
                if state.bound_seat_names.remove(&name) {
                    state.pending_seat_events.push(SeatRegistryEvent::Removed { name });
                }
                if let Some(output) = state.outputs.remove(&name) {
                    state.released_outputs.note(output.id().protocol_id(), name);
                    release_output(conn, output);
                }
                if let Some(shell) = take_bound(&mut state.shell, name) {
                    destroy_shell(conn, shell);
                }
                if let Some(sub) = take_bound(&mut state.subcompositor, name) {
                    sub.destroy();
                }
                if let Some(shapes) = take_bound(&mut state.cursor_shapes, name) {
                    shapes.destroy();
                    state.pending_seat_events.push(SeatRegistryEvent::ClearCursorShapes);
                }
                if let Some(pg) = take_bound(&mut state.pointer_gestures, name) {
                    release_pointer_gestures(conn, pg);
                    state.pending_seat_events.push(SeatRegistryEvent::ClearPointerGestures);
                }
                if let Some(tm) = take_bound(&mut state.tablet_manager, name) {
                    tm.destroy();
                    state.pending_seat_events.push(SeatRegistryEvent::ClearTabletManager);
                }
                if let Some(mgr) = take_bound(&mut state.fractional_scale_manager, name) {
                    mgr.destroy();
                }
                if let Some(vp) = take_bound(&mut state.viewporter, name) {
                    vp.destroy();
                }
                if let Some(mgr) = take_bound(&mut state.single_pixel_buffer_manager, name) {
                    mgr.destroy();
                }
                if let Some(shm) = take_bound(&mut state.shm, name) {
                    release_shm(conn, shm);
                }
                if let Some(mgr) = take_bound(&mut state.data_device_manager, name) {
                    conn.backend().destroy_object(&mgr.id()).ok();
                }
                if let Some(mgr) = take_bound(&mut state.idle_inhibit_manager, name) {
                    mgr.destroy();
                }
                if let Some(mgr) = take_bound(&mut state.shortcuts_inhibit_manager, name) {
                    mgr.destroy();
                }
                if let Some(tim) = take_bound(&mut state.text_input_manager, name) {
                    tim.destroy();
                    state.pending_seat_events.push(SeatRegistryEvent::ClearTextInputManager);
                }
                if let Some(act) = take_bound(&mut state.activation, name) {
                    act.destroy();
                }
                if let Some(mgr) = take_bound(&mut state.session_lock_manager, name) {
                    mgr.destroy();
                }
                if let Some(ext) = take_bound(&mut state.ext_blur, name) {
                    ext.destroy();
                    if state.ext_blur_capable {
                        state.ext_blur_capable = false;
                        state.blur_capability_gen = state.blur_capability_gen.wrapping_add(1);
                    }
                }
                #[cfg(feature = "kde-blur")]
                if let Some(kde) = take_bound(&mut state.kde_blur, name) {
                    conn.backend().destroy_object(&kde.id()).ok();
                    state.blur_capability_gen = state.blur_capability_gen.wrapping_add(1);
                }
                if let Some(mgr) = take_bound(&mut state.kde_appmenu, name) {
                    release_kde_appmenu_manager(conn, mgr);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlCompositor, ()> for GlobalsState {
    fn event(_: &mut Self, _: &WlCompositor, _: <WlCompositor as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlRegion, ()> for GlobalsState {
    fn event(_: &mut Self, _: &WlRegion, _: <WlRegion as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlSurface, ()> for GlobalsState {
    fn event(_: &mut Self, _: &WlSurface, _: <WlSurface as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlSubcompositor, ()> for GlobalsState {
    fn event(_: &mut Self, _: &WlSubcompositor, _: <WlSubcompositor as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlSubsurface, ()> for GlobalsState {
    fn event(_: &mut Self, _: &WlSubsurface, _: <WlSubsurface as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwlrLayerShellV1, ()> for GlobalsState {
    fn event(_: &mut Self, _: &ZwlrLayerShellV1, _: <ZwlrLayerShellV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WpCursorShapeManagerV1, ()> for GlobalsState {
    fn event(_: &mut Self, _: &WpCursorShapeManagerV1, _: <WpCursorShapeManagerV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwpPointerGesturesV1, ()> for GlobalsState {
    fn event(_: &mut Self, _: &ZwpPointerGesturesV1, _: <ZwpPointerGesturesV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwpTabletManagerV2, ()> for GlobalsState {
    fn event(_: &mut Self, _: &ZwpTabletManagerV2, _: <ZwpTabletManagerV2 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WpFractionalScaleManagerV1, ()> for GlobalsState {
    fn event(_: &mut Self, _: &WpFractionalScaleManagerV1, _: <WpFractionalScaleManagerV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WpViewporter, ()> for GlobalsState {
    fn event(_: &mut Self, _: &WpViewporter, _: <WpViewporter as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WpSinglePixelBufferManagerV1, ()> for GlobalsState {
    fn event(_: &mut Self, _: &WpSinglePixelBufferManagerV1, _: <WpSinglePixelBufferManagerV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlShm, ()> for GlobalsState {
    fn event(_: &mut Self, _: &WlShm, _: <WlShm as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlDataDeviceManager, ()> for GlobalsState {
    fn event(_: &mut Self, _: &WlDataDeviceManager, _: <WlDataDeviceManager as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwpIdleInhibitManagerV1, ()> for GlobalsState {
    fn event(_: &mut Self, _: &ZwpIdleInhibitManagerV1, _: <ZwpIdleInhibitManagerV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwpIdleInhibitorV1, ()> for GlobalsState {
    fn event(_: &mut Self, _: &ZwpIdleInhibitorV1, _: <ZwpIdleInhibitorV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwpKeyboardShortcutsInhibitManagerV1, ()> for GlobalsState {
    fn event(_: &mut Self, _: &ZwpKeyboardShortcutsInhibitManagerV1, _: <ZwpKeyboardShortcutsInhibitManagerV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwpTextInputManagerV3, ()> for GlobalsState {
    fn event(_: &mut Self, _: &ZwpTextInputManagerV3, _: <ZwpTextInputManagerV3 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<XdgActivationV1, ()> for GlobalsState {
    fn event(_: &mut Self, _: &XdgActivationV1, _: <XdgActivationV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ExtSessionLockManagerV1, ()> for GlobalsState {
    fn event(_: &mut Self, _: &ExtSessionLockManagerV1, _: <ExtSessionLockManagerV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ExtBackgroundEffectManagerV1, ()> for GlobalsState {
    fn event(
        state: &mut Self,
        _: &ExtBackgroundEffectManagerV1,
        event: ext_background_effect_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_background_effect_manager_v1::Event::Capabilities { flags } = event {
            let raw_bits = match flags {
                WEnum::Value(caps) => caps.bits(),
                WEnum::Unknown(raw) => raw,
            };
            let next = ext_capabilities_has_blur(raw_bits);
            if state.ext_blur_capable != next {
                state.ext_blur_capable = next;
                state.blur_capability_gen = state.blur_capability_gen.wrapping_add(1);
            }
        }
    }
}

impl Dispatch<ExtBackgroundEffectSurfaceV1, ()> for GlobalsState {
    fn event(_: &mut Self, _: &ExtBackgroundEffectSurfaceV1, _: <ExtBackgroundEffectSurfaceV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

#[cfg(feature = "kde-blur")]
impl Dispatch<OrgKdeKwinBlurManager, ()> for GlobalsState {
    fn event(_: &mut Self, _: &OrgKdeKwinBlurManager, _: <OrgKdeKwinBlurManager as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

#[cfg(feature = "kde-blur")]
impl Dispatch<OrgKdeKwinBlur, ()> for GlobalsState {
    fn event(_: &mut Self, _: &OrgKdeKwinBlur, _: <OrgKdeKwinBlur as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<OrgKdeKwinAppmenuManager, ()> for GlobalsState {
    fn event(_: &mut Self, _: &OrgKdeKwinAppmenuManager, _: <OrgKdeKwinAppmenuManager as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<OrgKdeKwinAppmenu, ()> for GlobalsState {
    fn event(_: &mut Self, _: &OrgKdeKwinAppmenu, _: <OrgKdeKwinAppmenu as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlOutput, OutputGlobal> for GlobalsState {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        &OutputGlobal(name): &OutputGlobal,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Mode { flags, refresh, .. } = event {
            let is_current = match flags {
                WEnum::Value(bits) => bits.contains(wl_output::Mode::Current),
                WEnum::Unknown(raw) => (raw & wl_output::Mode::Current.bits()) != 0,
            };
            if is_current && refresh > 0 {
                state.output_refresh_mhz.insert(name, refresh as u32);
            }
        }
    }
}

#[doc(hidden)] pub fn release_output(conn: &Connection, output: WlOutput) {
    if output.version() >= 3 {
        output.release();
    } else {
        conn.backend().destroy_object(&output.id()).ok();
    }
}

#[doc(hidden)] pub fn destroy_shell(conn: &Connection, shell: ZwlrLayerShellV1) {
    if shell.version() >= 3 {
        shell.destroy();
    } else {
        conn.backend().destroy_object(&shell.id()).ok();
    }
}

#[doc(hidden)] pub struct DrainResult {
    #[doc(hidden)] pub any: bool,
    #[doc(hidden)] pub moved: usize,
    #[doc(hidden)] pub fatal: bool,
}

#[doc(hidden)] pub fn drain_queue(queue: &mut EventQueue<GlobalsState>, state: &mut GlobalsState) -> DrainResult {
    let mut any = false;
    let mut total_moved = 0usize;
    loop {
        let (moved, res) = queue.dispatch_pending_with_moved(state);
        total_moved += moved;
        match res {
            Ok(n) => return DrainResult { any: any || n > 0, moved: total_moved, fatal: false },
            Err(DispatchError::BadMessage { .. }) => any = true,
            Err(_) => return DrainResult { any, moved: total_moved, fatal: true },
        }
    }
}

#[doc(hidden)] pub struct GlobalsInner {
    #[doc(hidden)] pub globals: Option<GlobalList>,
    #[doc(hidden)] pub queue: EventQueue<GlobalsState>,
    #[doc(hidden)] pub state: GlobalsState,
}

#[cfg(test)]
mod tests {
    use super::take_bound;

    #[test]
    fn take_bound_removes_only_the_named_global() {
        let mut slot = Some((7u32, "manager"));
        assert_eq!(take_bound(&mut slot, 8), None);
        assert_eq!(slot, Some((7u32, "manager")), "an unrelated removal must keep the binding");
        assert_eq!(take_bound(&mut slot, 7), Some("manager"));
        assert_eq!(slot, None, "the binding is taken out for the caller to destroy");
    }

    #[test]
    fn take_bound_of_an_empty_slot_is_none() {
        let mut slot: Option<(u32, u8)> = None;
        assert_eq!(take_bound(&mut slot, 3), None);
    }
}
