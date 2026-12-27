//! Core Animation `CAMetalLayer` lookup and sublayer KVO synchronization for Apple surfaces.
//!
//! Replaces `raw-window-metal` directly over `rune_objc`.
//! If a supplied `CALayer` or view's root layer is already a `CAMetalLayer`, it is retained and
//! returned as-is; otherwise a `RuneMetalObserverLayer` (`CAMetalLayer` subclass) is inserted as a
//! sublayer and keeps its `contentsScale` and `frame` synchronized with the root layer's
//! `contentsScale` and `bounds` via Key-Value Observing.

#![allow(unsafe_code)]

use std::ffi::{CStr, c_void};
use std::mem;
use std::ptr::{self, NonNull};
use std::sync::OnceLock;

use rune_objc::foundation::{
    NSDictionary, NSKeyValueChangeNewKey, NSKeyValueObservingOptions, NSNumber, NSObject, NSThread,
    NSValue,
};
use rune_objc::quartz_core::{CALayer, CAMetalLayer};
use rune_objc::{
    AnyObject, Class, Imp, NSString, Retained, Sel, Weak, YES, class, ivar_ptr_mut, lookup_class,
    msg_send, msg_send_super, register_once, sel,
};

const IVAR_ROOT_LAYER: &CStr = c"_runeRootLayer";
static OBSERVER_CLASS: OnceLock<&'static Class> = OnceLock::new();

fn observer_class() -> &'static Class {
    register_once(
        &OBSERVER_CLASS,
        class!(CAMetalLayer),
        c"RuneMetalObserverLayer",
        |b| {
            // SAFETY: `^v` is the Objective-C type encoding for `*mut c_void` holding a boxed
            // `Weak<CALayer>` (zero-initialized to null on `alloc`, including copies such as
            // Core Animation presentation layers).
            assert!(unsafe { b.add_ivar::<*mut Weak<CALayer>>(IVAR_ROOT_LAYER, c"^v") });

            // SAFETY: `observer_observe_value` matches
            // `void (*)(id, SEL, NSString *, id, NSDictionary *, void *)`.
            let observe_imp = unsafe {
                mem::transmute::<
                    unsafe extern "C-unwind" fn(
                        *mut AnyObject,
                        Sel,
                        *const AnyObject,
                        *mut AnyObject,
                        *const AnyObject,
                        *mut c_void,
                    ),
                    Imp,
                >(observer_observe_value)
            };
            // SAFETY: `observer_dealloc` matches `void (*)(id, SEL)`.
            let dealloc_imp = unsafe {
                mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel), Imp>(
                    observer_dealloc,
                )
            };

            // SAFETY: Objective-C type encodings match the registered IMP signatures above.
            unsafe {
                assert!(b.add_method(
                    sel!(observeValueForKeyPath:ofObject:change:context:),
                    observe_imp,
                    c"v@:@@@^v",
                ));
                assert!(b.add_method(sel!(dealloc), dealloc_imp, c"v@:"));
            }
        },
    )
}

fn kvo_context() -> *mut c_void {
    ptr::from_ref::<Class>(observer_class())
        .cast_mut()
        .cast::<c_void>()
}

unsafe extern "C-unwind" fn observer_dealloc(this: *mut AnyObject, _cmd: Sel) {
    // SAFETY: `this` is a `RuneMetalObserverLayer` instance carrying `IVAR_ROOT_LAYER`.
    if let Some(slot) = unsafe { ivar_ptr_mut::<*mut Weak<CALayer>>(this, IVAR_ROOT_LAYER) } {
        // SAFETY: `slot` is valid writable ivar storage for `this`.
        let weak_ptr = unsafe { ptr::replace(slot, ptr::null_mut()) };
        if !weak_ptr.is_null() {
            // SAFETY: `weak_ptr` was created by `Box::into_raw` in `new_observer_layer`.
            let weak = unsafe { Box::from_raw(weak_ptr) };
            if let Some(root_layer) = weak.load() {
                // SAFETY: `CALayer` is an `NSObject` subclass; both key paths were registered
                // with `kvo_context()` in `new_observer_layer`, and `root_layer` is strongly
                // retained across both removals.
                unsafe {
                    let root_obj = &*root_layer.as_ptr().cast::<NSObject>();
                    let observer = &*this;
                    let ctx = kvo_context();
                    root_obj.remove_observer_for_key_path_context(
                        observer,
                        &NSString::from_str("contentsScale"),
                        ctx,
                    );
                    root_obj.remove_observer_for_key_path_context(
                        observer,
                        &NSString::from_str("bounds"),
                        ctx,
                    );
                }
            }
        }
    }
    // SAFETY: forwarding `-dealloc` to superclass `CAMetalLayer`.
    unsafe {
        let (): () = msg_send_super![this, ptr::from_ref(class!(CAMetalLayer)), dealloc];
    }
}

unsafe extern "C-unwind" fn observer_observe_value(
    this: *mut AnyObject,
    _cmd: Sel,
    key_path: *const AnyObject,
    object: *mut AnyObject,
    change: *const AnyObject,
    context: *mut c_void,
) {
    if context != kvo_context() {
        // SAFETY: forwarding an unrecognized KVO context to `super` with the exact ABI.
        unsafe {
            let (): () = msg_send_super![
                this,
                ptr::from_ref(class!(CAMetalLayer)),
                observeValueForKeyPath: key_path,
                ofObject: object,
                change: change,
                context: context,
            ];
        }
        return;
    }

    assert!(!change.is_null(), "KVO callback missing change dictionary");
    // SAFETY: Foundation guarantees `change` is a live `NSDictionary *` when non-null, and
    // `NSKeyValueChangeNewKey` is an immutable Foundation constant.
    let new = unsafe {
        let dict = &*change.cast::<NSDictionary>();
        dict.object_for_key(NSKeyValueChangeNewKey)
    }
    .expect("KVO change dictionary missing NSKeyValueChangeNewKey");

    let key = (!key_path.is_null()).then(|| {
        // SAFETY: Foundation passes a live `NSString *` key path when non-null.
        unsafe { NSString::read_ptr(key_path) }
    });
    // SAFETY: `this` is a live `RuneMetalObserverLayer` (subclass of `CAMetalLayer`).
    let layer = unsafe { &*this.cast::<CAMetalLayer>() };

    match key.as_deref() {
        Some("contentsScale") => {
            assert!(
                super::super::is_kind_of_class(&new, class!(NSNumber)),
                "contentsScale KVO value was not an NSNumber"
            );
            // SAFETY: verified above that `new` is an `NSNumber`.
            let num = unsafe { &*new.as_ptr().cast::<NSNumber>() };
            layer.set_contents_scale(num.cgfloat_value());
        }
        Some("bounds") => {
            assert!(
                super::super::is_kind_of_class(&new, class!(NSValue)),
                "bounds KVO value was not an NSValue"
            );
            // SAFETY: verified above that `new` is an `NSValue`.
            let val = unsafe { &*new.as_ptr().cast::<NSValue>() };
            let bounds = val
                .get_rect()
                .expect("bounds KVO NSValue did not hold a CGRect");
            layer.set_frame(bounds);
        }
        other => panic!("unknown observed keypath {other:?}"),
    }
}

fn new_observer_layer(root_layer: &CALayer) -> Retained<CAMetalLayer> {
    let cls = observer_class();
    // SAFETY: `alloc` returns a `*mut AnyObject` shell, and `init` is `CAMetalLayer`'s
    // designated initializer returning a `+1` retained instance.
    let raw: *mut CAMetalLayer = unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        msg_send![alloc, init]
    };
    // SAFETY: `raw` is `+1` retained per the `init` method family.
    let this = unsafe { Retained::from_retained(raw) }.expect("RuneMetalObserverLayer init failed");

    let weak_ptr = Box::into_raw(Box::new(Weak::new(root_layer)));
    // SAFETY: `this` is a live `RuneMetalObserverLayer` with zero-initialized `IVAR_ROOT_LAYER`.
    unsafe {
        let slot = ivar_ptr_mut::<*mut Weak<CALayer>>(this.as_objc_ptr(), IVAR_ROOT_LAYER)
            .expect("missing _runeRootLayer ivar");
        ptr::write(slot, weak_ptr);
    }

    root_layer.add_sublayer(&this);

    // SAFETY: `observer_dealloc` deregisters both key paths before `this` deallocates, and
    // `Weak<CALayer>` ensures removal is skipped if `root_layer` was deallocated first.
    unsafe {
        let root_obj = &*root_layer.as_ptr().cast::<NSObject>();
        let opts = NSKeyValueObservingOptions::New | NSKeyValueObservingOptions::Initial;
        let ctx = kvo_context();
        root_obj.add_observer_for_key_path(
            this.as_any_object(),
            &NSString::from_str("contentsScale"),
            opts,
            ctx,
        );
        root_obj.add_observer_for_key_path(
            this.as_any_object(),
            &NSString::from_str("bounds"),
            opts,
            ctx,
        );
    }

    this
}

/// Detaches `layer` from its superlayer when it is a Rune-created `RuneMetalObserverLayer`
/// sublayer and the caller is on the main thread, so dropping a `MetalSurface` releases the
/// layer's `CAImageQueue` and last presented drawable instead of leaving it retained by the host
/// view's root `CALayer`.
pub(in crate::metal) fn detach_if_observer(layer: &CAMetalLayer) {
    if NSThread::is_main_thread()
        && let Some(&cls) = OBSERVER_CLASS.get()
        && super::super::is_kind_of_class(layer.as_any_object(), cls)
    {
        layer.remove_from_superlayer();
    }
}

fn from_retained_layer(root_layer: Retained<CALayer>) -> Retained<CAMetalLayer> {
    if super::super::is_kind_of_class(root_layer.as_any_object(), class!(CAMetalLayer)) {
        // SAFETY: verified above that `root_layer` is a `CAMetalLayer` instance.
        unsafe { root_layer.cast::<CAMetalLayer>() }
    } else {
        new_observer_layer(&root_layer)
    }
}

/// Returns `layer_ptr` retained if it is already a `CAMetalLayer`, or attaches a
/// `RuneMetalObserverLayer` sublayer tracking its `contentsScale` and `bounds`.
///
/// # Safety
///
/// `layer_ptr` must point to a valid, live `CALayer`.
pub(in crate::metal) unsafe fn from_ca_layer(layer_ptr: NonNull<c_void>) -> Retained<CAMetalLayer> {
    // SAFETY: caller guarantees `layer_ptr` points to a valid live `CALayer`.
    let root_layer: &CALayer = unsafe { layer_ptr.cast().as_ref() };

    if cfg!(debug_assertions) {
        assert!(
            super::super::is_kind_of_class(root_layer.as_any_object(), class!(CALayer)),
            "pointer was not a valid CALayer"
        );
    }

    if super::super::is_kind_of_class(root_layer.as_any_object(), class!(CAMetalLayer)) {
        // SAFETY: verified above that `root_layer` is a live `CAMetalLayer`.
        unsafe { Retained::retain_raw(layer_ptr.cast::<CAMetalLayer>().as_ptr()) }
            .expect("non-null CAMetalLayer retain returned NULL")
    } else {
        new_observer_layer(root_layer)
    }
}

/// Ensures an AppKit `NSView` is layer-backed and returns its `CAMetalLayer` (or an attached
/// `RuneMetalObserverLayer` sublayer).
///
/// # Panics
///
/// Panics if called off the main thread.
///
/// # Safety
///
/// `ns_view_ptr` must point to a valid, live `NSView`.
pub(in crate::metal) unsafe fn from_ns_view(ns_view_ptr: NonNull<c_void>) -> Retained<CAMetalLayer> {
    assert!(
        NSThread::is_main_thread(),
        "can only access NSView on the main thread"
    );

    // SAFETY: caller guarantees `ns_view_ptr` points to a valid live `NSView` (`NSObject` subclass).
    let ns_view: &NSObject = unsafe { ns_view_ptr.cast().as_ref() };

    if cfg!(debug_assertions) {
        let cls = lookup_class(c"NSView").expect("AppKit NSView class must be loaded");
        assert!(ns_view.is_kind_of_class(cls), "view was not a valid NSView");
    }

    // SAFETY: `-[NSView setWantsLayer:]` takes Objective-C `BOOL` on the main thread.
    unsafe {
        let (): () = msg_send![ns_view, setWantsLayer: YES];
    }
    // SAFETY: `-[NSView layer]` returns an optional borrowed `CALayer *` on the main thread.
    let raw: *mut CALayer = unsafe { msg_send![ns_view, layer] };
    // SAFETY: `raw` is null or a live `CALayer *` retained here.
    let root_layer = unsafe { Retained::retain_raw(raw) }.expect("failed making NSView layer-backed");

    from_retained_layer(root_layer)
}

/// Returns a UIKit `UIView`'s `CAMetalLayer` (or an attached `RuneMetalObserverLayer` sublayer).
///
/// # Panics
///
/// Panics if called off the main thread.
///
/// # Safety
///
/// `ui_view_ptr` must point to a valid, live `UIView`.
pub(in crate::metal) unsafe fn from_ui_view(ui_view_ptr: NonNull<c_void>) -> Retained<CAMetalLayer> {
    assert!(
        NSThread::is_main_thread(),
        "can only access UIView on the main thread"
    );

    // SAFETY: caller guarantees `ui_view_ptr` points to a valid live `UIView` (`NSObject` subclass).
    let ui_view: &NSObject = unsafe { ui_view_ptr.cast().as_ref() };

    if cfg!(debug_assertions) {
        let cls = lookup_class(c"UIView").expect("UIKit UIView class must be loaded");
        assert!(ui_view.is_kind_of_class(cls), "view was not a valid UIView");
    }

    // SAFETY: `-[UIView layer]` returns a non-null borrowed `CALayer *` on the main thread.
    let raw: *mut CALayer = unsafe { msg_send![ui_view, layer] };
    // SAFETY: `raw` is a live `CALayer *` retained here.
    let root_layer = unsafe { Retained::retain_raw(raw) }.expect("UIView.layer returned NULL");

    from_retained_layer(root_layer)
}
