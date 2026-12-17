//! Owner side of the selection: answers `SelectionRequest`s (`TARGETS`, `TIMESTAMP`, `MULTIPLE`, data and
//! INCR starts), feeds INCR chunks on property deletes and drops ownership on `SelectionClear`.

use rune_core::linux_x11::{
    self as x11, Event as XEvent,
    xproto::{
        AtomEnum, ChangeWindowAttributesAux, EventMask, PropMode, Property,
        SELECTION_NOTIFY_EVENT, SelectionNotifyEvent, SelectionRequestEvent,
    },
};

use super::super::{
    IncrSender, x11_advertised_metadata_atoms, x11_encode_string_target, x11_offered_target_names,
    x11_reply_type_atom, x11_resolve_target_mime, x11_should_clear_ownership,
    x11_unwatched_incr_windows,
};
use super::{ActiveIncr, MAX_ACTIVE_INCR, OUTGOING_INCR_TOTAL_TIMEOUT, READ_TIMEOUT, X11State};

impl X11State {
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
        if prop == x11::NONE {
            return false;
        }
        if target == self.atoms.targets {
            let Some(owned) = &self.owned else { return false };
            let formats = owned.offer.formats();
            let names = x11_offered_target_names(&formats, owned.secret);
            let mut atoms = x11_advertised_metadata_atoms(
                self.owned_kind,
                owned.secret,
                self.atoms.targets,
                self.atoms.timestamp,
                self.atoms.multiple,
                self.atoms.save_targets,
            );
            atoms.reserve(names.len());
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
        let Some(mut bytes) = payload else { return false };
        if target == self.atoms.string {
            let Some(latin1) = x11_encode_string_target(&bytes) else {
                return false;
            };
            bytes = latin1;
        }
        let reply_type = x11_reply_type_atom(target, self.atoms.text, self.atoms.utf8_string);
        if bytes.len() <= self.chunk_size {
            return self
                .conn
                .change_property8(PropMode::REPLACE, requestor, prop, reply_type, &bytes)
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
            self.unwatch_incr_windows([requestor]);
            return false;
        }
        let now = rune_core::time::now();
        self.incrs.insert(
            (requestor, prop),
            ActiveIncr {
                target_atom: reply_type,
                sender: IncrSender::new(bytes, self.chunk_size),
                deadline: now + READ_TIMEOUT,
                total_deadline: now + OUTGOING_INCR_TOTAL_TIMEOUT,
            },
        );
        true
    }

    fn handle_selection_request(&mut self, req: SelectionRequestEvent) {
        if req.selection != self.owned_selection() || self.owned.is_none() {
            self.send_notify(&req, x11::NONE);
            return;
        }
        let prop = if req.property == x11::NONE { req.target } else { req.property };
        if req.target == self.atoms.multiple {
            let ok = self.handle_multiple(req.requestor, prop);
            self.send_notify(&req, if ok { prop } else { x11::NONE });
            return;
        }
        let ok = self.answer_target(req.requestor, req.target, prop);
        self.send_notify(&req, if ok { prop } else { x11::NONE });
    }

    fn handle_multiple(&mut self, requestor: u32, prop: u32) -> bool {
        if prop == x11::NONE {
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
                pairs[i + 1] = x11::NONE;
            }
            i += 2;
        }
        self.conn.change_property32(PropMode::REPLACE, requestor, prop, self.atoms.atom_pair, &pairs).ok();
        true
    }

    fn unwatch_incr_windows(&self, removed: impl IntoIterator<Item = u32>) {
        let windows = x11_unwatched_incr_windows(
            self.window,
            removed,
            self.incrs.keys().map(|&(win, _)| win),
        );
        if windows.is_empty() {
            return;
        }
        let aux = ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT);
        for window in windows {
            self.conn.change_window_attributes(window, &aux).ok();
        }
        self.conn.flush().ok();
    }

    pub(super) fn clear_all_incrs(&mut self) {
        if self.incrs.is_empty() {
            return;
        }
        let removed: Vec<u32> = self.incrs.drain().map(|((win, _), _)| win).collect();
        self.unwatch_incr_windows(removed);
    }

    fn handle_property_delete(&mut self, window: u32, atom: u32) {
        let now = rune_core::time::now();
        let Some(active) = self.incrs.get_mut(&(window, atom)) else { return };
        if now >= active.total_deadline {
            self.incrs.remove(&(window, atom));
            self.unwatch_incr_windows([window]);
            return;
        }
        let chunk = active.sender.next_chunk().to_vec();
        let target_atom = active.target_atom;
        let done = active.sender.is_done();
        active.deadline = (now + READ_TIMEOUT).min(active.total_deadline);
        self.conn.change_property8(PropMode::REPLACE, window, atom, target_atom, &chunk).ok();
        self.conn.flush().ok();
        if done {
            self.incrs.remove(&(window, atom));
            self.unwatch_incr_windows([window]);
        }
    }

    pub(in crate::clipboard::x11) fn prune_stale_incrs(&mut self) {
        let now = rune_core::time::now();
        let mut removed = Vec::new();
        self.incrs.retain(|&(win, _), v| {
            let keep = v.deadline > now && v.total_deadline > now;
            if !keep {
                removed.push(win);
            }
            keep
        });
        self.unwatch_incr_windows(removed);
    }

    pub(in crate::clipboard::x11) fn handle_event(&mut self, ev: XEvent) {
        match ev {
            XEvent::SelectionRequest(req) => self.handle_selection_request(req),
            XEvent::SelectionClear(sc) => {
                if x11_should_clear_ownership(sc.selection, self.owned_selection(), sc.owner, self.window) {
                    if let Some(old) = self.owned.take() {
                        old.offer.fire_lost();
                    }
                    self.clear_all_incrs();
                }
            }
            XEvent::PropertyNotify(pn) if pn.state == Property::DELETE => {
                self.handle_property_delete(pn.window, pn.atom);
            }
            _ => {}
        }
    }
}
