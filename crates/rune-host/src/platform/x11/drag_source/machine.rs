//! Explicit cross-platform state machine for an X11 XDND v5 drag-out session.
//!
//! Tracks `Idle -> Dragging -> WaitingStatusOnDrop | Dropped -> Idle`, enforces XDND v5
//! `XdndPosition` / `XdndStatus` synchronization (coalescing moves while awaiting status and
//! honouring suppression rectangles), mutes own-app windows when `!within_app`, serves ICCCM
//! `SelectionRequest`s (`TARGETS`, `TIMESTAMP`, direct payloads, and bounded `INCR` transfers),
//! and guarantees the `Complete` outcome fires at most once across every exit path.

use std::time::Duration;

use super::protocol::{XdndAction, XdndAtoms, point_in_rect};
use rune_transfer::drag_out::{DragOperation, DragOperations, DragOutcome};

mod transfer;
mod types;

#[doc(hidden)] pub use types::*;

fn finish_timeout(action: XdndAction, offered: DragOperations) -> Duration {
    if action == XdndAction::Ask || offered.contains(DragOperation::Ask) {
        ASK_FINISH_TIMEOUT
    } else {
        DROP_FINISH_TIMEOUT
    }
}

fn session_data_mut(state: &mut State) -> Option<&mut SessionData> {
    match state {
        State::Idle => None,
        State::Dragging(s) => Some(&mut s.data),
        State::WaitingStatusOnDrop(s) => Some(&mut s.data),
        State::Dropped(s) => Some(&mut s.data),
    }
}

/// Ends the drag `drag_id` with `outcome`, leaving `state` idle. `flush` also flushes the
/// connection, as every live-session exit does.
#[doc(hidden)] pub fn cancel_to(state: &mut State, drag_id: DragId, outcome: DragOutcome, flush: bool, out: &mut Vec<Effect>) {
    *state = State::Idle;
    out.push(Effect::Complete { drag_id, outcome });
    if flush {
        out.push(Effect::Flush);
    }
}

/// Ends whatever drag `state` holds with `outcome`, releasing the grab and saying goodbye
/// to the hovered target first when the session was still live.
#[doc(hidden)] pub fn cancel_active(state: &mut State, outcome: DragOutcome, flush: bool, out: &mut Vec<Effect>) {
    let (drag_id, leave, ungrab) = match std::mem::take(state) {
        State::Idle => return,
        State::Dragging(s) => {
            let source_window = s.data.source_window;
            let leave = s.hover.map(|hover| (hover.target, source_window));
            (s.data.drag_id, leave, true)
        }
        State::WaitingStatusOnDrop(s) => (s.data.drag_id, Some((s.target, s.data.source_window)), false),
        State::Dropped(s) => (s.data.drag_id, None, false),
    };
    if flush {
        if ungrab {
            out.push(Effect::UngrabAndHideIcon);
        }
        if let Some((target, source_window)) = leave {
            out.push(Effect::SendLeave { target, source_window });
        }
    }
    cancel_to(state, drag_id, outcome, flush, out);
}

/// Consumes one FIFO `XdndStatus` reply against `in_flight`. Returns `true` only when it answers
/// the sole active, non-expired `XdndPosition`; rejects unsolicited (`0`) replies and consumes
/// stale replies (`in_flight > 1` or `!waiting` after a timeout) without accepting.
#[inline]
fn take_authoritative_status(in_flight: &mut u32, waiting: bool) -> bool {
    if *in_flight == 0 {
        return false;
    }
    *in_flight -= 1;
    waiting && *in_flight == 0
}

#[inline]
fn position_redundant(
    last_action: XdndAction,
    last_pos: Option<(i16, i16)>,
    suppress_rect: Option<[i32; 4]>,
    root_x: i16,
    root_y: i16,
    action: XdndAction,
) -> bool {
    if action != last_action {
        return false;
    }
    last_pos == Some((root_x, root_y))
        || suppress_rect.is_some_and(|r| point_in_rect(i32::from(root_x), i32::from(root_y), r))
}

/// Sends `XdndPosition` for `hover`, or holds the move as its `pending_move` while a status is
/// outstanding. A move that repeats the last sent action and either matches `last_sent_pos` or
/// falls inside the target's suppression rectangle is dropped.
#[doc(hidden)] pub fn try_send_position(
    hover: &mut TargetHover,
    source_window: u32,
    root_x: i16,
    root_y: i16,
    timestamp: u32,
    action: XdndAction,
    out: &mut Vec<Effect>,
) {
    if hover.waiting_status {
        hover.pending_move = Some(PendingMove { root_x, root_y, timestamp, action });
        return;
    }
    if position_redundant(
        hover.last_sent_action,
        Some(hover.last_sent_pos),
        hover.suppress_rect,
        root_x,
        root_y,
        action,
    ) {
        return;
    }
    hover.waiting_status = true;
    hover.in_flight_statuses = hover.in_flight_statuses.saturating_add(1);
    hover.last_sent_action = action;
    hover.last_sent_pos = (root_x, root_y);
    out.push(Effect::SendPosition {
        target: hover.target,
        source_window,
        root_x,
        root_y,
        timestamp,
        action,
    });
    out.push(Effect::ScheduleTimeout(STATUS_TIMEOUT));
    out.push(Effect::Flush);
}

/// Sends `XdndDrop` for `data` and `target`, schedules the wait for `XdndFinished` that
/// `status_action` implies, and enters [`State::Dropped`].
#[doc(hidden)] pub fn enter_dropped(
    state: &mut State,
    data: SessionData,
    target: TargetInfo,
    status_action: XdndAction,
    drop_timestamp: u32,
    out: &mut Vec<Effect>,
) {
    out.push(Effect::SendDrop {
        target,
        source_window: data.source_window,
        timestamp: drop_timestamp,
    });
    out.push(Effect::ScheduleTimeout(finish_timeout(status_action, data.offered_ops)));
    out.push(Effect::Flush);
    *state = State::Dropped(DroppedSession { data, target, status_action });
}

/// Advances `state` by `event` and returns the ordered side effects to perform.
#[doc(hidden)] pub fn step(state: &mut State, atoms: &XdndAtoms, event: Event) -> Vec<Effect> {
    let mut out = Vec::new();
    match event {
        Event::Start {
            drag_id,
            origin_window,
            source_window,
            timestamp,
            offered_ops,
            within_app,
            offers,
            max_direct_bytes,
        } => {
            if !state.is_idle() {
                cancel_active(state, DragOutcome::Cancelled, true, &mut out);
            }
            if offers.is_empty() {
                cancel_to(state, drag_id, DragOutcome::Cancelled, false, &mut out);
                return out;
            }
            *state = State::Dragging(DraggingSession {
                data: SessionData {
                    drag_id,
                    origin_window,
                    source_window,
                    timestamp,
                    offered_ops,
                    within_app,
                    offers,
                    max_direct_bytes: max_direct_bytes.max(1024),
                    incr: Vec::new(),
                },
                hover: None,
            });
        }
        Event::PointerMotion { root_x, root_y, timestamp, mods, target, is_own_window } => {
            let State::Dragging(s) = state else { return out };
            out.push(Effect::MoveDragIcon { root_x, root_y });
            let effective_target = if is_own_window && !s.data.within_app { None } else { target };
            let action = XdndAction::resolve_for_mods(s.data.offered_ops, mods);
            let same_target = match (&s.hover, effective_target) {
                (Some(h), Some(t)) => h.target.window == t.window,
                (None, None) => true,
                _ => false,
            };
            if !same_target {
                if let Some(old) = s.hover.take() {
                    out.push(Effect::SendLeave {
                        target: old.target,
                        source_window: s.data.source_window,
                    });
                    if old.accepted_action.to_drag_operation().is_some() {
                        out.push(Effect::ActionChanged { drag_id: s.data.drag_id, action: None });
                    }
                }
                if let Some(t) = effective_target {
                    out.push(Effect::SendEnter {
                        target: t,
                        source_window: s.data.source_window,
                        type_atoms: s.data.type_atoms(),
                    });
                    out.push(Effect::SendPosition {
                        target: t,
                        source_window: s.data.source_window,
                        root_x,
                        root_y,
                        timestamp,
                        action,
                    });
                    out.push(Effect::ScheduleTimeout(STATUS_TIMEOUT));
                    s.hover = Some(TargetHover {
                        target: t,
                        waiting_status: true,
                        in_flight_statuses: 1,
                        accepted: false,
                        accepted_action: XdndAction::None,
                        last_sent_action: action,
                        last_sent_pos: (root_x, root_y),
                        suppress_rect: None,
                        pending_move: None,
                    });
                }
                out.push(Effect::Flush);
            } else if let Some(h) = s.hover.as_mut() {
                try_send_position(h, s.data.source_window, root_x, root_y, timestamp, action, &mut out);
            } else {
                out.push(Effect::Flush);
            }
        }
        Event::ModifiersChanged { root_x, root_y, timestamp, mods } => {
            let State::Dragging(s) = state else { return out };
            let Some(h) = s.hover.as_mut() else { return out };
            let action = XdndAction::resolve_for_mods(s.data.offered_ops, mods);
            if action == h.last_sent_action {
                return out;
            }
            try_send_position(h, s.data.source_window, root_x, root_y, timestamp, action, &mut out);
        }
        Event::XdndStatus { target, accepted, want_position, suppress_rect, action } => {
            match state {
                State::Dragging(s) => {
                    let Some(h) = s.hover.as_mut().filter(|h| h.target.window == target) else {
                        return out;
                    };
                    if !take_authoritative_status(&mut h.in_flight_statuses, h.waiting_status) {
                        return out;
                    }
                    h.waiting_status = false;
                    let prev_op = h.accepted_action.to_drag_operation();
                    h.accepted = accepted;
                    h.accepted_action = if accepted { action } else { XdndAction::None };
                    let next_op = h.accepted_action.to_drag_operation();
                    if next_op != prev_op {
                        out.push(Effect::ActionChanged { drag_id: s.data.drag_id, action: next_op });
                    }
                    h.suppress_rect = if accepted && !want_position { suppress_rect } else { None };
                    if let Some(pm) = h.pending_move.take() {
                        try_send_position(
                            h,
                            s.data.source_window,
                            pm.root_x,
                            pm.root_y,
                            pm.timestamp,
                            pm.action,
                            &mut out,
                        );
                    }
                }
                State::WaitingStatusOnDrop(wd) => {
                    if wd.target.window != target
                        || !take_authoritative_status(&mut wd.in_flight_statuses, true)
                    {
                        return out;
                    }
                    if let Some(pm) = wd.pending_move.take() {
                        let rect = if accepted && !want_position { suppress_rect } else { None };
                        if !position_redundant(
                            wd.last_sent_action,
                            None,
                            rect,
                            pm.root_x,
                            pm.root_y,
                            pm.action,
                        ) {
                            wd.last_sent_action = pm.action;
                            wd.in_flight_statuses = wd.in_flight_statuses.saturating_add(1);
                            out.push(Effect::SendPosition {
                                target: wd.target,
                                source_window: wd.data.source_window,
                                root_x: pm.root_x,
                                root_y: pm.root_y,
                                timestamp: pm.timestamp,
                                action: pm.action,
                            });
                            out.push(Effect::ScheduleTimeout(STATUS_BEFORE_DROP_TIMEOUT));
                            out.push(Effect::Flush);
                            return out;
                        }
                    }
                    let State::WaitingStatusOnDrop(wd) = std::mem::take(state) else { unreachable!() };
                    if accepted {
                        enter_dropped(state, wd.data, wd.target, action, wd.drop_timestamp, &mut out);
                    } else {
                        out.push(Effect::SendLeave {
                            target: wd.target,
                            source_window: wd.data.source_window,
                        });
                        cancel_to(state, wd.data.drag_id, DragOutcome::NotAccepted, true, &mut out);
                    }
                }
                State::Idle | State::Dropped(_) => {}
            }
        }
        Event::ButtonReleased { timestamp } => {
            let State::Dragging(_) = state else { return out };
            let State::Dragging(s) = std::mem::take(state) else { unreachable!() };
            out.push(Effect::UngrabAndHideIcon);
            match s.hover {
                Some(mut h) if h.waiting_status => {
                    let pending_move = h.pending_move.take().filter(|pm| {
                        !position_redundant(
                            h.last_sent_action,
                            Some(h.last_sent_pos),
                            None,
                            pm.root_x,
                            pm.root_y,
                            pm.action,
                        )
                    });
                    out.push(Effect::ScheduleTimeout(STATUS_BEFORE_DROP_TIMEOUT));
                    out.push(Effect::Flush);
                    *state = State::WaitingStatusOnDrop(WaitingDropSession {
                        data: s.data,
                        target: h.target,
                        drop_timestamp: timestamp,
                        last_sent_action: h.last_sent_action,
                        in_flight_statuses: h.in_flight_statuses,
                        pending_move,
                    });
                }
                Some(h) if h.accepted => {
                    enter_dropped(state, s.data, h.target, h.accepted_action, timestamp, &mut out);
                }
                Some(h) => {
                    out.push(Effect::SendLeave {
                        target: h.target,
                        source_window: s.data.source_window,
                    });
                    cancel_to(state, s.data.drag_id, DragOutcome::NotAccepted, true, &mut out);
                }
                None => cancel_to(state, s.data.drag_id, DragOutcome::NotAccepted, true, &mut out),
            }
        }
        Event::EscapePressed => {
            if matches!(state, State::Dragging(_)) {
                cancel_active(state, DragOutcome::Escaped, true, &mut out);
            }
        }
        Event::SelectionRequest { requestor, selection, target_atom, property, time } => {
            out = transfer::serve_request(state, atoms, requestor, selection, target_atom, property, time);
        }
        Event::PropertyDeleted { window, property } => {
            out = transfer::serve_incr_chunk(state, window, property);
        }
        Event::XdndFinished { target, accepted, action } => {
            let State::Dropped(d) = state else { return out };
            if d.target.window != target {
                return out;
            }
            let State::Dropped(d) = std::mem::take(state) else { unreachable!() };
            let outcome = XdndAction::finished_outcome(
                accepted,
                action,
                d.status_action,
                d.data.offered_ops,
                d.target.version,
            );
            cancel_to(state, d.data.drag_id, outcome, true, &mut out);
        }
        Event::SelectionClear => {
            cancel_active(state, DragOutcome::Cancelled, true, &mut out);
        }
        Event::Timeout => match state {
            State::Dragging(s) => {
                if let Some(h) = s.hover.as_mut()
                    && h.waiting_status
                {
                    let prev_op = h.accepted_action.to_drag_operation();
                    h.waiting_status = false;
                    h.accepted = false;
                    h.accepted_action = XdndAction::None;
                    if prev_op.is_some() {
                        out.push(Effect::ActionChanged { drag_id: s.data.drag_id, action: None });
                    }
                    h.suppress_rect = None;
                    if let Some(pm) = h.pending_move.take() {
                        try_send_position(
                            h,
                            s.data.source_window,
                            pm.root_x,
                            pm.root_y,
                            pm.timestamp,
                            pm.action,
                            &mut out,
                        );
                    }
                }
            }
            State::WaitingStatusOnDrop(_) | State::Dropped(_) => {
                cancel_active(state, DragOutcome::Cancelled, true, &mut out);
            }
            State::Idle => {}
        },
        Event::OriginWindowClosed { window } => {
            let matches_origin = match state {
                State::Idle => false,
                State::Dragging(s) => s.data.origin_window == window,
                State::WaitingStatusOnDrop(s) => s.data.origin_window == window,
                State::Dropped(s) => s.data.origin_window == window,
            };
            if matches_origin {
                cancel_active(state, DragOutcome::Cancelled, true, &mut out);
            }
        }
        Event::DisplayLost => {
            cancel_active(state, DragOutcome::Cancelled, false, &mut out);
        }
        Event::Shutdown => {
            cancel_active(state, DragOutcome::Cancelled, true, &mut out);
        }
    }
    out
}
