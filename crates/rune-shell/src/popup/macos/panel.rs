//! Non-activating floating `NSPanel` and layer-backed `NSView` wrapper for macOS out-of-window
//! popups.

use rune_objc::app_kit::{
    NSAutoresizingMaskOptions, NSBackingStoreType, NSColor, NSEvent, NSPanel, NSScreen, NSView,
    NSWindow, NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowOrderingMode,
    NSWindowStyleMask,
};
use rune_objc::{AnyObject, NO, NSPoint, NSRect, NSSize, Retained, autoreleasepool, msg_send};

use super::geometry::{AppKitRect, MacScreenMetrics};
use crate::platform::macos::geometry::{primary_screen_height, rune_screens};
use crate::platform::macos::surface::apply_window_color_space;

const AUTORESIZE_WIDTH_HEIGHT: NSAutoresizingMaskOptions = NSAutoresizingMaskOptions(
    NSAutoresizingMaskOptions::ViewWidthSizable.0 | NSAutoresizingMaskOptions::ViewHeightSizable.0,
);

#[allow(unsafe_code)]
#[doc(hidden)] pub mod classes {
    use std::ffi::CStr;
    use std::sync::OnceLock;

    use rune_objc::{AnyObject, BOOL, Class, Imp, NO, NSRect, Sel, YES, class, register_once, sel};

    use super::{NSEvent, NSScreen};

    #[cfg(target_arch = "aarch64")]
    const BOOL_RET: &CStr = c"B@:";
    #[cfg(not(target_arch = "aarch64"))]
    const BOOL_RET: &CStr = c"c@:";

    #[cfg(target_arch = "aarch64")]
    const BOOL_RET_OBJ: &CStr = c"B@:@";
    #[cfg(not(target_arch = "aarch64"))]
    const BOOL_RET_OBJ: &CStr = c"c@:@";

    const CONSTRAIN_FRAME_ENC: &CStr =
        c"{CGRect={CGPoint=dd}{CGSize=dd}}@:{CGRect={CGPoint=dd}{CGSize=dd}}@";

    unsafe extern "C-unwind" fn return_no(_this: *mut AnyObject, _cmd: Sel) -> BOOL {
        NO
    }

    unsafe extern "C-unwind" fn accepts_first_mouse(
        _this: *mut AnyObject,
        _cmd: Sel,
        _event: *const NSEvent,
    ) -> BOOL {
        YES
    }

    unsafe extern "C-unwind" fn constrain_frame_rect(
        _this: *mut AnyObject,
        _cmd: Sel,
        frame: NSRect,
        _screen: *mut NSScreen,
    ) -> NSRect {
        // `geometry::resolve_macos_popup_frame` already solves flip/slide/resize inside
        // `NSScreen.visibleFrame`; preserve exact placement so AppKit never drifts the
        // panel away from `PopupHost`'s configured rect.
        frame
    }

    #[doc(hidden)] pub fn popup_panel_class() -> &'static Class {
        static CLASS: OnceLock<&'static Class> = OnceLock::new();
        register_once(&CLASS, class!(NSPanel), c"RunePopupPanel", |builder| {
            // SAFETY: `return_no` matches `-(BOOL)sel` (`BOOL_RET`).
            let no_imp: Imp = unsafe {
                std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL, Imp>(
                    return_no,
                )
            };
            // SAFETY: `constrain_frame_rect` matches `-(NSRect)constrainFrameRect:(NSRect)toScreen:(NSScreen *)`.
            let constrain_imp: Imp = unsafe {
                std::mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, NSRect, *mut NSScreen) -> NSRect,
                    Imp,
                >(constrain_frame_rect)
            };
            // SAFETY: Selectors, IMPs, and Objective-C type encodings match AppKit's `NSPanel` API.
            unsafe {
                builder.add_method(sel!(canBecomeKeyWindow), no_imp, BOOL_RET);
                builder.add_method(sel!(canBecomeMainWindow), no_imp, BOOL_RET);
                builder.add_method(
                    sel!(constrainFrameRect:toScreen:),
                    constrain_imp,
                    CONSTRAIN_FRAME_ENC,
                );
            }
        })
    }

    #[doc(hidden)] pub fn popup_view_class() -> &'static Class {
        static CLASS: OnceLock<&'static Class> = OnceLock::new();
        register_once(&CLASS, class!(NSView), c"RunePopupView", |builder| {
            // SAFETY: `accepts_first_mouse` matches `-(BOOL)acceptsFirstMouse:(NSEvent *)`.
            let first_mouse_imp: Imp = unsafe {
                std::mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *const NSEvent) -> BOOL,
                    Imp,
                >(accepts_first_mouse)
            };
            // SAFETY: `return_no` matches `-(BOOL)mouseDownCanMoveWindow`.
            let no_imp: Imp = unsafe {
                std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL, Imp>(
                    return_no,
                )
            };
            // SAFETY: Selectors, IMPs, and Objective-C type encodings match AppKit's `NSView` API.
            unsafe {
                builder.add_method(sel!(acceptsFirstMouse:), first_mouse_imp, BOOL_RET_OBJ);
                builder.add_method(sel!(mouseDownCanMoveWindow), no_imp, BOOL_RET);
            }
        })
    }
}

#[doc(hidden)] pub fn appkit_rect_to_ns(rect: AppKitRect) -> NSRect {
    NSRect::new(
        NSPoint::new(rect.x, rect.y),
        NSSize::new(rect.width, rect.height),
    )
}

#[doc(hidden)] pub fn ns_rect_to_appkit(rect: NSRect) -> AppKitRect {
    AppKitRect::new(
        rect.origin.x,
        rect.origin.y,
        rect.size.width,
        rect.size.height,
    )
}

/// Snapshots all connected `NSScreen` frames, `visibleFrame`s, and `backingScaleFactor`s into
/// pure [`MacScreenMetrics`] structs.
#[doc(hidden)] pub fn query_screen_metrics() -> Vec<MacScreenMetrics> {
    autoreleasepool(|| {
        let screens = rune_screens();
        let Some(primary_height) = screens.first().map(|s| s.frame().size.height) else {
            return Vec::new();
        };
        screens
            .iter()
            .map(|s| MacScreenMetrics {
                primary_height,
                frame: ns_rect_to_appkit(s.frame()),
                visible_frame: ns_rect_to_appkit(s.visible_frame()),
                backing_scale: s.backing_scale_factor() as f32,
            })
            .collect()
    })
}

/// Computes `window`'s content-rect top-left origin in Rune top-down global desktop points.
#[doc(hidden)] pub fn window_content_origin_top_left(window: &NSWindow) -> Option<(f32, f32)> {
    let primary_height = primary_screen_height()?;
    let content = window.content_rect_for_frame_rect(window.frame());
    Some((
        content.origin.x as f32,
        (primary_height - content.origin.y - content.size.height) as f32,
    ))
}

/// Owned native macOS non-activating `NSPanel` and its layer-backed content `NSView`.
#[doc(hidden)] pub struct NativePopupPanel {
    panel: Retained<NSPanel>,
    view: Retained<NSView>,
    frame: AppKitRect,
    passive: bool,
    native_shadow: bool,
}

impl NativePopupPanel {
    /// Creates a hidden borderless non-activating `NSPanel` configured for crisp Retina GPU
    /// rendering with zero focus or app-activation steal.
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn new(frame: AppKitRect, passive: bool, native_shadow: bool) -> Option<Self> {
        let ns_frame = appkit_rect_to_ns(frame);
        let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
        // SAFETY: Caller verified AppKit main thread; `RunePopupPanel` inherits from `NSPanel`,
        // and `alloc` + `initWithContentRect:styleMask:backing:defer:` returns `+1` (or null).
        let panel_raw: *mut NSPanel = unsafe {
            let alloc: *mut AnyObject = msg_send![classes::popup_panel_class(), alloc];
            msg_send![
                alloc,
                initWithContentRect: ns_frame,
                styleMask: style,
                backing: NSBackingStoreType::Buffered,
                defer: NO
            ]
        };
        // SAFETY: `panel_raw` is `+1` retained per the `init` method family.
        let panel = unsafe { Retained::from_retained(panel_raw) }?;

        let bounds = NSRect::new(NSPoint::new(0.0, 0.0), ns_frame.size);
        // SAFETY: Caller verified main thread; `RunePopupView` inherits from `NSView`, and
        // `alloc` + `initWithFrame:` returns `+1` (or null).
        let view_raw: *mut NSView = unsafe {
            let alloc: *mut AnyObject = msg_send![classes::popup_view_class(), alloc];
            msg_send![alloc, initWithFrame: bounds]
        };
        // SAFETY: `view_raw` is `+1` retained per the `init` method family.
        let view = unsafe { Retained::from_retained(view_raw) }?;
        view.set_wants_layer(true);
        view.set_autoresizing_mask(AUTORESIZE_WIDTH_HEIGHT);

        // SAFETY: `panel` is a live retained `NSPanel` configured on the AppKit main thread.
        unsafe {
            panel.set_released_when_closed(false);
        }
        panel.set_floating_panel(true);
        panel.set_becomes_key_only_if_needed(true);
        panel.set_hides_on_deactivate(true);
        panel.set_has_shadow(native_shadow);
        panel.set_opaque(false);
        panel.set_background_color(Some(&NSColor::clear_color()));
        panel.set_ignores_mouse_events(passive);
        panel.set_accepts_mouse_moved_events(true);
        panel.set_animation_behavior(NSWindowAnimationBehavior::None);
        // SAFETY: `panel` is a live `NSPanel` on the main thread; both setters take `BOOL`.
        unsafe {
            let _: () = msg_send![&*panel, setMovable: NO];
            let _: () = msg_send![&*panel, setRestorable: NO];
        }
        panel.set_movable_by_window_background(false);
        panel.set_collection_behavior(
            NSWindowCollectionBehavior::MoveToActiveSpace
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Transient
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        apply_window_color_space(&panel, crate::MacColorSpace::Srgb, false);

        if panel.window_number() <= 0 {
            return None;
        }
        panel.set_content_view(Some(&view));

        Some(Self {
            panel,
            view,
            frame,
            passive,
            native_shadow,
        })
    }

    #[doc(hidden)] pub fn view(&self) -> &NSView {
        &self.view
    }

    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn retained_ns_window(&self) -> Retained<NSWindow> {
        // SAFETY: `NSPanel` is an Objective-C subclass of `NSWindow`; `cast` preserves `+1` count.
        unsafe { self.panel.clone().cast::<NSWindow>() }
    }

    #[doc(hidden)] pub fn window_number(&self) -> isize {
        self.panel.window_number()
    }

    #[doc(hidden)] pub const fn is_passive(&self) -> bool {
        self.passive
    }

    /// Attaches this panel as a child window ordered strictly above `parent` and orders it on
    /// screen without activating the application or stealing key focus.
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn attach_and_show(&self, parent: &NSWindow) {
        // SAFETY: `parent` and `self.panel` are live retained `NSWindow`/`NSPanel` instances on
        // the AppKit main thread, and `PanelLifecycle` guarantees `removeChildWindow:` runs
        // before either window closes or tears down.
        unsafe {
            let _: () = msg_send![
                parent,
                addChildWindow: self.panel.as_ptr(),
                ordered: NSWindowOrderingMode::Above
            ];
        }
        self.panel.order_front(None);
        if self.native_shadow {
            self.panel.invalidate_shadow();
        }
    }

    /// Moves and/or resizes the panel atomically in AppKit screen coordinates and refreshes the
    /// WindowServer drop shadow to match the new bounds when `native_shadow` is enabled.
    #[doc(hidden)] pub fn set_frame(&mut self, frame: AppKitRect) {
        if self.frame == frame {
            return;
        }
        self.frame = frame;
        let ns_rect = appkit_rect_to_ns(frame);
        self.panel.set_frame(ns_rect, false);
        self.view
            .set_frame(NSRect::new(NSPoint::new(0.0, 0.0), ns_rect.size));
        if self.native_shadow {
            self.panel.invalidate_shadow();
        }
    }

    /// Detaches this panel from `parent` via `removeChildWindow:`.
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn detach_from_parent(&self, parent: &NSWindow) {
        // SAFETY: Both `parent` and `self.panel` are live on the main thread.
        unsafe {
            let _: () = msg_send![parent, removeChildWindow: self.panel.as_ptr()];
        }
    }

    /// Orders the panel out, closes it, and clears its content view. Must ONLY be called after
    /// the backing `wgpu::Surface` has already been dropped.
    #[doc(hidden)] pub fn order_out_and_close(&self) {
        self.panel.order_out(None);
        self.panel.close();
        self.panel.set_content_view(None);
    }
}
