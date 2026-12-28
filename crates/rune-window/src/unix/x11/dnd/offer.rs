//! X11 XDND external MIME-offer hover, deferred `XdndFinished`, and bounded `INCR` multi-read
//! transport. Kept in a sibling module so `dnd.rs` stays under the 800-line cap.

use std::sync::Weak;
use std::sync::atomic::Ordering;

use rune_core::FxHashMap;
use rune_core::time::Instant;
use rune_x11::{self as x11, xproto::{self, AtomEnum, EventMask, Property}};

use crate::platform::x11::{
    ActiveX11Read, ActiveX11ReadPhase, OpenX11Offer, PositionDecision, X11_DND_MAX_MIME_LEN,
    X11_DND_MAX_OFFER_MIMES, X11_DND_MAX_PREVIEW_BYTES, X11_DND_PREVIEW_IDLE_TIMEOUT,
    X11_DND_READ_IDLE_TIMEOUT, X11DndAction, X11DndOfferEvent,
    X11DndReadError, X11IncrReceiver, X11IncrStep, matches_x11_offer_notify, pack_dnd_drop_root,
    unpack_dnd_drop_root, x11_dnd_long_length,
};

use super::{Dnd, DndState, send_xdnd_status_count, xdnd_action_atom};
use crate::unix::x11::atoms::Atoms;
use crate::unix::x11::connection::XConnection;
use crate::unix::x11::events::X11EventProcessor;
use crate::unix::x11::window::X11WindowInner;

pub(super) fn send_xdnd_finished(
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
        atoms.XdndFinished,
        EventMask::NO_EVENT,
        [this_window, flags, action, 0, 0],
    );
}

#[inline]
pub(super) fn decode_xdnd_action(atoms: &Atoms, version: u32, raw: u32) -> Option<X11DndAction> {
    if version < 2 {
        return Some(X11DndAction::Copy);
    }
    if raw == atoms.XdndActionCopy {
        Some(X11DndAction::Copy)
    } else if raw == atoms.XdndActionMove {
        Some(X11DndAction::Move)
    } else if raw == atoms.XdndActionLink {
        Some(X11DndAction::Link)
    } else if raw == atoms.XdndActionAsk {
        Some(X11DndAction::Ask)
    } else if raw == atoms.XdndActionPrivate {
        Some(X11DndAction::Private)
    } else {
        None
    }
}

#[inline]
fn offer_prop_atom(atoms: &Atoms, slot: usize) -> xproto::Atom {
    match slot % 4 {
        0 => atoms._RUNE_XDND_DATA_0,
        1 => atoms._RUNE_XDND_DATA_1,
        2 => atoms._RUNE_XDND_DATA_2,
        _ => atoms._RUNE_XDND_DATA_3,
    }
}

impl Dnd {
    /// Resolves and caches the advertised MIME atom names for the active `XdndEnter` session,
    /// skipping `None`, duplicates, invalid UTF-8, and oversized names.
    pub(super) fn resolve_mime_names(&mut self) -> &[(String, xproto::Atom)] {
        if self.mime_names.is_none() {
            let mut out = Vec::new();
            if let Some(list) = &self.type_list {
                let xcb = self.xconn.xcb();
                let mut cookies = Vec::new();
                for &atom in list.iter().filter(|&&a| a != x11::NONE).take(X11_DND_MAX_OFFER_MIMES) {
                    if let Ok(cookie) = xcb.get_atom_name(atom) {
                        cookies.push((atom, cookie));
                    }
                }
                for (atom, cookie) in cookies {
                    let Ok(reply) = cookie.reply() else { continue };
                    if reply.name.is_empty() || reply.name.len() > X11_DND_MAX_MIME_LEN {
                        continue;
                    }
                    let Ok(name) = String::from_utf8(reply.name) else { continue };
                    if !out.iter().any(|(existing, _): &(String, xproto::Atom)| existing == &name) {
                        out.push((name, atom));
                    }
                }
            }
            self.mime_names = Some(out);
        }
        self.mime_names.as_deref().unwrap_or(&[])
    }
}

impl X11WindowInner {
    pub(crate) fn clear_dnd_session(&self) {
        self.dnd_hover_root.store(0, Ordering::Release);
        self.dnd_drop_root.store(0, Ordering::Release);
        let hover_prop = {
            let mut ch = self.dnd_offer.lock().unwrap_or_else(|e| e.into_inner());
            let prop = ch.clear_hover();
            if ch.active_read.is_none() {
                self.dnd_offer_reading.store(false, Ordering::Release);
            }
            prop
        };
        if let Some(prop) = hover_prop {
            self.delete_dnd_prop(prop);
        }
        let pending = self.dnd_feedback.clear_session();
        if let Some((source, count)) = pending {
            send_xdnd_status_count(&self.xconn, self.xwindow, source, DndState::Rejected, count);
        }
        if hover_prop.is_some() || pending.is_some() {
            self.xconn.xcb().flush().ok();
        }
    }

    pub(crate) fn set_dnd_feedback_managed(&self, managed: bool) {
        self.dnd_feedback_managed.store(managed, Ordering::Release);
        if !managed && let Some((source, count)) = self.dnd_feedback.take_pending() {
            send_xdnd_status_count(&self.xconn, self.xwindow, source, DndState::Rejected, count);
            self.xconn.xcb().flush().ok();
        }
    }

    pub(crate) fn set_dnd_feedback(&self, accepted: bool, expected_gen: Option<u64>) {
        self.set_dnd_feedback_action(accepted.then_some(X11DndAction::Private), expected_gen);
    }

    pub(crate) fn set_dnd_feedback_action(
        &self,
        action: Option<X11DndAction>,
        expected_gen: Option<u64>,
    ) {
        let prev = self.dnd_feedback.explicit_action();
        if let Some((source, count, action)) =
            self.dnd_feedback.set_feedback_action_for_gen(expected_gen, action)
        {
            let state = action.map_or(DndState::Rejected, DndState::Accepted);
            send_xdnd_status_count(&self.xconn, self.xwindow, source, state, count);
            self.xconn.xcb().flush().ok();
        } else if prev.is_some()
            && prev != Some(action)
            && self.dnd_feedback.explicit_action() == Some(action)
            && let Some(source) = self.dnd_hover_offer_source()
        {
            // Feedback changed while the pointer stayed stationary (for example after an opt-in
            // `text/uri-list` hover preview arrived); push an updated `XdndStatus`.
            let state = action.map_or(DndState::Rejected, DndState::Accepted);
            send_xdnd_status_count(&self.xconn, self.xwindow, source, state, 1);
            self.xconn.xcb().flush().ok();
        }
    }

    fn dnd_hover_offer_source(&self) -> Option<u32> {
        let ch = self.dnd_offer.lock().unwrap_or_else(|e| e.into_inner());
        ch.hover.as_ref().map(|h| h.source).filter(|&s| s != x11::NONE)
    }

    pub(super) fn set_dnd_hover_offer(&self, source: u32, time: u32, mimes: Vec<(String, u32)>) {
        let prop = {
            let mut ch = self.dnd_offer.lock().unwrap_or_else(|e| e.into_inner());
            let prop = ch.set_hover(source, time, mimes);
            if ch.active_read.is_none() {
                self.dnd_offer_reading.store(false, Ordering::Release);
            }
            prop
        };
        if let Some(prop) = prop {
            self.delete_dnd_prop(prop);
        }
    }

    pub(super) fn update_dnd_hover_time(&self, source: u32, time: u32) {
        let mut ch = self.dnd_offer.lock().unwrap_or_else(|e| e.into_inner());
        ch.update_hover_time(source, time);
    }

    pub(crate) fn dnd_feedback_gen(&self) -> u64 {
        self.dnd_feedback.generation()
    }

    pub(crate) fn dnd_hover_root_position(&self) -> Option<(i32, i32)> {
        unpack_dnd_drop_root(self.dnd_hover_root.load(Ordering::Acquire))
    }

    pub(crate) fn dnd_drop_root_position(&self) -> Option<(i32, i32)> {
        unpack_dnd_drop_root(self.dnd_drop_root.load(Ordering::Acquire))
    }

    fn delete_dnd_prop(&self, prop: xproto::Atom) {
        if prop != x11::NONE {
            self.xconn.xcb().delete_property(self.xwindow, prop).ok();
        }
    }

    pub(crate) fn set_dnd_offer_interest(&self, files: bool, mimes: bool) {
        let mut ch = self.dnd_offer.lock().unwrap_or_else(|e| e.into_inner());
        ch.wants_files = files;
        ch.wants_mimes = mimes;
    }

    pub(crate) fn dnd_offer_interest(&self) -> (bool, bool) {
        let ch = self.dnd_offer.lock().unwrap_or_else(|e| e.into_inner());
        (ch.wants_files, ch.wants_mimes)
    }

    pub(crate) fn take_dnd_offer_events(&self) -> Vec<X11DndOfferEvent> {
        let mut ch = self.dnd_offer.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut ch.events)
    }

    pub(super) fn push_dnd_offer_event(&self, ev: X11DndOfferEvent) {
        {
            let mut ch = self.dnd_offer.lock().unwrap_or_else(|e| e.into_inner());
            ch.push_event(ev);
        }
        self.wake_pipe.wake();
    }

    pub(super) fn open_dnd_offer(&self, source: u32, time: u32, mimes: Vec<(String, u32)>, ev: X11DndOfferEvent) {
        let (old_source, old_prop) = {
            let mut ch = self.dnd_offer.lock().unwrap_or_else(|e| e.into_inner());
            let hover_prop = ch.clear_hover();
            let (old_src, open_prop) = ch.take_open();
            let prev = (old_src, hover_prop.or(open_prop));
            ch.open = Some(OpenX11Offer { source, time, mimes });
            ch.push_event(ev);
            self.dnd_offer_reading.store(false, Ordering::Release);
            prev
        };
        if let Some(prop) = old_prop {
            self.delete_dnd_prop(prop);
        }
        if let Some(src) = old_source.filter(|&s| s != x11::NONE) {
            send_xdnd_finished(&self.xconn, self.xwindow, src, DndState::Rejected);
        }
        if old_prop.is_some() || old_source.is_some() {
            self.xconn.xcb().flush().ok();
        }
        self.wake_pipe.wake();
    }

    pub(crate) fn request_dnd_offer_read(&self, read_id: u64, mime: &str, max_bytes: usize) {
        let atoms = self.xconn.atoms();
        let now = rune_core::time::now();
        let (old_prop, start) = {
            let mut ch = self.dnd_offer.lock().unwrap_or_else(|e| e.into_inner());
            let old_prop = ch.cancel_active_read();
            match ch.resolve_read_target(mime) {
                None => {
                    ch.events.push(X11DndOfferEvent::ReadResult {
                        read_id,
                        result: Err(X11DndReadError::Unavailable),
                    });
                    self.dnd_offer_reading.store(false, Ordering::Release);
                    (old_prop, None)
                }
                Some((target, time, is_preview)) => {
                    let (max_bytes, idle_timeout) = if is_preview {
                        (max_bytes.min(X11_DND_MAX_PREVIEW_BYTES), X11_DND_PREVIEW_IDLE_TIMEOUT)
                    } else {
                        (max_bytes, X11_DND_READ_IDLE_TIMEOUT)
                    };
                    let prop = offer_prop_atom(atoms, ch.prop_seq);
                    ch.prop_seq = ch.prop_seq.wrapping_add(1);
                    ch.active_read = Some(ActiveX11Read {
                        read_id,
                        target,
                        prop,
                        time,
                        max_bytes,
                        is_preview,
                        idle_timeout,
                        phase: ActiveX11ReadPhase::WaitingNotify,
                        deadline: now + idle_timeout,
                    });
                    self.dnd_offer_reading.store(true, Ordering::Release);
                    (old_prop, Some((target, prop, time)))
                }
            }
        };
        if let Some(prop) = old_prop {
            self.delete_dnd_prop(prop);
        }
        if let Some((target, prop, time)) = start {
            self.delete_dnd_prop(prop);
            let sent = self
                .xconn
                .xcb()
                .convert_selection(self.xwindow, atoms.XdndSelection, target, prop, time)
                .map(|c| c.ignore_error())
                .is_ok();
            if !sent {
                let mut ch = self.dnd_offer.lock().unwrap_or_else(|e| e.into_inner());
                if ch.active_read.as_ref().is_some_and(|r| r.read_id == read_id) {
                    ch.active_read = None;
                    self.dnd_offer_reading.store(false, Ordering::Release);
                    ch.events.push(X11DndOfferEvent::ReadResult {
                        read_id,
                        result: Err(X11DndReadError::Failed),
                    });
                }
            }
        }
        self.xconn.xcb().flush().ok();
        self.wake_pipe.wake();
    }

    pub(crate) fn cancel_dnd_offer_read(&self) {
        let prop = {
            let mut ch = self.dnd_offer.lock().unwrap_or_else(|e| e.into_inner());
            let prop = ch.cancel_active_read();
            self.dnd_offer_reading.store(false, Ordering::Release);
            prop
        };
        if let Some(prop) = prop {
            self.delete_dnd_prop(prop);
            self.xconn.xcb().flush().ok();
            self.wake_pipe.wake();
        }
    }

    pub(crate) fn finish_dnd_offer(&self, action: Option<X11DndAction>) {
        let (source, prop) = {
            let mut ch = self.dnd_offer.lock().unwrap_or_else(|e| e.into_inner());
            let res = ch.take_open();
            if ch.active_read.is_none() {
                self.dnd_offer_reading.store(false, Ordering::Release);
            }
            res
        };
        if let Some(prop) = prop {
            self.delete_dnd_prop(prop);
        }
        if let Some(src) = source.filter(|&s| s != x11::NONE) {
            let state = action.map_or(DndState::Rejected, DndState::Accepted);
            send_xdnd_finished(&self.xconn, self.xwindow, src, state);
        }
        if prop.is_some() || source.is_some() {
            self.xconn.xcb().flush().ok();
            self.wake_pipe.wake();
        }
    }

    pub(super) fn on_dnd_offer_source_destroyed(&self, source: xproto::Window) {
        let prop = {
            let mut ch = self.dnd_offer.lock().unwrap_or_else(|e| e.into_inner());
            let mut prop = None;
            if ch.hover.as_ref().is_some_and(|h| h.source == source) {
                prop = ch.clear_hover();
            }
            if ch.open.as_ref().is_some_and(|o| o.source == source) {
                let (_, open_prop) = ch.take_open();
                prop = prop.or(open_prop);
            }
            if ch.active_read.is_none() {
                self.dnd_offer_reading.store(false, Ordering::Release);
            }
            prop
        };
        if let Some(prop) = prop {
            self.delete_dnd_prop(prop);
            self.xconn.xcb().flush().ok();
            self.wake_pipe.wake();
        }
    }

    /// Handles `SelectionNotify` for an active MIME-offer read. Returns `true` if consumed.
    pub(super) fn on_dnd_offer_selection_notify(&self, ev: &xproto::SelectionNotifyEvent) -> bool {
        if !self.dnd_offer_reading.load(Ordering::Acquire) {
            return false;
        }
        let atoms = self.xconn.atoms();
        if ev.selection != atoms.XdndSelection {
            return false;
        }
        let matched = {
            let mut ch = self.dnd_offer.lock().unwrap_or_else(|e| e.into_inner());
            let Some(active) = ch.active_read.as_ref() else { return false };
            if !matches!(active.phase, ActiveX11ReadPhase::WaitingNotify)
                || !matches_x11_offer_notify(
                    active.target,
                    active.prop,
                    active.time,
                    ev.target,
                    ev.property,
                    ev.time,
                )
            {
                return false;
            }
            let (read_id, prop, max_bytes) = (active.read_id, active.prop, active.max_bytes);
            if ev.property == x11::NONE {
                ch.active_read = None;
                self.dnd_offer_reading.store(false, Ordering::Release);
                ch.events.push(X11DndOfferEvent::ReadResult {
                    read_id,
                    result: Err(X11DndReadError::Unavailable),
                });
                None
            } else {
                Some((read_id, prop, max_bytes))
            }
        };
        let Some((read_id, prop, max_bytes)) = matched else {
            self.wake_pipe.wake();
            return true;
        };
        let long_length = x11_dnd_long_length(max_bytes);
        let reply = self
            .xconn
            .xcb()
            .get_property(true, self.xwindow, prop, AtomEnum::ANY, 0, long_length)
            .ok()
            .and_then(|c| c.reply().ok());
        let mut need_delete = false;
        {
            let mut ch = self.dnd_offer.lock().unwrap_or_else(|e| e.into_inner());
            if !ch.active_read.as_ref().is_some_and(|r| r.read_id == read_id) {
                return true;
            }
            match reply {
                None => {
                    ch.active_read = None;
                    self.dnd_offer_reading.store(false, Ordering::Release);
                    ch.events.push(X11DndOfferEvent::ReadResult {
                        read_id,
                        result: Err(X11DndReadError::Failed),
                    });
                    need_delete = true;
                }
                Some(reply) if reply.type_ == atoms.INCR => {
                    if let Some(active) = ch.active_read.as_mut() {
                        active.phase = ActiveX11ReadPhase::Incr(X11IncrReceiver::new(max_bytes));
                        active.deadline = rune_core::time::now() + active.idle_timeout;
                    }
                }
                Some(reply) if reply.bytes_after == 0 && reply.value.len() <= max_bytes => {
                    ch.active_read = None;
                    self.dnd_offer_reading.store(false, Ordering::Release);
                    ch.events.push(X11DndOfferEvent::ReadResult {
                        read_id,
                        result: Ok(reply.value),
                    });
                }
                Some(_) => {
                    ch.active_read = None;
                    self.dnd_offer_reading.store(false, Ordering::Release);
                    ch.events.push(X11DndOfferEvent::ReadResult {
                        read_id,
                        result: Err(X11DndReadError::TooLarge),
                    });
                    need_delete = true;
                }
            }
        }
        if need_delete {
            self.delete_dnd_prop(prop);
        }
        self.xconn.xcb().flush().ok();
        self.wake_pipe.wake();
        true
    }

    pub(super) fn on_dnd_offer_property_notify(&self, ev: &xproto::PropertyNotifyEvent) {
        if !self.dnd_offer_reading.load(Ordering::Acquire) || ev.state != Property::NEW_VALUE {
            return;
        }
        let matched = {
            let ch = self.dnd_offer.lock().unwrap_or_else(|e| e.into_inner());
            ch.active_read.as_ref().and_then(|active| {
                (active.prop == ev.atom && matches!(active.phase, ActiveX11ReadPhase::Incr(_)))
                    .then_some((active.read_id, active.prop, active.max_bytes))
            })
        };
        let Some((read_id, prop, max_bytes)) = matched else { return };
        let long_length = x11_dnd_long_length(max_bytes);
        let reply = self
            .xconn
            .xcb()
            .get_property(true, self.xwindow, prop, AtomEnum::ANY, 0, long_length)
            .ok()
            .and_then(|c| c.reply().ok());
        let mut need_delete = false;
        let mut finished = false;
        {
            let mut ch = self.dnd_offer.lock().unwrap_or_else(|e| e.into_inner());
            if !ch.active_read.as_ref().is_some_and(|r| r.read_id == read_id) {
                return;
            }
            match reply {
                None => {
                    ch.active_read = None;
                    self.dnd_offer_reading.store(false, Ordering::Release);
                    ch.events.push(X11DndOfferEvent::ReadResult {
                        read_id,
                        result: Err(X11DndReadError::Failed),
                    });
                    need_delete = true;
                    finished = true;
                }
                Some(reply) if reply.bytes_after != 0 => {
                    ch.active_read = None;
                    self.dnd_offer_reading.store(false, Ordering::Release);
                    ch.events.push(X11DndOfferEvent::ReadResult {
                        read_id,
                        result: Err(X11DndReadError::TooLarge),
                    });
                    need_delete = true;
                    finished = true;
                }
                Some(reply) => {
                    let step = match ch.active_read.as_mut().map(|a| &mut a.phase) {
                        Some(ActiveX11ReadPhase::Incr(rx)) => rx.push_chunk(&reply.value),
                        _ => return,
                    };
                    match step {
                        X11IncrStep::NeedMore => {
                            if let Some(active) = ch.active_read.as_mut() {
                                active.deadline = rune_core::time::now() + active.idle_timeout;
                            }
                        }
                        X11IncrStep::Complete => {
                            let bytes = match ch.active_read.take().map(|a| a.phase) {
                                Some(ActiveX11ReadPhase::Incr(rx)) => rx.into_bytes(),
                                _ => Vec::new(),
                            };
                            self.dnd_offer_reading.store(false, Ordering::Release);
                            ch.events.push(X11DndOfferEvent::ReadResult {
                                read_id,
                                result: Ok(bytes),
                            });
                            finished = true;
                        }
                        X11IncrStep::TooLarge => {
                            ch.active_read = None;
                            self.dnd_offer_reading.store(false, Ordering::Release);
                            ch.events.push(X11DndOfferEvent::ReadResult {
                                read_id,
                                result: Err(X11DndReadError::TooLarge),
                            });
                            need_delete = true;
                            finished = true;
                        }
                    }
                }
            }
        }
        if need_delete {
            self.delete_dnd_prop(prop);
        }
        self.xconn.xcb().flush().ok();
        if finished {
            self.wake_pipe.wake();
        }
    }

    pub(crate) fn dnd_offer_read_deadline(&self) -> Option<Instant> {
        if !self.dnd_offer_reading.load(Ordering::Acquire) {
            return None;
        }
        let ch = self.dnd_offer.lock().unwrap_or_else(|e| e.into_inner());
        ch.active_read.as_ref().map(|r| r.deadline)
    }

    pub(crate) fn poll_dnd_offer_timeout(&self, now: Instant) {
        if !self.dnd_offer_reading.load(Ordering::Acquire) {
            return;
        }
        let prop = {
            let mut ch = self.dnd_offer.lock().unwrap_or_else(|e| e.into_inner());
            let prop = ch.poll_timeout(now);
            if prop.is_some() {
                self.dnd_offer_reading.store(false, Ordering::Release);
            }
            prop
        };
        if let Some(prop) = prop {
            self.delete_dnd_prop(prop);
            self.xconn.xcb().flush().ok();
        }
    }
}

impl X11EventProcessor {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_xdnd_offer_position(
        &mut self,
        window: xproto::Window,
        source: xproto::Window,
        pos: (i16, i16),
        pos_changed: bool,
        time: u32,
        action: Option<X11DndAction>,
        win: &X11WindowInner,
    ) {
        let need_enter = !self.dnd.offer_hover_emitted;
        let mime_pairs = self.dnd.resolve_mime_names();
        if mime_pairs.is_empty() {
            self.dnd.send_status(window, source, DndState::Rejected);
            self.xconn.xcb().flush().ok();
            return;
        }
        let enter_data = need_enter.then(|| {
            let mimes: Vec<String> = mime_pairs.iter().map(|(n, _)| n.clone()).collect();
            (mimes, mime_pairs.to_vec())
        });
        let action_changed = self.dnd.last_action != action;
        self.dnd.last_action = action;
        self.dnd.offer_mode = true;
        let root_pos = (i32::from(pos.0), i32::from(pos.1));
        if let Some((mimes, pairs)) = enter_data {
            self.dnd.offer_hover_emitted = true;
            win.set_dnd_hover_offer(source, time, pairs);
            win.push_dnd_offer_event(X11DndOfferEvent::Enter { mimes, root_pos, action });
        } else {
            win.update_dnd_hover_time(source, time);
            if pos_changed || action_changed {
                win.push_dnd_offer_event(X11DndOfferEvent::Move { root_pos, action });
            }
        }
        win.dnd_hover_root.store(pack_dnd_drop_root(pos.0, pos.1), Ordering::Release);
        let managed = win.dnd_feedback_managed.load(Ordering::Acquire);
        let outcome = win.dnd_feedback.on_position(source, !pos_changed && !action_changed, managed);
        if let Some((old_source, old_count)) = outcome.displaced {
            send_xdnd_status_count(&self.xconn, window, old_source, DndState::Rejected, old_count);
        }
        match outcome.decision {
            PositionDecision::Reply { source: reply_src, count, accepted } => {
                let state = if accepted {
                    DndState::Accepted(win.dnd_feedback.action())
                } else {
                    DndState::Rejected
                };
                send_xdnd_status_count(&self.xconn, window, reply_src, state, count);
            }
            PositionDecision::Defer => {
                win.redraw_requested.store(true, Ordering::Release);
                win.wake_pipe.wake();
            }
        }
        self.xconn.xcb().flush().ok();
    }

    pub(super) fn on_xdnd_offer_drop(
        &mut self,
        window: xproto::Window,
        source: xproto::Window,
        drop_time: u32,
        win: Option<&X11WindowInner>,
    ) {
        let Some(win) = win else {
            self.dnd.send_finished(window, source, DndState::Rejected);
            self.reset_dnd();
            self.xconn.xcb().flush().ok();
            return;
        };
        let managed = win.dnd_feedback_managed.load(Ordering::Acquire);
        let accepted = win.dnd_feedback.accept_drop(true, managed);
        let mime_pairs = self.dnd.resolve_mime_names().to_vec();
        if !accepted || mime_pairs.is_empty() {
            win.clear_dnd_session();
            if self.dnd.offer_hover_emitted {
                win.push_dnd_offer_event(X11DndOfferEvent::Leave);
            }
            self.dnd.send_finished(window, source, DndState::Rejected);
            self.reset_dnd();
            self.xconn.xcb().flush().ok();
            return;
        }
        let chosen = match win.dnd_feedback.explicit_action() {
            Some(Some(act)) => Some(act),
            _ => self.dnd.last_action,
        };
        let root_pos = self
            .dnd
            .last_root_pos
            .map_or((0, 0), |(x, y)| (i32::from(x), i32::from(y)));
        let mimes = mime_pairs.iter().map(|(n, _)| n.clone()).collect();
        win.clear_dnd_session();
        win.open_dnd_offer(
            source,
            drop_time,
            mime_pairs,
            X11DndOfferEvent::Drop { mimes, root_pos, action: chosen },
        );
        self.reset_dnd();
    }

    pub(crate) fn on_dnd_property_notify(
        &mut self,
        ev: &xproto::PropertyNotifyEvent,
        windows: &FxHashMap<u32, Weak<X11WindowInner>>,
    ) {
        if let Some(win) = windows.get(&ev.window).and_then(Weak::upgrade) {
            win.on_dnd_offer_property_notify(ev);
        }
    }
}
