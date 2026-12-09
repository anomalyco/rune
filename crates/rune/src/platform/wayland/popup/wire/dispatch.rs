//! Wayland event-queue state and `Dispatch` implementations for `platform/wayland/popup/wire`.

use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use wayland_client::globals::GlobalListContents;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, Capability, WlSeat};
use wayland_client::protocol::wl_surface::{self, WlSurface};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum};
use wayland_protocols::xdg::shell::client::xdg_popup::{self, XdgPopup};
use wayland_protocols::xdg::shell::client::xdg_positioner::XdgPositioner;
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};

use super::super::positioner::ParentGeometry;
use crate::popup::PopupId;

/// Linux evdev keycode for Escape (`KEY_ESC` in `linux/input-event-codes.h`).
const EVDEV_KEY_ESC: u32 = 1;

/// Upper bound on queued wire events per host instance to keep memory strictly bounded.
pub(super) const MAX_PENDING_EVENTS_PER_HOST: usize = 256;

/// Unique key identifying a popup across multiple `PopupHost` instances on one `wl_display`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct WirePopupKey {
    pub host_id: u64,
    pub popup_id: PopupId,
}

/// Optional grab parameters passed to [`super::open_for_window`] / [`super::open_raw`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WireGrabRequest {
    pub seat: u32,
    pub serial: u32,
    pub required: bool,
}

/// Result returned when creating a native Wayland `xdg_popup`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OpenWireResult {
    pub display_ptr: usize,
    pub grab_attached: bool,
    #[cfg_attr(not(test), allow(dead_code))]
    pub protocol_version: u32,
}

/// Non-blocking events drained from a display's popup event queue for one owning `PopupHost`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum WirePopupEvent {
    Configured {
        id: PopupId,
        serial: u32,
        /// Content-local logical X relative to the immediate parent surface (CSD offset applied).
        x: i32,
        /// Content-local logical Y relative to the immediate parent surface (CSD offset applied).
        y: i32,
        width: i32,
        height: i32,
    },
    Repositioned {
        id: PopupId,
        token: u32,
    },
    PopupDone {
        id: PopupId,
    },
    PreferredScale {
        id: PopupId,
        scale_factor: f32,
    },
    KeyboardFocus {
        id: PopupId,
        focused: bool,
    },
    EscapePressed {
        id: PopupId,
    },
    PointerButton {
        id: PopupId,
        seat: u32,
        serial: u32,
        pressed: bool,
        x: f32,
        y: f32,
    },
    SeatRemoved {
        seat: u32,
    },
    DisplayLost,
}

impl WirePopupEvent {
    /// True for lower-priority/coalescable events that may be evicted before critical lifecycle
    /// signals (`PopupDone`, `DisplayLost`, `SeatRemoved`, `EscapePressed`, `Repositioned`) when
    /// a host's mailbox hits [`MAX_PENDING_EVENTS_PER_HOST`].
    const fn is_evictable_first(self) -> bool {
        matches!(
            self,
            Self::PreferredScale { .. }
                | Self::PointerButton { .. }
                | Self::KeyboardFocus { .. }
                | Self::Configured { .. }
        )
    }
}

pub(super) struct SeatEntry {
    pub(super) seat: WlSeat,
    has_pointer: bool,
    has_keyboard: bool,
    pointer: Option<WlPointer>,
    keyboard: Option<WlKeyboard>,
}

pub(super) struct StagedConfigure {
    pub(super) parent_popup: Option<PopupId>,
    pub(super) parent_geometry: Option<ParentGeometry>,
    pub(super) requested_width: i32,
    pub(super) requested_height: i32,
    pub(super) configured: bool,
    pub(super) configured_width: i32,
    pub(super) configured_height: i32,
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) width: i32,
    pub(super) height: i32,
    pub(super) has_popup_configure: bool,
}

pub(super) struct PopupProxies {
    pub(super) wl_surface: WlSurface,
    pub(super) surface_protocol_id: u32,
    pub(super) xdg_surface: XdgSurface,
    pub(super) xdg_popup: XdgPopup,
}

pub(super) struct QueueState {
    pub(super) seats: HashMap<u32, SeatEntry>,
    pub(super) staged: HashMap<WirePopupKey, StagedConfigure>,
    pub(super) surface_to_popup: HashMap<u32, WirePopupKey>,
    pointer_focus: HashMap<u32, (WirePopupKey, f32, f32)>,
    keyboard_focus: HashMap<u32, WirePopupKey>,
    pub(super) events_by_host: HashMap<u64, VecDeque<WirePopupEvent>>,
    pub(super) active_hosts: HashMap<u64, usize>,
    pub(super) wakers_by_host: HashMap<u64, Rc<dyn Fn()>>,
    dirty_hosts: Vec<u64>,
    input_attached: bool,
    pub(super) needs_flush: bool,
    pub(super) tearing_down: bool,
}

impl QueueState {
    pub(super) fn new() -> Self {
        Self {
            seats: HashMap::new(),
            staged: HashMap::new(),
            surface_to_popup: HashMap::new(),
            pointer_focus: HashMap::new(),
            keyboard_focus: HashMap::new(),
            events_by_host: HashMap::new(),
            active_hosts: HashMap::new(),
            wakers_by_host: HashMap::new(),
            dirty_hosts: Vec::new(),
            input_attached: false,
            needs_flush: false,
            tearing_down: false,
        }
    }

    pub(super) fn push_event(&mut self, host_id: u64, event: WirePopupEvent) {
        let queue = self.events_by_host.entry(host_id).or_default();
        if queue.len() >= MAX_PENDING_EVENTS_PER_HOST {
            // Preserve critical lifecycle signals (PopupDone, DisplayLost, SeatRemoved,
            // EscapePressed, Repositioned) ahead of coalescable traffic.
            if let Some(idx) = queue.iter().position(|e| e.is_evictable_first()) {
                let _ = queue.remove(idx);
            } else if event.is_evictable_first() {
                return;
            } else {
                let _ = queue.pop_front();
            }
        }
        queue.push_back(event);
        if !self.dirty_hosts.contains(&host_id) {
            self.dirty_hosts.push(host_id);
        }
    }

    /// Collects and clears wakers for hosts that received new events since the last drain.
    /// Callers MUST invoke the returned wakers after releasing any `RefCell` borrow on the display
    /// controller map.
    pub(super) fn take_wakers_to_fire(&mut self) -> Vec<Rc<dyn Fn()>> {
        let mut out = Vec::new();
        for host_id in self.dirty_hosts.drain(..) {
            if let Some(waker) = self.wakers_by_host.get(&host_id) {
                out.push(Rc::clone(waker));
            }
        }
        out
    }

    pub(super) fn broadcast_event(&mut self, event: WirePopupEvent) {
        let hosts: Vec<u64> = self.active_hosts.keys().copied().collect();
        for host_id in hosts {
            self.push_event(host_id, event);
        }
    }

    pub(super) fn bind_seat(
        &mut self,
        registry: &WlRegistry,
        qh: &QueueHandle<Self>,
        name: u32,
        version: u32,
    ) {
        if self.tearing_down || self.seats.contains_key(&name) {
            return;
        }
        let seat = registry.bind::<WlSeat, _, _>(name, version.min(5), qh, name);
        self.seats.insert(
            name,
            SeatEntry {
                seat,
                has_pointer: false,
                has_keyboard: false,
                pointer: None,
                keyboard: None,
            },
        );
        self.needs_flush = true;
    }

    pub(super) fn sync_seat_input(
        &mut self,
        conn: &Connection,
        qh: &QueueHandle<Self>,
        want_attached: bool,
    ) {
        self.input_attached = want_attached && !self.tearing_down;
        let backend = conn.backend();
        for (&seat_name, entry) in &mut self.seats {
            let need_ptr = self.input_attached && entry.has_pointer;
            if need_ptr && entry.pointer.is_none() {
                entry.pointer = Some(entry.seat.get_pointer(qh, seat_name));
                self.needs_flush = true;
            } else if !need_ptr
                && let Some(ptr) = entry.pointer.take()
            {
                if ptr.version() >= 3 {
                    ptr.release();
                } else {
                    backend.destroy_object(&ptr.id()).ok();
                }
                self.pointer_focus.remove(&seat_name);
                self.needs_flush = true;
            }

            let need_kb = self.input_attached && entry.has_keyboard;
            if need_kb && entry.keyboard.is_none() {
                entry.keyboard = Some(entry.seat.get_keyboard(qh, seat_name));
                self.needs_flush = true;
            } else if !need_kb
                && let Some(kb) = entry.keyboard.take()
            {
                if kb.version() >= 3 {
                    kb.release();
                } else {
                    backend.destroy_object(&kb.id()).ok();
                }
                self.keyboard_focus.remove(&seat_name);
                self.needs_flush = true;
            }
        }
    }

    pub(super) fn remove_seat(&mut self, name: u32, conn: &Connection) {
        let Some(entry) = self.seats.remove(&name) else {
            return;
        };
        self.pointer_focus.remove(&name);
        if let Some(prev) = self.keyboard_focus.remove(&name) {
            self.push_event(
                prev.host_id,
                WirePopupEvent::KeyboardFocus { id: prev.popup_id, focused: false },
            );
        }
        let backend = conn.backend();
        if let Some(ptr) = entry.pointer {
            if ptr.version() >= 3 {
                ptr.release();
            } else {
                backend.destroy_object(&ptr.id()).ok();
            }
        }
        if let Some(kb) = entry.keyboard {
            if kb.version() >= 3 {
                kb.release();
            } else {
                backend.destroy_object(&kb.id()).ok();
            }
        }
        if entry.seat.version() >= 5 {
            entry.seat.release();
        } else {
            backend.destroy_object(&entry.seat.id()).ok();
        }
        self.broadcast_event(WirePopupEvent::SeatRemoved { seat: name });
        self.needs_flush = true;
    }

    pub(super) fn clear_focus_for_popup(&mut self, key: WirePopupKey) {
        self.pointer_focus.retain(|_, (focused_key, _, _)| *focused_key != key);
        self.keyboard_focus.retain(|_, focused_key| *focused_key != key);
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
        if state.tearing_down {
            return;
        }
        match event {
            wl_registry::Event::Global { name, interface, version }
                if interface == WlSeat::interface().name =>
            {
                state.bind_seat(registry, qh, name, version);
            }
            wl_registry::Event::GlobalRemove { name } => {
                state.remove_seat(name, conn);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlCompositor, ()> for QueueState {
    fn event(
        _: &mut Self,
        _: &WlCompositor,
        _: <WlCompositor as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSurface, WirePopupKey> for QueueState {
    fn event(
        state: &mut Self,
        _: &WlSurface,
        event: wl_surface::Event,
        key: &WirePopupKey,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.tearing_down {
            return;
        }
        if let wl_surface::Event::PreferredBufferScale { factor } = event
            && factor > 0
        {
            state.push_event(
                key.host_id,
                WirePopupEvent::PreferredScale {
                    id: key.popup_id,
                    scale_factor: factor as f32,
                },
            );
        }
    }
}

impl Dispatch<XdgWmBase, ()> for QueueState {
    fn event(
        state: &mut Self,
        wm_base: &XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.tearing_down {
            return;
        }
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
            state.needs_flush = true;
        }
    }
}

impl Dispatch<XdgPositioner, ()> for QueueState {
    fn event(
        _: &mut Self,
        _: &XdgPositioner,
        _: <XdgPositioner as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgSurface, WirePopupKey> for QueueState {
    fn event(
        state: &mut Self,
        _: &XdgSurface,
        event: xdg_surface::Event,
        key: &WirePopupKey,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.tearing_down {
            return;
        }
        if let xdg_surface::Event::Configure { serial } = event {
            let (x, y, width, height) = if let Some(staged) = state.staged.get_mut(key) {
                let w = if staged.has_popup_configure && staged.width > 0 {
                    staged.width
                } else {
                    staged.requested_width.max(1)
                };
                let h = if staged.has_popup_configure && staged.height > 0 {
                    staged.height
                } else {
                    staged.requested_height.max(1)
                };
                let (cx, cy) = staged
                    .parent_geometry
                    .map_or((staged.x, staged.y), |g| g.configure_to_content(staged.x, staged.y));
                staged.has_popup_configure = false;
                staged.configured = true;
                staged.configured_width = w;
                staged.configured_height = h;
                (cx, cy, w, h)
            } else {
                (0, 0, 1, 1)
            };
            state.push_event(
                key.host_id,
                WirePopupEvent::Configured {
                    id: key.popup_id,
                    serial,
                    x,
                    y,
                    width,
                    height,
                },
            );
        }
    }
}

impl Dispatch<XdgPopup, WirePopupKey> for QueueState {
    fn event(
        state: &mut Self,
        _: &XdgPopup,
        event: xdg_popup::Event,
        key: &WirePopupKey,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.tearing_down {
            return;
        }
        match event {
            xdg_popup::Event::Configure { x, y, width, height } => {
                if let Some(staged) = state.staged.get_mut(key) {
                    staged.x = x;
                    staged.y = y;
                    staged.width = width;
                    staged.height = height;
                    staged.has_popup_configure = true;
                }
            }
            xdg_popup::Event::Repositioned { token } => {
                state.push_event(
                    key.host_id,
                    WirePopupEvent::Repositioned { id: key.popup_id, token },
                );
            }
            xdg_popup::Event::PopupDone => {
                state.push_event(key.host_id, WirePopupEvent::PopupDone { id: key.popup_id });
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
        if let wl_seat::Event::Capabilities { capabilities: WEnum::Value(caps) } = event
            && let Some(entry) = state.seats.get_mut(seat_name)
        {
            entry.has_pointer = caps.contains(Capability::Pointer);
            entry.has_keyboard = caps.contains(Capability::Keyboard);
            let want = state.input_attached;
            state.sync_seat_input(conn, qh, want);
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
            wl_pointer::Event::Enter { surface, surface_x, surface_y, .. } => {
                let sid = surface.id().protocol_id();
                if let Some(&key) = state.surface_to_popup.get(&sid) {
                    state.pointer_focus.insert(seat, (key, surface_x as f32, surface_y as f32));
                } else {
                    state.pointer_focus.remove(&seat);
                }
            }
            wl_pointer::Event::Motion { surface_x, surface_y, .. } => {
                if let Some((_, x, y)) = state.pointer_focus.get_mut(&seat) {
                    *x = surface_x as f32;
                    *y = surface_y as f32;
                }
            }
            wl_pointer::Event::Leave { surface, .. } => {
                let sid = surface.id().protocol_id();
                if let Some(&key) = state.surface_to_popup.get(&sid)
                    && state.pointer_focus.get(&seat).is_some_and(|(cur, _, _)| *cur == key)
                {
                    state.pointer_focus.remove(&seat);
                }
            }
            wl_pointer::Event::Button { serial, state: WEnum::Value(btn_state), .. } => {
                if let Some(&(key, x, y)) = state.pointer_focus.get(&seat) {
                    state.push_event(
                        key.host_id,
                        WirePopupEvent::PointerButton {
                            id: key.popup_id,
                            seat,
                            serial,
                            pressed: btn_state == wl_pointer::ButtonState::Pressed,
                            x,
                            y,
                        },
                    );
                }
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
        let seat = *seat_name;
        match event {
            wl_keyboard::Event::Keymap { fd, .. } => {
                // Close immediately: text/IME stays owned by winit's single parent dispatcher.
                drop(fd);
            }
            wl_keyboard::Event::Enter { surface, .. } => {
                let sid = surface.id().protocol_id();
                let next = state.surface_to_popup.get(&sid).copied();
                let prev = match next {
                    Some(key) => state.keyboard_focus.insert(seat, key),
                    None => state.keyboard_focus.remove(&seat),
                };
                if prev != next {
                    if let Some(old) = prev {
                        state.push_event(
                            old.host_id,
                            WirePopupEvent::KeyboardFocus { id: old.popup_id, focused: false },
                        );
                    }
                    if let Some(new_key) = next {
                        state.push_event(
                            new_key.host_id,
                            WirePopupEvent::KeyboardFocus { id: new_key.popup_id, focused: true },
                        );
                    }
                }
            }
            wl_keyboard::Event::Leave { surface, .. } => {
                let sid = surface.id().protocol_id();
                if let Some(&key) = state.surface_to_popup.get(&sid)
                    && state.keyboard_focus.get(&seat) == Some(&key)
                {
                    state.keyboard_focus.remove(&seat);
                    state.push_event(
                        key.host_id,
                        WirePopupEvent::KeyboardFocus { id: key.popup_id, focused: false },
                    );
                }
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(wl_keyboard::KeyState::Pressed),
                ..
            } => {
                if key == EVDEV_KEY_ESC
                    && let Some(&focused) = state.keyboard_focus.get(&seat)
                {
                    state.push_event(
                        focused.host_id,
                        WirePopupEvent::EscapePressed { id: focused.popup_id },
                    );
                }
            }
            _ => {}
        }
    }
}