//! Data model of the X11 XDND v5 drag-out machine: timeouts, session states, [`Event`] inputs,
//! and [`Effect`] outputs.

use std::sync::Arc;
use std::time::Duration;

use super::super::protocol::XdndAction;
use super::session_data_mut;
use crate::Mods;
use rune_transfer::drag_out::{DragOperations, DragOutcome};

/// How long to wait for `XdndStatus` after sending `XdndPosition` while dragging before clearing
/// `waiting_status` and flushing any queued move.
#[doc(hidden)] pub const STATUS_TIMEOUT: Duration = Duration::from_millis(500);

/// How long to wait for a pending `XdndStatus` after mouse release before cancelling.
#[doc(hidden)] pub const STATUS_BEFORE_DROP_TIMEOUT: Duration = STATUS_TIMEOUT;

/// How long to wait in `Dropped` for `XdndFinished` on a concrete action (`Copy`/`Move`/`Link`).
#[doc(hidden)] pub const DROP_FINISH_TIMEOUT: Duration = Duration::from_secs(10);

/// Longer finish window when `XdndActionAsk` may open a target popup menu (e.g. Dolphin/Nautilus).
#[doc(hidden)] pub const ASK_FINISH_TIMEOUT: Duration = Duration::from_secs(60);

/// Maximum concurrent ICCCM `INCR` transfers per drag session.
#[doc(hidden)] pub const MAX_CONCURRENT_INCR: usize = 8;

/// X11 predefined `ATOM` type atom ID.
#[doc(hidden)] pub const X11_ATOM_TYPE: u32 = 4;

/// X11 predefined `INTEGER` type atom ID.
#[doc(hidden)] pub const X11_INTEGER_TYPE: u32 = 19;

/// Monotonic identifier for one X11 drag-out session.
#[doc(hidden)] pub type DragId = u64;

/// Discovered XDND-aware target window (plus its validated `XdndProxy`, equal to `window`
/// when no proxy is set) and negotiated protocol version (`1..=5`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct TargetInfo {
    pub window: u32,
    pub proxy: u32,
    pub version: u32,
}

/// Coalesced pointer/modifier update held while awaiting `XdndStatus` from the current target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct PendingMove {
    pub root_x: i16,
    pub root_y: i16,
    pub timestamp: u32,
    pub action: XdndAction,
}

/// Per-target hover state while `Dragging` over an XDND-aware window.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct TargetHover {
    pub target: TargetInfo,
    pub waiting_status: bool,
    /// Unacknowledged `XdndPosition` messages sent to `target` (including timed-out ones).
    pub in_flight_statuses: u32,
    pub accepted: bool,
    pub accepted_action: XdndAction,
    pub last_sent_action: XdndAction,
    pub last_sent_pos: (i16, i16),
    pub suppress_rect: Option<[i32; 4]>,
    pub pending_move: Option<PendingMove>,
}

/// In-flight ICCCM `INCR` multi-chunk selection transfer.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct IncrTransfer {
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
#[doc(hidden)] pub struct SessionData {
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
    #[doc(hidden)] pub fn type_atoms(&self) -> Vec<u32> {
        self.offers.iter().map(|(atom, _)| *atom).collect()
    }
}

/// Active dragging state while pointer and keyboard are grabbed.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct DraggingSession {
    pub data: SessionData,
    pub hover: Option<TargetHover>,
}

/// Post-release state waiting briefly for an in-flight `XdndStatus` (and, if needed, one final
/// queued release position) before sending `XdndDrop` or cancelling.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct WaitingDropSession {
    pub data: SessionData,
    pub target: TargetInfo,
    pub drop_timestamp: u32,
    pub last_sent_action: XdndAction,
    pub in_flight_statuses: u32,
    pub pending_move: Option<PendingMove>,
}

/// Post-`XdndDrop` state serving `SelectionRequest` / `INCR` chunks until `XdndFinished`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct DroppedSession {
    pub data: SessionData,
    pub target: TargetInfo,
    pub status_action: XdndAction,
}

/// Explicit lifecycle state of an X11 XDND v5 drag source.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum State {
    #[default]
    Idle,
    Dragging(DraggingSession),
    WaitingStatusOnDrop(WaitingDropSession),
    Dropped(DroppedSession),
}

impl State {
    #[inline]
    #[doc(hidden)] pub fn is_idle(&self) -> bool {
        matches!(self, Self::Idle)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)] pub fn active_drag_id(&self) -> Option<DragId> {
        match self {
            Self::Idle => None,
            Self::Dragging(s) => Some(s.data.drag_id),
            Self::WaitingStatusOnDrop(s) => Some(s.data.drag_id),
            Self::Dropped(s) => Some(s.data.drag_id),
        }
    }

    /// The target version currently active for decoding `XdndFinished`, if in `Dropped`.
    #[cfg_attr(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn dropped_target_version(&self) -> Option<u32> {
        match self {
            Self::Dropped(s) => Some(s.target.version),
            _ => None,
        }
    }

    /// Replaces the stored byte payload for an already-offered target atom (used after lazily
    /// materializing promised files for `text/uri-list`).
    #[cfg_attr(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")), allow(dead_code))]
    #[doc(hidden)] pub fn replace_offer_bytes(&mut self, atom: u32, bytes: Arc<[u8]>) {
        if let Some(data) = session_data_mut(self)
            && let Some((_, slot)) = data.offers.iter_mut().find(|(a, _)| *a == atom)
        {
            *slot = bytes;
        }
    }
}

/// Inputs stepping [`State`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Event {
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

/// Ordered side effects returned by [`step`](super::step) for the X11 wire driver to execute.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Effect {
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
    ActionChanged {
        drag_id: DragId,
        action: Option<rune_transfer::drag_out::DragOperation>,
    },
    Complete {
        drag_id: DragId,
        outcome: DragOutcome,
    },
    Flush,
}
