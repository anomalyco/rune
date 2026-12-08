//! Explicit cross-platform state machine for an X11 XDND v5 drag-out session.
//!
//! Tracks `Idle -> Dragging -> WaitingStatusOnDrop | Dropped -> Idle`, enforces XDND v5
//! `XdndPosition` / `XdndStatus` synchronization (coalescing moves while awaiting status and
//! honouring suppression rectangles), mutes own-app windows when `!within_app`, serves ICCCM
//! `SelectionRequest`s (`TARGETS`, `TIMESTAMP`, direct payloads, and bounded `INCR` transfers),
//! and guarantees the `Complete` outcome fires at most once across every exit path.

use std::sync::Arc;
use std::time::Duration;

use super::protocol::{XdndAction, XdndAtoms, point_in_rect};
use crate::Mods;
use crate::drag_out::{DragOperation, DragOperations, DragOutcome};

/// How long to wait for a pending first `XdndStatus` after mouse release before cancelling.
pub(crate) const STATUS_BEFORE_DROP_TIMEOUT: Duration = Duration::from_millis(500);

/// How long to wait in `Dropped` for `XdndFinished` on a concrete action (`Copy`/`Move`/`Link`).
pub(crate) const DROP_FINISH_TIMEOUT: Duration = Duration::from_secs(10);

/// Longer finish window when `XdndActionAsk` may open a target popup menu (e.g. Dolphin/Nautilus).
pub(crate) const ASK_FINISH_TIMEOUT: Duration = Duration::from_secs(60);

/// Maximum concurrent ICCCM `INCR` transfers per drag session.
pub(crate) const MAX_CONCURRENT_INCR: usize = 8;

/// X11 predefined `ATOM` type atom ID.
pub(crate) const X11_ATOM_TYPE: u32 = 4;

/// X11 predefined `INTEGER` type atom ID.
pub(crate) const X11_INTEGER_TYPE: u32 = 19;

/// Monotonic identifier for one X11 drag-out session.
pub(crate) type DragId = u64;

/// Discovered XDND-aware target window (plus its validated `XdndProxy`, equal to `window`
/// when no proxy is set) and negotiated protocol version (`1..=5`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TargetInfo {
    pub window: u32,
    pub proxy: u32,
    pub version: u32,
}

/// Coalesced pointer/modifier update held while awaiting `XdndStatus` from the current target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PendingMove {
    pub root_x: i16,
    pub root_y: i16,
    pub timestamp: u32,
    pub action: XdndAction,
}

/// Per-target hover state while `Dragging` over an XDND-aware window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TargetHover {
    pub target: TargetInfo,
    pub waiting_status: bool,
    pub received_status: bool,
    pub accepted: bool,
    pub accepted_action: XdndAction,
    pub last_sent_action: XdndAction,
    pub suppress_rect: Option<[i32; 4]>,
    pub pending_move: Option<PendingMove>,
}

/// In-flight ICCCM `INCR` multi-chunk selection transfer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IncrTransfer {
    pub requestor: u32,
    pub property: u32,
    pub target_atom: u32,
    pub payload: Arc<[u8]>,
    pub offset: usize,
    pub chunk_size: usize,
}

/// Shared immutable drag-session payload and metadata alive across `Dragging`,
/// `WaitingStatusOnDrop`, and `Dropped`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SessionData {
    pub drag_id: DragId,
    pub origin_window: u32,
    pub source_window: u32,
    pub timestamp: u32,
    pub offered_ops: DragOperations,
    pub within_app: bool,
    pub offers: Vec<(u32, Arc<[u8]>)>,
    pub max_direct_bytes: usize,
    pub incr: Vec<IncrTransfer>,
}

impl SessionData {
    fn type_atoms(&self) -> Vec<u32> {
        self.offers.iter().map(|(atom, _)| *atom).collect()
    }
}

/// Active dragging state while pointer and keyboard are grabbed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DraggingSession {
    pub data: SessionData,
    pub hover: Option<TargetHover>,
}

/// Post-release state waiting briefly for the target's first `XdndStatus` before sending
/// `XdndDrop` or cancelling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WaitingDropSession {
    pub data: SessionData,
    pub target: TargetInfo,
    pub drop_timestamp: u32,
}

/// Post-`XdndDrop` state serving `SelectionRequest` / `INCR` chunks until `XdndFinished`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DroppedSession {
    pub data: SessionData,
    pub target: TargetInfo,
    pub status_action: XdndAction,
}

/// Explicit lifecycle state of an X11 XDND v5 drag source.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum State {
    #[default]
    Idle,
    Dragging(DraggingSession),
    WaitingStatusOnDrop(WaitingDropSession),
    Dropped(DroppedSession),
}

impl State {
    #[inline]
    pub(crate) fn is_idle(&self) -> bool {
        matches!(self, Self::Idle)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn active_drag_id(&self) -> Option<DragId> {
        match self {
            Self::Idle => None,
            Self::Dragging(s) => Some(s.data.drag_id),
            Self::WaitingStatusOnDrop(s) => Some(s.data.drag_id),
            Self::Dropped(s) => Some(s.data.drag_id),
        }
    }

    /// The target version currently active for decoding `XdndFinished`, if in `Dropped`.
    #[cfg_attr(not(x11), allow(dead_code))]
    #[inline]
    pub(crate) fn dropped_target_version(&self) -> Option<u32> {
        match self {
            Self::Dropped(s) => Some(s.target.version),
            _ => None,
        }
    }

    /// Replaces the stored byte payload for an already-offered target atom (used after lazily
    /// materializing promised files for `text/uri-list`).
    #[cfg_attr(not(x11), allow(dead_code))]
    pub(crate) fn replace_offer_bytes(&mut self, atom: u32, bytes: Arc<[u8]>) {
        if let Some(data) = session_data_mut(self)
            && let Some((_, slot)) = data.offers.iter_mut().find(|(a, _)| *a == atom)
        {
            *slot = bytes;
        }
    }
}

/// Inputs stepping [`State`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    Start {
        drag_id: DragId,
        origin_window: u32,
        source_window: u32,
        timestamp: u32,
        offered_ops: DragOperations,
        within_app: bool,
        offers: Vec<(u32, Arc<[u8]>)>,
        max_direct_bytes: usize,
    },
    PointerMotion {
        root_x: i16,
        root_y: i16,
        timestamp: u32,
        mods: Mods,
        target: Option<TargetInfo>,
        is_own_window: bool,
    },
    ModifiersChanged {
        root_x: i16,
        root_y: i16,
        timestamp: u32,
        mods: Mods,
    },
    XdndStatus {
        target: u32,
        accepted: bool,
        want_position: bool,
        suppress_rect: Option<[i32; 4]>,
        action: XdndAction,
    },
    ButtonReleased {
        timestamp: u32,
    },
    EscapePressed,
    SelectionRequest {
        requestor: u32,
        selection: u32,
        target_atom: u32,
        property: u32,
        time: u32,
    },
    PropertyDeleted {
        window: u32,
        property: u32,
    },
    SelectionClear,
    XdndFinished {
        target: u32,
        accepted: bool,
        action: XdndAction,
    },
    Timeout,
    OriginWindowClosed {
        window: u32,
    },
    DisplayLost,
    Shutdown,
}

/// Ordered side effects returned by [`step`] for the X11 wire driver to execute.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    SendEnter {
        target: TargetInfo,
        source_window: u32,
        type_atoms: Vec<u32>,
    },
    SendPosition {
        target: TargetInfo,
        source_window: u32,
        root_x: i16,
        root_y: i16,
        timestamp: u32,
        action: XdndAction,
    },
    SendLeave {
        target: TargetInfo,
        source_window: u32,
    },
    SendDrop {
        target: TargetInfo,
        source_window: u32,
        timestamp: u32,
    },
    MoveDragIcon {
        root_x: i16,
        root_y: i16,
    },
    UngrabAndHideIcon,
    ReplySelectionDirect {
        requestor: u32,
        selection: u32,
        target_atom: u32,
        property: u32,
        time: u32,
        format: u8,
        data_type: u32,
        bytes: Vec<u8>,
    },
    StartSelectionIncr {
        requestor: u32,
        selection: u32,
        target_atom: u32,
        property: u32,
        time: u32,
        total_len: u32,
    },
    WriteIncrChunk {
        requestor: u32,
        property: u32,
        target_atom: u32,
        bytes: Vec<u8>,
    },
    RefuseSelection {
        requestor: u32,
        selection: u32,
        target_atom: u32,
        time: u32,
    },
    ScheduleTimeout(Duration),
    Complete {
        drag_id: DragId,
        outcome: DragOutcome,
    },
    Flush,
}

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
fn cancel_to(state: &mut State, drag_id: DragId, outcome: DragOutcome, flush: bool, out: &mut Vec<Effect>) {
    *state = State::Idle;
    out.push(Effect::Complete { drag_id, outcome });
    if flush {
        out.push(Effect::Flush);
    }
}

/// Ends whatever drag `state` holds with `outcome`, releasing the grab and saying goodbye
/// to the hovered target first when the session was still live.
fn cancel_active(state: &mut State, outcome: DragOutcome, flush: bool, out: &mut Vec<Effect>) {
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

/// Sends `XdndPosition` for `hover`, or holds the move as its `pending_move` while a status is
/// outstanding. A move that repeats the last sent action inside the target's suppression
/// rectangle is dropped.
fn try_send_position(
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
    let suppressed = action == hover.last_sent_action
        && hover.suppress_rect.is_some_and(|rect| point_in_rect(i32::from(root_x), i32::from(root_y), rect));
    if suppressed {
        return;
    }
    hover.waiting_status = true;
    hover.last_sent_action = action;
    out.push(Effect::SendPosition {
        target: hover.target,
        source_window,
        root_x,
        root_y,
        timestamp,
        action,
    });
    out.push(Effect::Flush);
}

/// Sends `XdndDrop` for `data` and `target`, schedules the wait for `XdndFinished` that
/// `status_action` implies, and enters [`State::Dropped`].
fn enter_dropped(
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
pub(crate) fn step(state: &mut State, atoms: &XdndAtoms, event: Event) -> Vec<Effect> {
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
                    s.hover = Some(TargetHover {
                        target: t,
                        waiting_status: true,
                        received_status: false,
                        accepted: false,
                        accepted_action: XdndAction::None,
                        last_sent_action: action,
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
                    h.waiting_status = false;
                    h.received_status = true;
                    h.accepted = accepted;
                    h.accepted_action = if accepted { action } else { XdndAction::None };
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
                    if wd.target.window != target {
                        return out;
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
                Some(h) if h.accepted => {
                    enter_dropped(state, s.data, h.target, h.accepted_action, timestamp, &mut out);
                }
                Some(h) if h.waiting_status && !h.received_status => {
                    out.push(Effect::ScheduleTimeout(STATUS_BEFORE_DROP_TIMEOUT));
                    out.push(Effect::Flush);
                    *state = State::WaitingStatusOnDrop(WaitingDropSession {
                        data: s.data,
                        target: h.target,
                        drop_timestamp: timestamp,
                    });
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
            let Some(data) = session_data_mut(state) else {
                out.push(Effect::RefuseSelection { requestor, selection, target_atom, time });
                out.push(Effect::Flush);
                return out;
            };
            if selection != atoms.selection {
                out.push(Effect::RefuseSelection { requestor, selection, target_atom, time });
                out.push(Effect::Flush);
                return out;
            }
            // ICCCM 2.2: obsolete requestors may pass property == None; use target atom instead.
            let dest_prop = if property == 0 { target_atom } else { property };
            if target_atom == atoms.targets {
                let mut list = Vec::with_capacity(data.offers.len() + 2);
                list.push(atoms.targets);
                list.push(atoms.timestamp);
                for (atom, _) in &data.offers {
                    if !list.contains(atom) {
                        list.push(*atom);
                    }
                }
                let mut bytes = Vec::with_capacity(list.len() * 4);
                for atom in list {
                    bytes.extend_from_slice(&atom.to_ne_bytes());
                }
                out.push(Effect::ReplySelectionDirect {
                    requestor,
                    selection,
                    target_atom,
                    property: dest_prop,
                    time,
                    format: 32,
                    data_type: X11_ATOM_TYPE,
                    bytes,
                });
                out.push(Effect::Flush);
                return out;
            }
            if target_atom == atoms.timestamp {
                out.push(Effect::ReplySelectionDirect {
                    requestor,
                    selection,
                    target_atom,
                    property: dest_prop,
                    time,
                    format: 32,
                    data_type: X11_INTEGER_TYPE,
                    bytes: data.timestamp.to_ne_bytes().to_vec(),
                });
                out.push(Effect::Flush);
                return out;
            }
            let Some((_, payload)) = data.offers.iter().find(|(a, _)| *a == target_atom) else {
                out.push(Effect::RefuseSelection { requestor, selection, target_atom, time });
                out.push(Effect::Flush);
                return out;
            };
            if payload.len() <= data.max_direct_bytes {
                out.push(Effect::ReplySelectionDirect {
                    requestor,
                    selection,
                    target_atom,
                    property: dest_prop,
                    time,
                    format: 8,
                    data_type: target_atom,
                    bytes: payload.to_vec(),
                });
            } else if data.incr.len() < MAX_CONCURRENT_INCR {
                let total_len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
                let chunk_size = data.max_direct_bytes;
                data.incr.retain(|t| !(t.requestor == requestor && t.property == dest_prop));
                data.incr.push(IncrTransfer {
                    requestor,
                    property: dest_prop,
                    target_atom,
                    payload: payload.clone(),
                    offset: 0,
                    chunk_size,
                });
                out.push(Effect::StartSelectionIncr {
                    requestor,
                    selection,
                    target_atom,
                    property: dest_prop,
                    time,
                    total_len,
                });
            } else {
                out.push(Effect::RefuseSelection { requestor, selection, target_atom, time });
            }
            out.push(Effect::Flush);
        }
        Event::PropertyDeleted { window, property } => {
            let Some(data) = session_data_mut(state) else { return out };
            let Some(pos) = data.incr.iter().position(|t| t.requestor == window && t.property == property) else {
                return out;
            };
            let done = {
                let xfer = &mut data.incr[pos];
                if xfer.offset < xfer.payload.len() {
                    let end = (xfer.offset + xfer.chunk_size).min(xfer.payload.len());
                    let chunk = xfer.payload[xfer.offset..end].to_vec();
                    xfer.offset = end;
                    out.push(Effect::WriteIncrChunk {
                        requestor: xfer.requestor,
                        property: xfer.property,
                        target_atom: xfer.target_atom,
                        bytes: chunk,
                    });
                    false
                } else {
                    out.push(Effect::WriteIncrChunk {
                        requestor: xfer.requestor,
                        property: xfer.property,
                        target_atom: xfer.target_atom,
                        bytes: Vec::new(),
                    });
                    true
                }
            };
            if done {
                data.incr.remove(pos);
            }
            out.push(Effect::Flush);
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
        Event::Timeout => {
            if matches!(state, State::WaitingStatusOnDrop(_) | State::Dropped(_)) {
                cancel_active(state, DragOutcome::Cancelled, true, &mut out);
            }
        }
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

#[cfg(test)]
mod helper_tests {
    use super::*;

    fn target(window: u32) -> TargetInfo {
        TargetInfo { window, proxy: window, version: 5 }
    }

    fn session_data(offered_ops: DragOperations) -> SessionData {
        SessionData {
            drag_id: 11,
            origin_window: 1,
            source_window: 2,
            timestamp: 3,
            offered_ops,
            within_app: false,
            offers: Vec::new(),
            max_direct_bytes: 1024,
            incr: Vec::new(),
        }
    }

    fn hover() -> TargetHover {
        TargetHover {
            target: target(7),
            waiting_status: false,
            received_status: true,
            accepted: false,
            accepted_action: XdndAction::None,
            last_sent_action: XdndAction::Move,
            suppress_rect: None,
            pending_move: None,
        }
    }

    #[test]
    fn try_send_position_coalesces_while_a_status_is_outstanding() {
        let mut hover = hover();
        hover.waiting_status = true;
        let mut out = Vec::new();
        try_send_position(&mut hover, 2, 10, 20, 30, XdndAction::Copy, &mut out);
        assert!(out.is_empty(), "no position may be sent while a status is outstanding");
        assert_eq!(
            hover.pending_move,
            Some(PendingMove { root_x: 10, root_y: 20, timestamp: 30, action: XdndAction::Copy })
        );
        assert_eq!(hover.last_sent_action, XdndAction::Move, "the coalesced move is not sent yet");
    }

    #[test]
    fn try_send_position_drops_only_a_repeat_inside_the_suppression_rect() {
        let mut hover = hover();
        hover.suppress_rect = Some([0, 0, 100, 100]);
        let mut out = Vec::new();
        try_send_position(&mut hover, 2, 50, 50, 30, XdndAction::Move, &mut out);
        assert!(out.is_empty(), "a repeated action inside the rect is suppressed");
        assert!(!hover.waiting_status);

        try_send_position(&mut hover, 2, 500, 500, 31, XdndAction::Move, &mut out);
        assert_eq!(
            out,
            vec![
                Effect::SendPosition {
                    target: target(7),
                    source_window: 2,
                    root_x: 500,
                    root_y: 500,
                    timestamp: 31,
                    action: XdndAction::Move,
                },
                Effect::Flush,
            ]
        );
        assert!(hover.waiting_status);

        out.clear();
        hover.waiting_status = false;
        try_send_position(&mut hover, 2, 50, 50, 32, XdndAction::Copy, &mut out);
        assert_eq!(out.len(), 2, "a changed action is sent even inside the rect");
        assert_eq!(hover.last_sent_action, XdndAction::Copy);
    }

    #[test]
    fn enter_dropped_sends_the_drop_and_asks_for_the_finish_window() {
        let mut state = State::Idle;
        let mut out = Vec::new();
        enter_dropped(&mut state, session_data(DragOperations::ALL), target(7), XdndAction::Copy, 99, &mut out);
        assert_eq!(
            out,
            vec![
                Effect::SendDrop { target: target(7), source_window: 2, timestamp: 99 },
                Effect::ScheduleTimeout(DROP_FINISH_TIMEOUT),
                Effect::Flush,
            ]
        );
        assert!(matches!(state, State::Dropped(_)));

        let mut state = State::Idle;
        let mut out = Vec::new();
        enter_dropped(
            &mut state,
            session_data(DragOperations::ALL.with(DragOperation::Ask)),
            target(7),
            XdndAction::Copy,
            100,
            &mut out,
        );
        assert!(
            out.contains(&Effect::ScheduleTimeout(ASK_FINISH_TIMEOUT)),
            "an offered Ask action opens the longer finish window"
        );
    }

    #[test]
    fn cancel_to_completes_once_and_flushes_only_when_live() {
        let mut state = State::Dragging(DraggingSession {
            data: session_data(DragOperations::COPY),
            hover: None,
        });
        let mut out = Vec::new();
        cancel_to(&mut state, 11, DragOutcome::Cancelled, false, &mut out);
        assert_eq!(out, vec![Effect::Complete { drag_id: 11, outcome: DragOutcome::Cancelled }]);
        assert!(state.is_idle());

        let mut out = Vec::new();
        cancel_to(&mut state, 11, DragOutcome::Copied, true, &mut out);
        assert_eq!(
            out,
            vec![
                Effect::Complete { drag_id: 11, outcome: DragOutcome::Copied },
                Effect::Flush,
            ]
        );
    }

    #[test]
    fn cancel_active_releases_the_grab_and_the_hovered_target_first() {
        let mut state = State::Dragging(DraggingSession {
            data: session_data(DragOperations::COPY),
            hover: Some(hover()),
        });
        let mut out = Vec::new();
        cancel_active(&mut state, DragOutcome::Escaped, true, &mut out);
        assert_eq!(
            out,
            vec![
                Effect::UngrabAndHideIcon,
                Effect::SendLeave { target: target(7), source_window: 2 },
                Effect::Complete { drag_id: 11, outcome: DragOutcome::Escaped },
                Effect::Flush,
            ]
        );
        assert!(state.is_idle());
    }
}
