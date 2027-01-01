//! Wayland wire backend facade for `popup/wayland`: UI-thread ownership guard, per-display
//! registry cache, waker registration, press-only serial lookup, and Rune-owned GPU surface calls
//! on winit's shared `wl_display`.
//!
//! Kept `pub(crate)` so raw `Copy` window handles never escape to public callers.

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::{Mutex, OnceLock};
use std::thread::ThreadId;

use raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};
use rune_core::fx::FxHashMap;
use winit::platform::wayland::WindowExtWayland;
use winit::window::Window;

#[doc(hidden)] pub mod controller;
#[doc(hidden)] pub mod dispatch;
#[doc(hidden)] pub mod drop;
#[doc(hidden)] pub mod input;
#[doc(hidden)] pub mod keymap;
#[doc(hidden)] pub mod present;
#[doc(hidden)] pub mod types;

use controller::DisplayPopups;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use types::MAX_PENDING_EVENTS_PER_HOST;
use types::SurfaceMode;
#[doc(hidden)] pub use types::{OpenWireResult, WireGrabRequest, WireKeyEvent, WirePopupEvent, WirePopupKey};

use super::positioner::{ParentGeometry, requires_viewport_scale};
use super::surface;
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use super::surface::PopupSurfaceFactory;
use crate::platform::wayland::drop::watch::wayland_ids;
use crate::platform::wayland::serial::{InputKind, wire as serial_wire};
use crate::popup::{PopupFallbackReason, PopupId, PopupInputKind, PopupPlacement, PresentOutcome};
use crate::runtime::RuntimeCore;

/// Maps each live `wl_display` pointer registered by Rune's event loop (or a wire test) to the
/// exact thread allowed to wrap and touch it.
#[doc(hidden)] pub static DISPLAY_OWNERS: OnceLock<Mutex<FxHashMap<usize, ThreadId>>> = OnceLock::new();

#[doc(hidden)] pub fn display_owners() -> &'static Mutex<FxHashMap<usize, ThreadId>> {
    DISPLAY_OWNERS.get_or_init(|| Mutex::new(FxHashMap::default()))
}

/// Set once any popup controller slot is initialized so event checks and display-dead cleanup skip
/// `CONTROLLERS` TLS access (and let LTO dead-strip `DisplayPopups`) when no popup is ever opened.
#[doc(hidden)] pub static HAS_CONTROLLERS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[inline(always)]
#[doc(hidden)] pub fn has_any_controller() -> bool {
    HAS_CONTROLLERS.load(std::sync::atomic::Ordering::Acquire)
}

#[doc(hidden)] pub fn register_shutdown() {
    crate::platform::wayland::teardown::register_shutdown_hook(
        crate::platform::wayland::teardown::ShutdownSlot::Popup,
        shutdown,
    );
}

#[doc(hidden)] pub fn register_controller_teardown() {
    HAS_CONTROLLERS.store(true, std::sync::atomic::Ordering::Release);
    crate::platform::wayland::teardown::register_display_dead_hook(
        crate::platform::wayland::teardown::DisplayDeadSlot::Popup,
        mark_display_dead,
    );
    ensure_event_hooks();
    register_shutdown();
}

/// Publishes the host-side Wayland popup event hooks into `platform::wayland::popup`.
#[doc(hidden)] pub fn ensure_event_hooks() {
    crate::platform::wayland::popup::register_event_hooks(
        crate::platform::wayland::popup::EventHooks {
            register_display_thread,
            consumes_parent_window_event,
            destroy_for_parent_window,
            destroy_for_parent_surface,
        },
    );
}

/// Registers the current thread as the sole UI thread allowed to access `display_ptr`.
#[doc(hidden)] pub fn register_display_thread(display_ptr: usize) {
    crate::platform::wayland::teardown::register_display_dead_hook(
        crate::platform::wayland::teardown::DisplayDeadSlot::Popup,
        mark_display_dead,
    );
    crate::sync::lock_unpoisoned(display_owners()).insert(display_ptr, std::thread::current().id());
}

#[doc(hidden)] pub fn unregister_display_thread(display_ptr: usize) {
    crate::sync::lock_unpoisoned(display_owners()).remove(&display_ptr);
}

#[doc(hidden)] pub fn verify_display_thread(
    display_ptr: usize,
    require_registered: bool,
) -> Result<(), PopupFallbackReason> {
    let cur = std::thread::current().id();
    let owners = crate::sync::lock_unpoisoned(display_owners());
    match owners.get(&display_ptr).copied() {
        Some(owner) if owner == cur => Ok(()),
        Some(_) => Err(PopupFallbackReason::OffUiThread),
        None if require_registered => Err(PopupFallbackReason::OffUiThread),
        None => Ok(()),
    }
}

thread_local! {
    /// One cached `xdg_wm_base` + `wl_compositor` popup controller per `wl_display` pointer on
    /// the UI thread, torn down in [`shutdown`] strictly before winit closes the display.
    #[doc(hidden)] pub static CONTROLLERS: RefCell<FxHashMap<usize, DisplaySlot>> =
        RefCell::new(FxHashMap::default());
    /// Wakers registered before a display's controller has been lazily created.
    #[doc(hidden)] pub static PENDING_WAKERS: RefCell<FxHashMap<(usize, u64), Rc<dyn Fn()>>> =
        RefCell::new(FxHashMap::default());
}

#[doc(hidden)] pub enum DisplaySlot {
    Unsupported,
    Live(Box<DisplayPopups>),
}

/// Parameters for opening a Wayland `xdg_popup` on a display controller.
#[doc(hidden)] pub struct RawOpenParams<'a> {
    pub key: WirePopupKey,
    pub parent_xdg_surface: Option<NonNull<c_void>>,
    pub parent_geometry: Option<ParentGeometry>,
    pub parent_popup: Option<PopupId>,
    pub placement: &'a PopupPlacement,
    pub scale_factor: f32,
    pub grab: Option<WireGrabRequest>,
    pub passive: bool,
    pub shadow_insets: f32,
}

#[doc(hidden)] pub fn invoke_wakers(wakers: Vec<Rc<dyn Fn()>>) {
    for wake in wakers {
        wake();
    }
}

#[doc(hidden)] pub fn try_with_live_controller<R>(
    display_ptr: usize,
    f: impl FnOnce(&mut DisplayPopups) -> R,
) -> Option<R> {
    CONTROLLERS
        .try_with(|cell| {
            let mut map = cell.try_borrow_mut().ok()?;
            let DisplaySlot::Live(controller) = map.get_mut(&display_ptr)? else {
                return None;
            };
            Some(f(controller))
        })
        .ok()
        .flatten()
}

#[doc(hidden)] pub fn with_live_controller<T>(
    display_ptr: usize,
    missing: Result<T, PopupFallbackReason>,
    f: impl FnOnce(&mut DisplayPopups) -> Result<T, PopupFallbackReason>,
) -> Result<T, PopupFallbackReason> {
    CONTROLLERS
        .try_with(|cell| {
            let Ok(mut map) = cell.try_borrow_mut() else {
                return Err(PopupFallbackReason::BackendError);
            };
            match map.get_mut(&display_ptr) {
                Some(DisplaySlot::Live(controller)) => f(controller),
                _ => missing,
            }
        })
        .unwrap_or(Err(PopupFallbackReason::BackendError))
}

/// Returns `(display_ptr, surface_id)` when `window` is a Wayland window.
#[doc(hidden)] pub fn window_wayland_ids(window: &Window) -> Option<(usize, u32)> {
    wayland_ids(window)
}

/// Validates that `window` is a Wayland window on the owning UI thread with a live `xdg_surface`.
#[doc(hidden)] pub fn check_wayland_window(window: &Window) -> Result<usize, PopupFallbackReason> {
    let Some(wl) = window.wayland_display_ptr() else {
        return Err(PopupFallbackReason::UnsupportedBackend);
    };
    let display_ptr = wl.as_ptr() as usize;
    verify_display_thread(display_ptr, true)?;
    if window.xdg_surface().is_none() {
        return Err(PopupFallbackReason::ParentNotAvailable);
    }
    Ok(display_ptr)
}

/// Non-blocking readiness check: true when a live shared GPU exists for attaching popup
/// `wgpu::Surface` instances and the cached controller (if already opened) is neither dead,
/// unsupported, nor missing `wp_viewporter` for a fractional `scale_factor`.
#[doc(hidden)] pub fn is_surface_renderer_ready(display_ptr: usize, scale_factor: f32) -> bool {
    if !surface::has_surface_renderer() {
        return false;
    }
    let needs_vp = requires_viewport_scale(scale_factor);
    CONTROLLERS
        .try_with(|cell| {
            let Ok(map) = cell.try_borrow() else {
                return false;
            };
            match map.get(&display_ptr) {
                None => true,
                Some(DisplaySlot::Unsupported) => false,
                Some(DisplaySlot::Live(c)) => {
                    !c.dead && (!needs_vp || c.state.viewporter.is_some())
                }
            }
        })
        .unwrap_or(false)
}

/// Extracts winit's current logical `xdg_surface.set_window_geometry` rect alongside its inner
/// logical content size so CSD header and border insets are preserved for `set_parent_size`.
#[doc(hidden)] pub fn parent_window_geometry(window: &Window) -> Option<ParentGeometry> {
    let (x, y, w, h) = window.wayland_window_geometry()?;
    let inner = window.inner_size();
    let scale = window.scale_factor();
    if inner.width > 0 && inner.height > 0 && scale.is_finite() && scale > 0.0 {
        let logical = inner.to_logical::<f64>(scale);
        let cw = logical.width.round().clamp(1.0, f64::from(w.max(1))) as u32;
        let ch = logical.height.round().clamp(1.0, f64::from(h.max(1))) as u32;
        Some(ParentGeometry::from_raw_with_content(x, y, w, h, cw, ch))
    } else {
        Some(ParentGeometry::from_raw(x, y, w, h))
    }
}

/// True when the shared unwatched serial listener already exists on this thread.
#[doc(hidden)] pub fn has_serial_listeners() -> bool {
    serial_wire::has_listeners()
}

/// Lazily attaches the shared unwatched `serial::wire` listener to `window`.
#[doc(hidden)] pub fn attach_serial_guard(window: &Window) -> Option<serial_wire::SerialGuard> {
    serial_wire::attach_window(window)
}

/// Reads the latest **press/down** user input serial (pointer press, touch-down, or keyboard key
/// press) strictly scoped to `window`'s own `wl_surface` without blocking or reading the socket.
#[doc(hidden)] pub fn latest_window_press_serial(window: &Window) -> Option<(u32, u32, PopupInputKind)> {
    let (display_ptr, surface_id) = wayland_ids(window)?;
    let cap = serial_wire::latest_popup_grab(display_ptr, surface_id)?;
    let kind = match cap.kind {
        InputKind::Pointer => PopupInputKind::Pointer,
        InputKind::Touch => PopupInputKind::Touch,
        InputKind::Keyboard => PopupInputKind::Keyboard,
    };
    Some((cap.seat, cap.serial, kind))
}

/// Registers (or clears) the wake callback invoked on the UI thread whenever `watch_display_queue`
/// drains new Wayland popup events for `host_id`.
#[doc(hidden)] pub fn set_host_waker(display_ptr: usize, host_id: u64, waker: Option<Rc<dyn Fn()>>) {
    let applied = CONTROLLERS
        .try_with(|cell| {
            let Ok(mut map) = cell.try_borrow_mut() else {
                return false;
            };
            if let Some(DisplaySlot::Live(controller)) = map.get_mut(&display_ptr) {
                match waker.as_ref() {
                    Some(w) => {
                        controller
                            .state
                            .wakers_by_host
                            .insert(host_id, Rc::clone(w));
                    }
                    None => {
                        controller.state.wakers_by_host.remove(&host_id);
                    }
                }
                true
            } else {
                false
            }
        })
        .unwrap_or(false);
    if !applied {
        PENDING_WAKERS
            .try_with(|map| {
                let mut map = map.borrow_mut();
                match waker {
                    Some(w) => {
                        register_shutdown();
                        map.insert((display_ptr, host_id), w);
                    }
                    None => {
                        map.remove(&(display_ptr, host_id));
                    }
                }
            })
            .ok();
    }
}

/// Drains pending events on `display_ptr` and invokes wakers for hosts that received new events
/// strictly after dropping the `CONTROLLERS` borrow.
#[doc(hidden)] pub fn drain_pending_and_wake(display_ptr: usize) {
    let wakers = CONTROLLERS
        .try_with(|cell| {
            let Ok(mut map) = cell.try_borrow_mut() else {
                return Vec::new();
            };
            match map.get_mut(&display_ptr) {
                Some(DisplaySlot::Live(c)) => c.drain_pending(),
                _ => Vec::new(),
            }
        })
        .unwrap_or_default();
    invoke_wakers(wakers);
}

/// Opens a Wayland `xdg_popup` with a real Rune-owned [`surface::PopupSurface`] attached before
/// `get_popup`, `xdg_popup.grab`, and initial `wl_surface.commit()`.
#[allow(unsafe_code, clippy::too_many_arguments)]
#[doc(hidden)] pub fn open_for_window(
    key: WirePopupKey,
    window: &Window,
    parent_popup: Option<PopupId>,
    placement: &PopupPlacement,
    scale_factor: f32,
    grab: Option<WireGrabRequest>,
    passive: bool,
    shadow_insets: f32,
) -> Result<OpenWireResult, PopupFallbackReason> {
    let _display_ptr = check_wayland_window(window)?;
    if !surface::has_surface_renderer() {
        return Err(PopupFallbackReason::NoSurfaceRenderer);
    }
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        window.wayland_display_ptr().ok_or(PopupFallbackReason::ParentNotAvailable)?,
    ));
    let (parent_xdg_surface, parent_geometry, parent_surface_id) = if parent_popup.is_none() {
        let xdg = window
            .xdg_surface()
            .ok_or(PopupFallbackReason::ParentNotAvailable)?;
        let geom = parent_window_geometry(window);
        let sid = wayland_ids(window).map(|(_, sid)| sid);
        (Some(xdg), geom, sid)
    } else {
        (None, None, None)
    };
    // SAFETY: `check_wayland_window` confirmed this thread owns `display`'s `wl_display`, `window`
    // is borrowed alive for this synchronous call, and `event_loop.rs` / `teardown.rs` mark dead
    // and shut down before `wl_display` disconnects.
    unsafe {
        open_raw_inner(
            display,
            RawOpenParams {
                key,
                parent_xdg_surface,
                parent_geometry,
                parent_popup,
                placement,
                scale_factor,
                grab,
                passive,
                shadow_insets,
            },
            None,
            parent_surface_id,
            SurfaceMode::Wgpu,
        )
    }
}

/// Opens a Wayland `xdg_popup` parented to a live `zwlr_layer_surface_v1` via
/// `xdg_surface.get_popup(None, ...)` followed by `zwlr_layer_surface_v1.get_popup`.
#[allow(unsafe_code, clippy::too_many_arguments)]
#[doc(hidden)] pub fn open_for_layer_surface(
    key: WirePopupKey,
    parent: rune_host::platform::layer_shell::role::LayerPopupParent,
    parent_popup: Option<PopupId>,
    placement: &PopupPlacement,
    scale_factor: f32,
    grab: Option<WireGrabRequest>,
    passive: bool,
    shadow_insets: f32,
) -> Result<OpenWireResult, PopupFallbackReason> {
    verify_display_thread(parent.display_ptr, true)?;
    if !surface::has_surface_renderer() {
        return Err(PopupFallbackReason::NoSurfaceRenderer);
    }
    let display_nn = NonNull::new(std::ptr::with_exposed_provenance_mut::<c_void>(parent.display_ptr))
        .ok_or(PopupFallbackReason::ParentNotAvailable)?;
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(display_nn));
    let (parent_layer_surface, parent_geometry, parent_surface_id) = if parent_popup.is_none() {
        let layer_nn = NonNull::new(std::ptr::with_exposed_provenance_mut::<c_void>(parent.layer_surface_ptr))
            .ok_or(PopupFallbackReason::ParentNotAvailable)?;
        let geom = ParentGeometry::zero_origin(parent.logical_size.0, parent.logical_size.1);
        (Some(layer_nn), Some(geom), Some(parent.surface_id))
    } else {
        (None, None, None)
    };
    // SAFETY: `verify_display_thread` confirmed this thread owns `display`'s `wl_display`, and
    // `LayerSurface::drop` clears the published `LayerPopupParent` slot and calls
    // `destroy_for_parent_surface` on this same UI thread before destroying the
    // `zwlr_layer_surface_v1` or `wl_surface`.
    unsafe {
        open_raw_inner(
            display,
            RawOpenParams {
                key,
                parent_xdg_surface: None,
                parent_geometry,
                parent_popup,
                placement,
                scale_factor,
                grab,
                passive,
                shadow_insets,
            },
            parent_layer_surface,
            parent_surface_id,
            SurfaceMode::Wgpu,
        )
    }
}

/// # Safety
/// - When `display` is `RawDisplayHandle::Wayland`, its `wl_display*` must be live and owned by
///   the calling thread, and [`mark_display_dead`] or [`shutdown`] must run before it closes.
/// - When `req.parent_popup` is `None` and `req.parent_xdg_surface` is `Some(ptr)`, `ptr` must
///   point to a live `xdg_surface` on `display` for the duration of this call.
#[allow(unsafe_code)]
#[doc(hidden)] pub unsafe fn open_raw_inner(
    display: RawDisplayHandle,
    req: RawOpenParams<'_>,
    parent_layer_surface: Option<NonNull<c_void>>,
    parent_surface_id: Option<u32>,
    surface_mode: SurfaceMode,
) -> Result<OpenWireResult, PopupFallbackReason> {
    let RawDisplayHandle::Wayland(wl_display) = display else {
        return Err(PopupFallbackReason::UnsupportedBackend);
    };
    let display_ptr = wl_display.display.as_ptr() as usize;
    verify_display_thread(display_ptr, false)?;
    let (result, wakers) = CONTROLLERS.with(|cell| {
        let mut map = cell.borrow_mut();
        let slot = map.entry(display_ptr).or_insert_with(|| {
            register_controller_teardown();
            // SAFETY: guaranteed by `open_raw_inner` caller contract.
            unsafe { DisplayPopups::open(display_ptr) }
        });
        match slot {
            DisplaySlot::Unsupported => (
                Err(PopupFallbackReason::MissingCompositorProtocol),
                Vec::new(),
            ),
            // SAFETY: guaranteed by `open_raw_inner` caller contract.
            DisplaySlot::Live(controller) => unsafe {
                controller.open_popup(req, parent_layer_surface, parent_surface_id, surface_mode)
            },
        }
    });
    invoke_wakers(wakers);
    result
}

/// Test-only raw socket entry point without a GPU surface (used by wire protocol tests).
///
/// # Safety
/// Same preconditions as `open_raw_inner`.
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unsafe_code)]
#[doc(hidden)] pub unsafe fn open_raw(
    display: RawDisplayHandle,
    req: RawOpenParams<'_>,
) -> Result<OpenWireResult, PopupFallbackReason> {
    // SAFETY: forwarded from caller.
    unsafe { open_raw_inner(display, req, None, None, SurfaceMode::NoneForWireTest) }
}

/// Test-only raw socket entry point with an injected spy [`PopupSurfaceFactory`].
///
/// # Safety
/// Same preconditions as `open_raw_inner`.
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unsafe_code)]
#[doc(hidden)] pub unsafe fn open_raw_with_surface(
    display: RawDisplayHandle,
    req: RawOpenParams<'_>,
    factory: PopupSurfaceFactory,
) -> Result<OpenWireResult, PopupFallbackReason> {
    // SAFETY: forwarded from caller.
    unsafe { open_raw_inner(display, req, None, None, SurfaceMode::Factory(factory)) }
}

#[doc(hidden)] pub fn commit_configured(
    display_ptr: usize,
    key: WirePopupKey,
    serial: u32,
    width: f32,
    height: f32,
    scale_factor: f32,
    rt: &mut RuntimeCore,
) -> Result<PresentOutcome, PopupFallbackReason> {
    with_live_controller(display_ptr, Err(PopupFallbackReason::BackendError), |c| {
        c.commit_configured(key, serial, width, height, scale_factor, rt)
    })
}

#[doc(hidden)] pub fn present_frame(
    display_ptr: usize,
    key: WirePopupKey,
    width: f32,
    height: f32,
    scale_factor: f32,
    rt: &mut RuntimeCore,
) -> Result<PresentOutcome, PopupFallbackReason> {
    with_live_controller(display_ptr, Err(PopupFallbackReason::BackendError), |c| {
        c.present_frame(key, width, height, scale_factor, rt)
    })
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn ack_configure(
    display_ptr: usize,
    key: WirePopupKey,
    serial: u32,
    width: f32,
    height: f32,
) {
    try_with_live_controller(display_ptr, |c| {
        c.ack_configure(key, serial, width, height);
    });
}

#[doc(hidden)] pub fn reposition(
    display_ptr: usize,
    key: WirePopupKey,
    placement: &PopupPlacement,
    scale_factor: f32,
    token: u32,
    root_window_geometry: Option<ParentGeometry>,
) -> Result<(), PopupFallbackReason> {
    with_live_controller(display_ptr, Err(PopupFallbackReason::BackendError), |c| {
        c.reposition(key, placement, scale_factor, token, root_window_geometry)
    })
}

#[doc(hidden)] pub fn set_buffer_scale(
    display_ptr: usize,
    key: WirePopupKey,
    scale_factor: f32,
) -> Result<(), PopupFallbackReason> {
    with_live_controller(display_ptr, Ok(()), |c| {
        c.set_buffer_scale(key, scale_factor)
    })
}

#[doc(hidden)] pub fn destroy_popup(display_ptr: usize, key: WirePopupKey) {
    let (dropped_watch, wakers) =
        try_with_live_controller(display_ptr, |c| c.destroy_popup(key)).unwrap_or_default();
    drop(dropped_watch);
    invoke_wakers(wakers);
}

/// True when `key` currently has an in-flight `wl_surface.frame` callback awaiting
/// `wl_callback.done` on `display_ptr`.
#[doc(hidden)] pub fn is_frame_pending(display_ptr: usize, key: WirePopupKey) -> bool {
    try_with_live_controller(display_ptr, |c| {
        !c.dead
            && c.state
                .staged
                .get(&key)
                .is_some_and(|s| !s.frame_state.ready())
    })
    .unwrap_or(false)
}

/// Returns the effective logical shadow bleed (in points) for live popup `key`, or `None` when
/// `key` is not tracked on `display_ptr`.
#[doc(hidden)] pub fn effective_shadow_insets(display_ptr: usize, key: WirePopupKey) -> Option<f32> {
    try_with_live_controller(display_ptr, |c| {
        c.state.staged.get(&key).map(|s| s.shadow_insets as f32)
    })
    .flatten()
}

#[doc(hidden)] pub enum ParentEventKind {
    FocusLost,
    Key {
        raw_key: Option<u32>,
        pressed: bool,
        repeat: bool,
    },
    ImeText,
}

#[doc(hidden)] pub fn classify_parent_event(event: &winit::event::WindowEvent) -> Option<ParentEventKind> {
    use winit::event::{ElementState, Ime, WindowEvent};
    use winit::platform::scancode::PhysicalKeyExtScancode;

    match event {
        WindowEvent::Focused(false) | WindowEvent::Destroyed => Some(ParentEventKind::FocusLost),
        WindowEvent::KeyboardInput {
            event: key_ev,
            is_synthetic: false,
            ..
        } => Some(ParentEventKind::Key {
            raw_key: key_ev.physical_key.to_scancode(),
            pressed: key_ev.state == ElementState::Pressed,
            repeat: key_ev.repeat,
        }),
        WindowEvent::Ime(Ime::Preedit(..) | Ime::Commit(..)) => Some(ParentEventKind::ImeText),
        _ => None,
    }
}

#[doc(hidden)] pub fn consume_parent_event_on_state(
    state: &mut dispatch::QueueState,
    surface_id: u32,
    kind: ParentEventKind,
) -> bool {
    match kind {
        ParentEventKind::FocusLost => {
            state.key_suppressor.clear_surface(surface_id);
            false
        }
        ParentEventKind::Key {
            raw_key,
            pressed,
            repeat,
        } => {
            let all_routed = state.all_focused_seats_routed(surface_id);
            state.key_suppressor.consume_parent_key(
                surface_id,
                raw_key,
                pressed,
                repeat,
                all_routed,
            )
        }
        ParentEventKind::ImeText => state.all_focused_seats_routed(surface_id),
    }
}

#[doc(hidden)] pub fn consume_parent_event_inner(display_ptr: usize, surface_id: u32, kind: ParentEventKind) -> bool {
    let (consumed, wakers) = CONTROLLERS
        .try_with(|cell| {
            let Ok(mut map) = cell.try_borrow_mut() else {
                return (false, Vec::new());
            };
            let Some(DisplaySlot::Live(controller)) = map.get_mut(&display_ptr) else {
                return (false, Vec::new());
            };
            if controller.popups.is_empty() && !controller.state.key_suppressor.has_active() {
                return (false, Vec::new());
            }
            let wakers = if controller.has_pending() {
                controller.drain_pending()
            } else {
                Vec::new()
            };
            let consumed = consume_parent_event_on_state(&mut controller.state, surface_id, kind);
            (consumed, wakers)
        })
        .unwrap_or((false, Vec::new()));
    invoke_wakers(wakers);
    consumed
}

/// Returns `true` when a grabbing Wayland `xdg_popup` on `window`'s display consumed `event`
/// via parent-surface keyboard routing (for example on Hyprland), so the parent window must drop
/// it instead of double-delivering keys or IME text.
///
/// O(1) when no popups are live and no suppressed keys are active; when unread popup events are
/// buffered by winit, drains them first and invokes host wakers strictly after releasing the
/// `CONTROLLERS` borrow.
#[doc(hidden)] pub fn consumes_parent_window_event(
    window: &Window,
    event: &winit::event::WindowEvent,
) -> bool {
    if !has_any_controller() {
        return false;
    }
    let Some(kind) = classify_parent_event(event) else {
        return false;
    };
    let Some((display_ptr, surface_id)) = wayland_ids(window) else {
        return false;
    };
    consume_parent_event_inner(display_ptr, surface_id, kind)
}

/// Destroys all live Wayland `xdg_popup`s rooted at `(display_ptr, surface_id)` in strict
/// topmost-first order before the parent surface is destroyed.
#[doc(hidden)] pub fn destroy_for_parent_surface(display_ptr: usize, surface_id: u32) {
    if !has_any_controller() {
        return;
    }
    let (dropped_watch, wakers) = try_with_live_controller(display_ptr, |c| {
        c.destroy_for_parent_surface(surface_id)
    })
    .unwrap_or((None, Vec::new()));
    drop(dropped_watch);
    invoke_wakers(wakers);
}

/// Destroys all live Wayland `xdg_popup`s rooted at `window` in strict topmost-first order before
/// `window`'s `xdg_toplevel` / `xdg_surface` is destroyed.
#[doc(hidden)] pub fn destroy_for_parent_window(window: &Window) {
    if !has_any_controller() {
        return;
    }
    let Some((display_ptr, surface_id)) = wayland_ids(window) else {
        return;
    };
    destroy_for_parent_surface(display_ptr, surface_id);
}

#[doc(hidden)] pub fn drain_events(display_ptr: usize, host_id: u64) -> Vec<WirePopupEvent> {
    let (events, wakers) =
        try_with_live_controller(display_ptr, |c| c.drain_for_host(host_id)).unwrap_or_default();
    invoke_wakers(wakers);
    events
}

/// Drops any queued events and waker retained for a dropped or rebound `PopupHost` instance.
#[doc(hidden)] pub fn forget_host(display_ptr: usize, host_id: u64) {
    PENDING_WAKERS
        .try_with(|map| {
            map.borrow_mut().remove(&(display_ptr, host_id));
        })
        .ok();
    try_with_live_controller(display_ptr, |controller| {
        controller.state.events_by_host.remove(&host_id);
        controller.state.active_hosts.remove(&host_id);
        controller.state.wakers_by_host.remove(&host_id);
    });
}

/// Marks the popup controller for `display_ptr` dead and immediately abandons every live popup's
/// GPU surface so neither `PopupSurface` nor `DisplayPopups::drop` touches a freed `wl_display`.
#[doc(hidden)] pub fn mark_display_dead(display_ptr: usize) {
    unregister_display_thread(display_ptr);
    if !has_any_controller() {
        return;
    }
    mark_controllers_dead_cold(display_ptr);
}

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn mark_controllers_dead_cold(display_ptr: usize) {
    let dropped_watch = try_with_live_controller(display_ptr, DisplayPopups::mark_dead).flatten();
    drop(dropped_watch);
}

/// Tears down all cached per-display Wayland popup controllers strictly before winit closes
/// `wl_display`.
#[doc(hidden)] pub fn shutdown() {
    PENDING_WAKERS
        .try_with(|map| {
            if let Ok(mut map) = map.try_borrow_mut() {
                map.clear();
            }
        })
        .ok();
    if !has_any_controller() {
        return;
    }
    let drained = CONTROLLERS
        .try_with(|cell| cell.try_borrow_mut().map(|mut m| std::mem::take(&mut *m)).unwrap_or_default())
        .unwrap_or_default();
    for &ptr in drained.keys() {
        unregister_display_thread(ptr);
    }
    drop(drained);
}
