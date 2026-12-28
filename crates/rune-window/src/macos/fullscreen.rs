//! macOS fullscreen (Borderless & Exclusive), simple-fullscreen, maximize, and deferred-hide FSM.

#![allow(unsafe_code)]

use std::ptr;

use rune_objc::app_kit::{
    NSAppearance, NSAppearanceNameAqua, NSApplication, NSApplicationPresentationOptions, NSScreen,
    NSWindowLevel, NSWindowStyleMask,
};
use rune_objc::core_graphics::{
    CGAcquireDisplayFadeReservation, CGDisplayCapture, CGDisplayRelease, CGDisplaySetDisplayMode,
    CGError, CGReleaseDisplayFadeReservation, CGRestorePermanentDisplayConfiguration,
    CGShieldingWindowLevel, display_fade, kCGDisplayBlendNormal, kCGDisplayBlendSolidColor,
    kCGDisplayFadeReservationInvalidToken, kCGFloatingWindowLevel, kCGNormalWindowLevel,
};
use rune_objc::foundation::NSArray;
use rune_objc::{
    AnyObject, BOOL, NSPoint, NSRect, NSSize, NSString, Retained, from_objc_bool, msg_send,
    objc_bool,
};

use super::monitor::{
    self, find_native_display_mode, monitor_for_screen, ns_screen_for_display_id,
};
use super::objc::{retain_static_str, set_style_flag};
use super::window::{MAX_CONTENT_EXTENT, sanitize_content_bound};
use super::window_delegate::RuneWindowDelegate;
use crate::dpi::Size;
use crate::monitor::{MonitorHandle, MonitorNativeId, VideoModeInfo};
use crate::platform::macos::OptionAsAlt;
use crate::window::{Fullscreen, Theme, WindowLevel};

pub(crate) const DEFAULT_STANDARD_FRAME: NSRect =
    NSRect::new(NSPoint::new(50.0, 50.0), NSSize::new(800.0, 600.0));

pub(crate) fn window_level_to_ns(level: WindowLevel) -> NSWindowLevel {
    match level {
        WindowLevel::AlwaysOnTop => kCGFloatingWindowLevel as NSWindowLevel,
        WindowLevel::AlwaysOnBottom => (kCGNormalWindowLevel - 1) as NSWindowLevel,
        WindowLevel::Normal => kCGNormalWindowLevel as NSWindowLevel,
    }
}

pub(crate) fn fullscreen_target_window_level(
    fullscreen: Option<&Fullscreen>,
    base: WindowLevel,
    shielding_level: NSWindowLevel,
) -> NSWindowLevel {
    match fullscreen {
        Some(Fullscreen::Exclusive(_)) => shielding_level + 1,
        Some(Fullscreen::Borderless(_)) => kCGNormalWindowLevel as NSWindowLevel,
        None => window_level_to_ns(base),
    }
}

pub(crate) fn borderless_presentation_options_from_exclusive(
    saved: Option<NSApplicationPresentationOptions>,
    is_borderless_game: bool,
) -> NSApplicationPresentationOptions {
    if let Some(opts) = saved
        && opts.contains(NSApplicationPresentationOptions::FullScreen)
    {
        return opts;
    }
    let flags = if is_borderless_game {
        NSApplicationPresentationOptions::HideDock | NSApplicationPresentationOptions::HideMenuBar
    } else {
        NSApplicationPresentationOptions::AutoHideDock
            | NSApplicationPresentationOptions::AutoHideMenuBar
    };
    NSApplicationPresentationOptions::FullScreen | flags
}

pub(crate) fn rects_approx_eq(a: NSRect, b: NSRect) -> bool {
    (a.origin.x - b.origin.x).abs() < 0.5
        && (a.origin.y - b.origin.y).abs() < 0.5
        && (a.size.width - b.size.width).abs() < 0.5
        && (a.size.height - b.size.height).abs() < 0.5
}

/// Explicit native macOS full-screen transition and deferred-hide state machine.
///
/// Calling `-[NSWindow orderOut:]` directly while a window owns a native macOS full-screen Space
/// strands macOS on an empty black Space; this machine defers `orderOut:` until exit finishes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum FullscreenHideState {
    #[default]
    Windowed,
    Entering {
        hide_after: bool,
    },
    FullScreen,
    Exiting {
        hide_after: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FullscreenHideEvent {
    Hide { style_mask_fullscreen: bool, simple_fullscreen: bool },
    Show,
    WillEnterFullScreen,
    DidEnterFullScreen,
    WillExitFullScreen,
    DidExitFullScreen,
    DidFailToEnterFullScreen,
    DidFailToExitFullScreen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FullscreenHideAction {
    None,
    OrderOut,
    ExitFullScreen,
}

impl FullscreenHideState {
    pub(crate) const fn has_pending_hide(self) -> bool {
        matches!(self, Self::Entering { hide_after: true } | Self::Exiting { hide_after: true })
    }

    pub(crate) fn step(&mut self, event: FullscreenHideEvent) -> FullscreenHideAction {
        let (next, action) = match (*self, event) {
            (
                Self::Windowed | Self::FullScreen,
                FullscreenHideEvent::Hide {
                    style_mask_fullscreen: true,
                    simple_fullscreen: false,
                },
            ) => (Self::Exiting { hide_after: true }, FullscreenHideAction::ExitFullScreen),
            (Self::Windowed | Self::FullScreen, FullscreenHideEvent::Hide { .. }) => {
                (Self::Windowed, FullscreenHideAction::OrderOut)
            }
            (Self::Entering { .. }, FullscreenHideEvent::Hide { .. }) => {
                (Self::Entering { hide_after: true }, FullscreenHideAction::None)
            }
            (Self::Exiting { .. }, FullscreenHideEvent::Hide { .. }) => {
                (Self::Exiting { hide_after: true }, FullscreenHideAction::None)
            }

            (Self::Windowed | Self::FullScreen, FullscreenHideEvent::Show) => {
                (*self, FullscreenHideAction::None)
            }
            (Self::Entering { .. }, FullscreenHideEvent::Show) => {
                (Self::Entering { hide_after: false }, FullscreenHideAction::None)
            }
            (Self::Exiting { .. }, FullscreenHideEvent::Show) => {
                (Self::Exiting { hide_after: false }, FullscreenHideAction::None)
            }

            (Self::Windowed | Self::FullScreen, FullscreenHideEvent::WillEnterFullScreen) => {
                (Self::Entering { hide_after: false }, FullscreenHideAction::None)
            }
            (
                Self::Entering { hide_after } | Self::Exiting { hide_after },
                FullscreenHideEvent::WillEnterFullScreen,
            ) => (Self::Entering { hide_after }, FullscreenHideAction::None),

            (Self::Entering { hide_after: true }, FullscreenHideEvent::DidEnterFullScreen) => {
                (Self::Exiting { hide_after: true }, FullscreenHideAction::ExitFullScreen)
            }
            (Self::Exiting { hide_after: true }, FullscreenHideEvent::DidEnterFullScreen) => {
                (Self::FullScreen, FullscreenHideAction::OrderOut)
            }
            (
                Self::Windowed
                | Self::FullScreen
                | Self::Entering { hide_after: false }
                | Self::Exiting { hide_after: false },
                FullscreenHideEvent::DidEnterFullScreen,
            ) => (Self::FullScreen, FullscreenHideAction::None),

            (Self::Windowed | Self::FullScreen, FullscreenHideEvent::WillExitFullScreen) => {
                (Self::Exiting { hide_after: false }, FullscreenHideAction::None)
            }
            (
                Self::Entering { hide_after } | Self::Exiting { hide_after },
                FullscreenHideEvent::WillExitFullScreen,
            ) => (Self::Exiting { hide_after }, FullscreenHideAction::None),

            (
                Self::Entering { hide_after: true } | Self::Exiting { hide_after: true },
                FullscreenHideEvent::DidExitFullScreen,
            ) => (Self::Windowed, FullscreenHideAction::OrderOut),
            (
                Self::Windowed
                | Self::FullScreen
                | Self::Entering { hide_after: false }
                | Self::Exiting { hide_after: false },
                FullscreenHideEvent::DidExitFullScreen,
            ) => (Self::Windowed, FullscreenHideAction::None),

            (
                Self::Entering { hide_after: true } | Self::Exiting { hide_after: true },
                FullscreenHideEvent::DidFailToEnterFullScreen,
            ) => (Self::Windowed, FullscreenHideAction::OrderOut),
            (
                Self::Windowed
                | Self::FullScreen
                | Self::Entering { hide_after: false }
                | Self::Exiting { hide_after: false },
                FullscreenHideEvent::DidFailToEnterFullScreen,
            ) => (Self::Windowed, FullscreenHideAction::None),

            (
                Self::Exiting { hide_after: true } | Self::Entering { hide_after: true },
                FullscreenHideEvent::DidFailToExitFullScreen,
            ) => (Self::FullScreen, FullscreenHideAction::OrderOut),
            (
                Self::Exiting { hide_after: false }
                | Self::Entering { hide_after: false }
                | Self::FullScreen,
                FullscreenHideEvent::DidFailToExitFullScreen,
            ) => (Self::FullScreen, FullscreenHideAction::None),
            (Self::Windowed, FullscreenHideEvent::DidFailToExitFullScreen) => {
                (Self::Windowed, FullscreenHideAction::None)
            }
        };
        *self = next;
        action
    }
}

/// Pure predicate gating a delayed initial-fullscreen retry callback so stale, hidden, closed,
/// or superseded transitions never call `toggleFullScreen:`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn should_retry_initial_fullscreen(
    active_gen: u64,
    scheduled_gen: u64,
    pending_gen: Option<u64>,
    initial_fullscreen: bool,
    is_visible: bool,
    is_closing: bool,
    already_fullscreen: bool,
    in_transition: bool,
) -> bool {
    initial_fullscreen
        && pending_gen == Some(scheduled_gen)
        && active_gen == scheduled_gen
        && is_visible
        && !is_closing
        && !already_fullscreen
        && !in_transition
}

pub(crate) fn clamped_frame_preserving_top_left(
    frame: NSRect,
    content_size: NSSize,
    clamped_content: NSSize,
    clamped_outer_size: NSSize,
) -> Option<NSRect> {
    if clamped_content == content_size {
        return None;
    }
    let top = frame.origin.y + frame.size.height;
    Some(NSRect::new(
        NSPoint::new(frame.origin.x, top - clamped_outer_size.height),
        clamped_outer_size,
    ))
}

pub(crate) fn restore_and_release_display(monitor: &MonitorHandle) {
    let MonitorNativeId::MacOS { display_id } = *monitor.native_id_info() else {
        return;
    };
    if monitor::available_monitors()
        .iter()
        .any(|m| matches!(*m.native_id_info(), MonitorNativeId::MacOS { display_id: id } if id == display_id))
    {
        // SAFETY: `display_id` matches an active display returned by CoreGraphics.
        unsafe {
            CGRestorePermanentDisplayConfiguration();
            let _ = CGDisplayRelease(display_id);
        }
    }
}

fn capture_and_set_exclusive_mode(display_id: u32, info: VideoModeInfo) -> bool {
    let Some(native_mode) = find_native_display_mode(display_id, info) else {
        return false;
    };
    let mut fade_token = kCGDisplayFadeReservationInvalidToken;
    // SAFETY: CoreGraphics fade reservation and display capture on a valid `CGDirectDisplayID`.
    unsafe {
        if CGAcquireDisplayFadeReservation(5.0, &raw mut fade_token) == CGError::Success {
            let _ = display_fade(
                fade_token,
                0.3,
                kCGDisplayBlendNormal,
                kCGDisplayBlendSolidColor,
                0.0,
                0.0,
                0.0,
                true,
            );
        }
        if CGDisplayCapture(display_id) != CGError::Success {
            if fade_token != kCGDisplayFadeReservationInvalidToken {
                let _ = CGReleaseDisplayFadeReservation(fade_token);
            }
            return false;
        }
        let status = CGDisplaySetDisplayMode(display_id, native_mode.as_ptr(), ptr::null());
        if fade_token != kCGDisplayFadeReservationInvalidToken {
            let _ = display_fade(
                fade_token,
                0.6,
                kCGDisplayBlendSolidColor,
                kCGDisplayBlendNormal,
                0.0,
                0.0,
                0.0,
                false,
            );
            let _ = CGReleaseDisplayFadeReservation(fade_token);
        }
        if status != CGError::Success {
            CGRestorePermanentDisplayConfiguration();
            let _ = CGDisplayRelease(display_id);
            return false;
        }
    }
    true
}

impl RuneWindowDelegate {
    pub(crate) fn invalidate_fullscreen_retry(&self) -> u64 {
        let next = self.state().fullscreen_retry_gen.get().wrapping_add(1);
        self.state().fullscreen_retry_gen.set(next);
        self.state().pending_fullscreen_retry_gen.set(None);
        next
    }

    pub(crate) fn arm_fullscreen_retry(&self) -> u64 {
        let token = self.invalidate_fullscreen_retry();
        self.state().pending_fullscreen_retry_gen.set(Some(token));
        token
    }

    pub(crate) fn retry_initial_fullscreen_if_current(&self, scheduled_gen: u64) {
        let should = should_retry_initial_fullscreen(
            self.state().fullscreen_retry_gen.get(),
            scheduled_gen,
            self.state().pending_fullscreen_retry_gen.get(),
            self.state().initial_fullscreen.get(),
            self.window().is_visible(),
            self.state().closing.get(),
            self.window().style_mask().contains(NSWindowStyleMask::FullScreen),
            self.state().in_fullscreen_transition.get(),
        );
        self.state().pending_fullscreen_retry_gen.set(None);
        if should {
            if let Some(fs) = self.state().pending_fullscreen.take() {
                self.set_fullscreen_inner(Some(fs), false);
            } else {
                self.window().toggle_full_screen(None);
            }
        }
    }

    pub(crate) fn step_fullscreen_hide(&self, event: FullscreenHideEvent) -> FullscreenHideAction {
        let mut state = self.state().fullscreen_hide.get();
        let action = state.step(event);
        self.state().fullscreen_hide.set(state);
        action
    }

    pub(crate) fn apply_fullscreen_hide_action(&self, action: FullscreenHideAction) {
        match action {
            FullscreenHideAction::None => {}
            FullscreenHideAction::OrderOut => {
                if self.state().fullscreen.borrow().is_some()
                    && !self.window().style_mask().contains(NSWindowStyleMask::FullScreen)
                {
                    self.restore_state_from_fullscreen();
                }
                self.window().order_out(None);
            }
            FullscreenHideAction::ExitFullScreen => {
                self.state().initial_fullscreen.set(false);
                self.invalidate_fullscreen_retry();
                self.state().target_fullscreen.replace(None);
                if self.state().fullscreen.borrow().is_some() {
                    self.set_fullscreen(None);
                } else {
                    self.window().set_level(window_level_to_ns(self.state().window_level.get()));
                    self.window().toggle_full_screen(None);
                }
            }
        }
    }

    pub(crate) fn has_pending_hide(&self) -> bool {
        self.state().fullscreen_hide.get().has_pending_hide()
    }

    pub(crate) fn cancel_pending_hide(&self) {
        let action = self.step_fullscreen_hide(FullscreenHideEvent::Show);
        self.apply_fullscreen_hide_action(action);
        if let Some(fs) = self.state().pending_fullscreen.take() {
            self.set_fullscreen_inner(Some(fs), true);
        }
    }

    pub(crate) fn set_visible(&self, visible: bool) {
        if visible {
            self.state().initial_active.set(true);
            self.cancel_pending_hide();
            super::activation::order_front_for_launch(self.window(), self.mtm());
        } else {
            self.state().initial_fullscreen.set(false);
            self.invalidate_fullscreen_retry();
            self.state().pending_fullscreen.replace(None);
            self.state().deferred_maximized.set(None);
            self.state().target_fullscreen.replace(None);
            let style_mask_fullscreen =
                self.window().style_mask().contains(NSWindowStyleMask::FullScreen);
            let simple_fullscreen = self.state().is_simple_fullscreen.get();
            let action = self.step_fullscreen_hide(FullscreenHideEvent::Hide {
                style_mask_fullscreen,
                simple_fullscreen,
            });
            self.apply_fullscreen_hide_action(action);
        }
    }

    pub(crate) fn clamp_inner_size_if_restored(&self, clamp: impl FnOnce(NSSize) -> NSSize) {
        let window = self.window();
        if window.is_miniaturized()
            || window.is_zoomed()
            || self.state().maximized.get()
            || window.style_mask().contains(NSWindowStyleMask::FullScreen)
            || self.state().fullscreen.borrow().is_some()
            || self.state().pending_fullscreen.borrow().is_some()
            || self.state().initial_fullscreen.get()
            || self.state().in_fullscreen_transition.get()
            || self.state().is_simple_fullscreen.get()
        {
            return;
        }
        let frame = window.frame();
        let content_size = window.content_rect_for_frame_rect(frame).size;
        let clamped_content = clamp(content_size);
        let clamped_outer = window
            .frame_rect_for_content_rect(NSRect::new(NSPoint::new(0.0, 0.0), clamped_content))
            .size;
        if let Some(new_frame) =
            clamped_frame_preserving_top_left(frame, content_size, clamped_content, clamped_outer)
        {
            window.set_frame(new_frame, window.is_visible());
        }
    }

    pub(crate) fn set_min_inner_size(&self, dimensions: Option<Size>) {
        let min_size = sanitize_content_bound(dimensions, self.scale_factor(), 0.0);
        self.window().set_content_min_size(min_size);
        self.clamp_inner_size_if_restored(|mut cur| {
            cur.width = cur.width.max(min_size.width);
            cur.height = cur.height.max(min_size.height);
            cur
        });
    }

    pub(crate) fn set_max_inner_size(&self, dimensions: Option<Size>) {
        let max_size = sanitize_content_bound(dimensions, self.scale_factor(), MAX_CONTENT_EXTENT);
        self.window().set_content_max_size(max_size);
        self.clamp_inner_size_if_restored(|mut cur| {
            cur.width = cur.width.min(max_size.width);
            cur.height = cur.height.min(max_size.height);
            cur
        });
    }

    pub(crate) fn reassert_exclusive_fullscreen_level(&self) {
        let target = {
            let fs = self.state().fullscreen.borrow();
            matches!(*fs, Some(Fullscreen::Exclusive(_))).then(|| {
                // SAFETY: Stateless CoreGraphics query for the shielding window level.
                let shield = unsafe { CGShieldingWindowLevel() };
                fullscreen_target_window_level(
                    fs.as_ref(),
                    self.state().window_level.get(),
                    shield as NSWindowLevel,
                )
            })
        };
        if let Some(level) = target {
            self.window().set_level(level);
        }
    }

    pub(crate) fn is_zoomed(&self) -> bool {
        if self
            .window()
            .style_mask()
            .contains(NSWindowStyleMask::Titled | NSWindowStyleMask::Resizable)
        {
            return self.window().is_zoomed();
        }
        let screen = self.window().screen().or_else(|| {
            // SAFETY: `RuneWindowDelegate` runs on the main thread.
            unsafe { NSScreen::main_screen() }
        });
        let Some(screen) = screen else {
            return false;
        };
        rects_approx_eq(self.window().frame(), screen.visible_frame())
    }

    pub(crate) fn saved_style(&self) -> NSWindowStyleMask {
        let mut mask = self.state().saved_style.take().unwrap_or_else(|| self.window().style_mask());
        set_style_flag(&mut mask, NSWindowStyleMask::Resizable, self.state().resizable.get());
        mask
    }

    pub(crate) fn restore_state_from_fullscreen(&self) {
        let prev = self.state().fullscreen.replace(None);
        if let Some(Fullscreen::Exclusive(mode)) = prev {
            restore_and_release_display(&mode.monitor());
        }
        if let Some(opts) = self.state().save_presentation_opts.take()
            && !opts.contains(NSApplicationPresentationOptions::FullScreen)
        {
            let _mtm = self.mtm();
            // SAFETY: `_mtm` proves main-thread execution.
            unsafe { NSApplication::shared_application() }.set_presentation_options(opts);
        }
        self.window().set_level(window_level_to_ns(self.state().window_level.get()));
        self.state().deferred_maximized.set(None);
        let maximized = self.state().maximized.get();
        let mask = self.saved_style();
        self.set_style_mask(mask);
        self.set_maximized(maximized);
    }

    pub(crate) fn set_minimized(&self, minimized: bool) {
        if self.window().is_miniaturized() == minimized {
            return;
        }
        if minimized {
            self.window().miniaturize(Some(self.as_any_object()));
        } else {
            self.window().deminiaturize(Some(self.as_any_object()));
        }
    }

    pub(crate) fn set_maximized(&self, maximized: bool) {
        let deferred = self.state().fullscreen.borrow().is_some()
            || self.state().pending_fullscreen.borrow().is_some();
        if deferred {
            if maximized && self.state().fullscreen.borrow().is_none() && !self.is_zoomed() {
                self.state().standard_frame.set(Some(self.window().frame()));
            }
            self.state().maximized.set(maximized);
            self.state().deferred_maximized.set(Some(maximized));
            return;
        }

        let native_zoom = self
            .window()
            .style_mask()
            .contains(NSWindowStyleMask::Titled | NSWindowStyleMask::Resizable);
        let fallback_rect = if !native_zoom && maximized {
            let screen = self.window().screen().or_else(|| {
                // SAFETY: `RuneWindowDelegate` runs on the main thread.
                unsafe { NSScreen::main_screen() }
            });
            let Some(screen) = screen else {
                return;
            };
            Some(screen.visible_frame())
        } else {
            None
        };

        let is_zoomed = self.is_zoomed();
        if is_zoomed == maximized {
            self.state().deferred_maximized.set(None);
            return;
        }
        if !is_zoomed {
            self.state().standard_frame.set(Some(self.window().frame()));
        }
        self.state().maximized.set(maximized);
        self.state().deferred_maximized.set(None);

        if native_zoom {
            self.window().zoom(None);
        } else {
            let rect = fallback_rect.unwrap_or_else(|| {
                self.state().standard_frame.get().unwrap_or(DEFAULT_STANDARD_FRAME)
            });
            self.window().set_frame(rect, false);
        }
    }

    pub(crate) fn fullscreen(&self) -> Option<Fullscreen> {
        self.state()
            .fullscreen
            .borrow()
            .clone()
            .or_else(|| self.state().pending_fullscreen.borrow().clone())
    }

    pub(crate) fn set_fullscreen(&self, fullscreen: Option<Fullscreen>) {
        self.set_fullscreen_inner(fullscreen, false);
    }

    pub(crate) fn set_fullscreen_inner(
        &self,
        fullscreen: Option<Fullscreen>,
        allow_while_hidden: bool,
    ) {
        let mtm = self.mtm();
        // SAFETY: `mtm` proves main-thread execution.
        let app = unsafe { NSApplication::shared_application() };

        if self.state().is_simple_fullscreen.get() {
            return;
        }
        if self.state().in_fullscreen_transition.get() {
            self.state().target_fullscreen.replace(Some(fullscreen));
            return;
        }
        if !allow_while_hidden
            && !self.window().is_visible()
            && self.state().fullscreen.borrow().is_none()
        {
            if fullscreen.is_none() {
                self.state().initial_fullscreen.set(false);
                self.invalidate_fullscreen_retry();
            }
            self.state().pending_fullscreen.replace(fullscreen);
            return;
        }
        self.state().pending_fullscreen.replace(None);
        self.invalidate_fullscreen_retry();
        if fullscreen.is_none() {
            self.state().initial_fullscreen.set(false);
        }

        let old_fullscreen = self.state().fullscreen.borrow().clone();
        if fullscreen == old_fullscreen {
            return;
        }

        if let Some(ref target) = fullscreen {
            let monitor = match target {
                Fullscreen::Borderless(Some(m)) => m.clone(),
                Fullscreen::Borderless(None) => match self.current_monitor() {
                    Some(m) => m,
                    None => return,
                },
                Fullscreen::Exclusive(mode) => mode.monitor(),
            };
            let screen = match *monitor.native_id_info() {
                MonitorNativeId::MacOS { display_id } => ns_screen_for_display_id(display_id, mtm),
                _ => {
                    // SAFETY: `mtm` proves main-thread execution.
                    unsafe { NSScreen::main_screen() }
                }
            };
            let Some(new_screen) = screen else {
                return;
            };
            if self
                .window()
                .screen()
                .is_none_or(|s| !s.is_equal(Some(new_screen.as_any_object())))
            {
                let origin = new_screen.frame().origin;
                // SAFETY: `self.window()` is a live `RuneWindow` on the main thread.
                unsafe {
                    let (): () = msg_send![self.window(), setFrameOrigin: origin];
                }
            }
        }

        if let Some(Fullscreen::Exclusive(ref video_mode)) = fullscreen {
            let MonitorNativeId::MacOS { display_id } = *video_mode.monitor().native_id_info()
            else {
                return;
            };
            let info = VideoModeInfo {
                size: video_mode.size(),
                bit_depth: video_mode.bit_depth(),
                refresh_rate_millihertz: video_mode.refresh_rate_millihertz(),
            };
            if !capture_and_set_exclusive_mode(display_id, info) {
                return;
            }
        }

        self.state().fullscreen.replace(fullscreen.clone());

        let base_level = self.state().window_level.get();
        // SAFETY: Stateless CoreGraphics query for the shielding window level.
        let shield = unsafe { CGShieldingWindowLevel() };
        let target_level = fullscreen_target_window_level(
            fullscreen.as_ref(),
            base_level,
            shield as NSWindowLevel,
        );
        match (old_fullscreen.as_ref(), fullscreen.as_ref()) {
            (None, Some(next)) => {
                let curr = self.window().style_mask();
                let required = NSWindowStyleMask::Titled | NSWindowStyleMask::Resizable;
                if !curr.contains(required) {
                    self.set_style_mask((curr & !NSWindowStyleMask::Borderless) | required);
                    self.state().saved_style.set(Some(curr));
                }
                if matches!(next, Fullscreen::Exclusive(_)) {
                    self.state().save_presentation_opts.set(Some(app.presentation_options()));
                } else if self.is_borderless_game() {
                    app.set_presentation_options(
                        NSApplicationPresentationOptions::HideDock
                            | NSApplicationPresentationOptions::HideMenuBar,
                    );
                }
                self.window().set_level(target_level);
                self.window().toggle_full_screen(None);
            }
            (Some(Fullscreen::Borderless(_)), None) => {
                self.window().set_level(target_level);
                self.window().toggle_full_screen(None);
            }
            (Some(Fullscreen::Exclusive(mode)), None) => {
                restore_and_release_display(&mode.monitor());
                self.window().set_level(target_level);
                self.window().toggle_full_screen(None);
            }
            (Some(Fullscreen::Borderless(_)), Some(Fullscreen::Exclusive(_))) => {
                self.state().save_presentation_opts.set(Some(app.presentation_options()));
                app.set_presentation_options(
                    NSApplicationPresentationOptions::FullScreen
                        | NSApplicationPresentationOptions::HideDock
                        | NSApplicationPresentationOptions::HideMenuBar,
                );
                self.window().set_level(target_level);
            }
            (Some(Fullscreen::Exclusive(mode)), Some(Fullscreen::Borderless(_))) => {
                let saved = self.state().save_presentation_opts.get();
                let opts = borderless_presentation_options_from_exclusive(
                    saved,
                    self.is_borderless_game(),
                );
                if saved.is_some_and(|o| o.contains(NSApplicationPresentationOptions::FullScreen)) {
                    self.state().save_presentation_opts.set(None);
                }
                app.set_presentation_options(opts);
                restore_and_release_display(&mode.monitor());
                self.window().set_level(target_level);
            }
            _ => {}
        }
    }

    pub(crate) fn simple_fullscreen(&self) -> bool {
        self.state().is_simple_fullscreen.get()
    }

    pub(crate) fn set_simple_fullscreen(&self, fullscreen: bool) -> bool {
        let _mtm = self.mtm();
        // SAFETY: `_mtm` proves main-thread execution.
        let app = unsafe { NSApplication::shared_application() };
        let is_native = self.state().fullscreen.borrow().is_some();
        let is_simple = self.state().is_simple_fullscreen.get();
        if is_native || fullscreen == is_simple {
            return false;
        }
        if fullscreen {
            let screen = self.window().screen().or_else(|| {
                // SAFETY: `_mtm` proves main-thread execution.
                unsafe { NSScreen::main_screen() }
            });
            let Some(screen) = screen else {
                return false;
            };
            self.state().standard_frame.set(Some(self.window().frame()));
            self.state().saved_style.set(Some(self.window().style_mask()));
            self.state().save_presentation_opts.set(Some(app.presentation_options()));
            self.state().is_simple_fullscreen.set(true);
            let opts = if self.is_borderless_game() {
                NSApplicationPresentationOptions::HideDock
                    | NSApplicationPresentationOptions::HideMenuBar
            } else {
                NSApplicationPresentationOptions::AutoHideDock
                    | NSApplicationPresentationOptions::AutoHideMenuBar
            };
            app.set_presentation_options(opts);
            let mut mask = self.window().style_mask();
            mask &= !(NSWindowStyleMask::Titled
                | NSWindowStyleMask::Miniaturizable
                | NSWindowStyleMask::Resizable);
            self.set_style_mask(mask);
            self.window().set_frame(screen.frame(), true);
            // SAFETY: `self.window()` is a live `RuneWindow` on the main thread.
            unsafe {
                let (): () = msg_send![self.window(), setMovable: objc_bool(false)];
            }
        } else {
            let new_mask = self.saved_style();
            self.state().is_simple_fullscreen.set(false);
            if let Some(opts) = self.state().save_presentation_opts.take() {
                app.set_presentation_options(opts);
            }
            let frame = self.state().standard_frame.get().unwrap_or(DEFAULT_STANDARD_FRAME);
            self.set_style_mask(new_mask);
            self.window().set_frame(frame, true);
            // SAFETY: `self.window()` is a live `RuneWindow` on the main thread.
            unsafe {
                let (): () = msg_send![self.window(), setMovable: objc_bool(true)];
            }
        }
        true
    }

    pub(crate) fn current_monitor(&self) -> Option<MonitorHandle> {
        let screen = self.effective_window().screen()?;
        monitor_for_screen(&screen)
    }

    pub(crate) fn available_monitors(&self) -> Vec<MonitorHandle> {
        monitor::available_monitors()
    }

    pub(crate) fn primary_monitor(&self) -> Option<MonitorHandle> {
        monitor::primary_monitor()
    }

    pub(crate) fn has_shadow(&self) -> bool {
        // SAFETY: `self.window()` is a live `RuneWindow` on the main thread.
        let ok: BOOL = unsafe { msg_send![self.window(), hasShadow] };
        from_objc_bool(ok)
    }

    pub(crate) fn set_has_shadow(&self, has_shadow: bool) {
        self.window().set_has_shadow(has_shadow);
    }

    pub(crate) fn set_tabbing_identifier(&self, id: &str) {
        self.window().set_tabbing_identifier(&NSString::from_str(id));
    }

    pub(crate) fn tabbing_identifier(&self) -> String {
        // SAFETY: `self.window()` is a live `RuneWindow`; `tabbingIdentifier` returns `NSString *`.
        let raw: *const AnyObject = unsafe { msg_send![self.window(), tabbingIdentifier] };
        // SAFETY: `NSString::read_ptr` handles null safely and copies a live `NSString *`.
        unsafe { NSString::read_ptr(raw) }
    }

    pub(crate) fn select_next_tab(&self) {
        // SAFETY: `self.window()` is a live `RuneWindow` on the main thread.
        unsafe {
            let (): () = msg_send![self.window(), selectNextTab: ptr::null::<AnyObject>()];
        }
    }

    pub(crate) fn select_previous_tab(&self) {
        // SAFETY: `self.window()` is a live `RuneWindow` on the main thread.
        unsafe {
            let (): () = msg_send![self.window(), selectPreviousTab: ptr::null::<AnyObject>()];
        }
    }

    pub(crate) fn select_tab_at_index(&self, index: usize) {
        // SAFETY: `tabGroup` and `tabbedWindows` return `+0` autoreleased objects or null.
        let (group, windows) = unsafe {
            let g: *mut AnyObject = msg_send![self.window(), tabGroup];
            let w: *mut NSArray = msg_send![self.window(), tabbedWindows];
            (Retained::retain_raw(g), Retained::retain_raw(w))
        };
        if let Some(group) = group
            && let Some(windows) = windows
            && let Some(target) = windows.object_at_index(index)
        {
            // SAFETY: `group` is a live `NSWindowTabGroup` and `target` is a live `NSWindow`.
            unsafe {
                let (): () = msg_send![&*group, setSelectedWindow: target.as_ptr()];
            }
        }
    }

    pub(crate) fn num_tabs(&self) -> usize {
        // SAFETY: `tabbedWindows` returns a `+0` `NSArray *` or null.
        let raw: *mut NSArray = unsafe { msg_send![self.window(), tabbedWindows] };
        // SAFETY: Retains the `+0` `NSArray *` if non-null.
        let windows = unsafe { Retained::retain_raw(raw) };
        windows.map_or(1, |w| w.count())
    }

    pub(crate) fn is_document_edited(&self) -> bool {
        // SAFETY: `self.window()` is a live `RuneWindow` on the main thread.
        let ok: BOOL = unsafe { msg_send![self.window(), isDocumentEdited] };
        from_objc_bool(ok)
    }

    pub(crate) fn set_document_edited(&self, edited: bool) {
        self.window().set_document_edited(edited);
    }

    pub(crate) fn set_option_as_alt(&self, opt: OptionAsAlt) {
        self.view().set_option_as_alt(opt);
    }

    pub(crate) fn option_as_alt(&self) -> OptionAsAlt {
        self.view().option_as_alt()
    }

    pub(crate) fn set_borderless_game(&self, enabled: bool) {
        self.state().is_borderless_game.set(enabled);
    }

    pub(crate) fn is_borderless_game(&self) -> bool {
        self.state().is_borderless_game.get()
    }
}

pub(crate) fn appearance_to_theme(appearance: &NSAppearance) -> Theme {
    // SAFETY: `NSAppearanceNameAqua` is an immutable AppKit `NSString *` constant.
    let aqua = unsafe { retain_static_str(NSAppearanceNameAqua) };
    let dark = NSString::from_str("NSAppearanceNameDarkAqua");
    let ptrs = [aqua.as_objc_ptr(), dark.as_objc_ptr()];
    // SAFETY: `aqua` and `dark` stay alive across `NSArray::from_ptrs`.
    let names = unsafe { NSArray::from_ptrs(&ptrs) };
    // SAFETY: `names` contains only `NSAppearanceName` (`NSString`) instances.
    let best = unsafe { appearance.best_match_from_appearances(&names) };
    match best {
        Some(best) if best.is_equal_to_string(&dark) => Theme::Dark,
        _ => Theme::Light,
    }
}

pub(crate) fn theme_to_appearance(theme: Option<Theme>) -> Option<Retained<NSAppearance>> {
    match theme? {
        Theme::Light => {
            // SAFETY: `NSAppearanceNameAqua` is an immutable AppKit `NSString *` constant.
            let aqua = unsafe { retain_static_str(NSAppearanceNameAqua) };
            NSAppearance::appearance_named(&aqua)
        }
        Theme::Dark => NSAppearance::appearance_named(&NSString::from_str("NSAppearanceNameDarkAqua")),
    }
}
