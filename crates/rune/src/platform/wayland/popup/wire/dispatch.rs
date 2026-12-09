//! Wayland event-queue state and `Dispatch` implementations for `platform/wayland/popup/wire`.

use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use wayland_client::globals::GlobalListContents;
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, Capability, WlSeat};
use wayland_client::protocol::wl_surface::{self, WlSurface};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum};
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_v1::{
    self, WpFractionalScaleV1,
};
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;
use wayland_protocols::xdg::shell::client::xdg_popup::{self, XdgPopup};
use wayland_protocols::xdg::shell::client::xdg_positioner::XdgPositioner;
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};

use super::super::positioner::FRACTIONAL_SCALE_DENOMINATOR;
use super::types::{
    FractionalSource, MAX_PENDING_EVENTS_PER_HOST, SeatEntry, StagedConfigure, StagedGeometry,
    WirePopupEvent, WirePopupKey, WirePopupPhase, WireScaleState,
};
use crate::platform::layer_shell_machine::frame_callback;

/// Linux evdev keycode for Escape (`KEY_ESC` in `linux/input-event-codes.h`).
const EVDEV_KEY_ESC: u32 = 1;

pub(super) struct QueueState {
    pub(super) seats: HashMap<u32, SeatEntry>,
    pub(super) viewporter: Option<(u32, WpViewporter)>,
    pub(super) fractional_scale_manager: Option<(u32, WpFractionalScaleManagerV1)>,
    pub(super) staged: HashMap<WirePopupKey, StagedConfigure>,
    pub(super) frame_callbacks: HashMap<WirePopupKey, (u64, WlCallback)>,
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
            viewporter: None,
            fractional_scale_manager: None,
            staged: HashMap::new(),
            frame_callbacks: HashMap::new(),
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

    pub(super) fn bind_viewporter(
        &mut self,
        registry: &WlRegistry,
        qh: &QueueHandle<Self>,
        name: u32,
        version: u32,
    ) {
        if self.tearing_down || self.viewporter.is_some() || version < 1 {
            return;
        }
        let vp = registry.bind::<WpViewporter, _, _>(name, 1, qh, ());
        self.viewporter = Some((name, vp));
        self.needs_flush = true;
    }

    pub(super) fn bind_fractional_scale_manager(
        &mut self,
        registry: &WlRegistry,
        qh: &QueueHandle<Self>,
        name: u32,
        version: u32,
    ) {
        if self.tearing_down || self.fractional_scale_manager.is_some() || version < 1 {
            return;
        }
        let fm = registry.bind::<WpFractionalScaleManagerV1, _, _>(name, 1, qh, ());
        self.fractional_scale_manager = Some((name, fm));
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
            } else if !need_ptr && let Some(ptr) = entry.pointer.take() {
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
            } else if !need_kb && let Some(kb) = entry.keyboard.take() {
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
                WirePopupEvent::KeyboardFocus {
                    id: prev.popup_id,
                    focused: false,
                },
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
        self.pointer_focus
            .retain(|_, (focused_key, _, _)| *focused_key != key);
        self.keyboard_focus
            .retain(|_, focused_key| *focused_key != key);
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
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => {
                if interface == WlSeat::interface().name {
                    state.bind_seat(registry, qh, name, version);
                } else if interface == WpViewporter::interface().name {
                    state.bind_viewporter(registry, qh, name, version);
                } else if interface == WpFractionalScaleManagerV1::interface().name {
                    state.bind_fractional_scale_manager(registry, qh, name, version);
                }
            }
            wl_registry::Event::GlobalRemove { name } => {
                state.remove_seat(name, conn);
                if state.viewporter.as_ref().is_some_and(|(n, _)| *n == name)
                    && let Some((_, vp)) = state.viewporter.take()
                {
                    vp.destroy();
                    state.needs_flush = true;
                }
                if state
                    .fractional_scale_manager
                    .as_ref()
                    .is_some_and(|(n, _)| *n == name)
                    && let Some((_, fm)) = state.fractional_scale_manager.take()
                {
                    fm.destroy();
                    state.needs_flush = true;
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlCallback, (WirePopupKey, u64)> for QueueState {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        &(key, cb_id): &(WirePopupKey, u64),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if !matches!(event, wl_callback::Event::Done { .. }) {
            return;
        }
        // `wl_callback.done` is a destructor event; libwayland already destroyed the proxy.
        if state
            .frame_callbacks
            .get(&key)
            .is_some_and(|(pending, _)| *pending == cb_id)
        {
            state.frame_callbacks.remove(&key);
        }
        if state.tearing_down {
            return;
        }
        if let Some(staged) = state.staged.get_mut(&key) {
            let was_pending = !staged.frame_state.ready();
            let _ =
                frame_callback::step(&mut staged.frame_state, frame_callback::Event::Done(cb_id));
            if was_pending && staged.frame_state.ready() {
                state.push_event(key.host_id, WirePopupEvent::FrameReady { id: key.popup_id });
            }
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

impl Dispatch<WpViewporter, ()> for QueueState {
    fn event(
        _: &mut Self,
        _: &WpViewporter,
        _: <WpViewporter as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpViewport, ()> for QueueState {
    fn event(
        _: &mut Self,
        _: &WpViewport,
        _: <WpViewport as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpFractionalScaleManagerV1, ()> for QueueState {
    fn event(
        _: &mut Self,
        _: &WpFractionalScaleManagerV1,
        _: <WpFractionalScaleManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpFractionalScaleV1, WirePopupKey> for QueueState {
    fn event(
        state: &mut Self,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        key: &WirePopupKey,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.tearing_down {
            return;
        }
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event
            && scale > 0
        {
            let changed = state.staged.get_mut(key).is_some_and(|staged| {
                if let WireScaleState::Viewport {
                    fractional_source: FractionalSource::Protocol { preferred_120 },
                    ..
                } = &mut staged.scale_state
                    && *preferred_120 != Some(scale)
                {
                    *preferred_120 = Some(scale);
                    return true;
                }
                false
            });
            if changed {
                let factor = (f64::from(scale) / f64::from(FRACTIONAL_SCALE_DENOMINATOR)) as f32;
                state.push_event(
                    key.host_id,
                    WirePopupEvent::PreferredFractionalScale {
                        id: key.popup_id,
                        scale_factor: factor,
                    },
                );
            }
        }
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
            // When `wp_fractional_scale_v1` is attached, it is the sole authority for scale; ignore
            // the legacy rounded-up integer `preferred_buffer_scale` hint.
            if state
                .staged
                .get(key)
                .is_some_and(|s| s.scale_state.uses_protocol_fractional())
            {
                return;
            }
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
            let Some(staged) = state.staged.get_mut(key) else {
                return;
            };
            if staged.phase == WirePopupPhase::Done {
                return;
            }
            let (raw_x, raw_y, w, h) = match std::mem::take(&mut staged.pending) {
                StagedGeometry::Pending {
                    x,
                    y,
                    width,
                    height,
                } => (
                    x,
                    y,
                    if width > 0 {
                        width
                    } else {
                        staged.requested_width.max(1)
                    },
                    if height > 0 {
                        height
                    } else {
                        staged.requested_height.max(1)
                    },
                ),
                StagedGeometry::None => (
                    0,
                    0,
                    staged.requested_width.max(1),
                    staged.requested_height.max(1),
                ),
            };
            let (cx, cy) = staged
                .parent_geometry
                .map_or((raw_x, raw_y), |g| g.configure_to_content(raw_x, raw_y));
            staged.phase = match staged.phase {
                WirePopupPhase::Mapped { .. } => WirePopupPhase::Mapped {
                    width: w,
                    height: h,
                },
                WirePopupPhase::PendingConfigure | WirePopupPhase::Configured { .. } => {
                    WirePopupPhase::Configured {
                        width: w,
                        height: h,
                    }
                }
                WirePopupPhase::Done => WirePopupPhase::Done,
            };
            state.push_event(
                key.host_id,
                WirePopupEvent::Configured {
                    id: key.popup_id,
                    serial,
                    x: cx,
                    y: cy,
                    width: w,
                    height: h,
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
            xdg_popup::Event::Configure {
                x,
                y,
                width,
                height,
            } => {
                if let Some(staged) = state.staged.get_mut(key)
                    && staged.phase != WirePopupPhase::Done
                {
                    staged.pending = StagedGeometry::Pending {
                        x,
                        y,
                        width,
                        height,
                    };
                }
            }
            xdg_popup::Event::Repositioned { token } => {
                state.push_event(
                    key.host_id,
                    WirePopupEvent::Repositioned {
                        id: key.popup_id,
                        token,
                    },
                );
            }
            xdg_popup::Event::PopupDone => {
                if let Some(staged) = state.staged.get_mut(key) {
                    staged.phase = WirePopupPhase::Done;
                }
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
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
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
            wl_pointer::Event::Enter {
                surface,
                surface_x,
                surface_y,
                ..
            } => {
                let sid = surface.id().protocol_id();
                if let Some(&key) = state.surface_to_popup.get(&sid) {
                    state
                        .pointer_focus
                        .insert(seat, (key, surface_x as f32, surface_y as f32));
                } else {
                    state.pointer_focus.remove(&seat);
                }
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                if let Some((_, x, y)) = state.pointer_focus.get_mut(&seat) {
                    *x = surface_x as f32;
                    *y = surface_y as f32;
                }
            }
            wl_pointer::Event::Leave { surface, .. } => {
                let sid = surface.id().protocol_id();
                if let Some(&key) = state.surface_to_popup.get(&sid)
                    && state
                        .pointer_focus
                        .get(&seat)
                        .is_some_and(|(cur, _, _)| *cur == key)
                {
                    state.pointer_focus.remove(&seat);
                }
            }
            wl_pointer::Event::Button {
                serial,
                state: WEnum::Value(btn_state),
                ..
            } => {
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
                            WirePopupEvent::KeyboardFocus {
                                id: old.popup_id,
                                focused: false,
                            },
                        );
                    }
                    if let Some(new_key) = next {
                        state.push_event(
                            new_key.host_id,
                            WirePopupEvent::KeyboardFocus {
                                id: new_key.popup_id,
                                focused: true,
                            },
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
                        WirePopupEvent::KeyboardFocus {
                            id: key.popup_id,
                            focused: false,
                        },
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
                        WirePopupEvent::EscapePressed {
                            id: focused.popup_id,
                        },
                    );
                }
            }
            _ => {}
        }
    }
}
