//! Requestor side of the selection: `convert_and_read` with INCR reassembly, and the format and target
//! reads built on it.

use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rune_x11::{
    self as x11, Event as XEvent,
    xproto::{AtomEnum, Property},
};

use super::super::{
    IncrReceiveStep, IncrReceiver, X11_TEXT_PROBE_ORDER, x11_filter_advertised_targets,
    x11_matches_selection_notify, x11_normalize_text_bytes, x11_selection_atom,
};
use super::{INCR_TOTAL_TIMEOUT, READ_TIMEOUT, X11State};
use crate::clipboard::offer::{SelectionKind, is_plain_text_mime, read_matching_mime};
use crate::clipboard::{ClipboardReadError, ClipboardReadOptions};
use crate::pipe::timeout_ms;

impl X11State {
    fn clear_read_property(&self, prop_atom: u32) {
        self.conn.delete_property(self.window, prop_atom).ok();
        self.conn.flush().ok();
    }

    fn convert_and_read(&mut self, selection: u32, target: u32, max_bytes: usize) -> Option<(u32, Vec<u8>)> {
        self.convert_and_read_with(selection, target, max_bytes, READ_TIMEOUT, None).ok()
    }

    fn convert_and_read_with(
        &mut self,
        selection: u32,
        target: u32,
        max_bytes: usize,
        idle_timeout: Duration,
        cancel: Option<&AtomicBool>,
    ) -> Result<(u32, Vec<u8>), ClipboardReadError> {
        let is_cancelled = || cancel.is_some_and(|c| c.load(Ordering::Acquire));
        if is_cancelled() {
            return Err(ClipboardReadError::Cancelled);
        }
        if idle_timeout.is_zero() {
            return Err(ClipboardReadError::TimedOut);
        }
        let prop_atom = self.next_read_property();
        self.conn.delete_property(self.window, prop_atom).ok();
        self.conn
            .convert_selection(
                self.window,
                selection,
                target,
                prop_atom,
                x11::CURRENT_TIME,
            )
            .map_err(|_| ClipboardReadError::Failed)?;
        self.conn.flush().ok();
        let start = rune_core::time::now();
        let total_deadline = start + INCR_TOTAL_TIMEOUT;
        let next_deadline = |now: rune_core::time::Instant| {
            now.checked_add(idle_timeout).map_or(total_deadline, |d| d.min(total_deadline))
        };
        let mut deadline = next_deadline(start);
        let long_length = u32::try_from(max_bytes.div_ceil(4)).unwrap_or(u32::MAX).saturating_add(1);
        let fd = self.conn.as_raw_fd();
        let mut incr: Option<(u32, IncrReceiver)> = None;
        loop {
            if is_cancelled() {
                self.clear_read_property(prop_atom);
                return Err(ClipboardReadError::Cancelled);
            }
            while let Ok(Some(ev)) = self.conn.poll_for_event() {
                if is_cancelled() {
                    self.clear_read_property(prop_atom);
                    return Err(ClipboardReadError::Cancelled);
                }
                if rune_core::time::now() >= deadline {
                    self.clear_read_property(prop_atom);
                    return Err(ClipboardReadError::TimedOut);
                }
                match ev {
                    XEvent::SelectionNotify(sn) if incr.is_none() => {
                        match x11_matches_selection_notify(
                            sn.requestor,
                            sn.selection,
                            sn.target,
                            sn.property,
                            self.window,
                            selection,
                            target,
                            prop_atom,
                            x11::NONE,
                        ) {
                            None => self.handle_event(XEvent::SelectionNotify(sn)),
                            Some(false) => return Err(ClipboardReadError::Unavailable),
                            Some(true) => {
                                let Some(reply) = self
                                    .conn
                                    .get_property(true, self.window, prop_atom, AtomEnum::ANY, 0, long_length)
                                    .ok()
                                    .and_then(|c| c.reply().ok())
                                else {
                                    self.clear_read_property(prop_atom);
                                    return Err(ClipboardReadError::Failed);
                                };
                                if reply.type_ == self.atoms.incr {
                                    incr = Some((sn.target, IncrReceiver::new(max_bytes)));
                                    deadline = next_deadline(rune_core::time::now());
                                    self.conn.flush().ok();
                                } else if reply.bytes_after == 0 && reply.value.len() <= max_bytes {
                                    return Ok((reply.type_, reply.value));
                                } else {
                                    self.clear_read_property(prop_atom);
                                    return Err(ClipboardReadError::TooLarge);
                                }
                            }
                        }
                    }
                    XEvent::PropertyNotify(pn)
                        if incr.is_some()
                            && pn.window == self.window
                            && pn.atom == prop_atom
                            && pn.state == Property::NEW_VALUE =>
                    {
                        let Some(reply) = self
                            .conn
                            .get_property(true, self.window, prop_atom, AtomEnum::ANY, 0, long_length)
                            .ok()
                            .and_then(|c| c.reply().ok())
                        else {
                            self.clear_read_property(prop_atom);
                            return Err(ClipboardReadError::Failed);
                        };
                        self.conn.flush().ok();
                        if reply.bytes_after != 0 {
                            self.clear_read_property(prop_atom);
                            return Err(ClipboardReadError::TooLarge);
                        }
                        let Some((ty, rx)) = incr.as_mut() else {
                            continue;
                        };
                        if reply.type_ != x11::NONE && !reply.value.is_empty() {
                            *ty = reply.type_;
                        }
                        match rx.push_chunk(&reply.value) {
                            IncrReceiveStep::NeedMore => {
                                deadline = next_deadline(rune_core::time::now());
                            }
                            IncrReceiveStep::Complete => {
                                if let Some((ty, rx)) = incr.take() {
                                    return Ok((ty, rx.into_bytes()));
                                }
                                return Err(ClipboardReadError::Failed);
                            }
                            IncrReceiveStep::TooLarge => {
                                self.clear_read_property(prop_atom);
                                return Err(ClipboardReadError::TooLarge);
                            }
                        }
                    }
                    other => self.handle_event(other),
                }
            }
            let rem = deadline.saturating_duration_since(rune_core::time::now());
            if rem.is_zero() {
                self.clear_read_property(prop_atom);
                return Err(ClipboardReadError::TimedOut);
            }
            let mut wait_ms = timeout_ms(rem);
            if cancel.is_some() {
                wait_ms = wait_ms.min(50);
            }
            let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            // SAFETY: `fd` is the live X11 socket owned by `self.conn`.
            let ret = unsafe { libc::poll(&mut pfd, 1, wait_ms) };
            if ret < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                self.clear_read_property(prop_atom);
                return Err(ClipboardReadError::Failed);
            }
        }
    }

    pub(in crate::clipboard::x11) fn available_formats_for(&mut self, selection: u32) -> Vec<String> {
        if selection == self.owned_selection()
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

    fn read_selection_target_with(
        &mut self,
        selection: u32,
        requested: &str,
        target: &str,
        max_bytes: usize,
        idle_timeout: Duration,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, ClipboardReadError> {
        let target_atom = self.intern(target).ok_or(ClipboardReadError::Failed)?;
        let (reply_type, bytes) =
            self.convert_and_read_with(selection, target_atom, max_bytes, idle_timeout, cancel)?;
        Ok(x11_normalize_text_bytes(
            requested,
            target,
            reply_type == self.atoms.string,
            bytes,
        ))
    }

    pub(in crate::clipboard::x11) fn read_target_for(
        &mut self,
        requested: &str,
        target: &str,
        max_bytes: usize,
    ) -> Option<Vec<u8>> {
        if self.owned_kind == SelectionKind::Clipboard
            && let Some(owned) = &self.owned
        {
            return owned.offer.resolve(target).filter(|b| b.len() <= max_bytes);
        }
        self.read_selection_target_with(
            self.atoms.clipboard,
            requested,
            target,
            max_bytes,
            READ_TIMEOUT,
            None,
        )
        .ok()
    }

    pub(in crate::clipboard::x11) fn read_format_for_with(
        &mut self,
        kind: SelectionKind,
        mime: &str,
        opts: &ClipboardReadOptions,
    ) -> Result<Vec<u8>, ClipboardReadError> {
        if opts.is_cancelled() {
            return Err(ClipboardReadError::Cancelled);
        }
        if kind == self.owned_kind
            && let Some(owned) = &self.owned
        {
            return opts.apply_to_bytes(owned.offer.resolve(mime));
        }
        let max_bytes = opts.effective_max_bytes();
        let idle = opts.idle_timeout.unwrap_or(READ_TIMEOUT);
        let cancel = opts.cancel_flag();
        let selection = x11_selection_atom(kind, self.atoms.clipboard, self.atoms.primary);
        let offered = self.available_formats_for(selection);
        if offered.is_empty() {
            if is_plain_text_mime(mime) {
                let mut err = ClipboardReadError::Unavailable;
                for probe in X11_TEXT_PROBE_ORDER {
                    match self.read_selection_target_with(selection, mime, probe, max_bytes, idle, cancel) {
                        Ok(bytes) => return Ok(bytes),
                        Err(ClipboardReadError::Unavailable) => {}
                        Err(e) => {
                            err = e;
                            break;
                        }
                    }
                }
                return Err(err);
            }
            return self.read_selection_target_with(selection, mime, mime, max_bytes, idle, cancel);
        }
        let mut hard_err: Option<ClipboardReadError> = None;
        let found = read_matching_mime(&offered, mime, |target_name| {
            if hard_err.is_some() {
                return None;
            }
            match self.read_selection_target_with(selection, mime, target_name, max_bytes, idle, cancel) {
                Ok(bytes) => Some(bytes),
                Err(ClipboardReadError::Unavailable) => None,
                Err(e) => {
                    hard_err = Some(e);
                    None
                }
            }
        });
        found.ok_or_else(|| hard_err.unwrap_or(ClipboardReadError::Unavailable))
    }
}
