//! macOS fullscreen / simple-fullscreen / maximize / deferred-hide state machine and window state ops.

#![allow(unsafe_code)]

use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSAppearance, NSAppearanceNameAqua, NSApplication, NSApplicationPresentationOptions, NSScreen,
    NSWindowLevel, NSWindowStyleMask,
};
use objc2_core_graphics::kCGNormalWindowLevel;
use objc2_foundation::{NSArray, NSPoint, NSRect, NSSize, NSString, ns_string};

use super::monitor::{self, monitor_for_screen, ns_screen_for_display_id};
use super::window_delegate::RuneWindowDelegate;
use crate::dpi::{LogicalSize, Size};
use crate::monitor::{MonitorHandle, MonitorNativeId};
use crate::platform::macos::OptionAsAlt;
use crate::window::{Fullscreen, Theme};

pub(crate) const DEFAULT_STANDARD_FRAME: NSRect =
    NSRect::new(NSPoint::new(50.0, 50.0), NSSize::new(800.0, 600.0));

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

impl RuneWindowDelegate {
    pub(crate) fn step_fullscreen_hide(&self, event: FullscreenHideEvent) -> FullscreenHideAction {
        let mut state = self.state().fullscreen_hide.get();
        let action = state.step(event);
        self.state().fullscreen_hide.set(state);
        action
    }

    pub(crate) fn apply_fullscreen_hide_action(&self, action: FullscreenHideAction) {
        match action {
            FullscreenHideAction::None => {}
            FullscreenHideAction::OrderOut => self.window().orderOut(None),
            FullscreenHideAction::ExitFullScreen => {
                self.state().initial_fullscreen.set(false);
                self.state().target_fullscreen.replace(None);
                if self.state().fullscreen.borrow().is_some() {
                    self.set_fullscreen(None);
                } else {
                    self.window().setLevel(kCGNormalWindowLevel as NSWindowLevel);
                    self.window().toggleFullScreen(None);
                }
            }
        }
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
            self.window().makeKeyAndOrderFront(None);
        } else {
            self.state().initial_fullscreen.set(false);
            self.state().pending_fullscreen.replace(None);
            self.state().deferred_maximized.set(None);
            self.state().target_fullscreen.replace(None);
            let style_mask_fullscreen =
                self.window().styleMask().contains(NSWindowStyleMask::FullScreen);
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
        if window.isMiniaturized()
            || window.isZoomed()
            || self.state().maximized.get()
            || window.styleMask().contains(NSWindowStyleMask::FullScreen)
            || self.state().fullscreen.borrow().is_some()
            || self.state().pending_fullscreen.borrow().is_some()
            || self.state().initial_fullscreen.get()
            || self.state().in_fullscreen_transition.get()
            || self.state().is_simple_fullscreen.get()
        {
            return;
        }
        let frame = window.frame();
        let content_size = window.contentRectForFrameRect(frame).size;
        let clamped_content = clamp(content_size);
        let clamped_outer = window
            .frameRectForContentRect(NSRect::new(NSPoint::ZERO, clamped_content))
            .size;
        if let Some(new_frame) =
            clamped_frame_preserving_top_left(frame, content_size, clamped_content, clamped_outer)
        {
            window.setFrame_display(new_frame, window.isVisible());
        }
    }

    pub(crate) fn set_min_inner_size(&self, dimensions: Option<Size>) {
        let dim = dimensions.unwrap_or(Size::Logical(LogicalSize::new(0.0, 0.0)));
        let min = dim.to_logical::<f64>(self.scale_factor());
        let min_size = NSSize::new(min.width, min.height);
        self.window().setContentMinSize(min_size);
        self.clamp_inner_size_if_restored(|mut cur| {
            cur.width = cur.width.max(min_size.width);
            cur.height = cur.height.max(min_size.height);
            cur
        });
    }

    pub(crate) fn set_max_inner_size(&self, dimensions: Option<Size>) {
        let dim = dimensions
            .unwrap_or(Size::Logical(LogicalSize::new(f64::from(f32::MAX), f64::from(f32::MAX))));
        let max = dim.to_logical::<f64>(self.scale_factor());
        let max_size = NSSize::new(max.width, max.height);
        self.window().setContentMaxSize(max_size);
        self.clamp_inner_size_if_restored(|mut cur| {
            cur.width = cur.width.min(max_size.width);
            cur.height = cur.height.min(max_size.height);
            cur
        });
    }

    pub(crate) fn is_zoomed(&self) -> bool {
        let curr = self.window().styleMask();
        let required = NSWindowStyleMask::Titled | NSWindowStyleMask::Resizable;
        let temp = !curr.contains(required);
        if temp {
            self.set_style_mask(required);
        }
        let zoomed = self.window().isZoomed();
        if temp {
            self.set_style_mask(curr);
        }
        zoomed
    }

    pub(crate) fn saved_style(&self) -> NSWindowStyleMask {
        let mut mask = self.state().saved_style.take().unwrap_or_else(|| self.window().styleMask());
        mask.set(NSWindowStyleMask::Resizable, self.state().resizable.get());
        mask
    }

    pub(crate) fn restore_state_from_fullscreen(&self) {
        self.state().fullscreen.replace(None);
        self.state().deferred_maximized.set(None);
        let maximized = self.state().maximized.get();
        let mask = self.saved_style();
        self.set_style_mask(mask);
        self.set_maximized(maximized);
    }

    pub(crate) fn set_minimized(&self, minimized: bool) {
        if self.window().isMiniaturized() == minimized {
            return;
        }
        if minimized {
            self.window().miniaturize(Some(self));
        } else {
            self.window().deminiaturize(Some(self));
        }
    }

    pub(crate) fn set_maximized(&self, maximized: bool) {
        let mtm = MainThreadMarker::from(self);
        let deferred = self.state().fullscreen.borrow().is_some()
            || self.state().pending_fullscreen.borrow().is_some();
        if deferred {
            if maximized && self.state().fullscreen.borrow().is_none() && !self.window().isZoomed() {
                self.state().standard_frame.set(Some(self.window().frame()));
            }
            self.state().maximized.set(maximized);
            self.state().deferred_maximized.set(Some(maximized));
            return;
        }

        let resizable = self.window().styleMask().contains(NSWindowStyleMask::Resizable);
        let non_resizable_rect = if !resizable && maximized {
            let Some(screen) = self.window().screen().or_else(|| NSScreen::mainScreen(mtm)) else {
                return;
            };
            Some(screen.visibleFrame())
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

        if resizable {
            self.window().zoom(None);
        } else {
            let rect = non_resizable_rect.unwrap_or_else(|| {
                self.state().standard_frame.get().unwrap_or(DEFAULT_STANDARD_FRAME)
            });
            self.window().setFrame_display(rect, false);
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
        let mtm = MainThreadMarker::from(self);
        let app = NSApplication::sharedApplication(mtm);

        if self.state().is_simple_fullscreen.get() {
            return;
        }
        if self.state().in_fullscreen_transition.get() {
            self.state().target_fullscreen.replace(Some(fullscreen));
            return;
        }
        if !allow_while_hidden
            && !self.window().isVisible()
            && self.state().fullscreen.borrow().is_none()
        {
            if fullscreen.is_none() {
                self.state().initial_fullscreen.set(false);
            }
            self.state().pending_fullscreen.replace(fullscreen);
            return;
        }
        self.state().pending_fullscreen.replace(None);

        let normalized = fullscreen.map(|fs| match fs {
            Fullscreen::Borderless(m) => Fullscreen::Borderless(m),
            Fullscreen::Exclusive(mode) => Fullscreen::Borderless(Some(mode.monitor())),
        });

        let old_fullscreen = self.state().fullscreen.borrow().clone();
        if normalized == old_fullscreen {
            return;
        }

        if let Some(Fullscreen::Borderless(ref target_monitor)) = normalized {
            let monitor = match target_monitor {
                Some(m) => m.clone(),
                None => match self.current_monitor() {
                    Some(m) => m,
                    None => return,
                },
            };
            let screen = match *monitor.native_id_info() {
                MonitorNativeId::MacOS { display_id } => ns_screen_for_display_id(display_id, mtm),
                _ => NSScreen::mainScreen(mtm),
            };
            let Some(new_screen) = screen else {
                return;
            };
            if self.window().screen().as_deref() != Some(&*new_screen) {
                self.window().setFrameOrigin(new_screen.frame().origin);
            }
        }

        self.state().fullscreen.replace(normalized.clone());

        match (old_fullscreen, normalized) {
            (None, Some(_)) => {
                let curr = self.window().styleMask();
                let required = NSWindowStyleMask::Titled | NSWindowStyleMask::Resizable;
                if !curr.contains(required) {
                    self.set_style_mask(required);
                    self.state().saved_style.set(Some(curr));
                }
                if self.is_borderless_game() {
                    app.setPresentationOptions(
                        NSApplicationPresentationOptions::HideDock
                            | NSApplicationPresentationOptions::HideMenuBar,
                    );
                }
                self.window().setLevel(kCGNormalWindowLevel as NSWindowLevel);
                self.window().toggleFullScreen(None);
            }
            (Some(_), None) => {
                self.window().setLevel(kCGNormalWindowLevel as NSWindowLevel);
                self.window().toggleFullScreen(None);
            }
            _ => {}
        }
    }

    pub(crate) fn simple_fullscreen(&self) -> bool {
        self.state().is_simple_fullscreen.get()
    }

    pub(crate) fn set_simple_fullscreen(&self, fullscreen: bool) -> bool {
        let mtm = MainThreadMarker::from(self);
        let app = NSApplication::sharedApplication(mtm);
        let is_native = self.state().fullscreen.borrow().is_some();
        let is_simple = self.state().is_simple_fullscreen.get();
        if is_native || fullscreen == is_simple {
            return false;
        }
        if fullscreen {
            let Some(screen) = self.window().screen().or_else(|| NSScreen::mainScreen(mtm)) else {
                return false;
            };
            self.state()
                .standard_frame
                .set(Some(self.window().contentRectForFrameRect(self.window().frame())));
            self.state().saved_style.set(Some(self.window().styleMask()));
            self.state().save_presentation_opts.set(Some(app.presentationOptions()));
            self.state().is_simple_fullscreen.set(true);
            let opts = if self.is_borderless_game() {
                NSApplicationPresentationOptions::HideDock
                    | NSApplicationPresentationOptions::HideMenuBar
            } else {
                NSApplicationPresentationOptions::AutoHideDock
                    | NSApplicationPresentationOptions::AutoHideMenuBar
            };
            app.setPresentationOptions(opts);
            let mut mask = self.window().styleMask();
            mask &= !(NSWindowStyleMask::Titled
                | NSWindowStyleMask::Miniaturizable
                | NSWindowStyleMask::Resizable);
            self.set_style_mask(mask);
            self.window().setFrame_display(screen.frame(), true);
            self.window().setMovable(false);
        } else {
            let new_mask = self.saved_style();
            self.state().is_simple_fullscreen.set(false);
            if let Some(opts) = self.state().save_presentation_opts.get() {
                app.setPresentationOptions(opts);
            }
            let frame = self.state().standard_frame.get().unwrap_or(DEFAULT_STANDARD_FRAME);
            self.window().setFrame_display(frame, true);
            self.window().setMovable(true);
            self.set_style_mask(new_mask);
        }
        true
    }
}
impl RuneWindowDelegate {
    pub(crate) fn current_monitor(&self) -> Option<MonitorHandle> {
        let screen = self.window().screen()?;
        monitor_for_screen(&screen)
    }

    pub(crate) fn available_monitors(&self) -> Vec<MonitorHandle> {
        monitor::available_monitors()
    }

    pub(crate) fn primary_monitor(&self) -> Option<MonitorHandle> {
        monitor::primary_monitor()
    }

    pub(crate) fn has_shadow(&self) -> bool { self.window().hasShadow() }
    pub(crate) fn set_has_shadow(&self, has_shadow: bool) { self.window().setHasShadow(has_shadow); }
    pub(crate) fn set_tabbing_identifier(&self, id: &str) {
        self.window().setTabbingIdentifier(&NSString::from_str(id));
    }
    pub(crate) fn tabbing_identifier(&self) -> String {
        self.window().tabbingIdentifier().to_string()
    }
    pub(crate) fn select_next_tab(&self) { self.window().selectNextTab(None); }
    pub(crate) fn select_previous_tab(&self) { self.window().selectPreviousTab(None); }
    pub(crate) fn select_tab_at_index(&self, index: usize) {
        if let Some(group) = self.window().tabGroup()
            && let Some(windows) = self.window().tabbedWindows()
            && index < windows.len()
        {
            group.setSelectedWindow(Some(&windows.objectAtIndex(index)));
        }
    }
    pub(crate) fn num_tabs(&self) -> usize {
        self.window().tabbedWindows().map_or(1, |w| w.len())
    }
    pub(crate) fn is_document_edited(&self) -> bool { self.window().isDocumentEdited() }
    pub(crate) fn set_document_edited(&self, edited: bool) { self.window().setDocumentEdited(edited); }
    pub(crate) fn set_option_as_alt(&self, opt: OptionAsAlt) { self.view().set_option_as_alt(opt); }
    pub(crate) fn option_as_alt(&self) -> OptionAsAlt { self.view().option_as_alt() }
    pub(crate) fn set_borderless_game(&self, enabled: bool) {
        self.state().is_borderless_game.set(enabled);
    }
    pub(crate) fn is_borderless_game(&self) -> bool { self.state().is_borderless_game.get() }
}

pub(crate) fn appearance_to_theme(appearance: &NSAppearance) -> Theme {
    let dark = ns_string!("NSAppearanceNameDarkAqua");
    // SAFETY: `NSAppearanceNameAqua` is an immutable AppKit constant.
    let names = NSArray::from_slice(&[unsafe { NSAppearanceNameAqua }, dark]);
    match appearance.bestMatchFromAppearancesWithNames(&names) {
        Some(best) if *best == *dark => Theme::Dark,
        _ => Theme::Light,
    }
}

pub(crate) fn theme_to_appearance(theme: Option<Theme>) -> Option<Retained<NSAppearance>> {
    match theme? {
        // SAFETY: `NSAppearanceNameAqua` is an immutable AppKit constant.
        Theme::Light => NSAppearance::appearanceNamed(unsafe { NSAppearanceNameAqua }),
        Theme::Dark => NSAppearance::appearanceNamed(ns_string!("NSAppearanceNameDarkAqua")),
    }
}