//! Pure state machine, RFC 2483 `text/uri-list` parser, surface routing table, and bounded
//! pipe-read loop for native Wayland file drops (`wl_data_device` / `wl_data_offer`).
//!
//! Kept cross-platform so every transition, URI edge case, timeout/size bound, and multi-window
//! routing rule runs unit tests headless on every host without a Wayland compositor.

use std::borrow::Cow;

use super::text::{TextMime, decode_drop_text};
pub(crate) use super::text::MAX_TEXT_DROP_BYTES;
pub(crate) use super::types::{
    DND_ACTION_ASK, DND_ACTION_COPY, DND_ACTION_MOVE, DND_ACTION_NONE, HoverPayload,
    MAX_URI_LIST_BYTES, OfferId, OfferInfo, OfferSet, ReadKind, ReadPhase, SelectedAction,
    SurfaceId, URI_LIST_MIME, WindowMap, WindowToken, drag_operations_from_wayland_mask,
    wayland_actions_from_feedback, wayland_bit_from_operation,
};
#[cfg(test)]
pub(crate) use super::types::{
    DROP_READ_TIMEOUT, ENTER_READ_TIMEOUT, MAX_PENDING_OFFERS, wayland_mask_from_drag_operations,
};
use crate::drag_out::{DragOperation, DragOperations};
use crate::machine::{Attempt, Effects, Seq};
use crate::window::FileStep;

pub(crate) use crate::platform::wayland::pipe::ReadOutcome;

/// Active drag-and-drop mode on one `wl_data_device`.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum State {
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
        State::Rejected { offer } | State::Foreign { offer, .. } | State::Deferred { offer, .. } | State::AwaitingFinish { offer, .. } => {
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
            State::Idle | State::Rejected { .. } | State::Foreign { .. } | State::Dropping { .. } | State::AwaitingFinish { .. } => Effects::none(),
        },
        Event::Leave => match state {
            // Compositors may send `leave` immediately after `drop`; keep waiting for read / Ask finish,
            // and keep a dropped foreign offer alive so wlroots does not cancel the sibling's transfer.
            State::Idle | State::Foreign { dropped: true, .. } | State::Dropping { .. } | State::AwaitingFinish { .. } => Effects::none(),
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

pub(crate) use super::uri::parse_uri_list;
#[cfg(test)]
pub(crate) use crate::platform::wayland::pipe as pipe_read;
