//! Pure X11 ICCCM/INCR selection state machine (`Atoms`, `OwnedOffer`, `ActiveIncr`, `X11State`).

#![allow(unsafe_code)]

mod owner;
mod read;

use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

use rune_x11::{
    self as x11, Event as XEvent, XcbConn,
    xproto::{AtomEnum, CreateWindowAux, EventMask, PropMode, WindowClass},
};

use super::{
    AtomCache, IncrSender, SaveTargetsPoll, x11_classify_save_targets_notify,
    x11_save_targets_names, x11_selection_atom, x11_should_save_targets, x11_wait_save_targets,
};
use crate::clipboard::ClipboardHandoffOutcome;
use crate::clipboard::offer::{ClipboardOffer, MIME_PASSWORD_HINT, SelectionKind};
use crate::pipe::timeout_ms;

pub(super) const READ_TIMEOUT: Duration = Duration::from_secs(2);
pub(super) const INCR_TOTAL_TIMEOUT: Duration = Duration::from_secs(10);
pub(super) const WIRE_READ_TIMEOUT: Duration = Duration::from_secs(11);
pub(super) const OUTGOING_INCR_TOTAL_TIMEOUT: Duration = Duration::from_secs(30);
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
    utf8_string: u32,
    string: u32,
    text: u32,
    prop_data: [u32; 4],
    prop_save: u32,
    prop_ts: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HandoffState {
    Pending,
    Attempted,
    Saved,
}

struct OwnedOffer {
    offer: ClipboardOffer,
    secret: bool,
    timestamp: u32,
    handoff: HandoffState,
}

struct ActiveIncr {
    target_atom: u32,
    sender: IncrSender,
    deadline: Instant,
    total_deadline: Instant,
}

pub(super) struct X11State {
    pub(super) conn: XcbConn,
    pub(super) window: u32,
    pub(super) atoms: Atoms,
    pub(super) owned_kind: SelectionKind,
    chunk_size: usize,
    atom_cache: AtomCache,
    owned: Option<OwnedOffer>,
    incrs: HashMap<(u32, u32), ActiveIncr>,
    next_prop_slot: usize,
}

impl X11State {
    pub(super) fn connect() -> Option<Self> {
        Self::connect_selection(SelectionKind::Clipboard)
    }

    pub(super) fn connect_selection(owned_kind: SelectionKind) -> Option<Self> {
        let (conn, screen_num) = XcbConn::connect(None).ok()?;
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
        if owned_kind == SelectionKind::Clipboard {
            crate::clipboard::watch::set_own_x11_window(window);
        }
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
            utf8_string: intern(b"UTF8_STRING")?,
            string: u32::from(AtomEnum::STRING),
            text: intern(b"TEXT")?,
            prop_data: [
                intern(b"RUNE_CLIPBOARD_DATA_0")?,
                intern(b"RUNE_CLIPBOARD_DATA_1")?,
                intern(b"RUNE_CLIPBOARD_DATA_2")?,
                intern(b"RUNE_CLIPBOARD_DATA_3")?,
            ],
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
            ("UTF8_STRING", atoms.utf8_string),
            ("STRING", atoms.string),
            ("TEXT", atoms.text),
            ("RUNE_CLIPBOARD_DATA_0", atoms.prop_data[0]),
            ("RUNE_CLIPBOARD_DATA_1", atoms.prop_data[1]),
            ("RUNE_CLIPBOARD_DATA_2", atoms.prop_data[2]),
            ("RUNE_CLIPBOARD_DATA_3", atoms.prop_data[3]),
            ("RUNE_SAVE_TARGETS", atoms.prop_save),
            ("RUNE_CLIPBOARD_TS", atoms.prop_ts),
        ]);
        Some(Self {
            conn,
            window,
            atoms,
            owned_kind,
            chunk_size,
            atom_cache,
            owned: None,
            incrs: HashMap::new(),
            next_prop_slot: 0,
        })
    }

    fn next_read_property(&mut self) -> u32 {
        let atom = self.atoms.prop_data[self.next_prop_slot];
        self.next_prop_slot = (self.next_prop_slot + 1) % self.atoms.prop_data.len();
        atom
    }

    pub(super) const fn owned_selection(&self) -> u32 {
        x11_selection_atom(self.owned_kind, self.atoms.clipboard, self.atoms.primary)
    }

    fn intern(&mut self, name: &str) -> Option<u32> {
        if let Some(atom) = self.atom_cache.get_atom(name) {
            return Some(atom);
        }
        let atom = self.conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok()?.atom;
        if atom != x11::NONE {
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
            return x11::CURRENT_TIME;
        }
        self.conn.flush().ok();
        let deadline = rune_core::time::now() + Duration::from_millis(100);
        let fd = self.conn.as_raw_fd();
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
                return x11::CURRENT_TIME;
            }
            let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            // SAFETY: `fd` is the live X11 connection socket owned by `self.conn`.
            let ret = unsafe { libc::poll(&mut pfd, 1, timeout_ms(rem)) };
            if ret <= 0 {
                return x11::CURRENT_TIME;
            }
        }
    }

    pub(super) fn write_offer(&mut self, offer: ClipboardOffer, secret: bool) -> Result<(), String> {
        if let Some(old) = self.owned.take() {
            old.offer.fire_lost();
        }
        self.clear_all_incrs();
        let selection = self.owned_selection();
        if selection == self.atoms.clipboard {
            crate::clipboard::watch::note_own_formats(offer.format_names());
        }
        let ts = self.acquire_timestamp();
        self.conn
            .set_selection_owner(self.window, selection, ts)
            .map_err(|e| e.to_string())?;
        self.conn.flush().ok();
        let owner = self
            .conn
            .get_selection_owner(selection)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| e.to_string())?
            .owner;
        if owner != self.window {
            offer.fire_lost();
            return Err(match self.owned_kind {
                SelectionKind::Clipboard => "X11 server rejected clipboard ownership".into(),
                SelectionKind::Primary => "X11 server rejected primary selection ownership".into(),
            });
        }
        self.owned = Some(OwnedOffer { offer, secret, timestamp: ts, handoff: HandoffState::Pending });
        Ok(())
    }

    pub(super) fn clear(&mut self) -> Result<(), String> {
        if let Some(old) = self.owned.take() {
            old.offer.fire_lost();
        }
        self.clear_all_incrs();
        self.conn
            .set_selection_owner(x11::NONE, self.owned_selection(), x11::CURRENT_TIME)
            .map_err(|e| e.to_string())?;
        self.conn.flush().ok();
        Ok(())
    }

    /// Releases the owned non-secret selection using `owned.timestamp` so the X server atomically
    /// ignores the clear if another client took ownership at a later timestamp.
    pub(super) fn clear_if_owned(&mut self) -> Result<bool, String> {
        if self.owned.as_ref().is_none_or(|o| o.secret) {
            return Ok(false);
        }
        let Some(owned) = self.owned.take() else {
            return Ok(false);
        };
        let ts = owned.timestamp;
        owned.offer.fire_lost();
        self.clear_all_incrs();
        self.conn
            .set_selection_owner(x11::NONE, self.owned_selection(), ts)
            .map_err(|e| e.to_string())?;
        self.conn.flush().ok();
        Ok(true)
    }

    /// Hands every form of a non-secret owned `CLIPBOARD` offer to `CLIPBOARD_MANAGER` via
    /// `SAVE_TARGETS`, waiting up to `timeout`.
    pub(super) fn save_targets(&mut self, timeout: Duration) -> ClipboardHandoffOutcome {
        if timeout.is_zero() {
            return ClipboardHandoffOutcome::Skipped;
        }
        let Some(owned) = &self.owned else {
            return ClipboardHandoffOutcome::Skipped;
        };
        if !x11_should_save_targets(self.owned_kind, owned.secret)
            || owned.handoff == HandoffState::Saved
        {
            return ClipboardHandoffOutcome::Skipped;
        }
        let outcome = self.run_save_targets(timeout);
        if let Some(owned) = &mut self.owned {
            owned.handoff = match outcome {
                ClipboardHandoffOutcome::Saved => HandoffState::Saved,
                ClipboardHandoffOutcome::Skipped => owned.handoff,
                ClipboardHandoffOutcome::TimedOut
                | ClipboardHandoffOutcome::Rejected
                | ClipboardHandoffOutcome::NoManager => HandoffState::Attempted,
            };
        }
        outcome
    }

    /// Automatic shutdown handoff using the configured process-wide deadline; skips repeating an
    /// explicit [`Self::save_targets`] attempt already made for the current owned offer.
    pub(super) fn save_targets_on_exit(&mut self) -> ClipboardHandoffOutcome {
        if self.owned.as_ref().is_none_or(|o| o.handoff != HandoffState::Pending) {
            return ClipboardHandoffOutcome::Skipped;
        }
        self.save_targets(crate::clipboard::handoff_timeout())
    }

    fn run_save_targets(&mut self, timeout: Duration) -> ClipboardHandoffOutcome {
        let mgr_owner = self
            .conn
            .get_selection_owner(self.atoms.clipboard_manager)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| r.owner)
            .unwrap_or(x11::NONE);
        if mgr_owner == x11::NONE {
            return ClipboardHandoffOutcome::NoManager;
        }
        let Some(owned) = &self.owned else {
            return ClipboardHandoffOutcome::Skipped;
        };
        let formats = owned.offer.formats();
        let names = x11_save_targets_names(&formats);
        let mut atoms = Vec::with_capacity(names.len());
        for name in names {
            if let Some(a) = self.intern(&name) && !atoms.contains(&a) {
                atoms.push(a);
            }
        }
        if atoms.is_empty() {
            return ClipboardHandoffOutcome::Skipped;
        }
        if self
            .conn
            .change_property32(PropMode::REPLACE, self.window, self.atoms.prop_save, AtomEnum::ATOM, &atoms)
            .is_err()
        {
            return ClipboardHandoffOutcome::Rejected;
        }
        if self
            .conn
            .convert_selection(
                self.window,
                self.atoms.clipboard_manager,
                self.atoms.save_targets,
                self.atoms.prop_save,
                x11::CURRENT_TIME,
            )
            .is_err()
        {
            return ClipboardHandoffOutcome::Rejected;
        }
        self.conn.flush().ok();
        let fd = self.conn.as_raw_fd();
        let our_window = self.window;
        let clipboard_manager = self.atoms.clipboard_manager;
        let save_targets = self.atoms.save_targets;
        x11_wait_save_targets(
            timeout,
            rune_core::time::now,
            || {
                while let Ok(Some(ev)) = self.conn.poll_for_event() {
                    if let XEvent::SelectionNotify(sn) = ev
                        && let Some(outcome) = x11_classify_save_targets_notify(
                            sn.requestor,
                            sn.selection,
                            sn.target,
                            sn.property,
                            our_window,
                            clipboard_manager,
                            save_targets,
                            x11::NONE,
                        )
                    {
                        return Some(outcome);
                    }
                    self.handle_event(ev);
                }
                None
            },
            |rem| {
                let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
                // SAFETY: `fd` is the live X11 socket owned by `self.conn`.
                let ret = unsafe { libc::poll(&mut pfd, 1, timeout_ms(rem)) };
                if ret > 0 {
                    SaveTargetsPoll::Ready
                } else if ret == 0 {
                    SaveTargetsPoll::Timeout
                } else if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    SaveTargetsPoll::Interrupted
                } else {
                    SaveTargetsPoll::Error
                }
            },
        )
    }

    pub(super) fn has_active_work(&self) -> bool {
        self.owned.is_some() || !self.incrs.is_empty()
    }

    /// Returns `-1` (zero idle wakeups) when no outgoing INCR transfer is active, or the bounded
    /// millisecond timeout until the next outgoing INCR deadline expires so stalled peers are
    /// pruned promptly.
    pub(super) fn next_incr_timeout_ms(&self) -> libc::c_int {
        let Some(earliest) = self.incrs.values().map(|v| v.deadline.min(v.total_deadline)).min()
        else {
            return -1;
        };
        let rem = earliest.saturating_duration_since(rune_core::time::now());
        if rem.is_zero() { 0 } else { timeout_ms(rem).max(1) }
    }
}
