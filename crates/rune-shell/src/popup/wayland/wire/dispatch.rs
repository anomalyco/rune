//! Wayland event-queue state and `Dispatch` implementations for `popup/wayland/wire`.

use std::collections::VecDeque;
use std::rc::Rc;

use rune_core::fx::FxHashMap;
use rune_wayland::globals::GlobalListContents;
use rune_wayland::protocol::wl_callback::{self, WlCallback};
use rune_wayland::protocol::wl_compositor::WlCompositor;
use rune_wayland::protocol::wl_keyboard::{self, WlKeyboard};
use rune_wayland::protocol::wl_pointer::{self, WlPointer};
use rune_wayland::protocol::wl_region::WlRegion;
use rune_wayland::protocol::wl_registry::{self, WlRegistry};
use rune_wayland::protocol::wl_seat::{self, Capability, WlSeat};
use rune_wayland::protocol::wl_surface::{self, WlSurface};
use rune_wayland::protocol::wl_touch::{self, WlTouch};
use rune_wayland::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop};
use rune_wayland::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use rune_wayland::wp::fractional_scale::v1::client::wp_fractional_scale_v1::{
    self, WpFractionalScaleV1,
};
use rune_wayland::wp::viewporter::client::wp_viewport::WpViewport;
use rune_wayland::wp::viewporter::client::wp_viewporter::WpViewporter;
use rune_wayland::xdg::shell::client::xdg_popup::{self, XdgPopup};
use rune_wayland::xdg::shell::client::xdg_positioner::XdgPositioner;
use rune_wayland::xdg::shell::client::xdg_surface::{self, XdgSurface};
use rune_wayland::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};

use super::super::positioner::FRACTIONAL_SCALE_DENOMINATOR;
use super::input::{
    KeyboardFocusEvent, ParentKeySuppressor, PointerFocusEvent, SeatInputState, SeatKeyboardFocus,
    apply_keyboard_focus_event, apply_pointer_focus_event, apply_touch_reset,
    clear_touch_for_popup, handle_keyboard_event, handle_pointer_event, handle_touch_event,
};
use super::types::{
    EvictionTier, FractionalSource, GrabEntry, MAX_PENDING_EVENTS_PER_HOST, SeatEntry,
    StagedConfigure, StagedGeometry, WirePopupEvent, WirePopupKey, WirePopupPhase, WireScaleState,
};
use crate::platform::layer_shell_machine::frame_callback;

#[doc(hidden)] pub struct QueueState {
    #[doc(hidden)] pub seats: FxHashMap<u32, SeatEntry>,
    #[doc(hidden)] pub viewporter: Option<(u32, WpViewporter)>,
    #[doc(hidden)] pub fractional_scale_manager: Option<(u32, WpFractionalScaleManagerV1)>,
    #[doc(hidden)] pub staged: FxHashMap<WirePopupKey, StagedConfigure>,
    /// Single display-wide stack of grabbing popups (bottom-to-top) shared across all hosts on
    /// this `wl_display` to uphold Wayland's topmost-popup invariant.
    #[doc(hidden)] pub grab_stack: Vec<GrabEntry>,
    #[doc(hidden)] pub key_suppressor: ParentKeySuppressor,
    #[doc(hidden)] pub frame_callbacks: FxHashMap<WirePopupKey, (u64, WlCallback)>,
    #[doc(hidden)] pub surface_to_popup: FxHashMap<u32, WirePopupKey>,
    #[doc(hidden)] pub events_by_host: FxHashMap<u64, VecDeque<WirePopupEvent>>,
    #[doc(hidden)] pub active_hosts: FxHashMap<u64, usize>,
    #[doc(hidden)] pub wakers_by_host: FxHashMap<u64, Rc<dyn Fn()>>,
    dirty_hosts: Vec<u64>,
    input_attached: bool,
    #[doc(hidden)] pub needs_flush: bool,
    #[doc(hidden)] pub tearing_down: bool,
}

fn push_event_into(
    events_by_host: &mut FxHashMap<u64, VecDeque<WirePopupEvent>>,
    dirty_hosts: &mut Vec<u64>,
    host_id: u64,
    event: WirePopupEvent,
) {
    let queue = events_by_host.entry(host_id).or_default();
    // Coalesce consecutive `PointerMotion` or `Touch(Moved)` samples for the same popup/contact
    // in place so high-rate motion never evicts lifecycle signals or allocates intermediate frames.
    if queue.back_mut().is_some_and(|back| back.coalesce_from(&event)) {
        if !dirty_hosts.contains(&host_id) {
            dirty_hosts.push(host_id);
        }
        return;
    }
    if queue.len() >= MAX_PENDING_EVENTS_PER_HOST {
        let incoming = event.eviction_tier();
        let evict_idx = queue
            .iter()
            .position(|e| e.eviction_tier() == EvictionTier::Noisy)
            .or_else(|| {
                (incoming >= EvictionTier::EnterOrPress)
                    .then(|| {
                        queue
                            .iter()
                            .position(|e| e.eviction_tier() == EvictionTier::EnterOrPress)
                    })
                    .flatten()
            });
        if let Some(idx) = evict_idx {
            let _ = queue.remove(idx);
        } else if incoming < EvictionTier::Critical {
            return;
        } else {
            let _ = queue.pop_front();
        }
    }
    queue.push_back(event);
    if !dirty_hosts.contains(&host_id) {
        dirty_hosts.push(host_id);
    }
}

/// Releases a v3+ input proxy with its destructor request, else destroys it client-side.
fn release_input<P: Proxy>(conn: &Connection, proxy: &P, release: impl FnOnce(&P)) {
    if proxy.version() >= 3 {
        release(proxy);
    } else {
        conn.backend().destroy_object(&proxy.id()).ok();
    }
}

impl QueueState {
    #[doc(hidden)] pub fn new() -> Self {
        Self {
            seats: FxHashMap::default(),
            viewporter: None,
            fractional_scale_manager: None,
            staged: FxHashMap::default(),
            grab_stack: Vec::new(),
            key_suppressor: ParentKeySuppressor::default(),
            frame_callbacks: FxHashMap::default(),
            surface_to_popup: FxHashMap::default(),
            events_by_host: FxHashMap::default(),
            active_hosts: FxHashMap::default(),
            wakers_by_host: FxHashMap::default(),
            dirty_hosts: Vec::new(),
            input_attached: false,
            needs_flush: false,
            tearing_down: false,
        }
    }

    #[doc(hidden)] pub fn push_event(&mut self, host_id: u64, event: WirePopupEvent) {
        push_event_into(
            &mut self.events_by_host,
            &mut self.dirty_hosts,
            host_id,
            event,
        );
    }

    /// Collects and clears wakers for hosts that received new events since the last drain.
    /// Callers MUST invoke the returned wakers after releasing any `RefCell` borrow on the display
    /// controller map.
    #[doc(hidden)] pub fn take_wakers_to_fire(&mut self) -> Vec<Rc<dyn Fn()>> {
        let mut out = Vec::with_capacity(self.dirty_hosts.len());
        for host_id in self.dirty_hosts.drain(..) {
            if let Some(waker) = self.wakers_by_host.get(&host_id) {
                out.push(Rc::clone(waker));
            }
        }
        out
    }

    #[doc(hidden)] pub fn broadcast_event(&mut self, event: WirePopupEvent) {
        for &host_id in self.active_hosts.keys() {
            push_event_into(
                &mut self.events_by_host,
                &mut self.dirty_hosts,
                host_id,
                event.clone(),
            );
        }
    }

    #[doc(hidden)] pub fn broadcast_event_except(&mut self, skip_host: u64, event: WirePopupEvent) {
        for &host_id in self.active_hosts.keys() {
            if host_id != skip_host {
                push_event_into(
                    &mut self.events_by_host,
                    &mut self.dirty_hosts,
                    host_id,
                    event.clone(),
                );
            }
        }
    }

    #[doc(hidden)] pub fn bind_seat(
        &mut self,
        registry: &WlRegistry,
        qh: &QueueHandle<Self>,
        name: u32,
        version: u32,
    ) {
        if self.tearing_down || self.seats.contains_key(&name) {
            return;
        }
        // Bind up to v8 (matching `platform::layer_shell`) so `wl_pointer.axis_value120` is
        // delivered on modern compositors while v5-v7 still emit `axis_discrete` + `frame`.
        let seat = registry.bind::<WlSeat, _, _>(name, version.min(8), qh, name);
        self.seats.insert(
            name,
            SeatEntry {
                seat,
                has_pointer: false,
                has_keyboard: false,
                has_touch: false,
                pointer: None,
                keyboard: None,
                touch: None,
                input: SeatInputState::default(),
            },
        );
        self.needs_flush = true;
    }

    #[doc(hidden)] pub fn bind_viewporter(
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

    #[doc(hidden)] pub fn bind_fractional_scale_manager(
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

    #[doc(hidden)] pub fn sync_seat_input(
        &mut self,
        conn: &Connection,
        qh: &QueueHandle<Self>,
        want_attached: bool,
    ) {
        self.input_attached = want_attached && !self.tearing_down;
        let seat_names: Vec<u32> = self.seats.keys().copied().collect();
        for seat_name in seat_names {
            let (mut drop_ptr, mut drop_kb, mut drop_touch) = (false, false, false);
            if let Some(entry) = self.seats.get_mut(&seat_name) {
                let need_ptr = self.input_attached && entry.has_pointer;
                if need_ptr && entry.pointer.is_none() {
                    entry.pointer = Some(entry.seat.get_pointer(qh, seat_name));
                    self.needs_flush = true;
                } else if !need_ptr && let Some(ptr) = entry.pointer.take() {
                    release_input(conn, &ptr, WlPointer::release);
                    drop_ptr = true;
                    self.needs_flush = true;
                }

                let need_kb = self.input_attached && entry.has_keyboard;
                if need_kb && entry.keyboard.is_none() {
                    entry.keyboard = Some(entry.seat.get_keyboard(qh, seat_name));
                    self.needs_flush = true;
                } else if !need_kb && let Some(kb) = entry.keyboard.take() {
                    release_input(conn, &kb, WlKeyboard::release);
                    entry.input.keymap.clear();
                    drop_kb = true;
                    self.needs_flush = true;
                }

                let need_touch = self.input_attached && entry.has_touch;
                if need_touch && entry.touch.is_none() {
                    entry.touch = Some(entry.seat.get_touch(qh, seat_name));
                    self.needs_flush = true;
                } else if !need_touch && let Some(touch) = entry.touch.take() {
                    release_input(conn, &touch, WlTouch::release);
                    drop_touch = true;
                    self.needs_flush = true;
                }
            }
            if drop_ptr {
                apply_pointer_focus_event(
                    self,
                    seat_name,
                    PointerFocusEvent::Reset { emit_leave: self.input_attached },
                );
            }
            if drop_kb {
                apply_keyboard_focus_event(
                    self,
                    seat_name,
                    KeyboardFocusEvent::Reset { emit_leave: self.input_attached },
                );
            }
            if drop_touch {
                apply_touch_reset(self, seat_name, self.input_attached);
            }
        }
    }

    #[doc(hidden)] pub fn remove_seat(&mut self, name: u32, conn: &Connection) {
        if !self.seats.contains_key(&name) {
            return;
        }
        self.grab_stack.retain(|e| e.seat != name);
        apply_pointer_focus_event(self, name, PointerFocusEvent::Reset { emit_leave: true });
        apply_keyboard_focus_event(self, name, KeyboardFocusEvent::Reset { emit_leave: true });
        apply_touch_reset(self, name, true);
        let Some(entry) = self.seats.remove(&name) else {
            return;
        };
        let backend = conn.backend();
        if let Some(ptr) = entry.pointer {
            release_input(conn, &ptr, WlPointer::release);
        }
        if let Some(kb) = entry.keyboard {
            release_input(conn, &kb, WlKeyboard::release);
        }
        if let Some(touch) = entry.touch {
            release_input(conn, &touch, WlTouch::release);
        }
        if entry.seat.version() >= 5 {
            entry.seat.release();
        } else {
            backend.destroy_object(&entry.seat.id()).ok();
        }
        self.broadcast_event(WirePopupEvent::SeatRemoved { seat: name });
        self.needs_flush = true;
    }

    #[doc(hidden)] pub fn clear_focus_for_popup(&mut self, key: WirePopupKey) {
        let seat_names: Vec<u32> = self.seats.keys().copied().collect();
        for seat_name in seat_names {
            apply_pointer_focus_event(self, seat_name, PointerFocusEvent::PopupDestroyed { key });
            apply_keyboard_focus_event(self, seat_name, KeyboardFocusEvent::PopupDestroyed(key));
            clear_touch_for_popup(self, seat_name, key);
        }
    }

    /// Topmost grabbing popup on `seat` rooted at non-popup `surface`, if still live.
    #[doc(hidden)] pub fn routed_grab_for(&self, seat: u32, surface: u32) -> Option<WirePopupKey> {
        let top = self.grab_stack.last().copied()?;
        (top.seat == seat
            && top.root_surface_id == Some(surface)
            && self
                .staged
                .get(&top.key)
                .is_some_and(|s| s.phase != WirePopupPhase::Done))
        .then_some(top.key)
    }

    /// Removes `key` from `grab_stack`, returning its grabbing seat name if present.
    #[doc(hidden)] pub fn remove_grab_entry(&mut self, key: WirePopupKey) -> Option<u32> {
        let pos = self.grab_stack.iter().position(|e| e.key == key)?;
        Some(self.grab_stack.remove(pos).seat)
    }

    /// Reconciles Hyprland-style parent-surface grab keyboard routing for `seat`.
    #[doc(hidden)] pub fn reconcile_seat_grab_routing(&mut self, seat: u32) {
        let surface = match self.seats.get(&seat).map(|e| e.input.keyboard_focus) {
            Some(SeatKeyboardFocus::OnNonPopup { surface, .. })
            | Some(SeatKeyboardFocus::PendingNonPopupLeave { surface, .. }) => surface,
            _ => return,
        };
        let routed = self.routed_grab_for(seat, surface);
        apply_keyboard_focus_event(self, seat, KeyboardFocusEvent::ReconcileGrab { routed });
    }

    /// Flushes any held `PendingNonPopupLeave` transitions to `Outside` + `Focus(false)`.
    #[doc(hidden)] pub fn flush_pending_keyboard_leaves(&mut self) {
        let seats: Vec<u32> = self
            .seats
            .iter()
            .filter_map(|(&seat, entry)| {
                matches!(
                    entry.input.keyboard_focus,
                    SeatKeyboardFocus::PendingNonPopupLeave { .. }
                )
                .then_some(seat)
            })
            .collect();
        for seat in seats {
            apply_keyboard_focus_event(self, seat, KeyboardFocusEvent::FlushPendingLeave);
        }
    }

    /// True when at least one seat is grab-routing keyboard input from `surface_id` AND no
    /// ungrabbed seat is simultaneously focused on `surface_id`.
    #[doc(hidden)] pub fn all_focused_seats_routed(&self, surface_id: u32) -> bool {
        let mut any_routed = false;
        for entry in self.seats.values() {
            if let SeatKeyboardFocus::OnNonPopup { surface, routed } = entry.input.keyboard_focus
                && surface == surface_id
            {
                if routed.is_some() {
                    any_routed = true;
                } else {
                    return false;
                }
            }
        }
        any_routed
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

// Proxies whose events (if any) carry nothing the popup wire needs.
delegate_noop!(QueueState: ignore WlCompositor);
delegate_noop!(QueueState: ignore WlRegion);
delegate_noop!(QueueState: ignore WpViewporter);
delegate_noop!(QueueState: ignore WpViewport);
delegate_noop!(QueueState: ignore WpFractionalScaleManagerV1);
delegate_noop!(QueueState: ignore XdgPositioner);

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
            // A zero (or absent) configured size falls back to the requested size.
            let (raw_x, raw_y, width, height) = match std::mem::take(&mut staged.pending) {
                StagedGeometry::Pending {
                    x,
                    y,
                    width,
                    height,
                } => (x, y, width, height),
                StagedGeometry::None => (0, 0, 0, 0),
            };
            let w = if width > 0 {
                width
            } else {
                staged.requested_width.max(1)
            };
            let h = if height > 0 {
                height
            } else {
                staged.requested_height.max(1)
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
                if let Some(seat) = state.remove_grab_entry(*key) {
                    state.reconcile_seat_grab_routing(seat);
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
            entry.has_touch = caps.contains(Capability::Touch);
            let want = state.input_attached;
            state.sync_seat_input(conn, qh, want);
        }
    }
}

impl Dispatch<WlPointer, u32> for QueueState {
    fn event(
        state: &mut Self,
        wl_pointer: &WlPointer,
        event: wl_pointer::Event,
        seat_name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.tearing_down {
            return;
        }
        handle_pointer_event(state, wl_pointer, *seat_name, event);
    }
}

impl Dispatch<WlKeyboard, u32> for QueueState {
    fn event(
        state: &mut Self,
        wl_keyboard: &WlKeyboard,
        event: wl_keyboard::Event,
        seat_name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.tearing_down {
            return;
        }
        handle_keyboard_event(state, wl_keyboard, *seat_name, event);
    }
}

impl Dispatch<WlTouch, u32> for QueueState {
    fn event(
        state: &mut Self,
        wl_touch: &WlTouch,
        event: wl_touch::Event,
        seat_name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if !state.tearing_down {
            handle_touch_event(state, wl_touch, *seat_name, event);
        }
    }
}
