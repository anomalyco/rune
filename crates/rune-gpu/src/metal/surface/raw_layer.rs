//! Core Animation `CAMetalLayer` lookup and sublayer KVO synchronization for Apple surfaces.
//!
//! Replaces `raw-window-metal` directly over `objc2`, `objc2-foundation`, and `objc2-quartz-core`.
//! If a supplied `CALayer` or view's root layer is already a `CAMetalLayer`, it is retained and
//! returned as-is; otherwise an [`ObserverLayer`] (`CAMetalLayer` subclass) is inserted as a
//! sublayer and keeps its `contentsScale` and `frame` synchronized with the root layer's
//! `contentsScale` and `bounds` via Key-Value Observing.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr::{self, NonNull};

use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{
    AllocAnyThread, ClassType, DefinedClass, MainThreadMarker, Message, define_class, msg_send,
};
use objc2_foundation::{
    NSDictionary, NSKeyValueChangeKey, NSKeyValueChangeNewKey, NSKeyValueObservingOptions,
    NSNumber, NSObject, NSObjectNSKeyValueObserverRegistration, NSObjectProtocol, NSString,
    NSValue, ns_string,
};
use objc2_quartz_core::{CALayer, CAMetalLayer};

define_class!(
    /// `CAMetalLayer` subclass inserted under a non-Metal root `CALayer` to mirror its
    /// `contentsScale` and `bounds` via KVO without replacing the view's root layer.
    //
    // SAFETY:
    // - `CAMetalLayer` supports Objective-C subclassing with no special requirements.
    // - `Drop` deregisters KVO observers without retaining `self` or invoking overridden methods.
    #[unsafe(super(CAMetalLayer))]
    #[name = "RuneMetalObserverLayer"]
    #[ivars = Weak<CALayer>]
    struct ObserverLayer;

    // SAFETY: signature matches `-[NSObject observeValueForKeyPath:ofObject:change:context:]`.
    impl ObserverLayer {
        #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
        fn _observe_value(
            &self,
            key_path: Option<&NSString>,
            object: Option<&AnyObject>,
            change: Option<&NSDictionary<NSKeyValueChangeKey, AnyObject>>,
            context: *mut c_void,
        ) {
            self.observe_value(key_path, object, change, context);
        }
    }
);

impl Drop for ObserverLayer {
    fn drop(&mut self) {
        if let Some(root_layer) = self.ivars().load() {
            // SAFETY: `self` was registered as an observer for both key paths in `ObserverLayer::new`
            // and `root_layer` is strongly retained for the duration of both removals.
            unsafe {
                root_layer.removeObserver_forKeyPath(self, ns_string!("contentsScale"));
                root_layer.removeObserver_forKeyPath(self, ns_string!("bounds"));
            }
        }
    }
}

impl ObserverLayer {
    fn context() -> *mut c_void {
        ptr::from_ref::<AnyClass>(Self::class())
            .cast_mut()
            .cast::<c_void>()
    }

    fn new(root_layer: &CALayer) -> Retained<Self> {
        let this = Self::alloc().set_ivars(Weak::new(root_layer));
        // SAFETY: `-[CAMetalLayer init]` is the designated initializer for `CAMetalLayer`.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };

        root_layer.addSublayer(&this);

        // SAFETY: `ObserverLayer::drop` deregisters both key paths before `this` deallocates, and
        // `Weak<CALayer>` ensures removal is skipped if `root_layer` was deallocated first.
        unsafe {
            root_layer.addObserver_forKeyPath_options_context(
                &this,
                ns_string!("contentsScale"),
                NSKeyValueObservingOptions::New | NSKeyValueObservingOptions::Initial,
                Self::context(),
            );
            root_layer.addObserver_forKeyPath_options_context(
                &this,
                ns_string!("bounds"),
                NSKeyValueObservingOptions::New | NSKeyValueObservingOptions::Initial,
                Self::context(),
            );
        }

        this
    }

    fn observe_value(
        &self,
        key_path: Option<&NSString>,
        object: Option<&AnyObject>,
        change: Option<&NSDictionary<NSKeyValueChangeKey, AnyObject>>,
        context: *mut c_void,
    ) {
        if context != Self::context() {
            // SAFETY: forwarding an unrecognized KVO context to `super` with the exact ABI.
            unsafe {
                let (): () = msg_send![
                    super(self),
                    observeValueForKeyPath: key_path,
                    ofObject: object,
                    change: change,
                    context: context,
                ];
            }
            return;
        }

        let change = change.expect("KVO callback missing change dictionary");
        // SAFETY: `NSKeyValueChangeNewKey` is an immutable Foundation constant.
        let key = unsafe { NSKeyValueChangeNewKey };
        let new = change
            .objectForKey(key)
            .expect("KVO change dictionary missing NSKeyValueChangeNewKey");

        if key_path == Some(ns_string!("contentsScale")) {
            let new = new
                .downcast::<NSNumber>()
                .expect("contentsScale KVO value was not an NSNumber");
            self.setContentsScale(new.as_cgfloat());
        } else if key_path == Some(ns_string!("bounds")) {
            let new = new
                .downcast::<NSValue>()
                .expect("bounds KVO value was not an NSValue");
            let bounds = new
                .get_rect()
                .expect("bounds KVO NSValue did not hold a CGRect");
            self.setFrame(bounds);
        } else {
            panic!("unknown observed keypath {key_path:?}");
        }
    }
}

fn from_retained_layer(root_layer: Retained<CALayer>) -> Retained<CAMetalLayer> {
    match root_layer.downcast::<CAMetalLayer>() {
        Ok(layer) => layer,
        Err(root_layer) => ObserverLayer::new(&root_layer).into_super(),
    }
}

/// Returns `layer_ptr` retained if it is already a `CAMetalLayer`, or attaches an
/// [`ObserverLayer`] sublayer tracking its `contentsScale` and `bounds`.
///
/// # Safety
///
/// `layer_ptr` must point to a valid, live `CALayer`.
pub(in crate::metal) unsafe fn from_ca_layer(layer_ptr: NonNull<c_void>) -> Retained<CAMetalLayer> {
    // SAFETY: caller guarantees `layer_ptr` points to a valid live `CALayer`.
    let root_layer: &CALayer = unsafe { layer_ptr.cast().as_ref() };

    if cfg!(debug_assertions) {
        assert!(
            root_layer.isKindOfClass(CALayer::class()),
            "pointer was not a valid CALayer"
        );
    }

    if let Some(layer) = root_layer.downcast_ref::<CAMetalLayer>() {
        layer.retain()
    } else {
        ObserverLayer::new(root_layer).into_super()
    }
}

/// Ensures an AppKit `NSView` is layer-backed and returns its `CAMetalLayer` (or an attached
/// [`ObserverLayer`] sublayer).
///
/// # Panics
///
/// Panics if called off the main thread.
///
/// # Safety
///
/// `ns_view_ptr` must point to a valid, live `NSView`.
pub(in crate::metal) unsafe fn from_ns_view(ns_view_ptr: NonNull<c_void>) -> Retained<CAMetalLayer> {
    let _mtm = MainThreadMarker::new().expect("can only access NSView on the main thread");

    // SAFETY: caller guarantees `ns_view_ptr` points to a valid live `NSView` (`NSObject` subclass).
    let ns_view: &NSObject = unsafe { ns_view_ptr.cast().as_ref() };

    if cfg!(debug_assertions) {
        let cls = AnyClass::get(c"NSView").expect("AppKit NSView class must be loaded");
        assert!(ns_view.isKindOfClass(cls), "view was not a valid NSView");
    }

    // SAFETY: `-[NSView setWantsLayer:]` takes a `BOOL` on the main thread.
    unsafe {
        let (): () = msg_send![ns_view, setWantsLayer: true];
    }
    // SAFETY: `-[NSView layer]` returns an optional `CALayer` on the main thread.
    let root_layer: Option<Retained<CALayer>> = unsafe { msg_send![ns_view, layer] };
    let root_layer = root_layer.expect("failed making NSView layer-backed");

    from_retained_layer(root_layer)
}

/// Returns a UIKit `UIView`'s `CAMetalLayer` (or an attached [`ObserverLayer`] sublayer).
///
/// # Panics
///
/// Panics if called off the main thread.
///
/// # Safety
///
/// `ui_view_ptr` must point to a valid, live `UIView`.
pub(in crate::metal) unsafe fn from_ui_view(ui_view_ptr: NonNull<c_void>) -> Retained<CAMetalLayer> {
    let _mtm = MainThreadMarker::new().expect("can only access UIView on the main thread");

    // SAFETY: caller guarantees `ui_view_ptr` points to a valid live `UIView` (`NSObject` subclass).
    let ui_view: &NSObject = unsafe { ui_view_ptr.cast().as_ref() };

    if cfg!(debug_assertions) {
        let cls = AnyClass::get(c"UIView").expect("UIKit UIView class must be loaded");
        assert!(ui_view.isKindOfClass(cls), "view was not a valid UIView");
    }

    // SAFETY: `-[UIView layer]` returns a non-null `CALayer` on the main thread.
    let root_layer: Retained<CALayer> = unsafe { msg_send![ui_view, layer] };

    from_retained_layer(root_layer)
}
