//! The traffic lights at the app's own spot (`Chrome::traffic_lights`).
//!
//! Since macOS 26, AppKit puts the buttons back at (9, 9) and the titlebar container back to
//! its own height whenever it lays the titlebar out again, which it does on its own (a title
//! or appearance change, a zoom), not only on the resizes the shell sees. AppKit also observes
//! the titlebar container with KVO from launch, so Rune hooks `-layout` on each view's own
//! AppKit class (below any `NSKVONotifying_` class) rather than changing the instance's isa:
//! KVO's class stays on top and the hook runs AppKit's `-layout`, then puts the buttons back.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_void};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicUsize, Ordering};

use rune_objc::app_kit::{NSView, NSWindow, NSWindowButton, NSWindowStyleMask};
use rune_objc::runtime::{class_addMethod, class_getName, class_getSuperclass, object_getClass};
use rune_objc::{AnyObject, BOOL, Class, Imp, NSPoint, RcBlock, Retained, Sel, from_objc_bool, msg_send_super, sel};
use rune_core::fx::{FxHashMap, FxHashSet};
use winit::window::Window;

use super::geometry::rune_ns_window;

// TODO(rune-objc): remove once #8459 lands and a11y/macos/app.rs migrates.
#[allow(clashing_extern_declarations)]
#[link(name = "objc", kind = "dylib")]
unsafe extern "C" {
    fn class_getInstanceMethod(class: *const Class, selector: Sel) -> *const c_void;
    fn method_getImplementation(method: *const c_void) -> *const c_void;
    fn method_getTypeEncoding(method: *const c_void) -> *const c_char;
    fn method_setImplementation(method: *const c_void, imp: *const c_void) -> *const c_void;
    fn imp_implementationWithBlock(block: *const c_void) -> *const c_void;
    fn imp_removeBlock(imp: *const c_void) -> BOOL;
}

thread_local! {
    /// Each window's spot, by its `NSWindow` pointer (a trusted internal key, so Fx-hashed), for the
    /// layout hook that runs on every titlebar `-layout`.
    static SPOTS: RefCell<FxHashMap<usize, (f64, f64)>> = RefCell::default();
    /// Set while the hook places, so the frames it sets don't place again.
    static PLACING: Cell<bool> = const { Cell::new(false) };
}

/// Classes whose `-layout` Rune has already hooked, by class pointer.
static HOOKED: Mutex<Option<FxHashSet<usize>>> = Mutex::new(None);

/// Drops its window's spot when the window goes, so a later window at the same address
/// doesn't inherit it.
pub(crate) struct Spot(usize);

impl Spot {
    pub(crate) fn new(window: &Window) -> Spot {
        Spot(rune_ns_window(window).map_or(0, |w| Retained::as_ptr(&w) as usize))
    }
}

impl Drop for Spot {
    fn drop(&mut self) {
        SPOTS.try_with(|s| s.borrow_mut().remove(&self.0)).ok();
    }
}

/// Hides or shows the window's standard traffic-light buttons (`Titlebar::controls`).
/// When hiding, drops any stored placement spot so the `-layout` hook stops repositioning them.
pub(crate) fn set_hidden(window: &Window, hidden: bool) {
    let Some(win) = rune_ns_window(window) else { return };
    if hidden {
        SPOTS.with(|s| s.borrow_mut().remove(&(Retained::as_ptr(&win) as usize)));
    } else if win.style_mask().contains(NSWindowStyleMask::FullScreen) {
        return;
    }
    for button in [NSWindowButton::CloseButton, NSWindowButton::MiniaturizeButton, NSWindowButton::ZoomButton] {
        if let Some(view) = win.standard_window_button(button) {
            view.set_hidden(hidden);
        }
    }
}

/// Electron's `trafficLightPosition`: the titlebar container grows to the buttons' height
/// plus twice `y`, and the buttons sit `x, y` from the top-left at AppKit's own pitch.
pub(crate) fn place(window: &Window, (x, y): (f32, f32)) {
    let Some(win) = rune_ns_window(window) else { return };
    let spot = (f64::from(x), f64::from(y));
    SPOTS.with(|s| s.borrow_mut().insert(Retained::as_ptr(&win) as usize, spot));
    place_in(&win, spot);
}

fn place_in(win: &NSWindow, (x, y): (f64, f64)) {
    if win.style_mask().contains(NSWindowStyleMask::FullScreen) {
        return;
    }
    let buttons = [NSWindowButton::CloseButton, NSWindowButton::MiniaturizeButton, NSWindowButton::ZoomButton]
        .map(|b| win.standard_window_button(b));
    let [Some(close), Some(mini), Some(zoom)] = buttons else { return };
    let Some(parent) = close.superview() else { return };
    let Some(container) = parent.superview() else { return };
    // SAFETY: live views on the main thread.
    unsafe {
        hold(&parent);
        hold(&container);
    }
    if PLACING.with(|p| p.replace(true)) {
        return;
    }
    // A right-to-left app's titlebar lays out from the right (`labels::set_direction`), as AppKit
    // lays out a right-to-left localization's: `x` in from the right edge, Close outermost (on macOS
    // 27 a native window's Close sits at 687-701 of 720 points, against 19-33 left to right). AppKit's
    // own `windowTitlebarLayoutDirection` follows the localization and has no setter, so Rune places
    // them, as it does the spot.
    let rtl = crate::labels::rtl();
    let pitch = (mini.frame().origin.x - close.frame().origin.x).abs();
    let mut frame = container.frame();
    frame.size.height = close.frame().size.height + 2.0 * y;
    frame.origin.y = win.frame().size.height - frame.size.height;
    let width = parent.frame().size.width;
    container.set_frame(frame);
    for (i, b) in [close, mini, zoom].iter().enumerate() {
        let at = x + i as f64 * pitch;
        let at = if rtl { width - at - b.frame().size.width } else { at };
        b.set_frame_origin(NSPoint::new(at, y));
    }
    PLACING.with(|p| p.set(false));
}

/// Puts the buttons back after AppKit's `-layout` ran, when `this` belongs to a window with a spot.
unsafe fn after_layout(this: *mut AnyObject) {
    if this.is_null() || PLACING.try_with(Cell::get).unwrap_or(true) {
        return;
    }
    if SPOTS.try_with(|s| s.borrow().is_empty()).unwrap_or(true) {
        return;
    }
    // SAFETY: `SPOTS` is only populated on the main thread for live titlebar `NSView`s.
    let view = unsafe { &*(this.cast::<NSView>()) };
    let Some(win) = view.window() else { return };
    let Some(spot) = SPOTS.try_with(|s| s.borrow().get(&(Retained::as_ptr(&win) as usize)).copied()).ok().flatten() else { return };
    place_in(&win, spot);
}

/// Returns the runtime class descriptor of `object`, or `None` if null.
fn object_class(object: &AnyObject) -> Option<&'static Class> {
    // SAFETY: `object` is a live ObjC instance; `object_getClass` returns a process-global class.
    unsafe { object_getClass(std::ptr::from_ref(object)).as_ref() }
}

/// Returns the superclass descriptor of `class`, or `None` for root classes.
fn class_superclass(class: &'static Class) -> Option<&'static Class> {
    // SAFETY: `class` is a registered process-global ObjC class.
    unsafe { class_getSuperclass(std::ptr::from_ref(class)).as_ref() }
}

/// Returns the raw NUL-free byte name of `class`.
fn class_name_bytes(class: &'static Class) -> &'static [u8] {
    // SAFETY: `class` is a registered ObjC class whose name is a static NUL-terminated C string.
    unsafe { std::ffi::CStr::from_ptr(class_getName(std::ptr::from_ref(class))) }.to_bytes()
}

/// The view's own class, below any KVO subclass (`NSKVONotifying_`).
fn own_class(object: &AnyObject) -> Option<&'static Class> {
    std::iter::successors(object_class(object), |&c| class_superclass(c))
        .find(|c| !class_name_bytes(c).starts_with(b"NSKVONotifying_"))
}

/// Hooks `-layout` on `view`'s own class once, leaving its isa (and any KVO subclass) intact.
unsafe fn hold(view: &NSView) {
    // SAFETY: `view` is a live `NSView` on the main thread.
    unsafe { hold_object(view.as_any_object()) };
}

/// Hooks `-layout` on `object`'s own class (below any KVO subclass) once per class.
unsafe fn hold_object(object: &AnyObject) {
    let Some(class) = own_class(object) else { return };
    let key = std::ptr::from_ref(class) as usize;
    let mut guard = HOOKED.lock().unwrap_or_else(|e| e.into_inner());
    let hooked = guard.get_or_insert_with(FxHashSet::default);
    if hooked.contains(&key) {
        return;
    }
    let selector = sel!(layout);
    // SAFETY: `class` is a registered ObjC class; `class_getInstanceMethod` returns null or a `Method`.
    let method = unsafe { class_getInstanceMethod(class, selector) };
    if method.is_null() {
        return;
    }
    let parent = class_superclass(class);
    let parent_method = parent.map_or(std::ptr::null(), |p| {
        // SAFETY: `p` is a registered ObjC superclass.
        unsafe { class_getInstanceMethod(p, selector) }
    });
    if method != parent_method {
        // SAFETY: `method` is a non-null `Method` on `class`.
        let initial_imp = unsafe { method_getImplementation(method) } as usize;
        let original = Arc::new(AtomicUsize::new(initial_imp));
        let call = original.clone();
        let block = RcBlock::new(move |this: *mut AnyObject| {
            // SAFETY: `call` holds the original `-(void)layout` IMP replaced on `class`.
            unsafe {
                let imp: unsafe extern "C-unwind" fn(*mut AnyObject, Sel) =
                    std::mem::transmute(call.load(Ordering::Acquire));
                imp(this, sel!(layout));
                after_layout(this);
            }
        });
        // SAFETY: `block` is a valid heap block matching `void (^)(id)`; `HOOKED` serializes install.
        let imp = unsafe { imp_implementationWithBlock(block.as_ptr().cast()) };
        if imp.is_null() {
            return;
        }
        // SAFETY: `method` is valid and `imp` matches `-(void)layout`'s ABI.
        let prev = unsafe { method_setImplementation(method, imp) };
        original.store(prev as usize, Ordering::Release);
        hooked.insert(key);
    } else if let Some(parent) = parent {
        // SAFETY: `method` is a non-null `Method` returning a static type-encoding C string.
        let types = unsafe { method_getTypeEncoding(method) };
        let block = RcBlock::new(move |this: *mut AnyObject| {
            if !this.is_null() {
                // SAFETY: `this` is a live instance of `class` and `parent` implements `-layout`.
                unsafe {
                    let _: () = msg_send_super![this, parent, layout];
                    after_layout(this);
                }
            }
        });
        // SAFETY: `block` is a valid heap block matching `void (^)(id)`.
        let imp = unsafe { imp_implementationWithBlock(block.as_ptr().cast()) };
        if imp.is_null() {
            return;
        }
        // SAFETY: `imp` is a valid `-(void)layout` trampoline returned by `imp_implementationWithBlock`.
        let imp_fn: Imp = unsafe { std::mem::transmute(imp) };
        // SAFETY: `class` is a registered ObjC class, `HOOKED` serializes installation, and `types`
        // is `method`'s own encoding.
        let added: BOOL = unsafe {
            class_addMethod(std::ptr::from_ref(class).cast_mut(), selector, imp_fn, types)
        };
        if from_objc_bool(added) {
            hooked.insert(key);
        } else {
            // SAFETY: `imp` was created by `imp_implementationWithBlock` and was not installed.
            unsafe {
                let _ = imp_removeBlock(imp);
            }
        }
    }
}

#[cfg(test)]
#[path = "traffic_lights_tests.rs"]
mod tests;
