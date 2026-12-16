use crate::machine::Effects;
use crate::popup::sanitize_scale_factor;

use super::{X11PopupEffect, X11PopupEvent, X11PopupState, X11TeardownPhase};

/// Advances one X11 popup's lifecycle state machine.
pub(crate) fn step_lifecycle(
    state: &mut X11PopupState,
    event: X11PopupEvent,
) -> Effects<X11PopupEffect> {
    match (*state, event) {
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
        ) if configure_serial == expected => {
            *state = X11PopupState::Open {
                physical_rect,
                logical_rect,
                scale_factor,
                configure_serial,
                grab_attached,
                passive,
                captured_buttons: 0,
            };
            Effects::one(X11PopupEffect::MapAndRaise)
        }

        (
            X11PopupState::Open {
                grab_attached,
                passive,
                captured_buttons,
                ..
            },
            X11PopupEvent::Reposition {
                physical_rect,
                logical_rect,
                scale_factor,
                token,
                configure_serial,
            },
        ) => {
            *state = X11PopupState::Open {
                physical_rect,
                logical_rect,
                scale_factor: sanitize_scale_factor(scale_factor),
                configure_serial,
                grab_attached,
                passive,
                captured_buttons,
            };
            let mut out = Effects::two(
                X11PopupEffect::ConfigureGeometry {
                    rect: physical_rect,
                },
                X11PopupEffect::EmitRepositioned { token },
            );
            out.push(X11PopupEffect::EmitConfigured {
                rect: logical_rect,
                serial: configure_serial,
            });
            out
        }

        (
            X11PopupState::Opening {
                logical_rect,
                configure_serial,
                grab_attached,
                passive,
                ..
            },
            X11PopupEvent::ScaleChanged {
                physical_rect,
                scale_factor,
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
            Effects::one(X11PopupEffect::ConfigureGeometry {
                rect: physical_rect,
            })
        }

        (
            X11PopupState::Open {
                logical_rect,
                configure_serial,
                grab_attached,
                passive,
                captured_buttons,
                ..
            },
            X11PopupEvent::ScaleChanged {
                physical_rect,
                scale_factor,
            },
        ) => {
            *state = X11PopupState::Open {
                physical_rect,
                logical_rect,
                scale_factor: sanitize_scale_factor(scale_factor),
                configure_serial,
                grab_attached,
                passive,
                captured_buttons,
            };
            Effects::one(X11PopupEffect::ConfigureGeometry {
                rect: physical_rect,
            })
        }

        (
            X11PopupState::Opening {
                mut physical_rect,
                logical_rect,
                scale_factor,
                configure_serial,
                grab_attached,
                passive,
            },
            X11PopupEvent::SyncPhysicalSize { width, height },
        ) => {
            let w = width.max(1);
            let h = height.max(1);
            if physical_rect.width == w && physical_rect.height == h {
                return Effects::none();
            }
            physical_rect.width = w;
            physical_rect.height = h;
            *state = X11PopupState::Opening {
                physical_rect,
                logical_rect,
                scale_factor,
                configure_serial,
                grab_attached,
                passive,
            };
            Effects::one(X11PopupEffect::ConfigureGeometry {
                rect: physical_rect,
            })
        }

        (
            X11PopupState::Open {
                mut physical_rect,
                logical_rect,
                scale_factor,
                configure_serial,
                grab_attached,
                passive,
                captured_buttons,
            },
            X11PopupEvent::SyncPhysicalSize { width, height },
        ) => {
            let w = width.max(1);
            let h = height.max(1);
            if physical_rect.width == w && physical_rect.height == h {
                return Effects::none();
            }
            physical_rect.width = w;
            physical_rect.height = h;
            *state = X11PopupState::Open {
                physical_rect,
                logical_rect,
                scale_factor,
                configure_serial,
                grab_attached,
                passive,
                captured_buttons,
            };
            Effects::one(X11PopupEffect::ConfigureGeometry {
                rect: physical_rect,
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
