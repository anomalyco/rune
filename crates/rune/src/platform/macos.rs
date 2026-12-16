//! AppKit activation policy, overlay windows, and visibility without activation.

use std::cell::{Cell, RefCell};
use std::ffi::CStr;
use std::ptr::{self, NonNull};
use std::rc::Rc;
use std::sync::Arc;

use rune_objc::app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSColor, NSEvent, NSPanel,
    NSScreen, NSView, NSWindow, NSWindowAnimationBehavior, NSWindowCollectionBehavior,
    NSWindowDidDeminiaturizeNotification, NSWindowDidMiniaturizeNotification, NSWindowSharingType,
    NSWindowStyleMask, NSWindowTitleVisibility,
};
use rune_objc::cf::{CFRunLoopGetMain, CFRunLoopWakeUp, kCFRunLoopDefaultMode};
use rune_objc::foundation::{NSNotification, NSNotificationCenter, NSThread};
use rune_objc::runtime::{class_getName, class_getSuperclass, object_getClass};
use rune_objc::{
    AnyObject, BOOL, Class, NSInteger, NSPoint, NSRect, NSSize, NSString, RcBlock, Retained, Weak,
    class, from_objc_bool, msg_send, objc_bool,
};

use crate::{KeyPolicy, OverlayInput, OverlayLevel, OverlayOptions, OverlaySupport};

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

pub(crate) use aspect_ratio::AspectRatio;
pub(crate) use geometry::{
    backing_scale, content_origin, content_rect_for_outer, current_outer_size, display_bounds,
    display_wide_color, display_work_area, outer_rect_for_content, outer_size, overlay_rect,
    overlay_screen_area, place_window, pointer_display, primary_screen_height, screen_bounds,
    set_outer_frame, set_window_frame, visible_area_for_rect, window_geometry,
};
pub(crate) use pointer::{FollowTrack, MouseMonitors, PointerState};
pub(crate) use presentation::Prewarm;
#[cfg(test)]
pub(crate) use surface::layer_occluded;
pub(crate) use surface::{
    PresumeShown, apply_wide_color_layer, disable_layer_actions, flush_launch_transaction,
    has_metal_device, launching, pin_contents, pin_contents_top_left, present_with_transaction,
    set_contents_gravity, set_drawable_size, set_layer_contents_gravity, surface_occluded,
    sync_contents_scale, window_occluded,
};
use geometry::{overlay_rect_on, overlay_rect_on_sized_with, rune_screen_id};
use presence::Presence;
use surface::{apply_window_color_space, occlusion_hidden};

static PANEL_REATTACHED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// How many times an adopted panel has had to take its view back after something outside Rune
/// detached it. Integration tests assert restyling never detaches the view.
#[doc(hidden)]
pub fn panel_reattach_count() -> usize {
    PANEL_REATTACHED.load(std::sync::atomic::Ordering::Relaxed)
}

// TODO(rune-objc): Drop these pointer-bridge helpers once remaining `crates/rune` callers and
// sibling modules (`pointer.rs`, `presentation.rs`, `surface.rs`, `document.rs`, `tabbing.rs`,
// `restorable_state.rs`, `geometry.rs`) exchange `rune_objc` types directly.
#[allow(unsafe_code)]
#[inline]
unsafe fn to_objc2_retained<T, U: objc2::Message>(r: Retained<T>) -> objc2::rc::Retained<U> {
    let raw = r.into_raw().cast::<U>();
    // SAFETY: Caller transfers `+1` ownership of a valid Objective-C object compatible with `U`.
    unsafe { objc2::rc::Retained::from_raw(raw) }.expect("Retained::into_raw is non-null")
}

#[allow(unsafe_code)]
#[inline]
unsafe fn from_objc2_retained<T: objc2::Message, U>(r: objc2::rc::Retained<T>) -> Retained<U> {
    let raw = objc2::rc::Retained::into_raw(r).cast::<U>();
    // SAFETY: Caller transfers `+1` ownership of a valid Objective-C object compatible with `U`.
    unsafe { Retained::from_retained(raw) }.expect("objc2 Retained::into_raw is non-null")
}

#[allow(unsafe_code)]
#[inline]
unsafe fn borrow_cast<T, U>(r: &T) -> &U {
    // SAFETY: Both `T` and `U` are align-1 zero-sized opaque Objective-C wrappers for the same object.
    unsafe { &*ptr::from_ref(r).cast::<U>() }
}

#[allow(unsafe_code)]
mod overlay_panel {
    use std::cell::UnsafeCell;
    use std::ffi::{CStr, c_void};
    use std::marker::{PhantomData, PhantomPinned};
    use std::mem;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::OnceLock;

    use rune_objc::{Imp, NO, NSUInteger, ObjcObject, RefType, Sel, ivar_offset, msg_send_super, register_once, sel};

    use super::*;

    const IVAR_NAME: &CStr = c"_rune_ivars";
    #[cfg(target_arch = "aarch64")]
    const ENC_BOOL_0: &CStr = c"B@:";
    #[cfg(not(target_arch = "aarch64"))]
    const ENC_BOOL_0: &CStr = c"c@:";
    const ENC_CONSTRAIN: &CStr =
        c"{CGRect={CGPoint=dd}{CGSize=dd}}@:{CGRect={CGPoint=dd}{CGSize=dd}}@";

    #[link(name = "System", kind = "dylib")]
    #[allow(clashing_extern_declarations)]
    unsafe extern "C" {
        static _dispatch_main_q: u8;
        fn dispatch_async_f(queue: *const u8, context: *mut c_void, work: extern "C" fn(*mut c_void));
    }

    pub(super) struct PanelFlags {
        pub(super) keys: bool,
        pub(super) presence: Rc<Cell<Presence>>,
        pub(super) constrain: bool,
        pub(super) view: RefCell<Option<Weak<NSView>>>,
        pub(super) source: RefCell<Option<Weak<NSWindow>>>,
        pub(super) reattached: Cell<bool>,
    }

    #[repr(C)]
    pub(super) struct OverlayPanel {
        _priv: [u8; 0],
        _opaque: UnsafeCell<PhantomData<(*const UnsafeCell<()>, PhantomPinned)>>,
    }
    // SAFETY: `OverlayPanel` is a `#[repr(C)]` align-1 zero-sized opaque `NSPanel` subclass wrapper.
    unsafe impl RefType for OverlayPanel {}
    // SAFETY: `OverlayPanel` instances are valid Objective-C `NSPanel` subclass objects.
    unsafe impl ObjcObject for OverlayPanel {}

    impl std::ops::Deref for OverlayPanel {
        type Target = NSPanel;
        #[inline]
        fn deref(&self) -> &NSPanel {
            // SAFETY: `OverlayPanel` subclasses `NSPanel`; both are align-1 opaque wrappers.
            unsafe { &*ptr::from_ref(self).cast::<NSPanel>() }
        }
    }

    static RAW_CLASS: OnceLock<&'static Class> = OnceLock::new();
    static CLASS_AND_OFFSET: OnceLock<(&'static Class, isize)> = OnceLock::new();

    #[inline]
    unsafe fn panel_ref<'a>(this: *mut AnyObject) -> Option<&'a OverlayPanel> {
        // SAFETY: Caller passes a live `OverlayPanel` receiver from `objc_msgSend`.
        unsafe { this.cast::<OverlayPanel>().as_ref() }
    }

    unsafe extern "C-unwind" fn imp_can_key(this: *mut AnyObject, _cmd: Sel) -> BOOL {
        // SAFETY: Valid `OverlayPanel` receiver.
        let p = unsafe { panel_ref(this) };
        objc_bool(p.and_then(OverlayPanel::try_ivars).is_some_and(|f| f.keys))
    }

    unsafe extern "C-unwind" fn imp_can_main(_this: *mut AnyObject, _cmd: Sel) -> BOOL { NO }

    unsafe extern "C-unwind" fn imp_occlusion(this: *mut AnyObject, _cmd: Sel) -> NSUInteger {
        if this.is_null() { return 0; }
        // SAFETY: Valid `OverlayPanel` receiver.
        let p = unsafe { panel_ref(this) };
        if p.and_then(OverlayPanel::try_ivars).is_some_and(|f| f.presence.get().draws_occluded()) {
            2
        } else {
            // SAFETY: `OverlayPanel` subclasses `NSPanel`; `occlusionState` returns `NSUInteger`.
            unsafe { msg_send_super![this, class!(NSPanel), occlusionState] }
        }
    }

    unsafe extern "C-unwind" fn imp_constrain(
        this: *mut AnyObject,
        _cmd: Sel,
        frame: NSRect,
        screen: *mut NSScreen,
    ) -> NSRect {
        if this.is_null() { return frame; }
        // SAFETY: Valid `OverlayPanel` receiver.
        let p = unsafe { panel_ref(this) };
        if p.and_then(OverlayPanel::try_ivars).is_some_and(|f| f.constrain) {
            // SAFETY: `OverlayPanel` subclasses `NSPanel`; args match `constrainFrameRect:toScreen:`.
            unsafe { msg_send_super![this, class!(NSPanel), constrainFrameRect: frame, toScreen: screen] }
        } else {
            frame
        }
    }

    unsafe extern "C-unwind" fn imp_send_event(this: *mut AnyObject, _cmd: Sel, event: *mut NSEvent) {
        if this.is_null() { return; }
        // SAFETY: Valid `OverlayPanel` receiver on the main thread.
        let p = unsafe { panel_ref(this) };
        if p.is_some_and(OverlayPanel::reattach_view) {
            eprintln!("rune: panel lost its view; reattached on input");
        }
        // SAFETY: `OverlayPanel` subclasses `NSPanel`; `event` is passed through from AppKit.
        unsafe { let (): () = msg_send_super![this, class!(NSPanel), sendEvent: event]; }
    }

    unsafe extern "C-unwind" fn imp_dealloc(this: *mut AnyObject, _cmd: Sel) {
        extern "C" fn drop_boxed(raw: *mut c_void) {
            // SAFETY: `raw` is the uniquely owned `Box<PanelFlags>` dispatched once to main queue.
            let boxed = unsafe { Box::from_raw(raw.cast::<PanelFlags>()) };
            if catch_unwind(AssertUnwindSafe(move || drop(boxed))).is_err() {
                eprintln!("rune: panic while dropping RuneOverlayPanel ivars on main queue");
            }
        }
        if this.is_null() { return; }
        let (_, offset) = OverlayPanel::class_and_offset();
        // SAFETY: Swap `_rune_ivars` to null before `super dealloc` and drop `Rc`/`RefCell` state
        // on the main queue if the last ObjC reference is released off-thread.
        unsafe {
            let slot = this.cast::<u8>().offset(offset).cast::<*mut PanelFlags>();
            let raw = ptr::replace(slot, ptr::null_mut());
            if !raw.is_null() {
                if NSThread::is_main_thread() {
                    drop(Box::from_raw(raw));
                } else {
                    dispatch_async_f(&raw const _dispatch_main_q, raw.cast(), drop_boxed);
                }
            }
            let (): () = msg_send_super![this, class!(NSPanel), dealloc];
        }
    }

    impl OverlayPanel {
        fn class_and_offset() -> (&'static Class, isize) {
            *CLASS_AND_OFFSET.get_or_init(|| {
                let cls = register_once(&RAW_CLASS, class!(NSPanel), c"RuneOverlayPanel", |b| {
                    // SAFETY: `_rune_ivars` holds a raw `*mut c_void` pointer to `Box<PanelFlags>`,
                    // and each IMP matches its `NSPanel` selector ABI and type encoding.
                    unsafe {
                        assert!(b.add_ivar::<*mut c_void>(IVAR_NAME, c"^v"));
                        type FB = unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL;
                        type FU = unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> NSUInteger;
                        type FC = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, NSRect, *mut NSScreen) -> NSRect;
                        type FE = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSEvent);
                        type FV = unsafe extern "C-unwind" fn(*mut AnyObject, Sel);
                        b.add_method(sel!(canBecomeKeyWindow), mem::transmute::<FB, Imp>(imp_can_key), ENC_BOOL_0);
                        b.add_method(sel!(canBecomeMainWindow), mem::transmute::<FB, Imp>(imp_can_main), ENC_BOOL_0);
                        b.add_method(sel!(occlusionState), mem::transmute::<FU, Imp>(imp_occlusion), c"Q@:");
                        b.add_method(sel!(constrainFrameRect:toScreen:), mem::transmute::<FC, Imp>(imp_constrain), ENC_CONSTRAIN);
                        b.add_method(sel!(sendEvent:), mem::transmute::<FE, Imp>(imp_send_event), c"v@:@");
                        b.add_method(sel!(dealloc), mem::transmute::<FV, Imp>(imp_dealloc), c"v@:");
                    }
                });
                (cls, ivar_offset(cls, IVAR_NAME).expect("RuneOverlayPanel _rune_ivars"))
            })
        }

        pub(super) fn new(rect: NSRect, style: NSWindowStyleMask, flags: PanelFlags) -> Option<Retained<Self>> {
            let (cls, offset) = Self::class_and_offset();
            // SAFETY: Main-thread nonactivating `NSPanel` designated initializer after writing
            // boxed `PanelFlags`; on null return `init` already released `raw` (running `imp_dealloc`).
            let inited: *mut Self = unsafe {
                let raw: *mut AnyObject = msg_send![cls, alloc];
                if raw.is_null() { return None; }
                raw.cast::<u8>().offset(offset).cast::<*mut PanelFlags>().write(Box::into_raw(Box::new(flags)));
                let obj: *mut AnyObject = msg_send![
                    raw,
                    initWithContentRect: rect,
                    styleMask: style,
                    backing: NSBackingStoreType::Buffered,
                    defer: objc_bool(false),
                ];
                obj.cast::<Self>()
            };
            // SAFETY: `inited` is null or `+1` retained per the `init` method family.
            unsafe { Retained::from_retained(inited) }
        }

        pub(super) fn downcast_ref(obj: &AnyObject) -> Option<&Self> {
            // SAFETY: `obj` is a live Objective-C object.
            let ok: BOOL = unsafe { msg_send![obj, isKindOfClass: ptr::from_ref(Self::class_and_offset().0)] };
            if from_objc_bool(ok) {
                // SAFETY: Verified `isKindOfClass:` matched `RuneOverlayPanel`.
                let cast = unsafe { &*ptr::from_ref(obj).cast::<Self>() };
                Some(cast)
            } else {
                None
            }
        }

        #[inline]
        fn try_ivars(&self) -> Option<&PanelFlags> {
            let (_, offset) = Self::class_and_offset();
            // SAFETY: `self` is a live `OverlayPanel` whose `_rune_ivars` is null or `Box<PanelFlags>`.
            unsafe { ptr::from_ref(self).cast::<u8>().offset(offset).cast::<*mut PanelFlags>().read().as_ref() }
        }

        #[inline]
        fn ivars(&self) -> &PanelFlags {
            self.try_ivars().expect("RuneOverlayPanel ivars missing")
        }

        pub(super) fn set_adopted_view(&self, source: &NSWindow, view: &NSView) {
            *self.ivars().source.borrow_mut() = Some(Weak::new(source));
            *self.ivars().view.borrow_mut() = Some(Weak::new(view));
        }

        pub(super) fn clear_adopted_view(&self) {
            self.ivars().source.borrow_mut().take();
            self.ivars().view.borrow_mut().take();
            self.ivars().reattached.set(false);
        }

        pub(super) fn reattach_view(&self) -> bool {
            let Some(ivars) = self.try_ivars() else { return false };
            let view = ivars.view.borrow().as_ref().and_then(Weak::load);
            let Some(view) = view else { return false };
            let panel_win: &NSWindow = self;
            let content_ok = panel_win.content_view().is_some_and(|c| ptr::eq(c.as_ptr(), view.as_ptr()));
            let window_ok = view.window().is_some_and(|w| ptr::eq(w.as_ptr(), panel_win.as_ptr()));
            if content_ok && window_ok { return false; }
            let source = ivars.source.borrow().as_ref().and_then(Weak::load);
            if let Some(source) = source
                && source.content_view().is_some_and(|c| ptr::eq(c.as_ptr(), view.as_ptr()))
            {
                source.set_content_view(None);
            }
            view.remove_from_superview();
            if content_ok { panel_win.set_content_view(None); }
            panel_win.set_content_view(Some(&view));
            if panel_win.is_key_window() { let _ = panel_win.make_first_responder(Some(&*view)); }
            PANEL_REATTACHED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            ivars.reattached.set(true);
            true
        }

        pub(super) fn take_reattached(&self) -> bool { self.ivars().reattached.replace(false) }
    }
}
use overlay_panel::{OverlayPanel, PanelFlags};

fn rune_content_view(window: &winit::window::Window) -> Option<Retained<NSView>> {
    use winit::platform::macos::WindowExtMacOS;
    window.ns_view()
}

fn rune_ns_window(window: &winit::window::Window) -> Option<Retained<NSWindow>> {
    use winit::platform::macos::WindowExtMacOS;
    window.ns_window()
}

/// Whether the user is dragging the window's edge.
pub(crate) fn in_live_resize(window: &winit::window::Window) -> bool {
    rune_ns_window(window).is_some_and(|w| w.in_live_resize())
}

/// Regular (Dock icon and app menu) or accessory (menu-bar only). Called on the main thread.
#[allow(unsafe_code)]
pub(crate) fn set_dock_icon(visible: bool) {
    if !NSThread::is_main_thread() { return; }
    let policy = if visible { NSApplicationActivationPolicy::Regular } else { NSApplicationActivationPolicy::Accessory };
    // SAFETY: `NSThread::is_main_thread()` confirmed main-thread execution above.
    let app = unsafe { NSApplication::shared_application() };
    if visible {
        // TODO(rune-objc): pass `&app` directly once `native_menu::promote_default_menu` migrates.
        // SAFETY: Both `NSApplication` types are align-1 opaque wrappers around `NSApplication *`.
        let objc2_app = unsafe { borrow_cast::<NSApplication, objc2_app_kit::NSApplication>(&*app) };
        crate::native_menu::promote_default_menu(objc2_app);
    }
    let _ = app.set_activation_policy(policy);
}

#[allow(unsafe_code)]
#[link(name = "CoreFoundation", kind = "framework")]
#[allow(clashing_extern_declarations)]
unsafe extern "C-unwind" {
    fn CFRunLoopPerformBlock(
        run_loop: rune_objc::cf::CFRunLoopRef,
        mode: *const std::ffi::c_void,
        block: *const std::ffi::c_void,
    );
}

/// Runs `f` on the main run loop after the current callout returns, in the default mode, as
/// winit queues its own deferred work. Panics are caught and logged under `what`.
#[allow(unsafe_code)]
pub(crate) fn run_later(what: &'static str, f: impl FnOnce() + 'static) {
    // Box the generic closure so `RcBlock::new` stays within Apple's 16-byte block alignment.
    let f = Box::new(Cell::new(Some(f)));
    let block = RcBlock::new(move || {
        if let Some(f) = f.take()
            && std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err()
        {
            eprintln!("rune: {what} panicked");
        }
    });
    // SAFETY: the main run loop is valid for the process, `kCFRunLoopDefaultMode` is a
    // `CFStringRef`, and `CFRunLoopPerformBlock` copies `block`.
    unsafe {
        let run_loop = CFRunLoopGetMain();
        CFRunLoopPerformBlock(run_loop, kCFRunLoopDefaultMode.cast(), block.as_raw());
        CFRunLoopWakeUp(run_loop);
    }
}

/// Rune's content view (`RuneView`). Once a [`Panel`] adopts it, its hosting window is the panel.
// TODO(rune-objc): return `Option<rune_objc::Retained<NSView>>` once all callers migrate.
#[allow(unsafe_code)]
pub(crate) fn content_view(
    window: &winit::window::Window,
) -> Option<objc2::rc::Retained<objc2_app_kit::NSView>> {
    rune_content_view(window).map(|v| {
        // SAFETY: Transfers `+1` ownership between align-1 opaque `NSView` wrappers.
        unsafe { to_objc2_retained(v) }
    })
}

// TODO(rune-objc): return `Option<rune_objc::Retained<NSWindow>>` once all callers migrate.
#[allow(unsafe_code)]
pub(crate) fn ns_window(
    window: &winit::window::Window,
) -> Option<objc2::rc::Retained<objc2_app_kit::NSWindow>> {
    rune_ns_window(window).map(|w| {
        // SAFETY: Transfers `+1` ownership between align-1 opaque `NSWindow` wrappers.
        unsafe { to_objc2_retained(w) }
    })
}

/// Positive AppKit `NSWindow.windowNumber` for `window` (or its adopting `NSPanel`).
pub(crate) fn window_number(window: &winit::window::Window) -> Option<u64> {
    u64::try_from(rune_ns_window(window)?.window_number()).ok().filter(|&n| n > 0)
}

/// Frontmost macOS `NSWindow.windowNumber` that would receive a mouse-down at `local_pt`
/// (top-down points relative to `source`'s content view), via
/// `+[NSWindow windowNumberAtPoint:belowWindowWithWindowNumber:0]`.
#[allow(unsafe_code)]
pub(crate) fn top_window_at_local_point(
    source: &winit::window::Window,
    local_pt: (f64, f64),
) -> crate::window::app_drag::OsTopWindow {
    let Some(ns) = rune_ns_window(source) else {
        return crate::window::app_drag::OsTopWindow::Unsupported;
    };
    let content = ns.content_rect_for_frame_rect(ns.frame());
    let point = NSPoint::new(
        content.origin.x + local_pt.0,
        content.origin.y + content.size.height - local_pt.1,
    );
    // SAFETY: `rune_ns_window` confirmed main-thread execution; returns `NSInteger`.
    let number: NSInteger = unsafe {
        msg_send![class!(NSWindow), windowNumberAtPoint: point, belowWindowWithWindowNumber: 0isize]
    };
    match u64::try_from(number).ok().filter(|&n| n > 0) {
        Some(n) => crate::window::app_drag::OsTopWindow::Window(n),
        None => crate::window::app_drag::OsTopWindow::None,
    }
}

/// Whether `window` is an `NSPanel` instance (an overlay or an ordinary window adopted by
/// `Panel::adopt_window`).
// TODO(rune-objc): take `&rune_objc::AnyObject` once `window/chrome/mac.rs` migrates.
#[allow(unsafe_code)]
pub(crate) fn is_panel_object(window: &objc2::runtime::AnyObject) -> bool {
    // SAFETY: `window` is a live ObjC instance; `isKindOfClass:` returns `BOOL`.
    let panel: BOOL = unsafe {
        msg_send![borrow_cast::<objc2::runtime::AnyObject, AnyObject>(window), isKindOfClass: ptr::from_ref(class!(NSPanel))]
    };
    from_objc_bool(panel)
}

/// Whether `window`'s content view currently lives in an `NSPanel`.
pub(crate) fn is_panel(window: &winit::window::Window) -> bool {
    rune_ns_window(window).is_some_and(|w| w.is_kind_of_class(class!(NSPanel)))
}

/// Whether the caller is currently executing on the AppKit main thread.
pub(crate) fn is_main_thread() -> bool {
    NSThread::is_main_thread()
}

/// Queries `NSWindow.isMiniaturized` directly when called on the AppKit main thread.
///
/// Returns `Some(Some(minimized))` on the main thread when the window has a live `NSWindow`,
/// `Some(None)` on the main thread when the content view is detached from any `NSWindow`, and
/// `None` off the main thread so callers can read the atomic observer cache without blocking on
/// `maybe_wait_on_main`.
pub(crate) fn is_minimized_on_main(window: &winit::window::Window) -> Option<Option<bool>> {
    NSThread::is_main_thread().then(|| rune_ns_window(window).map(|ns| ns.is_miniaturized()))
}

#[allow(unsafe_code)]
fn add_miniaturize_observer(
    center: &NSNotificationCenter,
    name: &NSString,
    object: &AnyObject,
    minimized: bool,
    on_change: &Arc<dyn Fn(bool) + Send + Sync>,
) -> Retained<AnyObject> {
    let cb = Arc::clone(on_change);
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        drop(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb(minimized))));
    });
    // SAFETY: `object` is a live Objective-C object valid during registration; `block` captures
    // only a `Send + Sync` `Arc` callback; the returned token is removed in `Drop`.
    unsafe { center.add_observer_for_name(Some(name), Some(object), None, &block) }
}

/// Per-window AppKit observer keeping an atomic minimized cache synchronized via
/// `NSWindowDidMiniaturizeNotification` and `NSWindowDidDeminiaturizeNotification`.
///
/// Stored on `window::surface::Native` so its tokens unregister before the `NSWindow` drops.
pub(crate) struct MiniaturizeObserver {
    center: Retained<NSNotificationCenter>,
    tokens: [Retained<AnyObject>; 2],
}

impl MiniaturizeObserver {
    /// Installs miniaturize/deminiaturize observers for `window` on the default
    /// `NSNotificationCenter`, invoking `on_change(true)` on miniaturize and `on_change(false)` on
    /// deminiaturize. Returns `None` off the main thread or when `window` has no `NSWindow`.
    pub(crate) fn new(
        window: &winit::window::Window,
        on_change: Arc<dyn Fn(bool) + Send + Sync>,
    ) -> Option<Self> {
        let ns_win = rune_ns_window(window)?;
        let center = NSNotificationCenter::default_center();
        Some(Self::from_center_rune(center, ns_win.as_any_object(), on_change))
    }

    #[allow(unsafe_code)]
    fn from_center_rune(
        center: Retained<NSNotificationCenter>,
        object: &AnyObject,
        on_change: Arc<dyn Fn(bool) + Send + Sync>,
    ) -> Self {
        // SAFETY: AppKit exports immutable, process-lifetime notification name constants.
        let (did_miniaturize, did_deminiaturize) = unsafe {
            (
                NSString::retain_ptr(NSWindowDidMiniaturizeNotification).expect("miniaturize notif"),
                NSString::retain_ptr(NSWindowDidDeminiaturizeNotification).expect("deminiaturize notif"),
            )
        };
        let tokens = [
            add_miniaturize_observer(&center, &did_miniaturize, object, true, &on_change),
            add_miniaturize_observer(&center, &did_deminiaturize, object, false, &on_change),
        ];
        Self { center, tokens }
    }

    /// Registers both observers on an explicit `NSNotificationCenter` (also callable from unit
    /// tests with a local center and dummy `NSObject`).
    // TODO(rune-objc): take `rune_objc` types directly once `window/handle/minimized_tests.rs` migrates.
    #[allow(unsafe_code)]
    pub(crate) fn from_center(
        center: objc2::rc::Retained<objc2_foundation::NSNotificationCenter>,
        object: &objc2::runtime::AnyObject,
        on_change: Arc<dyn Fn(bool) + Send + Sync>,
    ) -> Self {
        // SAFETY: Transfers `+1` `NSNotificationCenter` ownership and borrows live `object` (`+0`).
        let (center, object) = unsafe { (from_objc2_retained(center), borrow_cast(object)) };
        Self::from_center_rune(center, object, on_change)
    }
}

impl Drop for MiniaturizeObserver {
    fn drop(&mut self) {
        for token in &self.tokens {
            self.center.remove_observer(token);
        }
    }
}

/// Whether key-value observing (or another runtime subclass that hides itself from `-class`)
/// sits on `object`. Placing a Rune per-instance subclass above KVO's crashes Foundation when
/// an observer is removed.
// TODO(rune-objc): take `&rune_objc::AnyObject` once `frame/present_time.rs` migrates.
#[allow(unsafe_code)]
pub(crate) unsafe fn kvo_observed(object: &objc2::runtime::AnyObject) -> bool {
    // SAFETY: caller guarantees `object` is a live ObjC instance; `-class` and `object_getClass`
    // return registered `Class` descriptors.
    let (reported, actual) = unsafe {
        let obj = borrow_cast::<objc2::runtime::AnyObject, AnyObject>(object);
        let reported: *const Class = msg_send![obj, class];
        (reported, object_getClass(ptr::from_ref(obj)))
    };
    if actual.is_null() { return false; }
    // SAFETY: `actual` is a non-null registered Objective-C class.
    let name = unsafe { CStr::from_ptr(class_getName(actual)) };
    !ptr::eq(reported, actual) || name.to_bytes().starts_with(b"NSKVONotifying_")
}

/// Whether any class in `object`'s runtime superclass chain starts with `prefix`.
// TODO(rune-objc): take `&rune_objc::AnyObject` once `frame/present_time.rs` migrates.
#[allow(unsafe_code)]
pub(crate) fn has_subclass(object: &objc2::runtime::AnyObject, prefix: &[u8]) -> bool {
    // SAFETY: `object` is a live Objective-C instance.
    let mut cls = unsafe { object_getClass(ptr::from_ref(object).cast::<AnyObject>()) };
    while !cls.is_null() {
        // SAFETY: `cls` is a non-null registered Objective-C class.
        let name = unsafe { CStr::from_ptr(class_getName(cls)) };
        if name.to_bytes().starts_with(prefix) { return true; }
        // SAFETY: `cls` is a non-null registered Objective-C class.
        cls = unsafe { class_getSuperclass(cls) };
    }
    false
}

pub(crate) fn configure_window(window: &winit::window::Window, options: &crate::MacWindowOptions, wide_color: bool) {
    if let Some(window) = rune_ns_window(window) { configure_native(&window, options, wide_color); }
}

const _: () = {
    use crate::window::spec::{
        LAUNCHER_PANEL_COLLECTION_BEHAVIOR, MAC_COLLECTION_CAN_JOIN_ALL_APPLICATIONS,
        MAC_COLLECTION_CAN_JOIN_ALL_SPACES, MAC_COLLECTION_FULL_SCREEN_AUXILIARY,
        MAC_COLLECTION_IGNORES_CYCLE, MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE,
        MAC_COLLECTION_STATIONARY, OVERLAY_PANEL_COLLECTION_BEHAVIOR,
    };
    use NSWindowCollectionBehavior as B;
    assert!(B::CanJoinAllSpaces.0 == MAC_COLLECTION_CAN_JOIN_ALL_SPACES);
    assert!(B::MoveToActiveSpace.0 == MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE);
    assert!(B::Stationary.0 == MAC_COLLECTION_STATIONARY);
    assert!(B::IgnoresCycle.0 == MAC_COLLECTION_IGNORES_CYCLE);
    assert!(B::FullScreenAuxiliary.0 == MAC_COLLECTION_FULL_SCREEN_AUXILIARY);
    assert!(B::CanJoinAllApplications.0 == MAC_COLLECTION_CAN_JOIN_ALL_APPLICATIONS);
    assert!(
        OVERLAY_PANEL_COLLECTION_BEHAVIOR
            == (B::CanJoinAllSpaces.0 | B::Stationary.0 | B::IgnoresCycle.0 | B::FullScreenAuxiliary.0 | B::CanJoinAllApplications.0)
    );
    assert!(
        LAUNCHER_PANEL_COLLECTION_BEHAVIOR
            == (B::MoveToActiveSpace.0 | B::Stationary.0 | B::IgnoresCycle.0 | B::FullScreenAuxiliary.0 | B::CanJoinAllApplications.0)
    );
};

#[allow(unsafe_code)]
fn configure_native(window: &NSWindow, options: &crate::MacWindowOptions, wide_color: bool) {
    if let Some(shadow) = options.shadow { window.set_has_shadow(shadow); }
    if let Some(level) = options.level { window.set_level(level); }
    // TODO(rune-objc): pass `window` directly once `surface.rs`, `document.rs`, and `tabbing.rs` drop shims.
    // SAFETY: Both `NSWindow` types are align-1 opaque wrappers around `NSWindow *`.
    let objc2_win = unsafe { borrow_cast::<NSWindow, objc2_app_kit::NSWindow>(window) };
    apply_window_color_space(objc2_win, options.color_space, wide_color);
    // AppKit saves nothing of a window it could not restore (`launch::ignore_saved_windows`).
    if launch::ignores_saved_windows() {
        // SAFETY: every caller runs on the AppKit main thread.
        unsafe { let (): () = msg_send![window, setRestorable: objc_bool(false)]; }
    }
    if let Some(bits) = options.window_collection_behavior() {
        window.set_collection_behavior(NSWindowCollectionBehavior(bits));
    }
    if let Some(exclude) = options.exclude_from_capture { set_sharing_rune(window, exclude); }
    if let Some(path) = options.represented_file.as_deref() {
        document::apply_represented_file(objc2_win, Some(path), options.title_from_file, None);
    }
    if options.document_edited { document::apply_document_edited(objc2_win, true); }
    tabbing::apply_options(objc2_win, options);
}

/// `sharingType` none keeps the window out of captures; read-only lets recorders see it.
fn set_sharing_rune(window: &NSWindow, exclude: bool) {
    window.set_sharing_type(if exclude { NSWindowSharingType::None } else { NSWindowSharingType::ReadOnly });
}

// TODO(rune-objc): take `&rune_objc::app_kit::NSWindow` once `presentation.rs` drops its cast.
#[allow(unsafe_code)]
fn set_sharing(window: &objc2_app_kit::NSWindow, exclude: bool) {
    // SAFETY: Both `NSWindow` types are align-1 opaque wrappers around `NSWindow *`.
    let window = unsafe { borrow_cast(window) };
    set_sharing_rune(window, exclude);
}

/// Sets or clears capture exclusion on an ordinary macOS window.
pub(crate) fn set_exclude_from_capture(window: &winit::window::Window, exclude: bool) {
    if let Some(window) = rune_ns_window(window) { set_sharing_rune(&window, exclude); }
}

/// Orders a window front without making it key or activating the app.
pub(crate) fn show_without_focus(window: &winit::window::Window) {
    use winit::platform::macos::WindowExtMacOS;
    window.cancel_pending_hide();
    if let Some(w) = rune_ns_window(window) { w.order_front_regardless(); }
}

/// Orders an initially hidden window front after deferred setup (such as
/// `MacWindowOptions::restorable_state`), matching winit's `create_window` ordering.
pub(crate) fn order_front(window: &winit::window::Window, focus: bool) {
    use winit::platform::macos::WindowExtMacOS;
    window.cancel_pending_hide();
    let Some(w) = rune_ns_window(window) else { return };
    if focus { w.make_key_and_order_front(None); } else { w.order_front(None); }
}

/// Whether `window`'s native `NSWindow` (or adopting `NSPanel`) is currently ordered on screen.
pub(crate) fn is_visible(window: &winit::window::Window) -> bool {
    rune_ns_window(window).is_some_and(|w| w.is_visible())
}

/// Sets `NSWindow.alphaValue` on `window` (or its adopting `NSPanel`). Returns `false` when
/// `window` has no native `NSWindow`.
pub(crate) fn set_alpha(window: &winit::window::Window, alpha: f64) -> bool {
    let Some(w) = rune_ns_window(window) else { return false };
    w.set_alpha_value(alpha);
    true
}

/// Brings a visible `window` in front of this app's other windows without activating it or
/// stealing keyboard focus (`-[NSWindow orderFront:]`).
pub(crate) fn raise_without_focus(window: &winit::window::Window) -> bool {
    let Some(w) = rune_ns_window(window) else { return false };
    if !w.is_visible() { return false; }
    w.order_front(None);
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
    // TODO(rune-objc): switch these three fields to `rune_objc::Retained` once `pointer.rs` and
    // `presentation.rs` drop their `objc2` field adapters.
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
    #[allow(unsafe_code)]
    #[inline]
    fn panel_ref(&self) -> &NSPanel {
        // SAFETY: Both `NSPanel` types are align-1 opaque wrappers around `NSPanel *`.
        unsafe { borrow_cast(&*self.panel) }
    }

    #[allow(unsafe_code)]
    #[inline]
    fn window_ref(&self) -> &NSWindow {
        // SAFETY: Both `NSWindow` types are align-1 opaque wrappers around `NSWindow *`.
        unsafe { borrow_cast(&*self.window) }
    }

    #[allow(unsafe_code)]
    #[inline]
    fn view_ref(&self) -> &NSView {
        // SAFETY: Both `NSView` types are align-1 opaque wrappers around `NSView *`.
        unsafe { borrow_cast(&*self.view) }
    }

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
        configure_native(panel.panel_ref(), &native, wide_color);
        Some(panel)
    }

    #[allow(unsafe_code)]
    #[allow(clippy::too_many_arguments)]
    fn adopt_kind(window: &winit::window::Window, at: crate::overlay::Placement, interactive: bool, options: &OverlayOptions, pointer_edge: crate::PointerEdgePolicy, color_space: crate::MacColorSpace, wide_color: bool, wake: Option<crate::Waker>, ordinary: bool, collection_behavior: usize) -> Option<Panel> {
        use winit::platform::macos::WindowExtMacOS;
        if !NSThread::is_main_thread() { return None; }
        let view = window.ns_view()?;
        let ns_window = window.source_ns_window()?;
        let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(at.size.0 as f64, at.size.1 as f64));
        let presence = Rc::new(Cell::new(Presence::new(options.exclude_from_capture)));
        let style = if ordinary { ns_window.style_mask() } else { NSWindowStyleMask::Borderless };
        let panel_typed = OverlayPanel::new(
            rect,
            style | NSWindowStyleMask::NonactivatingPanel,
            PanelFlags {
                keys: options.keys.takes_keys(),
                presence: presence.clone(),
                constrain: ordinary,
                view: RefCell::new(None),
                source: RefCell::new(None),
                reattached: Cell::new(false),
            },
        )?;
        // SAFETY: `OverlayPanel` subclasses `NSPanel`.
        let panel: Retained<NSPanel> = unsafe { panel_typed.cast::<NSPanel>() };
        // SAFETY: `panel` is a live retained `NSPanel` configured on the AppKit main thread.
        unsafe { panel.set_released_when_closed(false) };
        panel.set_floating_panel(true);
        panel.set_becomes_key_only_if_needed(options.keys == KeyPolicy::None);
        panel.set_hides_on_deactivate(false);
        panel.set_background_color(Some(&NSColor::clear_color()));
        panel.set_collection_behavior(NSWindowCollectionBehavior(
            crate::window::spec::sanitize_collection_behavior(collection_behavior),
        ));
        let native = overlay_panel_native_options(options.level, color_space);
        configure_native(&panel, &native, wide_color);
        if ordinary {
            panel.set_title(&ns_window.title());
            // SAFETY: `ns_window` is a live `NSWindow` on the main thread.
            let (title_vis, tb_trans, has_shadow, min_sz, max_sz): (
                NSWindowTitleVisibility, BOOL, BOOL, NSSize, NSSize,
            ) = unsafe {
                (
                    msg_send![&*ns_window, titleVisibility],
                    msg_send![&*ns_window, titlebarAppearsTransparent],
                    msg_send![&*ns_window, hasShadow],
                    msg_send![&*ns_window, contentMinSize],
                    msg_send![&*ns_window, contentMaxSize],
                )
            };
            panel.set_title_visibility(title_vis);
            panel.set_titlebar_appears_transparent(from_objc_bool(tb_trans));
            panel.set_level(3);
            panel.set_has_shadow(from_objc_bool(has_shadow));
            panel.set_content_min_size(min_sz);
            panel.set_content_max_size(max_sz);
            panel.set_frame(ns_window.frame(), false);
        }
        panel.set_opaque(false);
        panel.set_ignores_mouse_events(options.input.resolved(interactive) != OverlayInput::All);
        panel.set_accepts_mouse_moved_events(true);
        if options.prewarm {
            panel.set_alpha_value(0.0);
            panel.set_ignores_mouse_events(true);
            panel.set_animation_behavior(NSWindowAnimationBehavior::None);
        }
        // defer:NO creates the WindowServer identity while hidden. Never publish a sentinel
        // (-1/0) cast to CGWindowID as a successful native creation.
        if panel.window_number() <= 0 { return None; }
        ns_window.set_content_view(None);
        panel.set_content_view(Some(&view));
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
            panel.set_content_view(None);
            ns_window.set_content_view(Some(&view));
            return None;
        }
        if let Some(overlay) = OverlayPanel::downcast_ref(panel.as_any_object()) {
            overlay.set_adopted_view(&ns_window, &view);
        }
        // SAFETY: Forwarding the source window's existing delegate to `panel` on the main thread.
        unsafe { panel.set_delegate(ns_window.delegate().as_deref()) };
        // SAFETY: Transfers `+1` ownership of `panel`, `ns_window`, and `view` into `Panel`.
        let (panel, window, view) = unsafe {
            (to_objc2_retained(panel), to_objc2_retained(ns_window), to_objc2_retained(view))
        };
        Some(Panel { monitors: RefCell::new(None), pointer, options: options.clone(), follow_mode: Cell::new(follow_mode), presence, wake, ordinary, panel, window, view })
    }

    pub fn place_sized(&self, at: crate::overlay::Placement, options: &OverlayOptions, sizing: crate::ContentSizing, policy: crate::PointerEdgePolicy) {
        let Some((rect, sid)) = overlay_rect_on_sized_with(at, options, self.pinned_or_panel_screen(), sizing, false, policy) else { return };
        self.record_pinned_screen(sid);
        if self.panel_ref().frame() != rect {
            self.window_ref().set_frame(rect, false);
            self.panel_ref().set_frame(rect, true);
            if self.presence.get().visible() { self.pointer.observe(&self.panel, self.wake.as_ref()); }
        }
    }

    pub fn screen_area(&self, _at: crate::overlay::Placement, options: &OverlayOptions) -> Option<(f32, f32)> {
        geometry::overlay_screen_area_on(options, self.pinned_or_panel_screen())
    }

    /// Resizes the panel in place, keeping its top-left corner fixed (for a user-dragged overlay).
    pub fn resize(&self, size: (f32, f32)) {
        let mut rect = self.panel_ref().frame();
        let next = NSSize::new(f64::from(size.0), f64::from(size.1));
        if rect.size == next { return; }
        rect.origin.y += rect.size.height - next.height;
        rect.size = next;
        self.window_ref().set_frame(rect, false);
        self.panel_ref().set_frame(rect, true);
        if self.presence.get().visible() { self.pointer.observe(&self.panel, self.wake.as_ref()); }
    }

    /// Starts an interactive AppKit window drag on this panel from the current mouse-down event.
    pub fn drag_window(&self) -> bool { self.try_drag_window().unwrap_or(false) }

    /// Like [`Self::drag_window`], returning `None` when no main thread or current event is
    /// available to start the drag, or `Some(moved)` after `performWindowDragWithEvent:` ends.
    #[allow(unsafe_code)]
    pub(crate) fn try_drag_window(&self) -> Option<bool> {
        if !NSThread::is_main_thread() { return None; }
        // SAFETY: `NSThread::is_main_thread()` confirmed main-thread execution above.
        let app = unsafe { NSApplication::shared_application() };
        let event = app.current_event()?;
        let panel = self.panel_ref();
        let before = panel.frame();
        // SAFETY: `panel` and `event` are live AppKit objects on the main thread.
        unsafe { let (): () = msg_send![panel, performWindowDragWithEvent: event.as_ptr()]; }
        let after = panel.frame();
        let moved = after != before;
        if moved && !self.ordinary { self.window_ref().set_frame(after, false); }
        Some(moved)
    }

    // TODO(rune-objc): return `Option<rune_objc::NSRect>` once `overlay/geometry.rs` migrates.
    pub fn rect(&self, at: crate::overlay::Placement, options: &OverlayOptions) -> Option<objc2_foundation::NSRect> {
        overlay_rect_on(at, options, self.panel_ref().screen().map(|s| rune_screen_id(&s)))
    }

    /// Reattaches winit's view if something outside Rune took it from the panel, here or in
    /// `sendEvent:`.
    fn keep_view(&self) {
        if let Some(overlay) = OverlayPanel::downcast_ref(self.panel_ref().as_any_object()) {
            if overlay.reattach_view() { eprintln!("rune: panel lost its view; reattached"); }
            if overlay.take_reattached() { self.pointer.view_lost(); }
        }
    }

    /// Whether none of the panel is on screen: covered, or its displays asleep.
    pub fn occluded(&self) -> bool { occlusion_hidden(&self.panel) }

    /// The panel's AppKit window level (`NSWindow.Level`), changeable while shown.
    pub fn set_level(&self, level: isize) { self.panel_ref().set_level(level); }

    /// Applies `scheme` to this panel's `NSWindow.appearance`.
    pub fn set_color_scheme(&self, scheme: crate::ColorScheme) {
        appearance::set_window_appearance(self.panel_ref(), scheme);
    }

    /// Applies ordered content size-limit updates (`NSWindow.contentMinSize` and
    /// `NSWindow.contentMaxSize`) to this adopted panel.
    pub fn set_size_limits(&self, ops: &[crate::window::spec::SizeLimitOp]) {
        for &op in ops {
            match op {
                crate::window::spec::SizeLimitOp::Min((w, h)) => {
                    self.panel_ref().set_content_min_size(NSSize::new(f64::from(w), f64::from(h)));
                }
                crate::window::spec::SizeLimitOp::Max(max) => {
                    let size = max.map_or(
                        NSSize::new(f64::from(f32::MAX), f64::from(f32::MAX)),
                        |(w, h)| NSSize::new(f64::from(w), f64::from(h)),
                    );
                    self.panel_ref().set_content_max_size(size);
                }
            }
        }
    }

    /// The moved view, for a new wgpu surface.
    pub fn raw_handles(&self) -> (winit::raw_window_handle::RawDisplayHandle, winit::raw_window_handle::RawWindowHandle) {
        use winit::raw_window_handle::{AppKitDisplayHandle, AppKitWindowHandle, RawDisplayHandle, RawWindowHandle};
        let view = NonNull::from(self.view_ref()).cast();
        (RawDisplayHandle::AppKit(AppKitDisplayHandle::new()), RawWindowHandle::AppKit(AppKitWindowHandle::new(view)))
    }

    pub fn window_number(&self) -> u32 { self.panel_ref().window_number() as u32 }
    pub fn capture_exclusion(&self) -> OverlaySupport {
        if self.presence.get().requested() { OverlaySupport::Requested } else { OverlaySupport::Unknown }
    }
    pub fn request_keys(&self) {
        if self.options.keys.takes_keys() {
            let panel = self.panel_ref();
            let _ = panel.make_first_responder(Some(self.view_ref()));
            panel.make_key_window();
        }
    }
    pub fn is_key(&self) -> bool { self.panel_ref().is_key_window() }
}

#[allow(unsafe_code)]
impl Drop for Panel {
    fn drop(&mut self) {
        self.monitors.get_mut().take();
        if let Some(overlay) = OverlayPanel::downcast_ref(self.panel_ref().as_any_object()) {
            overlay.clear_adopted_view();
        }
        // SAFETY: Clearing weak delegate reference on the main thread during panel teardown.
        unsafe { self.panel_ref().set_delegate(None) };
        winit::platform::macos::detach_panel(self.window_ref());
        self.panel_ref().order_out(None);
        self.panel_ref().set_content_view(None);
        self.window_ref().set_content_view(Some(self.view_ref()));
    }
}

#[cfg(test)]
#[allow(unsafe_code)]
pub(crate) mod test_pasteboard {
    use rune_objc::app_kit::{NSPasteboard, NSPasteboardItem};
    use rune_objc::foundation::NSArray;
    use rune_objc::{NSString, Retained, class, msg_send};

    /// A private named pasteboard, released globally when dropped.
    // TODO(rune-objc): hold `rune_objc::Retained<NSPasteboard>` once `drop_tests.rs` and
    // `services_tests.rs` drop their `objc2` `Board` wrappers.
    pub(crate) struct Board(objc2::rc::Retained<objc2_app_kit::NSPasteboard>);

    impl Drop for Board {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a private named pasteboard created via `pasteboardWithName:` and
            // released once on drop.
            unsafe {
                let pb = super::borrow_cast::<objc2_app_kit::NSPasteboard, NSPasteboard>(&*self.0);
                let (): () = msg_send![pb, releaseGlobally];
            }
        }
    }

    impl std::ops::Deref for Board {
        type Target = objc2_app_kit::NSPasteboard;
        fn deref(&self) -> &objc2_app_kit::NSPasteboard { &self.0 }
    }

    fn create_rune() -> Option<Retained<NSPasteboard>> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = NSString::from_str(&format!("dev.rune.test.{}.{n}", std::process::id()));
        // SAFETY: `+[NSPasteboard pasteboardWithName:]` takes an `NSString *` and returns a `+0`
        // autoreleased or null `NSPasteboard *`.
        let raw: *mut NSPasteboard =
            unsafe { msg_send![class!(NSPasteboard), pasteboardWithName: name.as_objc_ptr()] };
        // SAFETY: Retains the `+0` `NSPasteboard *` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    fn create_board() -> Option<Board> {
        create_rune().map(|pb| {
            // SAFETY: Transfers `+1` ownership between align-1 opaque `NSPasteboard` wrappers.
            let pb = unsafe { super::to_objc2_retained(pb) };
            Board(pb)
        })
    }

    /// Whether this session has a pasteboard server.
    pub(crate) fn available() -> bool {
        static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *AVAILABLE.get_or_init(|| {
            let probe = std::panic::catch_unwind(|| {
                let Some(guard) = create_board() else { return false };
                // SAFETY: Both `NSPasteboard` types are align-1 opaque wrappers.
                let pb = unsafe { super::borrow_cast::<objc2_app_kit::NSPasteboard, NSPasteboard>(&*guard) };
                pb.clear_contents();
                let item = NSPasteboardItem::new();
                let kind = NSString::from_str("public.utf8-plain-text");
                if !item.set_string_for_type(&NSString::from_str("probe"), &kind) {
                    return false;
                }
                let ptrs = [item.as_objc_ptr().cast_const()];
                // SAFETY: `item` stays alive across `NSArray::from_ptrs` and implements `NSPasteboardWriting`.
                let wrote = unsafe { pb.write_objects(&NSArray::from_ptrs(&ptrs)) };
                wrote && pb.string_for_type(&kind).is_some_and(|s| s.to_string_utf8() == "probe")
            });
            let ok = probe.unwrap_or(false);
            if !ok { eprintln!("macos: no pasteboard in this session (headless?); skipping pasteboard round-trip tests"); }
            ok
        })
    }

    /// A private named pasteboard unique to this call, or `None` without a pasteboard server.
    pub(crate) fn unique() -> Option<Board> {
        if !available() { return None; }
        create_board()
    }
}
