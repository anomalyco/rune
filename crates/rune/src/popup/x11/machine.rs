//! Explicit X11 popup lifecycle, grab-ownership, pointer hit-testing, and button/wheel decoding
//! state machines.
//!
//! Kept free of `x11rb` imports so every state transition and teardown-ordering invariant is
//! verified by unit tests on all platforms.

#![cfg_attr(not(x11), allow(dead_code))]

use crate::input::host_events::WheelInput;
use crate::machine::Effects;
use crate::popup::{PopupAnchorRect, PopupId, sanitize_scale_factor};
use crate::{GesturePhase, Mods, PointerButton};

use super::geometry::{X11Rect, physical_to_logical};

/// Standard X11 discrete wheel notch distance in logical points (matches Rune's wheel line).
pub(crate) const X11_WHEEL_LINE_POINTS: f32 = 40.0;

/// Ordered teardown sub-phase guaranteeing Vulkan `wgpu::Surface` destruction strictly precedes
/// `xcb_destroy_window`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum X11TeardownPhase {
    /// GPU `wgpu::Surface` must drop first before touching the X11 window.
    AwaitingSurfaceDrop,
    /// GPU surface has dropped; `unmap_window` + `destroy_window` may now execute.
    AwaitingWindowDestroy,
    /// The X server already destroyed the window (`DestroyNotify`); only GPU teardown remains.
    ExternalSurfaceOnly,
}

/// Explicit lifecycle state of a single native X11 `override_redirect` popup window.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum X11PopupState {
    /// No X11 window or GPU surface exists.
    #[default]
    Closed,
    /// Unmapped `override_redirect` X11 window and GPU surface exist; awaiting first GPU frame
    /// present before calling `MapWindow` + `Raise` + optional grab.
    Opening {
        physical_rect: X11Rect,
        logical_rect: PopupAnchorRect,
        scale_factor: f32,
        configure_serial: u32,
        grab_attached: bool,
        passive: bool,
    },
    /// Mapped `override_redirect` X11 popup window with a presented GPU frame.
    Open {
        physical_rect: X11Rect,
        logical_rect: PopupAnchorRect,
        scale_factor: f32,
        configure_serial: u32,
        grab_attached: bool,
        passive: bool,
    },
    /// Ordered teardown in progress; prevents rendering or `DestroyWindow` prior to GPU surface
    /// teardown.
    Closing { phase: X11TeardownPhase },
}

impl X11PopupState {
    pub(crate) const fn is_live(self) -> bool {
        matches!(self, Self::Opening { .. } | Self::Open { .. })
    }

    pub(crate) const fn is_open(self) -> bool {
        matches!(self, Self::Open { .. })
    }

    pub(crate) const fn physical_rect(self) -> Option<X11Rect> {
        match self {
            Self::Opening { physical_rect, .. } | Self::Open { physical_rect, .. } => {
                Some(physical_rect)
            }
            Self::Closed | Self::Closing { .. } => None,
        }
    }

    pub(crate) const fn logical_rect(self) -> Option<PopupAnchorRect> {
        match self {
            Self::Opening { logical_rect, .. } | Self::Open { logical_rect, .. } => {
                Some(logical_rect)
            }
            Self::Closed | Self::Closing { .. } => None,
        }
    }

    pub(crate) const fn scale_factor(self) -> Option<f32> {
        match self {
            Self::Opening { scale_factor, .. } | Self::Open { scale_factor, .. } => {
                Some(scale_factor)
            }
            Self::Closed | Self::Closing { .. } => None,
        }
    }

    pub(crate) const fn grab_attached(self) -> bool {
        match self {
            Self::Opening { grab_attached, .. } | Self::Open { grab_attached, .. } => grab_attached,
            Self::Closed | Self::Closing { .. } => false,
        }
    }

    pub(crate) const fn is_passive(self) -> bool {
        match self {
            Self::Opening { passive, .. } | Self::Open { passive, .. } => passive,
            Self::Closed | Self::Closing { .. } => false,
        }
    }
}

/// Inputs driving [`step_lifecycle`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum X11PopupEvent {
    BeginOpen {
        physical_rect: X11Rect,
        logical_rect: PopupAnchorRect,
        scale_factor: f32,
        configure_serial: u32,
        grab_attached: bool,
        passive: bool,
    },
    FramePresented {
        configure_serial: u32,
    },
    Reposition {
        physical_rect: X11Rect,
        logical_rect: PopupAnchorRect,
        scale_factor: f32,
        token: u32,
        configure_serial: u32,
    },
    ScaleChanged {
        physical_rect: X11Rect,
        scale_factor: f32,
    },
    SyncPhysicalSize {
        width: u32,
        height: u32,
    },
    BeginClose,
    SurfaceDropped,
    WindowDestroyed,
    ExternalDestroyed,
}

/// Ordered side effects emitted by [`step_lifecycle`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum X11PopupEffect {
    EmitConfigured { rect: PopupAnchorRect, serial: u32 },
    EmitRepositioned { token: u32 },
    MapAndRaise,
    ConfigureGeometry { rect: X11Rect },
    UnmapWindow,
    DropGpuSurface,
    DestroyWindow,
}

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
            };
            Effects::one(X11PopupEffect::MapAndRaise)
        }

        (
            X11PopupState::Open {
                grab_attached,
                passive,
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

/// Explicit X11 pointer + keyboard grab ownership state across a nested popup stack.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum X11GrabState {
    #[default]
    Ungrabbed,
    Grabbed {
        owner: PopupId,
        window: u32,
    },
}

impl X11GrabState {
    pub(crate) const fn owner(self) -> Option<PopupId> {
        match self {
            Self::Ungrabbed => None,
            Self::Grabbed { owner, .. } => Some(owner),
        }
    }

}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum X11GrabEvent {
    /// A newly mapped grabbed popup takes topmost grab ownership.
    Acquire { id: PopupId, window: u32 },
    /// A popup is closing; transfer grab down to `next_grab` if it owned the grab, else ungrab.
    ReleaseForPopup {
        id: PopupId,
        next_grab: Option<(PopupId, u32)>,
    },
    /// External grab break or host shutdown releases all grabs.
    ReleaseAll,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum X11GrabEffect {
    GrabInput { window: u32 },
    UngrabInput,
    EmitKeyboardFocus { id: PopupId, focused: bool },
}

/// Advances the X11 popup grab-ownership state machine.
pub(crate) fn step_grab(
    state: &mut X11GrabState,
    event: X11GrabEvent,
) -> Effects<X11GrabEffect> {
    match (*state, event) {
        (X11GrabState::Ungrabbed, X11GrabEvent::Acquire { id, window }) => {
            *state = X11GrabState::Grabbed { owner: id, window };
            Effects::two(
                X11GrabEffect::GrabInput { window },
                X11GrabEffect::EmitKeyboardFocus { id, focused: true },
            )
        }
        (
            X11GrabState::Grabbed { owner, .. },
            X11GrabEvent::Acquire { id, window },
        ) if owner != id => {
            *state = X11GrabState::Grabbed { owner: id, window };
            let mut out = Effects::two(
                X11GrabEffect::EmitKeyboardFocus {
                    id: owner,
                    focused: false,
                },
                X11GrabEffect::GrabInput { window },
            );
            out.push(X11GrabEffect::EmitKeyboardFocus { id, focused: true });
            out
        }
        (
            X11GrabState::Grabbed { owner, .. },
            X11GrabEvent::ReleaseForPopup {
                id,
                next_grab: Some((next_id, next_win)),
            },
        ) if owner == id => {
            *state = X11GrabState::Grabbed {
                owner: next_id,
                window: next_win,
            };
            // Omit redundant blur on the closing popup so `PopupHost` preserves parent focus
            // restore semantics when the root eventually closes.
            Effects::two(
                X11GrabEffect::GrabInput { window: next_win },
                X11GrabEffect::EmitKeyboardFocus {
                    id: next_id,
                    focused: true,
                },
            )
        }
        (
            X11GrabState::Grabbed { owner, .. },
            X11GrabEvent::ReleaseForPopup {
                id,
                next_grab: None,
            },
        ) if owner == id => {
            *state = X11GrabState::Ungrabbed;
            Effects::one(X11GrabEffect::UngrabInput)
        }
        (X11GrabState::Grabbed { owner, .. }, X11GrabEvent::ReleaseAll) => {
            *state = X11GrabState::Ungrabbed;
            Effects::two(
                X11GrabEffect::UngrabInput,
                X11GrabEffect::EmitKeyboardFocus {
                    id: owner,
                    focused: false,
                },
            )
        }
        _ => Effects::none(),
    }
}

/// Snapshot of a mapped X11 popup window for topmost-first root-coordinate hit-testing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct X11HitWindow {
    pub id: PopupId,
    pub rect: X11Rect,
    pub passive: bool,
    pub scale: f32,
}

/// Outcome of hit-testing a root-window X11 pointer position against all live popup windows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum X11PointerHit {
    InsidePopup {
        id: PopupId,
        local_x: f32,
        local_y: f32,
    },
    OutsideAllPopups,
}

/// Hit-tests root-window pixel `(root_x, root_y)` against `windows_bottom_to_top` in reverse
/// (topmost-first) z-order, skipping passive (click-through) popups.
pub(crate) fn hit_test_root_point(
    root_x: i32,
    root_y: i32,
    windows_bottom_to_top: &[X11HitWindow],
) -> X11PointerHit {
    for entry in windows_bottom_to_top.iter().rev() {
        if entry.passive {
            continue;
        }
        if entry.rect.contains_point(root_x, root_y) {
            let (local_x, local_y) =
                physical_to_logical(root_x - entry.rect.x, root_y - entry.rect.y, entry.scale);
            return X11PointerHit::InsidePopup {
                id: entry.id,
                local_x,
                local_y,
            };
        }
    }
    X11PointerHit::OutsideAllPopups
}

/// Decoded X11 `ButtonPress` / `ButtonRelease` action: either a pointer button or scroll wheel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum X11ButtonAction {
    Pointer(PointerButton),
    Wheel(WheelInput),
}

#[inline]
fn clean_zero(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

/// Translates an X11 button detail (`1..=9`) into a Rune [`PointerButton`] or discrete
/// [`WheelInput`] (buttons 4/5 vertical, 6/7 horizontal).
pub(crate) fn decode_x11_button(detail: u8, mods: Mods) -> Option<X11ButtonAction> {
    match detail {
        1 => Some(X11ButtonAction::Pointer(PointerButton::Primary)),
        2 => Some(X11ButtonAction::Pointer(PointerButton::Middle)),
        3 => Some(X11ButtonAction::Pointer(PointerButton::Secondary)),
        4 | 5 | 6 | 7 => {
            let (raw_x, raw_y) = match detail {
                4 => (0.0_f32, 1.0_f32),
                5 => (0.0, -1.0),
                6 => (1.0, 0.0),
                _ => (-1.0, 0.0),
            };
            let scaled_x = raw_x * X11_WHEEL_LINE_POINTS;
            let scaled_y = raw_y * X11_WHEEL_LINE_POINTS;
            let swap_shift = mods.shift && !mods.ctrl && scaled_x == 0.0 && scaled_y != 0.0;
            let (dx, dy, unrouted_dy) = if swap_shift {
                (scaled_y, 0.0, Some(clean_zero(scaled_y)))
            } else {
                (scaled_x, scaled_y, None)
            };
            Some(X11ButtonAction::Wheel(WheelInput {
                dx: clean_zero(dx),
                dy: clean_zero(dy),
                ticks: Some(clean_zero(raw_y)),
                unrouted_dy,
                page: false,
                mods,
                phase: GesturePhase::Moved,
                cancelled: false,
                precise: false,
                notch: true,
                pinch: true,
            }))
        }
        8 => Some(X11ButtonAction::Pointer(PointerButton::Back)),
        9 => Some(X11ButtonAction::Pointer(PointerButton::Forward)),
        other if other >= 10 => Some(X11ButtonAction::Pointer(PointerButton::Other(u16::from(
            other,
        )))),
        _ => None,
    }
}

#[cfg(test)]
#[path = "machine_tests.rs"]
mod tests;