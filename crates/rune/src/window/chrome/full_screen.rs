//! macOS native full-screen transition state machine and titlebar-inset guard.
//!
//! AppKit posts four public `NSWindow` notifications around a native Space transition:
//! `NSWindowWillEnterFullScreenNotification`, `NSWindowDidEnterFullScreenNotification`,
//! `NSWindowWillExitFullScreenNotification`, and `NSWindowDidExitFullScreenNotification`.
//! Following Chromium's `NativeWidgetMac::IsFullscreen()` (`target_fullscreen_state_`), Rune
//! flips `Cx::is_full_screen()` at the `Will*` notifications so custom titlebars adapt before
//! AppKit's Space animation starts, and reconciles on `Did*` and OS state sync when a
//! transition settles or fails.
#![cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]

use crate::machine::Effects;

#[cfg(test)]
#[path = "full_screen_tests.rs"]
mod tests;

/// Full-screen transition phase of a macOS window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::window) enum State {
    #[default]
    Windowed,
    Entering,
    FullScreen,
    Exiting,
}

impl State {
    /// Initial phase from the live window's winit and AppKit full-screen flags.
    pub(in crate::window) const fn from_os(winit_full_screen: bool, style_mask_full_screen: bool) -> Self {
        if style_mask_full_screen {
            Self::FullScreen
        } else if winit_full_screen {
            Self::Entering
        } else {
            Self::Windowed
        }
    }

    /// Whether the window is entering or in full screen (`Cx::is_full_screen`).
    pub(in crate::window) const fn is_full_screen(self) -> bool {
        matches!(self, Self::Entering | Self::FullScreen)
    }
}

/// Events driving the macOS full-screen transition state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) enum Event {
    /// `NSWindowWillEnterFullScreenNotification`.
    WillEnter,
    /// `NSWindowDidEnterFullScreenNotification`.
    DidEnter,
    /// `NSWindowWillExitFullScreenNotification`.
    WillExit,
    /// `NSWindowDidExitFullScreenNotification`.
    DidExit,
    /// Observed OS window state from `sync_chrome_core`: winit's `window.fullscreen().is_some()`
    /// and AppKit's `NSWindowStyleMask::FullScreen`. Reconciles missed notifications and failed
    /// enter transitions where winit's `windowDidFailToEnterFullScreen:` clears `fullscreen`
    /// without a `DidExit` notification.
    Sync { winit_full_screen: bool, style_mask_full_screen: bool },
}

/// Side effect requested by a transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) enum Effect {
    /// Mark full-screen chrome dirty and ask AppKit's content view to redraw so
    /// `sync_chrome_core` updates `Cx::is_full_screen`, `Cx::titlebar_inset`, and
    /// `Cx::chrome_insets`.
    Redraw,
}

/// Advances the macOS full-screen transition state machine.
pub(in crate::window) fn step(state: &mut State, event: Event) -> Effects<Effect> {
    let next = match (*state, event) {
        (State::Windowed | State::Exiting, Event::WillEnter) => State::Entering,
        (State::Entering | State::FullScreen, Event::WillEnter) => return Effects::none(),

        (State::Windowed | State::Entering | State::Exiting, Event::DidEnter) => State::FullScreen,
        (State::FullScreen, Event::DidEnter) => return Effects::none(),

        (State::FullScreen | State::Entering, Event::WillExit) => State::Exiting,
        (State::Windowed | State::Exiting, Event::WillExit) => return Effects::none(),

        (State::Entering | State::FullScreen | State::Exiting, Event::DidExit) => State::Windowed,
        (State::Windowed, Event::DidExit) => return Effects::none(),

        (State::Windowed, Event::Sync { style_mask_full_screen: true, .. }) => State::FullScreen,
        (State::Windowed, Event::Sync { style_mask_full_screen: false, .. }) => return Effects::none(),

        (
            State::Entering | State::FullScreen | State::Exiting,
            Event::Sync { winit_full_screen: false, style_mask_full_screen: false },
        ) => State::Windowed,
        (State::Entering | State::FullScreen | State::Exiting, Event::Sync { .. }) => return Effects::none(),
    };
    *state = next;
    Effects::one(Effect::Redraw)
}

/// Whether `Win::is_full_screen()` reports full screen for a macOS window. Adopted panels never
/// enter full screen.
pub(in crate::window) const fn window_is_full_screen(state: State, panel: bool) -> bool {
    !panel && state.is_full_screen()
}

/// Target full-screen state for `Tx::toggle_full_screen()`. Returns `None` for adopted panels;
/// otherwise flips the current transition target so mid-transition toggles reverse direction.
pub(in crate::window) const fn toggle_target(state: State, panel: bool) -> Option<bool> {
    if panel { None } else { Some(!state.is_full_screen()) }
}

/// Whether `mac::titlebar_inset` may measure the traffic-light zoom button rect.
///
/// Returns `false` (yielding `0.0`) while `Entering` or `FullScreen` (even before AppKit sets
/// `NSWindowStyleMask::FullScreen`), while AppKit still reports `NSWindowStyleMask::FullScreen`
/// (including while `Exiting` before buttons return), when `FullSizeContentView` is absent, when
/// the button is hidden, or when the zoom button is attached to a different window (such as
/// AppKit's detached full-screen titlebar window during `Exiting`).
pub(in crate::window) const fn can_read_titlebar_inset(
    state: State,
    style_mask_full_screen: bool,
    full_size_content_view: bool,
    button_visible: bool,
    button_in_window: bool,
) -> bool {
    !state.is_full_screen()
        && !style_mask_full_screen
        && full_size_content_view
        && button_visible
        && button_in_window
}

/// Snapshot of AppKit's full-screen geometry used to compute the revealed menu bar + titlebar
/// height covering the top of the window's content.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::window) struct TopInsetSample {
    /// Window frame in bottom-up global screen points `(x, y, w, h)`.
    pub window_frame: [f64; 4],
    /// Window `contentLayoutRect` in bottom-up window points `(x, y, w, h)`.
    pub content_layout_rect: [f64; 4],
    /// Whether AppKit currently hosts the window's standard controls in a detached full-screen
    /// titlebar window (distinct from the main `NSWindow`).
    pub has_detached_titlebar_window: bool,
    /// Visible screen rectangle `(x, y, w, h)` of the detached full-screen titlebar container
    /// (in bottom-up global screen points), or `None` when absent, hidden, or zero-alpha.
    pub detached_titlebar_rect: Option<[f64; 4]>,
    /// System menu bar height in points (`NSMenu::menuBarHeight`), used to bound how far below
    /// the window's top edge a revealed titlebar can start when it sits under the menu bar.
    pub menu_bar_height: f64,
}

/// Computes the height in window points that the revealed macOS full-screen menu bar and
/// titlebar currently cover at the top of the window's content.
///
/// Returns `0.0` outside settled `State::FullScreen`, when AppKit has not set
/// `NSWindowStyleMask::FullScreen`, when the detached full-screen titlebar is hidden or above
/// the window's top edge, or when geometry is degenerate.
pub(in crate::window) fn revealed_top_inset(
    state: State,
    style_mask_full_screen: bool,
    sample: TopInsetSample,
) -> f32 {
    if state != State::FullScreen || !style_mask_full_screen {
        return 0.0;
    }
    let [wx, wy, ww, wh] = sample.window_frame;
    if !wx.is_finite() || !wy.is_finite() || !ww.is_finite() || !wh.is_finite() || ww <= 0.0 || wh <= 0.0 {
        return 0.0;
    }
    let win_top = wy + wh;
    let win_right = wx + ww;
    let max_inset = wh * 0.5;

    if sample.has_detached_titlebar_window {
        let Some([tx, ty, tw, th]) = sample.detached_titlebar_rect else {
            return 0.0;
        };
        if !tx.is_finite() || !ty.is_finite() || !tw.is_finite() || !th.is_finite() || tw <= 0.0 || th <= 0.0 {
            return 0.0;
        }
        if tx + tw <= wx || tx >= win_right {
            return 0.0;
        }
        let menu_bar = if sample.menu_bar_height.is_finite() { sample.menu_bar_height.max(0.0) } else { 0.0 };
        let max_top_gap = (menu_bar + 24.0).max(64.0);
        let tb_top = ty + th;
        if tb_top < win_top - max_top_gap {
            return 0.0;
        }
        let overlap = win_top - ty;
        if !overlap.is_finite() || overlap <= 0.0 || overlap >= max_inset {
            return 0.0;
        }
        return overlap as f32;
    }

    let [_cx, cy, _cw, ch] = sample.content_layout_rect;
    if !cy.is_finite() || !ch.is_finite() || ch <= 0.0 {
        return 0.0;
    }
    let inset = wh - (cy + ch);
    if !inset.is_finite() || inset <= 0.0 || inset >= max_inset {
        return 0.0;
    }
    inset as f32
}
