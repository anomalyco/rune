//! macOS `RuneWindow` (`NSWindow` subclass), window creation, and [`PlatformWindow`] wrapper.

#![allow(unsafe_code)]

use std::ops::Range;
use std::ptr::{self, NonNull};
use std::rc::Rc;
use std::sync::Arc;

use objc2::rc::{Retained, autoreleasepool};
use objc2::{MainThreadMarker, MainThreadOnly, Message, define_class, msg_send};
#[allow(deprecated)]
use objc2_app_kit::NSWindowFullScreenButton;
use objc2_app_kit::{
    NSAppKitVersionNumber, NSAppKitVersionNumber10_12, NSBackingStoreType, NSColor, NSEvent,
    NSEventType, NSResponder, NSScreen, NSWindow, NSWindowButton, NSWindowSharingType,
    NSWindowStyleMask, NSWindowTabbingMode, NSWindowTitleVisibility,
};
use objc2_foundation::{NSObject, NSPoint, NSRect, NSSize, NSString};
use raw_window_handle::{
    AppKitDisplayHandle, AppKitWindowHandle, DisplayHandle, HandleError, RawDisplayHandle,
    RawWindowHandle, WindowHandle,
};

use super::{MainThreadBound, ffi};
use super::app::RuneApplicationDelegate;
use super::monitor::{flip_window_screen_coordinates, ns_screen_for_display_id};
use super::view::RuneView;
use super::window_delegate::{AdoptedPanel, RuneWindowDelegate};
use crate::backend::WindowBackend;
use crate::cursor::Cursor;
use crate::dpi::{PhysicalPosition, PhysicalSize, Position, Size};
use crate::event_loop::{ExternalError, NotSupportedError, OsError};
use crate::monitor::{MonitorHandle, MonitorNativeId};
use crate::platform::macos::{
    MacosA11yViewHandler, MacosDragDestination, MacosImeDocument, OptionAsAlt,
};
use crate::window::{
    CursorGrabMode, Fullscreen, ImePurpose, ResizeDirection, Theme, UserAttentionType,
    WindowAttributes, WindowButtons, WindowId, WindowLevel,
};

define_class!(
    #[unsafe(super(NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RuneWindow"]
    #[derive(Debug)]
    pub(crate) struct RuneWindow;

    impl RuneWindow {
        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            true
        }

        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            true
        }

        #[unsafe(method(sendEvent:))]
        fn send_event(&self, event: &NSEvent) {
            // SAFETY: Forwarding `sendEvent:` to `NSWindow`'s superclass implementation.
            let _: () = unsafe { msg_send![super(self), sendEvent: event] };
            if event.r#type() == NSEventType::MouseMoved
                && let Some(content_view) = self.contentView()
                && let Some(rune_view) = content_view.downcast_ref::<RuneView>()
            {
                let is_first_responder = self.firstResponder().is_some_and(|responder| {
                    ptr::eq(
                        Retained::as_ptr(&responder),
                        Retained::as_ptr(&content_view).cast::<NSResponder>(),
                    )
                });
                if !is_first_responder {
                    rune_view.mouse_motion_if_changed(event);
                }
            }
        }
    }
);

impl RuneWindow {
    #[inline]
    pub(crate) fn id(&self) -> WindowId {
        WindowId(ptr::from_ref(self).addr() as u64)
    }
}

/// Allocates and configures a new [`RuneWindow`] and its [`RuneView`] content view.
pub(crate) fn new_ns_window(
    app_delegate: &RuneApplicationDelegate,
    attrs: &WindowAttributes,
    mtm: MainThreadMarker,
) -> Option<(Retained<RuneWindow>, Retained<RuneView>)> {
    autoreleasepool(|_| {
        let screen = match &attrs.fullscreen {
            Some(Fullscreen::Borderless(Some(monitor))) => match *monitor.native_id_info() {
                MonitorNativeId::MacOS { display_id } => {
                    ns_screen_for_display_id(display_id, mtm).or_else(|| NSScreen::mainScreen(mtm))
                }
                _ => NSScreen::mainScreen(mtm),
            },
            Some(Fullscreen::Exclusive(mode)) => match *mode.monitor().native_id_info() {
                MonitorNativeId::MacOS { display_id } => {
                    ns_screen_for_display_id(display_id, mtm).or_else(|| NSScreen::mainScreen(mtm))
                }
                _ => NSScreen::mainScreen(mtm),
            },
            Some(Fullscreen::Borderless(None)) => NSScreen::mainScreen(mtm),
            None => None,
        };

        let frame = match &screen {
            Some(screen) => screen.frame(),
            None => {
                let scale = NSScreen::mainScreen(mtm)
                    .map_or(1.0, |s| s.backingScaleFactor());
                let size = match attrs.inner_size {
                    Some(s) => {
                        let logical = s.to_logical::<f64>(scale);
                        NSSize::new(logical.width, logical.height)
                    }
                    None => NSSize::new(800.0, 600.0),
                };
                let origin = match attrs.position {
                    Some(p) => {
                        let logical = p.to_logical::<f64>(scale);
                        flip_window_screen_coordinates(NSRect::new(
                            NSPoint::new(logical.x, logical.y),
                            size,
                        ))
                    }
                    None => NSPoint::new(0.0, 0.0),
                };
                NSRect::new(origin, size)
            }
        };

        let mut masks = if (!attrs.decorations && screen.is_none()) || attrs.macos.titlebar_hidden {
            NSWindowStyleMask::Borderless
                | NSWindowStyleMask::Resizable
                | NSWindowStyleMask::Miniaturizable
        } else {
            NSWindowStyleMask::Closable
                | NSWindowStyleMask::Miniaturizable
                | NSWindowStyleMask::Resizable
                | NSWindowStyleMask::Titled
        };

        if !attrs.resizable {
            masks &= !NSWindowStyleMask::Resizable;
        }
        if !attrs.enabled_buttons.contains(WindowButtons::MINIMIZE) {
            masks &= !NSWindowStyleMask::Miniaturizable;
        }
        if !attrs.enabled_buttons.contains(WindowButtons::CLOSE) {
            masks &= !NSWindowStyleMask::Closable;
        }
        if attrs.macos.fullsize_content_view {
            masks |= NSWindowStyleMask::FullSizeContentView;
        }

        // SAFETY: Designated `NSWindow` initializer on freshly allocated `RuneWindow`.
        let window: Option<Retained<RuneWindow>> = unsafe {
            msg_send![
                super(mtm.alloc::<RuneWindow>().set_ivars(())),
                initWithContentRect: frame,
                styleMask: masks,
                backing: NSBackingStoreType::Buffered,
                defer: false,
            ]
        };
        let window = window?;

        // Prevent AppKit from over-releasing `RuneWindow` on `close`.
        // SAFETY: `window` is a freshly created `RuneWindow` owned by `Retained`.
        unsafe { window.setReleasedWhenClosed(false) };

        window.setTitle(&NSString::from_str(&attrs.title));
        window.setAcceptsMouseMovedEvents(true);

        if let Some(identifier) = &attrs.macos.tabbing_identifier {
            window.setTabbingIdentifier(&NSString::from_str(identifier));
            window.setTabbingMode(NSWindowTabbingMode::Preferred);
        }
        if attrs.content_protected {
            window.setSharingType(NSWindowSharingType::None);
        }
        if attrs.macos.titlebar_transparent {
            window.setTitlebarAppearsTransparent(true);
        }
        if attrs.macos.title_hidden {
            window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        }
        if attrs.macos.titlebar_buttons_hidden {
            for btn in [
                #[allow(deprecated)]
                NSWindowFullScreenButton,
                NSWindowButton::MiniaturizeButton,
                NSWindowButton::CloseButton,
                NSWindowButton::ZoomButton,
            ] {
                if let Some(button) = window.standardWindowButton(btn) {
                    button.setHidden(true);
                }
            }
        }
        if attrs.macos.movable_by_window_background {
            window.setMovableByWindowBackground(true);
        }
        if !attrs.enabled_buttons.contains(WindowButtons::MAXIMIZE)
            && let Some(button) = window.standardWindowButton(NSWindowButton::ZoomButton)
        {
            button.setEnabled(false);
        }
        if !attrs.macos.has_shadow {
            window.setHasShadow(false);
        }
        if attrs.position.is_none() {
            window.center();
        }

        let view = RuneView::new(
            app_delegate,
            &window,
            attrs.macos.accepts_first_mouse,
            attrs.macos.option_as_alt,
        );
        #[allow(deprecated)]
        view.setWantsBestResolutionOpenGLSurface(!attrs.macos.disallow_hidpi);
        // SAFETY: `NSAppKitVersionNumber` is an immutable AppKit framework global.
        if unsafe { NSAppKitVersionNumber }.floor() > NSAppKitVersionNumber10_12 {
            view.setWantsLayer(true);
        }

        window.setContentView(Some(&view));
        window.setInitialFirstResponder(Some(&view));

        if attrs.transparent {
            window.setOpaque(false);
            window.setBackgroundColor(Some(&NSColor::clearColor()));
        }

        Some((window, view))
    })
}

/// Live macOS window handle implementing [`PlatformWindow`].
pub(crate) struct MacOsWindow {
    id: WindowId,
    window: MainThreadBound<Retained<RuneWindow>>,
    delegate: MainThreadBound<Retained<RuneWindowDelegate>>,
}

impl Drop for MacOsWindow {
    fn drop(&mut self) {
        self.window.get_on_main(|window| autoreleasepool(|_| window.close()));
    }
}

impl MacOsWindow {
    pub(crate) fn new(
        app_delegate: &RuneApplicationDelegate,
        attrs: WindowAttributes,
        mtm: MainThreadMarker,
    ) -> Result<Self, OsError> {
        let delegate = autoreleasepool(|_| RuneWindowDelegate::new(app_delegate, attrs, mtm))?;
        let id = delegate.id();
        let window = delegate.window().retain();
        Ok(Self {
            id,
            window: MainThreadBound::new(window, mtm),
            delegate: MainThreadBound::new(delegate, mtm),
        })
    }

    #[inline]
    fn on_main<R: Send>(&self, f: impl FnOnce(&RuneWindowDelegate) -> R + Send) -> R {
        self.delegate.get_on_main(|d| f(d))
    }

    pub(crate) fn ns_view(&self, mtm: MainThreadMarker) -> Retained<objc2_app_kit::NSView> {
        self.delegate.get(mtm).view().into_super()
    }

    pub(crate) fn ns_window(&self, mtm: MainThreadMarker) -> Option<Retained<NSWindow>> {
        self.delegate.get(mtm).view().window_opt()
    }

    pub(crate) fn source_ns_window(&self, mtm: MainThreadMarker) -> Retained<NSWindow> {
        self.delegate.get(mtm).window().retain().into_super()
    }

    pub(crate) fn mouse_down_can_move_window(&self) -> bool {
        self.on_main(|d| d.view().mouse_down_can_move_window())
    }

    pub(crate) fn set_mouse_down_can_move_window(&self, can_move: bool) {
        self.on_main(move |d| d.view().set_mouse_down_can_move_window(can_move));
    }

    pub(crate) fn set_content_aspect_ratio(&self, ratio: Option<(f64, f64)>) {
        self.on_main(move |d| d.set_content_aspect_ratio(ratio));
    }

    pub(crate) fn adopt_into_panel(
        &self,
        panel: &NSWindow,
        ordinary: bool,
        hit_test: Option<Rc<dyn Fn(f32, f32) -> bool>>,
    ) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        self.delegate.get(mtm).adopt_into_panel(panel, ordinary, hit_test)
    }

    pub(crate) fn detach_from_panel(&self) {
        if let Some(mtm) = MainThreadMarker::new() {
            self.delegate.get(mtm).detach_from_panel();
        }
    }

    pub(crate) fn set_drag_destination(
        &self,
        dragged_types: &[&str],
        handler: Option<Rc<dyn MacosDragDestination>>,
    ) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        self.delegate.get(mtm).view().set_drag_destination(dragged_types, handler)
    }

    pub(crate) fn set_a11y_view_handler(
        &self,
        handler: Option<Rc<dyn MacosA11yViewHandler>>,
    ) -> Option<u64> {
        let mtm = MainThreadMarker::new()?;
        self.delegate.get(mtm).view().set_a11y_handler(handler)
    }

    pub(crate) fn set_ime_document(&self, doc: Option<MacosImeDocument>) {
        self.on_main(move |d| d.view().set_ime_document(doc));
    }

    pub(crate) fn take_ime_clauses(&self, preedit: &str) -> Vec<(Range<usize>, bool)> {
        let preedit = preedit.to_owned();
        self.on_main(move |d| d.view().take_ime_clauses(&preedit))
    }

    pub(crate) fn take_ime_replacement(&self) -> Option<Range<usize>> {
        self.on_main(|d| d.view().take_ime_replacement())
    }

    pub(crate) fn take_direct_commit(&self) -> Option<String> {
        self.on_main(|d| d.view().take_direct_commit())
    }

    pub(crate) fn take_key_commands(&self) -> Vec<String> {
        self.on_main(|d| d.view().take_key_commands())
    }

    pub(crate) fn take_quick_look(&self) -> Option<(f64, f64)> {
        self.on_main(|d| d.view().take_quick_look())
    }

    pub(crate) fn discard_marked_text(&self) -> bool {
        self.on_main(|d| d.view().discard_marked_text())
    }

    pub(crate) fn set_fn_key_tracking(&self, enabled: bool) {
        self.on_main(move |d| d.view().set_fn_key_tracking(enabled));
    }

    pub(crate) fn take_fn_key_transitions(&self) -> Vec<bool> {
        self.on_main(|d| d.view().take_fn_key_transitions())
    }

    pub(crate) fn set_media_key_tracking(
        &self,
        filter_and_wake: Option<Arc<dyn Fn(i16, isize, usize) -> bool + Send + Sync>>,
    ) {
        self.on_main(move |d| d.view().set_media_key_tracking(filter_and_wake));
    }
}

impl WindowBackend for MacOsWindow {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let Some(mtm) = MainThreadMarker::new() else {
            return Err(HandleError::Unavailable);
        };
        let view = self.delegate.get(mtm).view();
        let ptr = NonNull::new(Retained::as_ptr(&view).cast_mut().cast())
            .ok_or(HandleError::Unavailable)?;
        let raw = RawWindowHandle::AppKit(AppKitWindowHandle::new(ptr));
        // SAFETY: `self` owns `delegate` which retains `RuneView` for the lifetime of `&self`.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }

    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        let raw = RawDisplayHandle::AppKit(AppKitDisplayHandle::new());
        // SAFETY: `AppKitDisplayHandle` holds no borrowed pointer and is valid process-wide.
        Ok(unsafe { DisplayHandle::borrow_raw(raw) })
    }
    fn id(&self) -> WindowId {
        self.id
    }

    fn scale_factor(&self) -> f64 {
        self.on_main(RuneWindowDelegate::scale_factor)
    }

    fn request_redraw(&self) {
        self.on_main(RuneWindowDelegate::request_redraw);
    }

    fn inner_position(&self) -> Result<PhysicalPosition<i32>, NotSupportedError> {
        self.on_main(RuneWindowDelegate::inner_position)
    }

    fn outer_position(&self) -> Result<PhysicalPosition<i32>, NotSupportedError> {
        self.on_main(RuneWindowDelegate::outer_position)
    }

    fn set_outer_position(&self, position: Position) {
        self.on_main(move |d| d.set_outer_position(position));
    }

    fn inner_size(&self) -> PhysicalSize<u32> {
        self.on_main(RuneWindowDelegate::inner_size)
    }

    fn request_inner_size(&self, size: Size) -> Option<PhysicalSize<u32>> {
        self.on_main(move |d| d.request_inner_size(size))
    }

    fn outer_size(&self) -> PhysicalSize<u32> {
        self.on_main(RuneWindowDelegate::outer_size)
    }

    fn set_min_inner_size(&self, min_size: Option<Size>) {
        self.on_main(move |d| d.set_min_inner_size(min_size));
    }

    fn set_max_inner_size(&self, max_size: Option<Size>) {
        self.on_main(move |d| d.set_max_inner_size(max_size));
    }

    fn resize_increments(&self) -> Option<PhysicalSize<u32>> {
        self.on_main(RuneWindowDelegate::resize_increments)
    }

    fn set_resize_increments(&self, increments: Option<Size>) {
        self.on_main(move |d| d.set_resize_increments(increments));
    }

    fn set_title(&self, title: &str) {
        let title = title.to_owned();
        self.on_main(move |d| d.set_title(&title));
    }

    fn title(&self) -> String {
        self.on_main(RuneWindowDelegate::title)
    }

    fn set_transparent(&self, transparent: bool) {
        self.on_main(move |d| d.set_transparent(transparent));
    }

    fn set_blur(&self, blur: bool) {
        self.on_main(move |d| d.set_blur(blur));
    }

    fn set_visible(&self, visible: bool) {
        self.on_main(move |d| d.set_visible(visible));
    }

    fn is_visible(&self) -> Option<bool> {
        self.on_main(RuneWindowDelegate::is_visible)
    }

    fn set_resizable(&self, resizable: bool) {
        self.on_main(move |d| d.set_resizable(resizable));
    }

    fn is_resizable(&self) -> bool {
        self.on_main(RuneWindowDelegate::is_resizable)
    }

    fn set_enabled_buttons(&self, buttons: WindowButtons) {
        self.on_main(move |d| d.set_enabled_buttons(buttons));
    }

    fn enabled_buttons(&self) -> WindowButtons {
        self.on_main(RuneWindowDelegate::enabled_buttons)
    }

    fn set_minimized(&self, minimized: bool) {
        self.on_main(move |d| d.set_minimized(minimized));
    }

    fn is_minimized(&self) -> Option<bool> {
        self.on_main(RuneWindowDelegate::is_minimized)
    }

    fn set_maximized(&self, maximized: bool) {
        self.on_main(move |d| d.set_maximized(maximized));
    }

    fn is_maximized(&self) -> bool {
        self.on_main(RuneWindowDelegate::is_maximized)
    }

    fn set_fullscreen(&self, fullscreen: Option<Fullscreen>) {
        self.on_main(move |d| d.set_fullscreen(fullscreen));
    }

    fn fullscreen(&self) -> Option<Fullscreen> {
        self.on_main(RuneWindowDelegate::fullscreen)
    }

    fn set_decorations(&self, decorations: bool) {
        self.on_main(move |d| d.set_decorations(decorations));
    }

    fn is_decorated(&self) -> bool {
        self.on_main(RuneWindowDelegate::is_decorated)
    }

    fn set_window_level(&self, level: WindowLevel) {
        self.on_main(move |d| d.set_window_level(level));
    }

    fn set_ime_cursor_area(&self, position: Position, size: Size) {
        self.on_main(move |d| d.set_ime_cursor_area(position, size));
    }

    fn set_ime_allowed(&self, allowed: bool) {
        self.on_main(move |d| d.set_ime_allowed(allowed));
    }

    fn set_ime_purpose(&self, _purpose: ImePurpose) {}

    fn focus_window(&self) {
        self.on_main(RuneWindowDelegate::focus_window);
    }

    fn has_focus(&self) -> bool {
        self.on_main(RuneWindowDelegate::has_focus)
    }

    fn request_user_attention(&self, request_type: Option<UserAttentionType>) {
        self.on_main(move |d| d.request_user_attention(request_type));
    }

    fn set_theme(&self, theme: Option<Theme>) {
        self.on_main(move |d| d.set_theme(theme));
    }

    fn theme(&self) -> Option<Theme> {
        self.on_main(RuneWindowDelegate::theme)
    }

    fn set_content_protected(&self, protected: bool) {
        self.on_main(move |d| d.set_content_protected(protected));
    }

    fn set_cursor(&self, cursor: Cursor) {
        self.on_main(move |d| d.set_cursor(cursor));
    }

    fn set_cursor_position(&self, position: Position) -> Result<(), ExternalError> {
        self.on_main(move |d| d.set_cursor_position(position))
    }

    fn set_cursor_grab(&self, mode: CursorGrabMode) -> Result<(), ExternalError> {
        self.on_main(move |d| d.set_cursor_grab(mode))
    }

    fn set_cursor_visible(&self, visible: bool) {
        self.on_main(move |d| d.set_cursor_visible(visible));
    }

    fn drag_window(&self) -> Result<(), ExternalError> {
        self.on_main(RuneWindowDelegate::drag_window)
    }

    fn drag_resize_window(&self, _direction: ResizeDirection) -> Result<(), ExternalError> {
        Err(ExternalError::NotSupported(NotSupportedError::new()))
    }

    fn set_cursor_hittest(&self, hittest: bool) -> Result<(), ExternalError> {
        self.on_main(move |d| d.set_cursor_hittest(hittest))
    }

    fn current_monitor(&self) -> Option<MonitorHandle> {
        self.on_main(RuneWindowDelegate::current_monitor)
    }

    fn available_monitors(&self) -> Vec<MonitorHandle> {
        self.on_main(RuneWindowDelegate::available_monitors)
    }

    fn primary_monitor(&self) -> Option<MonitorHandle> {
        self.on_main(RuneWindowDelegate::primary_monitor)
    }
}

impl MacOsWindow {
    pub(crate) fn simple_fullscreen(&self) -> bool {
        self.on_main(RuneWindowDelegate::simple_fullscreen)
    }

    pub(crate) fn set_simple_fullscreen(&self, fullscreen: bool) -> bool {
        self.on_main(move |d| d.set_simple_fullscreen(fullscreen))
    }

    pub(crate) fn has_shadow(&self) -> bool {
        self.on_main(RuneWindowDelegate::has_shadow)
    }

    pub(crate) fn set_has_shadow(&self, has_shadow: bool) {
        self.on_main(move |d| d.set_has_shadow(has_shadow));
    }

    pub(crate) fn set_tabbing_identifier(&self, identifier: &str) {
        let id = identifier.to_owned();
        self.on_main(move |d| d.set_tabbing_identifier(&id));
    }

    pub(crate) fn tabbing_identifier(&self) -> String {
        self.on_main(RuneWindowDelegate::tabbing_identifier)
    }

    pub(crate) fn select_next_tab(&self) {
        self.on_main(RuneWindowDelegate::select_next_tab);
    }

    pub(crate) fn select_previous_tab(&self) {
        self.on_main(RuneWindowDelegate::select_previous_tab);
    }

    pub(crate) fn select_tab_at_index(&self, index: usize) {
        self.on_main(move |d| d.select_tab_at_index(index));
    }

    pub(crate) fn num_tabs(&self) -> usize {
        self.on_main(RuneWindowDelegate::num_tabs)
    }

    pub(crate) fn is_document_edited(&self) -> bool {
        self.on_main(RuneWindowDelegate::is_document_edited)
    }

    pub(crate) fn set_document_edited(&self, edited: bool) {
        self.on_main(move |d| d.set_document_edited(edited));
    }

    pub(crate) fn set_option_as_alt(&self, option_as_alt: OptionAsAlt) {
        self.on_main(move |d| d.set_option_as_alt(option_as_alt));
    }

    pub(crate) fn option_as_alt(&self) -> OptionAsAlt {
        self.on_main(RuneWindowDelegate::option_as_alt)
    }

    pub(crate) fn set_borderless_game(&self, borderless_game: bool) {
        self.on_main(move |d| d.set_borderless_game(borderless_game));
    }

    pub(crate) fn is_borderless_game(&self) -> bool {
        self.on_main(RuneWindowDelegate::is_borderless_game)
    }

    pub(crate) fn cancel_pending_hide(&self) {
        self.on_main(RuneWindowDelegate::cancel_pending_hide);
    }
}
impl RuneWindowDelegate {
    pub(crate) fn set_title(&self, title: &str) {
        let ns_title = NSString::from_str(title);
        let ordinary_panel = {
            let adopted = self.state().adopted_panel.borrow();
            adopted.as_ref().filter(|a| a.ordinary).map(|a| a.panel.clone())
        };
        if let Some(panel) = ordinary_panel {
            panel.setTitle(&ns_title);
        }
        self.window().setTitle(&ns_title);
    }

    pub(crate) fn title(&self) -> String {
        self.window().title().to_string()
    }

    pub(crate) fn set_transparent(&self, transparent: bool) {
        self.window().setOpaque(!transparent);
        let color = if transparent {
            NSColor::clearColor()
        } else {
            NSColor::windowBackgroundColor()
        };
        self.window().setBackgroundColor(Some(&color));
    }

    pub(crate) fn set_blur(&self, blur: bool) {
        let radius = if blur { 80 } else { 0 };
        let win_num = self.window().windowNumber();
        // SAFETY: Private CGS blur API on the main thread with valid `windowNumber`.
        unsafe {
            ffi::CGSSetWindowBackgroundBlurRadius(ffi::CGSMainConnectionID(), win_num, radius);
        }
    }

    pub(crate) fn is_visible(&self) -> Option<bool> {
        Some(self.effective_window().isVisible())
    }

    pub(crate) fn set_content_aspect_ratio(&self, ratio: Option<(f64, f64)>) {
        let size = ratio.map(|(w, h)| NSSize::new(w, h));
        self.state().content_aspect_ratio.set(size);
        let target = self.geometry_window();
        match size {
            Some(sz) => target.setContentAspectRatio(sz),
            None => target.setContentResizeIncrements(NSSize::new(1.0, 1.0)),
        }
    }

    pub(crate) fn adopt_into_panel(
        &self,
        panel: &NSWindow,
        ordinary: bool,
        hit_test: Option<Rc<dyn Fn(f32, f32) -> bool>>,
    ) -> bool {
        *self.state().adopted_panel.borrow_mut() =
            Some(AdoptedPanel { panel: panel.retain(), ordinary });
        self.view().set_hit_test_filter(hit_test);
        true
    }

    pub(crate) fn detach_from_panel(&self) {
        self.state().adopted_panel.borrow_mut().take();
        self.view().set_hit_test_filter(None);
    }
}
