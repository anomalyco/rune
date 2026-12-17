//! Windows touch keyboard invocation (`ITipInvocation` / `CLSID_UIHostNoLaunch`) and bottom
//! overlap reporting (`IFrameworkInputPane` / `IFrameworkInputPaneHandler`) feeding
//! `Cx::keyboard_inset()`.
//!
//! Pure geometry, DPI conversion, COM apartment balance classification, and visibility/invocation
//! policy live here without `unsafe` so they compile and unit-test on every target. On Windows,
//! `native` initializes COM STA, registers an `IFrameworkInputPaneHandler` for the window's
//! `HWND`, wakes the host through `paint_wake::request_internal_paint` on `Showing`/`Hiding`,
//! and invokes `ITipInvocation::Toggle(hwnd)` only when a touch tap focuses an editable field
//! (never on mouse/keyboard focus, `InputMode::None`, already-visible panes, or while a hardware
//! keyboard is driving input).

use crate::machine::Effects;

/// `RPC_E_CHANGED_MODE` (`HRESULT` `0x8001_0106`).
#[doc(hidden)] pub const RPC_E_CHANGED_MODE_HR: i32 = 0x8001_0106_u32 as i32;

/// Standard Windows 100% DPI baseline (`USER_DEFAULT_SCREEN_DPI`).
#[doc(hidden)] pub const DEFAULT_DPI: f32 = 96.0;

/// Physical-pixel rectangle in desktop screen coordinates (matching Win32 `RECT`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct ScreenRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl ScreenRect {
    /// Empty rectangle at the origin (reported by Windows when the input pane is hidden or floating).
    #[doc(hidden)] pub const EMPTY: Self = Self {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };

    /// Constructs a screen-coordinate rectangle from Win32 `RECT` edges.
    #[inline]
    #[doc(hidden)] pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    /// Constructs a normalized rectangle from two opposite screen-space corners (handling RTL
    /// mirrored client rects where `ClientToScreen` can swap left and right).
    #[inline]
    #[doc(hidden)] pub const fn from_corners(a: (i32, i32), b: (i32, i32)) -> Self {
        let (left, right) = if a.0 <= b.0 { (a.0, b.0) } else { (b.0, a.0) };
        let (top, bottom) = if a.1 <= b.1 { (a.1, b.1) } else { (b.1, a.1) };
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    /// Non-negative width in physical pixels without `i32` overflow.
    #[inline]
    #[doc(hidden)] pub const fn width(self) -> i64 {
        let span = (self.right as i64) - (self.left as i64);
        if span > 0 { span } else { 0 }
    }

    /// Non-negative height in physical pixels without `i32` overflow.
    #[inline]
    #[doc(hidden)] pub const fn height(self) -> i64 {
        let span = (self.bottom as i64) - (self.top as i64);
        if span > 0 { span } else { 0 }
    }

    /// Whether the rectangle has zero or negative area (hidden, minimized, or floating pane).
    #[inline]
    #[doc(hidden)] pub const fn is_empty(self) -> bool {
        self.width() == 0 || self.height() == 0
    }
}

/// Converts a Win32 per-window DPI value (`GetDpiForWindow`) into a logical DPI scale factor,
/// falling back to `fallback_scale` (or `1.0`) when `dpi == 0`.
#[inline]
#[doc(hidden)] pub fn dpi_to_scale(dpi: u32, fallback_scale: f32) -> f32 {
    if dpi > 0 {
        (dpi as f32) / DEFAULT_DPI
    } else if fallback_scale.is_finite() && fallback_scale > 0.0 {
        fallback_scale
    } else {
        1.0
    }
}

/// Computes the bottom software-keyboard overlap inset in logical window points from the
/// window's screen-space `client` rect, the `IFrameworkInputPane` screen-space `pane` rect, and
/// the window's `dpi_scale` (`dpi / 96.0`).
///
/// Returns `0.0` when `dpi_scale` is non-finite or non-positive, when either rectangle is empty
/// (including hidden or floating Windows touch keyboards, which report an empty rect), or when
/// the two rectangles do not intersect (for example, on another monitor or above the keyboard).
/// Uses `i64` coordinate arithmetic so negative multi-monitor coordinates never overflow, and
/// clamps full-window overlap to the client height in logical points.
#[doc(hidden)] pub fn keyboard_inset_from_rects(
    client: ScreenRect,
    pane: ScreenRect,
    dpi_scale: f32,
) -> f32 {
    if !dpi_scale.is_finite() || dpi_scale <= 0.0 {
        return 0.0;
    }
    if client.is_empty() || pane.is_empty() {
        return 0.0;
    }
    let c_left = i64::from(client.left);
    let c_top = i64::from(client.top);
    let c_right = i64::from(client.right);
    let c_bottom = i64::from(client.bottom);

    let p_left = i64::from(pane.left);
    let p_top = i64::from(pane.top);
    let p_right = i64::from(pane.right);
    let p_bottom = i64::from(pane.bottom);

    let ix0 = c_left.max(p_left);
    let ix1 = c_right.min(p_right);
    let iy0 = c_top.max(p_top);
    let iy1 = c_bottom.min(p_bottom);
    if ix1 <= ix0 || iy1 <= iy0 {
        return 0.0;
    }

    let client_h = client.height();
    let overlap_px = (c_bottom - iy0).clamp(0, client_h);
    let logical = (overlap_px as f32) / dpi_scale;
    if logical.is_finite() && logical > 0.0 {
        logical
    } else {
        0.0
    }
}

/// Outcome of calling `CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ComInit {
    /// `S_OK` or `S_FALSE`; balance with `CoUninitialize` after releasing all COM pointers.
    NeedsUninit,
    /// `RPC_E_CHANGED_MODE`; thread is already MTA. Do not call `CoUninitialize`.
    WrongApartment,
    /// Other failure `HRESULT`; do not call `CoUninitialize`.
    Failed,
}

/// Classifies a `CoInitializeEx` `HRESULT` according to COM's `CoUninitialize` contract.
#[inline]
#[doc(hidden)] pub const fn classify_com_init_hr(hr: i32) -> ComInit {
    if hr >= 0 {
        ComInit::NeedsUninit
    } else if hr == RPC_E_CHANGED_MODE_HR {
        ComInit::WrongApartment
    } else {
        ComInit::Failed
    }
}

/// Idempotent balance tracker for one STA `CoInitializeEx` / `CoUninitialize` pair.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct ComApartmentState {
    #[doc(hidden)] pub needs_uninit: bool,
}

impl ComApartmentState {
    #[doc(hidden)] pub const fn initialized() -> Self {
        Self { needs_uninit: true }
    }

    #[doc(hidden)] pub fn take_uninit(&mut self) -> bool {
        std::mem::take(&mut self.needs_uninit)
    }
}

/// Runs a COM callback body inside `catch_unwind` so panics never unwind across `extern "system"`.
#[doc(hidden)] pub fn run_com_guarded(f: impl FnOnce()) -> bool {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(()) => true,
        Err(_) => {
            eprintln!("rune: FrameworkInputPane callback panicked");
            false
        }
    }
}

/// Observed visibility lifecycle of the Windows touch keyboard (`IFrameworkInputPane`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum PaneVisibility {
    /// Input pane is hidden.
    #[default]
    Hidden,
    /// Rune called `ITipInvocation::Toggle` to show the pane and is awaiting `Showing`.
    ShowPending,
    /// `Showing` (or a non-empty initial/live `Location`) was observed.
    Visible {
        /// `true` when Rune invoked the pane via a touch tap (eligible for auto-dismiss when
        /// editable focus leaves); `false` when opened externally by the user or OS.
        invoked_by_rune: bool,
    },
    /// Rune called `ITipInvocation::Toggle` to hide the pane and is awaiting `Hiding`.
    HidePending,
}

/// Pure state machine tracking Windows touch keyboard visibility, cached screen location,
/// computed logical bottom inset, and hardware-keyboard suppression.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct State {
    #[doc(hidden)] pub visibility: PaneVisibility,
    #[doc(hidden)] pub pane_rect: ScreenRect,
    #[doc(hidden)] pub inset: f32,
    #[doc(hidden)] pub hardware_keyboard_active: bool,
}

impl State {
    /// Whether the pane is currently known or expected to be visible.
    #[inline]
    #[doc(hidden)] pub const fn is_visible(&self) -> bool {
        matches!(
            self.visibility,
            PaneVisibility::Visible { .. } | PaneVisibility::ShowPending
        )
    }

    /// Whether geometry refreshes need to query Win32 client rect / DPI (skipped on idle hidden
    /// frames for zero per-frame syscall overhead).
    #[cfg(target_os = "windows")]
    #[inline]
    #[doc(hidden)] pub const fn tracks_overlap(&self) -> bool {
        !self.pane_rect.is_empty() || self.inset > 0.0
    }

    /// Whether `SyncFocus` is about to consider calling `ITipInvocation::Toggle` and should probe
    /// live `IFrameworkInputPane::Location()` first to guarantee `Toggle` never inverts state.
    #[inline]
    #[doc(hidden)] pub const fn needs_live_location_probe(
        &self,
        window_focused: bool,
        editable: bool,
        field_tap: bool,
    ) -> bool {
        if !window_focused {
            return false;
        }
        let wants_show = field_tap
            && editable
            && !self.hardware_keyboard_active
            && matches!(self.visibility, PaneVisibility::Hidden);
        let wants_hide = !editable
            && matches!(
                self.visibility,
                PaneVisibility::Visible {
                    invoked_by_rune: true
                }
            );
        wants_show || wants_hide
    }
}

/// Events stepping [`State`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum Event {
    /// `IFrameworkInputPaneHandler::Showing(rect)` (or non-empty initial `Location()`).
    Showing(ScreenRect),
    /// `IFrameworkInputPaneHandler::Hiding`.
    Hiding,
    /// Recomputes `inset` for the window's live screen-space client rect and DPI scale.
    SyncGeometry { client: ScreenRect, dpi_scale: f32 },
    /// Reconciles runtime editable focus and touch-tap intent with `ITipInvocation`.
    SyncFocus {
        window_focused: bool,
        editable: bool,
        field_tap: bool,
        live_pane_rect: Option<ScreenRect>,
        client: ScreenRect,
        dpi_scale: f32,
    },
    /// A key press arrived from the OS; if the touch keyboard is hidden, a hardware keyboard is
    /// driving input so touch taps will not pop up the software keyboard.
    HardwareKeyPressed,
    /// `WM_SETTINGCHANGE` transitioned into slate/tablet posture, clearing hardware-keyboard
    /// suppression.
    TabletModeEntered,
    /// `ITipInvocation::Toggle` failed (for example on headless/Wine/Server SKUs); roll back any
    /// pending visibility transition.
    ToggleFailed,
    /// Window closed or destroyed; clear visibility and reset `inset` to `0.0`.
    WindowDestroyed,
}

/// Side effects requested by [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Effect {
    /// Invoke `ITipInvocation::Toggle(hwnd)`.
    TogglePane,
    /// Schedule an internal paint wake so the host flushes the updated `keyboard_inset`.
    RequestWake,
}

/// Advances the touch keyboard state machine by one [`Event`].
#[doc(hidden)] pub fn step(state: &mut State, event: Event) -> Effects<Effect> {
    let mut effects = Effects::none();
    match event {
        Event::Showing(rect) => {
            let invoked_by_rune = matches!(
                state.visibility,
                PaneVisibility::ShowPending
                    | PaneVisibility::Visible {
                        invoked_by_rune: true
                    }
            );
            state.visibility = PaneVisibility::Visible { invoked_by_rune };
            state.pane_rect = rect;
            // Opening the touch keyboard explicitly re-enables touch keyboard tracking.
            state.hardware_keyboard_active = false;
            effects.push(Effect::RequestWake);
        }
        Event::Hiding => {
            state.visibility = PaneVisibility::Hidden;
            state.pane_rect = ScreenRect::EMPTY;
            state.inset = 0.0;
            effects.push(Effect::RequestWake);
        }
        Event::SyncGeometry { client, dpi_scale } => {
            state.inset = keyboard_inset_from_rects(client, state.pane_rect, dpi_scale);
        }
        Event::SyncFocus {
            window_focused,
            editable,
            field_tap,
            live_pane_rect,
            client,
            dpi_scale,
        } => {
            if !window_focused {
                // Never call `Toggle` when unfocused: the user may have tapped another app's field.
                if state.visibility == PaneVisibility::ShowPending {
                    state.visibility = PaneVisibility::Hidden;
                }
                return effects;
            }
            if !editable {
                match state.visibility {
                    PaneVisibility::ShowPending => {
                        state.visibility = PaneVisibility::Hidden;
                    }
                    PaneVisibility::Visible {
                        invoked_by_rune: true,
                    } => {
                        // Only toggle to hide when live `Location()` confirms the pane is still
                        // shown; if it is already empty/dismissed, avoid accidentally opening it.
                        match live_pane_rect {
                            Some(rect) if !rect.is_empty() => {
                                state.visibility = PaneVisibility::HidePending;
                                effects.push(Effect::TogglePane);
                            }
                            Some(_) => {
                                state.visibility = PaneVisibility::Hidden;
                                state.pane_rect = ScreenRect::EMPTY;
                                state.inset = 0.0;
                            }
                            None => {}
                        }
                    }
                    PaneVisibility::Hidden
                    | PaneVisibility::Visible {
                        invoked_by_rune: false,
                    }
                    | PaneVisibility::HidePending => {}
                }
                return effects;
            }
            // Editable field is focused inside our focused window.
            if field_tap && !state.hardware_keyboard_active {
                match live_pane_rect {
                    Some(live) if !live.is_empty() => {
                        // Pane is already visible on screen: sync its rect and do NOT call `Toggle`
                        // (which would hide it).
                        let invoked_by_rune = matches!(
                            state.visibility,
                            PaneVisibility::ShowPending
                                | PaneVisibility::Visible {
                                    invoked_by_rune: true
                                }
                        );
                        state.visibility = PaneVisibility::Visible { invoked_by_rune };
                        state.pane_rect = live;
                        state.inset = keyboard_inset_from_rects(client, live, dpi_scale);
                    }
                    Some(_) if state.visibility == PaneVisibility::Hidden => {
                        // Live `Location()` confirmed the pane is hidden: safe to invoke `Toggle`.
                        state.visibility = PaneVisibility::ShowPending;
                        effects.push(Effect::TogglePane);
                    }
                    // Probe failed (`None`) or pane is already pending/visible: fail safely by
                    // skipping `Toggle` so a failed `Location()` call can never hide an
                    // already-visible touch keyboard.
                    Some(_) | None => {}
                }
            }
        }
        Event::HardwareKeyPressed => {
            if !state.is_visible() {
                state.hardware_keyboard_active = true;
            }
        }
        Event::TabletModeEntered => {
            state.hardware_keyboard_active = false;
        }
        Event::ToggleFailed => match state.visibility {
            PaneVisibility::ShowPending => state.visibility = PaneVisibility::Hidden,
            PaneVisibility::HidePending => {
                state.visibility = PaneVisibility::Visible {
                    invoked_by_rune: true,
                };
            }
            PaneVisibility::Hidden | PaneVisibility::Visible { .. } => {}
        },
        Event::WindowDestroyed => {
            state.visibility = PaneVisibility::Hidden;
            state.pane_rect = ScreenRect::EMPTY;
            state.inset = 0.0;
        }
    }
    effects
}

/// Latches early hardware-keyboard input observed before `IFrameworkInputPane` is installed
/// (while deferred startup hooks yield across animated frames), clearing it if Windows enters
/// tablet/slate posture before installation completes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct PreInitInputPane {
    #[doc(hidden)] pub saw_hardware_key: bool,
}

impl PreInitInputPane {
    #[inline]
    #[doc(hidden)] pub fn note_hardware_key(&mut self) {
        self.saw_hardware_key = true;
    }

    #[inline]
    #[doc(hidden)] pub fn note_tablet_mode_entered(&mut self) {
        self.saw_hardware_key = false;
    }

    /// Consumes the latched flag when transitioning into an installed pane.
    #[inline]
    #[doc(hidden)] pub fn take_hardware_key(&mut self) -> bool {
        std::mem::take(&mut self.saw_hardware_key)
    }

    /// Replays any latched hardware-keyboard press into a freshly initialized [`State`].
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn replay_into(mut self, state: &mut State) {
        if self.take_hardware_key() {
            for _effect in step(state, Event::HardwareKeyPressed) {}
        }
    }
}

#[cfg(target_os = "windows")]
mod native;

#[cfg(target_os = "windows")]
#[doc(hidden)] pub use native::InputPaneSlot;
