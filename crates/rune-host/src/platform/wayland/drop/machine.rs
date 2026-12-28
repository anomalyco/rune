//! Pure state machine, RFC 2483 `text/uri-list` parser, surface routing table, and bounded
//! pipe-read loop for native Wayland file drops (`wl_data_device` / `wl_data_offer`).
//!
//! Kept cross-platform so every transition, URI edge case, timeout/size bound, and multi-window
//! routing rule runs unit tests headless on every host without a Wayland compositor.

use std::borrow::Cow;

use super::text::{TextMime, decode_drop_text};
#[doc(hidden)] pub use super::text::MAX_TEXT_DROP_BYTES;
#[doc(hidden)] pub use super::types::{
    DND_ACTION_ASK, DND_ACTION_COPY, DND_ACTION_MOVE, DND_ACTION_NONE, DropInterest, HoverPayload,
    MAX_URI_LIST_BYTES, OFFER_PREVIEW_IDLE_TIMEOUT, OFFER_READ_IDLE_TIMEOUT, OfferId, OfferInfo, OfferSet, OpenOffer, ReadKind, ReadPhase, SelectedAction,
    SurfaceId, URI_LIST_MIME, WindowMap, WindowToken, drag_operations_from_wayland_mask,
    wayland_actions_from_feedback, wayland_bit_from_operation,
};
use super::types::{can_deliver_drop, effective_allowed, normalize_feedback};

mod offer;
#[doc(hidden)] pub use offer::route_enter;
use offer::{destroy_dropping, finish_or_destroy, reject_offer};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use super::types::{
    DROP_READ_TIMEOUT, ENTER_READ_TIMEOUT, MAX_PENDING_OFFERS, PROMISED_DROP_READ_TIMEOUT,
    PROMISED_FEEDBACK_TIMEOUT, wayland_mask_from_drag_operations,
};
use rune_transfer::drag_out::{DragOperation, DragOperations};
use crate::machine::{Attempt, Effects, Seq};
use crate::window::FileStep;

#[doc(hidden)] pub use crate::platform::wayland::pipe::ReadOutcome;

/// Shared metadata carried by active drag-and-drop states (`Fetching`, `Deferred`, `Hovering`,
/// `Dropping`) and moved across transitions without reallocation so idle/rejected/foreign states
/// stay compact.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct ActiveOffer {
    #[doc(hidden)] pub offer: OfferId,
    #[doc(hidden)] pub serial: u32,
    #[doc(hidden)] pub version: u32,
    #[doc(hidden)] pub source_actions: Option<DragOperations>,
    #[doc(hidden)] pub selected_action: SelectedAction,
    #[doc(hidden)] pub sent_accepted: bool,
    #[doc(hidden)] pub sent_actions: u32,
    #[doc(hidden)] pub sent_preferred: u32,
    #[doc(hidden)] pub surface: SurfaceId,
    #[doc(hidden)] pub token: WindowToken,
    #[doc(hidden)] pub pos: (f32, f32),
    /// Starts at 1 on `Enter` and increments on each promised-drag `Motion` to a new position.
    #[doc(hidden)] pub position_gen: u64,
    /// Advertised MIME types retained when the target surface mounts `El::on_drop_offer`.
    #[doc(hidden)] pub offer_mimes: Vec<String>,
    #[doc(hidden)] pub preview_read: Option<(u64, Attempt)>,
    #[doc(hidden)] pub cached_uri_list: Option<Vec<u8>>,
}

/// Active drag-and-drop mode on one `wl_data_device`.
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum State {
    /// No drag is over any window owned by this controller.
    #[default]
    Idle,
    /// An offer arrived on an owned surface without supported MIMEs (or muted by an outgoing
    /// `!within_app` drag); explicitly rejected and kept alive until `leave` or replacement.
    Rejected { offer: OfferId },
    /// An offer arrived on a surface not owned by this `wl_data_device` (e.g. a layer-shell
    /// overlay or sibling device on the same connection). Never send `accept` or `set_actions`;
    /// destroy on pre-drop `leave`, or keep past `drop` and its immediate post-drop `leave` until
    /// the next `enter` or teardown so wlroots does not cancel the owning device's transfer.
    Foreign { offer: OfferId, dropped: bool },
    /// Accepted `text/uri-list` on `enter` and eagerly reading the pipe on a background worker.
    Fetching {
        active: Box<ActiveOffer>,
        attempt: Attempt,
        fallback_text: Option<TextMime>,
    },
    /// Enter-time read yielded no bytes (empty, timed out, or errored); keeping the offer accepted
    /// so a source that defers writes until `drop` gets one post-drop fallback `receive`.
    Deferred {
        active: Box<ActiveOffer>,
        fallback_text: Option<TextMime>,
    },
    /// Hovering with either resolved local paths (`FileStep::EnterWith`) or an accepted plain-text
    /// MIME (`FileStep::EnterTextWith`, whose pipe is read on `drop`).
    Hovering {
        active: Box<ActiveOffer>,
        payload: HoverPayload,
    },
    /// `wl_data_device.drop` arrived for a promised drag before the host's first `SetFeedback`.
    AwaitingPromisedFeedback { active: Box<ActiveOffer>, attempt: Attempt, fallback_text: Option<Box<TextMime>> },
    /// `wl_data_device.drop` arrived while waiting for a pipe read (either the in-flight enter
    /// read, a post-drop fallback, or a plain-text drop read). Ignores immediate post-drop `leave`.
    Dropping {
        active: Box<ActiveOffer>,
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
    /// An external MIME-offer drop was delivered; the offer stays alive for one or more bounded
    /// `ReadOffer` transfers until `FinishAsk` (or replacement / window close / seat removal).
    OpenOffer(Box<OpenOffer>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<State>() <= 56);

/// Events stepping one `wl_data_device`'s drag state machine.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub enum Event {
    /// `wl_data_device.enter` for a surface owned by this device at logical surface-local `(x, y)`.
    /// `target` is `Some(token)` when drops may be accepted, or `None` to reject explicitly on an
    /// owned surface (e.g. muted outgoing `!within_app` drag or disabled overlay input). Use
    /// [`Self::EnterForeign`] for surfaces not owned by this device.
    Enter {
        serial: u32,
        surface: SurfaceId,
        target: Option<WindowToken>,
        x: f32,
        y: f32,
        offer: Option<OfferInfo>,
    },
    /// `wl_data_device.enter` for a surface not owned by this device (e.g. a layer-shell overlay
    /// or sibling surface managed by another `wl_data_device` on the same connection).
    EnterForeign { offer: Option<OfferId> },
    /// `wl_data_device.motion` at logical surface-local `(x, y)`.
    Motion { x: f32, y: f32 },
    /// `wl_data_device.leave`.
    Leave,
    /// `wl_data_device.drop`.
    Drop,
    /// `wl_data_offer.source_actions` reported the drag source's offered actions (v3+).
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    OfferSourceActions { offer: OfferId, actions: DragOperations },
    /// `wl_data_offer.action` reported the currently selected DnD action (v3+).
    OfferAction { offer: OfferId, action: SelectedAction },
    /// Target updated its hovered `DropFeedback`, synced to `accept` and `set_actions`.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    SetFeedback { surface: SurfaceId, token: WindowToken, accepted: bool, actions: u32, preferred: u32, position_gen: u64 },
    /// `PROMISED_FEEDBACK_TIMEOUT` elapsed while waiting in `AwaitingPromisedFeedback`.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    FeedbackTimeout { attempt: Attempt },
    /// App resolved a pending `Ask` drop via `Tx::finish_drop(id, action)`.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    FinishAsk { surface: SurfaceId, token: WindowToken, action: Option<DragOperation> },
    /// App requested a bounded, idle-timed read of `mime` on an open MIME-offer drop.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    ReadOffer { surface: SurfaceId, token: WindowToken, read_id: u64, mime: String, max_bytes: usize },
    /// App cancelled any in-flight `ReadOffer` on an open MIME-offer drop.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    CancelOfferRead { surface: SurfaceId, token: WindowToken },
    /// Background pipe worker finished reading for `attempt`.
    ReadComplete { attempt: Attempt, outcome: ReadOutcome },
    /// A registered window's `DropTarget` was dropped.
    UnregisterWindow { surface: SurfaceId, token: WindowToken },
    /// The seat was removed or the controller is tearing down.
    Gone,
}

/// Wire requests, worker actions, and host `FileStep`s produced by one transition, in order.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub enum Effect {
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

fn start_uri_read(offer: OfferId, attempt: Attempt, phase: ReadPhase) -> Effect {
    Effect::StartRead { offer, mime: Cow::Borrowed(URI_LIST_MIME), max_bytes: MAX_URI_LIST_BYTES, attempt, phase }
}

fn start_text_read(offer: OfferId, mime: String, attempt: Attempt) -> Effect {
    Effect::StartRead { offer, mime: Cow::Owned(mime), max_bytes: MAX_TEXT_DROP_BYTES, attempt, phase: ReadPhase::Drop }
}

fn begin_promised_drop(seq: &mut Seq, state: &mut State, active: Box<ActiveOffer>, fallback_text: Option<Box<TextMime>>) -> Effects<Effect> {
    let (offer, attempt) = (active.offer, seq.next());
    *state = State::Dropping { active, attempt, fallback_available: false, kind: ReadKind::UriList { fallback_text, hover_emitted: true } };
    Effects::two(start_uri_read(offer, attempt, ReadPhase::PromisedDrop), Effect::Flush)
}

fn begin_text_fallback(seq: &mut Seq, state: &mut State, active: Box<ActiveOffer>, text_mime: Box<TextMime>, hover_emitted: bool) -> Effects<Effect> {
    let (offer, next_attempt) = (active.offer, seq.next());
    let TextMime { mime, encoding, .. } = *text_mime;
    *state = State::Dropping { active, attempt: next_attempt, fallback_available: false, kind: ReadKind::Text { encoding, hover_emitted } };
    Effects::two(start_text_read(offer, mime, next_attempt), Effect::Flush)
}

fn tear_down_active(effects: &mut Effects<Effect>, old: State, emit_leave: bool) {
    match old {
        State::Idle => {}
        State::OpenOffer(open) => offer::tear_down_open_offer(effects, *open, emit_leave),
        State::Rejected { offer } | State::Foreign { offer, .. } | State::AwaitingFinish { offer, .. } => {
            effects.push(Effect::DestroyOffer(offer));
            effects.push(Effect::Flush);
        }
        State::Deferred { active, .. } => {
            effects.push(Effect::DestroyOffer(active.offer));
            effects.push(Effect::Flush);
        }
        State::Fetching { active, attempt, .. } => {
            effects.push(Effect::CancelRead(attempt));
            effects.push(Effect::DestroyOffer(active.offer));
            effects.push(Effect::Flush);
        }
        State::Dropping { active, attempt, kind, .. } => {
            let hover_emitted = match kind {
                ReadKind::UriList { hover_emitted, .. } | ReadKind::Text { hover_emitted, .. } => hover_emitted,
            };
            if emit_leave && hover_emitted {
                effects.push(Effect::EnqueueStep { surface: active.surface, token: active.token, step: FileStep::Leave });
            }
            effects.push(Effect::CancelRead(attempt));
            effects.push(Effect::DestroyOffer(active.offer));
            effects.push(Effect::Flush);
        }
        State::Hovering { mut active, .. } | State::AwaitingPromisedFeedback { mut active, .. } => {
            offer::cancel_hover_preview(effects, &mut active, emit_leave);
            if emit_leave {
                effects.push(Effect::EnqueueStep { surface: active.surface, token: active.token, step: FileStep::Leave });
            }
            effects.push(Effect::DestroyOffer(active.offer));
            effects.push(Effect::Flush);
        }
    }
}

/// Advances `state` by `event` and returns the ordered effects to execute.
#[doc(hidden)] pub fn step(seq: &mut Seq, state: &mut State, event: Event) -> Effects<Effect> {
    match event {
        Event::EnterForeign { offer } => {
            let mut effects = Effects::none();
            let old = std::mem::take(state);
            tear_down_active(&mut effects, old, true);
            if let Some(offer) = offer {
                *state = State::Foreign { offer, dropped: false };
            }
            effects
        }
        Event::Enter { serial, surface, target, x, y, offer } => {
            let mut effects = Effects::none();
            let old = std::mem::take(state);
            tear_down_active(&mut effects, old, true);
            let Some(info) = offer else { return effects; };
            let has_offer_mimes = info.wants_mimes && !info.mimes.is_empty();
            let Some(token) = target.filter(|_| info.has_uri_list || has_offer_mimes || info.text_mime.is_some()) else {
                reject_offer(&mut effects, info.id, serial, info.version);
                *state = State::Rejected { offer: info.id };
                return effects;
            };
            let active = Box::new(ActiveOffer {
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
                position_gen: 1,
                offer_mimes: if has_offer_mimes { info.mimes } else { Vec::new() },
                preview_read: None,
                cached_uri_list: None,
            });
            if info.has_uri_list {
                effects.push(Effect::AcceptOffer { offer: info.id, serial, mime: Some(Cow::Borrowed(URI_LIST_MIME)) });
                if info.version >= 3 {
                    effects.push(Effect::SetActions { offer: info.id, actions: DND_ACTION_COPY, preferred: DND_ACTION_COPY });
                }
                if let Some(paths) = info.promised_hover_paths.filter(|p| !p.is_empty()) {
                    effects.push(Effect::EnqueueStep {
                        surface,
                        token,
                        step: FileStep::EnterWith {
                            paths,
                            at: (x, y),
                            mods: crate::Mods::default(),
                            allowed: effective_allowed(info.source_actions),
                            operation: info.selected_action.to_drag_operation(),
                        },
                    });
                    effects.push(Effect::Flush);
                    *state = State::Hovering {
                        active,
                        payload: HoverPayload::Promised { fallback_text: info.text_mime.map(Box::new), feedback_ready: false },
                    };
                } else {
                    let attempt = seq.next();
                    effects.push(start_uri_read(info.id, attempt, ReadPhase::Enter));
                    effects.push(Effect::Flush);
                    *state = State::Fetching { active, attempt, fallback_text: info.text_mime };
                }
            } else if has_offer_mimes {
                offer::enter_mime_offer(state, &mut effects, active);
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
                *state = State::Hovering { active, payload: HoverPayload::Text(text_mime) };
            }
            effects
        }
        Event::Motion { x, y } => match state {
            State::Fetching { active, .. } | State::Deferred { active, .. } => { active.pos = (x, y); Effects::none() }
            State::Hovering { active, payload } => {
                let moved = active.pos != (x, y);
                active.pos = (x, y);
                if moved && let HoverPayload::Promised { feedback_ready, .. } = payload {
                    *feedback_ready = false;
                    active.position_gen = active.position_gen.wrapping_add(1).max(1);
                }
                Effects::one(Effect::EnqueueStep {
                    surface: active.surface,
                    token: active.token,
                    step: FileStep::MoveWith {
                        at: (x, y),
                        mods: crate::Mods::default(),
                        allowed: effective_allowed(active.source_actions),
                        operation: active.selected_action.to_drag_operation(),
                    },
                })
            }
            State::Idle | State::Rejected { .. } | State::Foreign { .. } | State::AwaitingPromisedFeedback { .. } | State::Dropping { .. } | State::AwaitingFinish { .. } | State::OpenOffer(_) => Effects::none(),
        },
        Event::Leave => match state {
            // Compositors may send `leave` immediately after `drop`; keep waiting for promised
            // feedback / read / Ask finish, and keep a dropped foreign offer alive for wlroots.
            State::Idle | State::Foreign { dropped: true, .. } | State::AwaitingPromisedFeedback { .. } | State::Dropping { .. } | State::AwaitingFinish { .. } | State::OpenOffer(_) => Effects::none(),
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
            State::Foreign { offer, .. } => {
                *state = State::Foreign { offer, dropped: true };
                Effects::none()
            }
            State::Hovering { mut active, payload } => {
                if !active.sent_accepted || !can_deliver_drop(active.version, active.selected_action, active.sent_actions) {
                    return offer::destroy_hovering(&mut active);
                }
                match payload {
                    HoverPayload::Files(paths) => {
                        let ActiveOffer { offer, version, source_actions, selected_action, sent_actions, surface, token, pos, .. } = *active;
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
                        let (offer, attempt) = (active.offer, seq.next());
                        *state = State::Dropping {
                            active,
                            attempt,
                            fallback_available: false,
                            kind: ReadKind::Text { encoding: text_mime.encoding, hover_emitted: true },
                        };
                        Effects::two(start_text_read(offer, text_mime.mime, attempt), Effect::Flush)
                    }
                    HoverPayload::Promised { fallback_text, feedback_ready: false } => {
                        *state = State::AwaitingPromisedFeedback { active, attempt: seq.next(), fallback_text };
                        Effects::none()
                    }
                    HoverPayload::Promised { fallback_text, feedback_ready: true } => {
                        begin_promised_drop(seq, state, active, fallback_text)
                    }
                    HoverPayload::Offer(mimes) => offer::deliver_mime_offer_drop(state, *active, mimes),
                }
            }
            State::Fetching { active, attempt, fallback_text } => {
                if !active.sent_accepted || !can_deliver_drop(active.version, active.selected_action, active.sent_actions) {
                    let mut effects = Effects::two(Effect::CancelRead(attempt), Effect::DestroyOffer(active.offer));
                    effects.push(Effect::Flush);
                    return effects;
                }
                *state = State::Dropping {
                    active,
                    attempt,
                    fallback_available: true,
                    kind: ReadKind::UriList { fallback_text: fallback_text.map(Box::new), hover_emitted: false },
                };
                Effects::none()
            }
            State::Deferred { active, fallback_text } => {
                if !active.sent_accepted || !can_deliver_drop(active.version, active.selected_action, active.sent_actions) {
                    return Effects::two(Effect::DestroyOffer(active.offer), Effect::Flush);
                }
                let (offer, attempt) = (active.offer, seq.next());
                *state = State::Dropping {
                    active,
                    attempt,
                    fallback_available: false,
                    kind: ReadKind::UriList { fallback_text: fallback_text.map(Box::new), hover_emitted: false },
                };
                Effects::two(start_uri_read(offer, attempt, ReadPhase::Drop), Effect::Flush)
            }
            other @ (State::AwaitingPromisedFeedback { .. } | State::Dropping { .. } | State::AwaitingFinish { .. } | State::OpenOffer(_)) => { *state = other; Effects::none() }
        },
        Event::OfferSourceActions { offer, actions } => match state {
            State::Hovering { active, .. } if active.offer == offer => {
                if active.source_actions == Some(actions) { return Effects::none(); }
                active.source_actions = Some(actions);
                Effects::one(Effect::EnqueueStep {
                    surface: active.surface,
                    token: active.token,
                    step: FileStep::MoveWith { at: active.pos, mods: crate::Mods::default(), allowed: actions, operation: active.selected_action.to_drag_operation() },
                })
            }
            State::Fetching { active, .. }
            | State::Deferred { active, .. }
            | State::AwaitingPromisedFeedback { active, .. }
            | State::Dropping { active, .. }
                if active.offer == offer =>
            {
                active.source_actions = Some(actions);
                Effects::none()
            }
            State::AwaitingFinish { offer: id, source_actions, .. } if *id == offer => {
                *source_actions = Some(actions);
                Effects::none()
            }
            State::OpenOffer(open) if open.offer == offer => {
                open.source_actions = Some(actions);
                Effects::none()
            }
            _ => Effects::none(),
        },
        Event::OfferAction { offer, action } => match state {
            State::Hovering { active, .. } if active.offer == offer => {
                if active.selected_action == action { return Effects::none(); }
                active.selected_action = action;
                Effects::one(Effect::EnqueueStep {
                    surface: active.surface,
                    token: active.token,
                    step: FileStep::MoveWith {
                        at: active.pos,
                        mods: crate::Mods::default(),
                        allowed: effective_allowed(active.source_actions),
                        operation: action.to_drag_operation(),
                    },
                })
            }
            State::Fetching { active, .. }
            | State::Deferred { active, .. }
            | State::AwaitingPromisedFeedback { active, .. }
            | State::Dropping { active, .. }
                if active.offer == offer =>
            {
                active.selected_action = action;
                Effects::none()
            }
            State::OpenOffer(open) if open.offer == offer => {
                open.selected_action = action;
                Effects::none()
            }
            _ => Effects::none(),
        },
        Event::SetFeedback { surface, token, accepted, actions, preferred, position_gen } => match state {
            State::Hovering { active, payload } if active.surface == surface && active.token == token => {
                if let HoverPayload::Promised { feedback_ready, .. } = payload {
                    if position_gen < active.position_gen { return Effects::none(); }
                    *feedback_ready = true;
                }
                let (accepted, actions, preferred) = normalize_feedback(active.version, accepted, actions, preferred);
                let mut effects = Effects::none();
                if accepted != active.sent_accepted {
                    active.sent_accepted = accepted;
                    effects.push(Effect::AcceptOffer { offer: active.offer, serial: active.serial, mime: accepted.then(|| payload.accepted_mime()) });
                }
                if active.version >= 3 && (actions != active.sent_actions || preferred != active.sent_preferred) {
                    active.sent_actions = actions;
                    active.sent_preferred = preferred;
                    effects.push(Effect::SetActions { offer: active.offer, actions, preferred });
                }
                if !effects.is_empty() { effects.push(Effect::Flush); }
                effects
            }
            State::AwaitingPromisedFeedback { active, .. }
                if active.surface == surface && active.token == token && position_gen >= active.position_gen =>
            {
                let State::AwaitingPromisedFeedback { mut active, fallback_text, .. } = std::mem::take(state) else { unreachable!() };
                let (accepted, actions, preferred) = normalize_feedback(active.version, accepted, actions, preferred);
                active.sent_accepted = accepted;
                if active.version >= 3 {
                    active.sent_actions = actions;
                    active.sent_preferred = preferred;
                }
                if accepted && can_deliver_drop(active.version, active.selected_action, active.sent_actions) {
                    begin_promised_drop(seq, state, active, fallback_text)
                } else {
                    destroy_dropping(active.surface, active.token, active.offer, true)
                }
            }
            _ => Effects::none(),
        },
        Event::FeedbackTimeout { attempt } => match std::mem::take(state) {
            State::AwaitingPromisedFeedback { active, attempt: armed, .. } if armed == attempt => {
                destroy_dropping(active.surface, active.token, active.offer, true)
            }
            other => { *state = other; Effects::none() }
        },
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
            State::OpenOffer(open) if open.surface == surface && open.token == token => {
                offer::finish_open_offer(*open, action)
            }
            other => { *state = other; Effects::none() }
        },
        Event::ReadOffer { surface, token, read_id, mime, max_bytes } => {
            offer::read_open_offer(seq, state, surface, token, read_id, mime, max_bytes)
        }
        Event::CancelOfferRead { surface, token } => {
            offer::cancel_open_offer_read(state, surface, token)
        }
        Event::ReadComplete { attempt, outcome } => match std::mem::take(state) {
            State::Fetching { mut active, attempt: active_attempt, fallback_text } if active_attempt == attempt => {
                let paths = match &outcome {
                    ReadOutcome::Bytes(bytes) if !bytes.is_empty() => Some(parse_uri_list(bytes)),
                    ReadOutcome::TooLarge => Some(Vec::new()),
                    ReadOutcome::Bytes(_) | ReadOutcome::TimedOut | ReadOutcome::Error => None,
                };
                match (paths, fallback_text) {
                    (Some(paths), _) if !paths.is_empty() => {
                        let (surface, token, pos, source_actions, selected_action) =
                            (active.surface, active.token, active.pos, active.source_actions, active.selected_action);
                        *state = State::Hovering { active, payload: HoverPayload::Files(paths.clone()) };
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
                    (Some(_), _) if !active.offer_mimes.is_empty() => {
                        offer::fallback_hover_mime_offer(state, active, outcome)
                    }
                    (Some(_), Some(text_mime)) => {
                        active.sent_accepted = true;
                        let (offer, serial, surface, token, pos, source_actions, selected_action) =
                            (active.offer, active.serial, active.surface, active.token, active.pos, active.source_actions, active.selected_action);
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
                        *state = State::Hovering { active, payload: HoverPayload::Text(text_mime) };
                        effects
                    }
                    (Some(_), None) => {
                        let mut effects = Effects::none();
                        reject_offer(&mut effects, active.offer, active.serial, active.version);
                        *state = State::Rejected { offer: active.offer };
                        effects
                    }
                    (None, fallback_text) => {
                        *state = State::Deferred { active, fallback_text };
                        Effects::none()
                    }
                }
            }
            State::Dropping { active, attempt: active_attempt, fallback_available, kind } if active_attempt == attempt => {
                let (offer, version, source_actions, selected_action, sent_actions, surface, token, pos) = (
                    active.offer,
                    active.version,
                    active.source_actions,
                    active.selected_action,
                    active.sent_actions,
                    active.surface,
                    active.token,
                    active.pos,
                );
                match kind {
                    ReadKind::UriList { fallback_text, hover_emitted } => match outcome {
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
                            } else if !active.offer_mimes.is_empty() && can_deliver_drop(version, selected_action, sent_actions) {
                                let mut active = *active;
                                let mimes = std::mem::take(&mut active.offer_mimes);
                                offer::deliver_mime_offer_drop(state, active, mimes)
                            } else if let Some(text_mime) = fallback_text && can_deliver_drop(version, selected_action, sent_actions) {
                                begin_text_fallback(seq, state, active, text_mime, hover_emitted)
                            } else {
                                destroy_dropping(surface, token, offer, hover_emitted)
                            }
                        }
                        ReadOutcome::Bytes(_) | ReadOutcome::TimedOut | ReadOutcome::Error
                            if fallback_available && can_deliver_drop(version, selected_action, sent_actions) =>
                        {
                            let next_attempt = seq.next();
                            *state = State::Dropping { active, attempt: next_attempt, fallback_available: false, kind: ReadKind::UriList { fallback_text, hover_emitted } };
                            Effects::two(start_uri_read(offer, next_attempt, ReadPhase::Drop), Effect::Flush)
                        }
                        ReadOutcome::Bytes(_) | ReadOutcome::TimedOut | ReadOutcome::Error | ReadOutcome::TooLarge => {
                            if !active.offer_mimes.is_empty() && can_deliver_drop(version, selected_action, sent_actions) {
                                let mut active = *active;
                                let mimes = std::mem::take(&mut active.offer_mimes);
                                offer::deliver_mime_offer_drop(state, active, mimes)
                            } else if let Some(text_mime) = fallback_text && can_deliver_drop(version, selected_action, sent_actions) {
                                begin_text_fallback(seq, state, active, text_mime, hover_emitted)
                            } else {
                                destroy_dropping(surface, token, offer, hover_emitted)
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
                            destroy_dropping(surface, token, offer, hover_emitted)
                        }
                    }
                }
            }
            State::Hovering { mut active, payload } if active.preview_read.is_some_and(|(_, a)| a == attempt) => {
                let effects = offer::complete_hover_preview_read(&mut active, outcome);
                *state = State::Hovering { active, payload };
                effects
            }
            State::OpenOffer(mut open) => {
                let effects = offer::complete_open_offer_read(&mut open, attempt, outcome);
                *state = State::OpenOffer(open);
                effects
            }
            other => { *state = other; Effects::none() }
        },
        Event::UnregisterWindow { surface, token } => match std::mem::take(state) {
            State::Fetching { active, attempt, .. } if active.surface == surface && active.token == token => {
                // Reject rather than destroying mid-drag (wlroots cancels the source on mid-drag destroy).
                let mut effects = Effects::one(Effect::CancelRead(attempt));
                reject_offer(&mut effects, active.offer, active.serial, active.version);
                *state = State::Rejected { offer: active.offer };
                effects
            }
            State::Deferred { mut active, .. } | State::Hovering { mut active, .. }
                if active.surface == surface && active.token == token =>
            {
                let mut effects = Effects::none();
                offer::cancel_hover_preview(&mut effects, &mut active, false);
                reject_offer(&mut effects, active.offer, active.serial, active.version);
                *state = State::Rejected { offer: active.offer };
                effects
            }
            State::Dropping { active, attempt, .. } if active.surface == surface && active.token == token => {
                let mut effects = Effects::two(Effect::CancelRead(attempt), Effect::DestroyOffer(active.offer));
                effects.push(Effect::Flush);
                effects
            }
            State::AwaitingPromisedFeedback { active, .. } if active.surface == surface && active.token == token => {
                Effects::two(Effect::DestroyOffer(active.offer), Effect::Flush)
            }
            State::AwaitingFinish { offer, surface: s, token: t, .. } if s == surface && t == token => {
                Effects::two(Effect::DestroyOffer(offer), Effect::Flush)
            }
            State::OpenOffer(open) if open.surface == surface && open.token == token => {
                let mut effects = Effects::none();
                offer::tear_down_open_offer(&mut effects, *open, false);
                effects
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

#[doc(hidden)] pub use super::uri::parse_uri_list;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use crate::platform::wayland::pipe as pipe_read;
