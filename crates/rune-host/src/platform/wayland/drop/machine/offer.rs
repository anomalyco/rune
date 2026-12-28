//! External MIME-offer transitions for the Wayland `wl_data_device` drop state machine.
//! Kept in a sibling module so `machine.rs` stays under the 800-line file-size cap.

use std::borrow::Cow;

use rune_transfer::drag_out::{DragOperation, DragOperations};

use super::super::types::{
    DND_ACTION_COPY, DND_ACTION_NONE, DropInterest, HoverPayload, MAX_URI_LIST_BYTES, OfferId,
    OfferInfo, OpenOffer, ReadPhase, SelectedAction, SurfaceId, URI_LIST_MIME, WindowToken,
    effective_allowed, is_ask_drop, should_auto_finish, wayland_bit_from_operation,
};
use super::{ActiveOffer, Effect, Event, ReadOutcome, State};
use crate::el::DropReadError;
use crate::machine::{Effects, Seq};
use crate::window::FileStep;

pub(super) fn destroy_dropping(
    surface: SurfaceId,
    token: WindowToken,
    offer: OfferId,
    emit_leave: bool,
) -> Effects<Effect> {
    let mut effects = Effects::none();
    if emit_leave {
        effects.push(Effect::EnqueueStep { surface, token, step: FileStep::Leave });
    }
    effects.push(Effect::DestroyOffer(offer));
    effects.push(Effect::Flush);
    effects
}

pub(super) fn cancel_hover_preview(
    effects: &mut Effects<Effect>,
    active: &mut ActiveOffer,
    emit_cancel: bool,
) {
    if let Some((read_id, attempt)) = active.preview_read.take() {
        effects.push(Effect::CancelRead(attempt));
        if emit_cancel {
            effects.push(Effect::EnqueueStep {
                surface: active.surface,
                token: active.token,
                step: FileStep::DropReadResult {
                    read_id,
                    result: Err(DropReadError::Cancelled),
                },
            });
        }
    }
}

pub(super) fn destroy_hovering(active: &mut ActiveOffer) -> Effects<Effect> {
    let mut effects = Effects::none();
    cancel_hover_preview(&mut effects, active, true);
    effects.push(Effect::EnqueueStep {
        surface: active.surface,
        token: active.token,
        step: FileStep::Leave,
    });
    effects.push(Effect::DestroyOffer(active.offer));
    effects.push(Effect::Flush);
    effects
}

pub(super) fn complete_hover_preview_read(
    active: &mut ActiveOffer,
    outcome: ReadOutcome,
) -> Effects<Effect> {
    let Some((read_id, _)) = active.preview_read.take() else {
        return Effects::none();
    };
    Effects::one(Effect::EnqueueStep {
        surface: active.surface,
        token: active.token,
        step: FileStep::DropReadResult {
            read_id,
            result: DropReadError::from_pipe_outcome(Some(outcome)),
        },
    })
}

pub(super) fn reject_offer(effects: &mut Effects<Effect>, offer: OfferId, serial: u32, version: u32) {
    effects.push(Effect::AcceptOffer { offer, serial, mime: None });
    if version >= 3 {
        effects.push(Effect::SetActions {
            offer,
            actions: DND_ACTION_NONE,
            preferred: DND_ACTION_NONE,
        });
    }
    effects.push(Effect::Flush);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn finish_or_destroy(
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

/// Routes `wl_data_device.enter` into [`Event::Enter`] or [`Event::EnterForeign`].
///
/// Unregistered surfaces, and unmuted registered surfaces whose [`DropInterest`] does not match
/// the offer (such as a pure `text/uri-list` drag entering a text-only window, or any drag
/// entering a drag-out-only window or a window in its teardown grace period), route to
/// [`Event::EnterForeign`] so Rune never sends `accept` or `set_actions` on the offer.
#[doc(hidden)]
pub fn route_enter(
    serial: u32,
    surface: SurfaceId,
    pos: (f32, f32),
    registered: Option<(WindowToken, DropInterest)>,
    muted: bool,
    mut offer: Option<OfferInfo>,
) -> Event {
    match registered {
        None => Event::EnterForeign { offer: offer.map(|o| o.id) },
        Some((token, interest)) => {
            if !muted && offer.as_ref().is_some_and(|o| !interest.accepts_offer(o)) {
                Event::EnterForeign { offer: offer.map(|o| o.id) }
            } else {
                if !muted && let Some(info) = offer.as_mut() {
                    if interest.mimes {
                        info.wants_mimes = true;
                        if !interest.files {
                            // No file target mounted: avoid any eager hover `text/uri-list` read
                            // while keeping `text/uri-list` inside `info.mimes` for raw reads.
                            info.has_uri_list = false;
                            info.promised_hover_paths = None;
                        }
                    } else if !interest.files
                        && interest.text
                        && info.promised_hover_paths.is_some()
                        && info.text_mime.is_some()
                    {
                        info.has_uri_list = false;
                        info.promised_hover_paths = None;
                    }
                }
                let (x, y) = pos;
                Event::Enter { serial, surface, target: (!muted).then_some(token), x, y, offer }
            }
        }
    }
}

pub(super) fn enter_mime_offer(
    state: &mut State,
    effects: &mut Effects<Effect>,
    mut active: Box<ActiveOffer>,
) {
    let mimes = std::mem::take(&mut active.offer_mimes);
    let first = mimes.first().cloned().unwrap_or_default();
    effects.push(Effect::AcceptOffer {
        offer: active.offer,
        serial: active.serial,
        mime: Some(Cow::Owned(first)),
    });
    if active.version >= 3 {
        effects.push(Effect::SetActions {
            offer: active.offer,
            actions: DND_ACTION_COPY,
            preferred: DND_ACTION_COPY,
        });
    }
    effects.push(Effect::EnqueueStep {
        surface: active.surface,
        token: active.token,
        step: FileStep::EnterOfferWith {
            mimes: mimes.clone(),
            at: active.pos,
            mods: crate::Mods::default(),
            allowed: effective_allowed(active.source_actions),
            operation: active.selected_action.to_drag_operation(),
        },
    });
    effects.push(Effect::Flush);
    *state = State::Hovering { active, payload: HoverPayload::Offer(mimes) };
}

pub(super) fn fallback_hover_mime_offer(
    state: &mut State,
    mut active: Box<ActiveOffer>,
    outcome: ReadOutcome,
) -> Effects<Effect> {
    if let ReadOutcome::Bytes(bytes) = outcome
        && !bytes.is_empty()
    {
        active.cached_uri_list = Some(bytes);
    }
    active.sent_accepted = true;
    let mimes = std::mem::take(&mut active.offer_mimes);
    let first = mimes.first().cloned().unwrap_or_default();
    let mut effects = Effects::one(Effect::AcceptOffer {
        offer: active.offer,
        serial: active.serial,
        mime: Some(Cow::Owned(first)),
    });
    effects.push(Effect::EnqueueStep {
        surface: active.surface,
        token: active.token,
        step: FileStep::EnterOfferWith {
            mimes: mimes.clone(),
            at: active.pos,
            mods: crate::Mods::default(),
            allowed: effective_allowed(active.source_actions),
            operation: active.selected_action.to_drag_operation(),
        },
    });
    effects.push(Effect::Flush);
    *state = State::Hovering { active, payload: HoverPayload::Offer(mimes) };
    effects
}

pub(super) fn deliver_mime_offer_drop(
    state: &mut State,
    mut active: ActiveOffer,
    mimes: Vec<String>,
) -> Effects<Effect> {
    let mut effects = Effects::none();
    cancel_hover_preview(&mut effects, &mut active, true);
    let ActiveOffer {
        offer,
        version,
        source_actions,
        selected_action,
        surface,
        token,
        pos,
        ..
    } = active;
    effects.push(Effect::EnqueueStep {
        surface,
        token,
        step: FileStep::DropOfferWith {
            mimes: mimes.clone(),
            at: pos,
            mods: crate::Mods::default(),
            allowed: effective_allowed(source_actions),
            operation: (version >= 3).then(|| selected_action.to_drag_operation()).flatten(),
        },
    });
    *state = State::OpenOffer(Box::new(OpenOffer {
        offer,
        version,
        source_actions,
        selected_action,
        surface,
        token,
        mimes,
        active_read: None,
    }));
    effects
}

pub(super) fn tear_down_open_offer(
    effects: &mut Effects<Effect>,
    mut open: OpenOffer,
    emit_cancel: bool,
) {
    if let Some((read_id, attempt)) = open.active_read.take() {
        effects.push(Effect::CancelRead(attempt));
        if emit_cancel {
            effects.push(Effect::EnqueueStep {
                surface: open.surface,
                token: open.token,
                step: FileStep::DropReadResult {
                    read_id,
                    result: Err(DropReadError::Cancelled),
                },
            });
        }
    }
    effects.push(Effect::DestroyOffer(open.offer));
    effects.push(Effect::Flush);
}

pub(super) fn read_open_offer(
    seq: &mut Seq,
    state: &mut State,
    surface: SurfaceId,
    token: WindowToken,
    read_id: u64,
    mime: String,
    max_bytes: usize,
) -> Effects<Effect> {
    let unavailable = || {
        Effects::one(Effect::EnqueueStep {
            surface,
            token,
            step: FileStep::DropReadResult { read_id, result: Err(DropReadError::Unavailable) },
        })
    };
    match state {
        State::OpenOffer(open) if open.surface == surface && open.token == token => {
            let mut effects = Effects::none();
            if let Some((old_id, old_attempt)) = open.active_read.take() {
                effects.push(Effect::CancelRead(old_attempt));
                effects.push(Effect::EnqueueStep {
                    surface,
                    token,
                    step: FileStep::DropReadResult {
                        read_id: old_id,
                        result: Err(DropReadError::Cancelled),
                    },
                });
            }
            if mime.is_empty() || !open.mimes.iter().any(|m| m == &mime) {
                effects.push(Effect::EnqueueStep {
                    surface,
                    token,
                    step: FileStep::DropReadResult {
                        read_id,
                        result: Err(DropReadError::Unavailable),
                    },
                });
                return effects;
            }
            let attempt = seq.next();
            open.active_read = Some((read_id, attempt));
            effects.push(Effect::StartRead {
                offer: open.offer,
                mime: Cow::Owned(mime),
                max_bytes,
                attempt,
                phase: ReadPhase::Offer,
            });
            effects.push(Effect::Flush);
            effects
        }
        State::Hovering { active, payload: HoverPayload::Offer(mimes) }
            if active.surface == surface && active.token == token =>
        {
            let mut effects = Effects::none();
            cancel_hover_preview(&mut effects, active, true);
            // During hover, only bounded `text/uri-list` previews are permitted; never accept,
            // change actions on, or finish the offer.
            if mime != URI_LIST_MIME || !mimes.iter().any(|m| m == URI_LIST_MIME) {
                effects.push(Effect::EnqueueStep {
                    surface,
                    token,
                    step: FileStep::DropReadResult {
                        read_id,
                        result: Err(DropReadError::Unavailable),
                    },
                });
                return effects;
            }
            let max_bytes = max_bytes.min(MAX_URI_LIST_BYTES);
            if let Some(cached) = active.cached_uri_list.as_ref() {
                let result = if cached.len() <= max_bytes {
                    Ok(cached.clone())
                } else {
                    Err(DropReadError::TooLarge)
                };
                effects.push(Effect::EnqueueStep {
                    surface,
                    token,
                    step: FileStep::DropReadResult { read_id, result },
                });
                return effects;
            }
            let attempt = seq.next();
            active.preview_read = Some((read_id, attempt));
            effects.push(Effect::StartRead {
                offer: active.offer,
                mime: Cow::Borrowed(URI_LIST_MIME),
                max_bytes,
                attempt,
                phase: ReadPhase::OfferPreview,
            });
            effects.push(Effect::Flush);
            effects
        }
        _ => unavailable(),
    }
}

pub(super) fn cancel_open_offer_read(
    state: &mut State,
    surface: SurfaceId,
    token: WindowToken,
) -> Effects<Effect> {
    match state {
        State::OpenOffer(open) if open.surface == surface && open.token == token => {
            let Some((read_id, attempt)) = open.active_read.take() else {
                return Effects::none();
            };
            Effects::two(
                Effect::CancelRead(attempt),
                Effect::EnqueueStep {
                    surface,
                    token,
                    step: FileStep::DropReadResult {
                        read_id,
                        result: Err(DropReadError::Cancelled),
                    },
                },
            )
        }
        State::Hovering { active, payload: HoverPayload::Offer(_) }
            if active.surface == surface && active.token == token =>
        {
            let mut effects = Effects::none();
            cancel_hover_preview(&mut effects, active, true);
            effects
        }
        _ => Effects::none(),
    }
}

pub(super) fn complete_open_offer_read(
    open: &mut OpenOffer,
    attempt: crate::machine::Attempt,
    outcome: ReadOutcome,
) -> Effects<Effect> {
    if !open.active_read.is_some_and(|(_, a)| a == attempt) {
        return Effects::none();
    }
    let Some((read_id, _)) = open.active_read.take() else {
        return Effects::none();
    };
    Effects::one(Effect::EnqueueStep {
        surface: open.surface,
        token: open.token,
        step: FileStep::DropReadResult {
            read_id,
            result: DropReadError::from_pipe_outcome(Some(outcome)),
        },
    })
}

pub(super) fn finish_open_offer(
    mut open: OpenOffer,
    action: Option<DragOperation>,
) -> Effects<Effect> {
    let mut effects = Effects::none();
    if let Some((read_id, attempt)) = open.active_read.take() {
        effects.push(Effect::CancelRead(attempt));
        effects.push(Effect::EnqueueStep {
            surface: open.surface,
            token: open.token,
            step: FileStep::DropReadResult { read_id, result: Err(DropReadError::Cancelled) },
        });
    }
    let commit_bit = action
        .filter(|op| matches!(op, DragOperation::Copy | DragOperation::Move))
        .filter(|op| open.source_actions.is_none_or(|src| src.contains(*op)))
        .map(wayland_bit_from_operation)
        .filter(|&bit| bit != DND_ACTION_NONE);
    if open.version >= 3 && let Some(bit) = commit_bit {
        if open.selected_action == SelectedAction::Ask {
            effects.push(Effect::SetActions { offer: open.offer, actions: bit, preferred: bit });
            effects.push(Effect::FinishOffer(open.offer));
        } else if open.selected_action.is_final_action() {
            effects.push(Effect::FinishOffer(open.offer));
        }
    }
    effects.push(Effect::DestroyOffer(open.offer));
    effects.push(Effect::Flush);
    effects
}
