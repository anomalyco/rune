//! Live XCB wire driver for X11 popup XDND v5 file drops.

use rune_core::fx::FxHashSet;
use rune_x11::XcbConn;
use rune_x11::xproto::{
    AtomEnum, ClientMessageEvent, EventMask, PropMode, SelectionNotifyEvent,
};

use crate::el::DropFeedback;
use crate::popup::host::backend::PopupDropInterest;
use crate::popup::x11::backend::X11PopupBackend;
use crate::popup::x11::geometry::physical_to_logical;
use crate::popup::{BackendEvent, PopupId};

use super::{
    MAX_XDND_URI_LIST_BYTES, XDND_VERSION, XdndAtoms, XdndEffect, XdndEvent, XdndState,
    decode_xdnd_root_pos, step_xdnd,
};

const MAX_TYPE_LIST_ATOMS: u32 = 256;

/// Lazily initialized XDND v5 state attached to [`super::super::window::X11PopupConnection`].
pub(in super::super) struct X11PopupDnd {
    atoms: XdndAtoms,
    state: XdndState,
    aware: FxHashSet<u32>,
}

impl X11PopupDnd {
    fn intern(conn: &XcbConn) -> Option<Self> {
        let names: [&[u8]; 15] = [
            b"XdndAware",
            b"XdndEnter",
            b"XdndPosition",
            b"XdndStatus",
            b"XdndLeave",
            b"XdndDrop",
            b"XdndFinished",
            b"XdndSelection",
            b"XdndTypeList",
            b"XdndActionCopy",
            b"XdndActionMove",
            b"XdndActionLink",
            b"XdndActionAsk",
            b"XdndActionPrivate",
            b"text/uri-list",
        ];
        let mut cookies = Vec::with_capacity(names.len());
        for name in names {
            cookies.push(conn.intern_atom(false, name).ok()?);
        }
        let mut vals = [0u32; 15];
        for (slot, cookie) in vals.iter_mut().zip(cookies) {
            *slot = cookie.reply().ok()?.atom;
        }
        let atoms = XdndAtoms {
            aware: vals[0],
            enter: vals[1],
            position: vals[2],
            status: vals[3],
            leave: vals[4],
            drop: vals[5],
            finished: vals[6],
            selection: vals[7],
            type_list: vals[8],
            action_copy: vals[9],
            action_move: vals[10],
            action_link: vals[11],
            action_ask: vals[12],
            action_private: vals[13],
            text_uri_list: vals[14],
        };
        if atoms.aware == 0 || atoms.selection == 0 || atoms.text_uri_list == 0 {
            return None;
        }
        Some(Self {
            atoms,
            state: XdndState::Idle,
            aware: FxHashSet::default(),
        })
    }

    fn read_type_list(&self, conn: &XcbConn, source: u32) -> Vec<u32> {
        let Ok(cookie) = conn.get_property(
            false,
            source,
            self.atoms.type_list,
            AtomEnum::ATOM,
            0,
            MAX_TYPE_LIST_ATOMS,
        ) else {
            return Vec::new();
        };
        let Ok(reply) = cookie.reply() else {
            return Vec::new();
        };
        reply.value32().map(Iterator::collect).unwrap_or_default()
    }

    fn read_uri_list(&self, conn: &XcbConn, requestor: u32, property: u32) -> Option<Vec<u8>> {
        if property == 0 {
            return None;
        }
        let long_len = (MAX_XDND_URI_LIST_BYTES / 4) as u32;
        let reply = conn
            .get_property(
                true,
                requestor,
                property,
                self.atoms.text_uri_list,
                0,
                long_len,
            )
            .ok()?
            .reply()
            .ok()?;
        if reply.bytes_after > 0 || reply.format != 8 {
            return Some(Vec::new());
        }
        Some(reply.value)
    }

    fn send_client_msg(conn: &XcbConn, dest: u32, type_: u32, data: [u32; 5]) {
        if dest == 0 || type_ == 0 {
            return;
        }
        let ev = ClientMessageEvent::new(32, dest, type_, data);
        if let Ok(cookie) = conn.send_event(false, dest, EventMask::NO_EVENT, ev) {
            cookie.ignore_error();
        }
    }

    fn apply_wire(&self, conn: &XcbConn, effects: Vec<XdndEffect>) -> Vec<(PopupId, crate::window::FileStep)> {
        let mut emits = Vec::new();
        let mut flush = false;
        for eff in effects {
            match eff {
                XdndEffect::ConvertSelection { requestor, time } => {
                    if let Ok(cookie) = conn.convert_selection(
                        requestor,
                        self.atoms.selection,
                        self.atoms.text_uri_list,
                        self.atoms.selection,
                        time,
                    ) {
                        cookie.ignore_error();
                        flush = true;
                    }
                }
                XdndEffect::SendStatus {
                    target,
                    source,
                    accepted,
                    action_atom,
                } => {
                    let flags = u32::from(accepted);
                    let action = if accepted { action_atom } else { 0 };
                    Self::send_client_msg(
                        conn,
                        source,
                        self.atoms.status,
                        [target, flags, 0, 0, action],
                    );
                    flush = true;
                }
                XdndEffect::SendFinished {
                    target,
                    source,
                    accepted,
                    action_atom,
                } => {
                    let flags = u32::from(accepted);
                    let action = if accepted { action_atom } else { 0 };
                    Self::send_client_msg(
                        conn,
                        source,
                        self.atoms.finished,
                        [target, flags, action, 0, 0],
                    );
                    flush = true;
                }
                XdndEffect::Emit { id, step } => emits.push((id, step)),
            }
        }
        if flush {
            conn.flush().ok();
        }
        emits
    }

    fn active_version(&self) -> u32 {
        match &self.state {
            XdndState::Hovering(a) | XdndState::AwaitingDrop(a) => a.version,
            XdndState::Idle => 0,
        }
    }
}

impl X11PopupBackend {
    pub(in super::super) fn set_xdnd_interest(
        &mut self,
        id: PopupId,
        interest: PopupDropInterest,
    ) {
        if self.display_dead {
            return;
        }
        let Some((xwindow, passive)) = self
            .popups
            .get(&id)
            .filter(|e| e.state.is_live())
            .map(|e| (e.xwindow, e.state.is_passive()))
        else {
            return;
        };
        let enable = interest.files && !passive;
        let Some(pconn) = self.conn.as_mut() else {
            return;
        };
        if enable {
            if pconn.dnd.is_none() {
                let Some(dnd) = X11PopupDnd::intern(&pconn.conn) else {
                    return;
                };
                pconn.dnd = Some(Box::new(dnd));
            }
            let Some(dnd) = pconn.dnd.as_deref_mut() else {
                return;
            };
            if dnd.aware.insert(xwindow) {
                if let Ok(cookie) = pconn.conn.change_property32(
                    PropMode::REPLACE,
                    xwindow,
                    dnd.atoms.aware,
                    AtomEnum::ATOM,
                    &[XDND_VERSION],
                ) {
                    cookie.ignore_error();
                }
                pconn.conn.flush().ok();
            }
        } else if let Some(dnd) = pconn.dnd.as_deref_mut()
            && dnd.aware.remove(&xwindow)
        {
            if let Ok(cookie) = pconn.conn.delete_property(xwindow, dnd.atoms.aware) {
                cookie.ignore_error();
            }
            let effects = step_xdnd(
                &mut dnd.state,
                &dnd.atoms,
                XdndEvent::TargetRemoved { target: xwindow },
            );
            let _ = dnd.apply_wire(&pconn.conn, effects);
            pconn.conn.flush().ok();
        }
    }

    pub(in super::super) fn set_xdnd_feedback(
        &mut self,
        id: PopupId,
        feedback: Option<&DropFeedback>,
    ) {
        let Some(fb) = feedback else {
            return;
        };
        let Some(dnd) = self.conn.as_mut().and_then(|c| c.dnd.as_deref_mut()) else {
            return;
        };
        let _ = step_xdnd(
            &mut dnd.state,
            &dnd.atoms,
            XdndEvent::Feedback {
                id,
                accepted: fb.accepted_operations(),
                preferred: fb.operation(),
            },
        );
    }

    pub(in super::super) fn on_xdnd_popup_destroyed(&mut self, xwindow: u32) {
        let dead = self.display_dead;
        let Some(pconn) = self.conn.as_mut() else {
            return;
        };
        let Some(dnd) = pconn.dnd.as_deref_mut() else {
            return;
        };
        dnd.aware.remove(&xwindow);
        let effects = step_xdnd(
            &mut dnd.state,
            &dnd.atoms,
            XdndEvent::TargetRemoved { target: xwindow },
        );
        if !dead {
            let _ = dnd.apply_wire(&pconn.conn, effects);
        }
    }

    pub(in super::super) fn handle_xdnd_client_message(&mut self, ev: &ClientMessageEvent) {
        if self.display_dead || ev.format != 32 {
            return;
        }
        let target_info = self.window_to_id.get(&ev.window).copied().and_then(|id| {
            let entry = self.popups.get(&id)?;
            if !entry.state.is_open() || entry.state.is_passive() {
                return None;
            }
            let rect = entry.state.physical_rect()?;
            let scale = entry.state.scale_factor().unwrap_or(1.0);
            Some((id, rect.x, rect.y, scale))
        });
        let emits = {
            let Some(pconn) = self.conn.as_mut() else {
                return;
            };
            let Some(dnd) = pconn.dnd.as_deref_mut() else {
                return;
            };
            let data = ev.data.as_data32();
            let xev = if ev.type_ == dnd.atoms.enter {
                let Some((id, _, _, _)) = target_info else {
                    return;
                };
                if !dnd.aware.contains(&ev.window) {
                    return;
                }
                let source = data[0];
                let flags = data[1];
                let version = flags >> 24;
                let has_uri_list = if (flags & 1) != 0 {
                    dnd.read_type_list(&pconn.conn, source)
                        .contains(&dnd.atoms.text_uri_list)
                } else {
                    [data[2], data[3], data[4]].contains(&dnd.atoms.text_uri_list)
                };
                XdndEvent::Enter {
                    id,
                    target: ev.window,
                    source,
                    version,
                    has_uri_list,
                }
            } else if ev.type_ == dnd.atoms.position {
                let source = data[0];
                let Some((_, ox, oy, scale)) = target_info else {
                    X11PopupDnd::send_client_msg(
                        &pconn.conn,
                        source,
                        dnd.atoms.status,
                        [ev.window, 0, 0, 0, 0],
                    );
                    pconn.conn.flush().ok();
                    return;
                };
                let (rx, ry) = decode_xdnd_root_pos(data[2]);
                let at = physical_to_logical(rx - ox, ry - oy, scale);
                let time = if dnd.active_version() >= 1 { data[3] } else { 0 };
                XdndEvent::Position {
                    target: ev.window,
                    source,
                    at,
                    time,
                    action_atom: data[4],
                }
            } else if ev.type_ == dnd.atoms.leave {
                XdndEvent::Leave {
                    target: ev.window,
                    source: data[0],
                }
            } else if ev.type_ == dnd.atoms.drop {
                let time = if dnd.active_version() >= 1 { data[2] } else { 0 };
                XdndEvent::Drop {
                    target: ev.window,
                    source: data[0],
                    time,
                }
            } else {
                return;
            };
            let effects = step_xdnd(&mut dnd.state, &dnd.atoms, xev);
            dnd.apply_wire(&pconn.conn, effects)
        };
        for (id, step) in emits {
            self.push_event(BackendEvent::FileDrop {
                id,
                step: Box::new(step),
            });
        }
    }

    pub(in super::super) fn handle_xdnd_selection_notify(&mut self, ev: &SelectionNotifyEvent) {
        if self.display_dead {
            return;
        }
        let emits = {
            let Some(pconn) = self.conn.as_mut() else {
                return;
            };
            let Some(dnd) = pconn.dnd.as_deref_mut() else {
                return;
            };
            if ev.selection != dnd.atoms.selection {
                return;
            }
            let bytes = if ev.target == dnd.atoms.text_uri_list {
                dnd.read_uri_list(&pconn.conn, ev.requestor, ev.property)
            } else {
                None
            };
            let effects = step_xdnd(
                &mut dnd.state,
                &dnd.atoms,
                XdndEvent::Selection {
                    requestor: ev.requestor,
                    bytes,
                },
            );
            dnd.apply_wire(&pconn.conn, effects)
        };
        for (id, step) in emits {
            self.push_event(BackendEvent::FileDrop {
                id,
                step: Box::new(step),
            });
        }
    }
}
