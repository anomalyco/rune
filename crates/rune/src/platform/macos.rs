//! AppKit activation policy, overlay windows, and visibility without activation.

use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
use objc2::{ClassType, DefinedClass, MainThreadMarker, define_class, msg_send};
use objc2::rc::Retained;
use objc2_app_kit::{NSEvent, NSPanel, NSWindow, NSResponder, NSScreen, NSView};
use objc2_foundation::{NSObject, NSPoint, NSRect, NSSize};
use crate::{KeyPolicy, OverlayInput, OverlayLevel, OverlayOptions, OverlaySupport};
use std::{cell::{Cell, RefCell}, rc::Rc};

#[doc(hidden)]
pub mod appearance;
pub(crate) mod aspect_ratio;
pub(crate) mod attention;
pub(crate) mod background;
pub(crate) mod cursor;
pub(crate) mod display_link_recovery;
pub(crate) mod document;
pub(crate) mod dot_cycle;
pub(crate) mod drop;
pub(crate) mod edr;
mod geometry;
pub(crate) mod haptics;
mod hold;
pub(crate) mod help;
pub(crate) mod launch;
pub(crate) mod launch_policy;
pub(crate) mod lookup;
mod pointer;
#[cfg(feature = "desktop-shell")]
pub(crate) mod popup;
pub(crate) mod presence;
mod presentation;
pub(crate) mod restorable_state;
pub(crate) mod services;
mod surface;
pub(crate) mod tabbing;
pub(crate) mod text_scale;
pub(crate) mod traffic_lights;
pub(crate) mod window_shape;

pub(crate) use geometry::{backing_scale, content_origin, content_rect_for_outer, current_outer_size, display_bounds, display_wide_color, display_work_area, outer_rect_for_content, outer_size, overlay_rect, overlay_screen_area, place_window, pointer_display, primary_screen_height, screen_bounds, set_outer_frame, set_window_frame, visible_area_for_rect, window_geometry};
pub(crate) use aspect_ratio::AspectRatio;
pub(crate) use pointer::{FollowTrack, MouseMonitors, PointerState};
pub(crate) use presentation::Prewarm;
#[cfg(test)]
pub(crate) use surface::layer_occluded;
pub(crate) use surface::{PresumeShown, apply_wide_color_layer, disable_layer_actions, flush_launch_transaction, has_metal_device, launching, pin_contents, pin_contents_top_left, present_with_transaction, set_contents_gravity, set_drawable_size, set_layer_contents_gravity, surface_occluded, sync_contents_scale, window_occluded, with_objc_layer};
use geometry::{overlay_rect_on, overlay_rect_on_sized, screen_id};
use presence::Presence;
use surface::{apply_window_color_space, occlusion_hidden};

static PANEL_REATTACHED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// How many times an adopted panel has had to take its view back after something outside Rune
/// detached it. Integration tests assert restyling never detaches the view.
#[doc(hidden)]
pub fn panel_reattach_count() -> usize {
    PANEL_REATTACHED.load(std::sync::atomic::Ordering::Relaxed)
}

#[allow(unsafe_code)]
mod overlay_panel {
    use super::*;

    pub(super) struct PanelFlags {
        pub(super) keys: bool,
        pub(super) presence: Rc<Cell<Presence>>,
        pub(super) constrain: bool,
        pub(super) view: RefCell<Option<objc2::rc::Weak<NSView>>>,
        pub(super) source: RefCell<Option<objc2::rc::Weak<NSWindow>>>,
        pub(super) reattached: Cell<bool>,
    }

    // Initialized nonactivating panel. No application activation call.
    define_class!(
        #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
        #[name = "RuneOverlayPanel"]
        #[ivars = PanelFlags]
        pub(super) struct OverlayPanel;

        impl OverlayPanel {
            #[unsafe(method(canBecomeKeyWindow))]
            fn can_become_key(&self) -> bool { self.ivars().keys }
            #[unsafe(method(canBecomeMainWindow))]
            fn can_become_main(&self) -> bool { false }
            #[unsafe(method(occlusionState))]
            fn occlusion_state(&self) -> usize {
                // wgpu skips nextDrawable for occluded windows. Permit only the explicit
                // alpha-zero prewarm acquisition and a fade in or out, which AppKit reports as
                // occluded while its alpha is near zero; other visibility readbacks stay native.
                if self.ivars().presence.get().draws_occluded() {
                    2
                } else {
                    // SAFETY: `OverlayPanel` inherits from `NSPanel` (`MainThreadOnly`), whose `occlusionState` returns `NSWindowOcclusionState` (`usize`).
                    unsafe { msg_send![super(self), occlusionState] }
                }
            }
            // AppKit keeps windows below the menu bar's level out from under it; an overlay goes
            // exactly where it's placed at any level.
            #[unsafe(method(constrainFrameRect:toScreen:))]
            fn constrain_frame_rect(&self, frame: NSRect, screen: *mut NSScreen) -> NSRect {
                // SAFETY: `OverlayPanel` inherits from `NSPanel` (`MainThreadOnly`); `frame` and `screen` match `constrainFrameRect:toScreen:`.
                if self.ivars().constrain { unsafe { msg_send![super(self), constrainFrameRect: frame, toScreen: screen] } }
                else { frame }
            }
            #[unsafe(method(sendEvent:))]
            fn send_event(&self, event: &NSEvent) {
                // Without its view the panel would swallow this click and every later one.
                if self.reattach_view() { eprintln!("rune: panel lost its view; reattached on input"); }
                // SAFETY: `OverlayPanel` inherits from `NSPanel` (`MainThreadOnly`); `event` is the live `NSEvent` passed by AppKit.
                unsafe { let _: () = msg_send![super(self), sendEvent: event]; }
            }
        }
    );

    impl OverlayPanel {
        pub(super) fn set_adopted_view(&self, source: &NSWindow, view: &NSView) {
            *self.ivars().source.borrow_mut() = Some(objc2::rc::Weak::new(source));
            *self.ivars().view.borrow_mut() = Some(objc2::rc::Weak::new(view));
        }

        pub(super) fn clear_adopted_view(&self) {
            self.ivars().source.borrow_mut().take();
            self.ivars().view.borrow_mut().take();
            self.ivars().reattached.set(false);
        }

        pub(super) fn reattach_view(&self) -> bool {
            let view = {
                let slot = self.ivars().view.borrow();
                slot.as_ref().and_then(objc2::rc::Weak::load)
            };
            let Some(view) = view else {
                return false;
            };
            let panel: &NSPanel = self.as_super();
            let panel_win: &NSWindow = panel;
            let content_ok = panel_win
                .contentView()
                .is_some_and(|c| std::ptr::eq(Retained::as_ptr(&c), Retained::as_ptr(&view)));
            let window_ok = view
                .window()
                .is_some_and(|w| std::ptr::eq(Retained::as_ptr(&w), std::ptr::from_ref(panel_win)));
            if content_ok && window_ok {
                return false;
            }
            let source = {
                let slot = self.ivars().source.borrow();
                slot.as_ref().and_then(objc2::rc::Weak::load)
            };
            if let Some(source) = source
                && source
                    .contentView()
                    .is_some_and(|c| std::ptr::eq(Retained::as_ptr(&c), Retained::as_ptr(&view)))
            {
                source.setContentView(None);
            }
            view.removeFromSuperview();
            if content_ok {
                panel_win.setContentView(None);
            }
            panel_win.setContentView(Some(&view));
            if panel_win.isKeyWindow() {
                let _ = panel_win.makeFirstResponder(Some(&view));
            }
            PANEL_REATTACHED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.ivars().reattached.set(true);
            true
        }

        pub(super) fn take_reattached(&self) -> bool {
            self.ivars().reattached.replace(false)
        }
    }
}
use overlay_panel::{OverlayPanel, PanelFlags};

/// Whether the user is dragging the window's edge.
#[allow(unsafe_code)]
pub(crate) fn in_live_resize(window: &winit::window::Window) -> bool {
    // SAFETY: a property read on the main thread.
    ns_window(window).is_some_and(|window| unsafe { msg_send![&*window, inLiveResize] })
}

/// Regular (Dock icon and app menu) or accessory (menu-bar only). Called on the main thread.
pub(crate) fn set_dock_icon(visible: bool) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let policy = if visible { NSApplicationActivationPolicy::Regular } else { NSApplicationActivationPolicy::Accessory };
    let app = NSApplication::sharedApplication(mtm);
    if visible { crate::native_menu::promote_default_menu(&app); }
    app.setActivationPolicy(policy);
}

#[allow(unsafe_code)]
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopDefaultMode: *const std::ffi::c_void;
    fn CFRunLoopGetMain() -> *mut std::ffi::c_void;
    fn CFRunLoopPerformBlock(
        run_loop: *mut std::ffi::c_void,
        mode: *const std::ffi::c_void,
        block: &block2::Block<dyn Fn()>,
    );
    fn CFRunLoopWakeUp(run_loop: *mut std::ffi::c_void);
}

/// Runs `f` on the main run loop after the current callout returns, in the default mode, as
/// winit queues its own deferred work. Panics are caught and logged under `what`.
#[allow(unsafe_code)]
pub(crate) fn run_later(what: &'static str, f: impl FnOnce() + 'static) {
    let f = Cell::new(Some(f));
    let block = block2::RcBlock::new(move || {
        if let Some(f) = f.take()
            && std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err()
        {
            eprintln!("rune: {what} panicked");
        }
    });
    // SAFETY: the main run loop is valid for the process, the mode is a CFStringRef, and
    // CFRunLoopPerformBlock copies the block.
    unsafe {
        let run_loop = CFRunLoopGetMain();
        CFRunLoopPerformBlock(run_loop, kCFRunLoopDefaultMode, &block);
        CFRunLoopWakeUp(run_loop);
    }
}

/// Rune's content view (`RuneView`). Once a [`Panel`] adopts it, its hosting window is the panel.
pub(crate) fn content_view(window: &winit::window::Window) -> Option<Retained<objc2_app_kit::NSView>> {
    use winit::platform::macos::WindowExtMacOS;
    window.ns_view(MainThreadMarker::new()?)
}

pub(crate) fn ns_window(window: &winit::window::Window) -> Option<Retained<NSWindow>> {
    use winit::platform::macos::WindowExtMacOS;
    window.ns_window(MainThreadMarker::new()?)
}

/// Positive AppKit `NSWindow.windowNumber` for `window` (or its adopting `NSPanel`).
pub(crate) fn window_number(window: &winit::window::Window) -> Option<u64> {
    u64::try_from(ns_window(window)?.windowNumber()).ok().filter(|&n| n > 0)
}

/// Frontmost macOS `NSWindow.windowNumber` that would receive a mouse-down at `local_pt`
/// (top-down points relative to `source`'s content view), via
/// `+[NSWindow windowNumberAtPoint:belowWindowWithWindowNumber:0]`.
pub(crate) fn top_window_at_local_point(
    source: &winit::window::Window,
    local_pt: (f64, f64),
) -> crate::window::app_drag::OsTopWindow {
    let (Some(mtm), Some(ns)) = (MainThreadMarker::new(), ns_window(source)) else {
        return crate::window::app_drag::OsTopWindow::Unsupported;
    };
    let content = ns.contentRectForFrameRect(ns.frame());
    let point = NSPoint::new(
        content.origin.x + local_pt.0,
        content.origin.y + content.size.height - local_pt.1,
    );
    let number = NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(point, 0, mtm);
    match u64::try_from(number).ok().filter(|&n| n > 0) {
        Some(n) => crate::window::app_drag::OsTopWindow::Window(n),
        None => crate::window::app_drag::OsTopWindow::None,
    }
}

/// Whether `window` is an `NSPanel` instance (an overlay or an ordinary window adopted by
/// `Panel::adopt_window`).
#[allow(unsafe_code)]
pub(crate) fn is_panel_object(window: &objc2::runtime::AnyObject) -> bool {
    // SAFETY: `window` is a live ObjC instance; `isKindOfClass:` takes a `Class` and returns `BOOL`.
    let panel: objc2::runtime::Bool = unsafe { msg_send![window, isKindOfClass: NSPanel::class()] };
    panel.as_bool()
}

/// Whether `window`'s content view currently lives in an `NSPanel`.
pub(crate) fn is_panel(window: &winit::window::Window) -> bool {
    ns_window(window).is_some_and(|w| is_panel_object(&w))
}

/// Whether the caller is currently executing on the AppKit main thread.
pub(crate) fn is_main_thread() -> bool {
    MainThreadMarker::new().is_some()
}

/// Queries `NSWindow.isMiniaturized` directly when called on the AppKit main thread.
///
/// Returns `Some(Some(minimized))` on the main thread when the window has a live `NSWindow`,
/// `Some(None)` on the main thread when the content view is detached from any `NSWindow`, and
/// `None` off the main thread so callers can read the atomic observer cache without blocking on
/// `maybe_wait_on_main`.
pub(crate) fn is_minimized_on_main(window: &winit::window::Window) -> Option<Option<bool>> {
    let _mtm = MainThreadMarker::new()?;
    Some(ns_window(window).map(|ns| ns.isMiniaturized()))
}

#[allow(unsafe_code)]
fn add_miniaturize_observer(
    center: &objc2_foundation::NSNotificationCenter,
    name: &objc2_foundation::NSNotificationName,
    object: &objc2::runtime::AnyObject,
    minimized: bool,
    on_change: &std::sync::Arc<dyn Fn(bool) + Send + Sync>,
) -> Retained<objc2::runtime::ProtocolObject<dyn objc2_foundation::NSObjectProtocol>> {
    let cb = std::sync::Arc::clone(on_change);
    let block = block2::RcBlock::new(
        move |_: std::ptr::NonNull<objc2_foundation::NSNotification>| {
            drop(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                cb(minimized);
            })));
        },
    );
    // SAFETY: `object` is a live Objective-C object valid during registration; `block`
    // captures only a `Send + Sync` `Arc` callback; the returned token is removed in `Drop`.
    unsafe { center.addObserverForName_object_queue_usingBlock(Some(name), Some(object), None, &block) }
}

/// Per-window AppKit observer keeping an atomic minimized cache synchronized via
/// `NSWindowDidMiniaturizeNotification` and `NSWindowDidDeminiaturizeNotification`.
///
/// Stored on `window::surface::Native` so its tokens unregister before the `NSWindow` drops.
#[allow(unsafe_code)]
pub(crate) struct MiniaturizeObserver {
    center: Retained<objc2_foundation::NSNotificationCenter>,
    tokens: [Retained<objc2::runtime::ProtocolObject<dyn objc2_foundation::NSObjectProtocol>>; 2],
}

#[allow(unsafe_code)]
impl MiniaturizeObserver {
    /// Installs miniaturize/deminiaturize observers for `window` on the default
    /// `NSNotificationCenter`, invoking `on_change(true)` on miniaturize and `on_change(false)` on
    /// deminiaturize. Returns `None` off the main thread or when `window` has no `NSWindow`.
    pub(crate) fn new(
        window: &winit::window::Window,
        on_change: std::sync::Arc<dyn Fn(bool) + Send + Sync>,
    ) -> Option<Self> {
        let _mtm = MainThreadMarker::new()?;
        let ns_win = ns_window(window)?;
        let center = objc2_foundation::NSNotificationCenter::defaultCenter();
        let object: &objc2::runtime::AnyObject = &ns_win;
        Some(Self::from_center(center, object, on_change))
    }

    /// Registers both observers on an explicit `NSNotificationCenter` (also callable from unit
    /// tests with a local center and dummy `NSObject`).
    pub(crate) fn from_center(
        center: Retained<objc2_foundation::NSNotificationCenter>,
        object: &objc2::runtime::AnyObject,
        on_change: std::sync::Arc<dyn Fn(bool) + Send + Sync>,
    ) -> Self {
        use objc2_app_kit::{
            NSWindowDidDeminiaturizeNotification, NSWindowDidMiniaturizeNotification,
        };
        // SAFETY: AppKit exports immutable, process-lifetime notification names.
        let (did_miniaturize, did_deminiaturize) = unsafe {
            (
                NSWindowDidMiniaturizeNotification,
                NSWindowDidDeminiaturizeNotification,
            )
        };
        let tokens = [
            add_miniaturize_observer(&center, did_miniaturize, object, true, &on_change),
            add_miniaturize_observer(&center, did_deminiaturize, object, false, &on_change),
        ];
        Self { center, tokens }
    }
}

#[allow(unsafe_code)]
impl Drop for MiniaturizeObserver {
    fn drop(&mut self) {
        for token in &self.tokens {
            // SAFETY: each `token` was returned by `self.center`'s
            // `addObserverForName:object:queue:usingBlock:` and is removed once here.
            unsafe { self.center.removeObserver((**token).as_ref()) };
        }
    }
}

/// Whether key-value observing (or another runtime subclass that hides itself from `-class`)
/// sits on `object`. Placing a Rune per-instance subclass above KVO's crashes Foundation when
/// an observer is removed.
#[allow(unsafe_code)]
pub(crate) unsafe fn kvo_observed(object: &objc2::runtime::AnyObject) -> bool {
    // SAFETY: caller guarantees `object` is a live ObjC instance; `-class` takes no arguments.
    let reported: &objc2::runtime::AnyClass = unsafe { msg_send![object, class] };
    let actual = object.class();
    !std::ptr::eq(reported, actual) || actual.name().to_bytes().starts_with(b"NSKVONotifying_")
}

/// Whether any class in `object`'s runtime superclass chain starts with `prefix`.
pub(crate) fn has_subclass(object: &objc2::runtime::AnyObject, prefix: &[u8]) -> bool {
    std::iter::successors(Some(object.class()), |c| c.superclass())
        .any(|c| c.name().to_bytes().starts_with(prefix))
}

pub(crate) fn configure_window(window: &winit::window::Window, options: &crate::MacWindowOptions, wide_color: bool) {
    if let Some(window) = ns_window(window) { configure_native(&window, options, wide_color); }
}

const _: () = {
    use crate::window::spec::{
        LAUNCHER_PANEL_COLLECTION_BEHAVIOR, MAC_COLLECTION_CAN_JOIN_ALL_APPLICATIONS,
        MAC_COLLECTION_CAN_JOIN_ALL_SPACES, MAC_COLLECTION_FULL_SCREEN_AUXILIARY,
        MAC_COLLECTION_IGNORES_CYCLE, MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE,
        MAC_COLLECTION_STATIONARY, OVERLAY_PANEL_COLLECTION_BEHAVIOR,
    };
    use objc2_app_kit::NSWindowCollectionBehavior as B;
    assert!(B::CanJoinAllSpaces.0 == MAC_COLLECTION_CAN_JOIN_ALL_SPACES);
    assert!(B::MoveToActiveSpace.0 == MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE);
    assert!(B::Stationary.0 == MAC_COLLECTION_STATIONARY);
    assert!(B::IgnoresCycle.0 == MAC_COLLECTION_IGNORES_CYCLE);
    assert!(B::FullScreenAuxiliary.0 == MAC_COLLECTION_FULL_SCREEN_AUXILIARY);
    assert!(B::CanJoinAllApplications.0 == MAC_COLLECTION_CAN_JOIN_ALL_APPLICATIONS);
    assert!(
        OVERLAY_PANEL_COLLECTION_BEHAVIOR
            == (B::CanJoinAllSpaces.0
                | B::Stationary.0
                | B::IgnoresCycle.0
                | B::FullScreenAuxiliary.0
                | B::CanJoinAllApplications.0)
    );
    assert!(
        LAUNCHER_PANEL_COLLECTION_BEHAVIOR
            == (B::MoveToActiveSpace.0
                | B::Stationary.0
                | B::IgnoresCycle.0
                | B::FullScreenAuxiliary.0
                | B::CanJoinAllApplications.0)
    );
};

#[allow(unsafe_code)]
fn configure_native(window: &NSWindow, options: &crate::MacWindowOptions, wide_color: bool) {
    if let Some(shadow) = options.shadow { window.setHasShadow(shadow); }
    if let Some(level) = options.level { window.setLevel(level); }
    apply_window_color_space(window, options.color_space, wide_color);
    // SAFETY: every caller runs on the AppKit main thread.
    unsafe {
        // AppKit saves nothing of a window it could not restore (`launch::ignore_saved_windows`).
        if launch::ignores_saved_windows() { let _: () = msg_send![window, setRestorable: false]; }
    }
    if let Some(bits) = options.window_collection_behavior() {
        window.setCollectionBehavior(objc2_app_kit::NSWindowCollectionBehavior(bits));
    }
    if let Some(exclude) = options.exclude_from_capture { set_sharing(window, exclude); }
    if let Some(path) = options.represented_file.as_deref() {
        document::apply_represented_file(window, Some(path), options.title_from_file, None);
    }
    if options.document_edited {
        document::apply_document_edited(window, true);
    }
    tabbing::apply_options(window, options);
}

/// `sharingType` none keeps the window out of captures; read-only lets recorders see it.
/// Captures follow every change, but on recent macOS the `sharingType` getter and
/// CGWindowList's sharing state can keep reporting none after the first switch back, so
/// neither confirms a toggle.
#[allow(unsafe_code)]
fn set_sharing(window: &NSWindow, exclude: bool) {
    // SAFETY: every caller runs on the AppKit main thread.
    unsafe { let _: () = msg_send![window, setSharingType: if exclude { 0usize } else { 1usize }]; }
}

/// Sets or clears capture exclusion on an ordinary macOS window.
pub(crate) fn set_exclude_from_capture(window: &winit::window::Window, exclude: bool) {
    if let Some(window) = ns_window(window) { set_sharing(&window, exclude); }
}

/// Orders a window front without making it key or activating the app.
pub(crate) fn show_without_focus(window: &winit::window::Window) {
    use winit::platform::macos::WindowExtMacOS;
    window.cancel_pending_hide();
    let Some(w) = ns_window(window) else { return };
    w.orderFrontRegardless();
}

/// Orders an initially hidden window front after deferred setup (such as
/// `MacWindowOptions::restorable_state`), matching winit's `create_window` ordering.
pub(crate) fn order_front(window: &winit::window::Window, focus: bool) {
    use winit::platform::macos::WindowExtMacOS;
    window.cancel_pending_hide();
    let Some(w) = ns_window(window) else { return };
    if focus {
        w.makeKeyAndOrderFront(None);
    } else {
        w.orderFront(None);
    }
}

/// Whether `window`'s native `NSWindow` (or adopting `NSPanel`) is currently ordered on screen.
pub(crate) fn is_visible(window: &winit::window::Window) -> bool {
    ns_window(window).is_some_and(|w| w.isVisible())
}

/// Sets `NSWindow.alphaValue` on `window` (or its adopting `NSPanel`). Returns `false` when
/// `window` has no native `NSWindow`.
pub(crate) fn set_alpha(window: &winit::window::Window, alpha: f64) -> bool {
    let Some(_mtm) = MainThreadMarker::new() else { return false };
    let Some(w) = ns_window(window) else { return false };
    w.setAlphaValue(alpha);
    true
}

/// Brings a visible `window` in front of this app's other windows without activating it or
/// stealing keyboard focus (`-[NSWindow orderFront:]`).
pub(crate) fn raise_without_focus(window: &winit::window::Window) -> bool {
    let Some(w) = ns_window(window) else { return false };
    if !w.isVisible() {
        return false;
    }
    w.orderFront(None);
    true
}

/// An overlay's non-activating panel. winit's content view (with the Metal layer wgpu draws
/// into) moves into it, so clicks reach Rune through winit while the app never activates and
/// the panel only becomes key on request. winit's own window stays hidden and gets its view back on drop.
pub(crate) struct Panel {
    monitors: RefCell<Option<MouseMonitors>>,
    pointer: Rc<PointerState>,
    options: OverlayOptions,
    follow_mode: Cell<crate::input::pointer_observer::FollowMode>,
    /// Prewarmed, shown or fading, under one fence, and the requested capture exclusion,
    /// applied only while shown. While a fade runs the panel reads as visible, so a fading-out
    /// overlay can still draw its exit.
    presence: Rc<Cell<Presence>>,
    wake: Option<crate::Waker>,
    ordinary: bool,
    panel: objc2::rc::Retained<objc2_app_kit::NSPanel>,
    window: objc2::rc::Retained<objc2_app_kit::NSWindow>,
    view: objc2::rc::Retained<objc2_app_kit::NSView>,
}

pub(crate) fn overlay_panel_native_options(level: OverlayLevel, color_space: crate::MacColorSpace) -> crate::MacWindowOptions {
    crate::MacWindowOptions::default()
        .shadow(false)
        .level(match level { OverlayLevel::Status => 25, OverlayLevel::AboveStatus => 26, OverlayLevel::AboveOverlays => 27 })
        .color_space(color_space)
}

impl Panel {
    #[allow(clippy::too_many_arguments)]
    pub fn adopt(window: &winit::window::Window, at: crate::overlay::Placement, interactive: bool, options: &OverlayOptions, pointer_edge: crate::PointerEdgePolicy, color_space: crate::MacColorSpace, wide_color: bool, wake: Option<crate::Waker>) -> Option<Panel> {
        Self::adopt_kind(window, at, interactive, options, pointer_edge, color_space, wide_color, wake, false, crate::window::spec::OVERLAY_PANEL_COLLECTION_BEHAVIOR)
    }

    pub fn adopt_window(window: &winit::window::Window, size: (f32, f32), native: &crate::MacWindowOptions, wide_color: bool) -> Option<Panel> {
        let options = OverlayOptions { input: OverlayInput::All, keys: KeyPolicy::OnDemand, prewarm: native.launcher, ..Default::default() };
        let behavior = native.panel_collection_behavior();
        let panel = Self::adopt_kind(window, crate::windows::PlaceRequest::at(size), true, &options, crate::PointerEdgePolicy::Clamp, native.color_space, wide_color, None, true, behavior)?;
        let mut native = native.clone();
        native.collection_behavior = None;
        if let Some(exclude) = native.exclude_from_capture.take() { panel.set_capture_exclusion(exclude); }
        if let Some(bytes) = native.restorable_state.take() {
            restorable_state::restore_ns_window(&panel.panel, &bytes);
        }
        configure_native(&panel.panel, &native, wide_color);
        Some(panel)
    }

    #[allow(unsafe_code)]
    #[allow(clippy::too_many_arguments)]
    fn adopt_kind(window: &winit::window::Window, at: crate::overlay::Placement, interactive: bool, options: &OverlayOptions, pointer_edge: crate::PointerEdgePolicy, color_space: crate::MacColorSpace, wide_color: bool, wake: Option<crate::Waker>, ordinary: bool, collection_behavior: usize) -> Option<Panel> {
        use objc2_app_kit::{NSBackingStoreType, NSColor, NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowStyleMask};
        use winit::platform::macos::WindowExtMacOS;
        let mtm = MainThreadMarker::new()?;
        let view = window.ns_view(mtm)?;
        let ns_window = window.source_ns_window(mtm)?;
        let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(at.size.0 as f64, at.size.1 as f64));
        let presence = Rc::new(Cell::new(Presence::new(options.exclude_from_capture)));
        let style = if ordinary { ns_window.styleMask() } else { NSWindowStyleMask::Borderless };
        // SAFETY: `mtm` proves main-thread execution; `OverlayPanel` inherits from `NSPanel`, so
        // `initWithContentRect:styleMask:backing:defer:` and the upcast to `NSPanel` are valid.
        let panel_typed: Retained<OverlayPanel> = unsafe {
            msg_send![super(mtm.alloc().set_ivars(PanelFlags {
                keys: options.keys.takes_keys(),
                presence: presence.clone(),
                constrain: ordinary,
                view: RefCell::new(None),
                source: RefCell::new(None),
                reattached: Cell::new(false),
            })),
                initWithContentRect: rect,
                styleMask: style | NSWindowStyleMask::NonactivatingPanel,
                backing: NSBackingStoreType::Buffered,
                defer: false]
        };
        let panel: Retained<NSPanel> = panel_typed.into_super();
        // SAFETY: `panel` is a live retained `NSPanel` configured on the AppKit main thread (`mtm` checked above).
        unsafe {
            panel.setReleasedWhenClosed(false);
            panel.setFloatingPanel(true);
            panel.setBecomesKeyOnlyIfNeeded(options.keys == KeyPolicy::None);
            panel.setHidesOnDeactivate(false);
            panel.setBackgroundColor(Some(&NSColor::clearColor()));
            panel.setCollectionBehavior(NSWindowCollectionBehavior(
                crate::window::spec::sanitize_collection_behavior(collection_behavior),
            ));
        }
        let native = overlay_panel_native_options(options.level, color_space);
        configure_native(&panel, &native, wide_color);
        if ordinary {
            panel.setTitle(&ns_window.title());
            panel.setTitleVisibility(ns_window.titleVisibility());
            panel.setTitlebarAppearsTransparent(ns_window.titlebarAppearsTransparent());
            panel.setLevel(3);
            panel.setHasShadow(ns_window.hasShadow());
            panel.setContentMinSize(ns_window.contentMinSize());
            panel.setContentMaxSize(ns_window.contentMaxSize());
            panel.setFrame_display(ns_window.frame(), false);
        }
        panel.setOpaque(false);
        panel.setIgnoresMouseEvents(options.input.resolved(interactive) != OverlayInput::All);
        panel.setAcceptsMouseMovedEvents(true);
        if options.prewarm {
            panel.setAlphaValue(0.0);
            panel.setIgnoresMouseEvents(true);
            // AppKit's default animation scales and fades an NSPanel in over ~280 ms on
            // order-in; a prewarmed panel reveals cached pixels at once (or runs its own fade).
            panel.setAnimationBehavior(NSWindowAnimationBehavior::None);
        }
        // defer:NO creates the WindowServer identity while hidden. Never publish a sentinel
        // (-1/0) cast to CGWindowID as a successful native creation.
        if panel.windowNumber() <= 0 { return None; }
        ns_window.setContentView(None);
        panel.setContentView(Some(&view));
        let follow_mode = crate::input::pointer_observer::FollowMode::from_options(options);
        let follow_track = FollowTrack::from_options(options, pointer_edge, true);
        let pointer = Rc::new(PointerState::with_follow(options.input.resolved(interactive), follow_mode, follow_track));
        let hit_test: Option<Rc<dyn Fn(f32, f32) -> bool>> = if ordinary {
            None
        } else {
            let p = pointer.clone();
            Some(Rc::new(move |x, y| p.hit(x, y)))
        };
        if !window.adopt_into_panel(&panel, ordinary, hit_test) {
            panel.setContentView(None);
            ns_window.setContentView(Some(&view));
            return None;
        }
        if let Some(overlay) = panel.downcast_ref::<OverlayPanel>() {
            overlay.set_adopted_view(&ns_window, &view);
        }
        panel.setDelegate(ns_window.delegate().as_deref());
        Some(Panel { monitors: RefCell::new(None), pointer, options: options.clone(), follow_mode: Cell::new(follow_mode), presence, wake, ordinary, panel, window: ns_window, view })
    }

    pub fn place_sized(&self, at: crate::overlay::Placement, options: &OverlayOptions, sizing: crate::ContentSizing, policy: crate::PointerEdgePolicy) {
        let Some((rect, sid)) = overlay_rect_on_sized(at, options, self.pinned_or_panel_screen(), sizing, policy) else { return };
        self.record_pinned_screen(sid);
        if self.panel.frame() != rect {
            self.window.setFrame_display(rect, false);
            self.panel.setFrame_display(rect, true);
            if self.presence.get().visible() { self.pointer.observe(&self.panel, self.wake.as_ref()); }
        }
    }

    pub fn screen_area(&self, _at: crate::overlay::Placement, options: &OverlayOptions) -> Option<(f32, f32)> {
        geometry::overlay_screen_area_on(options, self.pinned_or_panel_screen())
    }

    /// Resizes the panel in place, keeping its top-left corner fixed (for a user-dragged overlay).
    pub fn resize(&self, size: (f32, f32)) {
        let mut rect = self.panel.frame();
        let next = NSSize::new(f64::from(size.0), f64::from(size.1));
        if rect.size == next { return; }
        rect.origin.y += rect.size.height - next.height;
        rect.size = next;
        self.window.setFrame_display(rect, false);
        self.panel.setFrame_display(rect, true);
        if self.presence.get().visible() { self.pointer.observe(&self.panel, self.wake.as_ref()); }
    }

    /// Starts an interactive AppKit window drag on this panel from the current mouse-down event.
    /// Shared by overlay panels (whose hidden source `NSWindow` does not bridge geometry, so the
    /// source frame is synced here) and ordinary adopted panels (`Panel::adopt_window`, whose
    /// `panel_bridge` already forwards `frame` and `performWindowDragWithEvent:` to this panel).
    /// Returns whether the panel's frame moved during the drag.
    pub fn drag_window(&self) -> bool { self.try_drag_window().unwrap_or(false) }

    /// Like [`Self::drag_window`], returning `None` when no main thread or current event is
    /// available to start the drag, or `Some(moved)` after `performWindowDragWithEvent:` ends.
    pub(crate) fn try_drag_window(&self) -> Option<bool> {
        let mtm = MainThreadMarker::new()?;
        let event = NSApplication::sharedApplication(mtm).currentEvent()?;
        let before = self.panel.frame();
        self.panel.performWindowDragWithEvent(&event);
        let after = self.panel.frame();
        let moved = after != before;
        if moved && !self.ordinary { self.window.setFrame_display(after, false); }
        Some(moved)
    }

    pub fn rect(&self, at: crate::overlay::Placement, options: &OverlayOptions) -> Option<NSRect> {
        overlay_rect_on(at, options, self.panel.screen().map(|s| screen_id(&s)))
    }

    /// Reattaches winit's view if something outside Rune took it from the panel, here or in
    /// `sendEvent:`. Clicks recorded while it was gone were never delivered, so native capture
    /// starts over, and a press the runtime still holds is released where the pointer was.
    fn keep_view(&self) {
        if let Some(overlay) = self.panel.downcast_ref::<OverlayPanel>() {
            if overlay.reattach_view() {
                eprintln!("rune: panel lost its view; reattached");
            }
            if overlay.take_reattached() {
                self.pointer.view_lost();
            }
        }
    }

    /// Whether none of the panel is on screen: covered, or its displays asleep. Reads as
    /// visible during a prewarm acquisition.
    pub fn occluded(&self) -> bool {
        occlusion_hidden(&self.panel)
    }

    /// The panel's AppKit window level (`NSWindow.Level`), changeable while shown.
    pub fn set_level(&self, level: isize) { self.panel.setLevel(level); }

    /// Applies `scheme` to this panel's `NSWindow.appearance`.
    pub fn set_color_scheme(&self, scheme: crate::ColorScheme) {
        crate::platform::macos::appearance::set_window_appearance(&self.panel, scheme);
    }

    /// Applies ordered content size-limit updates (`NSWindow.contentMinSize` and
    /// `NSWindow.contentMaxSize`) to this adopted panel, mirroring winit's
    /// `set_min_inner_size` / `set_max_inner_size`.
    pub fn set_size_limits(&self, ops: &[crate::window::spec::SizeLimitOp]) {
        for &op in ops {
            match op {
                crate::window::spec::SizeLimitOp::Min((w, h)) => {
                    self.panel.setContentMinSize(NSSize::new(f64::from(w), f64::from(h)));
                }
                crate::window::spec::SizeLimitOp::Max(max) => {
                    let size = max.map_or(
                        NSSize::new(f64::from(f32::MAX), f64::from(f32::MAX)),
                        |(w, h)| NSSize::new(f64::from(w), f64::from(h)),
                    );
                    self.panel.setContentMaxSize(size);
                }
            }
        }
    }

    /// The moved view, for a new wgpu surface (winit's window handle would look for the view
    /// in winit's window, where it no longer is).
    pub fn raw_handles(&self) -> (winit::raw_window_handle::RawDisplayHandle, winit::raw_window_handle::RawWindowHandle) {
        use winit::raw_window_handle::{AppKitDisplayHandle, AppKitWindowHandle, RawDisplayHandle, RawWindowHandle};
        let view = std::ptr::NonNull::from(&*self.view).cast();
        (RawDisplayHandle::AppKit(AppKitDisplayHandle::new()), RawWindowHandle::AppKit(AppKitWindowHandle::new(view)))
    }

    pub fn window_number(&self) -> u32 { self.panel.windowNumber() as u32 }
    pub fn capture_exclusion(&self) -> OverlaySupport {
        if self.presence.get().requested() { OverlaySupport::Requested } else { OverlaySupport::Unknown }
    }
    pub fn request_keys(&self) {
        if self.options.keys.takes_keys() {
            self.panel.makeFirstResponder(Some(&self.view));
            self.panel.makeKeyWindow();
        }
    }
    pub fn is_key(&self) -> bool { self.panel.isKeyWindow() }
}

impl Drop for Panel {
    fn drop(&mut self) {
        self.monitors.get_mut().take();
        if let Some(overlay) = self.panel.downcast_ref::<OverlayPanel>() {
            overlay.clear_adopted_view();
        }
        self.panel.setDelegate(None);
        winit::platform::macos::detach_panel(&self.window);
        self.panel.orderOut(None);
        self.panel.setContentView(None);
        self.window.setContentView(Some(&self.view));
    }
}

#[cfg(test)]
#[allow(unsafe_code)]
pub(crate) mod test_pasteboard {
    use objc2::rc::Retained;
    use objc2::{class, msg_send};
    use objc2_app_kit::{NSPasteboard, NSPasteboardItem};
    use objc2_foundation::{NSArray, NSString};

    /// A private named pasteboard, released globally when dropped.
    pub(crate) struct Board(Retained<NSPasteboard>);

    impl Drop for Board {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a private named pasteboard created via `pasteboardWithName:` and released once on drop.
            unsafe { msg_send![&*self.0, releaseGlobally] }
        }
    }

    impl std::ops::Deref for Board {
        type Target = NSPasteboard;
        fn deref(&self) -> &NSPasteboard { &self.0 }
    }

    /// Creates a private named pasteboard unique to this call. `+[NSPasteboard pasteboardWithUniqueName]`
    /// stamps names from `mach_absolute_time`, so parallel tests that start within one tick receive
    /// the same `NSPasteboard` instance and overwrite each other's items.
    fn create() -> Option<Board> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = NSString::from_str(&format!("dev.rune.test.{}.{n}", std::process::id()));
        // SAFETY: `+[NSPasteboard pasteboardWithName:]` takes an `NSString` and returns a retained or
        // nil `NSPasteboard`; the private pasteboard is released once in `Board::drop`.
        let pb: Option<Retained<NSPasteboard>> = unsafe { msg_send![class!(NSPasteboard), pasteboardWithName: &*name] };
        pb.map(Board)
    }

    /// Whether this session has a pasteboard server. A headless or SSH-only session (no window
    /// server) has none, and `pasteboardWithName:` returns nil or refuses writes there, so tests
    /// skip with a note instead of panicking.
    pub(crate) fn available() -> bool {
        static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *AVAILABLE.get_or_init(|| {
            let probe = std::panic::catch_unwind(|| {
                let Some(pb) = create() else { return false };
                pb.clearContents();
                let item = NSPasteboardItem::new();
                let kind = NSString::from_str("public.utf8-plain-text");
                item.setString_forType(&NSString::from_str("probe"), &kind)
                    && pb.writeObjects(&NSArray::from_retained_slice(&[objc2::runtime::ProtocolObject::from_retained(item)]))
                    && pb.stringForType(&kind).is_some_and(|s| s.to_string() == "probe")
            });
            let ok = probe.unwrap_or(false);
            if !ok { eprintln!("macos: no pasteboard in this session (headless?); skipping pasteboard round-trip tests"); }
            ok
        })
    }

    /// A private named pasteboard unique to this call, or `None` without a pasteboard server.
    pub(crate) fn unique() -> Option<Board> {
        if !available() { return None; }
        create()
    }
}