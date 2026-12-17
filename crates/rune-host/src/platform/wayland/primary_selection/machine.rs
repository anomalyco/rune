//! Pure state machine, RFC 2045 MIME priority matching, and text decoding for Wayland
//! `zwp_primary_selection_unstable_v1`.
//!
//! Kept cross-platform so every compositor event ordering (Mutter `selection(None)` ->
//! `selection(Some(new))`, Hyprland pointer-enter offer delivery, self-paste fast path,
//! out-of-order stale `Cancelled`, missing serial, MIME priority, Latin-1 `STRING` decode,
//! `MAX_PENDING_OFFERS` eviction, writer cap, latest-wins read cancellation, and
//! `needs_wake_on_read` idle invariants) is unit-tested on every host.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use rune_core::fx::FxHashMap;

use rune_transfer::clipboard::mime;
use crate::machine::{Attempt, Seq};
use crate::platform::wayland::pipe::ReadOutcome;

/// MIME types advertised on our `zwp_primary_selection_source_v1`, best first.
#[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
#[doc(hidden)] pub const OFFERED_MIMES: [&str; 3] = [mime::MIME_TEXT_UTF8, mime::MIME_TEXT_PLAIN, "UTF8_STRING"];

/// Hard upper bound on a single primary-selection read or write transfer (4 MiB, matching
/// `clipboard/html.rs::MAX_RICH_BYTES`).
#[doc(hidden)] pub const MAX_PRIMARY_BYTES: usize = 4 * 1024 * 1024;

/// Pipe-read timeout before giving up on a silent primary-selection owner (2 s, matching
/// `drop/machine.rs::DROP_READ_TIMEOUT`).
#[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
#[doc(hidden)] pub const PRIMARY_READ_TIMEOUT: Duration = Duration::from_millis(2_000);

/// Cap on unclaimed `zwp_primary_selection_offer_v1` proxies retained between `data_offer` and
/// `selection` per seat (matching `drop/machine.rs::MAX_PENDING_OFFERS`).
#[doc(hidden)] pub const MAX_PENDING_OFFERS: usize = 16;

/// Cap on concurrent off-thread `zwp_primary_selection_source_v1.send` pipe writers.
#[doc(hidden)] pub const MAX_CONCURRENT_WRITERS: usize = 8;

/// Cap on retired (replaced) sources kept awaiting compositor `cancelled` before evicting oldest.
const MAX_RETIRED_SOURCES: usize = 8;

/// Cap on non-text MIME entries remembered per offer to bound memory from hostile peers.
#[doc(hidden)] pub const MAX_OFFER_MIMES: usize = 64;

/// Wayland `wl_seat` registry global name.
#[doc(hidden)] pub type SeatId = u32;

/// Wayland wire protocol ID of a `zwp_primary_selection_offer_v1`.
#[doc(hidden)] pub type OfferId = u32;

/// Client-side monotonic ID identifying each `zwp_primary_selection_source_v1` we create.
#[doc(hidden)] pub type SourceId = u64;

/// Client-side monotonic ID stashing an incoming `send` `OwnedFd` across pure `step`.
#[doc(hidden)] pub type WriteFdId = u64;

/// Availability of `zwp_primary_selection_device_manager_v1` on the current Wayland display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Availability {
    /// Manager is bound and active.
    Available,
    /// Compositor does not advertise `zwp_primary_selection_device_manager_v1`; fall back to arboard.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    Unavailable,
    /// Display connection failed or controller is shutting down.
    Dead,
}

/// Character encoding used to decode bytes read from a `zwp_primary_selection_offer_v1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum TextEncoding {
    Utf8,
    Latin1,
}

/// Returns `Some((priority, encoding))` for a recognized primary-selection text MIME type,
/// matching Chromium's RFC 2045 case-insensitive ASCII preference order:
/// `text/plain;charset=utf-8` (0) > `UTF8_STRING` (1) > `text/plain` (2) > `TEXT` (3) > `STRING` (4).
///
/// The charset parameter and the plain-text aliases come from `clipboard::mime`, shared with the
/// clipboard and drag backends.
#[doc(hidden)] pub fn mime_priority(value: &str) -> Option<(u8, TextEncoding)> {
    let trimmed = value.trim_ascii();
    if trimmed.eq_ignore_ascii_case("UTF8_STRING") {
        return Some((1, TextEncoding::Utf8));
    }
    if trimmed.eq_ignore_ascii_case("TEXT") {
        return Some((3, TextEncoding::Utf8));
    }
    if trimmed.eq_ignore_ascii_case("STRING") {
        return Some((4, TextEncoding::Latin1));
    }
    if !mime::is_plain_text(trimmed) {
        return None;
    }
    if trimmed.split_once(';').is_none() {
        return Some((2, TextEncoding::Utf8));
    }
    mime::charset(trimmed)
        .filter(|charset| charset.eq_ignore_ascii_case("utf-8"))
        .map(|_| (0, TextEncoding::Utf8))
}

/// Picks the highest-priority text MIME from `mimes`, returning the **exact advertised MIME
/// string** (to pass unchanged to `offer.receive`) and its text encoding.
#[doc(hidden)] pub fn select_best_mime(mimes: &[String]) -> Option<(&str, TextEncoding)> {
    let mut best: Option<(u8, &str, TextEncoding)> = None;
    for mime in mimes {
        if let Some((prio, enc)) = mime_priority(mime)
            && best.is_none_or(|(b, _, _)| prio < b)
        {
            best = Some((prio, mime.as_str(), enc));
            if prio == 0 {
                break;
            }
        }
    }
    best.map(|(_, m, enc)| (m, enc))
}

/// Returns `true` if `mime` matches one of our [`OFFERED_MIMES`] (case-insensitive ASCII).
#[doc(hidden)] pub fn is_offered_mime(mime: &str) -> bool {
    matches!(mime_priority(mime), Some((0..=2, TextEncoding::Utf8)))
}

/// Decodes raw bytes read from a primary-selection offer pipe according to `encoding`,
/// returning `None` if the resulting string is empty.
#[doc(hidden)] pub fn decode_text(bytes: Vec<u8>, encoding: TextEncoding) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    let text = match encoding {
        TextEncoding::Utf8 => String::from_utf8(bytes)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()),
        TextEncoding::Latin1 => {
            if bytes.is_ascii() {
                match String::from_utf8(bytes) {
                    Ok(s) => s,
                    Err(e) => e.into_bytes().into_iter().map(char::from).collect(),
                }
            } else {
                let extra = bytes.iter().filter(|&&b| !b.is_ascii()).count();
                let mut s = String::with_capacity(bytes.len() + extra);
                for b in bytes {
                    s.push(char::from(b));
                }
                s
            }
        }
    };
    (!text.is_empty()).then_some(text)
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct OfferEntry {
    #[doc(hidden)] pub id: OfferId,
    #[doc(hidden)] pub mimes: Vec<String>,
}

impl OfferEntry {
    fn push_mime(&mut self, mime: String) {
        if self.mimes.iter().any(|m| m == &mime) {
            return;
        }
        // Room left: take it as it came.
        if self.mimes.len() < MAX_OFFER_MIMES {
            self.mimes.push(mime);
            return;
        }
        // Full: a peer that keeps advertising text types can't grow the list past the cap. A
        // recognized text MIME takes the place of a non-text entry, or of the worst-priority text
        // entry when it ranks strictly better, so the best MIME an offer started with is never
        // dropped for a worse one.
        let Some((priority, _)) = mime_priority(&mime) else {
            return;
        };
        if let Some(index) = self.mimes.iter().position(|m| mime_priority(m).is_none()) {
            self.mimes[index] = mime;
            return;
        }
        if let Some((index, worst)) = self
            .mimes
            .iter()
            .enumerate()
            .filter_map(|(index, m)| mime_priority(m).map(|(priority, _)| (index, priority)))
            .max_by_key(|&(_, priority)| priority)
            && priority < worst
        {
            self.mimes[index] = mime;
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct SeatState {
    pending_offers: VecDeque<OfferEntry>,
    #[doc(hidden)] pub selection: Option<OfferEntry>,
    selection_order: u64,
}

/// What our owned source holds.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Content {
    /// Its text, handed over when it was claimed or since provided.
    Ready { text: Arc<str>, bytes: Arc<[u8]> },
    /// Nothing yet: the text is built only when a peer (or a middle click of our own) asks for
    /// it. `fds` are the peers' `send` pipes waiting for it, `read` our own paste target, and
    /// `asked` whether `Effect::WantText` went out for them.
    Lazy { fds: Vec<WriteFdId>, read: Option<String>, asked: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct OwnedSource {
    #[doc(hidden)] pub id: SourceId,
    #[doc(hidden)] pub seat: SeatId,
    content: Content,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct RetiredSource {
    #[doc(hidden)] pub id: SourceId,
    #[doc(hidden)] pub seat: SeatId,
    /// `None` for a source retired before its text was built: the selection it stood for is
    /// gone, so its late `send`s are closed.
    #[doc(hidden)] pub bytes: Option<Arc<[u8]>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct ActiveRead {
    #[doc(hidden)] pub attempt: Attempt,
    #[doc(hidden)] pub target: String,
    #[doc(hidden)] pub encoding: TextEncoding,
}

/// Pure per-display `zwp_primary_selection_v1` state machine.
#[derive(Clone, Debug)]
#[doc(hidden)] pub struct State {
    #[doc(hidden)] pub availability: Availability,
    #[doc(hidden)] pub seats: FxHashMap<SeatId, SeatState>,
    #[doc(hidden)] pub next_selection_order: u64,
    #[doc(hidden)] pub next_source_id: SourceId,
    #[doc(hidden)] pub active_source: Option<OwnedSource>,
    #[doc(hidden)] pub retired_sources: VecDeque<RetiredSource>,
    #[doc(hidden)] pub read_seq: Seq,
    #[doc(hidden)] pub active_read: Option<ActiveRead>,
    #[doc(hidden)] pub active_writers: usize,
}

impl State {
    #[doc(hidden)] pub fn new(availability: Availability) -> Self {
        Self {
            availability,
            seats: FxHashMap::default(),
            next_selection_order: 0,
            next_source_id: 1,
            active_source: None,
            retired_sources: VecDeque::new(),
            read_seq: Seq::default(),
            active_read: None,
            active_writers: 0,
        }
    }

    #[doc(hidden)] pub fn availability(&self) -> Availability {
        self.availability
    }

    /// True strictly while our own `zwp_primary_selection_source_v1` is owned (or a retired
    /// source is still awaiting compositor `cancelled`). Plain windows with no owned source
    /// always return `false` so `set_wake_on_wayland_read` stays off.
    #[doc(hidden)] pub fn needs_wake_on_read(&self) -> bool {
        self.availability == Availability::Available
            && (self.active_source.is_some() || !self.retired_sources.is_empty())
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn active_source_id(&self) -> Option<SourceId> {
        self.active_source.as_ref().map(|s| s.id)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn active_writers(&self) -> usize {
        self.active_writers
    }

    fn alloc_source_id(&mut self) -> SourceId {
        let id = self.next_source_id;
        self.next_source_id = self.next_source_id.wrapping_add(1).max(1);
        id
    }

    fn pick_selection_offer(&self, preferred_seat: Option<SeatId>) -> Option<(OfferId, String, TextEncoding)> {
        if let Some(seat) = preferred_seat
            && let Some(info) = self.seats.get(&seat)
            && let Some(offer) = &info.selection
            && let Some((mime, enc)) = select_best_mime(&offer.mimes)
        {
            return Some((offer.id, mime.to_owned(), enc));
        }
        let mut best: Option<(u64, OfferId, &str, TextEncoding)> = None;
        for info in self.seats.values() {
            if let Some(offer) = &info.selection
                && let Some((mime, enc)) = select_best_mime(&offer.mimes)
                && best.is_none_or(|(ord, _, _, _)| info.selection_order > ord)
            {
                best = Some((info.selection_order, offer.id, mime, enc));
            }
        }
        best.map(|(_, id, mime, enc)| (id, mime.to_owned(), enc))
    }

    fn retired_bytes(&self, source_id: SourceId) -> Option<Arc<[u8]>> {
        self.retired_sources.iter().find(|s| s.id == source_id).and_then(|s| s.bytes.clone())
    }

    /// Retires the active source (if any) for a new claim, closing a lazy one's waiting pipes.
    fn retire_active(&mut self, effects: &mut Vec<Effect>) {
        let Some(prev) = self.active_source.take() else { return };
        if self.retired_sources.len() >= MAX_RETIRED_SOURCES
            && let Some(evicted) = self.retired_sources.pop_front()
        {
            effects.push(Effect::DestroySource { source_id: evicted.id });
        }
        let bytes = match prev.content {
            Content::Ready { bytes, .. } => Some(bytes),
            Content::Lazy { fds, .. } => {
                close_fds(fds, effects);
                None
            }
        };
        self.retired_sources.push_back(RetiredSource { id: prev.id, seat: prev.seat, bytes });
    }

    /// True while a middle click of our own waits for the active lazy source's text.
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    #[doc(hidden)] pub fn has_parked_read(&self) -> bool {
        matches!(&self.active_source, Some(OwnedSource { content: Content::Lazy { read: Some(_), .. }, .. }))
    }
}

fn close_fds(fds: Vec<WriteFdId>, effects: &mut Vec<Effect>) {
    effects.extend(fds.into_iter().map(|fd_id| Effect::CloseFd { fd_id }));
}

/// Asks for the lazy source's text once, however many requests wait for it.
fn want_text(source_id: SourceId, asked: &mut bool, effects: &mut Vec<Effect>) {
    if !std::mem::replace(asked, true) {
        effects.push(Effect::WantText { source_id });
    }
}

/// Inputs driving [`step`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Event {
    SeatAdded { seat: SeatId },
    SeatRemoved { seat: SeatId },
    DataOffer { seat: SeatId, offer_id: OfferId },
    OfferMime { offer_id: OfferId, mime_type: String },
    Selection { seat: SeatId, offer_id: Option<OfferId> },
    /// Take ownership without the text, which a peer's `send` (or our own read) asks for later
    /// (`Effect::WantText`) and `Provide` hands over.
    RequestClaim { serial: Option<(SeatId, u32)> },
    /// The text `WantText` asked for; `None` when there was none to give.
    Provide { source_id: SourceId, text: Option<String> },
    SourceSend { source_id: SourceId, mime_type: String, fd_id: WriteFdId },
    WriterFinished,
    SourceCancelled { source_id: SourceId },
    RequestRead { target: String, preferred_seat: Option<SeatId> },
    ReadFinished { attempt: Attempt, outcome: ReadOutcome },
    DisplayLost,
    Shutdown,
}

/// Side effects emitted by [`step`] for the Wayland wire layer to carry out.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Effect {
    GetDevice { seat: SeatId },
    DestroyDevice { seat: SeatId },
    DestroyOffer { offer_id: OfferId },
    SetSelection { seat: SeatId, source_id: SourceId, serial: u32 },
    DestroySource { source_id: SourceId },
    SelectionLost,
    SpawnWriter { fd_id: WriteFdId, bytes: Arc<[u8]> },
    CloseFd { fd_id: WriteFdId },
    StartRead { attempt: Attempt, offer_id: OfferId, mime: String },
    CancelRead { attempt: Attempt },
    DeliverText { attempt: Option<Attempt>, target: String, text: Arc<str> },
    /// Build the lazy source's text and `Provide` it.
    WantText { source_id: SourceId },
}

/// Advances `state` by `event` and returns the ordered side effects for the wire layer.
#[doc(hidden)] pub fn step(state: &mut State, event: Event) -> Vec<Effect> {
    let mut effects = Vec::new();
    match event {
        Event::SeatAdded { seat } => {
            if state.availability != Availability::Available || state.seats.contains_key(&seat) {
                return effects;
            }
            state.seats.insert(seat, SeatState::default());
            effects.push(Effect::GetDevice { seat });
        }
        Event::SeatRemoved { seat } => {
            if let Some(mut info) = state.seats.remove(&seat) {
                while let Some(offer) = info.pending_offers.pop_front() {
                    effects.push(Effect::DestroyOffer { offer_id: offer.id });
                }
                if let Some(offer) = info.selection.take() {
                    effects.push(Effect::DestroyOffer { offer_id: offer.id });
                }
                effects.push(Effect::DestroyDevice { seat });
            }
            if state.active_source.as_ref().is_some_and(|s| s.seat == seat)
                && let Some(owned) = state.active_source.take()
            {
                if let Content::Lazy { fds, .. } = owned.content { close_fds(fds, &mut effects); }
                effects.push(Effect::DestroySource { source_id: owned.id });
                effects.push(Effect::SelectionLost);
            }
            let mut i = 0;
            while i < state.retired_sources.len() {
                if state.retired_sources[i].seat == seat {
                    if let Some(retired) = state.retired_sources.remove(i) {
                        effects.push(Effect::DestroySource { source_id: retired.id });
                    }
                } else {
                    i += 1;
                }
            }
        }
        Event::DataOffer { seat, offer_id } => {
            if state.availability != Availability::Available {
                effects.push(Effect::DestroyOffer { offer_id });
                return effects;
            }
            let Some(info) = state.seats.get_mut(&seat) else {
                effects.push(Effect::DestroyOffer { offer_id });
                return effects;
            };
            if info.pending_offers.len() >= MAX_PENDING_OFFERS
                && let Some(evicted) = info.pending_offers.pop_front()
            {
                effects.push(Effect::DestroyOffer { offer_id: evicted.id });
            }
            info.pending_offers.push_back(OfferEntry { id: offer_id, mimes: Vec::new() });
        }
        Event::OfferMime { offer_id, mime_type } => {
            if state.availability != Availability::Available {
                return effects;
            }
            for info in state.seats.values_mut() {
                if let Some(entry) = info.pending_offers.iter_mut().find(|o| o.id == offer_id) {
                    entry.push_mime(mime_type);
                    return effects;
                }
                if let Some(entry) = info.selection.as_mut().filter(|o| o.id == offer_id) {
                    entry.push_mime(mime_type);
                    return effects;
                }
            }
        }
        Event::Selection { seat, offer_id } => {
            if state.availability != Availability::Available {
                if let Some(id) = offer_id {
                    effects.push(Effect::DestroyOffer { offer_id: id });
                }
                return effects;
            }
            let Some(info) = state.seats.get_mut(&seat) else {
                if let Some(id) = offer_id {
                    effects.push(Effect::DestroyOffer { offer_id: id });
                }
                return effects;
            };
            if let Some(prev) = info.selection.take()
                && Some(prev.id) != offer_id
            {
                effects.push(Effect::DestroyOffer { offer_id: prev.id });
            }
            if let Some(id) = offer_id {
                let entry = info
                    .pending_offers
                    .iter()
                    .position(|o| o.id == id)
                    .and_then(|pos| info.pending_offers.remove(pos))
                    .unwrap_or_else(|| OfferEntry { id, mimes: Vec::new() });
                state.next_selection_order = state.next_selection_order.wrapping_add(1);
                info.selection = Some(entry);
                info.selection_order = state.next_selection_order;
            }
        }
        Event::RequestClaim { serial } => {
            if state.availability != Availability::Available {
                return effects;
            }
            let Some((seat, serial_val)) = serial.filter(|(seat, _)| state.seats.contains_key(seat)) else {
                return effects;
            };
            let source_id = state.alloc_source_id();
            state.retire_active(&mut effects);
            let content = Content::Lazy { fds: Vec::new(), read: None, asked: false };
            state.active_source = Some(OwnedSource { id: source_id, seat, content });
            effects.push(Effect::SetSelection { seat, source_id, serial: serial_val });
        }
        Event::Provide { source_id, text } => {
            let Some(owned) = state.active_source.as_mut().filter(|s| s.id == source_id) else {
                return effects;
            };
            let Content::Lazy { fds, read, .. } = &mut owned.content else {
                return effects;
            };
            let (fds, read) = (std::mem::take(fds), read.take());
            let Some(text) = text.filter(|t| !t.is_empty() && t.len() <= MAX_PRIMARY_BYTES) else {
                // Nothing to give: the peers waiting hear end of file, and a later request asks again.
                close_fds(fds, &mut effects);
                owned.content = Content::Lazy { fds: Vec::new(), read: None, asked: false };
                return effects;
            };
            let bytes: Arc<[u8]> = Arc::from(text.as_bytes());
            let text: Arc<str> = Arc::from(text);
            owned.content = Content::Ready { text: Arc::clone(&text), bytes: Arc::clone(&bytes) };
            for fd_id in fds {
                if state.active_writers >= MAX_CONCURRENT_WRITERS {
                    effects.push(Effect::CloseFd { fd_id });
                } else {
                    state.active_writers += 1;
                    effects.push(Effect::SpawnWriter { fd_id, bytes: Arc::clone(&bytes) });
                }
            }
            if let Some(target) = read {
                effects.push(Effect::DeliverText { attempt: None, target, text });
            }
        }
        Event::SourceSend { source_id, mime_type, fd_id } => {
            if state.availability != Availability::Available
                || !is_offered_mime(&mime_type)
                || state.active_writers >= MAX_CONCURRENT_WRITERS
            {
                effects.push(Effect::CloseFd { fd_id });
                return effects;
            }
            if let Some(owned) = state.active_source.as_mut().filter(|s| s.id == source_id) {
                match &mut owned.content {
                    Content::Ready { bytes, .. } => {
                        let bytes = Arc::clone(bytes);
                        state.active_writers += 1;
                        effects.push(Effect::SpawnWriter { fd_id, bytes });
                    }
                    Content::Lazy { fds, .. } if fds.len() >= MAX_CONCURRENT_WRITERS => {
                        effects.push(Effect::CloseFd { fd_id });
                    }
                    Content::Lazy { fds, asked, .. } => {
                        fds.push(fd_id);
                        want_text(source_id, asked, &mut effects);
                    }
                }
                return effects;
            }
            let Some(bytes) = state.retired_bytes(source_id) else {
                effects.push(Effect::CloseFd { fd_id });
                return effects;
            };
            state.active_writers += 1;
            effects.push(Effect::SpawnWriter { fd_id, bytes });
        }
        Event::WriterFinished => {
            state.active_writers = state.active_writers.saturating_sub(1);
        }
        Event::SourceCancelled { source_id } => {
            if state.active_source.as_ref().is_some_and(|s| s.id == source_id) {
                if let Some(OwnedSource { content: Content::Lazy { fds, .. }, .. }) = state.active_source.take() {
                    close_fds(fds, &mut effects);
                }
                effects.push(Effect::DestroySource { source_id });
                effects.push(Effect::SelectionLost);
                return effects;
            }
            if let Some(pos) = state.retired_sources.iter().position(|s| s.id == source_id) {
                state.retired_sources.remove(pos);
                effects.push(Effect::DestroySource { source_id });
            }
        }
        Event::RequestRead { target, preferred_seat } => {
            if state.availability != Availability::Available {
                return effects;
            }
            if let Some(prev) = state.active_read.take() {
                effects.push(Effect::CancelRead { attempt: prev.attempt });
            }
            // Zero-syscall self-paste fast path while our own source is actively owned; a lazy
            // one's text is asked for, and the paste waits for `Provide`.
            if let Some(owned) = state.active_source.as_mut() {
                match &mut owned.content {
                    Content::Ready { text, .. } => {
                        effects.push(Effect::DeliverText { attempt: None, target, text: Arc::clone(text) });
                    }
                    Content::Lazy { read, asked, .. } => {
                        *read = Some(target);
                        want_text(owned.id, asked, &mut effects);
                    }
                }
                return effects;
            }
            let Some((offer_id, mime, encoding)) = state.pick_selection_offer(preferred_seat) else {
                return effects;
            };
            let attempt = state.read_seq.next();
            state.active_read = Some(ActiveRead { attempt, target, encoding });
            effects.push(Effect::StartRead { attempt, offer_id, mime });
        }
        Event::ReadFinished { attempt, outcome } => {
            let Some(active) = state.active_read.take_if(|r| r.attempt == attempt) else {
                return effects;
            };
            if let ReadOutcome::Bytes(bytes) = outcome
                && let Some(text) = decode_text(bytes, active.encoding)
            {
                effects.push(Effect::DeliverText {
                    attempt: Some(attempt),
                    target: active.target,
                    text: Arc::from(text),
                });
            }
        }
        Event::DisplayLost | Event::Shutdown => {
            state.availability = Availability::Dead;
            if let Some(active) = state.active_read.take() {
                effects.push(Effect::CancelRead { attempt: active.attempt });
            }
            let mut seat_ids: Vec<SeatId> = state.seats.keys().copied().collect();
            rune_core::sort::sort_u32(&mut seat_ids);
            for seat in seat_ids {
                if let Some(mut info) = state.seats.remove(&seat) {
                    while let Some(offer) = info.pending_offers.pop_front() {
                        effects.push(Effect::DestroyOffer { offer_id: offer.id });
                    }
                    if let Some(offer) = info.selection.take() {
                        effects.push(Effect::DestroyOffer { offer_id: offer.id });
                    }
                    effects.push(Effect::DestroyDevice { seat });
                }
            }
            if let Some(owned) = state.active_source.take() {
                if let Content::Lazy { fds, .. } = owned.content { close_fds(fds, &mut effects); }
                effects.push(Effect::DestroySource { source_id: owned.id });
            }
            while let Some(retired) = state.retired_sources.pop_front() {
                effects.push(Effect::DestroySource { source_id: retired.id });
            }
        }
    }
    effects
}
