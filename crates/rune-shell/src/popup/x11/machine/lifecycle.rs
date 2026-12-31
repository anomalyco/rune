use crate::machine::Effects;
use crate::popup::{PopupAnchorRect, PopupId, sanitize_scale_factor};

use super::super::geometry::X11Rect;
use super::{X11CapturedButtons, X11PopupEffect, X11PopupEvent, X11PopupState, X11TeardownPhase};

/// Advances one X11 popup's lifecycle state machine.
#[doc(hidden)] pub fn step_lifecycle(
    state: &mut X11PopupState,
    event: X11PopupEvent,
) -> Effects<X11PopupEffect> {
    match (&mut *state, event) {
        (
            X11PopupState::Closed,
            X11PopupEvent::BeginOpen {
                physical_rect,
                logical_rect,
                scale_factor,
                configure_serial,
                grab_attached,
                passive,
            },
        ) => {
            *state = X11PopupState::Opening {
                physical_rect,
                logical_rect,
                scale_factor: sanitize_scale_factor(scale_factor),
                configure_serial,
                grab_attached,
                passive,
            };
            Effects::one(X11PopupEffect::EmitConfigured {
                rect: logical_rect,
                serial: configure_serial,
            })
        }

        (
            X11PopupState::Opening {
                physical_rect,
                logical_rect,
                scale_factor,
                configure_serial: expected,
                grab_attached,
                passive,
            },
            X11PopupEvent::FramePresented { configure_serial },
        ) => {
            if configure_serial != *expected {
                return Effects::none();
            }
            let (physical_rect, logical_rect, scale_factor, grab_attached, passive) = (
                *physical_rect,
                *logical_rect,
                *scale_factor,
                *grab_attached,
                *passive,
            );
            *state = X11PopupState::Open {
                physical_rect,
                logical_rect,
                scale_factor,
                configure_serial,
                grab_attached,
                passive,
                captured_buttons: X11CapturedButtons::EMPTY,
            };
            Effects::one(X11PopupEffect::MapAndRaise)
        }

        (
            X11PopupState::Open {
                physical_rect,
                logical_rect,
                scale_factor,
                configure_serial,
                ..
            },
            X11PopupEvent::Reposition {
                physical_rect: next_phys,
                logical_rect: next_logical,
                scale_factor: next_scale,
                token,
                configure_serial: next_serial,
            },
        ) => {
            *physical_rect = next_phys;
            *logical_rect = next_logical;
            *scale_factor = sanitize_scale_factor(next_scale);
            *configure_serial = next_serial;
            let mut out = Effects::two(
                X11PopupEffect::ConfigureGeometry { rect: next_phys },
                X11PopupEffect::EmitRepositioned { token },
            );
            out.push(X11PopupEffect::EmitConfigured {
                rect: next_logical,
                serial: next_serial,
            });
            out
        }

        (
            X11PopupState::Opening {
                physical_rect,
                scale_factor,
                ..
            }
            | X11PopupState::Open {
                physical_rect,
                scale_factor,
                ..
            },
            X11PopupEvent::ScaleChanged {
                physical_rect: next_phys,
                scale_factor: next_scale,
            },
        ) => {
            *physical_rect = next_phys;
            *scale_factor = sanitize_scale_factor(next_scale);
            Effects::one(X11PopupEffect::ConfigureGeometry { rect: next_phys })
        }

        (
            X11PopupState::Opening { physical_rect, .. }
            | X11PopupState::Open { physical_rect, .. },
            X11PopupEvent::SyncPhysicalSize { width, height },
        ) => {
            let w = width.max(1);
            let h = height.max(1);
            if physical_rect.width == w && physical_rect.height == h {
                return Effects::none();
            }
            physical_rect.width = w;
            physical_rect.height = h;
            Effects::one(X11PopupEffect::ConfigureGeometry {
                rect: *physical_rect,
            })
        }

        (X11PopupState::Opening { .. }, X11PopupEvent::BeginClose) => {
            *state = X11PopupState::Closing {
                phase: X11TeardownPhase::AwaitingSurfaceDrop,
            };
            Effects::one(X11PopupEffect::DropGpuSurface)
        }

        (X11PopupState::Open { .. }, X11PopupEvent::BeginClose) => {
            *state = X11PopupState::Closing {
                phase: X11TeardownPhase::AwaitingSurfaceDrop,
            };
            Effects::two(X11PopupEffect::UnmapWindow, X11PopupEffect::DropGpuSurface)
        }

        (
            X11PopupState::Opening { .. } | X11PopupState::Open { .. },
            X11PopupEvent::ExternalDestroyed,
        ) => {
            *state = X11PopupState::Closing {
                phase: X11TeardownPhase::ExternalSurfaceOnly,
            };
            Effects::one(X11PopupEffect::DropGpuSurface)
        }

        (
            X11PopupState::Closing {
                phase: X11TeardownPhase::AwaitingSurfaceDrop,
            },
            X11PopupEvent::SurfaceDropped,
        ) => {
            *state = X11PopupState::Closing {
                phase: X11TeardownPhase::AwaitingWindowDestroy,
            };
            Effects::one(X11PopupEffect::DestroyWindow)
        }

        (
            X11PopupState::Closing {
                phase: X11TeardownPhase::ExternalSurfaceOnly,
            },
            X11PopupEvent::SurfaceDropped,
        ) => {
            *state = X11PopupState::Closed;
            Effects::none()
        }

        (
            X11PopupState::Closing {
                phase: X11TeardownPhase::AwaitingWindowDestroy,
            },
            X11PopupEvent::WindowDestroyed,
        ) => {
            *state = X11PopupState::Closed;
            Effects::none()
        }

        _ => Effects::none(),
    }
}

/// Snapshot of a live X11 popup used to decide which popups follow a parent-window move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct X11ParentMoveEntry {
    pub id: PopupId,
    pub parent_popup: Option<PopupId>,
    pub reactive: bool,
}

/// Partition of live X11 popups after the root parent window moves.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct X11ParentMovePlan {
    /// Reactive popups (whose ancestor chain is also reactive) in creation order so parents are
    /// repositioned and raised before their children.
    pub reposition: Vec<PopupId>,
    /// Non-reactive popups and descendants of dismissed popups in topmost-first dismissal order.
    pub dismiss: Vec<PopupId>,
}

/// Partitions live X11 popups (supplied in creation order, parents before children) into those
/// that should be repositioned with a moved parent window and those that should be dismissed.
#[doc(hidden)] pub fn plan_x11_parent_move(
    entries_in_creation_order: &[X11ParentMoveEntry],
) -> X11ParentMovePlan {
    let mut plan = X11ParentMovePlan::default();
    for entry in entries_in_creation_order {
        let parent_kept = entry
            .parent_popup
            .is_none_or(|parent_id| plan.reposition.contains(&parent_id));
        if entry.reactive && parent_kept {
            plan.reposition.push(entry.id);
        } else {
            plan.dismiss.push(entry.id);
        }
    }
    plan.dismiss.reverse();
    plan
}

/// Applies a reactive parent-move geometry update to a live (`Opening` or `Open`) X11 popup.
///
/// Pure root-coordinate translations emit only [`X11PopupEffect::ConfigureGeometry`] and preserve
/// the current `configure_serial` (so an in-flight initial frame still maps without a redundant
/// repaint). When the parent-local `logical_rect` also changes (for example after flipping,
/// sliding, or resizing against a monitor work area), `configure_serial` advances to `next_serial`
/// and [`X11PopupEffect::EmitConfigured`] is emitted as well.
#[doc(hidden)] pub fn step_reactive_move(
    state: &mut X11PopupState,
    next_phys: X11Rect,
    next_logical: PopupAnchorRect,
    next_scale: f32,
    next_serial: u32,
) -> Effects<X11PopupEffect> {
    match state {
        X11PopupState::Opening {
            physical_rect,
            logical_rect,
            scale_factor,
            configure_serial,
            ..
        }
        | X11PopupState::Open {
            physical_rect,
            logical_rect,
            scale_factor,
            configure_serial,
            ..
        } => {
            let phys_changed = *physical_rect != next_phys;
            let logical_changed = *logical_rect != next_logical;
            *physical_rect = next_phys;
            *logical_rect = next_logical;
            *scale_factor = sanitize_scale_factor(next_scale);
            let mut out = Effects::none();
            if phys_changed {
                out.push(X11PopupEffect::ConfigureGeometry { rect: next_phys });
            }
            if logical_changed {
                *configure_serial = next_serial;
                out.push(X11PopupEffect::EmitConfigured {
                    rect: next_logical,
                    serial: next_serial,
                });
            }
            out
        }
        X11PopupState::Closed | X11PopupState::Closing { .. } => Effects::none(),
    }
}
