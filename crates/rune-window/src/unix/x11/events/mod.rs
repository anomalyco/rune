//! X11 `Event` processor, IME generation gating, XDND, XSync, and XI2 dispatch.

pub(crate) mod input;

use std::collections::VecDeque;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, Weak};

use rune_core::{FxHashMap, FxHashSet};
use rune_x11::{
    self as x11, Event as XrbEvent, sync,
    xproto::{self, EventMask},
};

use crate::event::{
    DeviceEvent, DeviceEvents, DeviceId, ElementState, Ime, Modifiers, RawKeyEvent, TouchPhase,
    WindowEvent,
};
use crate::keyboard::scancode;
use crate::platform::x11::{
    X11ConfigureOutcome, X11MapOrVisibleAction, evaluate_x11_configure_notify,
};
use crate::window::WindowId;
use crate::unix::EventSink;
use crate::unix::xkb;

use super::connection::XConnection;
use super::dnd::{Dnd, DndDataParseError, DndState};
use super::input::DeviceValuators;
use super::make_window_id;
use super::window::{X11WindowInner, X11WindowState};
use super::xim::{ImeEvent, ImeRequest, XimDrainedEvent, XimManager};

/// In-flight `XdndSelection` conversion request awaiting a matching `SelectionNotify`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PendingDndRequest {
    pub(crate) requestor: xproto::Window,
    pub(crate) source: xproto::Window,
    pub(crate) target: xproto::Atom,
    pub(crate) time: xproto::Timestamp,
}

/// Stateful X11 event translator owning XKB, XDND, XI2 valuators, and XIM generation gating.
pub(crate) struct X11EventProcessor {
    pub(crate) xconn: Arc<XConnection>,
    pub(crate) xkb: xkb::KeyboardContext,
    pub(crate) dnd: Dnd,
    pub(crate) pending_dnd_request: Option<PendingDndRequest>,
    pub(crate) valuators: DeviceValuators,
    pub(crate) xim: Option<XimManager>,
    pub(crate) ime_rx: Receiver<ImeRequest>,
    pub(crate) pending_ime_events: VecDeque<(u32, ImeEvent, u64)>,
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
        Self {
            xconn,
            xkb,
            dnd,
            pending_dnd_request: None,
            valuators,
            xim,
            ime_rx,
            pending_ime_events: VecDeque::new(),
            pending_xim_drained: VecDeque::new(),
            composing_windows: FxHashSet::default(),
            ime_generations: FxHashMap::default(),
            pressed_keys: FxHashSet::default(),
            active_window: None,
            device_events: DeviceEvents::default(),
            events_sink: EventSink::new(),
        }
    }

    pub(crate) fn has_pending_ime_events(&self) -> bool {
        !self.pending_ime_events.is_empty()
            || !self.pending_xim_drained.is_empty()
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
                self.pending_ime_events.push_back((win, ev, generation));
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
            None => return,
        };
        for item in drained {
            let win = match &item {
                XimDrainedEvent::Commit(w, _) => *w,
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
        self.collect_xim_queue();

        let ime_count = self.pending_ime_events.len();
        for _ in 0..ime_count {
            self.process_ime_requests();
            let Some((win, ev, generation)) = self.pending_ime_events.pop_front() else {
                break;
            };
            let is_current = generation == self.ime_generation(win);
            let is_focused = self.active_window == Some(win);
            let is_allowed = self.xim.as_ref().is_some_and(|xim| xim.is_ime_allowed(win));
            let wid = make_window_id(win);
            let translated = match ev {
                ImeEvent::Enabled => WindowEvent::Ime(Ime::Enabled),
                ImeEvent::Start => {
                    if !is_current || !is_focused || !is_allowed {
                        self.composing_windows.remove(&win);
                        continue;
                    }
                    self.composing_windows.insert(win);
                    WindowEvent::Ime(Ime::Preedit(String::new(), Some((0, 0))))
                }
                ImeEvent::Update(text, pos) => {
                    if !is_current
                        || !is_focused
                        || !is_allowed
                        || !self.composing_windows.contains(&win)
                    {
                        continue;
                    }
                    WindowEvent::Ime(Ime::Preedit(text, Some((pos, pos))))
                }
                ImeEvent::End => {
                    if !is_current {
                        continue;
                    }
                    self.composing_windows.remove(&win);
                    if !is_focused || !is_allowed {
                        continue;
                    }
                    WindowEvent::Ime(Ime::Preedit(String::new(), None))
                }
                ImeEvent::Disabled => {
                    if is_current {
                        self.composing_windows.remove(&win);
                    }
                    WindowEvent::Ime(Ime::Disabled)
                }
            };
            emit(wid, translated);
        }

        let xim_count = self.pending_xim_drained.len();
        for _ in 0..xim_count {
            self.process_ime_requests();
            let Some((item, generation)) = self.pending_xim_drained.pop_front() else {
                break;
            };
            match item {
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
            XrbEvent::SelectionNotify(ev) => self.on_selection_notify(&ev, windows),
            XrbEvent::ConfigureNotify(ev) => self.on_configure_notify(&ev, windows),
            XrbEvent::ReparentNotify(ev) => self.on_reparent_notify(&ev, windows),
            XrbEvent::MapNotify(ev) => {
                if let Some(win) = windows.get(&ev.window).and_then(Weak::upgrade) {
                    if let Some(action) = apply_map_notify_state(&win.state, &ev) {
                        win.redraw_requested.store(true, std::sync::atomic::Ordering::Release);
                        win.finish_mapped_or_visible(action);
                    }
                }
            }
            XrbEvent::DestroyNotify(ev) => {
                self.on_window_destroyed(ev.window);
                self.ime_generations.remove(&ev.window);
                if self
                    .pending_dnd_request
                    .is_some_and(|req| req.requestor == ev.window || req.source == ev.window)
                {
                    self.pending_dnd_request = None;
                }
                if let Some(xim) = self.xim.as_mut() {
                    xim.remove_context(ev.window);
                }
                if windows.contains_key(&ev.window) {
                    self.events_sink
                        .push_window_event(WindowEvent::Destroyed, make_window_id(ev.window));
                }
            }
            XrbEvent::PropertyNotify(ev) => self.on_property_notify(&ev, windows),
            XrbEvent::VisibilityNotify(ev) => {
                if let Some(win) = windows.get(&ev.window).and_then(Weak::upgrade) {
                    win.on_mapped_or_visible();
                }
            }
            XrbEvent::Expose(ev) => {
                if ev.count == 0 {
                    if let Some(win) = windows.get(&ev.window).and_then(Weak::upgrade) {
                        win.redraw_requested.store(true, std::sync::atomic::Ordering::Release);
                    }
                }
            }
            XrbEvent::KeyPress(ev) => self.on_key_event(&ev, true, windows),
            XrbEvent::KeyRelease(ev) => self.on_key_event(&ev, false, windows),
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
            XrbEvent::XinputFocusIn(ev) => self.on_xi_focus_in(&ev, windows),
            XrbEvent::XinputFocusOut(ev) => self.on_xi_focus_out(&ev, windows),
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
                    if let Some(active) = self.active_window {
                        self.events_sink.push_window_event(
                            WindowEvent::ModifiersChanged(Modifiers::from(st.modifiers())),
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
        self.collect_xim_queue();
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

    fn reset_dnd(&mut self) {
        self.dnd.reset();
        self.pending_dnd_request = None;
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

        if ev.type_ == atoms.XdndEnter {
            let source = data[0];
            let flags = data[1];
            let version = flags >> 24;
            if version > 5 || source == x11::NONE {
                return;
            }
            self.reset_dnd();
            self.dnd.version = Some(version);
            let has_type_list = (flags & 1) != 0;
            let types = if has_type_list {
                self.dnd.get_type_list(source)
            } else {
                vec![data[2], data[3], data[4]]
            };
            self.dnd.type_list = Some(types);
            self.dnd.source_window = Some(source);
        } else if ev.type_ == atoms.XdndPosition {
            let source = data[0];
            if self.dnd.source_window != Some(source) {
                if source != x11::NONE {
                    self.dnd.send_status(ev.window, source, DndState::Rejected);
                    self.xconn.xcb().flush().ok();
                }
                return;
            }
            let time = if self.dnd.version.unwrap_or(0) >= 1 { data[3] } else { x11::CURRENT_TIME };
            let wants_uri = self
                .dnd
                .type_list
                .as_ref()
                .is_some_and(|list| list.contains(&atoms.TextUriList));
            if wants_uri {
                if self.dnd.result.is_none() {
                    self.pending_dnd_request = Some(PendingDndRequest {
                        requestor: ev.window,
                        source,
                        target: atoms.TextUriList,
                        time,
                    });
                    self.dnd.convert_selection(ev.window, time);
                }
                let status = Dnd::status_state(self.dnd.result.as_ref());
                self.dnd.send_status(ev.window, source, status);
            } else {
                self.dnd.send_status(ev.window, source, DndState::Rejected);
            }
            self.xconn.xcb().flush().ok();
        } else if ev.type_ == atoms.XdndDrop {
            let source = data[0];
            if self.dnd.source_window != Some(source) {
                if source != x11::NONE {
                    self.dnd.send_finished(ev.window, source, DndState::Rejected);
                    self.xconn.xcb().flush().ok();
                }
                return;
            }
            let wid = make_window_id(ev.window);
            let state = Dnd::finish_state(self.dnd.result.as_ref());
            if let Some(Ok(ref paths)) = self.dnd.result {
                for path in paths {
                    self.events_sink
                        .push_window_event(WindowEvent::DroppedFile(path.clone()), wid);
                }
            }
            self.dnd.send_finished(ev.window, source, state);
            self.reset_dnd();
            self.xconn.xcb().flush().ok();
        } else if ev.type_ == atoms.XdndLeave {
            let source = data[0];
            if self.dnd.source_window == Some(source) {
                self.reset_dnd();
                self.events_sink.push_window_event(
                    WindowEvent::HoveredFileCancelled,
                    make_window_id(ev.window),
                );
            }
        }
    }

    fn on_selection_notify(
        &mut self,
        ev: &xproto::SelectionNotifyEvent,
        windows: &FxHashMap<u32, Weak<X11WindowInner>>,
    ) {
        let atoms = self.xconn.atoms();
        if ev.selection != atoms.XdndSelection
            || !windows.contains_key(&ev.requestor)
            || !matches_pending_dnd_request(
                self.pending_dnd_request,
                self.dnd.source_window,
                ev.requestor,
                ev.target,
                ev.time,
            )
            || (ev.property != x11::NONE && ev.property != atoms.XdndSelection)
        {
            return;
        }
        self.pending_dnd_request = None;
        if ev.property == x11::NONE {
            self.dnd.result = Some(Err(DndDataParseError::EmptyData));
            return;
        }
        let parsed = match self.dnd.read_data(ev.requestor) {
            Some(data) => {
                let parsed = Dnd::parse_data(&data);
                if let Ok(ref paths) = parsed {
                    let wid = make_window_id(ev.requestor);
                    for path in paths {
                        self.events_sink
                            .push_window_event(WindowEvent::HoveredFile(path.clone()), wid);
                    }
                }
                parsed
            }
            None => Err(DndDataParseError::EmptyData),
        };
        self.dnd.result = Some(parsed);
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
        } else if ev.atom == atoms._NET_WM_STATE
            || ev.atom == atoms._NET_WM_ALLOWED_ACTIONS
            || ev.atom == atoms._GTK_EDGE_CONSTRAINTS
            || ev.atom == atoms._NET_FRAME_EXTENTS
        {
            if let Some(win) = windows.get(&ev.window).and_then(Weak::upgrade) {
                win.mark_wm_state_changed();
                win.redraw_requested.store(true, std::sync::atomic::Ordering::Release);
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

/// Returns `true` when a `SelectionNotify` reply matches the pending `XdndSelection` conversion
/// request for the active drag source window.
///
/// Per ICCCM §2.2, owners echo the requested `target` and `time` from `SelectionRequest`, so
/// non-zero timestamps must match strictly; when the request used `CURRENT_TIME` (e.g. XDND v0),
/// any reply timestamp is accepted in case a source substitutes its own timestamp instead of `0`.
fn matches_pending_dnd_request(
    pending: Option<PendingDndRequest>,
    source_window: Option<xproto::Window>,
    requestor: xproto::Window,
    target: xproto::Atom,
    time: xproto::Timestamp,
) -> bool {
    let Some(req) = pending else {
        return false;
    };
    source_window == Some(req.source)
        && requestor == req.requestor
        && target == req.target
        && (req.time == x11::CURRENT_TIME || time == req.time)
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
