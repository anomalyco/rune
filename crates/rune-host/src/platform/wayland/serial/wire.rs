//! Safe delegation shim forwarding Wayland serial queries directly to `rune-window`'s primary
//! `WaylandState` serial tracker (zero foreign `wl_display` queues, zero duplicate seat bindings).

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::hash_map::Entry;

use rune_core::fx::FxHashMap;
use rune_wayland::backend::ObjectId;
use rune_wayland::Proxy;
use winit::platform::wayland::{
    self as rw_wayland, WaylandCapturedSerial, WaylandSerialKind, WindowExtWayland,
};

#[cfg(any(test, feature = "test-hooks"))]
use super::SerialEvent;
use super::{CapturedSerial, InputKind};
use crate::platform::wayland::activation::InputContext;
use crate::platform::wayland::drop::machine::SurfaceId;

struct DisplaySurfaceState {
    live_surfaces: FxHashMap<SurfaceId, (ObjectId, usize)>,
    focused_surface: Option<SurfaceId>,
    refs: usize,
}

impl DisplaySurfaceState {
    fn new() -> Self {
        Self {
            live_surfaces: FxHashMap::default(),
            focused_surface: None,
            refs: 0,
        }
    }
}

static HAS_SURFACES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[inline(always)]
fn has_any_surface() -> bool {
    HAS_SURFACES.load(std::sync::atomic::Ordering::Acquire)
}

fn register_teardown() {
    HAS_SURFACES.store(true, std::sync::atomic::Ordering::Release);
    crate::platform::wayland::teardown::register_display_dead_hook(
        crate::platform::wayland::teardown::DisplayDeadSlot::Serial,
        mark_display_dead,
    );
    crate::platform::wayland::teardown::register_shutdown_hook(
        crate::platform::wayland::teardown::ShutdownSlot::Serial,
        shutdown,
    );
}

thread_local! {
    /// Per-display surface/focus bookkeeping for `latest_activation_input` and `SerialGuard`
    /// refcounting (zero Wayland sockets or queues).
    static SURFACES: RefCell<FxHashMap<usize, DisplaySurfaceState>> = RefCell::new(FxHashMap::default());
}

fn convert_serial(cap: WaylandCapturedSerial) -> CapturedSerial {
    let kind = match cap.kind {
        WaylandSerialKind::Pointer => InputKind::Pointer,
        WaylandSerialKind::Touch => InputKind::Touch,
        WaylandSerialKind::Keyboard => InputKind::Keyboard,
    };
    CapturedSerial { seat: cap.seat, serial: cap.serial, kind }
}

/// Lightweight RAII guard tracking live Wayland window surface IDs while at least one subsystem
/// needs seat input serials or requesting `wl_surface` identities.
#[doc(hidden)] pub struct SerialGuard {
    display: usize,
    surface: Option<SurfaceId>,
}

impl Drop for SerialGuard {
    fn drop(&mut self) {
        SURFACES
            .try_with(|map| {
                let Ok(mut map) = map.try_borrow_mut() else { return };
                let remove = if let Some(entry) = map.get_mut(&self.display) {
                    if let Some(surface_id) = self.surface {
                        let drop_surface = if let Some((_, count)) = entry.live_surfaces.get_mut(&surface_id) {
                            *count = count.saturating_sub(1);
                            *count == 0
                        } else {
                            false
                        };
                        if drop_surface {
                            entry.live_surfaces.remove(&surface_id);
                            if entry.focused_surface == Some(surface_id) {
                                entry.focused_surface = None;
                            }
                            rw_wayland::note_surface_destroyed(self.display, surface_id);
                        }
                    }
                    entry.refs = entry.refs.saturating_sub(1);
                    entry.refs == 0
                } else {
                    false
                };
                if remove {
                    map.remove(&self.display);
                    #[cfg(any(test, feature = "test-hooks"))]
                    rw_wayland::clear_test_serial_display(self.display);
                }
            })
            .ok();
    }
}

/// Registers `window`'s live `wl_surface` on `window`'s `wl_display` without opening any foreign
/// Wayland queue. Returns `None` off Wayland.
#[doc(hidden)] pub fn attach_window(window: &winit::window::Window) -> Option<SerialGuard> {
    let display_ptr = window.wayland_display_ptr()?.as_ptr() as usize;
    let surface = window.wayland_surface()?;
    let surface_obj_id = surface.id();
    let surface_id = surface_obj_id.protocol_id();
    register_teardown();
    SURFACES.with(|map| {
        let mut map = map.borrow_mut();
        let entry = match map.entry(display_ptr) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => e.insert(DisplaySurfaceState::new()),
        };
        entry.refs += 1;
        entry
            .live_surfaces
            .entry(surface_id)
            .and_modify(|(obj, count)| {
                *obj = surface_obj_id.clone();
                *count += 1;
            })
            .or_insert((surface_obj_id, 1));
        Some(SerialGuard { display: display_ptr, surface: Some(surface_id) })
    })
}

/// Registers a guard for `display_ptr` without opening any foreign Wayland queue.
#[doc(hidden)] pub fn attach(display_ptr: usize) -> Option<SerialGuard> {
    if display_ptr == 0 {
        return None;
    }
    register_teardown();
    SURFACES.with(|map| {
        let mut map = map.borrow_mut();
        let entry = map.entry(display_ptr).or_insert_with(DisplaySurfaceState::new);
        entry.refs += 1;
        Some(SerialGuard { display: display_ptr, surface: None })
    })
}

/// Tracks `window`'s focused surface locally for `latest_activation_input`.
///
/// Keyboard serial invalidation happens synchronously in Wayland protocol dispatch order inside
/// `WaylandState` (`wl_keyboard::leave` / `wl_keyboard::enter`), never from delayed
/// `WindowEvent::Focused(false)` callbacks that could clobber newer serials.
#[doc(hidden)] pub fn note_window_focus(window: &winit::window::Window, focused: bool) {
    let Some(display_ptr) = window.wayland_display_ptr().map(|p| p.as_ptr() as usize) else {
        return;
    };
    let Some(surface_id) = window.wayland_surface_protocol_id() else {
        return;
    };
    SURFACES
        .try_with(|map| {
            let mut map = map.borrow_mut();
            let Some(entry) = map.get_mut(&display_ptr) else { return };
            if focused {
                if entry.live_surfaces.contains_key(&surface_id) {
                    entry.focused_surface = Some(surface_id);
                }
            } else if entry.focused_surface == Some(surface_id) {
                entry.focused_surface = None;
            }
        })
        .ok();
}

/// Returns `true` when at least one serial guard is active on this thread.
#[inline]
#[doc(hidden)] pub fn has_listeners() -> bool {
    has_any_surface() && SURFACES.try_with(|map| !map.borrow().is_empty()).unwrap_or(false)
}

/// Zero-cost compatibility no-op: serials are recorded synchronously on `rune-window`'s primary
/// Wayland queue so no manual drain is needed.
#[inline]
#[allow(dead_code)]
#[doc(hidden)] pub fn drain_window(_window: &winit::window::Window) {}

/// Zero-cost compatibility no-op: serials are recorded synchronously on `rune-window`'s primary
/// Wayland queue so no manual drain is needed.
#[inline]
#[allow(dead_code)]
#[doc(hidden)] pub fn drain_all() {}

/// Zero-cost compatibility no-op: serials are recorded synchronously on `rune-window`'s primary
/// Wayland queue so no manual drain is needed.
#[inline]
#[allow(dead_code)]
#[doc(hidden)] pub fn drain_display(_display_ptr: usize) {}

/// Drives `rune-window`'s primary `WaylandSerialTracker` directly for mock-compositor tests that
/// do not construct a `WaylandEventLoop`.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn test_record_event(display_ptr: usize, event: SerialEvent) {
    use rw_wayland::WaylandSerialEvent as Ev;
    register_teardown();
    match event {
        SerialEvent::SeatAdded { seat } => {
            rw_wayland::record_test_serial_event(display_ptr, Ev::SeatAdded { seat });
        }
        SerialEvent::SeatRemoved { seat } => {
            rw_wayland::record_test_serial_event(display_ptr, Ev::SeatRemoved { seat });
        }
        SerialEvent::Capabilities { seat, pointer, touch, keyboard } => {
            if !pointer {
                rw_wayland::record_test_serial_event(display_ptr, Ev::PointerRemoved { seat });
            }
            if !touch {
                rw_wayland::record_test_serial_event(display_ptr, Ev::TouchRemoved { seat });
            }
            if !keyboard {
                rw_wayland::record_test_serial_event(display_ptr, Ev::KeyboardRemoved { seat });
            }
        }
        SerialEvent::PointerEnter { seat, surface } => {
            rw_wayland::record_test_serial_event(display_ptr, Ev::PointerEnter { seat, surface });
        }
        SerialEvent::PointerLeave { seat, surface } => {
            rw_wayland::record_test_serial_event(display_ptr, Ev::PointerLeave { seat, surface });
        }
        SerialEvent::PointerButton { seat, serial, pressed } => {
            rw_wayland::record_test_serial_event(
                display_ptr,
                Ev::PointerButton { seat, serial, pressed },
            );
        }
        SerialEvent::TouchDown { seat, surface, id: _, serial } => {
            rw_wayland::record_test_serial_event(
                display_ptr,
                Ev::TouchDown { seat, surface, serial },
            );
        }
        SerialEvent::TouchUp { .. } | SerialEvent::TouchCancel { .. } => {}
        SerialEvent::KeyboardEnter { seat, surface } => {
            rw_wayland::record_test_serial_event(display_ptr, Ev::KeyboardEnter { seat, surface });
        }
        SerialEvent::KeyboardLeave { seat, surface } => {
            rw_wayland::record_test_serial_event(display_ptr, Ev::KeyboardLeave { seat, surface });
        }
        SerialEvent::KeyboardKey { seat, serial, pressed } => {
            rw_wayland::record_test_serial_event(
                display_ptr,
                Ev::KeyboardKey { seat, serial, pressed },
            );
        }
        SerialEvent::WindowFocusLost { .. } => {}
        SerialEvent::SurfaceDestroyed { surface } => {
            rw_wayland::record_test_serial_event(display_ptr, Ev::SurfaceDestroyed { surface });
        }
    }
}

/// Returns the latest pointer-press or touch-down serial matching `surface` from `rune-window`'s
/// primary serial tracker.
#[doc(hidden)] pub fn latest_press(display_ptr: usize, surface: SurfaceId) -> Option<CapturedSerial> {
    rw_wayland::latest_press_serial(display_ptr, surface).map(convert_serial)
}

/// Returns the latest pointer, touch, or keyboard press serial strictly matching `surface` for
/// `xdg_popup.grab` from `rune-window`'s primary serial tracker.
#[doc(hidden)] pub fn latest_popup_grab(display_ptr: usize, surface: SurfaceId) -> Option<CapturedSerial> {
    rw_wayland::latest_popup_grab_serial(display_ptr, surface).map(convert_serial)
}

/// Returns the latest pointer, touch, or keyboard serial across all seats from `rune-window`'s
/// primary serial tracker.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[doc(hidden)] pub fn latest_input(display_ptr: usize) -> Option<CapturedSerial> {
    rw_wayland::latest_input_serial(display_ptr).map(convert_serial)
}

/// Returns the latest pointer, touch, or keyboard press/down serial across all seats (falling back
/// to the latest input serial when no press is recorded) for selection requests.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[doc(hidden)] pub fn latest_selection(display_ptr: usize) -> Option<CapturedSerial> {
    rw_wayland::latest_selection_serial(display_ptr).map(convert_serial)
}

/// Returns the latest input serial together with a live requesting `wl_surface` `ObjectId` for
/// `xdg_activation_v1`.
#[doc(hidden)] pub fn latest_activation_input(
    window: &winit::window::Window,
) -> Option<(InputContext, Option<ObjectId>)> {
    let display_ptr = window.wayland_display_ptr()?.as_ptr() as usize;
    let cap = rw_wayland::latest_input_serial(display_ptr)?;
    let input = InputContext {
        seat: cap.seat,
        serial: cap.serial,
        source_surface: cap.source_surface,
    };
    let source_obj = SURFACES
        .try_with(|map| {
            let map = map.borrow();
            let entry = map.get(&display_ptr)?;
            input
                .source_surface
                .and_then(|sid| entry.live_surfaces.get(&sid))
                .or_else(|| {
                    entry
                        .focused_surface
                        .and_then(|sid| entry.live_surfaces.get(&sid))
                })
                .map(|(obj, _)| obj.clone())
        })
        .ok()
        .flatten();
    Some((input, source_obj))
}

/// Drops per-display surface bookkeeping for `display_ptr` on display teardown.
#[doc(hidden)] pub fn mark_display_dead(display_ptr: usize) {
    if has_any_surface() {
        SURFACES
            .try_with(|map| {
                if let Ok(mut map) = map.try_borrow_mut() {
                    map.remove(&display_ptr);
                }
            })
            .ok();
    }
    #[cfg(any(test, feature = "test-hooks"))]
    rw_wayland::clear_test_serial_display(display_ptr);
}

/// Clears all remaining per-display surface bookkeeping on event-loop exit.
#[doc(hidden)] pub fn shutdown() {
    if !has_any_surface() {
        return;
    }
    #[cfg(any(test, feature = "test-hooks"))]
    let keys: Vec<usize> = SURFACES
        .try_with(|map| {
            map.try_borrow_mut()
                .map(|mut m| m.drain().map(|(k, _)| k).collect())
                .unwrap_or_default()
        })
        .unwrap_or_default();
    #[cfg(any(test, feature = "test-hooks"))]
    for key in keys {
        rw_wayland::clear_test_serial_display(key);
    }
    #[cfg(not(any(test, feature = "test-hooks")))]
    SURFACES
        .try_with(|map| {
            if let Ok(mut map) = map.try_borrow_mut() {
                map.clear();
            }
        })
        .ok();
}