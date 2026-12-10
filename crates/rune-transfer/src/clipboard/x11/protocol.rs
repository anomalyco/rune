//! Pure X11 ICCCM/INCR selection state machine (`Atoms`, `OwnedOffer`, `ActiveIncr`, `X11State`).

#![allow(unsafe_code)]

use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

use rustc_hash::FxHashMap;
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::Event as XEvent;
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, CreateWindowAux, EventMask,
    PropMode, Property, SELECTION_NOTIFY_EVENT, SelectionNotifyEvent, SelectionRequestEvent,
    WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use super::{
    AtomCache, IncrReceiveStep, IncrReceiver, IncrSender, x11_filter_advertised_targets,
    x11_offered_target_names, x11_resolve_target_mime, x11_save_targets_names,
    x11_selection_atom, x11_should_clear_ownership,
};
use crate::clipboard::offer::{
    ClipboardOffer, MIME_PASSWORD_HINT, MIME_TEXT_PLAIN, MIME_TEXT_UTF8, SelectionKind,
    is_plain_text_mime, match_mime,
};
use crate::pipe::timeout_ms;

pub(super) const READ_TIMEOUT: Duration = Duration::from_secs(2);
const SAVE_TARGETS_TIMEOUT: Duration = Duration::from_millis(200);
const MAX_INCR_CHUNK: usize = 256 * 1024;
const MAX_ACTIVE_INCR: usize = 8;

pub(super) struct Atoms {
    pub(super) clipboard: u32,
    primary: u32,
    targets: u32,
    timestamp: u32,
    multiple: u32,
    atom_pair: u32,
    incr: u32,
    clipboard_manager: u32,
    save_targets: u32,
    password_hint: u32,
    prop_data: u32,
    prop_save: u32,
    prop_ts: u32,
}

struct OwnedOffer {
    offer: ClipboardOffer,
    secret: bool,
    timestamp: u32,
}

struct ActiveIncr {
    target_atom: u32,
    sender: IncrSender,
    deadline: Instant,
}

pub(super) struct X11State {
    pub(super) conn: RustConnection,
    pub(super) window: u32,
    pub(super) atoms: Atoms,
    chunk_size: usize,
    atom_cache: AtomCache,
    owned: Option<OwnedOffer>,
    incrs: FxHashMap<(u32, u32), ActiveIncr>,
}

impl X11State {
    pub(super) fn connect() -> Option<Self> {
        let (conn, screen_num) = RustConnection::connect(None).ok()?;
        let screen = conn.setup().roots.get(screen_num)?;
        let window = conn.generate_id().ok()?;
        let aux = CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE);
        conn.create_window(
            0,
            window,
            screen.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &aux,
        )
        .ok()?;
        let intern = |name: &[u8]| conn.intern_atom(false, name).ok().and_then(|c| c.reply().ok()).map(|r| r.atom);
        let atoms = Atoms {
            clipboard: intern(b"CLIPBOARD")?,
            primary: u32::from(AtomEnum::PRIMARY),
            targets: intern(b"TARGETS")?,
            timestamp: intern(b"TIMESTAMP")?,
            multiple: intern(b"MULTIPLE")?,
            atom_pair: intern(b"ATOM_PAIR")?,
            incr: intern(b"INCR")?,
            clipboard_manager: intern(b"CLIPBOARD_MANAGER")?,
            save_targets: intern(b"SAVE_TARGETS")?,
            password_hint: intern(MIME_PASSWORD_HINT.as_bytes())?,
            prop_data: intern(b"RUNE_CLIPBOARD_DATA")?,
            prop_save: intern(b"RUNE_SAVE_TARGETS")?,
            prop_ts: intern(b"RUNE_CLIPBOARD_TS")?,
        };
        conn.flush().ok();
        let max_req = conn.maximum_request_bytes();
        let chunk_size = (max_req / 4).clamp(4096, MAX_INCR_CHUNK);
        let atom_cache = AtomCache::with_core([
            ("CLIPBOARD", atoms.clipboard),
            ("PRIMARY", atoms.primary),
            ("TARGETS", atoms.targets),
            ("TIMESTAMP", atoms.timestamp),
            ("MULTIPLE", atoms.multiple),
            ("ATOM_PAIR", atoms.atom_pair),
            ("INCR", atoms.incr),
            ("CLIPBOARD_MANAGER", atoms.clipboard_manager),
            ("SAVE_TARGETS", atoms.save_targets),
            (MIME_PASSWORD_HINT, atoms.password_hint),
            ("RUNE_CLIPBOARD_DATA", atoms.prop_data),
            ("RUNE_SAVE_TARGETS", atoms.prop_save),
            ("RUNE_CLIPBOARD_TS", atoms.prop_ts),
        ]);
        Some(Self {
            conn,
            window,
            atoms,
            chunk_size,
            atom_cache,
            owned: None,
            incrs: FxHashMap::default(),
        })
    }

    fn intern(&mut self, name: &str) -> Option<u32> {
        if let Some(atom) = self.atom_cache.get_atom(name) {
            return Some(atom);
        }
        let atom = self.conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok()?.atom;
        if atom != x11rb::NONE {
            self.atom_cache.insert(name.to_owned(), atom);
            Some(atom)
        } else {
            None
        }
    }

    fn atom_name(&mut self, atom: u32) -> Option<String> {
        if let Some(name) = self.atom_cache.get_name(atom) {
            return Some(name.to_owned());
        }
        let raw = self.conn.get_atom_name(atom).ok()?.reply().ok()?.name;
        let name = String::from_utf8(raw).ok()?;
        self.atom_cache.insert(name.clone(), atom);
        Some(name)
    }

    fn acquire_timestamp(&mut self) -> u32 {
        if self
            .conn
            .change_property8(PropMode::REPLACE, self.window, self.atoms.prop_ts, AtomEnum::STRING, &[])
            .is_err()
        {
            return x11rb::CURRENT_TIME;
        }
        self.conn.flush().ok();
        let deadline = rune_core::time::now() + Duration::from_millis(100);
        let fd = self.conn.stream().as_raw_fd();
        loop {
            while let Ok(Some(ev)) = self.conn.poll_for_event() {
                if let XEvent::PropertyNotify(pn) = ev
                    && pn.window == self.window
                    && pn.atom == self.atoms.prop_ts
                {
                    return pn.time;
                }
                self.handle_event(ev);
            }
            let rem = deadline.saturating_duration_since(rune_core::time::now());
            if rem.is_zero() {
                return x11rb::CURRENT_TIME;
            }
            let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            // SAFETY: `fd` is the live X11 connection socket owned by `self.conn`.
            let ret = unsafe { libc::poll(&mut pfd, 1, timeout_ms(rem)) };
            if ret <= 0 {
                return x11rb::CURRENT_TIME;
            }
        }
    }

    pub(super) fn write_offer(&mut self, offer: ClipboardOffer, secret: bool) -> Result<(), String> {
        if let Some(old) = self.owned.take() {
            old.offer.fire_lost();
        }
        self.incrs.clear();
        let ts = self.acquire_timestamp();
        self.conn
            .set_selection_owner(self.window, self.atoms.clipboard, ts)
            .map_err(|e| e.to_string())?;
        self.conn.flush().ok();
        let owner = self
            .conn
            .get_selection_owner(self.atoms.clipboard)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| e.to_string())?
            .owner;
        if owner != self.window {
            offer.fire_lost();
            return Err("X11 server rejected clipboard ownership".into());
        }
        self.owned = Some(OwnedOffer { offer, secret, timestamp: ts });
        Ok(())
    }

    pub(super) fn clear(&mut self) -> Result<(), String> {
        if let Some(old) = self.owned.take() {
            old.offer.fire_lost();
        }
        self.incrs.clear();
        self.conn
            .set_selection_owner(x11rb::NONE, self.atoms.clipboard, x11rb::CURRENT_TIME)
            .map_err(|e| e.to_string())?;
        self.conn.flush().ok();
        Ok(())
    }

    fn send_notify(&self, req: &SelectionRequestEvent, property: u32) {
        let notify = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: req.time,
            requestor: req.requestor,
            selection: req.selection,
            target: req.target,
            property,
        };
        self.conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify).ok();
        self.conn.flush().ok();
    }

    fn answer_target(&mut self, requestor: u32, target: u32, prop: u32) -> bool {
        if prop == x11rb::NONE {
            return false;
        }
        if target == self.atoms.targets {
            let Some(owned) = &self.owned else { return false };
            let formats = owned.offer.formats();
            let names = x11_offered_target_names(&formats, owned.secret);
            let mut atoms = Vec::with_capacity(4 + names.len());
            atoms.extend_from_slice(&[
                self.atoms.targets,
                self.atoms.timestamp,
                self.atoms.multiple,
                self.atoms.save_targets,
            ]);
            for name in names {
                if let Some(a) = self.intern(&name) && !atoms.contains(&a) {
                    atoms.push(a);
                }
            }
            return self
                .conn
                .change_property32(PropMode::REPLACE, requestor, prop, AtomEnum::ATOM, &atoms)
                .is_ok();
        }
        if target == self.atoms.timestamp {
            let Some(owned) = &self.owned else { return false };
            return self
                .conn
                .change_property32(PropMode::REPLACE, requestor, prop, AtomEnum::INTEGER, &[owned.timestamp])
                .is_ok();
        }
        if target == self.atoms.password_hint {
            let Some(owned) = &self.owned else { return false };
            if !owned.secret {
                return false;
            }
            return self
                .conn
                .change_property8(PropMode::REPLACE, requestor, prop, target, b"secret")
                .is_ok();
        }
        let Some(target_name) = self.atom_name(target) else { return false };
        let payload = {
            let Some(owned) = &self.owned else { return false };
            let formats = owned.offer.formats();
            let Some(mime) = x11_resolve_target_mime(&target_name, &formats) else { return false };
            owned.offer.resolve(mime)
        };
        let Some(bytes) = payload else { return false };
        if bytes.len() <= self.chunk_size {
            return self
                .conn
                .change_property8(PropMode::REPLACE, requestor, prop, target, &bytes)
                .is_ok();
        }
        // Large payload: initiate ICCCM INCR transfer.
        self.prune_stale_incrs();
        if self.incrs.len() >= MAX_ACTIVE_INCR {
            return false;
        }
        self.conn.change_window_attributes(
            requestor,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        ).ok();
        let size_hint = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        if self
            .conn
            .change_property32(PropMode::REPLACE, requestor, prop, self.atoms.incr, &[size_hint])
            .is_err()
        {
            return false;
        }
        self.incrs.insert(
            (requestor, prop),
            ActiveIncr {
                target_atom: target,
                sender: IncrSender::new(bytes, self.chunk_size),
                deadline: rune_core::time::now() + READ_TIMEOUT,
            },
        );
        true
    }

    fn handle_selection_request(&mut self, req: SelectionRequestEvent) {
        if req.selection != self.atoms.clipboard || self.owned.is_none() {
            self.send_notify(&req, x11rb::NONE);
            return;
        }
        let prop = if req.property == x11rb::NONE { req.target } else { req.property };
        if req.target == self.atoms.multiple {
            let ok = self.handle_multiple(req.requestor, prop);
            self.send_notify(&req, if ok { prop } else { x11rb::NONE });
            return;
        }
        let ok = self.answer_target(req.requestor, req.target, prop);
        self.send_notify(&req, if ok { prop } else { x11rb::NONE });
    }

    fn handle_multiple(&mut self, requestor: u32, prop: u32) -> bool {
        if prop == x11rb::NONE {
            return false;
        }
        let Some(reply) = self.conn.get_property(false, requestor, prop, AtomEnum::ANY, 0, 1024).ok().and_then(|c| c.reply().ok()) else {
            return false;
        };
        let Some(mut pairs) = reply.value32().map(|it| it.collect::<Vec<u32>>()) else {
            return false;
        };
        let mut i = 0;
        while i + 1 < pairs.len() {
            let (t, p) = (pairs[i], pairs[i + 1]);
            if !self.answer_target(requestor, t, p) {
                pairs[i + 1] = x11rb::NONE;
            }
            i += 2;
        }
        self.conn.change_property32(PropMode::REPLACE, requestor, prop, self.atoms.atom_pair, &pairs).ok();
        true
    }

    fn handle_property_delete(&mut self, window: u32, atom: u32) {
        let Some(active) = self.incrs.get_mut(&(window, atom)) else { return };
        let chunk = active.sender.next_chunk().to_vec();
        let target_atom = active.target_atom;
        let done = active.sender.is_done();
        active.deadline = rune_core::time::now() + READ_TIMEOUT;
        self.conn.change_property8(PropMode::REPLACE, window, atom, target_atom, &chunk).ok();
        self.conn.flush().ok();
        if done {
            self.incrs.remove(&(window, atom));
        }
    }

    pub(super) fn prune_stale_incrs(&mut self) {
        let now = rune_core::time::now();
        self.incrs.retain(|_, v| v.deadline > now);
    }

    pub(super) fn handle_event(&mut self, ev: XEvent) {
        match ev {
            XEvent::SelectionRequest(req) => self.handle_selection_request(req),
            XEvent::SelectionClear(sc) => {
                if x11_should_clear_ownership(sc.selection, self.atoms.clipboard, sc.owner, self.window) {
                    if let Some(old) = self.owned.take() {
                        old.offer.fire_lost();
                    }
                    self.incrs.clear();
                }
            }
            XEvent::PropertyNotify(pn) if pn.state == Property::DELETE => {
                self.handle_property_delete(pn.window, pn.atom);
            }
            _ => {}
        }
    }

    fn convert_and_read(&mut self, selection: u32, target: u32, max_bytes: usize) -> Option<(u32, Vec<u8>)> {
        self.conn.delete_property(self.window, self.atoms.prop_data).ok();
        self.conn
            .convert_selection(
                self.window,
                selection,
                target,
                self.atoms.prop_data,
                x11rb::CURRENT_TIME,
            )
            .ok()?;
        self.conn.flush().ok();
        let deadline = rune_core::time::now() + READ_TIMEOUT;
        let fd = self.conn.stream().as_raw_fd();
        let mut incr: Option<(u32, IncrReceiver)> = None;
        loop {
            while let Ok(Some(ev)) = self.conn.poll_for_event() {
                match ev {
                    XEvent::SelectionNotify(sn)
                        if sn.requestor == self.window && sn.selection == selection =>
                    {
                        if sn.property == x11rb::NONE {
                            return None;
                        }
                        let reply = self
                            .conn
                            .get_property(true, self.window, sn.property, AtomEnum::ANY, 0, (max_bytes / 4) as u32 + 1)
                            .ok()?
                            .reply()
                            .ok()?;
                        if reply.type_ == self.atoms.incr {
                            incr = Some((sn.target, IncrReceiver::new(max_bytes)));
                            self.conn.flush().ok();
                        } else if reply.bytes_after == 0 && reply.value.len() <= max_bytes {
                            return Some((reply.type_, reply.value));
                        } else {
                            return None;
                        }
                    }
                    XEvent::PropertyNotify(pn)
                        if incr.is_some()
                            && pn.window == self.window
                            && pn.atom == self.atoms.prop_data
                            && pn.state == Property::NEW_VALUE =>
                    {
                        let reply = self
                            .conn
                            .get_property(true, self.window, self.atoms.prop_data, AtomEnum::ANY, 0, (max_bytes / 4) as u32 + 1)
                            .ok()?
                            .reply()
                            .ok()?;
                        self.conn.flush().ok();
                        let Some((_, rx)) = incr.as_mut() else {
                            continue;
                        };
                        match rx.push_chunk(&reply.value) {
                            IncrReceiveStep::NeedMore => {}
                            IncrReceiveStep::Complete => {
                                if let Some((ty, rx)) = incr.take() {
                                    return Some((ty, rx.into_bytes()));
                                }
                                return None;
                            }
                            IncrReceiveStep::TooLarge => return None,
                        }
                    }
                    other => self.handle_event(other),
                }
            }
            let rem = deadline.saturating_duration_since(rune_core::time::now());
            if rem.is_zero() {
                return None;
            }
            let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            // SAFETY: `fd` is the live X11 socket owned by `self.conn`.
            let ret = unsafe { libc::poll(&mut pfd, 1, timeout_ms(rem)) };
            if ret < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                return None;
            }
        }
    }

    pub(super) fn available_formats_for(&mut self, selection: u32) -> Vec<String> {
        if selection == self.atoms.clipboard
            && let Some(owned) = &self.owned
        {
            return owned.offer.format_names();
        }
        let Some((_, raw)) = self.convert_and_read(selection, self.atoms.targets, 64 * 1024) else {
            return Vec::new();
        };
        let chunks = raw.as_chunks::<4>().0;
        let mut names = Vec::with_capacity(chunks.len());
        for &chunk in chunks {
            let atom = u32::from_ne_bytes(chunk);
            if let Some(name) = self.atom_name(atom) {
                names.push(name);
            }
        }
        x11_filter_advertised_targets(names)
    }

    fn read_selection_target(&mut self, selection: u32, target: &str, max_bytes: usize) -> Option<Vec<u8>> {
        let target_atom = self.intern(target)?;
        let (_, bytes) = self.convert_and_read(selection, target_atom, max_bytes)?;
        Some(bytes)
    }

    pub(super) fn read_target_for(&mut self, target: &str, max_bytes: usize) -> Option<Vec<u8>> {
        if let Some(owned) = &self.owned {
            return owned.offer.resolve(target).filter(|b| b.len() <= max_bytes);
        }
        self.read_selection_target(self.atoms.clipboard, target, max_bytes)
    }

    pub(super) fn read_format_for(&mut self, kind: SelectionKind, mime: &str, max_bytes: usize) -> Option<Vec<u8>> {
        if kind == SelectionKind::Clipboard
            && let Some(owned) = &self.owned
        {
            return owned.offer.resolve(mime).filter(|b| b.len() <= max_bytes);
        }
        let selection = x11_selection_atom(kind, self.atoms.clipboard, self.atoms.primary);
        let offered = self.available_formats_for(selection);
        if offered.is_empty() {
            if is_plain_text_mime(mime) {
                for probe in ["UTF8_STRING", MIME_TEXT_UTF8, MIME_TEXT_PLAIN, "STRING"] {
                    if let Some(bytes) = self.read_selection_target(selection, probe, max_bytes) {
                        return Some(bytes);
                    }
                }
                return None;
            }
            return self.read_selection_target(selection, mime, max_bytes);
        }
        let target_name = match_mime(&offered, mime)?;
        self.read_selection_target(selection, target_name, max_bytes)
    }

    /// Hands every form of a non-secret owned offer to `CLIPBOARD_MANAGER` via `SAVE_TARGETS`
    /// before shutdown.
    pub(super) fn save_targets_on_exit(&mut self) {
        let Some(owned) = &self.owned else { return };
        if owned.secret {
            return;
        }
        let mgr_owner = self
            .conn
            .get_selection_owner(self.atoms.clipboard_manager)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| r.owner)
            .unwrap_or(x11rb::NONE);
        if mgr_owner == x11rb::NONE {
            return;
        }
        let formats = owned.offer.formats();
        let names = x11_save_targets_names(&formats);
        let mut atoms = Vec::with_capacity(names.len());
        for name in names {
            if let Some(a) = self.intern(&name) && !atoms.contains(&a) {
                atoms.push(a);
            }
        }
        if atoms.is_empty() {
            return;
        }
        if self
            .conn
            .change_property32(PropMode::REPLACE, self.window, self.atoms.prop_save, AtomEnum::ATOM, &atoms)
            .is_err()
        {
            return;
        }
        if self
            .conn
            .convert_selection(
                self.window,
                self.atoms.clipboard_manager,
                self.atoms.save_targets,
                self.atoms.prop_save,
                x11rb::CURRENT_TIME,
            )
            .is_err()
        {
            return;
        }
        self.conn.flush().ok();
        let deadline = rune_core::time::now() + SAVE_TARGETS_TIMEOUT;
        let fd = self.conn.stream().as_raw_fd();
        loop {
            while let Ok(Some(ev)) = self.conn.poll_for_event() {
                if let XEvent::SelectionNotify(sn) = ev
                    && sn.requestor == self.window
                    && sn.selection == self.atoms.clipboard_manager
                {
                    return;
                }
                self.handle_event(ev);
            }
            let rem = deadline.saturating_duration_since(rune_core::time::now());
            if rem.is_zero() {
                return;
            }
            let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            // SAFETY: `fd` is the live X11 socket owned by `self.conn`.
            let ret = unsafe { libc::poll(&mut pfd, 1, timeout_ms(rem)) };
            if ret <= 0 {
                return;
            }
        }
    }

    pub(super) fn has_active_work(&self) -> bool {
        self.owned.is_some() || !self.incrs.is_empty()
    }
}
