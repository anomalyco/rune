//! Executes ordered XDND v5 state-machine [`Effect`]s against the worker's private `XcbConn`.

use std::time::Instant;

use rune_transfer::drag_out::{DragOperation, DragOutcome};
use rune_x11::{
    self as x11,
    xproto::{ChangeWindowAttributesAux, EventMask, PropMode},
};

use super::super::machine::{DragId, Effect};
use super::super::protocol::{encode_drop, encode_enter, encode_leave, encode_position};
use super::super::x11_ops::{SessionSetup, check_conn, send_client_msg, send_selection_notify};

pub(super) fn execute_effects(
    setup: &mut SessionSetup,
    effects: Vec<Effect>,
    deadline: &mut Option<Instant>,
    outcome: &mut Option<DragOutcome>,
    needs_flush: &mut bool,
    last_pointer: &mut (i16, i16),
    actions_out: &mut Vec<(DragId, Option<DragOperation>)>,
) -> bool {
    let conn = &setup.conn;
    let atoms = &setup.atoms;
    let mut alive = true;
    for effect in effects {
        match effect {
            Effect::ScheduleTimeout(dur) => *deadline = Some(crate::time::now() + dur),
            Effect::ActionChanged { drag_id, action } => actions_out.push((drag_id, action)),
            Effect::Complete { outcome: out, .. } => {
                *deadline = None;
                *outcome = Some(out);
            }
            _ if !alive => {}
            Effect::SendEnter { target, source_window, type_atoms } => {
                let data = encode_enter(source_window, target.version, &type_atoms);
                alive &= send_client_msg(conn, target.window, target.proxy, atoms.enter, data);
            }
            Effect::SendPosition { target, source_window, root_x, root_y, timestamp, action } => {
                let data = encode_position(source_window, root_x, root_y, timestamp, action.to_atom(atoms));
                alive &= send_client_msg(conn, target.window, target.proxy, atoms.position, data);
            }
            Effect::SendLeave { target, source_window } => {
                alive &= send_client_msg(conn, target.window, target.proxy, atoms.leave, encode_leave(source_window));
            }
            Effect::SendDrop { target, source_window, timestamp } => {
                alive &= send_client_msg(conn, target.window, target.proxy, atoms.drop, encode_drop(source_window, timestamp));
            }
            Effect::MoveDragIcon { root_x, root_y } => {
                *last_pointer = (root_x, root_y);
                if let Some(icon) = &setup.icon_window {
                    alive &= check_conn(icon.move_to(conn, root_x, root_y));
                    if alive {
                        *needs_flush = true;
                    }
                }
            }
            Effect::UngrabAndHideIcon => {
                alive &= check_conn(conn.ungrab_pointer(x11::CURRENT_TIME));
                if alive {
                    alive &= check_conn(conn.ungrab_keyboard(x11::CURRENT_TIME));
                }
                if alive {
                    alive &= check_conn(conn.unmap_window(setup.source_window));
                }
                if let Some(icon) = setup.icon_window.take()
                    && alive
                {
                    icon.destroy(conn);
                }
            }
            Effect::ReplySelectionDirect {
                requestor, selection, target_atom, property, time, format, data_type, bytes,
            } => {
                let write_res = if format == 32 {
                    let words: Vec<u32> =
                        bytes.as_chunks::<4>().0.iter().copied().map(u32::from_ne_bytes).collect();
                    conn.change_property32(PropMode::REPLACE, requestor, property, data_type, &words)
                } else {
                    conn.change_property8(PropMode::REPLACE, requestor, property, data_type, &bytes)
                };
                let write_ok = write_res.is_ok();
                if !check_conn(write_res) {
                    alive = false;
                    continue;
                }
                let prop = if write_ok { property } else { x11::NONE };
                alive &= send_selection_notify(conn, requestor, selection, target_atom, prop, time);
            }
            Effect::StartSelectionIncr {
                requestor, selection, target_atom, property, time, total_len,
            } => {
                let attr = ChangeWindowAttributesAux::new()
                    .event_mask(EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY);
                if !check_conn(conn.change_window_attributes(requestor, &attr)) {
                    alive = false;
                    continue;
                }
                let write_res = conn.change_property32(
                    PropMode::REPLACE,
                    requestor,
                    property,
                    atoms.incr,
                    &[total_len],
                );
                let write_ok = write_res.is_ok();
                if !check_conn(write_res) {
                    alive = false;
                    continue;
                }
                let prop = if write_ok { property } else { x11::NONE };
                alive &= send_selection_notify(conn, requestor, selection, target_atom, prop, time);
            }
            Effect::WriteIncrChunk { requestor, property, target_atom, bytes } => {
                alive &= check_conn(conn.change_property8(
                    PropMode::REPLACE,
                    requestor,
                    property,
                    target_atom,
                    &bytes,
                ));
            }
            Effect::RefuseSelection { requestor, selection, target_atom, time } => {
                alive &= send_selection_notify(conn, requestor, selection, target_atom, x11::NONE, time);
            }
            Effect::Flush => {
                alive &= check_conn(conn.flush());
                *needs_flush = false;
            }
        }
    }
    alive
}
