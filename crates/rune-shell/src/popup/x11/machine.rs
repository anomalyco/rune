//! Explicit X11 popup lifecycle, grab-ownership, pointer hit-testing, and button/wheel decoding
//! state machines.
//!
//! Kept free of `x11rb` imports so every state transition and teardown-ordering invariant is
//! verified by unit tests on all platforms.

#![cfg_attr(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")), allow(dead_code))]

use crate::input::host_events::{CompactOptF32, WheelInput, WheelSourceKind};
use crate::machine::Effects;
use crate::popup::{PopupAnchorRect, PopupId};
use crate::{GesturePhase, KeyModifierState, Mods, PointerButton};

use super::geometry::{X11Rect, physical_to_logical};

#[doc(hidden)] pub mod lifecycle;
#[doc(hidden)] pub use lifecycle::{X11ParentMoveEntry, X11ParentMovePlan, plan_x11_parent_move, step_lifecycle, step_reactive_move};

/// Standard X11 discrete wheel notch distance in logical points (matches Rune's wheel line).
#[doc(hidden)] pub const X11_WHEEL_LINE_POINTS: f32 = 40.0;

/// Ordered teardown sub-phase guaranteeing Vulkan `wgpu::Surface` destruction strictly precedes
/// `xcb_destroy_window`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub enum X11TeardownPhase {
    /// GPU `wgpu::Surface` must drop first before touching the X11 window.
    AwaitingSurfaceDrop,
    /// GPU surface has dropped; `unmap_window` + `destroy_window` may now execute.
    AwaitingWindowDestroy,
    /// The X server already destroyed the window (`DestroyNotify`); only GPU teardown remains.
    ExternalSurfaceOnly,
}

/// Explicit lifecycle state of a single native X11 `override_redirect` popup window.
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum X11PopupState {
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
        /// Pointer buttons currently pressed while targeting this popup.
        captured_buttons: X11CapturedButtons,
    },
    /// Ordered teardown in progress; prevents rendering or `DestroyWindow` prior to GPU surface
    /// teardown.
    Closing { phase: X11TeardownPhase },
}

impl X11PopupState {
    #[doc(hidden)] pub const fn is_live(&self) -> bool {
        matches!(self, Self::Opening { .. } | Self::Open { .. })
    }

    #[doc(hidden)] pub const fn is_open(&self) -> bool {
        matches!(self, Self::Open { .. })
    }

    #[doc(hidden)] pub const fn physical_rect(&self) -> Option<X11Rect> {
        match self {
            Self::Opening { physical_rect, .. } | Self::Open { physical_rect, .. } => {
                Some(*physical_rect)
            }
            Self::Closed | Self::Closing { .. } => None,
        }
    }

    #[doc(hidden)] pub const fn logical_rect(&self) -> Option<PopupAnchorRect> {
        match self {
            Self::Opening { logical_rect, .. } | Self::Open { logical_rect, .. } => {
                Some(*logical_rect)
            }
            Self::Closed | Self::Closing { .. } => None,
        }
    }

    #[doc(hidden)] pub const fn scale_factor(&self) -> Option<f32> {
        match self {
            Self::Opening { scale_factor, .. } | Self::Open { scale_factor, .. } => {
                Some(*scale_factor)
            }
            Self::Closed | Self::Closing { .. } => None,
        }
    }

    #[doc(hidden)] pub const fn grab_attached(&self) -> bool {
        match self {
            Self::Opening { grab_attached, .. } | Self::Open { grab_attached, .. } => {
                *grab_attached
            }
            Self::Closed | Self::Closing { .. } => false,
        }
    }

    #[doc(hidden)] pub const fn is_passive(&self) -> bool {
        match self {
            Self::Opening { passive, .. } | Self::Open { passive, .. } => *passive,
            Self::Closed | Self::Closing { .. } => false,
        }
    }

    #[doc(hidden)] pub fn captured_buttons(&self) -> &X11CapturedButtons {
        match self {
            Self::Open {
                captured_buttons, ..
            } => captured_buttons,
            Self::Closed | Self::Opening { .. } | Self::Closing { .. } => &EMPTY_CAPTURED_BUTTONS,
        }
    }

    #[doc(hidden)] pub fn set_captured_buttons(&mut self, buttons: X11CapturedButtons) {
        if let Self::Open {
            captured_buttons, ..
        } = self
        {
            *captured_buttons = buttons;
        }
    }

    #[doc(hidden)] pub fn clear_captured_buttons(&mut self) {
        if let Self::Open {
            captured_buttons, ..
        } = self
        {
            captured_buttons.clear();
        }
    }
}

/// Inputs driving [`step_lifecycle`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum X11PopupEvent {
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
#[doc(hidden)] pub enum X11PopupEffect {
    EmitConfigured { rect: PopupAnchorRect, serial: u32 },
    EmitRepositioned { token: u32 },
    MapAndRaise,
    ConfigureGeometry { rect: X11Rect },
    UnmapWindow,
    DropGpuSurface,
    DestroyWindow,
}

#[doc(hidden)] pub mod grab;
#[doc(hidden)] pub use grab::{X11PointerAllow, decide_x11_pointer_allow};

/// Explicit X11 pointer + keyboard grab ownership state across a nested popup stack.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum X11GrabState {
    #[default]
    Ungrabbed,
    Grabbed {
        owner: PopupId,
        window: u32,
        last_modifiers: Option<(Mods, KeyModifierState)>,
        held_mod_sides: u8,
    },
}

impl X11GrabState {
    #[doc(hidden)] pub const fn owner(self) -> Option<PopupId> {
        match self {
            Self::Ungrabbed => None,
            Self::Grabbed { owner, .. } => Some(owner),
        }
    }

    /// Returns the grab-scoped left/right modifier side bitmask while a popup owns the grab.
    #[doc(hidden)] pub fn held_mod_sides_mut(&mut self) -> Option<&mut u8> {
        match self {
            Self::Ungrabbed => None,
            Self::Grabbed { held_mod_sides, .. } => Some(held_mod_sides),
        }
    }

    /// Records the latest modifier snapshot delivered to `id` and returns `true` when a
    /// `BackendEvent::KeyboardModifiers` update should be emitted ahead of the event.
    #[doc(hidden)] pub fn update_modifiers(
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
#[doc(hidden)] pub enum X11GrabEvent {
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
#[doc(hidden)] pub enum X11GrabEffect {
    GrabInput { window: u32 },
    UngrabInput,
    EmitKeyboardFocus { id: PopupId, focused: bool },
}

/// Advances the X11 popup grab-ownership state machine.
#[doc(hidden)] pub fn step_grab(
    state: &mut X11GrabState,
    event: X11GrabEvent,
) -> Effects<X11GrabEffect> {
    match (*state, event) {
        (X11GrabState::Ungrabbed, X11GrabEvent::Acquire { id, window }) => {
            *state = X11GrabState::Grabbed {
                owner: id,
                window,
                last_modifiers: Some((Mods::default(), KeyModifierState::default())),
                held_mod_sides: 0,
            };
            Effects::two(
                X11GrabEffect::GrabInput { window },
                X11GrabEffect::EmitKeyboardFocus { id, focused: true },
            )
        }
        (
            X11GrabState::Grabbed {
                owner,
                held_mod_sides,
                ..
            },
            X11GrabEvent::Acquire { id, window },
        ) if owner != id => {
            *state = X11GrabState::Grabbed {
                owner: id,
                window,
                last_modifiers: Some((Mods::default(), KeyModifierState::default())),
                held_mod_sides,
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
            X11GrabState::Grabbed {
                owner,
                held_mod_sides,
                ..
            },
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
                held_mod_sides,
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
#[doc(hidden)] pub struct X11HitWindow {
    pub id: PopupId,
    pub rect: X11Rect,
    pub passive: bool,
    pub scale: f32,
}

/// Outcome of hit-testing a root-window X11 pointer position against all live popup windows.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum X11PointerHit {
    InsidePopup {
        id: PopupId,
        local_x: f32,
        local_y: f32,
    },
    OutsideAllPopups,
}

/// Set of pointer buttons captured by an open X11 popup without collisions across `Other(u16)`.
///
/// The five standard buttons fit in one byte (`standard`) with zero heap allocation; extra
/// [`PointerButton::Other`] codes stay sorted and deduplicated in `extra`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct X11CapturedButtons {
    #[doc(hidden)] pub standard: u8,
    #[doc(hidden)] pub extra: Vec<u16>,
}

#[doc(hidden)] pub static EMPTY_CAPTURED_BUTTONS: X11CapturedButtons = X11CapturedButtons::EMPTY;

impl X11CapturedButtons {
    #[doc(hidden)] pub const EMPTY: Self = Self { standard: 0, extra: Vec::new() };

    #[doc(hidden)] pub fn single(button: PointerButton) -> Self {
        let mut set = Self::EMPTY;
        set.insert(button);
        set
    }

    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.standard == 0 && self.extra.is_empty()
    }

    #[doc(hidden)] pub fn insert(&mut self, button: PointerButton) -> bool {
        match button {
            PointerButton::Other(code) => match self.extra.binary_search(&code) {
                Ok(_) => false,
                Err(idx) => { self.extra.insert(idx, code); true }
            },
            other => {
                let bit = standard_button_bit(other);
                let added = (self.standard & bit) == 0;
                self.standard |= bit;
                added
            }
        }
    }

    #[doc(hidden)] pub fn remove(&mut self, button: PointerButton) -> bool {
        match button {
            PointerButton::Other(code) => {
                let Ok(idx) = self.extra.binary_search(&code) else {
                    return false;
                };
                self.extra.remove(idx);
                true
            }
            other => {
                let bit = standard_button_bit(other);
                let removed = (self.standard & bit) != 0;
                self.standard &= !bit;
                removed
            }
        }
    }

    #[doc(hidden)] pub fn clear(&mut self) {
        self.standard = 0;
        self.extra.clear();
    }
}

#[doc(hidden)] pub const fn standard_button_bit(button: PointerButton) -> u8 {
    match button {
        PointerButton::Primary => 1 << 0,
        PointerButton::Secondary => 1 << 1,
        PointerButton::Middle => 1 << 2,
        PointerButton::Back => 1 << 3,
        PointerButton::Forward => 1 << 4,
        PointerButton::Other(_) | _ => 0,
    }
}

/// Active pointer-button capture owner and its pressed-button set.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct X11PointerCapture {
    pub window: X11HitWindow,
    pub buttons: X11CapturedButtons,
}

/// Ordered pointer-routing side effects emitted by [`route_x11_pointer_motion`] and
/// [`route_x11_pointer_button`].
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub enum X11PointerEffect {
    Enter { id: PopupId, x: f32, y: f32 },
    Motion { id: PopupId, x: f32, y: f32 },
    Leave { id: PopupId },
    SetCapture { id: PopupId, buttons: X11CapturedButtons },
    Button { id: PopupId, button: PointerButton, pressed: bool, x: f32, y: f32 },
    Wheel { id: PopupId, x: f32, y: f32, wheel: WheelInput },
    OutsidePress,
}

/// Projects root-window pixel `(root_x, root_y)` into a popup's logical coordinate space,
/// preserving negative and out-of-bounds offsets during off-popup pointer drags.
///
/// Non-positive or non-finite `scale` values fall back to `1.0` so results never become `NaN` or
/// infinite.
#[doc(hidden)] pub fn project_root_to_popup(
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
#[doc(hidden)] pub fn hit_test_root_point(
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

#[doc(hidden)] pub fn move_hover_to(
    id: PopupId,
    x: f32,
    y: f32,
    hovered: &mut Option<PopupId>,
    out: &mut Effects<X11PointerEffect>,
) {
    if let Some(prev) = hovered.replace(id) {
        out.push(X11PointerEffect::Leave { id: prev });
    }
    out.push(X11PointerEffect::Enter { id, x, y });
}

/// Clears captured pointer buttons on all `states`, emitting `Leave` for `hovered` if any popup
/// held an active capture whose `LeaveNotify` may have been suppressed while grabbed.
#[doc(hidden)] pub fn clear_x11_pointer_capture<'a>(
    states: impl IntoIterator<Item = &'a mut X11PopupState>,
    hovered: &mut Option<PopupId>,
) -> Effects<X11PointerEffect> {
    let mut had_capture = false;
    for state in states {
        if !state.captured_buttons().is_empty() {
            state.clear_captured_buttons();
            had_capture = true;
        }
    }
    if had_capture
        && let Some(id) = hovered.take()
    {
        Effects::one(X11PointerEffect::Leave { id })
    } else {
        Effects::none()
    }
}

/// Routes an X11 `MotionNotify` at root-window pixel `(root_x, root_y)`.
///
/// While an open popup holds non-empty `capture.buttons`, motion stays projected into that popup
/// and `hovered` remains pinned until all captured buttons release.
#[doc(hidden)] pub fn route_x11_pointer_motion(
    root_x: i32,
    root_y: i32,
    windows_bottom_to_top: &[X11HitWindow],
    capture: Option<&X11PointerCapture>,
    hovered: &mut Option<PopupId>,
) -> Effects<X11PointerEffect> {
    if let Some(cap) = capture
        && !cap.buttons.is_empty()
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
                move_hover_to(id, local_x, local_y, hovered, &mut out);
                out
            } else {
                Effects::one(X11PointerEffect::Motion {
                    id,
                    x: local_x,
                    y: local_y,
                })
            }
        }
        X11PointerHit::OutsideAllPopups => hovered
            .take()
            .map_or_else(Effects::none, |id| Effects::one(X11PointerEffect::Leave { id })),
    }
}

#[doc(hidden)] pub fn reconcile_hover_after_release(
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
/// While `capture` holds non-empty `buttons`, pointer button presses (chording) and releases
/// remain routed to that owner so two popups never capture simultaneously. When the final captured
/// button releases, `hovered` is reconciled against the live hit-test at `(root_x, root_y)` after
/// the release effect. An uncaptured release over another popup reconciles `hovered` before
/// emitting `Button` so backend hover stays synchronized with `PopupHost`.
#[doc(hidden)] pub fn route_x11_pointer_button(
    action: X11ButtonAction,
    pressed: bool,
    root_x: i32,
    root_y: i32,
    windows_bottom_to_top: &[X11HitWindow],
    capture: Option<&X11PointerCapture>,
    hovered: &mut Option<PopupId>,
) -> Effects<X11PointerEffect> {
    if let X11ButtonAction::Pointer(button) = action
        && let Some(cap) = capture
        && !cap.buttons.is_empty()
    {
        let owner = cap.window.id;
        let (x, y) = project_root_to_popup(root_x, root_y, cap.window.rect, cap.window.scale);
        let mut next_buttons = cap.buttons.clone();
        let changed = if pressed {
            next_buttons.insert(button)
        } else {
            next_buttons.remove(button)
        };
        let cleared = next_buttons.is_empty();
        let mut out = Effects::none();
        if changed {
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
        if !pressed && cleared {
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
                        buttons: X11CapturedButtons::single(button),
                    });
                } else if *hovered != Some(id) {
                    move_hover_to(id, local_x, local_y, hovered, &mut out);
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
#[doc(hidden)] pub enum X11ButtonAction {
    Pointer(PointerButton),
    Wheel(WheelInput),
}

#[inline]
#[doc(hidden)] pub fn clean_zero(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

/// Translates an X11 button detail (`1..=9`) into a Rune [`PointerButton`] or discrete
/// [`WheelInput`] (buttons 4/5 vertical, 6/7 horizontal).
#[doc(hidden)] pub fn decode_x11_button(detail: u8, mods: Mods) -> Option<X11ButtonAction> {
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
                source: WheelSourceKind::Known,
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
