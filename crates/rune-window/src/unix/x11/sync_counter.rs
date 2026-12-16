//! EWMH §6.2 `_NET_WM_SYNC_REQUEST_COUNTER` state machine (`XSync >= 3.0`).

use x11rb::connection::Connection;
use x11rb::protocol::sync::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self, PropMode};
use x11rb::wrapper::ConnectionExt as _;
use x11rb::xcb_ffi::XCBConnection;

use super::atoms::Atoms;

/// Explicit per-window `_NET_WM_SYNC_REQUEST` lifecycle.
#[derive(Copy, Clone, Debug, Default)]
pub(crate) enum SyncRequestState {
    #[default]
    Idle,
    /// `_NET_WM_SYNC_REQUEST` arrived; waiting for its paired `ConfigureNotify`.
    PendingConfigure { value: sync::Int64, waited_turn: bool },
    /// `ConfigureNotify` arrived; waiting for immediate post-present ack or end-of-turn safety net.
    ReadyToAck(sync::Int64),
}

impl PartialEq for SyncRequestState {
    fn eq(&self, other: &Self) -> bool {
        match (*self, *other) {
            (Self::Idle, Self::Idle) => true,
            (
                Self::PendingConfigure { value: a, waited_turn: wa },
                Self::PendingConfigure { value: b, waited_turn: wb },
            ) => a.hi == b.hi && a.lo == b.lo && wa == wb,
            (Self::ReadyToAck(a), Self::ReadyToAck(b)) => a.hi == b.hi && a.lo == b.lo,
            _ => false,
        }
    }
}

impl Eq for SyncRequestState {}

impl SyncRequestState {
    /// Records an incoming `_NET_WM_SYNC_REQUEST` value (ignoring illegal zero).
    pub(crate) fn note_request(&mut self, value: sync::Int64) {
        if value.hi == 0 && value.lo == 0 {
            return;
        }
        *self = Self::PendingConfigure { value, waited_turn: false };
    }

    /// Pairs a pending sync request with its following `ConfigureNotify`.
    pub(crate) fn note_configure(&mut self) {
        if let Self::PendingConfigure { value, .. } = *self {
            *self = Self::ReadyToAck(value);
        }
    }

    /// Consumes a configured sync value right after presenting a resized frame.
    pub(crate) fn take_post_present_ack(&mut self) -> Option<sync::Int64> {
        match *self {
            Self::ReadyToAck(value) => {
                *self = Self::Idle;
                Some(value)
            }
            Self::Idle | Self::PendingConfigure { .. } => None,
        }
    }

    /// Returns `true` while waiting for a paired `ConfigureNotify` before auto-ack.
    #[inline]
    pub(crate) fn has_pending_configure(&self) -> bool {
        matches!(self, Self::PendingConfigure { .. })
    }

    /// End-of-turn safety net: acknowledges any `ReadyToAck` immediately and ages
    /// `PendingConfigure` by 1 turn so non-compliant WMs never stall.
    pub(crate) fn finish_turn(&mut self) -> Option<sync::Int64> {
        match *self {
            Self::ReadyToAck(value) => {
                *self = Self::Idle;
                Some(value)
            }
            Self::PendingConfigure { value, waited_turn: true } => {
                *self = Self::Idle;
                Some(value)
            }
            Self::PendingConfigure { value, waited_turn: false } => {
                *self = Self::PendingConfigure { value, waited_turn: true };
                None
            }
            Self::Idle => None,
        }
    }
}

/// Live X11 XSync counter attached to a window.
#[derive(Debug)]
pub(crate) struct SyncCounter {
    pub(crate) counter: sync::Counter,
    pub(crate) state: SyncRequestState,
}

impl SyncCounter {
    /// Creates an XSync counter and sets `_NET_WM_SYNC_REQUEST_COUNTER` on `xwindow`.
    pub(crate) fn create(xcb: &XCBConnection, atoms: &Atoms, xwindow: xproto::Window) -> Option<Self> {
        let counter = xcb.generate_id().ok()?;
        let cookie = xcb.sync_create_counter(counter, sync::Int64 { hi: 0, lo: 0 }).ok()?;
        cookie.ignore_error();
        match xcb.change_property32(
            PropMode::REPLACE,
            xwindow,
            atoms._NET_WM_SYNC_REQUEST_COUNTER,
            xproto::AtomEnum::CARDINAL,
            &[counter],
        ) {
            Ok(prop) => {
                prop.ignore_error();
                Some(Self { counter, state: SyncRequestState::Idle })
            }
            Err(err) => {
                crate::diag_log!(warn, "failed to set _NET_WM_SYNC_REQUEST_COUNTER: {err}");
                if let Ok(c) = xcb.sync_destroy_counter(counter) {
                    c.ignore_error();
                }
                None
            }
        }
    }

    pub(crate) fn send_ack(xcb: &XCBConnection, counter: sync::Counter, value: sync::Int64) {
        if let Ok(cookie) = xcb.sync_set_counter(counter, value) {
            cookie.ignore_error();
            xcb.flush().ok();
        }
    }

    pub(crate) fn destroy(&self, xcb: &XCBConnection) {
        if let Ok(cookie) = xcb.sync_destroy_counter(self.counter) {
            cookie.ignore_error();
        }
    }
}