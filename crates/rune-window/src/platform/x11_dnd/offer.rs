//! Cross-platform types, bounded `INCR` reassembler, and per-window state for X11 XDND external
//! MIME-offer inspection and post-drop multi-read transfers.

#![forbid(unsafe_code)]

use std::time::Duration;

use rune_core::time::Instant;

use super::X11DndAction;

/// Per-chunk idle timeout for an X11 XDND `XdndSelection` MIME-offer read (resets on every
/// non-empty `INCR` chunk).
pub const X11_DND_READ_IDLE_TIMEOUT: Duration = Duration::from_secs(5);

/// Per-chunk idle timeout for an opt-in hover `text/uri-list` preview read on X11 XDND.
pub(crate) const X11_DND_PREVIEW_IDLE_TIMEOUT: Duration = Duration::from_millis(500);

/// Hard upper bound for an opt-in hover `text/uri-list` preview read on X11 XDND (1 MiB).
pub(crate) const X11_DND_MAX_PREVIEW_BYTES: usize = 1024 * 1024;

/// The only MIME type permitted for hover preview reads on X11 XDND.
pub(crate) const X11_DND_URI_LIST_MIME: &str = "text/uri-list";

/// Maximum number of MIME atom names retained from a single `XdndEnter` / `XdndTypeList`.
pub(crate) const X11_DND_MAX_OFFER_MIMES: usize = 128;

/// Maximum byte length of a single advertised MIME atom name.
pub(crate) const X11_DND_MAX_MIME_LEN: usize = 256;

/// Why a bounded X11 XDND MIME-offer read did not return bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum X11DndReadError {
    /// Requested MIME is not offered, no offer is open, or the source returned `property = None`.
    Unavailable,
    /// Payload exceeded the requested `max_bytes` cap.
    TooLarge,
    /// No `SelectionNotify` or `INCR` chunk arrived within the idle timeout.
    TimedOut,
    /// Read was cancelled, superseded by a newer read/drag, or the offer was finished/closed.
    Cancelled,
    /// Underlying X11 request or property read failed.
    Failed,
}

/// External MIME-offer event queued on an X11 window for the host to drain via
/// `WindowExtX11::take_x11_dnd_offer_events`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum X11DndOfferEvent {
    /// A MIME-offer drag entered the window at root-window coordinates `root_pos`.
    Enter {
        mimes: Vec<String>,
        root_pos: (i32, i32),
        action: Option<X11DndAction>,
    },
    /// The active MIME-offer drag moved or changed its requested XDND action.
    Move {
        root_pos: (i32, i32),
        action: Option<X11DndAction>,
    },
    /// The user dropped the MIME-offer drag; the offer stays open until
    /// `WindowExtX11::finish_x11_dnd_offer` is called.
    Drop {
        mimes: Vec<String>,
        root_pos: (i32, i32),
        action: Option<X11DndAction>,
    },
    /// The hovering MIME-offer drag left the window or was rejected before drop.
    Leave,
    /// Result of an earlier `WindowExtX11::request_x11_dnd_offer_read` call.
    ReadResult {
        read_id: u64,
        result: Result<Vec<u8>, X11DndReadError>,
    },
}

/// Outcome of feeding one `PropertyNotify` chunk into [`X11IncrReceiver`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum X11IncrStep {
    NeedMore,
    Complete,
    TooLarge,
}

/// Bounded ICCCM `INCR` chunk accumulator for X11 XDND payload reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct X11IncrReceiver {
    max_bytes: usize,
    buf: Vec<u8>,
}

impl X11IncrReceiver {
    pub(crate) fn new(max_bytes: usize) -> Self {
        Self { max_bytes, buf: Vec::new() }
    }

    pub(crate) fn push_chunk(&mut self, chunk: &[u8]) -> X11IncrStep {
        if chunk.is_empty() {
            return X11IncrStep::Complete;
        }
        let remaining = self.max_bytes.saturating_sub(self.buf.len());
        if chunk.len() > remaining {
            self.buf.clear();
            self.buf.shrink_to_fit();
            return X11IncrStep::TooLarge;
        }
        self.buf.extend_from_slice(chunk);
        X11IncrStep::NeedMore
    }

    pub(crate) fn into_bytes(self) -> Vec<u8> {
        self.buf
    }
}

/// Computes the X11 `GetProperty` `long_length` (in 32-bit units) needed to detect byte
/// `max_bytes + 1` without reading an unbounded property.
#[inline]
pub(crate) fn x11_dnd_long_length(max_bytes: usize) -> u32 {
    u32::try_from(max_bytes.div_ceil(4)).unwrap_or(u32::MAX).saturating_add(1)
}

/// Returns `true` when an incoming `SelectionNotify` matches an active offer read awaiting its
/// initial reply (`property` must be `0` / `None` or the requested `prop`).
#[inline]
pub(crate) fn matches_x11_offer_notify(
    active_target: u32,
    active_prop: u32,
    active_time: u32,
    ev_target: u32,
    ev_prop: u32,
    ev_time: u32,
) -> bool {
    ev_target == active_target
        && (ev_prop == 0 || ev_prop == active_prop)
        && (active_time == 0 || ev_time == active_time)
}

/// An accepted, dropped X11 XDND offer kept open until `finish_x11_dnd_offer` (or replacement /
/// window close) so the app can read one or more MIME formats before `XdndFinished` is sent.
#[derive(Clone, Debug)]
pub(crate) struct OpenX11Offer {
    pub(crate) source: u32,
    pub(crate) time: u32,
    pub(crate) mimes: Vec<(String, u32)>,
}

#[derive(Clone, Debug)]
pub(crate) enum ActiveX11ReadPhase {
    WaitingNotify,
    Incr(X11IncrReceiver),
}

#[derive(Clone, Debug)]
pub(crate) struct ActiveX11Read {
    pub(crate) read_id: u64,
    pub(crate) target: u32,
    pub(crate) prop: u32,
    pub(crate) time: u32,
    pub(crate) max_bytes: usize,
    pub(crate) is_preview: bool,
    pub(crate) idle_timeout: Duration,
    pub(crate) phase: ActiveX11ReadPhase,
    pub(crate) deadline: Instant,
}

/// Per-window XDND MIME-offer interest, event queue, and open/hover-offer transfer state.
#[derive(Debug)]
pub(crate) struct X11DndOfferChannel {
    pub(crate) wants_files: bool,
    pub(crate) wants_mimes: bool,
    pub(crate) events: Vec<X11DndOfferEvent>,
    pub(crate) hover: Option<OpenX11Offer>,
    pub(crate) open: Option<OpenX11Offer>,
    pub(crate) active_read: Option<ActiveX11Read>,
    pub(crate) prop_seq: usize,
}

impl Default for X11DndOfferChannel {
    fn default() -> Self {
        Self {
            wants_files: true,
            wants_mimes: false,
            events: Vec::new(),
            hover: None,
            open: None,
            active_read: None,
            prop_seq: 0,
        }
    }
}

impl X11DndOfferChannel {
    /// Pushes an event, coalescing consecutive `Move` events to keep only the latest position.
    pub(crate) fn push_event(&mut self, ev: X11DndOfferEvent) {
        if let (
            X11DndOfferEvent::Move { .. },
            Some(prev @ X11DndOfferEvent::Move { .. }),
        ) = (&ev, self.events.last_mut())
        {
            *prev = ev;
            return;
        }
        self.events.push(ev);
    }

    /// Cancels any active read, queuing `ReadResult(Err(Cancelled))`, and returns the property
    /// atom the caller should delete on the X server.
    pub(crate) fn cancel_active_read(&mut self) -> Option<u32> {
        let active = self.active_read.take()?;
        self.events.push(X11DndOfferEvent::ReadResult {
            read_id: active.read_id,
            result: Err(X11DndReadError::Cancelled),
        });
        Some(active.prop)
    }

    /// Records the active hovering MIME offer for opt-in `text/uri-list` previews, cancelling any
    /// prior hover preview read and returning its property atom to delete.
    pub(crate) fn set_hover(
        &mut self,
        source: u32,
        time: u32,
        mimes: Vec<(String, u32)>,
    ) -> Option<u32> {
        let prop = self.clear_hover();
        self.hover = Some(OpenX11Offer { source, time, mimes });
        prop
    }

    /// Refreshes the `XdndPosition` timestamp stored for the active hovering MIME offer.
    pub(crate) fn update_hover_time(&mut self, source: u32, time: u32) {
        if time != 0
            && let Some(hover) = self.hover.as_mut()
            && hover.source == source
        {
            hover.time = time;
        }
    }

    /// Clears the hovering MIME offer and cancels any in-flight hover preview read without touching
    /// a dropped `open` offer. Returns the property atom to delete, if any.
    pub(crate) fn clear_hover(&mut self) -> Option<u32> {
        self.hover = None;
        if self.active_read.as_ref().is_some_and(|r| r.is_preview) {
            self.cancel_active_read()
        } else {
            None
        }
    }

    /// Resolves `(target_atom, timestamp, is_preview)` for a requested MIME read.
    /// Post-drop `open` offers allow any advertised MIME; hovering offers allow only
    /// `text/uri-list`.
    pub(crate) fn resolve_read_target(&self, mime: &str) -> Option<(u32, u32, bool)> {
        if let Some(open) = self.open.as_ref() {
            return open
                .mimes
                .iter()
                .find(|(name, _)| name == mime)
                .map(|&(_, atom)| (atom, open.time, false));
        }
        if mime == X11_DND_URI_LIST_MIME
            && let Some(hover) = self.hover.as_ref()
        {
            return hover
                .mimes
                .iter()
                .find(|(name, _)| name == X11_DND_URI_LIST_MIME)
                .map(|&(_, atom)| (atom, hover.time, true));
        }
        None
    }

    /// Closes any open offer (cancelling its active post-drop read) and returns
    /// `(source_window, prop_to_delete)`. Leaves any newer hovering offer's preview untouched.
    pub(crate) fn take_open(&mut self) -> (Option<u32>, Option<u32>) {
        let prop = if self.active_read.as_ref().is_some_and(|r| !r.is_preview) {
            self.cancel_active_read()
        } else {
            None
        };
        let source = self.open.take().map(|o| o.source);
        (source, prop)
    }

    /// Advances the idle timeout check against `now`. Returns the property atom to delete when an
    /// active read timed out.
    pub(crate) fn poll_timeout(&mut self, now: Instant) -> Option<u32> {
        let expired = self.active_read.as_ref().is_some_and(|r| now >= r.deadline);
        if !expired {
            return None;
        }
        let active = self.active_read.take()?;
        self.events.push(X11DndOfferEvent::ReadResult {
            read_id: active.read_id,
            result: Err(X11DndReadError::TimedOut),
        });
        Some(active.prop)
    }
}
