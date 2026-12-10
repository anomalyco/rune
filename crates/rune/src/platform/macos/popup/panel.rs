//! Typed `objc2-app-kit` non-activating floating `NSPanel` and layer-backed `NSView` wrapper for
//! macOS out-of-window popups.

use objc2::rc::Retained;
use objc2::{MainThreadMarker, define_class, msg_send};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSBackingStoreType, NSColor, NSEvent, NSPanel, NSResponder,
    NSScreen, NSView, NSWindow, NSWindowAnimationBehavior, NSWindowCollectionBehavior,
    NSWindowOrderingMode, NSWindowStyleMask,
};
use objc2_foundation::{NSObject, NSPoint, NSRect, NSSize};

use super::geometry::{AppKitRect, MacScreenMetrics};
use crate::platform::macos::surface::apply_window_color_space;

const AUTORESIZE_WIDTH_HEIGHT: NSAutoresizingMaskOptions =
    NSAutoresizingMaskOptions::ViewWidthSizable.union(NSAutoresizingMaskOptions::ViewHeightSizable);

#[allow(unsafe_code)]
mod classes {
    use super::*;

    define_class!(
        #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
        #[name = "RunePopupPanel"]
        #[ivars = ()]
        pub(super) struct RunePopupPanel;

        impl RunePopupPanel {
            #[unsafe(method(canBecomeKeyWindow))]
            fn can_become_key(&self) -> bool {
                false
            }

            #[unsafe(method(canBecomeMainWindow))]
            fn can_become_main(&self) -> bool {
                false
            }

            #[unsafe(method(constrainFrameRect:toScreen:))]
            fn constrain_frame_rect(&self, frame: NSRect, _screen: *mut NSScreen) -> NSRect {
                // `geometry::resolve_macos_popup_frame` already solves flip/slide/resize inside
                // `NSScreen.visibleFrame`; preserve exact placement so AppKit never drifts the
                // panel away from `PopupHost`'s configured rect.
                frame
            }
        }
    );

    define_class!(
        #[unsafe(super(NSView, NSResponder, NSObject))]
        #[name = "RunePopupView"]
        #[ivars = ()]
        pub(super) struct RunePopupView;

        impl RunePopupView {
            #[unsafe(method(acceptsFirstMouse:))]
            fn accepts_first_mouse(&self, _event: *const NSEvent) -> bool {
                true
            }

            #[unsafe(method(mouseDownCanMoveWindow))]
            fn mouse_down_can_move_window(&self) -> bool {
                false
            }
        }
    );
}

use classes::{RunePopupPanel, RunePopupView};

pub(super) fn appkit_rect_to_ns(rect: AppKitRect) -> NSRect {
    NSRect::new(
        NSPoint::new(rect.x, rect.y),
        NSSize::new(rect.width, rect.height),
    )
}

pub(super) fn ns_rect_to_appkit(rect: NSRect) -> AppKitRect {
    AppKitRect::new(
        rect.origin.x,
        rect.origin.y,
        rect.size.width,
        rect.size.height,
    )
}

/// Snapshots all connected `NSScreen` frames, `visibleFrame`s, and `backingScaleFactor`s into
/// pure [`MacScreenMetrics`] structs.
pub(super) fn query_screen_metrics(mtm: MainThreadMarker) -> Vec<MacScreenMetrics> {
    let screens = NSScreen::screens(mtm);
    let Some(primary_height) = screens.iter().next().map(|s| s.frame().size.height) else {
        return Vec::new();
    };
    screens
        .iter()
        .map(|s| MacScreenMetrics {
            primary_height,
            frame: ns_rect_to_appkit(s.frame()),
            visible_frame: ns_rect_to_appkit(s.visibleFrame()),
            backing_scale: s.backingScaleFactor() as f32,
        })
        .collect()
}

/// Computes `window`'s content-rect top-left origin in Rune top-down global desktop points.
pub(super) fn window_content_origin_top_left(
    mtm: MainThreadMarker,
    window: &NSWindow,
) -> Option<(f32, f32)> {
    let primary_height = NSScreen::screens(mtm).iter().next()?.frame().size.height;
    let content = window.contentRectForFrameRect(window.frame());
    Some((
        content.origin.x as f32,
        (primary_height - content.origin.y - content.size.height) as f32,
    ))
}

/// Owned native macOS non-activating `NSPanel` and its layer-backed content `NSView`.
pub(super) struct NativePopupPanel {
    panel: Retained<NSPanel>,
    view: Retained<NSView>,
    frame: AppKitRect,
    passive: bool,
}

impl NativePopupPanel {
    /// Creates a hidden borderless non-activating `NSPanel` configured for crisp Retina GPU
    /// rendering with zero focus or app-activation steal.
    #[allow(unsafe_code)]
    pub(super) fn new(mtm: MainThreadMarker, frame: AppKitRect, passive: bool) -> Option<Self> {
        let ns_frame = appkit_rect_to_ns(frame);
        let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
        // SAFETY: `mtm` proves AppKit main-thread execution; `RunePopupPanel` inherits from
        // `NSPanel`, so `initWithContentRect:styleMask:backing:defer:` and `into_super` are valid.
        let panel: Retained<NSPanel> = unsafe {
            let panel: Retained<RunePopupPanel> = msg_send![
                super(mtm.alloc().set_ivars(())),
                initWithContentRect: ns_frame,
                styleMask: style,
                backing: NSBackingStoreType::Buffered,
                defer: false
            ];
            panel.into_super()
        };

        let bounds = NSRect::new(NSPoint::new(0.0, 0.0), ns_frame.size);
        // SAFETY: `mtm` proves main-thread execution; `RunePopupView` inherits from `NSView`.
        let view: Retained<NSView> = unsafe {
            let view: Retained<RunePopupView> = msg_send![
                super(mtm.alloc().set_ivars(())),
                initWithFrame: bounds
            ];
            view.into_super()
        };
        view.setWantsLayer(true);
        view.setAutoresizingMask(AUTORESIZE_WIDTH_HEIGHT);

        // SAFETY: `panel` is a live retained `NSPanel` configured on the AppKit main thread.
        unsafe {
            panel.setReleasedWhenClosed(false);
        }
        panel.setFloatingPanel(true);
        panel.setBecomesKeyOnlyIfNeeded(true);
        panel.setHidesOnDeactivate(true);
        panel.setHasShadow(true);
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        panel.setIgnoresMouseEvents(passive);
        panel.setAcceptsMouseMovedEvents(true);
        panel.setAnimationBehavior(NSWindowAnimationBehavior::None);
        panel.setMovable(false);
        panel.setMovableByWindowBackground(false);
        panel.setRestorable(false);
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::MoveToActiveSpace
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Transient
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        apply_window_color_space(&panel, crate::MacColorSpace::Srgb, false);

        if panel.windowNumber() <= 0 {
            return None;
        }
        panel.setContentView(Some(&view));

        Some(Self {
            panel,
            view,
            frame,
            passive,
        })
    }

    pub(super) fn view(&self) -> &NSView {
        &self.view
    }

    pub(super) fn retained_ns_window(&self) -> Retained<NSWindow> {
        self.panel.clone().into_super()
    }

    pub(super) fn window_number(&self) -> isize {
        self.panel.windowNumber()
    }

    pub(super) const fn is_passive(&self) -> bool {
        self.passive
    }

    /// Attaches this panel as a child window ordered strictly above `parent` and orders it on
    /// screen without activating the application or stealing key focus.
    #[allow(unsafe_code)]
    pub(super) fn attach_and_show(&self, parent: &NSWindow) {
        // SAFETY: `parent` and `self.panel` are live retained `NSWindow`/`NSPanel` instances on
        // the AppKit main thread, and `PanelLifecycle` guarantees `removeChildWindow:` runs
        // before either window closes or tears down.
        unsafe {
            parent.addChildWindow_ordered(&self.panel, NSWindowOrderingMode::Above);
        }
        self.panel.orderFront(None);
        self.panel.invalidateShadow();
    }

    /// Moves and/or resizes the panel atomically in AppKit screen coordinates and refreshes the
    /// WindowServer drop shadow to match the new bounds.
    pub(super) fn set_frame(&mut self, frame: AppKitRect) {
        if self.frame == frame {
            return;
        }
        self.frame = frame;
        let ns_rect = appkit_rect_to_ns(frame);
        self.panel.setFrame_display(ns_rect, false);
        self.view
            .setFrame(NSRect::new(NSPoint::new(0.0, 0.0), ns_rect.size));
        self.panel.invalidateShadow();
    }

    /// Detaches this panel from `parent` via `removeChildWindow:`.
    pub(super) fn detach_from_parent(&self, parent: &NSWindow) {
        parent.removeChildWindow(&self.panel);
    }

    /// Orders the panel out, closes it, and clears its content view. Must ONLY be called after
    /// the backing `wgpu::Surface` has already been dropped.
    pub(super) fn order_out_and_close(&self) {
        self.panel.orderOut(None);
        self.panel.close();
        self.panel.setContentView(None);
    }
}
