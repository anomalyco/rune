//! Explicit X11 popup lifecycle, grab-ownership, pointer hit-testing, and button/wheel decoding
//! state machines.
//!
//! Kept free of `x11rb` imports so every state transition and teardown-ordering invariant is
//! verified by unit tests on all platforms.

#![cfg_attr(not(x11), allow(dead_code))]

use crate::input::host_events::{CompactOptF32, WheelInput};
use crate::machine::Effects;
use crate::popup::{PopupAnchorRect, PopupId};
use crate::{GesturePhase, KeyModifierState, Mods, PointerButton};

use super::geometry::{X11Rect, physical_to_logical};

mod lifecycle;
pub(crate) use lifecycle::step_lifecycle;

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
        /// Bitmask of pointer buttons pressed while targeting this popup (see
        /// [`pointer_button_bit`]).
        captured_buttons: u8,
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

    pub(crate) const fn captured_buttons(self) -> u8 {
        match self {
            Self::Open {
                captured_buttons, ..
            } => captured_buttons,
            Self::Closed | Self::Opening { .. } | Self::Closing { .. } => 0,
        }
    }

    pub(crate) fn set_captured_buttons(&mut self, bits: u8) {
        if let Self::Open {
            captured_buttons, ..
        } = self
        {
            *captured_buttons = bits;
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

/// Explicit X11 pointer + keyboard grab ownership state across a nested popup stack.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum X11GrabState {
    #[default]
    Ungrabbed,
    Grabbed {
        owner: PopupId,
        window: u32,
        last_modifiers: Option<(Mods, KeyModifierState)>,
    },
}

impl X11GrabState {
    pub(crate) const fn owner(self) -> Option<PopupId> {
        match self {
            Self::Ungrabbed => None,
            Self::Grabbed { owner, .. } => Some(owner),
        }
    }

    /// Records the latest modifier snapshot delivered to `id` and returns `true` when a
    /// `BackendEvent::KeyboardModifiers` update should be emitted ahead of the event.
    pub(crate) fn update_modifiers(
        &mut self,
        id: PopupId,
        next: (Mods, KeyModifierState),
    ) -> bool {
        match self {
            Self::Grabbed {
                owner,
                last_modifiers,
                ..
            } if *owner == id => {
                let changed = *last_modifiers != Some(next);
                *last_modifiers = Some(next);
                changed
            }
            _ => true,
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
            *state = X11GrabState::Grabbed {
                owner: id,
                window,
                last_modifiers: Some((Mods::default(), KeyModifierState::default())),
            };
            Effects::two(
                X11GrabEffect::GrabInput { window },
                X11GrabEffect::EmitKeyboardFocus { id, focused: true },
            )
        }
        (
            X11GrabState::Grabbed { owner, .. },
            X11GrabEvent::Acquire { id, window },
        ) if owner != id => {
            *state = X11GrabState::Grabbed {
                owner: id,
                window,
                last_modifiers: Some((Mods::default(), KeyModifierState::default())),
            };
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
                // Clear so the restored popup resyncs once on its next key event after focus loss.
                last_modifiers: None,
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

/// Active pointer-button capture owner and its pressed-button bitmask.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct X11PointerCapture {
    pub window: X11HitWindow,
    pub buttons: u8,
}

/// Ordered pointer-routing side effects emitted by [`route_x11_pointer_motion`] and
/// [`route_x11_pointer_button`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum X11PointerEffect {
    Enter {
        id: PopupId,
        x: f32,
        y: f32,
    },
    Motion {
        id: PopupId,
        x: f32,
        y: f32,
    },
    Leave {
        id: PopupId,
    },
    SetCapture {
        id: PopupId,
        buttons: u8,
    },
    Button {
        id: PopupId,
        button: PointerButton,
        pressed: bool,
        x: f32,
        y: f32,
    },
    Wheel {
        id: PopupId,
        x: f32,
        y: f32,
        wheel: WheelInput,
    },
    OutsidePress,
}

/// Maps a [`PointerButton`] to its non-zero bit in `X11PopupState::Open::captured_buttons`.
pub(crate) const fn pointer_button_bit(button: PointerButton) -> u8 {
    match button {
        PointerButton::Primary => 1 << 0,
        PointerButton::Secondary => 1 << 1,
        PointerButton::Middle => 1 << 2,
        PointerButton::Back => 1 << 3,
        PointerButton::Forward => 1 << 4,
        PointerButton::Other(n) => match n {
            10 => 1 << 5,
            11 => 1 << 6,
            _ => 1 << 7,
        },
    }
}

/// Projects root-window pixel `(root_x, root_y)` into a popup's logical coordinate space,
/// preserving negative and out-of-bounds offsets during off-popup pointer drags.
///
/// Non-positive or non-finite `scale` values fall back to `1.0` so results never become `NaN` or
/// infinite.
pub(crate) fn project_root_to_popup(
    root_x: i32,
    root_y: i32,
    rect: X11Rect,
    scale: f32,
) -> (f32, f32) {
    let safe_scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let (x, y) = physical_to_logical(
        root_x.saturating_sub(rect.x),
        root_y.saturating_sub(rect.y),
        safe_scale,
    );
    (clean_zero(x), clean_zero(y))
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
            let (local_x, local_y) = project_root_to_popup(root_x, root_y, entry.rect, entry.scale);
            return X11PointerHit::InsidePopup {
                id: entry.id,
                local_x,
                local_y,
            };
        }
    }
    X11PointerHit::OutsideAllPopups
}

/// Routes an X11 `MotionNotify` at root-window pixel `(root_x, root_y)`.
///
/// While an open popup holds `capture.buttons != 0`, motion stays projected into that popup and
/// `hovered` remains pinned until all captured buttons release.
pub(crate) fn route_x11_pointer_motion(
    root_x: i32,
    root_y: i32,
    windows_bottom_to_top: &[X11HitWindow],
    capture: Option<X11PointerCapture>,
    hovered: &mut Option<PopupId>,
) -> Effects<X11PointerEffect> {
    if let Some(cap) = capture
        && cap.buttons != 0
    {
        let (x, y) = project_root_to_popup(root_x, root_y, cap.window.rect, cap.window.scale);
        return Effects::one(X11PointerEffect::Motion {
            id: cap.window.id,
            x,
            y,
        });
    }
    match hit_test_root_point(root_x, root_y, windows_bottom_to_top) {
        X11PointerHit::InsidePopup {
            id,
            local_x,
            local_y,
        } => {
            if *hovered != Some(id) {
                let mut out = Effects::none();
                if let Some(prev) = hovered.replace(id) {
                    out.push(X11PointerEffect::Leave { id: prev });
                }
                out.push(X11PointerEffect::Enter {
                    id,
                    x: local_x,
                    y: local_y,
                });
                out
            } else {
                Effects::one(X11PointerEffect::Motion {
                    id,
                    x: local_x,
                    y: local_y,
                })
            }
        }
        X11PointerHit::OutsideAllPopups => {
            if let Some(prev) = hovered.take() {
                Effects::one(X11PointerEffect::Leave { id: prev })
            } else {
                Effects::none()
            }
        }
    }
}

fn reconcile_hover_after_release(
    owner: PopupId,
    root_x: i32,
    root_y: i32,
    windows_bottom_to_top: &[X11HitWindow],
    hovered: &mut Option<PopupId>,
    out: &mut Effects<X11PointerEffect>,
) {
    match hit_test_root_point(root_x, root_y, windows_bottom_to_top) {
        X11PointerHit::InsidePopup {
            id: hit_id,
            local_x,
            local_y,
        } => {
            *hovered = Some(hit_id);
            if hit_id != owner {
                out.push(X11PointerEffect::Leave { id: owner });
                out.push(X11PointerEffect::Enter {
                    id: hit_id,
                    x: local_x,
                    y: local_y,
                });
            }
        }
        X11PointerHit::OutsideAllPopups => {
            *hovered = None;
            out.push(X11PointerEffect::Leave { id: owner });
        }
    }
}

/// Routes a decoded X11 `ButtonPress` or `ButtonRelease` action at root-window pixel
/// `(root_x, root_y)`.
///
/// While `capture` holds `buttons != 0`, pointer button presses (chording) and releases remain
/// routed to that owner so two popups never capture simultaneously. When the final captured button
/// releases, `hovered` is reconciled against the live hit-test at `(root_x, root_y)` after the
/// release effect.
pub(crate) fn route_x11_pointer_button(
    action: X11ButtonAction,
    pressed: bool,
    root_x: i32,
    root_y: i32,
    windows_bottom_to_top: &[X11HitWindow],
    capture: Option<X11PointerCapture>,
    hovered: &mut Option<PopupId>,
) -> Effects<X11PointerEffect> {
    if let X11ButtonAction::Pointer(button) = action
        && let Some(cap) = capture
        && cap.buttons != 0
    {
        let owner = cap.window.id;
        let (x, y) = project_root_to_popup(root_x, root_y, cap.window.rect, cap.window.scale);
        let bit = pointer_button_bit(button);
        let next_buttons = if pressed {
            cap.buttons | bit
        } else {
            cap.buttons & !bit
        };
        let mut out = Effects::none();
        if next_buttons != cap.buttons {
            out.push(X11PointerEffect::SetCapture {
                id: owner,
                buttons: next_buttons,
            });
        }
        out.push(X11PointerEffect::Button {
            id: owner,
            button,
            pressed,
            x,
            y,
        });
        if !pressed && next_buttons == 0 {
            reconcile_hover_after_release(
                owner,
                root_x,
                root_y,
                windows_bottom_to_top,
                hovered,
                &mut out,
            );
        } else {
            *hovered = Some(owner);
        }
        return out;
    }

    match hit_test_root_point(root_x, root_y, windows_bottom_to_top) {
        X11PointerHit::InsidePopup {
            id,
            local_x,
            local_y,
        } => match action {
            X11ButtonAction::Pointer(button) => {
                let mut out = Effects::none();
                if pressed {
                    *hovered = Some(id);
                    out.push(X11PointerEffect::SetCapture {
                        id,
                        buttons: pointer_button_bit(button),
                    });
                }
                out.push(X11PointerEffect::Button {
                    id,
                    button,
                    pressed,
                    x: local_x,
                    y: local_y,
                });
                out
            }
            X11ButtonAction::Wheel(wheel) if pressed => Effects::one(X11PointerEffect::Wheel {
                id,
                x: local_x,
                y: local_y,
                wheel,
            }),
            X11ButtonAction::Wheel(_) => Effects::none(),
        },
        X11PointerHit::OutsideAllPopups => {
            if pressed && matches!(action, X11ButtonAction::Pointer(_)) {
                Effects::one(X11PointerEffect::OutsidePress)
            } else {
                Effects::none()
            }
        }
    }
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
        4..=7 => {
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
                ticks: CompactOptF32::some(clean_zero(raw_y)),
                ticks_x: CompactOptF32::some(clean_zero(raw_x)),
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