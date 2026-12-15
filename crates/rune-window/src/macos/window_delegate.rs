//! macOS `RuneWindowDelegate` (`NSWindowDelegate`), KVO appearance observer, and chrome/cursor ops.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, Mutex};

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel,
};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSApplication, NSApplicationPresentationOptions,
    NSRequestUserAttentionType, NSWindow, NSWindowButton, NSWindowDelegate, NSWindowLevel,
    NSWindowOcclusionState, NSWindowSharingType, NSWindowStyleMask,
};
use objc2_core_foundation::CGFloat;
use objc2_core_graphics::{kCGFloatingWindowLevel, kCGNormalWindowLevel};
use objc2_foundation::{
    NSDictionary, NSKeyValueChangeKey, NSKeyValueChangeNewKey, NSKeyValueChangeOldKey,
    NSKeyValueObservingOptions, NSNotification, NSObject, NSObjectNSDelayedPerforming,
    NSNumber, NSObjectNSKeyValueObserverRegistration, NSObjectProtocol, NSPoint, NSRect, NSSize,
    NSString, ns_string,
};

use super::app::RuneApplicationDelegate;
use super::event_loop::RunLoop;
use super::fullscreen::{
    FullscreenHideAction, FullscreenHideEvent, FullscreenHideState, appearance_to_theme,
    restore_and_release_display, theme_to_appearance,
};
use super::monitor::flip_window_screen_coordinates;
use super::view::RuneView;
use super::window::{RuneWindow, new_ns_window};
use crate::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize, Position, Size};
use crate::event::{InnerSizeWriter, WindowEvent};
use crate::event_loop::{NotSupportedError, OsError};
use crate::window::{
    Fullscreen, Theme, UserAttentionType, WindowAttributes, WindowButtons,
    WindowId, WindowLevel,
};

#[derive(Debug)]
pub(crate) struct AdoptedPanel {
    pub(crate) panel: Retained<NSWindow>,
    pub(crate) ordinary: bool,
}

#[derive(Debug)]
pub(crate) struct DelegateState {
    pub(crate) app_delegate: Retained<RuneApplicationDelegate>,
    pub(crate) window: Retained<RuneWindow>,
    pub(crate) view: Retained<RuneView>,
    pub(crate) adopted_panel: RefCell<Option<AdoptedPanel>>,
    pub(crate) content_aspect_ratio: Cell<Option<NSSize>>,
    pub(crate) previous_position: Cell<NSPoint>,
    pub(crate) previous_scale_factor: Cell<f64>,
    pub(crate) resize_increments: Cell<NSSize>,
    pub(crate) decorations: Cell<bool>,
    pub(crate) resizable: Cell<bool>,
    pub(crate) maximized: Cell<bool>,
    pub(crate) deferred_maximized: Cell<Option<bool>>,
    pub(crate) save_presentation_opts: Cell<Option<NSApplicationPresentationOptions>>,
    pub(crate) initial_fullscreen: Cell<bool>,
    pub(crate) fullscreen: RefCell<Option<Fullscreen>>,
    pub(crate) pending_fullscreen: RefCell<Option<Fullscreen>>,
    pub(crate) target_fullscreen: RefCell<Option<Option<Fullscreen>>>,
    pub(crate) in_fullscreen_transition: Cell<bool>,
    pub(crate) fullscreen_hide: Cell<FullscreenHideState>,
    pub(crate) standard_frame: Cell<Option<NSRect>>,
    pub(crate) is_simple_fullscreen: Cell<bool>,
    pub(crate) saved_style: Cell<Option<NSWindowStyleMask>>,
    pub(crate) is_borderless_game: Cell<bool>,
    pub(crate) initial_active: Cell<bool>,
    pub(crate) last_appearance: Cell<Option<Theme>>,
    pub(crate) closing: Cell<bool>,
    pub(crate) fullscreen_retry_gen: Cell<u64>,
    pub(crate) pending_fullscreen_retry_gen: Cell<Option<u64>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RuneWindowDelegate"]
    #[ivars = DelegateState]
    pub(crate) struct RuneWindowDelegate;

    unsafe impl NSObjectProtocol for RuneWindowDelegate {}

    unsafe impl NSWindowDelegate for RuneWindowDelegate {
        #[unsafe(method(windowShouldClose:))]
        fn window_should_close(&self, _: Option<&NSWindow>) -> bool {
            self.queue_event(WindowEvent::CloseRequested);
            false
        }

        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _: Option<&NSNotification>) {
            self.ivars().closing.set(true);
            self.ivars().initial_fullscreen.set(false);
            self.invalidate_fullscreen_retry();
            self.detach_from_panel();
            if let Some(Fullscreen::Exclusive(mode)) = self.ivars().fullscreen.replace(None) {
                restore_and_release_display(&mode.monitor());
            }
            self.ivars().pending_fullscreen.replace(None);
            self.ivars().deferred_maximized.set(None);
            self.ivars().fullscreen_hide.set(FullscreenHideState::Windowed);
            autoreleasepool(|_| {
                self.window().setDelegate(None);
            });
            self.queue_event(WindowEvent::Destroyed);
        }

        #[unsafe(method(windowDidResize:))]
        fn window_did_resize(&self, _: Option<&NSNotification>) {
            self.emit_move_event();
        }

        #[unsafe(method(windowWillStartLiveResize:))]
        fn window_will_start_live_resize(&self, _: Option<&NSNotification>) {
            let target = self.geometry_window();
            if let Some(ratio) = self.ivars().content_aspect_ratio.get() {
                target.setContentAspectRatio(ratio);
            } else {
                target.setContentResizeIncrements(self.ivars().resize_increments.get());
            }
        }

        #[unsafe(method(windowDidEndLiveResize:))]
        fn window_did_end_live_resize(&self, _: Option<&NSNotification>) {
            let target = self.geometry_window();
            if let Some(ratio) = self.ivars().content_aspect_ratio.get() {
                target.setContentAspectRatio(ratio);
            } else {
                target.setContentResizeIncrements(NSSize::new(1.0, 1.0));
            }
        }

        #[unsafe(method(windowDidMove:))]
        fn window_did_move(&self, _: Option<&NSNotification>) {
            self.emit_move_event();
        }

        #[unsafe(method(windowDidChangeBackingProperties:))]
        fn window_did_change_backing_properties(&self, _: Option<&NSNotification>) {
            let scale_factor = self.scale_factor();
            if scale_factor == self.ivars().previous_scale_factor.get() {
                return;
            }
            self.ivars().previous_scale_factor.set(scale_factor);
            let mtm = MainThreadMarker::from(self);
            let this = self.retain();
            RunLoop::main(mtm).queue_closure(move || {
                this.handle_scale_factor_changed(scale_factor);
            });
        }

        #[unsafe(method(windowDidBecomeKey:))]
        fn window_did_become_key(&self, _: Option<&NSNotification>) {
            self.queue_event(WindowEvent::Focused(true));
        }

        #[unsafe(method(windowDidResignKey:))]
        fn window_did_resign_key(&self, _: Option<&NSNotification>) {
            self.view().reset_modifiers();
            self.queue_event(WindowEvent::Focused(false));
        }

        #[unsafe(method(windowWillEnterFullScreen:))]
        fn window_will_enter_fullscreen(&self, _: Option<&NSNotification>) {
            self.invalidate_fullscreen_retry();
            let maximized =
                self.ivars().deferred_maximized.take().unwrap_or_else(|| self.is_zoomed());
            self.ivars().maximized.set(maximized);
            let needs_fs = self.ivars().fullscreen.borrow().is_none();
            if needs_fs {
                let monitor = self.current_monitor();
                *self.ivars().fullscreen.borrow_mut() = Some(Fullscreen::Borderless(monitor));
            }
            self.ivars().in_fullscreen_transition.set(true);
            let action = self.step_fullscreen_hide(FullscreenHideEvent::WillEnterFullScreen);
            self.apply_fullscreen_hide_action(action);
        }

        #[unsafe(method(window:willUseFullScreenPresentationOptions:))]
        fn window_will_use_fullscreen_presentation_options(
            &self,
            _: Option<&NSWindow>,
            proposed_options: NSApplicationPresentationOptions,
        ) -> NSApplicationPresentationOptions {
            if matches!(*self.ivars().fullscreen.borrow(), Some(Fullscreen::Exclusive(_))) {
                NSApplicationPresentationOptions::FullScreen
                    | NSApplicationPresentationOptions::HideDock
                    | NSApplicationPresentationOptions::HideMenuBar
            } else {
                proposed_options
            }
        }

        #[unsafe(method(windowWillExitFullScreen:))]
        fn window_will_exit_fullscreen(&self, _: Option<&NSNotification>) {
            self.ivars().in_fullscreen_transition.set(true);
            let action = self.step_fullscreen_hide(FullscreenHideEvent::WillExitFullScreen);
            self.apply_fullscreen_hide_action(action);
        }

        #[unsafe(method(windowDidEnterFullScreen:))]
        fn window_did_enter_fullscreen(&self, _: Option<&NSNotification>) {
            self.ivars().initial_fullscreen.set(false);
            self.invalidate_fullscreen_retry();
            self.ivars().in_fullscreen_transition.set(false);
            let action = self.step_fullscreen_hide(FullscreenHideEvent::DidEnterFullScreen);
            if action != FullscreenHideAction::None {
                self.ivars().target_fullscreen.replace(None);
                self.apply_fullscreen_hide_action(action);
                return;
            }
            if let Some(target) = self.ivars().target_fullscreen.take() {
                self.set_fullscreen(target);
            }
        }

        #[unsafe(method(windowDidExitFullScreen:))]
        fn window_did_exit_fullscreen(&self, _: Option<&NSNotification>) {
            self.restore_state_from_fullscreen();
            self.ivars().in_fullscreen_transition.set(false);
            let action = self.step_fullscreen_hide(FullscreenHideEvent::DidExitFullScreen);
            if action != FullscreenHideAction::None {
                self.ivars().target_fullscreen.replace(None);
                self.apply_fullscreen_hide_action(action);
                return;
            }
            if let Some(target) = self.ivars().target_fullscreen.take() {
                self.set_fullscreen(target);
            }
        }

        #[unsafe(method(windowDidFailToEnterFullScreen:))]
        fn window_did_fail_to_enter_fullscreen(&self, _: Option<&NSWindow>) {
            self.ivars().in_fullscreen_transition.set(false);
            self.ivars().target_fullscreen.replace(None);
            let action = self.step_fullscreen_hide(FullscreenHideEvent::DidFailToEnterFullScreen);
            if action != FullscreenHideAction::None {
                self.ivars().initial_fullscreen.set(false);
                self.invalidate_fullscreen_retry();
                self.restore_state_from_fullscreen();
                self.apply_fullscreen_hide_action(action);
                return;
            }
            if self.ivars().initial_fullscreen.get()
                && !self.ivars().closing.get()
                && self.window().isVisible()
            {
                let token = NSNumber::new_u64(self.arm_fullscreen_retry());
                // SAFETY: Schedules `retryInitialFullScreen:` on `self` (retaining the delegate)
                // with a monotonic generation token checked before calling `toggleFullScreen:`.
                unsafe {
                    self.performSelector_withObject_afterDelay(
                        sel!(retryInitialFullScreen:),
                        Some(&token),
                        0.5,
                    );
                }
            } else {
                self.restore_state_from_fullscreen();
            }
        }

        #[unsafe(method(windowDidFailToExitFullScreen:))]
        fn window_did_fail_to_exit_fullscreen(&self, _: Option<&NSWindow>) {
            self.ivars().in_fullscreen_transition.set(false);
            self.ivars().target_fullscreen.replace(None);
            let needs_sync = self.window().styleMask().contains(NSWindowStyleMask::FullScreen)
                && self.ivars().fullscreen.borrow().is_none();
            if needs_sync {
                let monitor = self.current_monitor();
                *self.ivars().fullscreen.borrow_mut() = Some(Fullscreen::Borderless(monitor));
            }
            let action = self.step_fullscreen_hide(FullscreenHideEvent::DidFailToExitFullScreen);
            self.apply_fullscreen_hide_action(action);
        }

        #[unsafe(method(windowDidChangeOcclusionState:))]
        fn window_did_change_occlusion_state(&self, _: Option<&NSNotification>) {
            let visible = self
                .effective_window()
                .occlusionState()
                .contains(NSWindowOcclusionState::Visible);
            self.queue_event(WindowEvent::Occluded(!visible));
        }

        #[unsafe(method(windowDidChangeScreen:))]
        fn window_did_change_screen(&self, _: Option<&NSNotification>) {
            if self.ivars().is_simple_fullscreen.get()
                && let Some(screen) = self.window().screen()
            {
                self.window().setFrame_display(screen.frame(), true);
            }
        }
    }

    // Key-Value Observing & guarded fullscreen retry selector.
    impl RuneWindowDelegate {
        #[unsafe(method(retryInitialFullScreen:))]
        fn retry_initial_fullscreen(&self, token: Option<&AnyObject>) {
            if let Some(num) = token.and_then(|obj| obj.downcast_ref::<NSNumber>()) {
                self.retry_initial_fullscreen_if_current(num.as_u64());
            }
        }

        #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
        fn observe_value(
            &self,
            key_path: Option<&NSString>,
            _object: Option<&AnyObject>,
            change: Option<&NSDictionary<NSKeyValueChangeKey, AnyObject>>,
            _context: *mut c_void,
        ) {
            if key_path != Some(ns_string!("effectiveAppearance")) {
                return;
            }
            let Some(change) = change else {
                return;
            };
            // SAFETY: `NSKeyValueChangeOldKey` and `NSKeyValueChangeNewKey` are Foundation constants.
            let old = change
                .objectForKey(unsafe { NSKeyValueChangeOldKey })
                .and_then(|v| v.downcast::<NSAppearance>().ok());
            // SAFETY: `NSKeyValueChangeNewKey` is an immutable Foundation constant.
            let new = change
                .objectForKey(unsafe { NSKeyValueChangeNewKey })
                .and_then(|v| v.downcast::<NSAppearance>().ok());

            let Some(new_app) = new else {
                if let Some(old_app) = old {
                    self.ivars().last_appearance.set(Some(appearance_to_theme(&old_app)));
                }
                return;
            };

            let new_theme = appearance_to_theme(&new_app);
            let old_theme = old
                .map(|o| appearance_to_theme(&o))
                .or_else(|| self.ivars().last_appearance.get());
            self.ivars().last_appearance.set(Some(new_theme));

            if self.window().appearance().is_some() || old_theme == Some(new_theme) {
                return;
            }
            self.queue_event(WindowEvent::ThemeChanged(new_theme));
        }
    }
);

impl Drop for RuneWindowDelegate {
    fn drop(&mut self) {
        // SAFETY: Removes the exact `effectiveAppearance` observer added in `RuneWindowDelegate::new`.
        unsafe {
            self.window().removeObserver_forKeyPath(self, ns_string!("effectiveAppearance"));
        }
    }
}

impl RuneWindowDelegate {
    pub(crate) fn new(
        app_delegate: &RuneApplicationDelegate,
        attrs: WindowAttributes,
        mtm: MainThreadMarker,
    ) -> Result<Retained<Self>, OsError> {
        let (window, view) = new_ns_window(app_delegate, &attrs, mtm)
            .ok_or_else(|| OsError::new("failed to create NSWindow"))?;

        let scale_factor = window.backingScaleFactor();
        let resize_increments = match attrs
            .resize_increments
            .map(|i| i.to_logical::<f64>(scale_factor))
        {
            Some(LogicalSize { width, height }) if width >= 1.0 && height >= 1.0 => {
                NSSize::new(width, height)
            }
            _ => NSSize::new(1.0, 1.0),
        };

        if let Some(appearance) = theme_to_appearance(attrs.preferred_theme) {
            window.setAppearance(Some(&appearance));
        }

        let delegate = mtm.alloc().set_ivars(DelegateState {
            app_delegate: app_delegate.retain(),
            window: window.retain(),
            view,
            adopted_panel: RefCell::new(None),
            content_aspect_ratio: Cell::new(None),
            previous_position: Cell::new(flip_window_screen_coordinates(window.frame())),
            previous_scale_factor: Cell::new(scale_factor),
            resize_increments: Cell::new(resize_increments),
            decorations: Cell::new(attrs.decorations),
            resizable: Cell::new(attrs.resizable),
            maximized: Cell::new(attrs.maximized),
            deferred_maximized: Cell::new(None),
            save_presentation_opts: Cell::new(None),
            initial_fullscreen: Cell::new(attrs.fullscreen.is_some()),
            fullscreen: RefCell::new(None),
            pending_fullscreen: RefCell::new(None),
            target_fullscreen: RefCell::new(None),
            in_fullscreen_transition: Cell::new(false),
            fullscreen_hide: Cell::new(FullscreenHideState::Windowed),
            standard_frame: Cell::new(None),
            is_simple_fullscreen: Cell::new(false),
            saved_style: Cell::new(None),
            is_borderless_game: Cell::new(attrs.macos.borderless_game),
            initial_active: Cell::new(attrs.active),
            last_appearance: Cell::new(None),
            closing: Cell::new(false),
            fullscreen_retry_gen: Cell::new(0),
            pending_fullscreen_retry_gen: Cell::new(None),
        });
        // SAFETY: Designated `-[NSObject init]` on freshly allocated `RuneWindowDelegate`.
        let delegate: Retained<Self> = unsafe { msg_send![super(delegate), init] };

        if scale_factor != 1.0 {
            let d = delegate.clone();
            RunLoop::main(mtm).queue_closure(move || d.handle_scale_factor_changed(scale_factor));
        }
        window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

        // SAFETY: Removed unconditionally in `Drop for RuneWindowDelegate`.
        unsafe {
            window.addObserver_forKeyPath_options_context(
                &delegate,
                ns_string!("effectiveAppearance"),
                NSKeyValueObservingOptions::New | NSKeyValueObservingOptions::Old,
                ptr::null_mut(),
            );
        }

        if attrs.blur {
            delegate.set_blur(true);
        }
        if let Some(min) = attrs.min_inner_size {
            delegate.set_min_inner_size(Some(min));
        }
        if let Some(max) = attrs.max_inner_size {
            delegate.set_max_inner_size(Some(max));
        }
        delegate.set_window_level(attrs.window_level);
        delegate.set_cursor(attrs.cursor);
        delegate.queue_event(WindowEvent::Focused(false));

        let maximize_first = attrs.maximized && attrs.fullscreen.is_none();
        if maximize_first {
            delegate.set_maximized(true);
        }
        delegate.set_fullscreen_inner(attrs.fullscreen, attrs.visible);

        if attrs.visible {
            if attrs.active {
                window.makeKeyAndOrderFront(None);
            } else {
                window.orderFront(None);
            }
        }
        if attrs.maximized && !maximize_first {
            delegate.set_maximized(true);
        }

        Ok(delegate)
    }

    pub(crate) fn state(&self) -> &DelegateState {
        self.ivars()
    }

    pub(crate) fn view(&self) -> Retained<RuneView> {
        self.ivars().view.clone()
    }

    pub(crate) fn window(&self) -> &RuneWindow {
        &self.ivars().window
    }

    /// Returns the adopted panel when attached (overlay or ordinary), else the source `RuneWindow`.
    pub(crate) fn effective_window(&self) -> Retained<NSWindow> {
        if let Some(adopted) = self.ivars().adopted_panel.borrow().as_ref() {
            return adopted.panel.clone();
        }
        self.window().retain().into_super()
    }

    /// Returns the adopted panel when attached as an ordinary panel host, else the source `RuneWindow`.
    pub(crate) fn geometry_window(&self) -> Retained<NSWindow> {
        if let Some(adopted) = self.ivars().adopted_panel.borrow().as_ref()
            && adopted.ordinary
        {
            return adopted.panel.clone();
        }
        self.window().retain().into_super()
    }

    pub(crate) fn id(&self) -> WindowId {
        self.window().id()
    }

    pub(crate) fn wants_initial_activation(&self) -> bool {
        self.ivars().initial_active.get()
    }

    fn queue_event(&self, event: WindowEvent) {
        self.ivars().app_delegate.maybe_queue_window_event(self.id(), event);
    }

    fn handle_scale_factor_changed(&self, scale_factor: CGFloat) {
        let win_id = self.id();
        let target = self.geometry_window();
        let content_size = target.contentRectForFrameRect(target.frame()).size;
        let suggested =
            LogicalSize::new(content_size.width, content_size.height).to_physical::<u32>(scale_factor);
        let shared = Arc::new(Mutex::new(suggested));
        self.ivars().app_delegate.handle_window_event(
            win_id,
            WindowEvent::ScaleFactorChanged {
                scale_factor,
                inner_size_writer: InnerSizeWriter::new(Arc::downgrade(&shared)),
            },
        );
        let physical_size = *shared.lock().unwrap_or_else(|e| e.into_inner());
        drop(shared);

        if physical_size != suggested {
            let logical = physical_size.to_logical::<f64>(scale_factor);
            target.setContentSize(NSSize::new(logical.width, logical.height));
        }
        self.ivars()
            .app_delegate
            .handle_window_event(win_id, WindowEvent::Resized(physical_size));
    }

    fn emit_move_event(&self) {
        let target = self.geometry_window();
        let pos = flip_window_screen_coordinates(target.frame());
        if self.ivars().previous_position.get() == pos {
            return;
        }
        self.ivars().previous_position.set(pos);
        let phys = LogicalPosition::new(pos.x, pos.y).to_physical(self.scale_factor());
        self.queue_event(WindowEvent::Moved(phys));
    }

    pub(crate) fn set_style_mask(&self, mask: NSWindowStyleMask) {
        self.window().setStyleMask(mask);
        let _ = self.window().makeFirstResponder(Some(&self.view()));
    }

    pub(crate) fn scale_factor(&self) -> f64 {
        self.effective_window().backingScaleFactor()
    }

    pub(crate) fn request_redraw(&self) {
        self.ivars().app_delegate.queue_redraw(self.id());
    }

    pub(crate) fn outer_position(&self) -> Result<PhysicalPosition<i32>, NotSupportedError> {
        let pos = flip_window_screen_coordinates(self.geometry_window().frame());
        Ok(LogicalPosition::new(pos.x, pos.y).to_physical(self.scale_factor()))
    }

    pub(crate) fn inner_position(&self) -> Result<PhysicalPosition<i32>, NotSupportedError> {
        let target = self.geometry_window();
        let rect = target.contentRectForFrameRect(target.frame());
        let pos = flip_window_screen_coordinates(rect);
        Ok(LogicalPosition::new(pos.x, pos.y).to_physical(self.scale_factor()))
    }

    pub(crate) fn set_outer_position(&self, position: Position) {
        let pos = position.to_logical::<f64>(self.scale_factor());
        let target = self.geometry_window();
        let point = flip_window_screen_coordinates(NSRect::new(
            NSPoint::new(pos.x, pos.y),
            target.frame().size,
        ));
        target.setFrameOrigin(point);
    }

    pub(crate) fn inner_size(&self) -> PhysicalSize<u32> {
        let target = self.geometry_window();
        let rect = target.contentRectForFrameRect(target.frame());
        LogicalSize::new(rect.size.width, rect.size.height).to_physical(self.scale_factor())
    }

    pub(crate) fn outer_size(&self) -> PhysicalSize<u32> {
        let frame = self.geometry_window().frame();
        LogicalSize::new(frame.size.width, frame.size.height).to_physical(self.scale_factor())
    }

    pub(crate) fn request_inner_size(&self, size: Size) -> Option<PhysicalSize<u32>> {
        let logical = size.to_logical::<f64>(self.scale_factor());
        self.geometry_window().setContentSize(NSSize::new(logical.width, logical.height));
        None
    }

    pub(crate) fn resize_increments(&self) -> Option<PhysicalSize<u32>> {
        let inc = self.ivars().resize_increments.get();
        if inc.width > 1.0 || inc.height > 1.0 {
            Some(LogicalSize::new(inc.width, inc.height).to_physical(self.scale_factor()))
        } else {
            None
        }
    }

    pub(crate) fn set_resize_increments(&self, increments: Option<Size>) {
        let inc = increments
            .map(|s| {
                let logical = s.to_logical::<f64>(self.scale_factor());
                NSSize::new(logical.width.max(1.0), logical.height.max(1.0))
            })
            .unwrap_or_else(|| NSSize::new(1.0, 1.0));
        self.ivars().resize_increments.set(inc);
    }

    pub(crate) fn set_resizable(&self, resizable: bool) {
        self.ivars().resizable.set(resizable);
        if self.ivars().fullscreen.borrow().is_none() {
            let mut mask = self.window().styleMask();
            mask.set(NSWindowStyleMask::Resizable, resizable);
            self.set_style_mask(mask);
        }
    }

    pub(crate) fn is_resizable(&self) -> bool {
        self.window().isResizable()
    }

    pub(crate) fn set_enabled_buttons(&self, buttons: WindowButtons) {
        let mut mask = self.window().styleMask();
        mask.set(NSWindowStyleMask::Closable, buttons.contains(WindowButtons::CLOSE));
        mask.set(NSWindowStyleMask::Miniaturizable, buttons.contains(WindowButtons::MINIMIZE));
        self.set_style_mask(mask);
        if let Some(btn) = self.window().standardWindowButton(NSWindowButton::ZoomButton) {
            btn.setEnabled(buttons.contains(WindowButtons::MAXIMIZE));
        }
    }

    pub(crate) fn enabled_buttons(&self) -> WindowButtons {
        let mut buttons = WindowButtons::empty();
        if self.window().isMiniaturizable() {
            buttons |= WindowButtons::MINIMIZE;
        }
        if self
            .window()
            .standardWindowButton(NSWindowButton::ZoomButton)
            .is_none_or(|b| b.isEnabled())
        {
            buttons |= WindowButtons::MAXIMIZE;
        }
        if self.window().hasCloseBox() {
            buttons |= WindowButtons::CLOSE;
        }
        buttons
    }

    pub(crate) fn is_minimized(&self) -> Option<bool> {
        Some(self.window().isMiniaturized())
    }

    pub(crate) fn is_maximized(&self) -> bool {
        self.is_zoomed()
    }

    pub(crate) fn set_decorations(&self, decorations: bool) {
        if decorations == self.ivars().decorations.get() {
            return;
        }
        self.ivars().decorations.set(decorations);
        if self.ivars().fullscreen.borrow().is_some() {
            return;
        }
        let mut mask = if decorations {
            NSWindowStyleMask::Closable
                | NSWindowStyleMask::Miniaturizable
                | NSWindowStyleMask::Resizable
                | NSWindowStyleMask::Titled
        } else {
            NSWindowStyleMask::Borderless | NSWindowStyleMask::Resizable
        };
        if !self.ivars().resizable.get() {
            mask &= !NSWindowStyleMask::Resizable;
        }
        self.set_style_mask(mask);
    }

    pub(crate) fn is_decorated(&self) -> bool {
        self.ivars().decorations.get()
    }

    pub(crate) fn set_window_level(&self, level: WindowLevel) {
        let ns_level = match level {
            WindowLevel::AlwaysOnTop => kCGFloatingWindowLevel as NSWindowLevel,
            WindowLevel::AlwaysOnBottom => (kCGNormalWindowLevel - 1) as NSWindowLevel,
            WindowLevel::Normal => kCGNormalWindowLevel as NSWindowLevel,
        };
        self.geometry_window().setLevel(ns_level);
    }

    pub(crate) fn set_ime_cursor_area(&self, spot: Position, size: Size) {
        let scale = self.scale_factor();
        let pos = spot.to_logical::<f64>(scale);
        let sz = size.to_logical::<f64>(scale);
        self.view().ime_set_cursor_area(NSPoint::new(pos.x, pos.y), NSSize::new(sz.width, sz.height));
    }

    pub(crate) fn set_ime_allowed(&self, allowed: bool) {
        self.view().ime_set_allowed(allowed);
    }

    pub(crate) fn focus_window(&self) {
        let mtm = MainThreadMarker::from(self);
        if !self.window().isMiniaturized() && self.window().isVisible() {
            self.ivars().initial_active.set(true);
            #[allow(deprecated)]
            NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
            self.window().makeKeyAndOrderFront(None);
        }
    }

    pub(crate) fn has_focus(&self) -> bool {
        self.geometry_window().isKeyWindow()
    }

    pub(crate) fn request_user_attention(&self, request_type: Option<UserAttentionType>) {
        let mtm = MainThreadMarker::from(self);
        if let Some(ty) = request_type {
            let ns_ty = match ty {
                UserAttentionType::Critical => NSRequestUserAttentionType::CriticalRequest,
                UserAttentionType::Informational => NSRequestUserAttentionType::InformationalRequest,
            };
            NSApplication::sharedApplication(mtm).requestUserAttention(ns_ty);
        }
    }

    pub(crate) fn theme(&self) -> Option<Theme> {
        self.window().appearance().map(|a| appearance_to_theme(&a)).or_else(|| {
            let mtm = MainThreadMarker::from(self);
            let app = NSApplication::sharedApplication(mtm);
            if app.respondsToSelector(sel!(effectiveAppearance)) {
                Some(appearance_to_theme(&app.effectiveAppearance()))
            } else {
                Some(Theme::Light)
            }
        })
    }

    pub(crate) fn set_theme(&self, theme: Option<Theme>) {
        self.window().setAppearance(theme_to_appearance(theme).as_deref());
    }

    pub(crate) fn set_content_protected(&self, protected: bool) {
        self.window().setSharingType(if protected {
            NSWindowSharingType::None
        } else {
            NSWindowSharingType::ReadOnly
        });
    }

}
