//! Pure cross-platform types, action bitmask codecs, pending `wl_data_offer` table, and per-surface
//! `WindowMap` routing queue shared by [`super::machine`] and Wayland drop wire drivers.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::collections::hash_map::Entry;
use std::path::PathBuf;
use std::time::Duration;

use rune_core::fx::FxHashMap;

use super::super::drag_source::promised::{PROMISED_HOVER_MIME_PREFIX, lookup_promised_hover_paths};
use super::text::{TextEncoding, TextMime, record_text_mime};
use rune_transfer::drag_out::{DragOperation, DragOperations};
use crate::el::DropFeedback;
use crate::window::FileStep;

#[doc(hidden)] pub const URI_LIST_MIME: &str = "text/uri-list";
/// Hard upper bound on a single `text/uri-list` transfer (1 MiB).
#[doc(hidden)] pub const MAX_URI_LIST_BYTES: usize = 1024 * 1024;
/// Eager enter-read timeout before treating the source as deferring writes until `drop`.
#[doc(hidden)] pub const ENTER_READ_TIMEOUT: Duration = Duration::from_millis(500);
/// Post-drop fallback pipe-read timeout before giving up on a silent peer.
#[doc(hidden)] pub const DROP_READ_TIMEOUT: Duration = Duration::from_millis(2_000);
/// Post-drop pipe-read timeout for an in-process promised-file drag whose writers stage on drop.
#[doc(hidden)] pub const PROMISED_DROP_READ_TIMEOUT: Duration = Duration::from_secs(60);
/// Upper bound to wait for host `SetFeedback` after `drop` arrives for a promised-file drag.
#[doc(hidden)] pub const PROMISED_FEEDBACK_TIMEOUT: Duration = Duration::from_secs(2);
/// Cap on unclaimed `wl_data_offer` proxies retained between `data_offer` and `enter`/`selection`.
#[doc(hidden)] pub const MAX_PENDING_OFFERS: usize = 16;
/// Per-chunk idle timeout for an external MIME-offer `wl_data_offer.receive` read.
#[doc(hidden)] pub const OFFER_READ_IDLE_TIMEOUT: Duration = Duration::from_secs(5);
/// Per-chunk idle timeout for an opt-in hover `text/uri-list` preview read.
#[doc(hidden)] pub const OFFER_PREVIEW_IDLE_TIMEOUT: Duration = Duration::from_millis(500);
/// Maximum number of distinct MIME types retained per `wl_data_offer`.
#[doc(hidden)] pub const MAX_OFFER_MIMES: usize = 128;
/// Maximum byte length of a single advertised `wl_data_offer` MIME string.
#[doc(hidden)] pub const MAX_OFFER_MIME_LEN: usize = 256;

/// Wayland wire object ID of a `wl_data_offer`.
#[doc(hidden)] pub type OfferId = u32;

/// Wayland wire object ID of a `wl_surface`.
#[doc(hidden)] pub type SurfaceId = u32;

/// Monotonic token distinguishing one window registration from a later window whose `wl_surface`
/// reuses the same wire object ID.
#[doc(hidden)] pub type WindowToken = u64;

/// Which drag phase requested a pipe read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ReadPhase {
    Enter,
    Drop,
    PromisedDrop,
    /// App-requested bounded MIME-offer read using a per-chunk idle timeout.
    Offer,
    /// Opt-in hover `text/uri-list` preview read using a short per-chunk idle timeout.
    OfferPreview,
}

impl ReadPhase {
    #[doc(hidden)] pub fn timeout(self) -> Duration {
        match self {
            Self::Enter => ENTER_READ_TIMEOUT,
            Self::Drop => DROP_READ_TIMEOUT,
            Self::PromisedDrop => PROMISED_DROP_READ_TIMEOUT,
            Self::Offer => OFFER_READ_IDLE_TIMEOUT,
            Self::OfferPreview => OFFER_PREVIEW_IDLE_TIMEOUT,
        }
    }

    /// Whether [`Self::timeout`] resets on every non-empty read chunk.
    #[inline]
    #[doc(hidden)] pub fn is_idle(self) -> bool {
        matches!(self, Self::Offer | Self::OfferPreview)
    }
}

/// Bit values of `wl_data_device_manager.dnd_action` from the Wayland core protocol.
#[doc(hidden)] pub const DND_ACTION_NONE: u32 = 0;
#[doc(hidden)] pub const DND_ACTION_COPY: u32 = 1;
#[doc(hidden)] pub const DND_ACTION_MOVE: u32 = 2;
#[doc(hidden)] pub const DND_ACTION_ASK: u32 = 4;

/// Decodes a `wl_data_offer.source_actions` bitmask into [`DragOperations`].
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[doc(hidden)] pub fn drag_operations_from_wayland_mask(bits: u32) -> DragOperations {
    let mut ops = DragOperations::NONE;
    if bits & DND_ACTION_COPY != 0 { ops |= DragOperations::COPY; }
    if bits & DND_ACTION_MOVE != 0 { ops |= DragOperations::MOVE; }
    if bits & DND_ACTION_ASK != 0 { ops |= DragOperations::ASK; }
    ops
}

/// Encodes [`DragOperations`] into a Wayland `dnd_action` bitmask (Wayland has no Link action).
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[doc(hidden)] pub fn wayland_mask_from_drag_operations(ops: DragOperations) -> u32 {
    let mut mask = DND_ACTION_NONE;
    if ops.contains(DragOperation::Copy) { mask |= DND_ACTION_COPY; }
    if ops.contains(DragOperation::Move) { mask |= DND_ACTION_MOVE; }
    if ops.contains(DragOperation::Ask) { mask |= DND_ACTION_ASK; }
    mask
}

/// Encodes a single [`DragOperation`] into its Wayland `dnd_action` bit (`0` for `Link`).
#[doc(hidden)] pub fn wayland_bit_from_operation(op: DragOperation) -> u32 {
    match op {
        DragOperation::Copy => DND_ACTION_COPY,
        DragOperation::Move => DND_ACTION_MOVE,
        DragOperation::Ask => DND_ACTION_ASK,
        DragOperation::Link => DND_ACTION_NONE,
        _ => DND_ACTION_NONE,
    }
}

/// Computes `(actions, preferred)` for `wl_data_offer.set_actions` from [`DropFeedback`],
/// guaranteeing `preferred` is either `DND_ACTION_NONE` or a single bit present in `actions`.
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[doc(hidden)] pub fn wayland_actions_from_feedback(feedback: &DropFeedback) -> (u32, u32) {
    let actions = wayland_mask_from_drag_operations(feedback.accepted_operations());
    let preferred = feedback
        .operation()
        .map(wayland_bit_from_operation)
        .filter(|&bit| bit != DND_ACTION_NONE && (actions & bit) != 0)
        .unwrap_or(DND_ACTION_NONE);
    (actions, preferred)
}

/// Selected drag-and-drop action reported by `wl_data_offer.action` (protocol v3+).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum SelectedAction {
    /// No action received yet, `none` (`0`), or an unknown/multi-bit mask.
    #[default]
    None,
    /// Concrete `copy` action.
    Copy,
    /// Concrete `move` action.
    Move,
    /// Non-final `ask` action; calling `wl_data_offer.finish` while `Ask` is selected raises a
    /// fatal `invalid_finish` protocol error under `wl_data_offer` v3+.
    Ask,
}

impl SelectedAction {
    /// Decodes a `wl_data_offer.action` wire bitmask. Per spec only a single action bit or `0`
    /// is valid; combined or unknown bits map to `None`.
    #[doc(hidden)] pub fn from_wayland_mask(bits: u32) -> Self {
        match bits {
            DND_ACTION_COPY => Self::Copy,
            DND_ACTION_MOVE => Self::Move,
            DND_ACTION_ASK => Self::Ask,
            _ => Self::None,
        }
    }

    #[doc(hidden)] pub fn wayland_bit(self) -> u32 {
        match self {
            Self::None => DND_ACTION_NONE,
            Self::Copy => DND_ACTION_COPY,
            Self::Move => DND_ACTION_MOVE,
            Self::Ask => DND_ACTION_ASK,
        }
    }

    #[doc(hidden)] pub fn to_drag_operation(self) -> Option<DragOperation> {
        match self {
            Self::None => None,
            Self::Copy => Some(DragOperation::Copy),
            Self::Move => Some(DragOperation::Move),
            Self::Ask => Some(DragOperation::Ask),
        }
    }

    /// Whether the Wayland v3+ protocol considers this a concrete final action (as opposed to
    /// `None` or `Ask`, which cannot be finished without raising `invalid_finish`).
    #[doc(hidden)] pub fn is_final_action(self) -> bool {
        matches!(self, Self::Copy | Self::Move)
    }

    /// Whether a copy-only drop target may complete the drop and send `wl_data_offer.finish`.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn allows_copy_finish(self) -> bool {
        matches!(self, Self::Copy)
    }
}

/// Metadata collected for a `wl_data_offer` between `wl_data_device.data_offer` and `enter`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct OfferInfo {
    #[doc(hidden)] pub id: OfferId,
    #[doc(hidden)] pub version: u32,
    #[doc(hidden)] pub has_uri_list: bool,
    #[doc(hidden)] pub text_mime: Option<TextMime>,
    #[doc(hidden)] pub promised_hover_paths: Option<Vec<PathBuf>>,
    #[doc(hidden)] pub source_actions: Option<DragOperations>,
    #[doc(hidden)] pub selected_action: SelectedAction,
    #[doc(hidden)] pub mimes: Vec<String>,
    #[doc(hidden)] pub wants_mimes: bool,
}

/// An accepted, dropped `wl_data_offer` kept alive for one or more `Tx::read_drop_format` calls
/// until `Tx::finish_drop` (or replacement / window close / seat removal).
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct OpenOffer {
    #[doc(hidden)] pub offer: OfferId,
    #[doc(hidden)] pub version: u32,
    #[doc(hidden)] pub source_actions: Option<DragOperations>,
    #[doc(hidden)] pub selected_action: SelectedAction,
    #[doc(hidden)] pub surface: SurfaceId,
    #[doc(hidden)] pub token: WindowToken,
    #[doc(hidden)] pub mimes: Vec<String>,
    #[doc(hidden)] pub active_read: Option<(u64, crate::machine::Attempt)>,
}

/// Payload held while hovering over a registered Wayland surface.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum HoverPayload {
    /// Resolved local filesystem paths from `text/uri-list`.
    Files(Vec<PathBuf>),
    /// Accepted plain-text MIME; its pipe is read on `wl_data_device.drop`.
    Text(TextMime),
    /// In-process `within_app()` promised-file drag; preview paths came from the private token
    /// registry on `enter` and `text/uri-list` is read only after `drop` and host feedback.
    /// `fallback_text` is boxed to keep `machine::State` compact (`<= 56` bytes on 64-bit).
    Promised { fallback_text: Option<Box<TextMime>>, feedback_ready: bool },
    /// External MIME-offer drag; no payload bytes are read until the app requests a format on drop.
    Offer(Vec<String>),
}

impl HoverPayload {
    #[doc(hidden)] pub fn accepted_mime(&self) -> Cow<'static, str> {
        match self {
            Self::Files(_) | Self::Promised { .. } => Cow::Borrowed(URI_LIST_MIME),
            Self::Text(t) => Cow::Owned(t.mime.clone()),
            Self::Offer(mimes) => Cow::Owned(mimes.first().cloned().unwrap_or_default()),
        }
    }
}

/// What an in-flight `StartRead` pipe transfer is decoding.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ReadKind {
    /// `fallback_text` is boxed to keep `machine::State` compact (`<= 56` bytes on 64-bit).
    UriList { fallback_text: Option<Box<TextMime>>, hover_emitted: bool },
    Text { encoding: TextEncoding, hover_emitted: bool },
}

/// Masks `actions` and `preferred` to valid Wayland DnD action bits and clears `accepted` on v3+
/// when no action remains.
#[inline]
pub(super) fn normalize_feedback(version: u32, accepted: bool, actions: u32, preferred: u32) -> (bool, u32, u32) {
    let actions = actions & (DND_ACTION_COPY | DND_ACTION_MOVE | DND_ACTION_ASK);
    let preferred = if preferred != DND_ACTION_NONE && preferred.is_power_of_two() && (actions & preferred) != 0 {
        preferred
    } else {
        DND_ACTION_NONE
    };
    (accepted && (version < 3 || actions != DND_ACTION_NONE), actions, preferred)
}

#[inline] pub(super) fn effective_allowed(source_actions: Option<DragOperations>) -> DragOperations {
    source_actions.unwrap_or(DragOperations::COPY)
}

#[inline] pub(super) fn can_deliver_drop(version: u32, action: SelectedAction, sent_actions: u32) -> bool {
    if version < 3 { return true; }
    let bit = action.wayland_bit();
    bit != DND_ACTION_NONE && (sent_actions & bit) != 0
}

#[inline] pub(super) fn should_auto_finish(version: u32, action: SelectedAction) -> bool {
    version >= 3 && action.is_final_action()
}

#[inline] pub(super) fn is_ask_drop(version: u32, action: SelectedAction, sent_actions: u32) -> bool {
    version >= 3 && action == SelectedAction::Ask && (sent_actions & DND_ACTION_ASK) != 0
}

/// Bounded queue of `wl_data_offer` objects announced by `wl_data_device.data_offer` that have
/// not yet been claimed by `enter` or `selection`.
#[derive(Clone, Debug, Default)]
#[doc(hidden)] pub struct OfferSet {
    pending: VecDeque<OfferInfo>,
}

impl OfferSet {
    /// Records a newly announced offer. If the table is already at `MAX_PENDING_OFFERS`, evicts
    /// and returns the oldest unclaimed offer ID so the caller can destroy it.
    #[doc(hidden)] pub fn insert(&mut self, id: OfferId, version: u32) -> Option<OfferId> {
        let evicted = if self.pending.len() >= MAX_PENDING_OFFERS {
            self.pending.pop_front().map(|o| o.id)
        } else {
            None
        };
        self.pending.push_back(OfferInfo {
            id,
            version,
            has_uri_list: false,
            text_mime: None,
            promised_hover_paths: None,
            source_actions: None,
            selected_action: SelectedAction::None,
            mimes: Vec::new(),
            wants_mimes: false,
        });
        evicted
    }

    /// Records a `wl_data_offer.offer` MIME type on a pending offer.
    #[doc(hidden)] pub fn add_mime(&mut self, id: OfferId, mime: &str) {
        let Some(entry) = self.pending.iter_mut().find(|o| o.id == id) else { return };
        if mime == URI_LIST_MIME {
            entry.has_uri_list = true;
        } else if mime.starts_with(PROMISED_HOVER_MIME_PREFIX) {
            if entry.promised_hover_paths.is_none() {
                entry.promised_hover_paths = lookup_promised_hover_paths(mime);
            }
            return;
        } else {
            record_text_mime(&mut entry.text_mime, mime);
        }
        if !mime.is_empty()
            && mime.len() <= MAX_OFFER_MIME_LEN
            && entry.mimes.len() < MAX_OFFER_MIMES
            && !entry.mimes.iter().any(|m| m == mime)
        {
            entry.mimes.push(mime.to_owned());
        }
    }

    /// Records a `wl_data_offer.source_actions` bitmask on a pending offer.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn set_source_actions(&mut self, id: OfferId, actions: DragOperations) {
        if let Some(entry) = self.pending.iter_mut().find(|o| o.id == id) {
            entry.source_actions = Some(actions);
        }
    }

    /// Records a `wl_data_offer.action` update on a pending offer.
    #[doc(hidden)] pub fn set_action(&mut self, id: OfferId, action: SelectedAction) {
        if let Some(entry) = self.pending.iter_mut().find(|o| o.id == id) {
            entry.selected_action = action;
        }
    }

    /// Removes and returns a pending offer by ID.
    #[doc(hidden)] pub fn take(&mut self, id: OfferId) -> Option<OfferInfo> {
        let idx = self.pending.iter().position(|o| o.id == id)?;
        self.pending.remove(idx)
    }

    /// Drains all unclaimed pending offer IDs for teardown.
    #[doc(hidden)] pub fn drain_ids(&mut self) -> Vec<OfferId> {
        self.pending.drain(..).map(|o| o.id).collect()
    }
}

/// Registered Wayland window surfaces and their pending `FileStep` queues, keyed by `wl_surface`
/// object ID and guarded by a monotonic `WindowToken`.
#[derive(Default)]
#[doc(hidden)] pub struct WindowMap {
    next_token: u64,
    windows: FxHashMap<SurfaceId, WindowEntry>,
}

/// Which incoming drag-and-drop payload classes a registered Wayland surface can receive.
///
/// On `wl_data_device.enter`, unmatching offers are left untouched (routed as
/// [`super::machine::Event::EnterForeign`]) when a window is only registered for drag-out,
/// plain-text drops, or file drops, or is in its teardown grace period, so a sibling
/// `wl_data_device` on the same seat is not disrupted by eager `accept` / `set_actions` calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct DropInterest {
    #[doc(hidden)] pub files: bool,
    #[doc(hidden)] pub text: bool,
    /// Whether the surface mounts an `El::on_drop_offer` target (opt-in; `false` in [`Self::ALL`]).
    #[doc(hidden)] pub mimes: bool,
}

impl DropInterest {
    #[doc(hidden)] pub const NONE: Self = Self { files: false, text: false, mimes: false };
    #[doc(hidden)] pub const ALL: Self = Self { files: true, text: true, mimes: false };

    /// Whether `offer` carries a payload class this surface should inspect.
    #[doc(hidden)] pub fn accepts_offer(self, offer: &OfferInfo) -> bool {
        if self.mimes && !offer.mimes.is_empty() {
            return true;
        }
        match (self.files, self.text) {
            (true, true) => true,
            (true, false) => offer.has_uri_list,
            (false, true) => offer.text_mime.is_some(),
            (false, false) => false,
        }
    }
}

#[doc(hidden)] pub struct WindowEntry {
    token: WindowToken,
    interest: DropInterest,
    steps: Vec<FileStep>,
    enqueued_promised: (u64, u64),
    taken_promised: (u64, u64),
}

impl WindowMap {
    /// Registers `surface` with [`DropInterest::ALL`] and returns its unique token. Replaces any
    /// stale entry for the same surface ID.
    #[doc(hidden)] pub fn register(&mut self, surface: SurfaceId) -> WindowToken {
        self.register_with_interest(surface, DropInterest::ALL)
    }

    /// Registers `surface` with the given initial [`DropInterest`] and returns its unique token.
    /// Replaces any stale entry for the same surface ID.
    #[doc(hidden)] pub fn register_with_interest(
        &mut self,
        surface: SurfaceId,
        interest: DropInterest,
    ) -> WindowToken {
        self.next_token = self.next_token.wrapping_add(1).max(1);
        let token = self.next_token;
        self.windows.insert(surface, WindowEntry {
            token,
            interest,
            steps: Vec::new(),
            enqueued_promised: (0, 0),
            taken_promised: (0, 0),
        });
        token
    }

    /// Removes `surface` only if its current token still matches `token`, so an older guard
    /// dropping late cannot remove a newer window reusing the same surface ID.
    #[doc(hidden)] pub fn unregister(&mut self, surface: SurfaceId, token: WindowToken) -> bool {
        match self.windows.entry(surface) {
            Entry::Occupied(entry) if entry.get().token == token => {
                entry.remove();
                true
            }
            _ => false,
        }
    }

    /// Returns the active token for `surface`, if registered.
    #[doc(hidden)] pub fn token(&self, surface: SurfaceId) -> Option<WindowToken> {
        self.windows.get(&surface).map(|w| w.token)
    }

    /// Returns the active token and [`DropInterest`] for `surface`, if registered.
    #[doc(hidden)] pub fn entry_info(&self, surface: SurfaceId) -> Option<(WindowToken, DropInterest)> {
        self.windows.get(&surface).map(|w| (w.token, w.interest))
    }

    /// Updates which incoming payload classes `surface` inspects.
    #[doc(hidden)] pub fn set_interest(&mut self, surface: SurfaceId, interest: DropInterest) {
        if let Some(entry) = self.windows.get_mut(&surface) {
            entry.interest = interest;
        }
    }

    /// Appends `step` to `surface` if its token still matches, coalescing consecutive
    /// `FileStep::Move` events to keep only the latest point.
    #[doc(hidden)] pub fn push(&mut self, surface: SurfaceId, token: WindowToken, step: FileStep) -> bool {
        let Some(entry) = self.windows.get_mut(&surface).filter(|w| w.token == token) else {
            return false;
        };
        match (&step, entry.steps.last_mut()) {
            (FileStep::Move(pos), Some(FileStep::Move(prev))) => { *prev = *pos; return true; }
            (FileStep::MoveWith { .. }, Some(prev @ FileStep::MoveWith { .. })) => { *prev = step; return true; }
            _ => {}
        }
        entry.steps.push(step);
        true
    }

    /// Records the latest promised-drag `(offer_seq, position_gen)` enqueued for `surface`.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn note_promised_position(&mut self, surface: SurfaceId, token: WindowToken, offer_seq: u64, position_gen: u64) {
        if let Some(entry) = self.windows.get_mut(&surface).filter(|w| w.token == token) {
            entry.enqueued_promised = (offer_seq, position_gen);
        }
    }

    /// Returns the latest promised-drag `(offer_seq, position_gen)` drained via `take`.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn taken_promised(&self, surface: SurfaceId, token: WindowToken) -> (u64, u64) {
        self.windows.get(&surface).filter(|w| w.token == token).map_or((0, 0), |w| w.taken_promised)
    }

    /// Drains pending `FileStep`s for `surface`.
    #[doc(hidden)] pub fn take(&mut self, surface: SurfaceId) -> Vec<FileStep> {
        self.windows.get_mut(&surface).map(|w| {
            w.taken_promised = w.enqueued_promised;
            std::mem::take(&mut w.steps)
        }).unwrap_or_default()
    }

    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.windows.is_empty()
    }

    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn has_pending_steps(&self) -> bool {
        self.windows.values().any(|w| !w.steps.is_empty())
    }
}

/// Stack-first snapshot of Wayland `wl_seat` global names so multi-seat iteration avoids a heap
/// `Vec` allocation on the common 1–4 seat desktop path.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub enum SeatKeys {
    Inline { buf: [u32; 4], len: usize },
    Heap(Vec<u32>),
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
impl SeatKeys {
    #[doc(hidden)] pub fn from_map<V>(map: &FxHashMap<u32, V>) -> Self {
        if map.len() <= 4 {
            let mut buf = [0u32; 4];
            for (slot, &k) in buf.iter_mut().zip(map.keys()) {
                *slot = k;
            }
            Self::Inline { buf, len: map.len() }
        } else {
            Self::Heap(map.keys().copied().collect())
        }
    }

    #[doc(hidden)] pub fn as_slice(&self) -> &[u32] {
        match self {
            Self::Inline { buf, len } => &buf[..*len],
            Self::Heap(v) => v,
        }
    }
}
