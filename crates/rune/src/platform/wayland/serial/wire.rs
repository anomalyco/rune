use std::cell::RefCell;
use std::collections::hash_map::Entry;

use rustc_hash::FxHashMap;
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, Capability, WlSeat};
use wayland_client::protocol::wl_touch::{self, WlTouch};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};

use super::{CapturedSerial, SerialEffect, SerialEvent, SerialState, step};
use crate::platform::wayland::activation::InputContext;
use crate::platform::wayland::drain_queue;
use crate::platform::wayland::drop::machine::SurfaceId;
use crate::platform::wayland::drop::watch::{
    destroy_globals, seat_globals, wayland_ids, wayland_surface_id,
};

thread_local! {
    /// One unwatched serial listener per `wl_display`, ref-counted by active guards.
    static LISTENERS: RefCell<FxHashMap<usize, SerialListener>> = RefCell::new(FxHashMap::default());
}

/// RAII guard keeping the per-display serial listener alive while at least one subsystem
/// (e.g. `drag_out`, primary selection, or window self-activation) needs seat input serials.
pub(crate) struct SerialGuard {
    display: usize,
    surface: Option<SurfaceId>,
}

impl Drop for SerialGuard {
    fn drop(&mut self) {
        let removed = LISTENERS.try_with(|map| {
            let Ok(mut map) = map.try_borrow_mut() else { return None };
            let remove = if let Some(listener) = map.get_mut(&self.display) {
                if let Some(surface_id) = self.surface {
                    let drop_surface = if let Some((_, count)) = listener.live_surfaces.get_mut(&surface_id) {
                        *count = count.saturating_sub(1);
                        *count == 0
                    } else {
                        false
                    };
                    if drop_surface {
                        listener.live_surfaces.remove(&surface_id);
                        if listener.focused_surface == Some(surface_id) {
                            listener.focused_surface = None;
                        }
                        let _ = step(&mut listener.state.tracker, SerialEvent::SurfaceDestroyed { surface: surface_id });
                    }
                }
                listener.refs = listener.refs.saturating_sub(1);
                listener.refs == 0
            } else {
                false
            };
            if remove { map.remove(&self.display) } else { None }
        }).ok().flatten();
        drop(removed);
    }
}

/// Ensures the unwatched serial listener exists for `window`'s `wl_display`, registers
/// `window`'s live `wl_surface` (dropped strictly before `window`), and increments its ref
/// count. Returns `None` off Wayland or if registry initialization fails.
pub(crate) fn attach_window(window: &winit::window::Window) -> Option<SerialGuard> {
    let (display_ptr, surface_id, surface_obj_id) = wayland_surface_id(window)?;
    LISTENERS.with(|map| {
        let mut map = map.borrow_mut();
        let listener = match map.entry(display_ptr) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(SerialListener::new(display_ptr as *mut std::ffi::c_void)?),
        };
        listener.refs += 1;
        listener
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

/// Ensures the unwatched serial listener exists for `display_ptr` and increments its ref
/// count. Returns `None` if registry initialization fails.
pub(crate) fn attach(display_ptr: usize) -> Option<SerialGuard> {
    LISTENERS.with(|map| {
        let mut map = map.borrow_mut();
        let listener = match map.entry(display_ptr) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(SerialListener::new(display_ptr as *mut std::ffi::c_void)?),
        };
        listener.refs += 1;
        Some(SerialGuard { display: display_ptr, surface: None })
    })
}

/// Records winit's latest window-focus transition for a registered Wayland surface so
/// self-activation still knows the focused requesting surface even if a compositor does not
/// re-emit `wl_keyboard.enter` when binding the secondary `wl_keyboard`.
pub(crate) fn note_window_focus(window: &winit::window::Window, focused: bool) {
    let Some((display_ptr, surface_id)) = wayland_ids(window) else { return };
    LISTENERS.try_with(|map| {
        let mut map = map.borrow_mut();
        let Some(listener) = map.get_mut(&display_ptr) else { return };
        if focused {
            if listener.live_surfaces.contains_key(&surface_id) {
                listener.focused_surface = Some(surface_id);
            }
        } else {
            if listener.focused_surface == Some(surface_id) {
                listener.focused_surface = None;
            }
            let _ = step(&mut listener.state.tracker, SerialEvent::WindowFocusLost { surface: surface_id });
        }
    }).ok();
}

/// Returns `true` when at least one unwatched serial listener is attached on this thread.
pub(crate) fn has_listeners() -> bool {
    LISTENERS.try_with(|map| !map.borrow().is_empty()).unwrap_or(false)
}

/// Syscall-free check for whether the unwatched serial queue for `display_ptr` still holds
/// already-read events waiting for `dispatch_pending`.
#[cfg(test)]
pub(crate) fn has_pending_events(display_ptr: usize) -> bool {
    LISTENERS.try_with(|map| {
        map.borrow()
            .get(&display_ptr)
            .is_some_and(|listener| listener.queue.prepare_read().is_none())
    }).unwrap_or(false)
}

/// Non-blocking drain of the unwatched serial event queue for `window`'s display.
pub(crate) fn drain_window(window: &winit::window::Window) {
    let Some((display_ptr, _)) = wayland_ids(window) else { return };
    drain_display(display_ptr);
}

/// Non-blocking drain of all active unwatched serial event queues on this thread.
pub(crate) fn drain_all() {
    LISTENERS.try_with(|map| {
        for listener in map.borrow_mut().values_mut() {
            listener.drain_pending();
        }
    }).ok();
}

/// Non-blocking drain of the unwatched serial event queue for `display_ptr`.
pub(crate) fn drain_display(display_ptr: usize) {
    LISTENERS.try_with(|map| {
        let mut map = map.borrow_mut();
        if let Some(listener) = map.get_mut(&display_ptr) {
            listener.drain_pending();
        }
    }).ok();
}

/// Dispatches already-read events sitting in the private serial queue (non-blocking
/// `dispatch_pending`, never reading the socket or blocking) and returns the latest press or
/// touch-down serial for `surface`.
pub(crate) fn latest_press(display_ptr: usize, surface: SurfaceId) -> Option<CapturedSerial> {
    LISTENERS.try_with(|map| {
        let mut map = map.borrow_mut();
        let listener = map.get_mut(&display_ptr)?;
        listener.drain_pending();
        listener.state.tracker.latest_for_surface(surface)
    }).ok().flatten()
}

/// Dispatches already-read events sitting in the private serial queue (non-blocking
/// `dispatch_pending`) and returns the latest press/down serial (pointer button press, touch-down,
/// or keyboard key press) strictly scoped to `surface`, for `xdg_popup.grab`.
pub(crate) fn latest_popup_grab(display_ptr: usize, surface: SurfaceId) -> Option<CapturedSerial> {
    LISTENERS
        .try_with(|map| {
            let mut map = map.borrow_mut();
            let listener = map.get_mut(&display_ptr)?;
            listener.drain_pending();
            listener.state.tracker.latest_popup_grab_for_surface(surface)
        })
        .ok()
        .flatten()
}

/// Dispatches already-read events sitting in the private serial queue (non-blocking
/// `dispatch_pending`) and returns the latest pointer, keyboard, or touch serial.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn latest_input(display_ptr: usize) -> Option<CapturedSerial> {
    LISTENERS.try_with(|map| {
        let mut map = map.borrow_mut();
        let listener = map.get_mut(&display_ptr)?;
        listener.drain_pending();
        listener.state.tracker.latest_input()
    }).ok().flatten()
}

/// Dispatches already-read events sitting in the private serial queue (non-blocking
/// `dispatch_pending`) and returns the latest pointer, keyboard, or touch serial together
/// with a guaranteed-live requesting `wl_surface` `ObjectId` when the triggering or focused
/// window is still open on this display.
pub(crate) fn latest_activation_input(
    window: &winit::window::Window,
) -> Option<(InputContext, Option<ObjectId>)> {
    let (display_ptr, _) = wayland_ids(window)?;
    LISTENERS.try_with(|map| {
        let mut map = map.borrow_mut();
        let listener = map.get_mut(&display_ptr)?;
        listener.drain_pending();
        let input = listener.state.tracker.latest_activation_input()?;
        let source_obj = input
            .source_surface
            .and_then(|sid| listener.live_surfaces.get(&sid))
            .or_else(|| {
                listener
                    .focused_surface
                    .and_then(|sid| listener.live_surfaces.get(&sid))
            })
            .map(|(obj, _)| obj.clone());
        Some((input, source_obj))
    })
    .ok()
    .flatten()
}

/// Marks the serial listener for `display_ptr` dead so `Drop` skips `libwayland-client` teardown
/// after a fatal display error or once winit has closed `wl_display`.
pub(crate) fn mark_display_dead(display_ptr: usize) {
    LISTENERS.try_with(|map| {
        if let Ok(mut map) = map.try_borrow_mut()
            && let Some(listener) = map.get_mut(&display_ptr)
        {
            listener.dead = true;
        }
    }).ok();
}

/// Tears down all remaining serial listeners on event-loop exit.
pub(crate) fn shutdown() {
    let drained = LISTENERS
        .try_with(|map| map.try_borrow_mut().map(|mut m| std::mem::take(&mut *m)).unwrap_or_default())
        .unwrap_or_default();
    drop(drained);
}

struct SeatProxies {
    seat: WlSeat,
    pointer: Option<WlPointer>,
    touch: Option<WlTouch>,
    keyboard: Option<WlKeyboard>,
}

struct QueueState {
    seats: FxHashMap<u32, SeatProxies>,
    tracker: SerialState,
    needs_flush: bool,
    tearing_down: bool,
}

impl QueueState {
    fn new() -> Self {
        Self {
            seats: FxHashMap::default(),
            tracker: SerialState::default(),
            needs_flush: false,
            tearing_down: false,
        }
    }

    fn bind_seat(&mut self, registry: &WlRegistry, qh: &QueueHandle<Self>, name: u32, version: u32) {
        if self.tearing_down {
            return;
        }
        let Entry::Vacant(entry) = self.seats.entry(name) else {
            return;
        };
        let seat = registry.bind::<WlSeat, _, _>(name, version.min(5), qh, name);
        entry.insert(SeatProxies { seat, pointer: None, touch: None, keyboard: None });
        let _ = step(&mut self.tracker, SerialEvent::SeatAdded { seat: name });
        self.needs_flush = true;
    }

    fn apply_effects(&mut self, effects: Vec<SerialEffect>, conn: &Connection, qh: &QueueHandle<Self>) {
        let backend = conn.backend();
        for effect in effects {
            match effect {
                SerialEffect::GetPointer { seat } => {
                    if !self.tearing_down && let Some(p) = self.seats.get_mut(&seat) && p.pointer.is_none() {
                        p.pointer = Some(p.seat.get_pointer(qh, seat));
                        self.needs_flush = true;
                    }
                }
                SerialEffect::ReleasePointer { seat } => {
                    if let Some(p) = self.seats.get_mut(&seat) && let Some(ptr) = p.pointer.take() {
                        if ptr.version() >= 3 {
                            ptr.release();
                        } else {
                            backend.destroy_object(&ptr.id()).ok();
                        }
                        self.needs_flush = true;
                    }
                }
                SerialEffect::GetTouch { seat } => {
                    if !self.tearing_down && let Some(p) = self.seats.get_mut(&seat) && p.touch.is_none() {
                        p.touch = Some(p.seat.get_touch(qh, seat));
                        self.needs_flush = true;
                    }
                }
                SerialEffect::ReleaseTouch { seat } => {
                    if let Some(p) = self.seats.get_mut(&seat) && let Some(t) = p.touch.take() {
                        if t.version() >= 3 {
                            t.release();
                        } else {
                            backend.destroy_object(&t.id()).ok();
                        }
                        self.needs_flush = true;
                    }
                }
                SerialEffect::GetKeyboard { seat } => {
                    if !self.tearing_down && let Some(p) = self.seats.get_mut(&seat) && p.keyboard.is_none() {
                        p.keyboard = Some(p.seat.get_keyboard(qh, seat));
                        self.needs_flush = true;
                    }
                }
                SerialEffect::ReleaseKeyboard { seat } => {
                    if let Some(p) = self.seats.get_mut(&seat) && let Some(kb) = p.keyboard.take() {
                        if kb.version() >= 3 {
                            kb.release();
                        } else {
                            backend.destroy_object(&kb.id()).ok();
                        }
                        self.needs_flush = true;
                    }
                }
            }
        }
    }

    fn remove_seat(&mut self, name: u32, conn: &Connection, qh: &QueueHandle<Self>) {
        let effects = step(&mut self.tracker, SerialEvent::SeatRemoved { seat: name });
        self.apply_effects(effects, conn, qh);
        if let Some(proxies) = self.seats.remove(&name) {
            let backend = conn.backend();
            if let Some(ptr) = proxies.pointer {
                if ptr.version() >= 3 { ptr.release(); } else { backend.destroy_object(&ptr.id()).ok(); }
            }
            if let Some(touch) = proxies.touch {
                if touch.version() >= 3 { touch.release(); } else { backend.destroy_object(&touch.id()).ok(); }
            }
            if let Some(kb) = proxies.keyboard {
                if kb.version() >= 3 { kb.release(); } else { backend.destroy_object(&kb.id()).ok(); }
            }
            if proxies.seat.version() >= 5 {
                proxies.seat.release();
            } else {
                backend.destroy_object(&proxies.seat.id()).ok();
            }
            self.needs_flush = true;
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for QueueState {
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
                if interface == WlSeat::interface().name =>
            {
                state.bind_seat(registry, qh, name, version);
            }
            wl_registry::Event::GlobalRemove { name } => {
                state.remove_seat(name, conn, qh);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlSeat, u32> for QueueState {
    fn event(
        state: &mut Self,
        _: &WlSeat,
        event: wl_seat::Event,
        seat_name: &u32,
        conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if state.tearing_down {
            return;
        }
        if let wl_seat::Event::Capabilities { capabilities: WEnum::Value(caps) } = event {
            let effects = step(&mut state.tracker, SerialEvent::Capabilities {
                seat: *seat_name,
                pointer: caps.contains(Capability::Pointer),
                touch: caps.contains(Capability::Touch),
                keyboard: caps.contains(Capability::Keyboard),
            });
            state.apply_effects(effects, conn, qh);
        }
    }
}

impl Dispatch<WlPointer, u32> for QueueState {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        seat_name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.tearing_down {
            return;
        }
        let seat = *seat_name;
        match event {
            wl_pointer::Event::Enter { surface, .. } => {
                let _ = step(&mut state.tracker, SerialEvent::PointerEnter {
                    seat,
                    surface: surface.id().protocol_id(),
                });
            }
            wl_pointer::Event::Leave { surface, .. } => {
                let _ = step(&mut state.tracker, SerialEvent::PointerLeave {
                    seat,
                    surface: surface.id().protocol_id(),
                });
            }
            wl_pointer::Event::Button { serial, state: btn_state, .. } => {
                let pressed = matches!(btn_state, WEnum::Value(wl_pointer::ButtonState::Pressed));
                let _ = step(&mut state.tracker, SerialEvent::PointerButton { seat, serial, pressed });
            }
            _ => {}
        }
    }
}

impl Dispatch<WlTouch, u32> for QueueState {
    fn event(
        state: &mut Self,
        _: &WlTouch,
        event: wl_touch::Event,
        seat_name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.tearing_down {
            return;
        }
        let seat = *seat_name;
        match event {
            wl_touch::Event::Down { serial, surface, id, .. } => {
                let _ = step(&mut state.tracker, SerialEvent::TouchDown {
                    seat,
                    surface: surface.id().protocol_id(),
                    id,
                    serial,
                });
            }
            wl_touch::Event::Up { id, .. } => {
                let _ = step(&mut state.tracker, SerialEvent::TouchUp { seat, id });
            }
            wl_touch::Event::Cancel => {
                let _ = step(&mut state.tracker, SerialEvent::TouchCancel { seat });
            }
            _ => {}
        }
    }
}

impl Dispatch<WlKeyboard, u32> for QueueState {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        seat_name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.tearing_down {
            return;
        }
        match event {
            wl_keyboard::Event::Enter { surface, .. } => {
                let _ = step(&mut state.tracker, SerialEvent::KeyboardEnter {
                    seat: *seat_name,
                    surface: surface.id().protocol_id(),
                });
            }
            wl_keyboard::Event::Leave { surface, .. } => {
                let _ = step(&mut state.tracker, SerialEvent::KeyboardLeave {
                    seat: *seat_name,
                    surface: surface.id().protocol_id(),
                });
            }
            wl_keyboard::Event::Key { serial, state: key_state, .. } => {
                let pressed = matches!(key_state, WEnum::Value(wl_keyboard::KeyState::Pressed));
                let _ = step(&mut state.tracker, SerialEvent::KeyboardKey {
                    seat: *seat_name,
                    serial,
                    pressed,
                });
            }
            _ => {}
        }
    }
}

struct SerialListener {
    display_ptr: usize,
    conn: Connection,
    globals: Option<GlobalList>,
    queue: EventQueue<QueueState>,
    state: QueueState,
    live_surfaces: FxHashMap<SurfaceId, (ObjectId, usize)>,
    focused_surface: Option<SurfaceId>,
    refs: usize,
    dead: bool,
}

impl SerialListener {
    #[allow(unsafe_code)]
    fn new(display_ptr: *mut std::ffi::c_void) -> Option<Self> {
        let display_key = display_ptr as usize;
        if crate::platform::wayland::teardown::is_display_dead(display_key) {
            return None;
        }
        // SAFETY: winit owns `wl_display` while windows are open; `SerialGuard`s drop before
        // winit closes `wl_display` and `shutdown()` clears any remaining listeners on exit.
        let backend = unsafe { Backend::from_foreign_display(display_ptr.cast()) };
        let conn = Connection::from_backend(backend);
        let (globals, mut queue) = registry_queue_init::<QueueState>(&conn).ok()?;
        let qh = queue.handle();
        let mut state = QueueState::new();
        for (name, version) in seat_globals(&globals) {
            state.bind_seat(globals.registry(), &qh, name, version);
        }
        // One roundtrip at lazy bind so initial seat capabilities arrive and pointer /
        // touch / keyboard listeners are bound before the first user press.
        queue.roundtrip(&mut state).ok();
        state.needs_flush = false;
        queue.flush().ok();
        Some(Self {
            display_ptr: display_key,
            conn,
            globals: Some(globals),
            queue,
            state,
            live_surfaces: FxHashMap::default(),
            focused_surface: None,
            refs: 0,
            dead: false,
        })
    }

    fn is_dead(&self) -> bool {
        self.dead
            || crate::platform::wayland::teardown::is_display_dead(self.display_ptr)
            || crate::platform::wayland::foreign_connection_is_dead(&self.conn)
    }

    fn drain_pending(&mut self) {
        if self.is_dead() {
            self.dead = true;
            return;
        }
        if !drain_queue(&mut self.queue, &mut self.state) {
            self.dead = true;
            return;
        }
        if self.state.needs_flush {
            self.state.needs_flush = false;
            if self.queue.flush().is_err() && crate::platform::wayland::foreign_connection_is_dead(&self.conn) {
                self.dead = true;
            }
        }
    }
}

impl Drop for SerialListener {
    fn drop(&mut self) {
        self.state.tearing_down = true;
        if self.is_dead() {
            self.dead = true;
            crate::platform::wayland::forget_foreign_connection(&self.conn);
            return;
        }
        let _ = drain_queue(&mut self.queue, &mut self.state);
        let qh = self.queue.handle();
        let seat_names: Vec<u32> = self.state.seats.keys().copied().collect();
        for name in seat_names {
            self.state.remove_seat(name, &self.conn, &qh);
        }
        if let Some(globals) = self.globals.take() {
            destroy_globals(&self.conn, globals);
        }
        let _ = drain_queue(&mut self.queue, &mut self.state);
        self.queue.flush().ok();
    }
}
