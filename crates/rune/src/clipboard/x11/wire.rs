//! Live `x11rb` X11 clipboard owner and reader (`TARGETS`, `MULTIPLE`, `INCR`, `SelectionClear`, `SAVE_TARGETS`).

#![allow(unsafe_code)]

use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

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
    IncrReceiveStep, IncrReceiver, IncrSender, x11_filter_advertised_targets,
    x11_offered_target_names, x11_resolve_target_mime, x11_save_targets_names,
    x11_selection_atom, x11_should_clear_ownership,
};
use crate::clipboard::html;
use crate::clipboard::offer::{
    ClipboardOffer, MAX_FORMAT_BYTES, MIME_HTML, MIME_PASSWORD_HINT, MIME_PNG,
    MIME_TEXT_PLAIN, MIME_TEXT_UTF8, MIME_URI_LIST, SelectionKind, decode_primary_text,
    match_mime, parse_uri_list_paths,
};
use crate::clipboard::{Backend, ClipboardContent, ClipboardImage, ClipboardWrite, MAX_IMAGE_BYTES};
use crate::platform::wayland::pipe::timeout_ms;
use crate::platform::wayland::pipe::unix::{
    DoneFlag, SignalOnDrop, StopSignal, THREAD_JOIN_BOUND, join_bounded,
};
use zeroize::Zeroizing;

const READ_TIMEOUT: Duration = Duration::from_secs(2);
const SAVE_TARGETS_TIMEOUT: Duration = Duration::from_millis(200);
const MAX_INCR_CHUNK: usize = 256 * 1024;
const MAX_ACTIVE_INCR: usize = 8;

enum Cmd {
    WriteOffer { offer: ClipboardOffer, secret: bool, reply: mpsc::Sender<Result<(), String>> },
    AvailableFormats { reply: mpsc::Sender<Vec<String>> },
    ReadFormat { kind: SelectionKind, mime: String, max_bytes: usize, reply: mpsc::Sender<Option<Vec<u8>>> },
    Clear { reply: mpsc::Sender<Result<(), String>> },
    Shutdown,
}

struct Atoms {
    clipboard: u32,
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

struct X11State {
    conn: RustConnection,
    window: u32,
    atoms: Atoms,
    chunk_size: usize,
    name_to_atom: HashMap<String, u32>,
    atom_to_name: HashMap<u32, String>,
    owned: Option<OwnedOffer>,
    incrs: HashMap<(u32, u32), ActiveIncr>,
}

impl X11State {
    fn connect() -> Option<Self> {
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
        Some(Self {
            conn,
            window,
            atoms,
            chunk_size,
            name_to_atom: HashMap::new(),
            atom_to_name: HashMap::new(),
            owned: None,
            incrs: HashMap::new(),
        })
    }

    fn intern(&mut self, name: &str) -> Option<u32> {
        if let Some(&atom) = self.name_to_atom.get(name) {
            return Some(atom);
        }
        let atom = self.conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok()?.atom;
        if atom != x11rb::NONE {
            self.name_to_atom.insert(name.to_owned(), atom);
            self.atom_to_name.insert(atom, name.to_owned());
            Some(atom)
        } else {
            None
        }
    }

    fn atom_name(&mut self, atom: u32) -> Option<String> {
        if let Some(name) = self.atom_to_name.get(&atom) {
            return Some(name.clone());
        }
        let raw = self.conn.get_atom_name(atom).ok()?.reply().ok()?.name;
        let name = String::from_utf8(raw).ok()?;
        self.atom_to_name.insert(atom, name.clone());
        self.name_to_atom.insert(name.clone(), atom);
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
        let deadline = crate::time::now() + Duration::from_millis(100);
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
            let rem = deadline.saturating_duration_since(crate::time::now());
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

    fn write_offer(&mut self, offer: ClipboardOffer, secret: bool) -> Result<(), String> {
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

    fn clear(&mut self) -> Result<(), String> {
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
            let mut atoms = vec![
                self.atoms.targets,
                self.atoms.timestamp,
                self.atoms.multiple,
                self.atoms.save_targets,
            ];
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
                deadline: crate::time::now() + READ_TIMEOUT,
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
        active.deadline = crate::time::now() + READ_TIMEOUT;
        self.conn.change_property8(PropMode::REPLACE, window, atom, target_atom, &chunk).ok();
        self.conn.flush().ok();
        if done {
            self.incrs.remove(&(window, atom));
        }
    }

    fn prune_stale_incrs(&mut self) {
        let now = crate::time::now();
        self.incrs.retain(|_, v| v.deadline > now);
    }

    fn handle_event(&mut self, ev: XEvent) {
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
        let deadline = crate::time::now() + READ_TIMEOUT;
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
                        let (_, rx) = incr.as_mut().unwrap();
                        match rx.push_chunk(&reply.value) {
                            IncrReceiveStep::NeedMore => {}
                            IncrReceiveStep::Complete => {
                                let (ty, rx) = incr.take().unwrap();
                                return Some((ty, rx.into_bytes()));
                            }
                            IncrReceiveStep::TooLarge => return None,
                        }
                    }
                    other => self.handle_event(other),
                }
            }
            let rem = deadline.saturating_duration_since(crate::time::now());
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

    fn available_formats_for(&mut self, selection: u32) -> Vec<String> {
        if selection == self.atoms.clipboard
            && let Some(owned) = &self.owned
        {
            return owned.offer.format_names();
        }
        let Some((_, raw)) = self.convert_and_read(selection, self.atoms.targets, 64 * 1024) else {
            return Vec::new();
        };
        let mut names = Vec::new();
        for &chunk in raw.as_chunks::<4>().0 {
            let atom = u32::from_ne_bytes(chunk);
            if let Some(name) = self.atom_name(atom) {
                names.push(name);
            }
        }
        x11_filter_advertised_targets(names)
    }

    fn read_format_for(&mut self, kind: SelectionKind, mime: &str, max_bytes: usize) -> Option<Vec<u8>> {
        if kind == SelectionKind::Clipboard
            && let Some(owned) = &self.owned
        {
            return owned.offer.resolve(mime).filter(|b| b.len() <= max_bytes);
        }
        let selection = x11_selection_atom(kind, self.atoms.clipboard, self.atoms.primary);
        let offered = self.available_formats_for(selection);
        let target_name = match_mime(&offered, mime).unwrap_or(mime).to_owned();
        let target_atom = self.intern(&target_name)?;
        let (_, bytes) = self.convert_and_read(selection, target_atom, max_bytes)?;
        Some(bytes)
    }

    /// Hands every form of a non-secret owned offer to `CLIPBOARD_MANAGER` via `SAVE_TARGETS`
    /// before shutdown.
    fn save_targets_on_exit(&mut self) {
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
        let deadline = crate::time::now() + SAVE_TARGETS_TIMEOUT;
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
            let rem = deadline.saturating_duration_since(crate::time::now());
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
}

fn run_loop(mut state: X11State, rx: mpsc::Receiver<Cmd>, wake: Arc<StopSignal>) {
    let xfd = state.conn.stream().as_raw_fd();
    let wfd = wake.poll_fd();
    loop {
        while let Ok(Some(ev)) = state.conn.poll_for_event() {
            state.handle_event(ev);
        }
        let mut should_exit = false;
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                Cmd::WriteOffer { offer, secret, reply } => {
                    reply.send(state.write_offer(offer, secret)).ok();
                }
                Cmd::AvailableFormats { reply } => {
                    reply.send(state.available_formats_for(state.atoms.clipboard)).ok();
                }
                Cmd::ReadFormat { kind, mime, max_bytes, reply } => {
                    reply.send(state.read_format_for(kind, &mime, max_bytes)).ok();
                }
                Cmd::Clear { reply } => {
                    reply.send(state.clear()).ok();
                }
                Cmd::Shutdown => {
                    should_exit = true;
                    break;
                }
            }
        }
        if should_exit {
            break;
        }
        state.prune_stale_incrs();
        state.conn.flush().ok();
        let mut pfds = [
            libc::pollfd { fd: xfd, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: wfd, events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: both descriptors remain open for the lifetime of this loop.
        let ret = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
        if ret < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if pfds[1].revents != 0 {
            wake.drain();
        }
        if pfds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            break;
        }
    }
    state.save_targets_on_exit();
    state.conn.destroy_window(state.window).ok();
    state.conn.flush().ok();
}

/// Live X11 clipboard backend owning a private `x11rb` connection on a background `poll(2)`
/// thread (zero idle polling).
pub(in crate::clipboard) struct X11Board {
    tx: mpsc::Sender<Cmd>,
    wake: Arc<StopSignal>,
    done: DoneFlag,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl X11Board {
    pub(in crate::clipboard) fn open() -> Option<Self> {
        let wake = Arc::new(StopSignal::new()?);
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (done_wait, done_signal) = DoneFlag::new();
        let wake_bg = Arc::clone(&wake);
        let thread = std::thread::Builder::new()
            .name("rune-x11-clip".into())
            .spawn(move || {
                let _signal = SignalOnDrop(done_signal);
                let Some(state) = X11State::connect() else {
                    ready_tx.send(false).ok();
                    return;
                };
                ready_tx.send(true).ok();
                run_loop(state, rx, wake_bg);
            })
            .ok()?;
        if ready_rx.recv_timeout(Duration::from_secs(2)).ok() != Some(true) {
            let _ = join_bounded(thread, &done_wait, THREAD_JOIN_BOUND);
            return None;
        }
        Some(Self { tx, wake, done: done_wait, thread: Some(thread) })
    }

    fn send(&self, cmd: Cmd) -> bool {
        let ok = self.tx.send(cmd).is_ok();
        if ok {
            self.wake.signal();
        }
        ok
    }

    fn read_kind(&self, kind: SelectionKind, mime: &str) -> Option<Vec<u8>> {
        let (reply, rx) = mpsc::channel();
        if !self.send(Cmd::ReadFormat { kind, mime: mime.to_owned(), max_bytes: MAX_FORMAT_BYTES, reply }) {
            return None;
        }
        rx.recv_timeout(READ_TIMEOUT).ok().flatten()
    }
}

impl Drop for X11Board {
    fn drop(&mut self) {
        let _ = self.send(Cmd::Shutdown);
        if let Some(thread) = self.thread.take() {
            let _ = join_bounded(thread, &self.done, THREAD_JOIN_BOUND);
        }
    }
}

impl Backend for X11Board {
    fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String> {
        let offer = if copy.is_secret() {
            ClipboardOffer::new().text(copy.content().text())
        } else {
            ClipboardOffer::from_content(copy.content())
        };
        self.write_offer(&offer, copy.is_secret())
    }

    fn write_offer(&mut self, offer: &ClipboardOffer, secret: bool) -> Result<(), String> {
        let (reply, rx) = mpsc::channel();
        if !self.send(Cmd::WriteOffer { offer: offer.clone(), secret, reply }) {
            offer.fire_lost();
            return Err("X11 clipboard worker stopped".into());
        }
        rx.recv_timeout(READ_TIMEOUT).unwrap_or_else(|_| {
            offer.fire_lost();
            Err("X11 clipboard write timed out".into())
        })
    }

    fn text(&mut self) -> Option<Zeroizing<String>> {
        self.read_format(MIME_TEXT_UTF8)
            .or_else(|| self.read_format(MIME_TEXT_PLAIN))
            .and_then(|b| String::from_utf8(b).ok())
            .map(Zeroizing::new)
    }

    fn content(&mut self, all: bool) -> Option<ClipboardContent> {
        let offered = self.available_formats();
        let text = self.text();
        let html = self
            .read_format(MIME_HTML)
            .filter(|b| !b.is_empty() && b.len() <= html::MAX_RICH_BYTES)
            .and_then(|b| String::from_utf8(b).ok());
        let image = all
            .then(|| self.read_format(MIME_PNG))
            .flatten()
            .filter(|b| b.len() <= MAX_IMAGE_BYTES)
            .and_then(ClipboardImage::from_png);
        let files = all
            .then(|| self.read_format(MIME_URI_LIST))
            .flatten()
            .map(|b| parse_uri_list_paths(&b))
            .unwrap_or_default();
        if text.is_none() && html.is_none() && image.is_none() && files.is_empty() {
            return None;
        }
        let mut content = ClipboardContent::from(text.unwrap_or_default()).with_files(files);
        if let Some(html) = html {
            content = content.with_html(html);
        }
        if let Some(image) = image {
            content = content.with_image(image);
        }
        if all {
            content = content.with_offered_types(offered);
        }
        Some(content)
    }

    fn available_formats(&mut self) -> Vec<String> {
        let (reply, rx) = mpsc::channel();
        if !self.send(Cmd::AvailableFormats { reply }) {
            return Vec::new();
        }
        rx.recv_timeout(READ_TIMEOUT).unwrap_or_default()
    }

    fn read_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        self.read_kind(SelectionKind::Clipboard, mime)
    }

    fn primary_text(&mut self) -> Option<String> {
        self.read_primary_format(MIME_TEXT_UTF8)
            .or_else(|| self.read_primary_format("UTF8_STRING"))
            .or_else(|| self.read_primary_format(MIME_TEXT_PLAIN))
            .and_then(decode_primary_text)
    }

    fn read_primary_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        self.read_kind(SelectionKind::Primary, mime)
    }

    fn revision(&self) -> Option<u64> {
        None
    }

    fn clear(&mut self) -> Result<(), String> {
        let (reply, rx) = mpsc::channel();
        if !self.send(Cmd::Clear { reply }) {
            return Err("X11 clipboard worker stopped".into());
        }
        rx.recv_timeout(READ_TIMEOUT).unwrap_or_else(|_| Err("X11 clipboard clear timed out".into()))
    }

    fn handles_own_lost_notice(&self) -> bool {
        true
    }
}
