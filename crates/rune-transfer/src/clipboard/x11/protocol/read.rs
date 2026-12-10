//! Requestor side of the selection: `convert_and_read` with INCR reassembly, and the format and target
//! reads built on it.

use std::os::fd::AsRawFd;

use x11rb::connection::Connection;
use x11rb::protocol::Event as XEvent;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, Property};

use super::super::{IncrReceiveStep, IncrReceiver, x11_filter_advertised_targets, x11_selection_atom};
use super::{READ_TIMEOUT, X11State};
use crate::clipboard::offer::{MIME_TEXT_PLAIN, MIME_TEXT_UTF8, SelectionKind, is_plain_text_mime, match_mime};
use crate::pipe::timeout_ms;

impl X11State {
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

    pub(in crate::clipboard::x11) fn available_formats_for(&mut self, selection: u32) -> Vec<String> {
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

    pub(in crate::clipboard::x11) fn read_target_for(&mut self, target: &str, max_bytes: usize) -> Option<Vec<u8>> {
        if let Some(owned) = &self.owned {
            return owned.offer.resolve(target).filter(|b| b.len() <= max_bytes);
        }
        self.read_selection_target(self.atoms.clipboard, target, max_bytes)
    }

    pub(in crate::clipboard::x11) fn read_format_for(&mut self, kind: SelectionKind, mime: &str, max_bytes: usize) -> Option<Vec<u8>> {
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
}
