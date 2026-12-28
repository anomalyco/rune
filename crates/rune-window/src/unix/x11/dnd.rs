//! Hardened X11 XDND v5 file drag-and-drop protocol and `text/uri-list` parser.

use std::path::{Path, PathBuf};
use std::str::Utf8Error;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use rune_core::FxHashMap;
use rune_x11::{self as x11, xproto::{self, EventMask}};

use crate::event::WindowEvent;
use crate::platform::x11::{
    PositionDecision, X11DndAction, X11DndOfferEvent, decode_xdnd_position_root,
    lookup_x11_promised_drag, pack_dnd_drop_root, plan_dnd_enter_cleanup,
};

use super::connection::XConnection;
use super::events::{PendingDndRequest, X11EventProcessor};
use super::make_window_id;
use super::window::X11WindowInner;

mod offer;

/// Maximum `text/uri-list` payload size read from `XdndSelection` (`1 MiB`).
pub(crate) const MAX_DND_URI_LIST_BYTES: usize = 1024 * 1024;

/// XDND acceptance state sent in `XdndStatus` / `XdndFinished`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DndState {
    Accepted(X11DndAction),
    Rejected,
}

#[inline]
pub(crate) fn xdnd_action_atom(atoms: &super::atoms::Atoms, action: X11DndAction) -> xproto::Atom {
    match action {
        X11DndAction::Copy => atoms.XdndActionCopy,
        X11DndAction::Move => atoms.XdndActionMove,
        X11DndAction::Link => atoms.XdndActionLink,
        X11DndAction::Ask => atoms.XdndActionAsk,
        X11DndAction::Private => atoms.XdndActionPrivate,
    }
}

/// Error returned when parsing a `text/uri-list` payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DndDataParseError {
    EmptyData,
    InvalidUtf8(Utf8Error),
    HostnameSpecified(String),
    UnexpectedProtocol(String),
}

impl From<Utf8Error> for DndDataParseError {
    fn from(err: Utf8Error) -> Self {
        Self::InvalidUtf8(err)
    }
}

pub(crate) fn send_xdnd_status(
    xconn: &XConnection,
    this_window: xproto::Window,
    target_window: xproto::Window,
    state: DndState,
) {
    let atoms = xconn.atoms();
    let (flags, action) = match state {
        DndState::Accepted(act) => (1u32, xdnd_action_atom(atoms, act)),
        DndState::Rejected => (0u32, x11::NONE),
    };
    xconn.send_client_msg(
        target_window,
        target_window,
        atoms.XdndStatus,
        EventMask::NO_EVENT,
        [this_window, flags, 0, 0, action],
    );
}

pub(crate) fn send_xdnd_status_count(
    xconn: &XConnection,
    this_window: xproto::Window,
    target_window: xproto::Window,
    state: DndState,
    count: u32,
) {
    if target_window == x11::NONE || count == 0 {
        return;
    }
    for _ in 0..count {
        send_xdnd_status(xconn, this_window, target_window, state);
    }
}

/// Active XDND v5 session state.
pub(crate) struct Dnd {
    xconn: Arc<XConnection>,
    pub(crate) version: Option<u32>,
    pub(crate) type_list: Option<Vec<xproto::Atom>>,
    pub(crate) source_window: Option<xproto::Window>,
    pub(crate) target_window: Option<xproto::Window>,
    pub(crate) result: Option<Result<Vec<PathBuf>, DndDataParseError>>,
    pub(crate) promised: Option<(Vec<PathBuf>, Arc<AtomicBool>)>,
    pub(crate) hover_emitted: bool,
    pub(crate) last_root_pos: Option<(i16, i16)>,
    pub(crate) mime_names: Option<Vec<(String, xproto::Atom)>>,
    pub(crate) offer_mode: bool,
    pub(crate) offer_hover_emitted: bool,
    pub(crate) last_action: Option<X11DndAction>,
}

impl Dnd {
    pub(crate) fn new(xconn: Arc<XConnection>) -> Self {
        Self {
            xconn,
            version: None,
            type_list: None,
            source_window: None,
            target_window: None,
            result: None,
            promised: None,
            hover_emitted: false,
            last_root_pos: None,
            mime_names: None,
            offer_mode: false,
            offer_hover_emitted: false,
            last_action: None,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.version = None;
        self.type_list = None;
        self.source_window = None;
        self.target_window = None;
        self.result = None;
        self.promised = None;
        self.hover_emitted = false;
        self.last_root_pos = None;
        self.mime_names = None;
        self.offer_mode = false;
        self.offer_hover_emitted = false;
        self.last_action = None;
    }

    pub(crate) fn selection_owner(&self) -> Option<xproto::Window> {
        let owner = self
            .xconn
            .xcb()
            .get_selection_owner(self.xconn.atoms().XdndSelection)
            .ok()?
            .reply()
            .ok()?
            .owner;
        Some(owner)
    }

    pub(crate) fn send_status(
        &self,
        this_window: xproto::Window,
        target_window: xproto::Window,
        state: DndState,
    ) {
        send_xdnd_status(&self.xconn, this_window, target_window, state);
    }

    pub(crate) fn send_finished(
        &self,
        this_window: xproto::Window,
        target_window: xproto::Window,
        state: DndState,
    ) {
        offer::send_xdnd_finished(&self.xconn, this_window, target_window, state);
    }

    pub(crate) fn get_type_list(&self, source_window: xproto::Window) -> Vec<xproto::Atom> {
        let atoms = self.xconn.atoms();
        self.xconn
            .get_property_u32(source_window, atoms.XdndTypeList, xproto::AtomEnum::ATOM.into())
            .unwrap_or_default()
    }

    pub(crate) fn convert_selection(&self, window: xproto::Window, time: u32) {
        let atoms = self.xconn.atoms();
        if let Ok(c) = self.xconn.xcb().convert_selection(
            window,
            atoms.XdndSelection,
            atoms.TextUriList,
            atoms.XdndSelection,
            time,
        ) {
            c.ignore_error();
        }
    }

    pub(crate) fn read_data(&self, window: xproto::Window) -> Option<Vec<u8>> {
        let atoms = self.xconn.atoms();
        self.xconn.get_property_bytes_bounded(
            window,
            atoms.XdndSelection,
            atoms.TextUriList,
            true,
            MAX_DND_URI_LIST_BYTES,
        )
    }

    /// Returns the `XdndStatus` acceptance state for the current drag payload.
    pub(crate) fn status_state(
        result: Option<&Result<Vec<PathBuf>, DndDataParseError>>,
    ) -> DndState {
        match result {
            None => DndState::Accepted(X11DndAction::Private),
            Some(Ok(paths)) if !paths.is_empty() => DndState::Accepted(X11DndAction::Private),
            _ => DndState::Rejected,
        }
    }

    /// Returns the `XdndFinished` acceptance state for a completed drop.
    pub(crate) fn finish_state(
        result: Option<&Result<Vec<PathBuf>, DndDataParseError>>,
    ) -> DndState {
        match result {
            Some(Ok(paths)) if !paths.is_empty() => DndState::Accepted(X11DndAction::Private),
            _ => DndState::Rejected,
        }
    }

    /// Parses RFC 2483 `text/uri-list` data, supporting `file:///` and `file://localhost/`,
    /// percent-decoding, and non-canonicalized fallbacks without rejecting sibling paths.
    pub(crate) fn parse_data(data: &[u8]) -> Result<Vec<PathBuf>, DndDataParseError> {
        let mut trimmed = data;
        while let Some(rest) = trimmed.strip_suffix(&[0]) {
            trimmed = rest;
        }
        if trimmed.is_empty() {
            return Err(DndDataParseError::EmptyData);
        }

        let mut path_list = Vec::new();
        let mut first_err = None;
        for raw_line in trimmed.split(|&b| b == b'\n') {
            let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
            if line.is_empty() || line.starts_with(b"#") {
                continue;
            }
            let path_bytes = if line.len() >= 7 && line[..7].eq_ignore_ascii_case(b"file://") {
                let after_scheme = &line[7..];
                if after_scheme.starts_with(b"/") {
                    after_scheme
                } else if after_scheme.len() >= 10
                    && after_scheme[..10].eq_ignore_ascii_case(b"localhost/")
                {
                    &after_scheme[9..]
                } else {
                    first_err.get_or_insert_with(|| match decode_percent_utf8(after_scheme) {
                        Ok(host) => DndDataParseError::HostnameSpecified(host),
                        Err(err) => DndDataParseError::InvalidUtf8(err),
                    });
                    continue;
                }
            } else {
                first_err.get_or_insert_with(|| match decode_percent_utf8(line) {
                    Ok(uri) => DndDataParseError::UnexpectedProtocol(uri),
                    Err(err) => DndDataParseError::InvalidUtf8(err),
                });
                continue;
            };

            let path_str = match decode_percent_utf8(path_bytes) {
                Ok(decoded) => decoded,
                Err(err) => {
                    first_err.get_or_insert(DndDataParseError::InvalidUtf8(err));
                    continue;
                }
            };
            if path_str.contains('\0') {
                continue;
            }
            let path = Path::new(&path_str)
                .canonicalize()
                .unwrap_or_else(|_| PathBuf::from(&path_str));
            path_list.push(path);
        }

        if !path_list.is_empty() {
            Ok(path_list)
        } else {
            Err(first_err.unwrap_or(DndDataParseError::EmptyData))
        }
    }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_percent_utf8(input: &[u8]) -> Result<String, Utf8Error> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'%' && i + 2 < input.len() {
            if let (Some(hi), Some(lo)) = (hex_val(input[i + 1]), hex_val(input[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(input[i]);
        i += 1;
    }
    let s = std::str::from_utf8(&out)?;
    Ok(s.to_owned())
}


impl X11EventProcessor {
    pub(crate) fn reset_dnd(&mut self) {
        self.dnd.reset();
        self.pending_dnd_request = None;
    }

    pub(crate) fn on_dnd_window_destroyed(
        &mut self,
        window: xproto::Window,
        windows: &FxHashMap<u32, Weak<X11WindowInner>>,
    ) {
        for w in windows.values().filter_map(Weak::upgrade) {
            w.on_dnd_offer_source_destroyed(window);
        }
        if let Some(req) = self.pending_dnd_request
            && (req.requestor == window || req.source == window)
        {
            if req.for_drop && req.requestor == window && req.source != x11::NONE {
                self.dnd.send_finished(req.requestor, req.source, DndState::Rejected);
                self.xconn.xcb().flush().ok();
            }
            self.reset_dnd();
        } else if self.dnd.source_window == Some(window) || self.dnd.target_window == Some(window) {
            self.reset_dnd();
        }
    }

    pub(crate) fn on_dnd_client_message(
        &mut self,
        ev: &xproto::ClientMessageEvent,
        windows: &FxHashMap<u32, Weak<X11WindowInner>>,
    ) {
        let atoms = self.xconn.atoms();
        let data = ev.data.as_data32();

        if ev.type_ == atoms.XdndEnter {
            let source = data[0];
            let flags = data[1];
            let version = flags >> 24;
            if version > 5 || source == x11::NONE {
                return;
            }
            let prev_target = self.dnd.target_window;
            let pending_drop = self
                .pending_dnd_request
                .take()
                .filter(|r| r.for_drop)
                .map(|r| (r.requestor, r.source));
            let cleanup =
                plan_dnd_enter_cleanup(pending_drop, prev_target, self.dnd.hover_emitted);
            if let Some((requestor, old_source)) = cleanup.reject_finished {
                self.dnd.send_finished(requestor, old_source, DndState::Rejected);
                self.xconn.xcb().flush().ok();
            }
            if let Some(prev) = cleanup.cancel_hover_window {
                self.events_sink
                    .push_window_event(WindowEvent::HoveredFileCancelled, make_window_id(prev));
            }
            if self.dnd.offer_hover_emitted
                && let Some(prev) = prev_target
                && let Some(prev_win) = windows.get(&prev).and_then(Weak::upgrade)
            {
                prev_win.push_dnd_offer_event(X11DndOfferEvent::Leave);
            }
            if let Some(prev) = prev_target
                && prev != ev.window
                && let Some(prev_win) = windows.get(&prev).and_then(Weak::upgrade)
            {
                prev_win.clear_dnd_session();
            }
            self.reset_dnd();
            if let Some(win) = windows.get(&ev.window).and_then(Weak::upgrade) {
                win.clear_dnd_session();
                win.finish_dnd_offer(None);
            }
            self.dnd.version = Some(version);
            self.dnd.target_window = Some(ev.window);
            let has_type_list = (flags & 1) != 0;
            let types = if has_type_list {
                self.dnd.get_type_list(source)
            } else {
                vec![data[2], data[3], data[4]]
            };
            self.dnd.type_list = Some(types);
            self.dnd.source_window = Some(source);
            if let Some(entry) = lookup_x11_promised_drag(source)
                && self.dnd.selection_owner() == Some(source)
            {
                self.dnd.promised = Some(entry);
            }
        } else if ev.type_ == atoms.XdndPosition {
            self.on_xdnd_position(ev, data, windows);
        } else if ev.type_ == atoms.XdndDrop {
            self.on_xdnd_drop(ev, data, windows);
        } else if ev.type_ == atoms.XdndLeave {
            let source = data[0];
            if self.dnd.source_window == Some(source) {
                let emit_cancel = !self.dnd.offer_mode
                    && (self.dnd.promised.is_none() || self.dnd.hover_emitted);
                if let Some(win) = windows.get(&ev.window).and_then(Weak::upgrade) {
                    win.clear_dnd_session();
                    if self.dnd.offer_hover_emitted {
                        win.push_dnd_offer_event(X11DndOfferEvent::Leave);
                    }
                }
                if let Some(req) = self.pending_dnd_request.filter(|r| r.for_drop) {
                    self.dnd.send_finished(req.requestor, req.source, DndState::Rejected);
                    self.xconn.xcb().flush().ok();
                }
                self.reset_dnd();
                if emit_cancel {
                    self.events_sink.push_window_event(
                        WindowEvent::HoveredFileCancelled,
                        make_window_id(ev.window),
                    );
                }
            }
        }
    }

    fn on_xdnd_position(
        &mut self,
        ev: &xproto::ClientMessageEvent,
        data: [u32; 5],
        windows: &FxHashMap<u32, Weak<X11WindowInner>>,
    ) {
        let source = data[0];
        if self.dnd.source_window != Some(source) {
            if source != x11::NONE {
                self.dnd.send_status(ev.window, source, DndState::Rejected);
                self.xconn.xcb().flush().ok();
            }
            return;
        }
        let pos = decode_xdnd_position_root(data[2]);
        let pos_changed = self.dnd.last_root_pos != Some(pos);
        self.dnd.last_root_pos = Some(pos);
        let atoms = self.xconn.atoms();
        let has_uri = self
            .dnd
            .type_list
            .as_ref()
            .is_some_and(|list| list.contains(&atoms.TextUriList));
        let win = windows.get(&ev.window).and_then(Weak::upgrade);
        let (wants_files, wants_mimes) =
            win.as_ref().map_or((true, false), |w| w.dnd_offer_interest());
        let action = offer::decode_xdnd_action(atoms, self.dnd.version.unwrap_or(0), data[4]);
        let use_offer_mode = self.dnd.promised.is_none()
            && wants_mimes
            && (self.dnd.offer_mode || !has_uri || !wants_files);
        let time = if self.dnd.version.unwrap_or(0) >= 1 { data[3] } else { x11::CURRENT_TIME };
        if use_offer_mode && let Some(win) = win.as_ref() {
            self.on_xdnd_offer_position(ev.window, source, pos, pos_changed, time, action, win);
            return;
        }
        if !has_uri {
            self.dnd.send_status(ev.window, source, DndState::Rejected);
            self.xconn.xcb().flush().ok();
            return;
        }
        self.dnd.last_action = action;
        if let Some((ref paths, _)) = self.dnd.promised {
            if !self.dnd.hover_emitted {
                let wid = make_window_id(ev.window);
                for path in paths {
                    self.events_sink
                        .push_window_event(WindowEvent::HoveredFile(path.clone()), wid);
                }
                self.dnd.hover_emitted = true;
            }
            let Some(win) = windows.get(&ev.window).and_then(Weak::upgrade) else {
                self.dnd.send_status(ev.window, source, DndState::Rejected);
                self.xconn.xcb().flush().ok();
                return;
            };
            win.dnd_hover_root.store(pack_dnd_drop_root(pos.0, pos.1), Ordering::Release);
            let managed = win.dnd_feedback_managed.load(Ordering::Acquire);
            let outcome = win.dnd_feedback.on_position(source, !pos_changed, managed);
            if let Some((old_source, old_count)) = outcome.displaced {
                send_xdnd_status_count(
                    &self.xconn,
                    ev.window,
                    old_source,
                    DndState::Rejected,
                    old_count,
                );
            }
            match outcome.decision {
                PositionDecision::Reply { source: reply_src, count, accepted } => {
                    let state = if accepted {
                        DndState::Accepted(win.dnd_feedback.action())
                    } else {
                        DndState::Rejected
                    };
                    send_xdnd_status_count(&self.xconn, ev.window, reply_src, state, count);
                }
                PositionDecision::Defer => {
                    win.redraw_requested.store(true, Ordering::Release);
                    win.wake_pipe.wake();
                }
            }
            self.xconn.xcb().flush().ok();
            return;
        }
        if self.dnd.result.is_none() {
            self.pending_dnd_request = Some(PendingDndRequest {
                requestor: ev.window,
                source,
                target: atoms.TextUriList,
                time,
                for_drop: false,
            });
            self.dnd.convert_selection(ev.window, time);
        }
        let status = match Dnd::status_state(self.dnd.result.as_ref()) {
            DndState::Accepted(fallback) => {
                let win = windows.get(&ev.window).and_then(Weak::upgrade);
                match win.as_ref().and_then(|w| w.dnd_feedback.explicit_action()) {
                    Some(Some(action)) => DndState::Accepted(action),
                    Some(None) => DndState::Rejected,
                    None => DndState::Accepted(fallback),
                }
            }
            DndState::Rejected => DndState::Rejected,
        };
        self.dnd.send_status(ev.window, source, status);
        self.xconn.xcb().flush().ok();
    }

    fn on_xdnd_drop(
        &mut self,
        ev: &xproto::ClientMessageEvent,
        data: [u32; 5],
        windows: &FxHashMap<u32, Weak<X11WindowInner>>,
    ) {
        let source = data[0];
        if self.dnd.source_window != Some(source) {
            if source != x11::NONE {
                self.dnd.send_finished(ev.window, source, DndState::Rejected);
                self.xconn.xcb().flush().ok();
            }
            return;
        }
        if self.dnd.offer_mode {
            let drop_time =
                if self.dnd.version.unwrap_or(0) >= 1 { data[2] } else { x11::CURRENT_TIME };
            let win = windows.get(&ev.window).and_then(Weak::upgrade);
            self.on_xdnd_offer_drop(ev.window, source, drop_time, win.as_deref());
            return;
        }
        if let Some((_, ref drop_released)) = self.dnd.promised {
            if self.pending_dnd_request.is_some_and(|req| req.for_drop) {
                return;
            }
            let win = windows.get(&ev.window).and_then(Weak::upgrade);
            let released = drop_released.load(Ordering::Acquire);
            let accepted = win.as_ref().is_some_and(|w| {
                let managed = w.dnd_feedback_managed.load(Ordering::Acquire);
                w.dnd_feedback.accept_drop(released, managed)
            });
            if !accepted {
                if let Some(w) = win.as_ref() {
                    w.clear_dnd_session();
                }
                if self.dnd.hover_emitted {
                    self.events_sink.push_window_event(
                        WindowEvent::HoveredFileCancelled,
                        make_window_id(ev.window),
                    );
                }
                self.dnd.send_finished(ev.window, source, DndState::Rejected);
                self.reset_dnd();
                self.xconn.xcb().flush().ok();
                return;
            }
            if let Some(w) = win.as_ref() {
                w.dnd_hover_root.store(0, Ordering::Release);
                if let Some((rx, ry)) = self.dnd.last_root_pos {
                    w.dnd_drop_root.store(pack_dnd_drop_root(rx, ry), Ordering::Release);
                }
            }
            let drop_time =
                if self.dnd.version.unwrap_or(0) >= 1 { data[2] } else { x11::CURRENT_TIME };
            let target = self.xconn.atoms().TextUriList;
            self.pending_dnd_request = Some(PendingDndRequest {
                requestor: ev.window,
                source,
                target,
                time: drop_time,
                for_drop: true,
            });
            self.dnd.convert_selection(ev.window, drop_time);
            self.xconn.xcb().flush().ok();
            return;
        }
        let wid = make_window_id(ev.window);
        let win = windows.get(&ev.window).and_then(Weak::upgrade);
        let state = match Dnd::finish_state(self.dnd.result.as_ref()) {
            DndState::Accepted(fallback) => {
                match win.as_ref().and_then(|w| w.dnd_feedback.explicit_action()) {
                    Some(Some(action)) => DndState::Accepted(action),
                    Some(None) => DndState::Rejected,
                    None => DndState::Accepted(fallback),
                }
            }
            DndState::Rejected => DndState::Rejected,
        };
        if matches!(state, DndState::Accepted(_))
            && let Some(Ok(ref paths)) = self.dnd.result
        {
            for path in paths {
                self.events_sink.push_window_event(WindowEvent::DroppedFile(path.clone()), wid);
            }
        } else if self.dnd.hover_emitted {
            self.events_sink.push_window_event(WindowEvent::HoveredFileCancelled, wid);
        }
        if let Some(w) = win.as_ref() {
            w.clear_dnd_session();
        }
        self.dnd.send_finished(ev.window, source, state);
        self.reset_dnd();
        self.xconn.xcb().flush().ok();
    }

    pub(crate) fn on_dnd_selection_notify(
        &mut self,
        ev: &xproto::SelectionNotifyEvent,
        windows: &FxHashMap<u32, Weak<X11WindowInner>>,
    ) {
        if let Some(win) = windows.get(&ev.requestor).and_then(Weak::upgrade)
            && win.on_dnd_offer_selection_notify(ev)
        {
            return;
        }
        let Some(req) = self.pending_dnd_request else {
            return;
        };
        let atoms = self.xconn.atoms();
        if ev.selection != atoms.XdndSelection
            || !windows.contains_key(&ev.requestor)
            || !matches_pending_dnd_request(
                Some(req),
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
        if req.for_drop {
            let parsed = if ev.property == x11::NONE {
                Err(DndDataParseError::EmptyData)
            } else {
                match self.dnd.read_data(ev.requestor) {
                    Some(data) => Dnd::parse_data(&data),
                    None => Err(DndDataParseError::EmptyData),
                }
            };
            let wid = make_window_id(ev.requestor);
            match parsed {
                Ok(paths) if !paths.is_empty() => {
                    for path in paths {
                        self.events_sink.push_window_event(WindowEvent::DroppedFile(path), wid);
                    }
                    let action = windows
                        .get(&ev.requestor)
                        .and_then(Weak::upgrade)
                        .map_or(X11DndAction::Private, |w| w.dnd_feedback.action());
                    self.dnd.send_finished(ev.requestor, req.source, DndState::Accepted(action));
                }
                _ => {
                    if let Some(win) = windows.get(&ev.requestor).and_then(Weak::upgrade) {
                        win.clear_dnd_session();
                    }
                    if self.dnd.hover_emitted {
                        self.events_sink
                            .push_window_event(WindowEvent::HoveredFileCancelled, wid);
                    }
                    self.dnd.send_finished(ev.requestor, req.source, DndState::Rejected);
                }
            }
            self.reset_dnd();
            self.xconn.xcb().flush().ok();
            return;
        }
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
        if matches!(
            parsed,
            Err(DndDataParseError::UnexpectedProtocol(_) | DndDataParseError::HostnameSpecified(_))
        ) && let Some(win) = windows.get(&ev.requestor).and_then(Weak::upgrade)
            && win.dnd_offer_interest().1
            && let Some(pos) = self.dnd.last_root_pos
        {
            self.dnd.result = Some(parsed);
            let action = self.dnd.last_action;
            self.on_xdnd_offer_position(ev.requestor, req.source, pos, false, req.time, action, &win);
            return;
        }
        self.dnd.result = Some(parsed);
    }
}

/// Returns `true` when a `SelectionNotify` reply matches the pending `XdndSelection` conversion
/// request for the active drag source window.
///
/// Per ICCCM §2.2, owners echo the requested `target` and `time` from `SelectionRequest`, so
/// non-zero timestamps must match strictly; when the request used `CURRENT_TIME` (e.g. XDND v0),
/// any reply timestamp is accepted in case a source substitutes its own timestamp instead of `0`.
pub(crate) fn matches_pending_dnd_request(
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
