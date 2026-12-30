//! Cross-platform state machine bridging `rune::app_drag` across Wayland toplevel windows via a
//! private, process-scoped `wl_data_device` / `wl_data_source` MIME offer.
//!
//! Wayland withholds global window screen positions (`screen_at` returns `None`), so coordinate-
//! based cross-window hit-testing cannot route an active `app_drag` between two Wayland surfaces.
//! Starting a `wl_data_source` carrying an unguessable per-process/per-drag MIME token lets the
//! compositor route `enter`/`motion`/`leave`/`drop` with surface-local coordinates to whichever
//! registered Rune window lies under the pointer, with zero pipe I/O and zero extra threads:
//! the typed [`crate::DragPayload`] remains solely in the UI-thread `APP_DRAG` slot.

#![cfg_attr(
    not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))),
    allow(dead_code)
)]

use std::collections::hash_map::{Entry, RandomState};
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_core::fx::FxHashMap;

use super::machine::{
    DND_ACTION_COPY, DND_ACTION_MOVE, DND_ACTION_NONE, OfferId, SelectedAction, SurfaceId,
    WindowToken,
};
use rune_el::app_drag::AppDragId;
use rune_transfer::drag_out::DragOutcome;
use crate::machine::Effects;
use crate::platform::wayland::drag_source::machine::SourceAction;

/// Prefix for Rune's private in-process Wayland `app_drag` MIME types (RFC 2045 token chars only).
#[doc(hidden)] pub const APP_DRAG_MIME_PREFIX: &str = "application/x-rune-app-drag-";

/// Wayland DnD actions offered and accepted on the private `app_drag` channel (`copy | move`).
#[doc(hidden)] pub const APP_DRAG_ACTIONS: u32 = DND_ACTION_COPY | DND_ACTION_MOVE;

/// Preferred Wayland DnD action for private `app_drag` offers (`move`).
#[doc(hidden)] pub const APP_DRAG_PREFERRED_ACTION: u32 = DND_ACTION_MOVE;

/// Resolves the `wl_data_source.set_actions` bitmask for a v3+ `app_drag` session.
///
/// When dual `El::drag_out` offers are attached, preserves `external_actions` (so a copy-only item
/// never advertises `move` to external apps) whenever it intersects [`APP_DRAG_ACTIONS`];
/// otherwise adds `DND_ACTION_COPY` so Rune-to-Rune drops keep a valid action intersection.
#[inline]
#[doc(hidden)] pub const fn resolve_source_actions(external_actions: Option<u32>) -> u32 {
    match external_actions {
        Some(mask) if mask & APP_DRAG_ACTIONS != 0 => mask,
        Some(mask) => mask | DND_ACTION_COPY,
        None => APP_DRAG_ACTIONS,
    }
}

static NEXT_NONCE: AtomicU64 = AtomicU64::new(1);

/// Formats a deterministic private MIME type scoped to `(pid, nonce, drag_id)`.
#[doc(hidden)] pub fn private_mime(pid: u32, nonce: u64, drag_id: AppDragId) -> String {
    format!("{APP_DRAG_MIME_PREFIX}{pid:x}-{nonce:x}-{:x}", drag_id.raw())
}

/// Allocates a fresh process- and session-scoped private MIME type for `drag_id`.
#[doc(hidden)] pub fn next_private_mime(drag_id: AppDragId) -> String {
    let seq = NEXT_NONCE.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let nonce = RandomState::new().hash_one((&NEXT_NONCE as *const AtomicU64 as usize, pid, seq));
    private_mime(pid, nonce, drag_id)
}

/// One Wayland-delivered step of an active in-process `app_drag`, drained per window surface.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum AppDragStep {
    /// Active drag entered or moved over this window at surface-local logical coordinates.
    Hover { drag_id: AppDragId, at: (f32, f32) },
    /// Active drag left this window's surface.
    Leave { drag_id: AppDragId },
    /// Active drag was released over this window at surface-local logical coordinates.
    Drop { drag_id: AppDragId, at: (f32, f32) },
    /// Wayland source ended without a drop on any registered Rune window.
    /// `outside == true` reports `ReleasedOutside { screen: None }`; `false` reports `Cancelled`.
    End { drag_id: AppDragId, outside: bool },
    /// A dual-drag source's external `drag_out` offer was accepted and finished by an external
    /// client (not a registered Rune window).
    ExternalDrop { drag_id: AppDragId, outcome: DragOutcome },
}

/// Live incoming `wl_data_offer` matched to our active private `app_drag` MIME.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct ActiveOffer {
    #[doc(hidden)] pub seat: u32,
    #[doc(hidden)] pub offer: OfferId,
    #[doc(hidden)] pub version: u32,
    #[doc(hidden)] pub serial: u32,
    #[doc(hidden)] pub selected_action: SelectedAction,
    /// `Some((surface, token, pos))` while hovering a registered Rune content surface; `None`
    /// while rejected (unregistered surface such as a CSD subsurface, or after mid-drag window
    /// unregister so we avoid destroying the offer mid-drag on wlroots compositors).
    #[doc(hidden)] pub target: Option<(SurfaceId, WindowToken, (f32, f32))>,
}

/// Active outgoing private `wl_data_source` bridging one `AppDragId`.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct ActiveSession {
    #[doc(hidden)] pub drag_id: AppDragId,
    #[doc(hidden)] pub mime: String,
    #[doc(hidden)] pub seat: u32,
    #[doc(hidden)] pub origin_surface: SurfaceId,
    #[doc(hidden)] pub origin_token: WindowToken,
    #[doc(hidden)] pub manager_version: u32,
    /// `Some(offered_actions)` when dual `El::drag_out` MIME offers are advertised alongside the
    /// private in-process token; `None` for private-only `app_drag` sessions.
    #[doc(hidden)] pub external_actions: Option<u32>,
    /// Latest `wl_data_source.action` selected by the compositor (protocol v3+).
    #[doc(hidden)] pub source_action: SourceAction,
    /// True once a background writer serving an external dual-drag MIME offer failed.
    #[doc(hidden)] pub transfer_failed: bool,
    #[doc(hidden)] pub offer: Option<ActiveOffer>,
}

/// Post-drop v3+ session waiting for `wl_data_source.dnd_finished` (or `cancelled`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct DroppedSession {
    #[doc(hidden)] pub drag_id: AppDragId,
    #[doc(hidden)] pub origin_surface: SurfaceId,
    #[doc(hidden)] pub origin_token: WindowToken,
}

/// Explicit lifecycle state of one display's Wayland `app_drag` bridge.
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum State {
    #[default]
    Idle,
    Active(ActiveSession),
    Dropped(DroppedSession),
}

impl State {
    /// True while a private `app_drag` `wl_data_source` is actively dragging (not yet dropped).
    #[inline]
    #[doc(hidden)] pub fn is_active(&self) -> bool {
        matches!(self, Self::Active(_))
    }

    /// True if `mimes` advertises the exact private MIME of this controller's active `app_drag`.
    #[inline]
    #[doc(hidden)] pub fn matches_offer(&self, mimes: &[String]) -> bool {
        match self {
            Self::Active(s) => mimes.iter().any(|m| m == &s.mime),
            Self::Idle | Self::Dropped(_) => false,
        }
    }

    /// True if the bridge currently owns the active incoming `wl_data_offer` on `seat`.
    #[inline]
    #[doc(hidden)] pub fn owns_seat_offer(&self, seat: u32) -> bool {
        matches!(self, Self::Active(s) if s.offer.as_ref().is_some_and(|o| o.seat == seat))
    }

    /// True if the bridge currently owns incoming `offer`.
    #[inline]
    #[doc(hidden)] pub fn owns_offer(&self, offer: OfferId) -> bool {
        matches!(self, Self::Active(s) if s.offer.as_ref().is_some_and(|o| o.offer == offer))
    }

    /// True while a private `app_drag` `wl_data_source` originated on `surface` is actively
    /// dragging (not yet dropped or cancelled).
    #[inline]
    #[doc(hidden)] pub fn owns_active_origin(&self, surface: SurfaceId) -> bool {
        matches!(self, Self::Active(s) if s.origin_surface == surface)
    }

    /// True while an active private `app_drag` offer is currently hovering `surface`.
    #[inline]
    #[doc(hidden)] pub fn is_hovering_surface(&self, surface: SurfaceId) -> bool {
        matches!(
            self,
            Self::Active(s)
                if s.offer.as_ref().is_some_and(|o| o.target.is_some_and(|(id, _, _)| id == surface))
        )
    }

    /// Returns `(origin_surface, origin_token)` if `drag_id` matches the live or dropped session.
    #[inline]
    #[doc(hidden)] pub fn origin_for(&self, drag_id: AppDragId) -> Option<(SurfaceId, WindowToken)> {
        match self {
            Self::Active(s) if s.drag_id == drag_id => Some((s.origin_surface, s.origin_token)),
            Self::Dropped(d) if d.drag_id == drag_id => Some((d.origin_surface, d.origin_token)),
            _ => None,
        }
    }

    /// Active private MIME type (used by tests to inspect the negotiated wire token).
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn active_mime(&self) -> Option<&str> {
        match self {
            Self::Active(s) => Some(&s.mime),
            Self::Idle | Self::Dropped(_) => None,
        }
    }
}

/// Inputs stepping [`State`].
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub enum Event {
    /// Start a private `wl_data_source` drag for `drag_id`.
    Start {
        drag_id: AppDragId,
        mime: String,
        seat: u32,
        origin_surface: SurfaceId,
        origin_token: WindowToken,
        serial: u32,
        manager_version: u32,
        /// `Some(dnd_action_mask)` when dual `El::drag_out` MIME offers share this source.
        external_actions: Option<u32>,
    },
    /// Incoming `wl_data_device.enter` carrying our active private MIME.
    OfferEnter {
        seat: u32,
        offer: OfferId,
        version: u32,
        serial: u32,
        surface: SurfaceId,
        target: Option<WindowToken>,
        x: f32,
        y: f32,
        selected_action: SelectedAction,
    },
    /// Incoming `wl_data_device.motion` on `seat` while owning its offer.
    OfferMotion { seat: u32, x: f32, y: f32 },
    /// Incoming `wl_data_offer.action` update (protocol v3+).
    OfferAction { offer: OfferId, action: SelectedAction },
    /// Incoming `wl_data_device.leave` on `seat` while owning its offer.
    OfferLeave { seat: u32 },
    /// A non-`app_drag` offer entered `seat`, replacing any prior `app_drag` offer on it.
    OfferReplaced { seat: u32 },
    /// Incoming `wl_data_device.drop` on `seat` while owning its offer.
    OfferDrop { seat: u32 },
    /// Incoming `wl_data_source.action` update for `drag_id` (v3+).
    SourceAction { drag_id: AppDragId, mask: u32 },
    /// A background pipe writer serving an external dual-drag MIME offer failed.
    ExternalWriteFailed { drag_id: AppDragId },
    /// Incoming `wl_data_source.cancelled` for `drag_id`.
    SourceCancelled { drag_id: AppDragId },
    /// Incoming `wl_data_source.dnd_finished` for `drag_id` (v3+).
    SourceFinished { drag_id: AppDragId },
    /// Runtime reported its current global `AppDragId` (`None` or a newer ID cancels an older
    /// active Wayland source without emitting a duplicate `End` step).
    CancelLocal { active_id: Option<AppDragId> },
    /// A registered window's `DropTarget` dropped.
    UnregisterWindow { surface: SurfaceId, token: WindowToken },
    /// A `wl_seat` global was removed.
    SeatRemoved { seat: u32 },
    /// Fatal display error / disconnect.
    DisplayLost,
    /// Controller shutting down on a live display.
    Shutdown,
}

/// Ordered wire requests and queued window steps emitted by [`step`].
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub enum Effect {
    StartDrag {
        drag_id: AppDragId,
        seat: u32,
        origin_surface: SurfaceId,
        serial: u32,
        mime: String,
        actions_mask: Option<u32>,
    },
    AcceptOffer { offer: OfferId, serial: u32, mime: Option<String> },
    SetActions { offer: OfferId, actions: u32, preferred: u32 },
    FinishOffer(OfferId),
    DestroyOffer(OfferId),
    DestroySource(AppDragId),
    EnqueueStep { surface: SurfaceId, token: WindowToken, step: AppDragStep },
    Flush,
}

fn push_reject_offer(effects: &mut Effects<Effect>, offer: OfferId, serial: u32, version: u32) {
    effects.push(Effect::AcceptOffer { offer, serial, mime: None });
    if version >= 3 {
        effects.push(Effect::SetActions {
            offer,
            actions: DND_ACTION_NONE,
            preferred: DND_ACTION_NONE,
        });
    }
}

fn tear_down_offer(effects: &mut Effects<Effect>, drag_id: AppDragId, offer: ActiveOffer, emit_leave: bool) {
    if emit_leave && let Some((surface, token, _)) = offer.target {
        effects.push(Effect::EnqueueStep {
            surface,
            token,
            step: AppDragStep::Leave { drag_id },
        });
    }
    effects.push(Effect::DestroyOffer(offer.offer));
}

/// Pure transition function for one display's Wayland `app_drag` bridge.
#[doc(hidden)] pub fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match event {
        Event::Start {
            drag_id,
            mime,
            seat,
            origin_surface,
            origin_token,
            serial,
            manager_version,
            external_actions,
        } => {
            if matches!(state, State::Active(s) if s.drag_id == drag_id) {
                return Effects::none();
            }
            let mut effects = Effects::none();
            match std::mem::take(state) {
                State::Idle => {}
                State::Active(prev) => {
                    if let Some(offer) = prev.offer {
                        tear_down_offer(&mut effects, prev.drag_id, offer, true);
                    }
                    effects.push(Effect::DestroySource(prev.drag_id));
                }
                State::Dropped(prev) => {
                    effects.push(Effect::DestroySource(prev.drag_id));
                }
            }
            let actions_mask =
                (manager_version >= 3).then_some(resolve_source_actions(external_actions));
            *state = State::Active(ActiveSession {
                drag_id,
                mime: mime.clone(),
                seat,
                origin_surface,
                origin_token,
                manager_version,
                external_actions,
                source_action: SourceAction::None,
                transfer_failed: false,
                offer: None,
            });
            effects.push(Effect::StartDrag {
                drag_id,
                seat,
                origin_surface,
                serial,
                mime,
                actions_mask,
            });
            effects.push(Effect::Flush);
            effects
        }
        Event::OfferEnter {
            seat,
            offer,
            version,
            serial,
            surface,
            target,
            x,
            y,
            selected_action,
        } => {
            let State::Active(session) = state else {
                let mut effects = Effects::none();
                push_reject_offer(&mut effects, offer, serial, version);
                effects.push(Effect::DestroyOffer(offer));
                effects.push(Effect::Flush);
                return effects;
            };
            let mut effects = Effects::none();
            if let Some(prev) = session.offer.take() {
                tear_down_offer(&mut effects, session.drag_id, prev, true);
            }
            let resolved_target = if let Some(token) = target {
                effects.push(Effect::AcceptOffer {
                    offer,
                    serial,
                    mime: Some(session.mime.clone()),
                });
                if version >= 3 {
                    let source_actions = resolve_source_actions(session.external_actions);
                    let preferred = if source_actions & APP_DRAG_PREFERRED_ACTION != 0 {
                        APP_DRAG_PREFERRED_ACTION
                    } else {
                        DND_ACTION_COPY
                    };
                    effects.push(Effect::SetActions {
                        offer,
                        actions: APP_DRAG_ACTIONS,
                        preferred,
                    });
                }
                effects.push(Effect::EnqueueStep {
                    surface,
                    token,
                    step: AppDragStep::Hover { drag_id: session.drag_id, at: (x, y) },
                });
                Some((surface, token, (x, y)))
            } else {
                push_reject_offer(&mut effects, offer, serial, version);
                None
            };
            session.offer = Some(ActiveOffer {
                seat,
                offer,
                version,
                serial,
                selected_action,
                target: resolved_target,
            });
            effects.push(Effect::Flush);
            effects
        }
        Event::OfferMotion { seat, x, y } => {
            let State::Active(session) = state else { return Effects::none() };
            let Some(offer) = session.offer.as_mut().filter(|o| o.seat == seat) else {
                return Effects::none();
            };
            let Some((surface, token, pos)) = offer.target.as_mut() else {
                return Effects::none();
            };
            *pos = (x, y);
            Effects::one(Effect::EnqueueStep {
                surface: *surface,
                token: *token,
                step: AppDragStep::Hover { drag_id: session.drag_id, at: (x, y) },
            })
        }
        Event::OfferAction { offer, action } => {
            if let State::Active(session) = state
                && let Some(active) = session.offer.as_mut().filter(|o| o.offer == offer)
            {
                active.selected_action = action;
            }
            Effects::none()
        }
        Event::OfferLeave { seat } | Event::OfferReplaced { seat } => {
            let State::Active(session) = state else { return Effects::none() };
            if !session.offer.as_ref().is_some_and(|o| o.seat == seat) {
                return Effects::none();
            }
            let mut effects = Effects::none();
            if let Some(offer) = session.offer.take() {
                tear_down_offer(&mut effects, session.drag_id, offer, true);
                effects.push(Effect::Flush);
            }
            effects
        }
        Event::OfferDrop { seat } => match std::mem::take(state) {
            State::Active(mut session) => {
                if !session.offer.as_ref().is_some_and(|o| o.seat == seat) {
                    *state = State::Active(session);
                    return Effects::none();
                }
                let Some(offer) = session.offer.take() else {
                    *state = State::Active(session);
                    return Effects::none();
                };
                let mut effects = Effects::none();
                if let Some((surface, token, pos)) = offer.target {
                    effects.push(Effect::EnqueueStep {
                        surface,
                        token,
                        step: AppDragStep::Drop { drag_id: session.drag_id, at: pos },
                    });
                    if offer.version >= 3 && offer.selected_action.is_final_action() {
                        effects.push(Effect::FinishOffer(offer.offer));
                    }
                    effects.push(Effect::DestroyOffer(offer.offer));
                    if session.manager_version >= 3 {
                        *state = State::Dropped(DroppedSession {
                            drag_id: session.drag_id,
                            origin_surface: session.origin_surface,
                            origin_token: session.origin_token,
                        });
                    } else {
                        effects.push(Effect::DestroySource(session.drag_id));
                    }
                } else {
                    effects.push(Effect::DestroyOffer(offer.offer));
                    *state = State::Active(session);
                }
                effects.push(Effect::Flush);
                effects
            }
            other => {
                *state = other;
                Effects::none()
            }
        },
        Event::SourceAction { drag_id, mask } => {
            if let State::Active(session) = state
                && session.drag_id == drag_id
            {
                session.source_action = SourceAction::from_wayland_mask(mask);
            }
            Effects::none()
        }
        Event::ExternalWriteFailed { drag_id } => {
            if let State::Active(session) = state
                && session.drag_id == drag_id
            {
                session.transfer_failed = true;
            }
            Effects::none()
        }
        Event::SourceCancelled { drag_id } => match std::mem::take(state) {
            State::Active(session) if session.drag_id == drag_id => {
                let mut effects = Effects::none();
                let hovering_rune = session.offer.as_ref().is_some_and(|o| o.target.is_some());
                if let Some(offer) = session.offer {
                    tear_down_offer(&mut effects, drag_id, offer, true);
                }
                effects.push(Effect::DestroySource(drag_id));
                effects.push(Effect::EnqueueStep {
                    surface: session.origin_surface,
                    token: session.origin_token,
                    step: AppDragStep::End { drag_id, outside: !hovering_rune },
                });
                effects.push(Effect::Flush);
                effects
            }
            State::Dropped(dropped) if dropped.drag_id == drag_id => {
                Effects::two(Effect::DestroySource(drag_id), Effect::Flush)
            }
            other => {
                *state = other;
                Effects::none()
            }
        },
        Event::SourceFinished { drag_id } => match std::mem::take(state) {
            State::Dropped(dropped) if dropped.drag_id == drag_id => {
                Effects::two(Effect::DestroySource(drag_id), Effect::Flush)
            }
            State::Active(session) if session.drag_id == drag_id => {
                let mut effects = Effects::none();
                if let Some(offer) = session.offer {
                    tear_down_offer(&mut effects, drag_id, offer, true);
                }
                effects.push(Effect::DestroySource(drag_id));
                let step = match session.external_actions {
                    Some(offered_actions) => {
                        let outcome = if session.transfer_failed {
                            DragOutcome::Cancelled
                        } else if session.manager_version >= 3 {
                            session.source_action.finished_outcome(offered_actions)
                        } else {
                            DragOutcome::Copied
                        };
                        AppDragStep::ExternalDrop { drag_id, outcome }
                    }
                    None => {
                        // Only reachable if an external wildcard client accepted and finished our
                        // private MIME; conclude as ReleasedOutside so it can never hang.
                        AppDragStep::End { drag_id, outside: true }
                    }
                };
                effects.push(Effect::EnqueueStep {
                    surface: session.origin_surface,
                    token: session.origin_token,
                    step,
                });
                effects.push(Effect::Flush);
                effects
            }
            other => {
                *state = other;
                Effects::none()
            }
        },
        Event::CancelLocal { active_id } => match std::mem::take(state) {
            State::Active(session) if active_id != Some(session.drag_id) => {
                let mut effects = Effects::none();
                if let Some(offer) = session.offer {
                    tear_down_offer(&mut effects, session.drag_id, offer, true);
                }
                effects.push(Effect::DestroySource(session.drag_id));
                effects.push(Effect::Flush);
                effects
            }
            other => {
                *state = other;
                Effects::none()
            }
        },
        Event::UnregisterWindow { surface, token } => match std::mem::take(state) {
            State::Active(mut session) => {
                if session.origin_surface == surface && session.origin_token == token {
                    let mut effects = Effects::none();
                    if let Some(offer) = session.offer {
                        let emit_leave = offer
                            .target
                            .is_some_and(|(s, t, _)| s != surface || t != token);
                        tear_down_offer(&mut effects, session.drag_id, offer, emit_leave);
                    }
                    effects.push(Effect::DestroySource(session.drag_id));
                    effects.push(Effect::Flush);
                    effects
                } else {
                    let mut effects = Effects::none();
                    if let Some(offer) = session.offer.as_mut()
                        && offer.target.is_some_and(|(s, t, _)| s == surface && t == token)
                    {
                        // Reject rather than destroying mid-drag (wlroots cancels the source on
                        // mid-drag offer destruction).
                        offer.target = None;
                        push_reject_offer(&mut effects, offer.offer, offer.serial, offer.version);
                        effects.push(Effect::Flush);
                    }
                    *state = State::Active(session);
                    effects
                }
            }
            State::Dropped(dropped)
                if dropped.origin_surface == surface && dropped.origin_token == token =>
            {
                Effects::two(Effect::DestroySource(dropped.drag_id), Effect::Flush)
            }
            other => {
                *state = other;
                Effects::none()
            }
        },
        Event::SeatRemoved { seat } => match std::mem::take(state) {
            State::Active(mut session) => {
                if session.seat == seat {
                    let mut effects = Effects::none();
                    if let Some(offer) = session.offer {
                        tear_down_offer(&mut effects, session.drag_id, offer, true);
                    }
                    effects.push(Effect::DestroySource(session.drag_id));
                    effects.push(Effect::EnqueueStep {
                        surface: session.origin_surface,
                        token: session.origin_token,
                        step: AppDragStep::End { drag_id: session.drag_id, outside: false },
                    });
                    effects.push(Effect::Flush);
                    effects
                } else {
                    let mut effects = Effects::none();
                    if session.offer.as_ref().is_some_and(|o| o.seat == seat)
                        && let Some(offer) = session.offer.take()
                    {
                        tear_down_offer(&mut effects, session.drag_id, offer, true);
                        effects.push(Effect::Flush);
                    }
                    *state = State::Active(session);
                    effects
                }
            }
            other => {
                *state = other;
                Effects::none()
            }
        },
        Event::DisplayLost => match std::mem::take(state) {
            State::Active(session) => Effects::one(Effect::EnqueueStep {
                surface: session.origin_surface,
                token: session.origin_token,
                step: AppDragStep::End { drag_id: session.drag_id, outside: false },
            }),
            State::Idle | State::Dropped(_) => Effects::none(),
        },
        Event::Shutdown => match std::mem::take(state) {
            State::Idle => Effects::none(),
            State::Active(session) => {
                let mut effects = Effects::none();
                if let Some(offer) = session.offer {
                    tear_down_offer(&mut effects, session.drag_id, offer, false);
                }
                effects.push(Effect::DestroySource(session.drag_id));
                effects.push(Effect::Flush);
                effects
            }
            State::Dropped(dropped) => {
                Effects::two(Effect::DestroySource(dropped.drag_id), Effect::Flush)
            }
        },
    }
}

/// Per-surface pending [`AppDragStep`] queues, guarded by the same monotonic [`WindowToken`]
/// issued by `WindowMap` so a late guard drop cannot remove a recycled surface ID.
#[derive(Default)]
#[doc(hidden)] pub struct AppDragStepMap {
    #[doc(hidden)] pub entries: FxHashMap<SurfaceId, (WindowToken, Vec<AppDragStep>)>,
}

impl AppDragStepMap {
    /// Registers `surface` with `token`, discarding any stale queue for that ID.
    #[doc(hidden)] pub fn register(&mut self, surface: SurfaceId, token: WindowToken) {
        self.entries.insert(surface, (token, Vec::new()));
    }

    /// Removes `surface` if its token still matches, returning any unconsumed `Drop` drag IDs so
    /// the caller can fail-safe finish the originating window's drag if a target closed mid-drop.
    #[doc(hidden)] pub fn unregister(&mut self, surface: SurfaceId, token: WindowToken) -> Vec<AppDragId> {
        let steps = match self.entries.entry(surface) {
            Entry::Occupied(entry) if entry.get().0 == token => entry.remove().1,
            _ => return Vec::new(),
        };
        steps
            .into_iter()
            .filter_map(|s| match s {
                AppDragStep::Drop { drag_id, .. } => Some(drag_id),
                _ => None,
            })
            .collect()
    }

    /// Appends `step` for `(surface, token)`, coalescing consecutive `Hover` steps for the same
    /// `drag_id` to keep only the latest point.
    #[doc(hidden)] pub fn push(&mut self, surface: SurfaceId, token: WindowToken, step: AppDragStep) -> bool {
        let Some((_, steps)) = self.entries.get_mut(&surface).filter(|(t, _)| *t == token) else {
            return false;
        };
        if let (
            AppDragStep::Hover { drag_id, at },
            Some(AppDragStep::Hover { drag_id: prev_id, at: prev_at }),
        ) = (step, steps.last_mut())
            && *prev_id == drag_id
        {
            *prev_at = at;
            return true;
        }
        steps.push(step);
        true
    }

    /// Drains all pending [`AppDragStep`]s queued for `surface`.
    #[doc(hidden)] pub fn take(&mut self, surface: SurfaceId) -> Vec<AppDragStep> {
        self.entries
            .get_mut(&surface)
            .map(|(_, steps)| std::mem::take(steps))
            .unwrap_or_default()
    }

    /// True if any registered window surface has unconsumed [`AppDragStep`]s waiting to drain.
    #[doc(hidden)] pub fn has_pending_steps(&self) -> bool {
        self.entries.values().any(|(_, steps)| !steps.is_empty())
    }
}
