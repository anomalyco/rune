//! Per-display shared Wayland globals for layer-shell overlays and behind-window blur.
//!
//! `wl_compositor` has no destructor request in Wayland, and `wl_registry` can only be destroyed on
//! the compositor when `wl_fixes` is advertised (which compositors such as niri do not). Binding a
//! fresh `wl_registry` and `wl_compositor` on every overlay show therefore leaks both objects on
//! the compositor for the life of the process.
//!
//! `SharedGlobals` creates one foreign `Connection`, one `wl_registry`, and one bound proxy per
//! singleton global (`wl_compositor`, `zwlr_layer_shell_v1`, `wp_cursor_shape_manager_v1`,
//! `zwp_idle_inhibit_manager_v1`, `zwp_text_input_manager_v3`, `xdg_activation_v1`,
//! `ext_background_effect_manager_v1` or `org_kde_kwin_blur_manager`) and per requested
//! `wl_output` for each `wl_display`, sharing them across all `LayerSurface`, `SurfaceBlur`,
//! `PendingActivationToken`, and overlay holders on that display and tearing them down cleanly
//! once the last holder drops.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use wayland_backend::client::{Backend, WaylandError};
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_region::WlRegion;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::protocol::wl_shm::WlShm;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, DispatchError, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::ext::background_effect::v1::client::ext_background_effect_manager_v1::{
    self, ExtBackgroundEffectManagerV1,
};
use wayland_protocols::ext::background_effect::v1::client::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1;
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1;
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use wayland_protocols::wp::idle_inhibit::zv1::client::zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1;
use wayland_protocols::wp::idle_inhibit::zv1::client::zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1;
use wayland_protocols::wp::pointer_gestures::zv1::client::zwp_pointer_gestures_v1::ZwpPointerGesturesV1;
use wayland_protocols::wp::single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1;
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_manager_v3::ZwpTextInputManagerV3;
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use wayland_protocols_plasma::blur::client::org_kde_kwin_blur::OrgKdeKwinBlur;
use wayland_protocols_plasma::blur::client::org_kde_kwin_blur_manager::OrgKdeKwinBlurManager;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::ZwlrLayerShellV1;
use winit::raw_window_handle::WaylandDisplayHandle;

use super::super::layer_shell_machine::connection;
use super::super::layer_shell_machine::globals_pool::{DisplayPool, DrainTracker};
use super::dead::{classify_turn_error, format_wayland_error};
use super::State;
use crate::platform::wayland::backdrop::policy::{
    CompositorProtocol, choose_protocol, ext_capabilities_has_blur,
};
use crate::platform::wayland::drop::watch::destroy_globals;

static POOL: OnceLock<DisplayPool<SharedGlobals>> = OnceLock::new();

fn pool() -> &'static DisplayPool<SharedGlobals> {
    POOL.get_or_init(DisplayPool::new)
}

const MAX_RELEASED_OUTPUTS: usize = 16;

/// Bounded `(wl_output protocol_id, global_name)` history for outputs released on `GlobalRemove`
/// while a peer surface's queue still holds `wl_surface.enter` / `wl_surface.leave`.
#[derive(Default)]
pub(super) struct ReleasedOutputs(Mutex<VecDeque<(u32, u32)>>);

impl ReleasedOutputs {
    fn note(&self, proto_id: u32, name: u32) {
        let mut ring = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        ring.retain(|&(id, _)| id != proto_id);
        if ring.len() >= MAX_RELEASED_OUTPUTS {
            ring.pop_front();
        }
        ring.push_back((proto_id, name));
    }

    pub(super) fn lookup(&self, proto_id: u32) -> Option<u32> {
        let ring = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        ring.iter().rev().find_map(|&(id, name)| (id == proto_id).then_some(name))
    }
}

/// Backing protocol used to allocate the outside-press catcher's 1x1 transparent pixel.
pub(super) enum OutsidePixelSource {
    SinglePixel(WpSinglePixelBufferManagerV1),
    Shm(WlShm),
}

fn release_shm(conn: &Connection, shm: WlShm) {
    if shm.version() >= 2 {
        shm.release();
    } else {
        conn.backend().destroy_object(&shm.id()).ok();
    }
}

fn release_pointer_gestures(conn: &Connection, pg: ZwpPointerGesturesV1) {
    if pg.version() >= 2 {
        pg.release();
    } else {
        conn.backend().destroy_object(&pg.id()).ok();
    }
}

/// User data tag on `WlOutput` proxies bound by `SharedGlobals` so any `LayerSurface` can
/// identify an output's registry global name from `wl_surface.enter` / `wl_surface.leave`
/// without locking `SharedGlobals` or colliding with winit's own `WlOutput` proxies.
pub(super) struct OutputGlobal(pub(super) u32);

#[derive(Default)]
struct GlobalsState {
    outputs: HashMap<u32, WlOutput>,
    /// Current `wl_output.mode` refresh rate in millihertz per bound `wl_output` global name.
    output_refresh_mhz: HashMap<u32, u32>,
    released_outputs: Arc<ReleasedOutputs>,
    /// Set once a surface created with no explicit output asks to follow `wl_surface.enter` /
    /// `wl_surface.leave`, so hot-plugged `wl_output` globals are bound automatically.
    bind_all_outputs: bool,
    shell: Option<(u32, ZwlrLayerShellV1)>,
    cursor_shapes: Option<(u32, WpCursorShapeManagerV1)>,
    pointer_gestures: Option<(u32, ZwpPointerGesturesV1)>,
    fractional_scale_manager: Option<(u32, WpFractionalScaleManagerV1)>,
    viewporter: Option<(u32, WpViewporter)>,
    single_pixel_buffer_manager: Option<(u32, WpSinglePixelBufferManagerV1)>,
    shm: Option<(u32, WlShm)>,
    idle_inhibit_manager: Option<(u32, ZwpIdleInhibitManagerV1)>,
    text_input_manager: Option<(u32, ZwpTextInputManagerV3)>,
    activation: Option<(u32, XdgActivationV1)>,
    session_lock_manager: Option<(u32, ExtSessionLockManagerV1)>,
    session_lock: Arc<crate::platform::session_lock::SharedSessionLock>,
    blur_initialized: bool,
    ext_blur: Option<(u32, ExtBackgroundEffectManagerV1)>,
    ext_blur_capable: bool,
    kde_blur: Option<(u32, OrgKdeKwinBlurManager)>,
    blur_capability_gen: u64,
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
            wl_registry::Event::GlobalRemove { name } => {
                state.output_refresh_mhz.remove(&name);
                state.session_lock.note_output_removed(name);
                if let Some(output) = state.outputs.remove(&name) {
                    state.released_outputs.note(output.id().protocol_id(), name);
                    release_output(conn, output);
                }
                if state.shell.as_ref().is_some_and(|(n, _)| *n == name)
                    && let Some((_, shell)) = state.shell.take()
                {
                    destroy_shell(conn, shell);
                }
                if state.cursor_shapes.as_ref().is_some_and(|(n, _)| *n == name)
                    && let Some((_, shapes)) = state.cursor_shapes.take()
                {
                    shapes.destroy();
                }
                if state.pointer_gestures.as_ref().is_some_and(|(n, _)| *n == name)
                    && let Some((_, pg)) = state.pointer_gestures.take()
                {
                    release_pointer_gestures(conn, pg);
                }
                if state.fractional_scale_manager.as_ref().is_some_and(|(n, _)| *n == name)
                    && let Some((_, mgr)) = state.fractional_scale_manager.take()
                {
                    mgr.destroy();
                }
                if state.viewporter.as_ref().is_some_and(|(n, _)| *n == name)
                    && let Some((_, vp)) = state.viewporter.take()
                {
                    vp.destroy();
                }
                if state.single_pixel_buffer_manager.as_ref().is_some_and(|(n, _)| *n == name)
                    && let Some((_, mgr)) = state.single_pixel_buffer_manager.take()
                {
                    mgr.destroy();
                }
                if state.shm.as_ref().is_some_and(|(n, _)| *n == name)
                    && let Some((_, shm)) = state.shm.take()
                {
                    release_shm(conn, shm);
                }
                if state.idle_inhibit_manager.as_ref().is_some_and(|(n, _)| *n == name)
                    && let Some((_, mgr)) = state.idle_inhibit_manager.take()
                {
                    mgr.destroy();
                }
                if state.text_input_manager.as_ref().is_some_and(|(n, _)| *n == name)
                    && let Some((_, tim)) = state.text_input_manager.take()
                {
                    tim.destroy();
                }
                if state.activation.as_ref().is_some_and(|(n, _)| *n == name)
                    && let Some((_, act)) = state.activation.take()
                {
                    act.destroy();
                }
                if state.session_lock_manager.as_ref().is_some_and(|(n, _)| *n == name)
                    && let Some((_, mgr)) = state.session_lock_manager.take()
                {
                    mgr.destroy();
                }
                if state.ext_blur.as_ref().is_some_and(|(n, _)| *n == name)
                    && let Some((_, ext)) = state.ext_blur.take()
                {
                    ext.destroy();
                    if state.ext_blur_capable {
                        state.ext_blur_capable = false;
                        state.blur_capability_gen = state.blur_capability_gen.wrapping_add(1);
                    }
                }
                if state.kde_blur.as_ref().is_some_and(|(n, _)| *n == name)
                    && let Some((_, kde)) = state.kde_blur.take()
                {
                    conn.backend().destroy_object(&kde.id()).ok();
                    state.blur_capability_gen = state.blur_capability_gen.wrapping_add(1);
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

impl Dispatch<ZwlrLayerShellV1, ()> for GlobalsState {
    fn event(_: &mut Self, _: &ZwlrLayerShellV1, _: <ZwlrLayerShellV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WpCursorShapeManagerV1, ()> for GlobalsState {
    fn event(_: &mut Self, _: &WpCursorShapeManagerV1, _: <WpCursorShapeManagerV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwpPointerGesturesV1, ()> for GlobalsState {
    fn event(_: &mut Self, _: &ZwpPointerGesturesV1, _: <ZwpPointerGesturesV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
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

impl Dispatch<ZwpIdleInhibitManagerV1, ()> for GlobalsState {
    fn event(_: &mut Self, _: &ZwpIdleInhibitManagerV1, _: <ZwpIdleInhibitManagerV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwpIdleInhibitorV1, ()> for GlobalsState {
    fn event(_: &mut Self, _: &ZwpIdleInhibitorV1, _: <ZwpIdleInhibitorV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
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

impl Dispatch<OrgKdeKwinBlurManager, ()> for GlobalsState {
    fn event(_: &mut Self, _: &OrgKdeKwinBlurManager, _: <OrgKdeKwinBlurManager as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<OrgKdeKwinBlur, ()> for GlobalsState {
    fn event(_: &mut Self, _: &OrgKdeKwinBlur, _: <OrgKdeKwinBlur as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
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

fn release_output(conn: &Connection, output: WlOutput) {
    if output.version() >= 3 {
        output.release();
    } else {
        conn.backend().destroy_object(&output.id()).ok();
    }
}

fn destroy_shell(conn: &Connection, shell: ZwlrLayerShellV1) {
    if shell.version() >= 3 {
        shell.destroy();
    } else {
        conn.backend().destroy_object(&shell.id()).ok();
    }
}

struct DrainResult {
    any: bool,
    fatal: bool,
}

fn drain_queue(queue: &mut EventQueue<GlobalsState>, state: &mut GlobalsState) -> DrainResult {
    let mut any = false;
    loop {
        match queue.dispatch_pending(state) {
            Ok(0) => return DrainResult { any, fatal: false },
            Ok(_) | Err(DispatchError::BadMessage { .. }) => any = true,
            Err(_) => return DrainResult { any, fatal: true },
        }
    }
}

struct GlobalsInner {
    globals: Option<GlobalList>,
    queue: EventQueue<GlobalsState>,
    state: GlobalsState,
}

/// Shared per-display Wayland registry, `wl_compositor`, optional layer-shell and blur
/// managers, and bound outputs. Held by every live `LayerSurface`, `SurfaceBlur`, in-flight
/// `PendingActivationToken`, and overlay `SharedGlobalsHandle` on the same `wl_display`.
pub(crate) struct SharedGlobals {
    display: usize,
    conn: Connection,
    compositor: WlCompositor,
    drain_tracker: DrainTracker,
    globals_dirty: AtomicBool,
    fatal: AtomicBool,
    released_outputs: Arc<ReleasedOutputs>,
    session_lock: Arc<crate::platform::session_lock::SharedSessionLock>,
    inner: Mutex<GlobalsInner>,
}

/// Keeps a display connection's shared globals (layer-shell and backdrop blur) alive across
/// overlay hide/show cycles without retaining any per-surface Wayland objects.
#[derive(Clone)]
pub(crate) struct SharedGlobalsHandle(#[allow(dead_code)] Arc<SharedGlobals>);

impl SharedGlobals {
    pub(crate) fn handle(self: &Arc<Self>) -> SharedGlobalsHandle {
        SharedGlobalsHandle(self.clone())
    }

    /// Acquires the shared globals for `display` without requiring `zwlr_layer_shell_v1`, creating
    /// them with one `registry_queue_init` roundtrip on first use and reusing them on every
    /// subsequent surface on the same `wl_display`.
    pub(crate) fn acquire_display(display: WaylandDisplayHandle) -> Option<Arc<Self>> {
        Self::acquire_inner(display, None)
    }

    /// Acquires the shared globals for `display` and binds `zwlr_layer_shell_v1` (at most once per
    /// display), returning `None` when the compositor lacks layer-shell or the connection failed.
    pub(super) fn acquire(
        display: WaylandDisplayHandle,
        namespace: &str,
    ) -> Option<(Arc<Self>, ZwlrLayerShellV1)> {
        let shared = Self::acquire_inner(display, Some(namespace))?;
        let shell = shared.layer_shell()?;
        Some((shared, shell))
    }

    fn acquire_inner(display: WaylandDisplayHandle, namespace: Option<&str>) -> Option<Arc<Self>> {
        let key = display.display.as_ptr() as usize;
        let shared = pool().acquire(
            key,
            |existing| !existing.is_dead(),
            || Self::connect(display, namespace),
        )?;
        let mut inner = shared.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        shared.drain_globals_queue(&mut inner);
        drop(inner);
        if shared.is_dead() {
            if let Some(namespace) = namespace
                && let Some(reason) = shared.conn.backend().last_error().and_then(|e| format_wayland_error(&e))
            {
                eprintln!("rune: Wayland layer surface '{namespace}' failed: the display connection failed: {reason}");
            }
            return None;
        }
        Some(shared)
    }

    #[allow(unsafe_code)]
    fn connect(display: WaylandDisplayHandle, namespace: Option<&str>) -> Option<Self> {
        // SAFETY: winit owns this `wl_display` for the life of the event loop, which outlives
        // every overlay, window, and shared-globals holder; a foreign backend never closes it.
        let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
        let conn = Connection::from_backend(backend);
        let (globals, mut queue) = match registry_queue_init::<GlobalsState>(&conn) {
            Ok(pair) => pair,
            Err(_) => {
                if let Some(namespace) = namespace
                    && let Some(reason) = conn.backend().last_error().and_then(|e| format_wayland_error(&e))
                {
                    eprintln!("rune: Wayland layer surface '{namespace}' failed: the display connection failed: {reason}");
                }
                return None;
            }
        };
        let qh = queue.handle();
        let Ok(compositor) = globals.bind::<WlCompositor, _, _>(&qh, 1..=6, ()) else {
            destroy_globals(&conn, globals);
            let _ = drain_queue(&mut queue, &mut GlobalsState::default());
            queue.flush().ok();
            return None;
        };
        let released_outputs = Arc::new(ReleasedOutputs::default());
        let session_lock = Arc::new(crate::platform::session_lock::SharedSessionLock::default());
        let state = GlobalsState {
            released_outputs: released_outputs.clone(),
            session_lock: session_lock.clone(),
            ..GlobalsState::default()
        };
        Some(Self {
            display: display.display.as_ptr() as usize,
            conn,
            compositor,
            drain_tracker: DrainTracker::new(),
            globals_dirty: AtomicBool::new(true),
            fatal: AtomicBool::new(false),
            released_outputs,
            session_lock,
            inner: Mutex::new(GlobalsInner {
                globals: Some(globals),
                queue,
                state,
            }),
        })
    }

    pub(crate) fn conn(&self) -> &Connection {
        &self.conn
    }

    pub(super) fn compositor(&self) -> &WlCompositor {
        &self.compositor
    }

    /// Returns the shared `zwlr_layer_shell_v1`, binding it at most once while advertised.
    pub(super) fn layer_shell(&self) -> Option<ZwlrLayerShellV1> {
        self.bind_singleton("zwlr_layer_shell_v1", 4, |s| &mut s.shell)
    }

    pub(super) fn released_outputs(&self) -> Arc<ReleasedOutputs> {
        self.released_outputs.clone()
    }

    /// Current `wl_output.mode` refresh rate in millihertz for `id`, if reported.
    pub(super) fn output_refresh_mhz(&self, id: u32) -> Option<u32> {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        inner.state.output_refresh_mhz.get(&id).copied()
    }

    /// True while `wl_output` global `id` is still advertised in the shared registry.
    pub(super) fn has_output(&self, id: u32) -> bool {
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.globals.as_ref().is_some_and(|globals| {
            globals.contents().with_list(|list| list.iter().any(|g| g.name == id && g.interface == "wl_output"))
        })
    }

    pub(crate) fn session_lock(&self) -> &Arc<crate::platform::session_lock::SharedSessionLock> {
        &self.session_lock
    }

    pub(crate) fn has_session_lock_manager(&self) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        inner.globals.as_ref().is_some_and(|globals| {
            globals.contents().with_list(|list| {
                list.iter().any(|g| g.interface == "ext_session_lock_manager_v1" && g.version >= 1)
            })
        })
    }

    pub(crate) fn session_lock_manager(&self) -> Option<ExtSessionLockManagerV1> {
        self.bind_singleton("ext_session_lock_manager_v1", 1, |s| &mut s.session_lock_manager)
    }

    pub(crate) fn inner_drain_gen(&self) -> u64 {
        self.drain_tracker.generation()
    }

    pub(crate) fn has_pending_events(&self, seen_gen: u64, c_queue_pending: bool) -> bool {
        self.drain_tracker.has_pending(seen_gen, c_queue_pending)
    }

    fn is_dead(&self) -> bool {
        if self.fatal.load(Ordering::Acquire) {
            return true;
        }
        let (kind, _) = classify_turn_error(None, None, self.conn.backend().last_error());
        kind.is_some_and(connection::is_fatal)
    }

    fn mark_blur_dead(&self, state: &mut GlobalsState) {
        self.fatal.store(true, Ordering::Release);
        if state.ext_blur_capable || state.kde_blur.is_some() {
            state.ext_blur_capable = false;
            if let Some((_, kde)) = state.kde_blur.take() {
                self.conn.backend().destroy_object(&kde.id()).ok();
            }
            state.blur_capability_gen = state.blur_capability_gen.wrapping_add(1);
        }
    }

    fn blur_protocol_locked(&self, state: &GlobalsState) -> CompositorProtocol {
        if self.is_dead() {
            return CompositorProtocol::None;
        }
        choose_protocol(state.ext_blur.is_some(), state.ext_blur_capable, state.kde_blur.is_some())
    }

    /// Moves any events waiting in the shared libwayland C queue into their target Rust
    /// `EventQueue`s and bumps the drain generation without running `GlobalsState` destructors
    /// yet, so a surface's own `wl_surface.enter` / `wl_surface.leave` events from the same read
    /// dispatch while bound `WlOutput` `ObjectData` is still live.
    pub(crate) fn move_inner_queue(&self) -> Result<usize, WaylandError> {
        let moved = self.conn.backend().dispatch_inner_queue()?;
        if moved > 0 {
            self.globals_dirty.store(true, Ordering::Release);
        }
        self.drain_tracker.note_inner_drain(moved);
        Ok(moved)
    }

    fn finish_globals_drain(&self, inner: &mut GlobalsInner) {
        self.globals_dirty.store(false, Ordering::Release);
        let res = drain_queue(&mut inner.queue, &mut inner.state);
        if res.any {
            inner.queue.flush().ok();
        }
        if res.fatal || self.is_dead() {
            self.mark_blur_dead(&mut inner.state);
        }
    }

    /// Drains any pending registry, `wl_output`, or blur-capability events on the shared globals
    /// queue and flushes any binds or releases they queued. Fast-paths with one atomic load when
    /// no inner-queue events have moved since the last globals drain.
    pub(crate) fn flush_globals_queue(&self) {
        if !self.globals_dirty.load(Ordering::Acquire) {
            return;
        }
        let mut guard = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.finish_globals_drain(&mut guard);
    }

    /// Moves any events waiting in the shared libwayland queue into their target Rust
    /// `EventQueue`s, bumps the drain generation so peer queues stay wakeable, and drains any
    /// registry/output/blur events routed to the shared globals queue.
    pub(super) fn dispatch_inner_queue(&self) -> Result<usize, WaylandError> {
        let moved = self.move_inner_queue()?;
        if self.globals_dirty.load(Ordering::Acquire)
            && let Ok(mut guard) = self.inner.try_lock()
        {
            self.finish_globals_drain(&mut guard);
        }
        Ok(moved)
    }

    fn drain_globals_queue(&self, inner: &mut GlobalsInner) {
        match self.conn.backend().dispatch_inner_queue() {
            Ok(moved) => self.drain_tracker.note_inner_drain(moved),
            Err(_) => self.mark_blur_dead(&mut inner.state),
        }
        self.finish_globals_drain(inner);
    }

    fn bind_singleton<I>(
        &self,
        interface: &str,
        max_version: u32,
        slot: impl FnOnce(&mut GlobalsState) -> &mut Option<(u32, I)>,
    ) -> Option<I>
    where
        I: Proxy + Clone + 'static,
        GlobalsState: Dispatch<I, ()>,
    {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        let inner = &mut *inner;
        let slot = slot(&mut inner.state);
        if let Some((_, existing)) = slot.as_ref() {
            return Some(existing.clone());
        }
        let globals = inner.globals.as_ref()?;
        let (name, version) = globals.contents().with_list(|list| {
            list.iter()
                .find(|g| g.interface == interface && g.version >= 1)
                .map(|g| (g.name, g.version.min(max_version)))
        })?;
        let bound = globals.registry().bind::<I, _, _>(name, version, &inner.queue.handle(), ());
        *slot = Some((name, bound.clone()));
        Some(bound)
    }

    /// Binds `ext_background_effect_manager_v1` (with one initial `capabilities` roundtrip) or
    /// `org_kde_kwin_blur_manager` at most once per display, returning the current capability
    /// generation. Subsequent shows on the same display bind nothing and perform no roundtrip.
    pub(crate) fn ensure_blur_bound(&self) -> u64 {
        let mut guard = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let inner = &mut *guard;
        self.drain_globals_queue(inner);
        if inner.state.blur_initialized || self.is_dead() {
            return inner.state.blur_capability_gen;
        }
        inner.state.blur_initialized = true;
        let Some(globals) = inner.globals.as_ref() else {
            return inner.state.blur_capability_gen;
        };
        let (ext_global, kde_global) = globals.contents().with_list(|list| {
            let ext = list
                .iter()
                .find(|g| g.interface == "ext_background_effect_manager_v1" && g.version >= 1)
                .map(|g| g.name);
            let kde = list
                .iter()
                .find(|g| g.interface == "org_kde_kwin_blur_manager" && g.version >= 1)
                .map(|g| g.name);
            (ext, kde)
        });
        let qh = inner.queue.handle();
        if let Some(name) = ext_global {
            // Staging protocol guard: bind strictly at version 1.
            let manager = globals
                .registry()
                .bind::<ExtBackgroundEffectManagerV1, _, _>(name, 1, &qh, ());
            inner.state.ext_blur = Some((name, manager));
            // Receive the initial `capabilities` event advertised immediately on bind.
            // `roundtrip` moves buffered events from the shared libwayland C queue into peer
            // Rust queues too, so bump the drain tracker so sibling queues still report pending.
            let ok = inner.queue.roundtrip(&mut inner.state).is_ok();
            self.drain_tracker.note_inner_drain(1);
            self.globals_dirty.store(false, Ordering::Release);
            if !ok || self.is_dead() {
                self.mark_blur_dead(&mut inner.state);
            } else {
                inner.queue.flush().ok();
            }
        } else if let Some(name) = kde_global {
            // Fall back to legacy KWin blur only when `ext_background_effect_manager_v1` is absent.
            let manager = globals
                .registry()
                .bind::<OrgKdeKwinBlurManager, _, _>(name, 1, &qh, ());
            inner.state.kde_blur = Some((name, manager));
            inner.queue.flush().ok();
        }
        inner.state.blur_capability_gen
    }

    pub(crate) fn dispatch_blur(&self) -> (CompositorProtocol, u64) {
        let mut guard = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let inner = &mut *guard;
        if !self.is_dead() {
            self.drain_globals_queue(inner);
        }
        (self.blur_protocol_locked(&inner.state), inner.state.blur_capability_gen)
    }

    pub(crate) fn blur_needs_wake_on_read(&self) -> bool {
        !self.is_dead()
            && self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner).state.ext_blur.is_some()
    }

    pub(crate) fn blur_has_pending_events(&self, last_capability_gen: u64) -> bool {
        if self.is_dead() {
            return false;
        }
        if self.globals_dirty.load(Ordering::Acquire) {
            return true;
        }
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.state.blur_capability_gen != last_capability_gen || inner.queue.prepare_read().is_none()
    }

    pub(crate) fn create_blur_region(&self) -> Option<WlRegion> {
        if self.is_dead() {
            return None;
        }
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Some(self.compositor.create_region(&inner.queue.handle(), ()))
    }

    pub(crate) fn ext_get_background_effect(&self, surface: &WlSurface) -> Option<ExtBackgroundEffectSurfaceV1> {
        if self.is_dead() {
            return None;
        }
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_, manager) = inner.state.ext_blur.as_ref()?;
        Some(manager.get_background_effect(surface, &inner.queue.handle(), ()))
    }

    pub(crate) fn kde_create_blur(&self, surface: &WlSurface) -> Option<OrgKdeKwinBlur> {
        if self.is_dead() {
            return None;
        }
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_, manager) = inner.state.kde_blur.as_ref()?;
        Some(manager.create(surface, &inner.queue.handle(), ()))
    }

    pub(crate) fn kde_unset_blur(&self, surface: &WlSurface) {
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, manager)) = inner.state.kde_blur.as_ref() {
            manager.unset(surface);
        }
    }

    pub(crate) fn flush_blur(&self) {
        if self.is_dead() {
            return;
        }
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if inner.queue.flush().is_err() || self.is_dead() {
            self.mark_blur_dead(&mut inner.state);
        }
    }

    /// Returns the shared `wp_cursor_shape_manager_v1`, binding it at most once while advertised.
    pub(super) fn cursor_shape_manager(&self) -> Option<WpCursorShapeManagerV1> {
        self.bind_singleton("wp_cursor_shape_manager_v1", 1, |s| &mut s.cursor_shapes)
    }

    /// Returns the shared `zwp_pointer_gestures_v1`, binding it at most once while advertised.
    pub(super) fn pointer_gestures(&self) -> Option<ZwpPointerGesturesV1> {
        self.bind_singleton("zwp_pointer_gestures_v1", 3, |s| &mut s.pointer_gestures)
    }

    /// Returns the shared `(wp_fractional_scale_manager_v1, wp_viewporter)` pair, lazily binding
    /// each at most once per display only when both globals are advertised. Returns `None` without
    /// binding either global if either is absent.
    pub(super) fn fractional_scale_globals(
        &self,
    ) -> Option<(WpFractionalScaleManagerV1, WpViewporter)> {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        let inner = &mut *inner;
        let globals = inner.globals.as_ref()?;
        let find = |iface: &str| {
            globals.contents().with_list(|list| {
                list.iter()
                    .find(|g| g.interface == iface && g.version >= 1)
                    .map(|g| (g.name, g.version.min(1)))
            })
        };
        let frac_global = if inner.state.fractional_scale_manager.is_none() {
            Some(find("wp_fractional_scale_manager_v1")?)
        } else {
            None
        };
        let vp_global = if inner.state.viewporter.is_none() {
            Some(find("wp_viewporter")?)
        } else {
            None
        };
        let qh = inner.queue.handle();
        let manager = match (&inner.state.fractional_scale_manager, frac_global) {
            (Some((_, existing)), _) => existing.clone(),
            (None, Some((name, version))) => {
                let bound = globals
                    .registry()
                    .bind::<WpFractionalScaleManagerV1, _, _>(name, version, &qh, ());
                inner.state.fractional_scale_manager = Some((name, bound.clone()));
                bound
            }
            (None, None) => return None,
        };
        let viewporter = match (&inner.state.viewporter, vp_global) {
            (Some((_, existing)), _) => existing.clone(),
            (None, Some((name, version))) => {
                let bound = globals.registry().bind::<WpViewporter, _, _>(name, version, &qh, ());
                inner.state.viewporter = Some((name, bound.clone()));
                bound
            }
            (None, None) => return None,
        };
        Some((manager, viewporter))
    }

    /// True while `zwlr_layer_shell_v1`, `wp_viewporter`, and either
    /// `wp_single_pixel_buffer_manager_v1` or `wl_shm` are advertised in the shared registry.
    /// Reads the registry without binding any of them.
    pub(crate) fn supports_outside_catcher(&self) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        inner.globals.as_ref().is_some_and(|globals| {
            globals.contents().with_list(|list| {
                let has = |iface: &str| list.iter().any(|g| g.interface == iface && g.version >= 1);
                has("zwlr_layer_shell_v1")
                    && has("wp_viewporter")
                    && (has("wp_single_pixel_buffer_manager_v1") || has("wl_shm"))
            })
        })
    }

    /// True while `wp_viewporter` and either `wp_single_pixel_buffer_manager_v1` or `wl_shm` are
    /// advertised in the shared registry. Reads the registry without binding any of them.
    pub(super) fn has_outside_catcher_protocols(&self) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        inner.globals.as_ref().is_some_and(|globals| {
            globals.contents().with_list(|list| {
                let has = |iface: &str| list.iter().any(|g| g.interface == iface && g.version >= 1);
                has("wp_viewporter") && (has("wp_single_pixel_buffer_manager_v1") || has("wl_shm"))
            })
        })
    }

    /// Lazily binds and returns `(wp_viewporter, pixel_source)` once per display when both are
    /// available (preferring `wp_single_pixel_buffer_manager_v1` over `wl_shm`). Returns `None`
    /// without binding either if either is absent.
    pub(super) fn outside_catcher_globals(&self) -> Option<(WpViewporter, OutsidePixelSource)> {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        let inner = &mut *inner;
        let globals = inner.globals.as_ref()?;
        let find = |iface: &str, max_v: u32| {
            globals.contents().with_list(|list| {
                list.iter()
                    .find(|g| g.interface == iface && g.version >= 1)
                    .map(|g| (g.name, g.version.min(max_v)))
            })
        };
        let vp_global = if inner.state.viewporter.is_none() {
            Some(find("wp_viewporter", 1)?)
        } else {
            None
        };
        enum PixelPlan {
            ExistingSingle(WpSinglePixelBufferManagerV1),
            BindSingle(u32, u32),
            ExistingShm(WlShm),
            BindShm(u32, u32),
        }
        let pixel_plan = if let Some((_, existing)) = &inner.state.single_pixel_buffer_manager {
            PixelPlan::ExistingSingle(existing.clone())
        } else if let Some((name, version)) = find("wp_single_pixel_buffer_manager_v1", 1) {
            PixelPlan::BindSingle(name, version)
        } else if let Some((_, existing)) = &inner.state.shm {
            PixelPlan::ExistingShm(existing.clone())
        } else if let Some((name, version)) = find("wl_shm", 2) {
            PixelPlan::BindShm(name, version)
        } else {
            return None;
        };
        let qh = inner.queue.handle();
        let viewporter = match (&inner.state.viewporter, vp_global) {
            (Some((_, existing)), _) => existing.clone(),
            (None, Some((name, version))) => {
                let bound = globals.registry().bind::<WpViewporter, _, _>(name, version, &qh, ());
                inner.state.viewporter = Some((name, bound.clone()));
                bound
            }
            (None, None) => return None,
        };
        let pixel = match pixel_plan {
            PixelPlan::ExistingSingle(mgr) => OutsidePixelSource::SinglePixel(mgr),
            PixelPlan::BindSingle(name, version) => {
                let bound = globals
                    .registry()
                    .bind::<WpSinglePixelBufferManagerV1, _, _>(name, version, &qh, ());
                inner.state.single_pixel_buffer_manager = Some((name, bound.clone()));
                OutsidePixelSource::SinglePixel(bound)
            }
            PixelPlan::ExistingShm(shm) => OutsidePixelSource::Shm(shm),
            PixelPlan::BindShm(name, version) => {
                let bound = globals.registry().bind::<WlShm, _, _>(name, version, &qh, ());
                inner.state.shm = Some((name, bound.clone()));
                OutsidePixelSource::Shm(bound)
            }
        };
        Some((viewporter, pixel))
    }

    /// True while `zwp_idle_inhibit_manager_v1` (version >= 1) is advertised in the shared
    /// registry. Reads the registry without binding the manager.
    pub(super) fn has_idle_inhibit_manager(&self) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        inner.globals.as_ref().is_some_and(|globals| {
            globals.contents().with_list(|list| {
                list.iter().any(|g| g.interface == "zwp_idle_inhibit_manager_v1" && g.version >= 1)
            })
        })
    }

    /// Returns the shared `zwp_idle_inhibit_manager_v1`, binding it at most once while advertised.
    pub(super) fn idle_inhibit_manager(&self) -> Option<ZwpIdleInhibitManagerV1> {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        if let Some((_, manager)) = &inner.state.idle_inhibit_manager {
            return Some(manager.clone());
        }
        let globals = inner.globals.as_ref()?;
        let found = globals.contents().with_list(|list| {
            list.iter()
                .find(|g| g.interface == "zwp_idle_inhibit_manager_v1" && g.version >= 1)
                .map(|g| (g.name, g.version.min(1)))
        })?;
        let bound = globals
            .registry()
            .bind::<ZwpIdleInhibitManagerV1, _, _>(found.0, found.1, &inner.queue.handle(), ());
        inner.state.idle_inhibit_manager = Some((found.0, bound.clone()));
        Some(bound)
    }

    /// Creates a `zwp_idle_inhibitor_v1` for `surface` on the shared `zwp_idle_inhibit_manager_v1`
    /// (lazily binding the manager once while advertised). Returns `None` if the display is dead
    /// or the compositor does not advertise `zwp_idle_inhibit_manager_v1`.
    pub(crate) fn create_idle_inhibitor(&self, surface: &WlSurface) -> Option<ZwpIdleInhibitorV1> {
        if self.is_dead() {
            return None;
        }
        let manager = self.idle_inhibit_manager()?;
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Some(manager.create_inhibitor(surface, &inner.queue.handle(), ()))
    }

    /// Returns the shared `zwp_text_input_manager_v3`, binding it at most once while advertised.
    pub(super) fn text_input_manager(&self) -> Option<ZwpTextInputManagerV3> {
        self.bind_singleton("zwp_text_input_manager_v3", 1, |s| &mut s.text_input_manager)
    }

    /// Returns the shared `xdg_activation_v1`, binding it at most once while advertised.
    pub(super) fn activation(&self) -> Option<XdgActivationV1> {
        self.bind_singleton("xdg_activation_v1", 1, |s| &mut s.activation)
    }

    /// Returns the shared `wl_output` proxy for global name `id`, binding it at most once while
    /// advertised and returning `None` if the output was removed.
    pub(crate) fn output(&self, id: u32) -> Option<WlOutput> {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        let version = inner.globals.as_ref()?.contents().with_list(|list| {
            list.iter()
                .find(|g| g.name == id && g.interface == "wl_output")
                .map(|g| g.version.min(4))
        });
        let Some(version) = version else {
            if let Some(stale) = inner.state.outputs.remove(&id) {
                inner.state.released_outputs.note(stale.id().protocol_id(), id);
                release_output(&self.conn, stale);
                inner.queue.flush().ok();
            }
            return None;
        };
        if let Some(existing) = inner.state.outputs.get(&id) {
            return Some(existing.clone());
        }
        let globals = inner.globals.as_ref()?;
        let bound = globals
            .registry()
            .bind::<WlOutput, _, _>(id, version, &inner.queue.handle(), OutputGlobal(id));
        inner.state.outputs.insert(id, bound.clone());
        Some(bound)
    }

    /// Binds every currently advertised `wl_output` global (and any announced later) so surfaces
    /// created without an explicit output can identify outputs from `wl_surface.enter` / `leave`.
    pub(super) fn bind_all_outputs(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let inner = &mut *guard;
        self.drain_globals_queue(inner);
        inner.state.bind_all_outputs = true;
        let Some(globals) = inner.globals.as_ref() else { return };
        let missing: Vec<(u32, u32)> = globals.contents().with_list(|list| {
            list.iter()
                .filter(|g| g.interface == "wl_output" && !inner.state.outputs.contains_key(&g.name))
                .map(|g| (g.name, g.version.min(4)))
                .collect()
        });
        let qh = inner.queue.handle();
        let mut bound_any = false;
        for (name, version) in missing {
            let bound = globals.registry().bind::<WlOutput, _, _>(name, version, &qh, OutputGlobal(name));
            inner.state.outputs.insert(name, bound);
            bound_any = true;
        }
        if bound_any {
            inner.queue.flush().ok();
        }
    }

    /// Binds a per-surface `wl_seat` on the caller's `EventQueue` (released on surface drop).
    pub(super) fn bind_seat(&self, qh: &QueueHandle<State>) -> Option<WlSeat> {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        let globals = inner.globals.as_ref()?;
        globals.contents().with_list(|list| {
            list.iter()
                .find(|g| g.interface == "wl_seat")
                .map(|g| globals.registry().bind::<WlSeat, _, _>(g.name, g.version.min(8), qh, ()))
        })
    }

    #[cfg(test)]
    pub(crate) fn registry_id(&self) -> wayland_backend::client::ObjectId {
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.globals.as_ref().expect("live globals").registry().id()
    }

    #[cfg(test)]
    pub(super) fn registry_object_data(&self) -> Option<std::sync::Weak<dyn wayland_backend::client::ObjectData>> {
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.globals.as_ref()?.registry().object_data().map(Arc::downgrade)
    }

    #[cfg(test)]
    pub(super) fn optional_object_data(&self) -> Vec<(&'static str, std::sync::Weak<dyn wayland_backend::client::ObjectData>)> {
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out = Vec::new();
        if let Some((_, p)) = &inner.state.cursor_shapes && let Some(d) = p.object_data() {
            out.push(("cursor_shape_manager", Arc::downgrade(d)));
        }
        if let Some((_, p)) = &inner.state.pointer_gestures && let Some(d) = p.object_data() {
            out.push(("pointer_gestures", Arc::downgrade(d)));
        }
        if let Some((_, p)) = &inner.state.fractional_scale_manager && let Some(d) = p.object_data() {
            out.push(("fractional_scale_manager", Arc::downgrade(d)));
        }
        if let Some((_, p)) = &inner.state.viewporter && let Some(d) = p.object_data() {
            out.push(("viewporter", Arc::downgrade(d)));
        }
        if let Some((_, p)) = &inner.state.single_pixel_buffer_manager && let Some(d) = p.object_data() {
            out.push(("single_pixel_buffer_manager", Arc::downgrade(d)));
        }
        if let Some((_, p)) = &inner.state.shm && let Some(d) = p.object_data() {
            out.push(("wl_shm", Arc::downgrade(d)));
        }
        if let Some((_, p)) = &inner.state.idle_inhibit_manager && let Some(d) = p.object_data() {
            out.push(("idle_inhibit_manager", Arc::downgrade(d)));
        }
        if let Some((_, p)) = &inner.state.text_input_manager && let Some(d) = p.object_data() {
            out.push(("text_input_manager", Arc::downgrade(d)));
        }
        if let Some((_, p)) = &inner.state.activation && let Some(d) = p.object_data() {
            out.push(("xdg_activation", Arc::downgrade(d)));
        }
        if let Some((_, p)) = &inner.state.session_lock_manager && let Some(d) = p.object_data() {
            out.push(("ext_session_lock_manager_v1", Arc::downgrade(d)));
        }
        if let Some((_, p)) = &inner.state.ext_blur && let Some(d) = p.object_data() {
            out.push(("ext_background_effect_manager_v1", Arc::downgrade(d)));
        }
        if let Some((_, p)) = &inner.state.kde_blur && let Some(d) = p.object_data() {
            out.push(("org_kde_kwin_blur_manager", Arc::downgrade(d)));
        }
        for output in inner.state.outputs.values() {
            if let Some(d) = output.object_data() {
                out.push(("wl_output", Arc::downgrade(d)));
            }
        }
        out
    }
}

impl Drop for SharedGlobals {
    fn drop(&mut self) {
        pool().release(self.display, self);
        let inner = self.inner.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.conn.backend().dispatch_inner_queue().ok();
        let _ = drain_queue(&mut inner.queue, &mut inner.state);
        let backend = self.conn.backend();
        if let Some((_, ext)) = inner.state.ext_blur.take() {
            ext.destroy();
        }
        if let Some((_, kde)) = inner.state.kde_blur.take() {
            backend.destroy_object(&kde.id()).ok();
        }
        if let Some((_, tim)) = inner.state.text_input_manager.take() {
            tim.destroy();
        }
        if let Some((_, shapes)) = inner.state.cursor_shapes.take() {
            shapes.destroy();
        }
        if let Some((_, pg)) = inner.state.pointer_gestures.take() {
            release_pointer_gestures(&self.conn, pg);
        }
        if let Some((_, mgr)) = inner.state.fractional_scale_manager.take() {
            mgr.destroy();
        }
        if let Some((_, vp)) = inner.state.viewporter.take() {
            vp.destroy();
        }
        if let Some((_, mgr)) = inner.state.single_pixel_buffer_manager.take() {
            mgr.destroy();
        }
        if let Some((_, shm)) = inner.state.shm.take() {
            release_shm(&self.conn, shm);
        }
        if let Some((_, mgr)) = inner.state.idle_inhibit_manager.take() {
            mgr.destroy();
        }
        if let Some((_, act)) = inner.state.activation.take() {
            act.destroy();
        }
        if let Some((_, mgr)) = inner.state.session_lock_manager.take() {
            mgr.destroy();
        }
        for (_, output) in inner.state.outputs.drain() {
            release_output(&self.conn, output);
        }
        if let Some((_, shell)) = inner.state.shell.take() {
            destroy_shell(&self.conn, shell);
        }
        backend.destroy_object(&self.compositor.id()).ok();
        if let Some(globals) = inner.globals.take() {
            destroy_globals(&self.conn, globals);
        }
        self.conn.backend().dispatch_inner_queue().ok();
        let _ = drain_queue(&mut inner.queue, &mut inner.state);
        inner.queue.flush().ok();
    }
}

#[cfg(test)]
#[path = "globals_tests.rs"]
mod tests;
