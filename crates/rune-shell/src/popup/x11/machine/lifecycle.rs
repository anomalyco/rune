use crate::machine::Effects;
use crate::popup::sanitize_scale_factor;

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
