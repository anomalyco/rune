//! Explicit per-popup lifecycle state machine and host serial freshness tracker.
//!
//! Each popup transitions strictly through:
//! `Closed -> PendingConfigure -> PendingCommit -> Mapped <-> Repositioning -> Dismissing -> Dismissed`.
//! A popup never enters [`PopupState::Mapped`] until a rendered buffer has actually been committed
//! via [`PopupEvent::FrameCommitted`]; no booleans or `Option` flags encode the phase outside
//! [`PopupState`].

mod serial;
mod state;

pub use serial::{SerialTracker, SerialValidation};
pub use state::{
    CommitOrigin, DismissPhase, PopupState, PriorCommitOrigin, PriorReposition, RepositionPhase,
};

use crate::machine::Effects;

use super::placement::{PopupPlacement, sanitize_scale_factor};
use super::types::{PopupAnchorRect, PopupDismissReason, PopupParent, PopupSerial};

/// Alias for effects returned by [`step`].
pub type PopupEffects = Effects<PopupEffect>;

/// Inputs driving [`step`].
#[derive(Clone, Debug, PartialEq)]
pub enum PopupEvent {
    /// Transition from `Closed` into `PendingConfigure` after native popup creation succeeded.
    Open {
        parent: PopupParent,
        requested: PopupPlacement,
        scale_factor: f32,
        grab_attached: bool,
        trigger_serial: Option<PopupSerial>,
        return_focus_on_dismiss: bool,
    },
    /// Compositor delivered `xdg_popup.configure` paired with `xdg_surface.configure(serial)`.
    Configured {
        rect: PopupAnchorRect,
        serial: u32,
        scale_factor: Option<f32>,
    },
    /// GPU surface acknowledged, rendered, and committed a buffer for `configure_serial`.
    FrameCommitted { configure_serial: u32 },
    /// GPU surface configuration, presentation, or fractional scaling failed; tear down cleanly.
    SurfaceFailed { live_children: usize },
    /// Application requested a live reposition with opaque `token` (`xdg_popup.reposition`).
    RepositionRequested {
        placement: PopupPlacement,
        token: u32,
    },
    /// Compositor acknowledged a reposition via `xdg_popup.repositioned(token)`.
    Repositioned { token: u32 },
    /// Compositor does not support `xdg_popup.reposition`; revert `Repositioning` back to `Mapped`.
    RepositionRejected,
    /// Parent window or popup output changed HiDPI scale factor.
    ScaleChanged { scale_factor: f32 },
    /// Popup's native surface gained or lost keyboard focus.
    KeyboardFocusChanged { focused: bool },
    /// Dismissal requested with the count of currently live direct child popups.
    DismissRequested {
        reason: PopupDismissReason,
        live_children: usize,
    },
    /// Compositor delivered `xdg_popup.popup_done`, with the count of live direct child popups.
    CompositorPopupDone { live_children: usize },
    /// One direct child popup completed native teardown.
    ChildDismissed,
    /// Native popup destruction (GPU surface, then `xdg_popup` -> `xdg_surface` -> `wl_surface`)
    /// completed.
    NativeDestroyed,
}

/// Side effects emitted by [`step`] for [`PopupHost`](super::PopupHost) to execute.
#[derive(Clone, Debug, PartialEq)]
pub enum PopupEffect {
    /// Acknowledge `xdg_surface.configure(serial)`.
    AckConfigure { serial: u32 },
    /// Update `xdg_surface.set_window_geometry(0, 0, width, height)` for the configured size.
    CommitWindowGeometry { width: f32, height: f32 },
    /// Configure the popup's GPU surface to `(rect.size * scale_factor)`, render the retained `El`
    /// subtree, and commit the buffer atomically with `ack_configure(configure_serial)`.
    PresentFrame {
        rect: PopupAnchorRect,
        scale_factor: f32,
        configure_serial: u32,
    },
    /// Issue `xdg_popup.reposition(positioner, token)`.
    SendReposition {
        placement: PopupPlacement,
        token: u32,
    },
    /// Update `wl_surface.set_buffer_scale` (or validate `wp_viewport` scale) after a scale change.
    UpdateBufferScale { scale_factor: f32 },
    /// Cascade dismissal to all live child popups before destroying this popup.
    CascadeDismissChildren { reason: PopupDismissReason },
    /// Drop the popup's GPU surface strictly before destroying `xdg_popup`, `xdg_surface`, and
    /// `wl_surface` in protocol order.
    DestroyNativePopup,
    /// Notify observers that the popup mapped or reactively reconfigured with a committed buffer.
    NotifyPlaced {
        rect: PopupAnchorRect,
        scale_factor: f32,
        configure_serial: u32,
    },
    /// Notify observers that a reposition token completed its configure and buffer-commit cycle.
    NotifyRepositioned {
        token: u32,
        rect: PopupAnchorRect,
        scale_factor: f32,
        configure_serial: u32,
    },
    /// Notify observers that the popup reached [`PopupState::Dismissed`].
    NotifyDismissed { reason: PopupDismissReason },
    /// Mark a trigger serial rejected/stale after an immediate pre-map `popup_done`.
    InvalidateSerial { serial: PopupSerial },
    /// Restore keyboard focus to the parent window after dismissal completes.
    RestoreParentKeyboardFocus,
}

fn configure_effects(rect: PopupAnchorRect, scale_factor: f32, serial: u32) -> PopupEffects {
    let mut effects = Effects::two(
        PopupEffect::AckConfigure { serial },
        PopupEffect::CommitWindowGeometry {
            width: rect.width(),
            height: rect.height(),
        },
    );
    effects.push(PopupEffect::PresentFrame {
        rect,
        scale_factor,
        configure_serial: serial,
    });
    effects
}

/// Advances a single popup's [`PopupState`] on `event` and returns effects to execute.
pub fn step(state: &mut PopupState, event: PopupEvent) -> PopupEffects {
    match event {
        PopupEvent::Open {
            parent,
            requested,
            scale_factor,
            grab_attached,
            trigger_serial,
            return_focus_on_dismiss,
        } => {
            if !matches!(*state, PopupState::Closed) {
                return Effects::none();
            }
            *state = PopupState::PendingConfigure {
                parent,
                requested,
                scale_factor: sanitize_scale_factor(scale_factor),
                grab_attached,
                trigger_serial,
                return_focus_on_dismiss,
                keyboard_focus_held: false,
            };
            Effects::none()
        }

        PopupEvent::Configured {
            rect,
            serial,
            scale_factor,
        } => {
            if !rect.is_valid() {
                return Effects::none();
            }
            let sanitized_rect = PopupAnchorRect::new(
                rect.x(),
                rect.y(),
                rect.width().max(1.0),
                rect.height().max(1.0),
            );
            match state.clone() {
                PopupState::PendingConfigure {
                    parent,
                    scale_factor: cur_scale,
                    grab_attached,
                    trigger_serial,
                    return_focus_on_dismiss,
                    keyboard_focus_held,
                    ..
                } => {
                    let scale = scale_factor.map_or(cur_scale, sanitize_scale_factor);
                    *state = PopupState::PendingCommit {
                        parent,
                        rect: sanitized_rect,
                        scale_factor: scale,
                        configure_serial: serial,
                        grab_attached,
                        trigger_serial,
                        return_focus_on_dismiss,
                        keyboard_focus_held,
                        origin: CommitOrigin::InitialMap,
                    };
                    configure_effects(sanitized_rect, scale, serial)
                }
                PopupState::PendingCommit {
                    parent,
                    scale_factor: cur_scale,
                    grab_attached,
                    trigger_serial,
                    return_focus_on_dismiss,
                    keyboard_focus_held,
                    origin,
                    ..
                } => {
                    let scale = scale_factor.map_or(cur_scale, sanitize_scale_factor);
                    let next_origin = origin.on_configure();
                    *state = PopupState::PendingCommit {
                        parent,
                        rect: sanitized_rect,
                        scale_factor: scale,
                        configure_serial: serial,
                        grab_attached,
                        trigger_serial,
                        return_focus_on_dismiss,
                        keyboard_focus_held,
                        origin: next_origin,
                    };
                    configure_effects(sanitized_rect, scale, serial)
                }
                PopupState::Mapped {
                    parent,
                    rect: previous_rect,
                    scale_factor: cur_scale,
                    grab_attached,
                    return_focus_on_dismiss,
                    keyboard_focus_held,
                    ..
                } => {
                    let scale = scale_factor.map_or(cur_scale, sanitize_scale_factor);
                    *state = PopupState::PendingCommit {
                        parent,
                        rect: sanitized_rect,
                        scale_factor: scale,
                        configure_serial: serial,
                        grab_attached,
                        trigger_serial: None,
                        return_focus_on_dismiss,
                        keyboard_focus_held,
                        origin: CommitOrigin::Reconfigure { previous_rect },
                    };
                    configure_effects(sanitized_rect, scale, serial)
                }
                PopupState::Repositioning {
                    parent,
                    current_rect: previous_rect,
                    requested,
                    token,
                    scale_factor: cur_scale,
                    grab_attached,
                    return_focus_on_dismiss,
                    keyboard_focus_held,
                    phase,
                    ..
                } => {
                    let scale = scale_factor.map_or(cur_scale, sanitize_scale_factor);
                    let origin = match phase {
                        RepositionPhase::TokenAcked => CommitOrigin::Reposition {
                            token,
                            previous_rect,
                        },
                        RepositionPhase::AwaitingToken => CommitOrigin::RepositionReactive {
                            token,
                            requested,
                            previous_rect,
                        },
                    };
                    *state = PopupState::PendingCommit {
                        parent,
                        rect: sanitized_rect,
                        scale_factor: scale,
                        configure_serial: serial,
                        grab_attached,
                        trigger_serial: None,
                        return_focus_on_dismiss,
                        keyboard_focus_held,
                        origin,
                    };
                    configure_effects(sanitized_rect, scale, serial)
                }
                PopupState::Closed
                | PopupState::Dismissing { .. }
                | PopupState::Dismissed { .. } => Effects::none(),
            }
        }

        PopupEvent::FrameCommitted { configure_serial } => {
            let PopupState::PendingCommit {
                parent,
                rect,
                scale_factor,
                configure_serial: expected_serial,
                grab_attached,
                return_focus_on_dismiss,
                keyboard_focus_held,
                origin,
                ..
            } = state.clone()
            else {
                return Effects::none();
            };
            if configure_serial != expected_serial {
                return Effects::none();
            }
            match origin {
                CommitOrigin::InitialMap | CommitOrigin::Reconfigure { .. } => {
                    *state = PopupState::Mapped {
                        parent,
                        rect,
                        scale_factor,
                        configure_serial,
                        grab_attached,
                        return_focus_on_dismiss,
                        keyboard_focus_held,
                    };
                    Effects::one(PopupEffect::NotifyPlaced {
                        rect,
                        scale_factor,
                        configure_serial,
                    })
                }
                CommitOrigin::Reposition { token, .. } => {
                    *state = PopupState::Mapped {
                        parent,
                        rect,
                        scale_factor,
                        configure_serial,
                        grab_attached,
                        return_focus_on_dismiss,
                        keyboard_focus_held,
                    };
                    Effects::one(PopupEffect::NotifyRepositioned {
                        token,
                        rect,
                        scale_factor,
                        configure_serial,
                    })
                }
                CommitOrigin::RepositionReactive {
                    token, requested, ..
                }
                | CommitOrigin::RepositionSuperseding {
                    token, requested, ..
                } => {
                    *state = PopupState::Repositioning {
                        parent,
                        current_rect: rect,
                        requested,
                        token,
                        scale_factor,
                        last_configure_serial: configure_serial,
                        grab_attached,
                        return_focus_on_dismiss,
                        keyboard_focus_held,
                        phase: RepositionPhase::AwaitingToken,
                        prior: PriorReposition::None,
                    };
                    Effects::one(PopupEffect::NotifyPlaced {
                        rect,
                        scale_factor,
                        configure_serial,
                    })
                }
                CommitOrigin::RepositionReactiveAcked {
                    token, requested, ..
                } => {
                    *state = PopupState::Repositioning {
                        parent,
                        current_rect: rect,
                        requested,
                        token,
                        scale_factor,
                        last_configure_serial: configure_serial,
                        grab_attached,
                        return_focus_on_dismiss,
                        keyboard_focus_held,
                        phase: RepositionPhase::TokenAcked,
                        prior: PriorReposition::None,
                    };
                    Effects::one(PopupEffect::NotifyPlaced {
                        rect,
                        scale_factor,
                        configure_serial,
                    })
                }
            }
        }

        PopupEvent::SurfaceFailed { live_children } => begin_dismiss(
            state,
            PopupDismissReason::SurfaceFailed,
            live_children,
            None,
        ),

        PopupEvent::RepositionRequested { placement, token } => {
            if !placement.is_valid() {
                return Effects::none();
            }
            match state.clone() {
                PopupState::Mapped {
                    parent,
                    rect,
                    scale_factor,
                    configure_serial,
                    grab_attached,
                    return_focus_on_dismiss,
                    keyboard_focus_held,
                } => {
                    *state = PopupState::Repositioning {
                        parent,
                        current_rect: rect,
                        requested: placement,
                        token,
                        scale_factor,
                        last_configure_serial: configure_serial,
                        grab_attached,
                        return_focus_on_dismiss,
                        keyboard_focus_held,
                        phase: RepositionPhase::AwaitingToken,
                        prior: PriorReposition::None,
                    };
                    Effects::one(PopupEffect::SendReposition { placement, token })
                }
                PopupState::Repositioning {
                    parent,
                    current_rect,
                    requested: prev_requested,
                    token: prev_token,
                    scale_factor,
                    last_configure_serial,
                    grab_attached,
                    return_focus_on_dismiss,
                    keyboard_focus_held,
                    phase: prev_phase,
                    ..
                } => {
                    // Per `xdg_popup.reposition`, a newer reposition supersedes an in-flight one;
                    // preserve the earlier accepted token in `prior` so `RepositionRejected`
                    // restores it cleanly if sending the newer request fails.
                    *state = PopupState::Repositioning {
                        parent,
                        current_rect,
                        requested: placement,
                        token,
                        scale_factor,
                        last_configure_serial,
                        grab_attached,
                        return_focus_on_dismiss,
                        keyboard_focus_held,
                        phase: RepositionPhase::AwaitingToken,
                        prior: PriorReposition::InFlight {
                            token: prev_token,
                            requested: prev_requested,
                            phase: prev_phase,
                        },
                    };
                    Effects::one(PopupEffect::SendReposition { placement, token })
                }
                PopupState::PendingCommit {
                    parent,
                    rect,
                    scale_factor,
                    configure_serial,
                    grab_attached,
                    trigger_serial,
                    return_focus_on_dismiss,
                    keyboard_focus_held,
                    origin,
                } => {
                    let Some(next_origin) = origin.with_reposition(placement, token) else {
                        return Effects::none();
                    };
                    *state = PopupState::PendingCommit {
                        parent,
                        rect,
                        scale_factor,
                        configure_serial,
                        grab_attached,
                        trigger_serial,
                        return_focus_on_dismiss,
                        keyboard_focus_held,
                        origin: next_origin,
                    };
                    Effects::one(PopupEffect::SendReposition { placement, token })
                }
                PopupState::Closed
                | PopupState::PendingConfigure { .. }
                | PopupState::Dismissing { .. }
                | PopupState::Dismissed { .. } => Effects::none(),
            }
        }

        PopupEvent::Repositioned { token } => {
            match state {
                PopupState::Repositioning {
                    token: expected,
                    phase,
                    prior,
                    ..
                } if *expected == token => {
                    *phase = RepositionPhase::TokenAcked;
                    *prior = PriorReposition::None;
                }
                PopupState::PendingCommit { origin, .. } => {
                    *origin = origin.ack_token(token);
                }
                _ => {}
            }
            Effects::none()
        }

        PopupEvent::RepositionRejected => {
            match state.clone() {
                PopupState::Repositioning {
                    parent,
                    current_rect,
                    scale_factor,
                    last_configure_serial,
                    grab_attached,
                    return_focus_on_dismiss,
                    keyboard_focus_held,
                    prior:
                        PriorReposition::InFlight {
                            token,
                            requested,
                            phase,
                        },
                    ..
                } => {
                    *state = PopupState::Repositioning {
                        parent,
                        current_rect,
                        requested,
                        token,
                        scale_factor,
                        last_configure_serial,
                        grab_attached,
                        return_focus_on_dismiss,
                        keyboard_focus_held,
                        phase,
                        prior: PriorReposition::None,
                    };
                }
                PopupState::Repositioning {
                    parent,
                    current_rect,
                    scale_factor,
                    last_configure_serial,
                    grab_attached,
                    return_focus_on_dismiss,
                    keyboard_focus_held,
                    phase: RepositionPhase::AwaitingToken,
                    prior: PriorReposition::None,
                    ..
                } => {
                    *state = PopupState::Mapped {
                        parent,
                        rect: current_rect,
                        scale_factor,
                        configure_serial: last_configure_serial,
                        grab_attached,
                        return_focus_on_dismiss,
                        keyboard_focus_held,
                    };
                }
                PopupState::PendingCommit { origin, .. } => {
                    let next = origin.reject_reposition();
                    if let PopupState::PendingCommit { origin: slot, .. } = state {
                        *slot = next;
                    }
                }
                _ => {}
            }
            Effects::none()
        }

        PopupEvent::ScaleChanged { scale_factor } => {
            let scale = sanitize_scale_factor(scale_factor);
            match state {
                PopupState::PendingConfigure {
                    scale_factor: cur, ..
                }
                | PopupState::PendingCommit {
                    scale_factor: cur, ..
                }
                | PopupState::Mapped {
                    scale_factor: cur, ..
                }
                | PopupState::Repositioning {
                    scale_factor: cur, ..
                } => {
                    if (*cur - scale).abs() <= f32::EPSILON {
                        Effects::none()
                    } else {
                        *cur = scale;
                        Effects::one(PopupEffect::UpdateBufferScale {
                            scale_factor: scale,
                        })
                    }
                }
                PopupState::Closed
                | PopupState::Dismissing { .. }
                | PopupState::Dismissed { .. } => Effects::none(),
            }
        }

        PopupEvent::KeyboardFocusChanged { focused } => {
            match state {
                PopupState::PendingConfigure {
                    keyboard_focus_held,
                    ..
                }
                | PopupState::PendingCommit {
                    keyboard_focus_held,
                    ..
                }
                | PopupState::Mapped {
                    keyboard_focus_held,
                    ..
                }
                | PopupState::Repositioning {
                    keyboard_focus_held,
                    ..
                } => {
                    *keyboard_focus_held = focused;
                }
                PopupState::Closed
                | PopupState::Dismissing { .. }
                | PopupState::Dismissed { .. } => {}
            }
            Effects::none()
        }

        PopupEvent::DismissRequested {
            reason,
            live_children,
        } => begin_dismiss(state, reason, live_children, None),

        PopupEvent::CompositorPopupDone { live_children } => match state.clone() {
            PopupState::PendingConfigure {
                grab_attached: true,
                trigger_serial,
                ..
            }
            | PopupState::PendingCommit {
                grab_attached: true,
                trigger_serial,
                origin: CommitOrigin::InitialMap,
                ..
            } => begin_dismiss(
                state,
                PopupDismissReason::GrabRejected,
                live_children,
                trigger_serial,
            ),
            PopupState::PendingConfigure { .. }
            | PopupState::PendingCommit { .. }
            | PopupState::Mapped { .. }
            | PopupState::Repositioning { .. } => begin_dismiss(
                state,
                PopupDismissReason::CompositorDone,
                live_children,
                None,
            ),
            PopupState::Closed | PopupState::Dismissing { .. } | PopupState::Dismissed { .. } => {
                Effects::none()
            }
        },

        PopupEvent::ChildDismissed => {
            if let PopupState::Dismissing { phase, .. } = state
                && let DismissPhase::AwaitingChildren { remaining } = *phase
            {
                let next = remaining.saturating_sub(1);
                if next == 0 {
                    *phase = DismissPhase::DestroyingNative;
                    return Effects::one(PopupEffect::DestroyNativePopup);
                }
                *phase = DismissPhase::AwaitingChildren { remaining: next };
            }
            Effects::none()
        }

        PopupEvent::NativeDestroyed => {
            let PopupState::Dismissing {
                parent,
                reason,
                restore_parent_focus,
                phase: DismissPhase::DestroyingNative,
            } = *state
            else {
                return Effects::none();
            };
            *state = PopupState::Dismissed { reason };
            if restore_parent_focus && parent == PopupParent::RootWindow {
                Effects::two(
                    PopupEffect::NotifyDismissed { reason },
                    PopupEffect::RestoreParentKeyboardFocus,
                )
            } else {
                Effects::one(PopupEffect::NotifyDismissed { reason })
            }
        }
    }
}

fn begin_dismiss(
    state: &mut PopupState,
    reason: PopupDismissReason,
    live_children: usize,
    rejected_serial: Option<PopupSerial>,
) -> PopupEffects {
    let (parent, return_focus, held_focus, grab_attached) = match *state {
        PopupState::PendingConfigure {
            parent,
            return_focus_on_dismiss,
            keyboard_focus_held,
            grab_attached,
            ..
        }
        | PopupState::PendingCommit {
            parent,
            return_focus_on_dismiss,
            keyboard_focus_held,
            grab_attached,
            ..
        }
        | PopupState::Mapped {
            parent,
            return_focus_on_dismiss,
            keyboard_focus_held,
            grab_attached,
            ..
        }
        | PopupState::Repositioning {
            parent,
            return_focus_on_dismiss,
            keyboard_focus_held,
            grab_attached,
            ..
        } => (
            parent,
            return_focus_on_dismiss,
            keyboard_focus_held,
            grab_attached,
        ),
        PopupState::Closed | PopupState::Dismissing { .. } | PopupState::Dismissed { .. } => {
            return Effects::none();
        }
    };

    let restore_parent_focus =
        return_focus && (held_focus || grab_attached) && reason.should_restore_parent_focus();
    let phase = if live_children > 0 {
        DismissPhase::AwaitingChildren {
            remaining: live_children,
        }
    } else {
        DismissPhase::DestroyingNative
    };
    *state = PopupState::Dismissing {
        parent,
        reason,
        restore_parent_focus,
        phase,
    };

    let mut effects = Effects::none();
    if let Some(serial) = rejected_serial {
        effects.push(PopupEffect::InvalidateSerial { serial });
    }
    if live_children > 0 {
        effects.push(PopupEffect::CascadeDismissChildren {
            reason: PopupDismissReason::ParentPopupDismissed,
        });
    } else {
        effects.push(PopupEffect::DestroyNativePopup);
    }
    effects
}
