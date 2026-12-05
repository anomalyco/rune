//! Pure state machine, RFC 2483 `text/uri-list` parser, surface routing table, and bounded
//! pipe-read loop for native Wayland file drops (`wl_data_device` / `wl_data_offer`).
//!
//! Kept cross-platform so every transition, URI edge case, timeout/size bound, and multi-window
//! routing rule runs unit tests headless on every host without a Wayland compositor.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use super::text::{TextEncoding, TextMime, decode_drop_text, record_text_mime};
pub(crate) use super::text::MAX_TEXT_DROP_BYTES;
use crate::drag_out::{DragOperation, DragOperations};
use crate::el::DropFeedback;
use crate::machine::{Attempt, Effects, Seq};
use crate::window::FileStep;

pub(crate) const URI_LIST_MIME: &str = "text/uri-list";
/// Hard upper bound on a single `text/uri-list` transfer (1 MiB).
pub(crate) const MAX_URI_LIST_BYTES: usize = 1024 * 1024;
/// Eager enter-read timeout before treating the source as deferring writes until `drop`.
pub(crate) const ENTER_READ_TIMEOUT: Duration = Duration::from_millis(500);
/// Post-drop fallback pipe-read timeout before giving up on a silent peer.
pub(crate) const DROP_READ_TIMEOUT: Duration = Duration::from_millis(2_000);
/// Cap on unclaimed `wl_data_offer` proxies retained between `data_offer` and `enter`/`selection`.
pub(crate) const MAX_PENDING_OFFERS: usize = 16;

/// Wayland wire object ID of a `wl_data_offer`.
pub(crate) type OfferId = u32;

/// Wayland wire object ID of a `wl_surface`.
pub(crate) type SurfaceId = u32;

/// Monotonic token distinguishing one window registration from a later window whose `wl_surface`
/// reuses the same wire object ID.
pub(crate) type WindowToken = u64;

/// Which drag phase requested a pipe read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadPhase {
    Enter,
    Drop,
}

impl ReadPhase {
    pub(crate) fn timeout(self) -> Duration {
        match self {
            Self::Enter => ENTER_READ_TIMEOUT,
            Self::Drop => DROP_READ_TIMEOUT,
        }
    }
}

pub(crate) use crate::platform::wayland::pipe::ReadOutcome;

/// Bit values of `wl_data_device_manager.dnd_action` from the Wayland core protocol.
pub(crate) const DND_ACTION_NONE: u32 = 0;
pub(crate) const DND_ACTION_COPY: u32 = 1;
pub(crate) const DND_ACTION_MOVE: u32 = 2;
pub(crate) const DND_ACTION_ASK: u32 = 4;

/// Decodes a `wl_data_offer.source_actions` bitmask into [`DragOperations`].
#[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
pub(crate) fn drag_operations_from_wayland_mask(bits: u32) -> DragOperations {
    let mut ops = DragOperations::NONE;
    if bits & DND_ACTION_COPY != 0 { ops |= DragOperations::COPY; }
    if bits & DND_ACTION_MOVE != 0 { ops |= DragOperations::MOVE; }
    if bits & DND_ACTION_ASK != 0 { ops |= DragOperations::ASK; }
    ops
}

/// Encodes [`DragOperations`] into a Wayland `dnd_action` bitmask (Wayland has no Link action).
#[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
pub(crate) fn wayland_mask_from_drag_operations(ops: DragOperations) -> u32 {
    let mut mask = DND_ACTION_NONE;
    if ops.contains(DragOperation::Copy) { mask |= DND_ACTION_COPY; }
    if ops.contains(DragOperation::Move) { mask |= DND_ACTION_MOVE; }
    if ops.contains(DragOperation::Ask) { mask |= DND_ACTION_ASK; }
    mask
}

/// Encodes a single [`DragOperation`] into its Wayland `dnd_action` bit (`0` for `Link`).
pub(crate) fn wayland_bit_from_operation(op: DragOperation) -> u32 {
    match op {
        DragOperation::Copy => DND_ACTION_COPY,
        DragOperation::Move => DND_ACTION_MOVE,
        DragOperation::Ask => DND_ACTION_ASK,
        DragOperation::Link => DND_ACTION_NONE,
    }
}

/// Computes `(actions, preferred)` for `wl_data_offer.set_actions` from [`DropFeedback`],
/// guaranteeing `preferred` is either `DND_ACTION_NONE` or a single bit present in `actions`.
#[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
pub(crate) fn wayland_actions_from_feedback(feedback: &DropFeedback) -> (u32, u32) {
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
pub(crate) enum SelectedAction {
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
    pub(crate) fn from_wayland_mask(bits: u32) -> Self {
        match bits {
            DND_ACTION_COPY => Self::Copy,
            DND_ACTION_MOVE => Self::Move,
            DND_ACTION_ASK => Self::Ask,
            _ => Self::None,
        }
    }

    pub(crate) fn wayland_bit(self) -> u32 {
        match self {
            Self::None => DND_ACTION_NONE,
            Self::Copy => DND_ACTION_COPY,
            Self::Move => DND_ACTION_MOVE,
            Self::Ask => DND_ACTION_ASK,
        }
    }

    pub(crate) fn to_drag_operation(self) -> Option<DragOperation> {
        match self {
            Self::None => None,
            Self::Copy => Some(DragOperation::Copy),
            Self::Move => Some(DragOperation::Move),
            Self::Ask => Some(DragOperation::Ask),
        }
    }

    /// Whether the Wayland v3+ protocol considers this a concrete final action (as opposed to
    /// `None` or `Ask`, which cannot be finished without raising `invalid_finish`).
    pub(crate) fn is_final_action(self) -> bool {
        matches!(self, Self::Copy | Self::Move)
    }

    /// Whether a copy-only drop target may complete the drop and send `wl_data_offer.finish`.
    #[cfg(test)]
    pub(crate) fn allows_copy_finish(self) -> bool {
        matches!(self, Self::Copy)
    }
}

/// Metadata collected for a `wl_data_offer` between `wl_data_device.data_offer` and `enter`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OfferInfo {
    pub(crate) id: OfferId,
    pub(crate) version: u32,
    pub(crate) has_uri_list: bool,
    pub(crate) text_mime: Option<TextMime>,
    pub(crate) source_actions: Option<DragOperations>,
    pub(crate) selected_action: SelectedAction,
}

/// Payload held while hovering over a registered Wayland surface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HoverPayload {
    /// Resolved local filesystem paths from `text/uri-list`.
    Files(Vec<PathBuf>),
    /// Accepted plain-text MIME; its pipe is read on `wl_data_device.drop`.
    Text(TextMime),
}

impl HoverPayload {
    fn accepted_mime(&self) -> Cow<'static, str> {
        match self {
            Self::Files(_) => Cow::Borrowed(URI_LIST_MIME),
            Self::Text(t) => Cow::Owned(t.mime.clone()),
        }
    }
}

/// What an in-flight `StartRead` pipe transfer is decoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ReadKind {
    UriList { fallback_text: Option<TextMime> },
    Text { encoding: TextEncoding, hover_emitted: bool },
}

/// Bounded queue of `wl_data_offer` objects announced by `wl_data_device.data_offer` that have
/// not yet been claimed by `enter` or `selection`.
#[derive(Clone, Debug, Default)]
pub(crate) struct OfferSet {
    pending: Vec<OfferInfo>,
}

impl OfferSet {
    /// Records a newly announced offer. If the table is already at `MAX_PENDING_OFFERS`, evicts
    /// and returns the oldest unclaimed offer ID so the caller can destroy it.
    pub(crate) fn insert(&mut self, id: OfferId, version: u32) -> Option<OfferId> {
        let evicted = (self.pending.len() >= MAX_PENDING_OFFERS).then(|| self.pending.remove(0).id);
        self.pending.push(OfferInfo {
            id,
            version,
            has_uri_list: false,
            text_mime: None,
            source_actions: None,
            selected_action: SelectedAction::None,
        });
        evicted
    }

    /// Records a `wl_data_offer.offer` MIME type on a pending offer.
    pub(crate) fn add_mime(&mut self, id: OfferId, mime: &str) {
        let Some(entry) = self.pending.iter_mut().find(|o| o.id == id) else { return };
        if mime == URI_LIST_MIME {
            entry.has_uri_list = true;
        } else {
            record_text_mime(&mut entry.text_mime, mime);
        }
    }

    /// Records a `wl_data_offer.source_actions` bitmask on a pending offer.
    #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub(crate) fn set_source_actions(&mut self, id: OfferId, actions: DragOperations) {
        if let Some(entry) = self.pending.iter_mut().find(|o| o.id == id) {
            entry.source_actions = Some(actions);
        }
    }

    /// Records a `wl_data_offer.action` update on a pending offer.
    pub(crate) fn set_action(&mut self, id: OfferId, action: SelectedAction) {
        if let Some(entry) = self.pending.iter_mut().find(|o| o.id == id) {
            entry.selected_action = action;
        }
    }

    /// Removes and returns a pending offer by ID.
    pub(crate) fn take(&mut self, id: OfferId) -> Option<OfferInfo> {
        let idx = self.pending.iter().position(|o| o.id == id)?;
        Some(self.pending.remove(idx))
    }

    /// Drains all unclaimed pending offer IDs for teardown.
    pub(crate) fn drain_ids(&mut self) -> Vec<OfferId> {
        self.pending.drain(..).map(|o| o.id).collect()
    }
}

/// Active drag-and-drop mode on one `wl_data_device`.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum State {
    /// No drag is over any window owned by this controller.
    #[default]
    Idle,
    /// An offer arrived that does not carry local files (or entered an unregistered surface); kept
    /// alive until `leave` or replacement so its proxy is destroyed cleanly.
    Rejected { offer: OfferId },
    /// Accepted `text/uri-list` on `enter` and eagerly reading the pipe on a background worker.
    Fetching {
        offer: OfferId,
        serial: u32,
        version: u32,
        source_actions: Option<DragOperations>,
        selected_action: SelectedAction,
        sent_accepted: bool,
        sent_actions: u32,
        sent_preferred: u32,
        surface: SurfaceId,
        token: WindowToken,
        pos: (f32, f32),
        attempt: Attempt,
        fallback_text: Option<TextMime>,
    },
    /// Enter-time read yielded no bytes (empty, timed out, or errored); keeping the offer accepted
    /// so a source that defers writes until `drop` gets one post-drop fallback `receive`.
    Deferred {
        offer: OfferId,
        serial: u32,
        version: u32,
        source_actions: Option<DragOperations>,
        selected_action: SelectedAction,
        sent_accepted: bool,
        sent_actions: u32,
        sent_preferred: u32,
        surface: SurfaceId,
        token: WindowToken,
        pos: (f32, f32),
        fallback_text: Option<TextMime>,
    },
    /// Hovering with either resolved local paths (`FileStep::EnterWith`) or an accepted plain-text
    /// MIME (`FileStep::EnterTextWith`, whose pipe is read on `drop`).
    Hovering {
        offer: OfferId,
        serial: u32,
        version: u32,
        source_actions: Option<DragOperations>,
        selected_action: SelectedAction,
        sent_accepted: bool,
        sent_actions: u32,
        sent_preferred: u32,
        surface: SurfaceId,
        token: WindowToken,
        pos: (f32, f32),
        payload: HoverPayload,
    },
    /// `wl_data_device.drop` arrived while waiting for a pipe read (either the in-flight enter
    /// read, a post-drop fallback, or a plain-text drop read). Ignores immediate post-drop `leave`.
    Dropping {
        offer: OfferId,
        version: u32,
        source_actions: Option<DragOperations>,
        selected_action: SelectedAction,
        sent_actions: u32,
        surface: SurfaceId,
        token: WindowToken,
        pos: (f32, f32),
        attempt: Attempt,
        fallback_available: bool,
        kind: ReadKind,
    },
    /// A Wayland v3+ `Ask` drop was delivered; the offer stays alive until `Event::FinishAsk`
    /// commits `Copy`/`Move` (`set_actions` + `finish` + `destroy`) or cancels (`destroy` only),
    /// or until the next drag / window close / seat removal auto-cancels it.
    AwaitingFinish {
        offer: OfferId,
        version: u32,
        source_actions: Option<DragOperations>,
        surface: SurfaceId,
        token: WindowToken,
    },
}

/// Events stepping one `wl_data_device`'s drag state machine.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Event {
    /// `wl_data_device.enter` for `surface` at logical surface-local `(x, y)`.
    /// `target` is `Some(token)` when `surface` belongs to a registered window.
    Enter {
        serial: u32,
        surface: SurfaceId,
        target: Option<WindowToken>,
        x: f32,
        y: f32,
        offer: Option<OfferInfo>,
    },
    /// `wl_data_device.motion` at logical surface-local `(x, y)`.
    Motion { x: f32, y: f32 },
    /// `wl_data_device.leave`.
    Leave,
    /// `wl_data_device.drop`.
    Drop,
    /// `wl_data_offer.source_actions` reported the drag source's offered actions (v3+).
    #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    OfferSourceActions { offer: OfferId, actions: DragOperations },
    /// `wl_data_offer.action` reported the currently selected DnD action (v3+).
    OfferAction { offer: OfferId, action: SelectedAction },
    /// Target updated its hovered `DropFeedback`, synced to `accept` and `set_actions`.
    #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    SetFeedback { surface: SurfaceId, token: WindowToken, accepted: bool, actions: u32, preferred: u32 },
    /// App resolved a pending `Ask` drop via `Tx::finish_drop(id, action)`.
    #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    FinishAsk { surface: SurfaceId, token: WindowToken, action: Option<DragOperation> },
    /// Background pipe worker finished reading for `attempt`.
    ReadComplete { attempt: Attempt, outcome: ReadOutcome },
    /// A registered window's `DropTarget` was dropped.
    UnregisterWindow { surface: SurfaceId, token: WindowToken },
    /// The seat was removed or the controller is tearing down.
    Gone,
}

/// Wire requests, worker actions, and host `FileStep`s produced by one transition, in order.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Effect {
    AcceptOffer { offer: OfferId, serial: u32, mime: Option<Cow<'static, str>> },
    /// Calls `wl_data_offer.set_actions(actions, preferred)` on v3+.
    SetActions { offer: OfferId, actions: u32, preferred: u32 },
    StartRead {
        offer: OfferId,
        mime: Cow<'static, str>,
        max_bytes: usize,
        attempt: Attempt,
        phase: ReadPhase,
    },
    CancelRead(Attempt),
    FinishOffer(OfferId),
    DestroyOffer(OfferId),
    Flush,
    EnqueueStep { surface: SurfaceId, token: WindowToken, step: FileStep },
}

fn effective_allowed(source_actions: Option<DragOperations>) -> DragOperations {
    source_actions.unwrap_or(DragOperations::COPY)
}

fn can_deliver_drop(version: u32, action: SelectedAction, sent_actions: u32) -> bool {
    if version < 3 { return true; }
    let bit = action.wayland_bit();
    bit != DND_ACTION_NONE && (sent_actions & bit) != 0
}

fn should_auto_finish(version: u32, action: SelectedAction) -> bool {
    version >= 3 && action.is_final_action()
}

fn is_ask_drop(version: u32, action: SelectedAction, sent_actions: u32) -> bool {
    version >= 3 && action == SelectedAction::Ask && (sent_actions & DND_ACTION_ASK) != 0
}

fn reject_offer(effects: &mut Effects<Effect>, offer: OfferId, serial: u32, version: u32) {
    effects.push(Effect::AcceptOffer { offer, serial, mime: None });
    if version >= 3 {
        effects.push(Effect::SetActions { offer, actions: DND_ACTION_NONE, preferred: DND_ACTION_NONE });
    }
    effects.push(Effect::Flush);
}

#[allow(clippy::too_many_arguments)]
fn finish_or_destroy(
    state: &mut State,
    effects: &mut Effects<Effect>,
    offer: OfferId,
    version: u32,
    source_actions: Option<DragOperations>,
    selected_action: SelectedAction,
    sent_actions: u32,
    surface: SurfaceId,
    token: WindowToken,
) {
    if is_ask_drop(version, selected_action, sent_actions) {
        *state = State::AwaitingFinish { offer, version, source_actions, surface, token };
        return;
    }
    if should_auto_finish(version, selected_action) {
        effects.push(Effect::FinishOffer(offer));
    }
    effects.push(Effect::DestroyOffer(offer));
    effects.push(Effect::Flush);
}

fn start_uri_read(offer: OfferId, attempt: Attempt, phase: ReadPhase) -> Effect {
    Effect::StartRead { offer, mime: Cow::Borrowed(URI_LIST_MIME), max_bytes: MAX_URI_LIST_BYTES, attempt, phase }
}

fn start_text_read(offer: OfferId, mime: String, attempt: Attempt) -> Effect {
    Effect::StartRead { offer, mime: Cow::Owned(mime), max_bytes: MAX_TEXT_DROP_BYTES, attempt, phase: ReadPhase::Drop }
}

fn tear_down_active(effects: &mut Effects<Effect>, old: State, emit_leave: bool) {
    match old {
        State::Idle => {}
        State::Rejected { offer } | State::Deferred { offer, .. } | State::AwaitingFinish { offer, .. } => {
            effects.push(Effect::DestroyOffer(offer));
            effects.push(Effect::Flush);
        }
        State::Fetching { offer, attempt, .. } => {
            effects.push(Effect::CancelRead(attempt));
            effects.push(Effect::DestroyOffer(offer));
            effects.push(Effect::Flush);
        }
        State::Dropping { offer, attempt, surface, token, kind, .. } => {
            if emit_leave && matches!(kind, ReadKind::Text { hover_emitted: true, .. }) {
                effects.push(Effect::EnqueueStep { surface, token, step: FileStep::Leave });
            }
            effects.push(Effect::CancelRead(attempt));
            effects.push(Effect::DestroyOffer(offer));
            effects.push(Effect::Flush);
        }
        State::Hovering { offer, surface, token, .. } => {
            if emit_leave {
                effects.push(Effect::EnqueueStep { surface, token, step: FileStep::Leave });
            }
            effects.push(Effect::DestroyOffer(offer));
            effects.push(Effect::Flush);
        }
    }
}

/// Advances `state` by `event` and returns the ordered effects to execute.
pub(crate) fn step(seq: &mut Seq, state: &mut State, event: Event) -> Effects<Effect> {
    match event {
        Event::Enter { serial, surface, target, x, y, offer } => {
            let mut effects = Effects::none();
            let old = std::mem::take(state);
            tear_down_active(&mut effects, old, true);
            let Some(info) = offer else { return effects; };
            let Some(token) = target.filter(|_| info.has_uri_list || info.text_mime.is_some()) else {
                reject_offer(&mut effects, info.id, serial, info.version);
                *state = State::Rejected { offer: info.id };
                return effects;
            };
            if info.has_uri_list {
                let attempt = seq.next();
                effects.push(Effect::AcceptOffer { offer: info.id, serial, mime: Some(Cow::Borrowed(URI_LIST_MIME)) });
                if info.version >= 3 {
                    effects.push(Effect::SetActions { offer: info.id, actions: DND_ACTION_COPY, preferred: DND_ACTION_COPY });
                }
                effects.push(start_uri_read(info.id, attempt, ReadPhase::Enter));
                effects.push(Effect::Flush);
                *state = State::Fetching {
                    offer: info.id,
                    serial,
                    version: info.version,
                    source_actions: info.source_actions,
                    selected_action: info.selected_action,
                    sent_accepted: true,
                    sent_actions: DND_ACTION_COPY,
                    sent_preferred: DND_ACTION_COPY,
                    surface,
                    token,
                    pos: (x, y),
                    attempt,
                    fallback_text: info.text_mime,
                };
            } else if let Some(text_mime) = info.text_mime {
                effects.push(Effect::AcceptOffer { offer: info.id, serial, mime: Some(Cow::Owned(text_mime.mime.clone())) });
                if info.version >= 3 {
                    effects.push(Effect::SetActions { offer: info.id, actions: DND_ACTION_COPY, preferred: DND_ACTION_COPY });
                }
                effects.push(Effect::EnqueueStep {
                    surface,
                    token,
                    step: FileStep::EnterTextWith {
                        at: (x, y),
                        mods: crate::Mods::default(),
                        allowed: effective_allowed(info.source_actions),
                        operation: info.selected_action.to_drag_operation(),
                    },
                });
                effects.push(Effect::Flush);
                *state = State::Hovering {
                    offer: info.id,
                    serial,
                    version: info.version,
                    source_actions: info.source_actions,
                    selected_action: info.selected_action,
                    sent_accepted: true,
                    sent_actions: DND_ACTION_COPY,
                    sent_preferred: DND_ACTION_COPY,
                    surface,
                    token,
                    pos: (x, y),
                    payload: HoverPayload::Text(text_mime),
                };
            }
            effects
        }
        Event::Motion { x, y } => match state {
            State::Fetching { pos, .. } | State::Deferred { pos, .. } => { *pos = (x, y); Effects::none() }
            State::Hovering { surface, token, pos, source_actions, selected_action, .. } => {
                *pos = (x, y);
                Effects::one(Effect::EnqueueStep {
                    surface: *surface,
                    token: *token,
                    step: FileStep::MoveWith {
                        at: (x, y),
                        mods: crate::Mods::default(),
                        allowed: effective_allowed(*source_actions),
                        operation: selected_action.to_drag_operation(),
                    },
                })
            }
            State::Idle | State::Rejected { .. } | State::Dropping { .. } | State::AwaitingFinish { .. } => Effects::none(),
        },
        Event::Leave => match state {
            // Compositors may send `leave` immediately after `drop`; keep waiting for read / Ask finish.
            State::Idle | State::Dropping { .. } | State::AwaitingFinish { .. } => Effects::none(),
            _ => {
                let mut effects = Effects::none();
                let old = std::mem::take(state);
                tear_down_active(&mut effects, old, true);
                effects
            }
        },
        Event::Drop => match std::mem::take(state) {
            State::Idle => Effects::none(),
            State::Rejected { offer } => Effects::two(Effect::DestroyOffer(offer), Effect::Flush),
            State::Hovering { offer, version, source_actions, selected_action, sent_accepted, sent_actions, surface, token, pos, payload, .. } => {
                if !sent_accepted || !can_deliver_drop(version, selected_action, sent_actions) {
                    let mut effects = Effects::one(Effect::EnqueueStep { surface, token, step: FileStep::Leave });
                    effects.push(Effect::DestroyOffer(offer));
                    effects.push(Effect::Flush);
                    return effects;
                }
                match payload {
                    HoverPayload::Files(paths) => {
                        let mut effects = Effects::one(Effect::EnqueueStep {
                            surface,
                            token,
                            step: FileStep::DropWith {
                                paths,
                                at: pos,
                                mods: crate::Mods::default(),
                                allowed: effective_allowed(source_actions),
                                operation: (version >= 3).then(|| selected_action.to_drag_operation()).flatten(),
                            },
                        });
                        finish_or_destroy(state, &mut effects, offer, version, source_actions, selected_action, sent_actions, surface, token);
                        effects
                    }
                    HoverPayload::Text(text_mime) => {
                        let attempt = seq.next();
                        *state = State::Dropping {
                            offer, version, source_actions, selected_action, sent_actions, surface, token, pos, attempt,
                            fallback_available: false,
                            kind: ReadKind::Text { encoding: text_mime.encoding, hover_emitted: true },
                        };
                        Effects::two(start_text_read(offer, text_mime.mime, attempt), Effect::Flush)
                    }
                }
            }
            State::Fetching { offer, version, source_actions, selected_action, sent_accepted, sent_actions, surface, token, pos, attempt, fallback_text, .. } => {
                if !sent_accepted || !can_deliver_drop(version, selected_action, sent_actions) {
                    let mut effects = Effects::two(Effect::CancelRead(attempt), Effect::DestroyOffer(offer));
                    effects.push(Effect::Flush);
                    return effects;
                }
                *state = State::Dropping {
                    offer, version, source_actions, selected_action, sent_actions, surface, token, pos, attempt,
                    fallback_available: true,
                    kind: ReadKind::UriList { fallback_text },
                };
                Effects::none()
            }
            State::Deferred { offer, version, source_actions, selected_action, sent_accepted, sent_actions, surface, token, pos, fallback_text, .. } => {
                if !sent_accepted || !can_deliver_drop(version, selected_action, sent_actions) {
                    return Effects::two(Effect::DestroyOffer(offer), Effect::Flush);
                }
                let attempt = seq.next();
                *state = State::Dropping {
                    offer, version, source_actions, selected_action, sent_actions, surface, token, pos, attempt,
                    fallback_available: false,
                    kind: ReadKind::UriList { fallback_text },
                };
                Effects::two(start_uri_read(offer, attempt, ReadPhase::Drop), Effect::Flush)
            }
            other @ (State::Dropping { .. } | State::AwaitingFinish { .. }) => { *state = other; Effects::none() }
        },
        Event::OfferSourceActions { offer, actions } => match state {
            State::Hovering { offer: id, source_actions, selected_action, surface, token, pos, .. } if *id == offer => {
                if *source_actions == Some(actions) { return Effects::none(); }
                *source_actions = Some(actions);
                Effects::one(Effect::EnqueueStep {
                    surface: *surface,
                    token: *token,
                    step: FileStep::MoveWith { at: *pos, mods: crate::Mods::default(), allowed: actions, operation: selected_action.to_drag_operation() },
                })
            }
            State::Fetching { offer: id, source_actions, .. }
            | State::Deferred { offer: id, source_actions, .. }
            | State::Dropping { offer: id, source_actions, .. }
            | State::AwaitingFinish { offer: id, source_actions, .. }
                if *id == offer =>
            {
                *source_actions = Some(actions);
                Effects::none()
            }
            _ => Effects::none(),
        },
        Event::OfferAction { offer, action } => match state {
            State::Hovering { offer: id, source_actions, selected_action, surface, token, pos, .. } if *id == offer => {
                if *selected_action == action { return Effects::none(); }
                *selected_action = action;
                Effects::one(Effect::EnqueueStep {
                    surface: *surface,
                    token: *token,
                    step: FileStep::MoveWith {
                        at: *pos,
                        mods: crate::Mods::default(),
                        allowed: effective_allowed(*source_actions),
                        operation: action.to_drag_operation(),
                    },
                })
            }
            State::Fetching { offer: id, selected_action, .. }
            | State::Deferred { offer: id, selected_action, .. }
            | State::Dropping { offer: id, selected_action, .. }
                if *id == offer =>
            {
                *selected_action = action;
                Effects::none()
            }
            _ => Effects::none(),
        },
        Event::SetFeedback { surface, token, accepted, actions, preferred } => {
            let State::Hovering { offer, serial, version, sent_accepted, sent_actions, sent_preferred, surface: s, token: t, payload, .. } = state else {
                return Effects::none();
            };
            if *s != surface || *t != token { return Effects::none(); }
            let actions = actions & (DND_ACTION_COPY | DND_ACTION_MOVE | DND_ACTION_ASK);
            let preferred = if preferred != DND_ACTION_NONE && preferred.is_power_of_two() && (actions & preferred) != 0 {
                preferred
            } else {
                DND_ACTION_NONE
            };
            let accepted = accepted && (*version < 3 || actions != DND_ACTION_NONE);
            let mut effects = Effects::none();
            if accepted != *sent_accepted {
                *sent_accepted = accepted;
                effects.push(Effect::AcceptOffer { offer: *offer, serial: *serial, mime: accepted.then(|| payload.accepted_mime()) });
            }
            if *version >= 3 && (actions != *sent_actions || preferred != *sent_preferred) {
                *sent_actions = actions;
                *sent_preferred = preferred;
                effects.push(Effect::SetActions { offer: *offer, actions, preferred });
            }
            if !effects.is_empty() { effects.push(Effect::Flush); }
            effects
        }
        Event::FinishAsk { surface, token, action } => match std::mem::take(state) {
            State::AwaitingFinish { offer, version, source_actions, surface: s, token: t }
                if s == surface && t == token =>
            {
                let commit_bit = action
                    .filter(|op| matches!(op, DragOperation::Copy | DragOperation::Move))
                    .filter(|op| source_actions.is_none_or(|src| src.contains(*op)))
                    .map(wayland_bit_from_operation)
                    .filter(|&bit| bit != DND_ACTION_NONE);
                let mut effects = Effects::none();
                if version >= 3 && let Some(bit) = commit_bit {
                    effects.push(Effect::SetActions { offer, actions: bit, preferred: bit });
                    effects.push(Effect::FinishOffer(offer));
                }
                effects.push(Effect::DestroyOffer(offer));
                effects.push(Effect::Flush);
                effects
            }
            other => { *state = other; Effects::none() }
        },
        Event::ReadComplete { attempt, outcome } => match std::mem::take(state) {
            State::Fetching {
                offer, serial, version, source_actions, selected_action, sent_accepted, sent_actions, sent_preferred, surface, token, pos, attempt: active, fallback_text,
            } if active == attempt => {
                let paths = match &outcome {
                    ReadOutcome::Bytes(bytes) if !bytes.is_empty() => Some(parse_uri_list(bytes)),
                    ReadOutcome::TooLarge => Some(Vec::new()),
                    ReadOutcome::Bytes(_) | ReadOutcome::TimedOut | ReadOutcome::Error => None,
                };
                match (paths, fallback_text) {
                    (Some(paths), _) if !paths.is_empty() => {
                        *state = State::Hovering {
                            offer, serial, version, source_actions, selected_action, sent_accepted, sent_actions, sent_preferred, surface, token, pos,
                            payload: HoverPayload::Files(paths.clone()),
                        };
                        Effects::one(Effect::EnqueueStep {
                            surface,
                            token,
                            step: FileStep::EnterWith {
                                paths,
                                at: pos,
                                mods: crate::Mods::default(),
                                allowed: effective_allowed(source_actions),
                                operation: selected_action.to_drag_operation(),
                            },
                        })
                    }
                    (Some(_), Some(text_mime)) => {
                        let mut effects = Effects::one(Effect::AcceptOffer {
                            offer, serial, mime: Some(Cow::Owned(text_mime.mime.clone())),
                        });
                        effects.push(Effect::EnqueueStep {
                            surface,
                            token,
                            step: FileStep::EnterTextWith {
                                at: pos,
                                mods: crate::Mods::default(),
                                allowed: effective_allowed(source_actions),
                                operation: selected_action.to_drag_operation(),
                            },
                        });
                        effects.push(Effect::Flush);
                        *state = State::Hovering {
                            offer, serial, version, source_actions, selected_action,
                            sent_accepted: true, sent_actions, sent_preferred, surface, token, pos,
                            payload: HoverPayload::Text(text_mime),
                        };
                        effects
                    }
                    (Some(_), None) => {
                        let mut effects = Effects::none();
                        reject_offer(&mut effects, offer, serial, version);
                        *state = State::Rejected { offer };
                        effects
                    }
                    (None, fallback_text) => {
                        *state = State::Deferred { offer, serial, version, source_actions, selected_action, sent_accepted, sent_actions, sent_preferred, surface, token, pos, fallback_text };
                        Effects::none()
                    }
                }
            }
            State::Dropping {
                offer, version, source_actions, selected_action, sent_actions, surface, token, pos, attempt: active, fallback_available, kind,
            } if active == attempt => match kind {
                ReadKind::UriList { fallback_text } => match outcome {
                    ReadOutcome::Bytes(bytes) if !bytes.is_empty() => {
                        let paths = parse_uri_list(&bytes);
                        if !paths.is_empty() && can_deliver_drop(version, selected_action, sent_actions) {
                            let mut effects = Effects::one(Effect::EnqueueStep {
                                surface,
                                token,
                                step: FileStep::DropWith {
                                    paths,
                                    at: pos,
                                    mods: crate::Mods::default(),
                                    allowed: effective_allowed(source_actions),
                                    operation: (version >= 3).then(|| selected_action.to_drag_operation()).flatten(),
                                },
                            });
                            finish_or_destroy(state, &mut effects, offer, version, source_actions, selected_action, sent_actions, surface, token);
                            effects
                        } else if let Some(text_mime) = fallback_text
                            && can_deliver_drop(version, selected_action, sent_actions)
                        {
                            let next_attempt = seq.next();
                            *state = State::Dropping {
                                offer, version, source_actions, selected_action, sent_actions, surface, token, pos,
                                attempt: next_attempt, fallback_available: false,
                                kind: ReadKind::Text { encoding: text_mime.encoding, hover_emitted: false },
                            };
                            Effects::two(start_text_read(offer, text_mime.mime, next_attempt), Effect::Flush)
                        } else {
                            Effects::two(Effect::DestroyOffer(offer), Effect::Flush)
                        }
                    }
                    ReadOutcome::Bytes(_) | ReadOutcome::TimedOut | ReadOutcome::Error
                        if fallback_available && can_deliver_drop(version, selected_action, sent_actions) =>
                    {
                        let next_attempt = seq.next();
                        *state = State::Dropping {
                            offer, version, source_actions, selected_action, sent_actions, surface, token, pos,
                            attempt: next_attempt, fallback_available: false,
                            kind: ReadKind::UriList { fallback_text },
                        };
                        Effects::two(start_uri_read(offer, next_attempt, ReadPhase::Drop), Effect::Flush)
                    }
                    ReadOutcome::Bytes(_) | ReadOutcome::TimedOut | ReadOutcome::Error | ReadOutcome::TooLarge => {
                        if let Some(text_mime) = fallback_text
                            && can_deliver_drop(version, selected_action, sent_actions)
                        {
                            let next_attempt = seq.next();
                            *state = State::Dropping {
                                offer, version, source_actions, selected_action, sent_actions, surface, token, pos,
                                attempt: next_attempt, fallback_available: false,
                                kind: ReadKind::Text { encoding: text_mime.encoding, hover_emitted: false },
                            };
                            Effects::two(start_text_read(offer, text_mime.mime, next_attempt), Effect::Flush)
                        } else {
                            Effects::two(Effect::DestroyOffer(offer), Effect::Flush)
                        }
                    }
                },
                ReadKind::Text { encoding, hover_emitted } => {
                    let text = match outcome {
                        ReadOutcome::Bytes(bytes) if can_deliver_drop(version, selected_action, sent_actions) => {
                            decode_drop_text(bytes, encoding)
                        }
                        _ => None,
                    };
                    if let Some(text) = text {
                        let mut effects = Effects::one(Effect::EnqueueStep {
                            surface,
                            token,
                            step: FileStep::DropTextWith {
                                text,
                                at: pos,
                                mods: crate::Mods::default(),
                                allowed: effective_allowed(source_actions),
                                operation: (version >= 3).then(|| selected_action.to_drag_operation()).flatten(),
                            },
                        });
                        finish_or_destroy(state, &mut effects, offer, version, source_actions, selected_action, sent_actions, surface, token);
                        effects
                    } else {
                        let mut effects = Effects::none();
                        if hover_emitted {
                            effects.push(Effect::EnqueueStep { surface, token, step: FileStep::Leave });
                        }
                        effects.push(Effect::DestroyOffer(offer));
                        effects.push(Effect::Flush);
                        effects
                    }
                }
            },
            other => { *state = other; Effects::none() }
        },
        Event::UnregisterWindow { surface, token } => match std::mem::take(state) {
            State::Fetching { offer, serial, version, attempt, surface: s, token: t, .. } if s == surface && t == token => {
                // Reject rather than destroying mid-drag (wlroots cancels the source on mid-drag destroy).
                let mut effects = Effects::one(Effect::CancelRead(attempt));
                reject_offer(&mut effects, offer, serial, version);
                *state = State::Rejected { offer };
                effects
            }
            State::Deferred { offer, serial, version, surface: s, token: t, .. }
            | State::Hovering { offer, serial, version, surface: s, token: t, .. }
                if s == surface && t == token =>
            {
                let mut effects = Effects::none();
                reject_offer(&mut effects, offer, serial, version);
                *state = State::Rejected { offer };
                effects
            }
            State::Dropping { offer, attempt, surface: s, token: t, .. } if s == surface && t == token => {
                let mut effects = Effects::two(Effect::CancelRead(attempt), Effect::DestroyOffer(offer));
                effects.push(Effect::Flush);
                effects
            }
            State::AwaitingFinish { offer, surface: s, token: t, .. } if s == surface && t == token => {
                Effects::two(Effect::DestroyOffer(offer), Effect::Flush)
            }
            other => { *state = other; Effects::none() }
        },
        Event::Gone => {
            let mut effects = Effects::none();
            let old = std::mem::take(state);
            tear_down_active(&mut effects, old, false);
            effects
        }
    }
}

/// Registered Wayland window surfaces and their pending `FileStep` queues, keyed by `wl_surface`
/// object ID and guarded by a monotonic `WindowToken`.
#[derive(Default)]
pub(crate) struct WindowMap {
    next_token: u64,
    windows: HashMap<SurfaceId, WindowEntry>,
}

struct WindowEntry {
    token: WindowToken,
    steps: Vec<FileStep>,
}

impl WindowMap {
    /// Registers `surface` and returns its unique token. Replaces any stale entry for the same
    /// surface ID.
    pub(crate) fn register(&mut self, surface: SurfaceId) -> WindowToken {
        self.next_token = self.next_token.wrapping_add(1).max(1);
        let token = self.next_token;
        self.windows.insert(surface, WindowEntry { token, steps: Vec::new() });
        token
    }

    /// Removes `surface` only if its current token still matches `token`, so an older guard
    /// dropping late cannot remove a newer window reusing the same surface ID.
    pub(crate) fn unregister(&mut self, surface: SurfaceId, token: WindowToken) -> bool {
        if self.windows.get(&surface).is_some_and(|w| w.token == token) {
            self.windows.remove(&surface);
            true
        } else {
            false
        }
    }

    /// Returns the active token for `surface`, if registered.
    pub(crate) fn token(&self, surface: SurfaceId) -> Option<WindowToken> {
        self.windows.get(&surface).map(|w| w.token)
    }

    /// Appends `step` to `surface` if its token still matches, coalescing consecutive
    /// `FileStep::Move` events to keep only the latest point.
    pub(crate) fn push(&mut self, surface: SurfaceId, token: WindowToken, step: FileStep) -> bool {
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

    /// Drains pending `FileStep`s for `surface`.
    pub(crate) fn take(&mut self, surface: SurfaceId) -> Vec<FileStep> {
        self.windows.get_mut(&surface).map(|w| std::mem::take(&mut w.steps)).unwrap_or_default()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.windows.is_empty()
    }
}

pub(crate) use super::uri::parse_uri_list;
#[cfg(test)]
pub(crate) use crate::platform::wayland::pipe as pipe_read;
