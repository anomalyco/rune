//! Requestor side of the selection: `convert_and_read` with INCR reassembly, and the format and target
//! reads built on it.

use std::os::fd::AsRawFd;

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
use crate::pipe::timeout_ms;

impl X11State {
    fn clear_read_property(&self, prop_atom: u32) {
        self.conn.delete_property(self.window, prop_atom).ok();
        self.conn.flush().ok();
    }

    fn convert_and_read(&mut self, selection: u32, target: u32, max_bytes: usize) -> Option<(u32, Vec<u8>)> {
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
            .ok()?;
        self.conn.flush().ok();
        let start = rune_core::time::now();
        let mut deadline = start + READ_TIMEOUT;
        let total_deadline = start + INCR_TOTAL_TIMEOUT;
        let long_length = u32::try_from(max_bytes.div_ceil(4)).unwrap_or(u32::MAX).saturating_add(1);
        let fd = self.conn.as_raw_fd();
        let mut incr: Option<(u32, IncrReceiver)> = None;
        loop {
            while let Ok(Some(ev)) = self.conn.poll_for_event() {
                if rune_core::time::now() >= deadline {
                    self.clear_read_property(prop_atom);
                    return None;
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
                            Some(false) => return None,
                            Some(true) => {
                                let Some(reply) = self
                                    .conn
                                    .get_property(true, self.window, prop_atom, AtomEnum::ANY, 0, long_length)
                                    .ok()
                                    .and_then(|c| c.reply().ok())
                                else {
                                    self.clear_read_property(prop_atom);
                                    return None;
                                };
                                if reply.type_ == self.atoms.incr {
                                    incr = Some((sn.target, IncrReceiver::new(max_bytes)));
                                    deadline = (rune_core::time::now() + READ_TIMEOUT).min(total_deadline);
                                    self.conn.flush().ok();
                                } else if reply.bytes_after == 0 && reply.value.len() <= max_bytes {
                                    return Some((reply.type_, reply.value));
                                } else {
                                    self.clear_read_property(prop_atom);
                                    return None;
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
                            return None;
                        };
                        self.conn.flush().ok();
                        if reply.bytes_after != 0 {
                            self.clear_read_property(prop_atom);
                            return None;
                        }
                        let Some((ty, rx)) = incr.as_mut() else {
                            continue;
                        };
                        if reply.type_ != x11::NONE && !reply.value.is_empty() {
                            *ty = reply.type_;
                        }
                        match rx.push_chunk(&reply.value) {
                            IncrReceiveStep::NeedMore => {
                                deadline = (rune_core::time::now() + READ_TIMEOUT).min(total_deadline);
                            }
                            IncrReceiveStep::Complete => {
                                if let Some((ty, rx)) = incr.take() {
                                    return Some((ty, rx.into_bytes()));
                                }
                                return None;
                            }
                            IncrReceiveStep::TooLarge => {
                                self.clear_read_property(prop_atom);
                                return None;
                            }
                        }
                    }
                    other => self.handle_event(other),
                }
            }
            let rem = deadline.saturating_duration_since(rune_core::time::now());
            if rem.is_zero() {
                self.clear_read_property(prop_atom);
                return None;
            }
            let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            // SAFETY: `fd` is the live X11 socket owned by `self.conn`.
            let ret = unsafe { libc::poll(&mut pfd, 1, timeout_ms(rem)) };
            if ret < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                self.clear_read_property(prop_atom);
                return None;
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

    fn read_selection_target(
        &mut self,
        selection: u32,
        requested: &str,
        target: &str,
        max_bytes: usize,
    ) -> Option<Vec<u8>> {
        let target_atom = self.intern(target)?;
        let (reply_type, bytes) = self.convert_and_read(selection, target_atom, max_bytes)?;
        Some(x11_normalize_text_bytes(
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
        self.read_selection_target(self.atoms.clipboard, requested, target, max_bytes)
    }

    pub(in crate::clipboard::x11) fn read_format_for(
        &mut self,
        kind: SelectionKind,
        mime: &str,
        max_bytes: usize,
    ) -> Option<Vec<u8>> {
        if kind == self.owned_kind
            && let Some(owned) = &self.owned
        {
            return owned.offer.resolve(mime).filter(|b| b.len() <= max_bytes);
        }
        let selection = x11_selection_atom(kind, self.atoms.clipboard, self.atoms.primary);
        let offered = self.available_formats_for(selection);
        if offered.is_empty() {
            if is_plain_text_mime(mime) {
                for probe in X11_TEXT_PROBE_ORDER {
                    if let Some(bytes) = self.read_selection_target(selection, mime, probe, max_bytes) {
                        return Some(bytes);
                    }
                }
                return None;
            }
            return self.read_selection_target(selection, mime, mime, max_bytes);
        }
        read_matching_mime(&offered, mime, |target_name| {
            self.read_selection_target(selection, mime, target_name, max_bytes)
        })
    }
}
