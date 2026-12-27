//! X11 `Event` processor, IME generation gating, XDND, XSync, and XI2 dispatch.

pub(crate) mod input;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, Weak};

use rune_core::{FxHashMap, FxHashSet};
use rune_x11::{
    Event as XrbEvent, sync,
    xproto::{self, EventMask},
};

use crate::event::{
    DeviceEvent, DeviceEvents, DeviceId, ElementState, Ime, Modifiers, RawKeyEvent, TouchPhase,
    WindowEvent,
};
use crate::keyboard::scancode;
use crate::platform::x11::{
    X11_SEND_EVENT_MASK, X11ConfigureOutcome, X11MapOrVisibleAction, evaluate_x11_configure_notify,
};
use crate::window::WindowId;
use crate::unix::EventSink;
use crate::unix::xkb;

use super::connection::XConnection;
use super::dnd::Dnd;
#[cfg(test)]
use super::dnd::matches_pending_dnd_request;
use super::input::DeviceValuators;
use super::make_window_id;
use super::window::inner::{
    HIDDEN_EWMH, HIDDEN_ICONIC, HIDDEN_UNMAPPED, OCCLUDED_OBSCURED, WM_STATE_ICONIC,
    update_hidden_flag,
};
use super::window::{Visibility, X11WindowInner, X11WindowState};
use super::xim::{ImeEvent, ImeRequest, XimDrainedEvent, XimManager};

/// X11 core protocol `VisibilityNotify` `state` value for `VisibilityFullyObscured`.
pub(crate) const VISIBILITY_FULLY_OBSCURED: u8 = 2;

/// Occlusion bits cleared on a self-targeted `MapNotify` so a remapped window never starts stuck
/// in `OCCLUDED_OBSCURED`.
pub(crate) const MAP_CLEAR_OCCLUSION_MASK: u8 = HIDDEN_UNMAPPED | OCCLUDED_OBSCURED;

/// In-flight `XdndSelection` conversion request awaiting a matching `SelectionNotify`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PendingDndRequest {
    pub(crate) requestor: xproto::Window,
    pub(crate) source: xproto::Window,
    pub(crate) target: xproto::Atom,
    pub(crate) time: xproto::Timestamp,
    pub(crate) for_drop: bool,
}

/// Stateful X11 event translator owning XKB, XDND, XI2 valuators, and XIM generation gating.
pub(crate) struct X11EventProcessor {
    pub(crate) xconn: Arc<XConnection>,
    pub(crate) xkb: xkb::KeyboardContext,
    pub(crate) dnd: Dnd,
    pub(crate) pending_dnd_request: Option<PendingDndRequest>,
    pub(crate) valuators: DeviceValuators,
    pub(crate) xim: Option<XimManager>,
    pub(crate) xim_needs_poll: bool,
    pub(crate) ime_rx: Receiver<ImeRequest>,
    pub(crate) pending_xim_drained: VecDeque<(XimDrainedEvent, u64)>,
    pub(crate) composing_windows: FxHashSet<u32>,
    pub(crate) ime_generations: FxHashMap<u32, u64>,
    pub(crate) pressed_keys: FxHashSet<u32>,
    pub(crate) active_window: Option<u32>,
    pub(crate) device_events: DeviceEvents,
    pub(crate) events_sink: EventSink,
}

impl X11EventProcessor {
    pub(crate) fn new(
        xconn: Arc<XConnection>,
        xkb: xkb::KeyboardContext,
        xim: Option<XimManager>,
        ime_rx: Receiver<ImeRequest>,
    ) -> Self {
        let mut valuators = DeviceValuators::default();
        valuators.refresh(&xconn);
        let dnd = Dnd::new(Arc::clone(&xconn));
        let xim_needs_poll = xim.is_some();
        Self {
            xconn,
            xkb,
            dnd,
            pending_dnd_request: None,
            valuators,
            xim,
            xim_needs_poll,
            ime_rx,
            pending_xim_drained: VecDeque::new(),
            composing_windows: FxHashSet::default(),
            ime_generations: FxHashMap::default(),
            pressed_keys: FxHashSet::default(),
            active_window: None,
            device_events: DeviceEvents::default(),
            events_sink: EventSink::new(),
        }
    }

    #[inline]
    pub(crate) fn mark_xim_dirty(&mut self) {
        if self.xim.is_some() {
            self.xim_needs_poll = true;
        }
    }

    pub(crate) fn has_pending_ime_events(&self) -> bool {
        !self.pending_xim_drained.is_empty()
            || self.xim.as_ref().is_some_and(XimManager::has_queued_events)
    }

    pub(crate) fn allows_raw_device_events(&self) -> bool {
        match self.device_events {
            DeviceEvents::Always => true,
            DeviceEvents::WhenFocused => self.active_window.is_some(),
            DeviceEvents::Never => false,
        }
    }

    fn ime_generation(&self, window: u32) -> u64 {
        self.ime_generations.get(&window).copied().unwrap_or(0)
    }

    fn bump_ime_generation(&mut self, window: u32) {
        let entry = self.ime_generations.entry(window).or_insert(0);
        *entry = entry.wrapping_add(1);
    }

    fn collect_ime_events(&mut self) {
        if let Some(xim) = self.xim.as_ref() {
            while let Some((win, ev)) = xim.try_recv_event() {
                let generation = self.ime_generation(win);
                self.pending_xim_drained
                    .push_back((XimDrainedEvent::Ime(win, ev), generation));
            }
        }
    }

    pub(crate) fn process_ime_requests(&mut self) {
        self.collect_ime_events();
        while let Ok(req) = self.ime_rx.try_recv() {
            match req {
                ImeRequest::Position(win, x, y) => {
                    if let Some(xim) = self.xim.as_mut() {
                        xim.set_spot(win, x, y);
                        self.xim_needs_poll = true;
                    }
                }
                ImeRequest::Allow(win, allowed) => {
                    self.collect_ime_events();
                    let was_allowed =
                        self.xim.as_ref().is_some_and(|xim| xim.is_ime_allowed(win));
                    if !allowed {
                        self.composing_windows.remove(&win);
                    } else if !was_allowed {
                        self.bump_ime_generation(win);
                    }
                    if let Some(xim) = self.xim.as_mut() {
                        xim.set_ime_allowed(win, allowed);
                        self.xim_needs_poll = true;
                    }
                    self.collect_ime_events();
                    if !allowed {
                        self.bump_ime_generation(win);
                    }
                }
            }
        }
        self.collect_ime_events();
    }

    /// Collects queued XIM queue items (commits and replayed keys), tagging each with its
    /// window's current IME generation so later permission/focus transitions can suppress stale
    /// items per callback.
    pub(crate) fn collect_xim_queue(&mut self) {
        let drained = match self.xim.as_mut() {
            Some(xim) => xim.drain_xim_events(),
            None => {
                self.xim_needs_poll = false;
                return;
            }
        };
        self.xim_needs_poll = false;
        for item in drained {
            let win = match &item {
                XimDrainedEvent::Ime(w, _) | XimDrainedEvent::Commit(w, _) => *w,
                XimDrainedEvent::ReplayedKey { window, .. } => *window,
            };
            let generation = self.ime_generation(win);
            self.pending_xim_drained.push_back((item, generation));
        }
        self.collect_ime_events();
    }

    /// Evaluates buffered IME events, commits, and replayed keys **one callback at a time**,
    /// re-applying `ImeRequest`s before every emission so disabling IME inside an earlier callback
    /// immediately suppresses later buffered preedit/commit events.
    pub(crate) fn drain_ime_with(
        &mut self,
        windows: &FxHashMap<u32, Weak<X11WindowInner>>,
        mut emit: impl FnMut(WindowId, WindowEvent),
    ) {
        self.process_ime_requests();
        if self.xim_needs_poll {
            self.collect_xim_queue();
        }

        let xim_count = self.pending_xim_drained.len();
        for _ in 0..xim_count {
            self.process_ime_requests();
            let Some((item, generation)) = self.pending_xim_drained.pop_front() else {
                break;
            };
            match item {
                XimDrainedEvent::Ime(win, ev) => {
                    let is_current = generation == self.ime_generation(win);
                    let is_active = self.active_window == Some(win)
                        && self.xim.as_ref().is_some_and(|xim| xim.is_ime_allowed(win));
                    if let Some(translated) = translate_ime_event(
                        &mut self.composing_windows,
                        win,
                        ev,
                        is_current,
                        is_active,
                    ) {
                        emit(make_window_id(win), translated);
                    }
                }
                XimDrainedEvent::Commit(win, text) => {
                    let is_current = generation == self.ime_generation(win);
                    let is_focused = self.active_window == Some(win);
                    let is_allowed = self.xim.as_ref().is_some_and(|xim| xim.is_ime_allowed(win));
                    self.composing_windows.remove(&win);
                    if is_current && is_focused && is_allowed && windows.contains_key(&win) {
                        emit(make_window_id(win), WindowEvent::Ime(Ime::Commit(text)));
                    }
                }
                XimDrainedEvent::ReplayedKey { window, keycode, pressed, state } => {
                    dispatch_xim_replayed_key(
                        &mut self.xkb, &mut self.pressed_keys, &self.composing_windows,
                        self.active_window, windows.contains_key(&window), window, keycode,
                        pressed, state, &mut emit,
                    );
                }
            }
        }
        self.process_ime_requests();
    }

    pub(crate) fn process_event(
        &mut self,
        event: XrbEvent,
        windows: &FxHashMap<u32, Weak<X11WindowInner>>,
    ) {
        self.process_ime_requests();
        match event {
            XrbEvent::ClientMessage(ev) => self.on_client_message(&ev, windows),
            XrbEvent::SelectionNotify(ev) => self.on_dnd_selection_notify(&ev, windows),
            XrbEvent::ConfigureNotify(ev) => self.on_configure_notify(&ev, windows),
            XrbEvent::ReparentNotify(ev) => self.on_reparent_notify(&ev, windows),
            XrbEvent::MapNotify(ev) => {
                if let Some(win) = windows.get(&ev.window).and_then(Weak::upgrade)
                    && let Some(action) = apply_map_notify_state(&win.state, &ev)
                {
                    if matches!(action, X11MapOrVisibleAction::Apply { .. }) {
                        self.update_window_occlusion(&win, MAP_CLEAR_OCCLUSION_MASK, false);
                        if !win.is_minimized() {
                            win.redraw_requested.store(true, Ordering::Release);
                        }
                    }
                    win.finish_mapped_or_visible(action);
                }
            }
            XrbEvent::UnmapNotify(ev) => {
                if let Some(win) = windows.get(&ev.window).and_then(Weak::upgrade)
                    && let Some(occluded) =
                        apply_unmap_notify_state(&win.state, &win.hidden_state, &ev)
                {
                    self.events_sink.push_window_event(
                        WindowEvent::Occluded(occluded),
                        make_window_id(ev.window),
                    );
                }
            }
            XrbEvent::DestroyNotify(ev) => {
                self.on_window_destroyed(ev.window);
                self.ime_generations.remove(&ev.window);
                self.on_dnd_window_destroyed(ev.window, windows);
                if let Some(xim) = self.xim.as_mut() {
                    xim.remove_context(ev.window);
                    self.xim_needs_poll = true;
                }
                if windows.contains_key(&ev.window) {
                    self.events_sink
                        .push_window_event(WindowEvent::Destroyed, make_window_id(ev.window));
                }
            }
            XrbEvent::PropertyNotify(ev) => self.on_property_notify(&ev, windows),
            XrbEvent::VisibilityNotify(ev) => {
                if let Some(win) = windows.get(&ev.window).and_then(Weak::upgrade) {
                    let obscured = visibility_notify_obscured(&ev);
                    self.update_window_occlusion(&win, OCCLUDED_OBSCURED, obscured);
                    if !obscured {
                        win.on_mapped_or_visible();
                    }
                }
            }
            XrbEvent::Expose(ev) => {
                if ev.count == 0 {
                    if let Some(win) = windows.get(&ev.window).and_then(Weak::upgrade) {
                        win.redraw_requested.store(true, std::sync::atomic::Ordering::Release);
                    }
                }
            }
            XrbEvent::KeyPress(ev) => {
                self.on_key_event(&ev, true, windows);
                self.mark_xim_dirty();
            }
            XrbEvent::KeyRelease(ev) => {
                self.on_key_event(&ev, false, windows);
                self.mark_xim_dirty();
            }
            XrbEvent::XinputButtonPress(ev) => self.on_xi_button(&ev, true, windows),
            XrbEvent::XinputButtonRelease(ev) => self.on_xi_button(&ev, false, windows),
            XrbEvent::XinputMotion(ev) => self.on_xi_motion(&ev, windows),
            XrbEvent::XinputEnter(ev) => {
                if windows.contains_key(&ev.event) {
                    self.valuators.reset_device(ev.sourceid);
                    self.events_sink.push_window_event(
                        WindowEvent::CursorEntered { device_id: DeviceId(u64::from(ev.deviceid)) },
                        make_window_id(ev.event),
                    );
                }
            }
            XrbEvent::XinputLeave(ev) => {
                if windows.contains_key(&ev.event) {
                    self.events_sink.push_window_event(
                        WindowEvent::CursorLeft { device_id: DeviceId(u64::from(ev.deviceid)) },
                        make_window_id(ev.event),
                    );
                }
            }
            XrbEvent::XinputFocusIn(ev) => {
                self.on_xi_focus_in(&ev, windows);
                self.mark_xim_dirty();
            }
            XrbEvent::XinputFocusOut(ev) => {
                self.on_xi_focus_out(&ev, windows);
                self.mark_xim_dirty();
            }
            XrbEvent::XinputTouchBegin(ev) => self.on_xi_touch(&ev, TouchPhase::Started, windows),
            XrbEvent::XinputTouchUpdate(ev) => self.on_xi_touch(&ev, TouchPhase::Moved, windows),
            XrbEvent::XinputTouchEnd(ev) => self.on_xi_touch(&ev, TouchPhase::Ended, windows),
            XrbEvent::XinputRawMotion(ev) => self.on_xi_raw_motion(&ev),
            XrbEvent::XinputRawButtonPress(ev) => {
                if self.allows_raw_device_events() {
                    self.events_sink.push_device_event(
                        DeviceEvent::Button { button: ev.detail, state: ElementState::Pressed },
                        DeviceId(u64::from(ev.deviceid)),
                    );
                }
            }
            XrbEvent::XinputRawButtonRelease(ev) => {
                if self.allows_raw_device_events() {
                    self.events_sink.push_device_event(
                        DeviceEvent::Button { button: ev.detail, state: ElementState::Released },
                        DeviceId(u64::from(ev.deviceid)),
                    );
                }
            }
            XrbEvent::XinputRawKeyPress(ev) => {
                if self.allows_raw_device_events() {
                    self.events_sink.push_device_event(
                        DeviceEvent::Key(RawKeyEvent {
                            physical_key: scancode::from_xkb_keycode(ev.detail),
                            state: ElementState::Pressed,
                        }),
                        DeviceId(u64::from(ev.deviceid)),
                    );
                }
            }
            XrbEvent::XinputRawKeyRelease(ev) => {
                if self.allows_raw_device_events() {
                    self.events_sink.push_device_event(
                        DeviceEvent::Key(RawKeyEvent {
                            physical_key: scancode::from_xkb_keycode(ev.detail),
                            state: ElementState::Released,
                        }),
                        DeviceId(u64::from(ev.deviceid)),
                    );
                }
            }
            XrbEvent::XinputHierarchy(_) | XrbEvent::XinputDeviceChanged(_) => {
                self.valuators.refresh(&self.xconn);
            }
            XrbEvent::XkbNewKeyboardNotify(_) | XrbEvent::XkbMapNotify(_) => {
                self.reload_keymap_from_x11();
            }
            XrbEvent::MappingNotify(ev) if is_keyboard_mapping_notify(&ev) => {
                self.reload_keymap_from_x11();
            }
            XrbEvent::XkbStateNotify(ev) => {
                if let Some(st) = self.xkb.state_mut() {
                    st.update_modifiers(
                        u32::from(u16::from(ev.base_mods)),
                        u32::from(u16::from(ev.latched_mods)),
                        u32::from(u16::from(ev.locked_mods)),
                        u32::from(ev.base_group.max(0) as u16),
                        u32::from(ev.latched_group.max(0) as u16),
                        u32::from(ev.locked_group),
                    );
                    let mods = st.modifiers();
                    self.xkb.sync_active_layout();
                    if let Some(active) = self.active_window {
                        self.events_sink.push_window_event(
                            WindowEvent::ModifiersChanged(Modifiers::from(mods)),
                            make_window_id(active),
                        );
                    }
                }
            }
            XrbEvent::RandrScreenChangeNotify(_) | XrbEvent::RandrNotify(_) => {
                self.process_dpi_change(windows);
            }
            _ => {}
        }
        if self.xim_needs_poll {
            self.collect_xim_queue();
        }
    }

    fn reload_keymap_from_x11(&mut self) {
        if self.xkb.set_keymap_from_x11(self.xconn.xcb().get_raw_xcb_connection()) {
            input::sync_active_window_modifiers(
                &mut self.xkb,
                self.active_window,
                &mut self.events_sink,
            );
        }
    }

    fn on_client_message(
        &mut self,
        ev: &xproto::ClientMessageEvent,
        windows: &FxHashMap<u32, Weak<X11WindowInner>>,
    ) {
        let atoms = self.xconn.atoms();
        let data = ev.data.as_data32();

        if ev.type_ == atoms.WM_PROTOCOLS && ev.format == 32 {
            if data[0] == atoms.WM_DELETE_WINDOW {
                if windows.contains_key(&ev.window) {
                    self.events_sink
                        .push_window_event(WindowEvent::CloseRequested, make_window_id(ev.window));
                }
                return;
            }
            if data[0] == atoms._NET_WM_PING {
                let root = self.xconn.default_root().root;
                let mut reply = *ev;
                reply.window = root;
                self.xconn.xcb().send_event(
                    false,
                    root,
                    EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                    reply,
                ).ok();
                self.xconn.xcb().flush().ok();
                return;
            }
            if data[0] == atoms._NET_WM_SYNC_REQUEST {
                if data[1] != 0 {
                    self.xconn.set_timestamp(data[1]);
                }
                let lo = data[2];
                let hi = data[3] as i32;
                if hi != 0 || lo != 0 {
                    if let Some(win) = windows.get(&ev.window).and_then(Weak::upgrade) {
                        win.note_sync_request(sync::Int64 { hi, lo });
                    }
                }
                return;
            }
        }

        if ev.format != 32 || !windows.contains_key(&ev.window) {
            return;
        }
        self.on_dnd_client_message(ev, windows);
    }

    fn on_configure_notify(
        &mut self,
        ev: &xproto::ConfigureNotifyEvent,
        windows: &FxHashMap<u32, Weak<X11WindowInner>>,
    ) {
        let Some(win) = windows.get(&ev.window).and_then(Weak::upgrade) else {
            return;
        };
        let root = self.xconn.default_root().root;
        let outcome = apply_configure_notify_state(&win.state, root, ev, || {
            self.xconn
                .xcb()
                .translate_coordinates(ev.window, root, 0, 0)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .map(|rep| (i32::from(rep.dst_x), i32::from(rep.dst_y)))
        });
        // Pair any pending `_NET_WM_SYNC_REQUEST` before emitting `Resized`.
        win.note_sync_configure();
        let wid = make_window_id(ev.window);
        if outcome.resized {
            self.events_sink.push_window_event(WindowEvent::Resized(outcome.new_size), wid);
            win.redraw_requested.store(true, std::sync::atomic::Ordering::Release);
        }
        if outcome.moved {
            self.events_sink.push_window_event(WindowEvent::Moved(outcome.new_pos), wid);
        }
    }

    fn on_reparent_notify(
        &mut self,
        ev: &xproto::ReparentNotifyEvent,
        windows: &FxHashMap<u32, Weak<X11WindowInner>>,
    ) {
        if let Some(win) = windows.get(&ev.window).and_then(Weak::upgrade) {
            let has_focus = apply_reparent_notify_state(&win.state, ev);
            self.events_sink
                .push_window_event(WindowEvent::Focused(has_focus), make_window_id(ev.window));
        }
    }

    fn on_property_notify(
        &mut self,
        ev: &xproto::PropertyNotifyEvent,
        windows: &FxHashMap<u32, Weak<X11WindowInner>>,
    ) {
        let atoms = self.xconn.atoms();
        if ev.atom == atoms.RESOURCE_MANAGER || ev.atom == atoms._XSETTINGS_SETTINGS {
            self.xconn.reload_database();
            self.process_dpi_change(windows);
        } else if ev.atom == atoms._NET_SUPPORTED {
            self.xconn.refresh_supported_hints();
        } else if ev.atom == atoms._NET_WM_STATE {
            let Some(win) = windows.get(&ev.window).and_then(Weak::upgrade) else {
                return;
            };
            let hidden = ev.state != xproto::Property::DELETE
                && self
                    .xconn
                    .get_property_u32(ev.window, atoms._NET_WM_STATE, xproto::AtomEnum::ATOM.into())
                    .is_some_and(|s| s.contains(&atoms._NET_WM_STATE_HIDDEN));
            self.update_window_occlusion(&win, HIDDEN_EWMH, hidden);
            win.mark_wm_state_changed();
            if !win.is_minimized() {
                win.redraw_requested.store(true, Ordering::Release);
            }
        } else if ev.atom == atoms.WM_STATE {
            let Some(win) = windows.get(&ev.window).and_then(Weak::upgrade) else {
                return;
            };
            let iconic = ev.state != xproto::Property::DELETE
                && self
                    .xconn
                    .get_property_u32(ev.window, atoms.WM_STATE, xproto::AtomEnum::ANY.into())
                    .is_some_and(|s| s.first() == Some(&WM_STATE_ICONIC));
            self.update_window_occlusion(&win, HIDDEN_ICONIC, iconic);
        } else if ev.atom == atoms._NET_WM_ALLOWED_ACTIONS
            || ev.atom == atoms._GTK_EDGE_CONSTRAINTS
            || ev.atom == atoms._NET_FRAME_EXTENTS
        {
            if let Some(win) = windows.get(&ev.window).and_then(Weak::upgrade) {
                win.mark_wm_state_changed();
                if !win.is_minimized() {
                    win.redraw_requested.store(true, Ordering::Release);
                }
            }
        } else if ev.state == xproto::Property::NEW_VALUE {
            self.on_dnd_property_notify(ev, windows);
        }
    }

    fn update_window_occlusion(&mut self, win: &X11WindowInner, flag: u8, on: bool) {
        if let Some(occluded) = win.set_hidden_flag(flag, on) {
            self.events_sink.push_window_event(
                WindowEvent::Occluded(occluded),
                make_window_id(win.xwindow),
            );
            if !occluded {
                win.redraw_requested.store(true, Ordering::Release);
            }
        }
    }

    fn process_dpi_change(&mut self, windows: &FxHashMap<u32, Weak<X11WindowInner>>) {
        self.xconn.invalidate_monitor_cache();
        let new_scale = self.xconn.primary_monitor().map_or(1.0, |m| m.scale_factor());
        for (&xwin, weak) in windows {
            let Some(win) = weak.upgrade() else {
                continue;
            };
            let old_scale = win.state.lock().unwrap().scale_factor;
            if (old_scale - new_scale).abs() > 1e-6 {
                let phys = win.adjust_for_dpi(old_scale, new_scale);
                self.events_sink.push_scale_factor_changed(make_window_id(xwin), new_scale, phys);
            }
        }
    }
}

/// Applies `ConfigureNotify` to `state`, invoking `translate_root_origin` outside the mutex
/// whenever ICCCM §4.1.5 / §4.2.3 requires root-coordinate translation.
pub(crate) fn apply_configure_notify_state(
    state: &Mutex<X11WindowState>,
    root: xproto::Window,
    ev: &xproto::ConfigureNotifyEvent,
    translate_root_origin: impl FnOnce() -> Option<(i32, i32)>,
) -> X11ConfigureOutcome {
    let (current_size, current_pos, is_root_parent) = {
        let st = state.lock().unwrap();
        (st.inner_size, st.inner_position, st.parent == root)
    };
    let outcome = evaluate_x11_configure_notify(
        ev.response_type,
        ev.override_redirect,
        is_root_parent,
        ev.x,
        ev.y,
        ev.width,
        ev.height,
        current_size,
        current_pos,
        translate_root_origin,
    );
    {
        let mut st = state.lock().unwrap();
        st.inner_size = outcome.new_size;
        st.inner_position = outcome.new_pos;
    }
    outcome
}

/// Applies `ReparentNotify` to `state`, updating the tracked parent window and returning
/// `has_focus` while leaving `pending_focus` intact for `MapNotify` / `VisibilityNotify`.
pub(crate) fn apply_reparent_notify_state(
    state: &Mutex<X11WindowState>,
    ev: &xproto::ReparentNotifyEvent,
) -> bool {
    let mut st = state.lock().unwrap();
    st.parent = ev.parent;
    st.has_focus
}

/// Returns `true` when `VisibilityNotify` reports `VisibilityFullyObscured` (`2`).
#[inline]
pub(crate) const fn visibility_notify_obscured(ev: &xproto::VisibilityNotifyEvent) -> bool {
    ev.state == VISIBILITY_FULLY_OBSCURED
}

/// Filters `UnmapNotify` to non-synthetic events for the window itself (`ev.event == ev.window`),
/// clears stale `OCCLUDED_OBSCURED`, and while visible (`Visibility != No`) sets
/// `HIDDEN_UNMAPPED`, returning `Some(true)` when the window transitions into occlusion.
pub(crate) fn apply_unmap_notify_state(
    state: &Mutex<X11WindowState>,
    hidden_state: &AtomicU8,
    ev: &xproto::UnmapNotifyEvent,
) -> Option<bool> {
    if (ev.response_type & X11_SEND_EVENT_MASK) != 0 || ev.event != ev.window {
        return None;
    }
    hidden_state.fetch_and(!OCCLUDED_OBSCURED, Ordering::AcqRel);
    let guard = state.lock().unwrap();
    if guard.visibility == Visibility::No {
        return None;
    }
    update_hidden_flag(hidden_state, HIDDEN_UNMAPPED, true)
}

/// Filters `MapNotify` to the window itself (`ev.event == ev.window`) and advances visibility
/// state via [`X11WindowInner::apply_mapped_or_visible_state`].
pub(crate) fn apply_map_notify_state(
    state: &Mutex<X11WindowState>,
    ev: &xproto::MapNotifyEvent,
) -> Option<X11MapOrVisibleAction> {
    if ev.event != ev.window {
        return None;
    }
    Some(X11WindowInner::apply_mapped_or_visible_state(state))
}

/// Returns `true` for core X11 `MappingNotify` events covering modifier or keyboard mappings,
/// ignoring `Mapping::POINTER` and unknown `request` values.
#[inline]
pub(crate) fn is_keyboard_mapping_notify(ev: &xproto::MappingNotifyEvent) -> bool {
    matches!(xproto::Mapping(ev.request), xproto::Mapping::MODIFIER | xproto::Mapping::KEYBOARD)
}

/// Returns `true` when `event` requires reloading the cached X11 XKB keymap before translating
/// subsequent key events.
#[inline]
pub(crate) fn is_keymap_reload_event(event: &XrbEvent) -> bool {
    match event {
        XrbEvent::XkbNewKeyboardNotify(_) | XrbEvent::XkbMapNotify(_) => true,
        XrbEvent::MappingNotify(ev) => is_keyboard_mapping_notify(ev),
        _ => false,
    }
}

/// Translates one XIM callback [`ImeEvent`] and updates `composing_windows`.
///
/// `is_active` is `true` when `win` is both focused and currently allowed to use IME.
pub(super) fn translate_ime_event(
    composing_windows: &mut FxHashSet<u32>,
    win: u32,
    ev: ImeEvent,
    is_current: bool,
    is_active: bool,
) -> Option<WindowEvent> {
    match ev {
        ImeEvent::Enabled => Some(WindowEvent::Ime(Ime::Enabled)),
        ImeEvent::Start => {
            if !is_current || !is_active {
                composing_windows.remove(&win);
                return None;
            }
            composing_windows.insert(win);
            Some(WindowEvent::Ime(Ime::Preedit(String::new(), Some((0, 0)))))
        }
        ImeEvent::Update(text, pos) => {
            if !is_current || !is_active {
                return None;
            }
            if text.is_empty() {
                if !composing_windows.contains(&win) {
                    return None;
                }
            } else {
                // XIM servers such as IBus Hangul can keep the preedit session open across
                // `XIM_COMMIT` and send `XIM_PREEDIT_DRAW` without a fresh `Start`.
                composing_windows.insert(win);
            }
            Some(WindowEvent::Ime(Ime::Preedit(text, Some((pos, pos)))))
        }
        ImeEvent::End => {
            if !is_current {
                return None;
            }
            composing_windows.remove(&win);
            is_active.then(|| WindowEvent::Ime(Ime::Preedit(String::new(), None)))
        }
        ImeEvent::Disabled => {
            if is_current {
                composing_windows.remove(&win);
            }
            Some(WindowEvent::Ime(Ime::Disabled))
        }
    }
}

/// Emits a non-zero XIM-replayed key event using its own captured X11 modifier `state` (matching
/// `on_key_event`) so late async replays (e.g. XTest chords under IBus after modifier release)
/// retain their original modifiers and restore XKB state immediately afterward.
#[allow(clippy::too_many_arguments)]
pub(super) fn dispatch_xim_replayed_key(
    xkb: &mut xkb::KeyboardContext, pressed_keys: &mut FxHashSet<u32>,
    composing_windows: &FxHashSet<u32>, active_window: Option<u32>, has_window: bool,
    window: u32, keycode: u32, pressed: bool, state: u16,
    emit: impl FnMut(WindowId, WindowEvent),
) {
    if has_window && keycode != 0 && !composing_windows.contains(&window) {
        input::emit_xkb_key_event_with_state(xkb, pressed_keys, active_window, window, keycode, pressed, state, emit);
    }
}

#[cfg(test)]
mod tests;
