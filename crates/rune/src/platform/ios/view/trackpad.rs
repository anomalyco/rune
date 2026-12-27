//! UIKit indirect trackpad scroll, pinch, and rotation recognizer host for `RuneView`
//! (iPhone Mirroring and iPadOS trackpad / mouse wheel).
//!
//! Attaches up to four indirect-only gesture recognizers to `RuneView`:
//! - `UIPanGestureRecognizer` (`UIScrollTypeMaskContinuous` -> `handleContinuousScroll:`)
//! - `UIPanGestureRecognizer` (`UIScrollTypeMaskDiscrete` -> `handleDiscreteScroll:`)
//! - `UIPinchGestureRecognizer` (`handlePinch:`)
//! - `UIRotationGestureRecognizer` (`handleRotate:`)
//!
//! All recognizers set `allowedTouchTypes = @[]`, `allowedPressTypes = @[]`,
//! `cancelsTouchesInView = false`, `delaysTouchesBegan = false`, `delaysTouchesEnded = false`,
//! and share a `UIGestureRecognizerDelegate` (`RuneIosTrackpadDelegate`) that rejects touches
//! and presses, gates `shouldReceiveEvent:` strictly on `UIEventTypeScroll` /
//! `UIEventTypeTransform`, and permits simultaneous recognition.
//!
//! [`TrackpadHost`] lives on `ViewCell` outside `cell.inner` and detaches on `Effect::Shutdown`
//! after releasing `cell.inner`. Target and delegate ivars hold only `Arc<WakeSlot>` (no retain
//! cycle on `RuneView`), and every Objective-C callback is guarded by `catch_unwind`.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::{CStr, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::{Arc, OnceLock};

use rune_objc::foundation::NSArray;
use rune_objc::{
    AnyObject, BOOL, CGFloat, CGPoint, Class, NO, Retained, Sel, YES, class, ivar_ptr_mut,
    lookup_class, msg_send, msg_send_super, objc_bool, sel,
};

use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::host::objc::{
    add_boxed_ivars_slot, add_method, alloc_init_with_ivars, dealloc_boxed_ivars, lookup_protocol,
    read_boxed_ivars, responds_to, rune_subclass,
};
use crate::platform::ios::machine::Event;
use crate::platform::ios::trackpad::{
    self, RawTrackpadEvent, TrackpadRecognizerKind, UI_SCROLL_TYPE_MASK_CONTINUOUS,
    UI_SCROLL_TYPE_MASK_DISCRETE,
};

use super::step_view_retained;

const DELEGATE_STATE_IVAR: &CStr = c"_runeTrackpadDelegateState";

// ── Target for indirect scroll, pinch, and rotation recognizers ──────────────────────────────

struct TrackpadTargetIvars {
    slot: Arc<WakeSlot>,
}

extern "C-unwind" fn tp_handle_continuous_scroll(
    this: *mut AnyObject,
    _cmd: Sel,
    recognizer: *mut AnyObject,
) {
    let caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `this` is a live `RuneIosTrackpadTarget` on UIKit's main thread.
        if let Some(ivars) = unsafe { read_boxed_ivars::<TrackpadTargetIvars>(this) } {
            ivars.handle_scroll_inner(recognizer, true);
        }
    }));
    if caught.is_err() {
        rune_core::eprintln_lossy!("rune: RuneIosTrackpadTarget handleContinuousScroll: panicked");
    }
}

extern "C-unwind" fn tp_handle_discrete_scroll(
    this: *mut AnyObject,
    _cmd: Sel,
    recognizer: *mut AnyObject,
) {
    let caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `this` is a live `RuneIosTrackpadTarget` on UIKit's main thread.
        if let Some(ivars) = unsafe { read_boxed_ivars::<TrackpadTargetIvars>(this) } {
            ivars.handle_scroll_inner(recognizer, false);
        }
    }));
    if caught.is_err() {
        rune_core::eprintln_lossy!("rune: RuneIosTrackpadTarget handleDiscreteScroll: panicked");
    }
}

extern "C-unwind" fn tp_handle_pinch(
    this: *mut AnyObject,
    _cmd: Sel,
    recognizer: *mut AnyObject,
) {
    let caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `this` is a live `RuneIosTrackpadTarget` on UIKit's main thread.
        if let Some(ivars) = unsafe { read_boxed_ivars::<TrackpadTargetIvars>(this) } {
            ivars.handle_pinch_inner(recognizer);
        }
    }));
    if caught.is_err() {
        rune_core::eprintln_lossy!("rune: RuneIosTrackpadTarget handlePinch: panicked");
    }
}

extern "C-unwind" fn tp_handle_rotate(
    this: *mut AnyObject,
    _cmd: Sel,
    recognizer: *mut AnyObject,
) {
    let caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `this` is a live `RuneIosTrackpadTarget` on UIKit's main thread.
        if let Some(ivars) = unsafe { read_boxed_ivars::<TrackpadTargetIvars>(this) } {
            ivars.handle_rotate_inner(recognizer);
        }
    }));
    if caught.is_err() {
        rune_core::eprintln_lossy!("rune: RuneIosTrackpadTarget handleRotate: panicked");
    }
}

fn trackpad_target_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneIosTrackpadTarget", c"NSObject", |builder| {
        add_boxed_ivars_slot(builder);
        // SAFETY: method signatures match UIKit gesture target-action and `NSObject.dealloc`.
        unsafe {
            add_method!(builder, sel!(handleContinuousScroll:), c"v@:@", tp_handle_continuous_scroll => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
            add_method!(builder, sel!(handleDiscreteScroll:), c"v@:@", tp_handle_discrete_scroll => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
            add_method!(builder, sel!(handlePinch:), c"v@:@", tp_handle_pinch => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
            add_method!(builder, sel!(handleRotate:), c"v@:@", tp_handle_rotate => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
            add_method!(builder, sel!(dealloc), c"v@:", dealloc_boxed_ivars::<TrackpadTargetIvars> => unsafe extern "C-unwind" fn(*mut AnyObject, Sel));
        }
    })
}

fn new_trackpad_target(slot: Arc<WakeSlot>) -> Option<Retained<AnyObject>> {
    // SAFETY: `trackpad_target_class` registers `IVARS_SLOT` and `dealloc_boxed_ivars`.
    unsafe { alloc_init_with_ivars(trackpad_target_class(), TrackpadTargetIvars { slot }) }
}

impl TrackpadTargetIvars {
    fn handle_scroll_inner(&self, recognizer: *mut AnyObject, continuous: bool) {
        if recognizer.is_null() {
            return;
        }
        let Some(view) = self.slot.upgrade() else {
            return;
        };
        let view_ptr = view.as_ptr();
        // SAFETY: UIKit invokes gesture targets on the main thread with live `recognizer` and `view`.
        let (raw_state, point, translation, modifier_flags) = unsafe {
            let raw_state: isize = msg_send![recognizer, state];
            let point: CGPoint = msg_send![recognizer, locationInView: view_ptr];
            let translation: CGPoint = msg_send![recognizer, translationInView: view_ptr];
            let modifier_flags = read_modifier_flags(recognizer);
            (raw_state, point, translation, modifier_flags)
        };
        let raw = if continuous {
            RawTrackpadEvent::ContinuousScroll {
                raw_state,
                x: point.x as f32,
                y: point.y as f32,
                translation_x: translation.x,
                translation_y: translation.y,
                modifier_flags,
            }
        } else {
            RawTrackpadEvent::DiscreteScroll {
                raw_state,
                x: point.x as f32,
                y: point.y as f32,
                translation_x: translation.x,
                translation_y: translation.y,
                modifier_flags,
            }
        };
        // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
        unsafe { step_view_retained(&view, Event::Trackpad(raw)) };
    }

    fn handle_pinch_inner(&self, recognizer: *mut AnyObject) {
        if recognizer.is_null() {
            return;
        }
        let Some(view) = self.slot.upgrade() else {
            return;
        };
        let view_ptr = view.as_ptr();
        // SAFETY: UIKit invokes gesture targets on the main thread with live `recognizer` and `view`.
        let (raw_state, point, scale) = unsafe {
            let raw_state: isize = msg_send![recognizer, state];
            let point: CGPoint = msg_send![recognizer, locationInView: view_ptr];
            let scale: CGFloat = msg_send![recognizer, scale];
            (raw_state, point, scale)
        };
        let raw = RawTrackpadEvent::Pinch {
            raw_state,
            x: point.x as f32,
            y: point.y as f32,
            scale,
        };
        // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
        unsafe { step_view_retained(&view, Event::Trackpad(raw)) };
    }

    fn handle_rotate_inner(&self, recognizer: *mut AnyObject) {
        if recognizer.is_null() {
            return;
        }
        let Some(view) = self.slot.upgrade() else {
            return;
        };
        let view_ptr = view.as_ptr();
        // SAFETY: UIKit invokes gesture targets on the main thread with live `recognizer` and `view`.
        let (raw_state, point, rotation) = unsafe {
            let raw_state: isize = msg_send![recognizer, state];
            let point: CGPoint = msg_send![recognizer, locationInView: view_ptr];
            let rotation: CGFloat = msg_send![recognizer, rotation];
            (raw_state, point, rotation)
        };
        let raw = RawTrackpadEvent::Rotate {
            raw_state,
            x: point.x as f32,
            y: point.y as f32,
            rotation_rad: rotation,
        };
        // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
        unsafe { step_view_retained(&view, Event::Trackpad(raw)) };
    }
}

unsafe fn read_modifier_flags(recognizer: *mut AnyObject) -> Option<isize> {
    // SAFETY: `recognizer` is a live main-thread `UIGestureRecognizer *`.
    let has_mods = unsafe { responds_to(recognizer, sel!(modifierFlags)) };
    has_mods.then(|| {
        // SAFETY: selector verified above; `modifierFlags` returns `UIKeyModifierFlags` (`NSInteger`).
        let flags: isize = unsafe { msg_send![recognizer, modifierFlags] };
        flags
    })
}

// ── UIGestureRecognizerDelegate ──────────────────────────────────────────────────────────────

struct TrackpadDelegateState {
    slot: Arc<WakeSlot>,
    kind: TrackpadRecognizerKind,
}

fn trackpad_delegate_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneIosTrackpadDelegate", c"NSObject", |builder| {
        if let Some(proto) = lookup_protocol(c"UIGestureRecognizerDelegate") {
            let _ = builder.add_protocol(proto);
        }
        // SAFETY: ivar and method encodings match `UIGestureRecognizerDelegate` ABI.
        unsafe {
            builder.add_ivar::<*mut c_void>(DELEGATE_STATE_IVAR, c"^v");
            add_method!(builder, sel!(gestureRecognizer:shouldReceiveTouch:), c"B@:@@", gr_should_receive_touch => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> BOOL);
            add_method!(builder, sel!(gestureRecognizer:shouldReceivePress:), c"B@:@@", gr_should_receive_press => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> BOOL);
            add_method!(builder, sel!(gestureRecognizer:shouldReceiveEvent:), c"B@:@@", gr_should_receive_event => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> BOOL);
            add_method!(builder, sel!(gestureRecognizer:shouldRecognizeSimultaneouslyWithGestureRecognizer:), c"B@:@@", gr_should_recognize_simultaneously => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> BOOL);
            add_method!(builder, sel!(dealloc), c"v@:", gr_dealloc => extern "C-unwind" fn(*mut AnyObject, Sel));
        }
    })
}

unsafe fn delegate_state_ptr(obj: &AnyObject) -> *mut TrackpadDelegateState {
    // SAFETY: `_runeTrackpadDelegateState` was registered as `*mut c_void`.
    let Some(slot) =
        (unsafe { ivar_ptr_mut::<*mut c_void>(ptr::from_ref(obj).cast_mut(), DELEGATE_STATE_IVAR) })
    else {
        return ptr::null_mut();
    };
    // SAFETY: `slot` points to the initialized `*mut c_void` ivar.
    unsafe { slot.read() }.cast::<TrackpadDelegateState>()
}

unsafe fn set_delegate_state_ptr(obj: &AnyObject, value: *mut TrackpadDelegateState) {
    // SAFETY: `_runeTrackpadDelegateState` was registered as `*mut c_void`.
    if let Some(slot) =
        unsafe { ivar_ptr_mut::<*mut c_void>(ptr::from_ref(obj).cast_mut(), DELEGATE_STATE_IVAR) }
    {
        // SAFETY: `slot` points to the `*mut c_void` ivar.
        unsafe { slot.write(value.cast::<c_void>()) };
    }
}

extern "C-unwind" fn gr_should_receive_touch(
    _this: *mut AnyObject,
    _cmd: Sel,
    _recognizer: *mut AnyObject,
    _touch: *mut AnyObject,
) -> BOOL {
    NO
}

extern "C-unwind" fn gr_should_receive_press(
    _this: *mut AnyObject,
    _cmd: Sel,
    _recognizer: *mut AnyObject,
    _press: *mut AnyObject,
) -> BOOL {
    NO
}

extern "C-unwind" fn gr_should_receive_event(
    this: *mut AnyObject,
    _cmd: Sel,
    _recognizer: *mut AnyObject,
    event: *mut AnyObject,
) -> BOOL {
    catch_unwind(AssertUnwindSafe(|| {
        if this.is_null() || event.is_null() {
            return NO;
        }
        // SAFETY: UIKit invokes `UIGestureRecognizerDelegate` on the main thread with live `this`
        // and `event`.
        let ptr = unsafe { delegate_state_ptr(&*this) };
        if ptr.is_null() {
            return NO;
        }
        // SAFETY: `ptr` points to a live `TrackpadDelegateState` owned by `this` until `dealloc`.
        let state = unsafe { &*ptr };
        if !state.slot.is_alive() {
            return NO;
        }
        // SAFETY: `UIEvent.type` (`UIEventType` / `NSInteger`) is available on every iOS version.
        let event_type: isize = unsafe { msg_send![event, type] };
        objc_bool(trackpad::should_receive_event_type(state.kind, event_type))
    }))
    .unwrap_or_else(|_| {
        rune_core::eprintln_lossy!("rune: RuneIosTrackpadDelegate shouldReceiveEvent: panicked");
        NO
    })
}

extern "C-unwind" fn gr_should_recognize_simultaneously(
    _this: *mut AnyObject,
    _cmd: Sel,
    _recognizer: *mut AnyObject,
    _other: *mut AnyObject,
) -> BOOL {
    YES
}

extern "C-unwind" fn gr_dealloc(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    let state_caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `dealloc` runs once before superclass teardown.
        unsafe {
            let ptr = delegate_state_ptr(&*this);
            if !ptr.is_null() {
                set_delegate_state_ptr(&*this, ptr::null_mut());
                drop(Box::from_raw(ptr));
            }
        }
    }));
    if state_caught.is_err() {
        rune_core::eprintln_lossy!("rune: RuneIosTrackpadDelegate dealloc state drop panicked");
    }
    let super_caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `dealloc` finishes with superclass teardown.
        unsafe {
            let () = msg_send_super![this, class!(NSObject), dealloc];
        }
    }));
    if super_caught.is_err() {
        rune_core::eprintln_lossy!("rune: RuneIosTrackpadDelegate super dealloc panicked");
    }
}

unsafe fn create_delegate(
    slot: Arc<WakeSlot>,
    kind: TrackpadRecognizerKind,
) -> Option<Retained<AnyObject>> {
    let cls = trackpad_delegate_class();
    // SAFETY: `RuneIosTrackpadDelegate` inherits `NSObject.new`, returning a +1 retained object.
    let delegate = unsafe {
        let raw: *mut AnyObject = msg_send![cls, new];
        Retained::from_retained(raw)
    }?;
    let state = Box::into_raw(Box::new(TrackpadDelegateState { slot, kind }));
    // SAFETY: `delegate` is a freshly allocated `RuneIosTrackpadDelegate`.
    unsafe { set_delegate_state_ptr(&delegate, state) };
    Some(delegate)
}

unsafe fn configure_indirect_only(
    recognizer: &AnyObject,
    delegate: &AnyObject,
    empty: &NSArray,
) {
    let rec_ptr = ptr::from_ref(recognizer);
    // SAFETY: all selectors are guarded by `respondsToSelector:` on a live `UIGestureRecognizer`.
    unsafe {
        if responds_to(rec_ptr, sel!(setAllowedTouchTypes:)) {
            let () = msg_send![recognizer, setAllowedTouchTypes: empty.as_ptr()];
        }
        if responds_to(rec_ptr, sel!(setAllowedPressTypes:)) {
            let () = msg_send![recognizer, setAllowedPressTypes: empty.as_ptr()];
        }
        if responds_to(rec_ptr, sel!(setCancelsTouchesInView:)) {
            let () = msg_send![recognizer, setCancelsTouchesInView: NO];
        }
        if responds_to(rec_ptr, sel!(setDelaysTouchesBegan:)) {
            let () = msg_send![recognizer, setDelaysTouchesBegan: NO];
        }
        if responds_to(rec_ptr, sel!(setDelaysTouchesEnded:)) {
            let () = msg_send![recognizer, setDelaysTouchesEnded: NO];
        }
        let () = msg_send![recognizer, setDelegate: ptr::from_ref(delegate)];
    }
}

unsafe fn attach_scroll_pan(
    view: &AnyObject,
    target: &AnyObject,
    delegate: &AnyObject,
    empty: &NSArray,
    scroll_mask: isize,
    action: Sel,
) -> Option<(Retained<AnyObject>, Sel)> {
    let cls = lookup_class(c"UIPanGestureRecognizer")?;
    // SAFETY: `UIPanGestureRecognizer.alloc.initWithTarget:action:` returns a +1 retained instance.
    let recognizer: Retained<AnyObject> = unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        let raw: *mut AnyObject =
            msg_send![alloc, initWithTarget: ptr::from_ref(target), action: action];
        Retained::from_retained(raw)?
    };
    // SAFETY: verify `setAllowedScrollTypesMask:` (iOS 13.4+) BEFORE attaching so older OS versions
    // never receive a touch-intercepting pan recognizer.
    if !unsafe { responds_to(recognizer.as_ptr(), sel!(setAllowedScrollTypesMask:)) } {
        return None;
    }
    // SAFETY: selector verified above; `UIScrollTypeMask` is `NS_OPTIONS(NSInteger, ...)`.
    unsafe {
        let () = msg_send![&*recognizer, setAllowedScrollTypesMask: scroll_mask];
        configure_indirect_only(&recognizer, delegate, empty);
        let () = msg_send![view, addGestureRecognizer: recognizer.as_ptr()];
    }
    Some((recognizer, action))
}

unsafe fn attach_transform_recognizer(
    view: &AnyObject,
    class_name: &CStr,
    target: &AnyObject,
    delegate: &AnyObject,
    empty: &NSArray,
    action: Sel,
) -> Option<(Retained<AnyObject>, Sel)> {
    let cls = lookup_class(class_name)?;
    // SAFETY: `UIPinchGestureRecognizer` / `UIRotationGestureRecognizer` `initWithTarget:action:`
    // returns a +1 retained instance on the main thread.
    let recognizer: Retained<AnyObject> = unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        let raw: *mut AnyObject =
            msg_send![alloc, initWithTarget: ptr::from_ref(target), action: action];
        Retained::from_retained(raw)?
    };
    // SAFETY: configure indirect-only filters before attaching to `view`.
    unsafe {
        configure_indirect_only(&recognizer, delegate, empty);
        let () = msg_send![view, addGestureRecognizer: recognizer.as_ptr()];
    }
    Some((recognizer, action))
}

/// Owns the indirect trackpad scroll, pinch, and rotation recognizers attached to one `RuneView`.
#[derive(Default)]
pub(super) struct TrackpadHost {
    recognizers: Vec<(Retained<AnyObject>, Sel)>,
    target: Option<Retained<AnyObject>>,
    scroll_delegate: Option<Retained<AnyObject>>,
    transform_delegate: Option<Retained<AnyObject>>,
}

impl TrackpadHost {
    /// Attaches continuous scroll, discrete scroll, pinch, and rotation indirect gesture
    /// recognizers to `view` on UIKit's main thread.
    ///
    /// # Safety
    /// Must be called on UIKit's main thread with a live `RuneView`.
    pub(super) unsafe fn attach(view: &AnyObject, slot: Arc<WakeSlot>) -> Self {
        let Some(target) = new_trackpad_target(Arc::clone(&slot)) else {
            return Self::default();
        };
        // SAFETY: main-thread allocation of `RuneIosTrackpadDelegate` instances.
        let scroll_delegate =
            unsafe { create_delegate(Arc::clone(&slot), TrackpadRecognizerKind::Scroll) };
        // SAFETY: main-thread allocation of `RuneIosTrackpadDelegate` instances.
        let transform_delegate =
            unsafe { create_delegate(slot, TrackpadRecognizerKind::Transform) };
        let empty = NSArray::new();
        let mut recognizers = Vec::with_capacity(4);
        if let Some(ref del) = scroll_delegate {
            // SAFETY: main-thread attachment on live `RuneView`.
            if let Some(gr) = unsafe {
                attach_scroll_pan(
                    view,
                    &target,
                    del,
                    &empty,
                    UI_SCROLL_TYPE_MASK_CONTINUOUS,
                    sel!(handleContinuousScroll:),
                )
            } {
                recognizers.push(gr);
            }
            // SAFETY: main-thread attachment on live `RuneView`.
            if let Some(gr) = unsafe {
                attach_scroll_pan(
                    view,
                    &target,
                    del,
                    &empty,
                    UI_SCROLL_TYPE_MASK_DISCRETE,
                    sel!(handleDiscreteScroll:),
                )
            } {
                recognizers.push(gr);
            }
        }
        if let Some(ref del) = transform_delegate {
            // SAFETY: main-thread attachment on live `RuneView`.
            if let Some(gr) = unsafe {
                attach_transform_recognizer(
                    view,
                    c"UIPinchGestureRecognizer",
                    &target,
                    del,
                    &empty,
                    sel!(handlePinch:),
                )
            } {
                recognizers.push(gr);
            }
            // SAFETY: main-thread attachment on live `RuneView`.
            if let Some(gr) = unsafe {
                attach_transform_recognizer(
                    view,
                    c"UIRotationGestureRecognizer",
                    &target,
                    del,
                    &empty,
                    sel!(handleRotate:),
                )
            } {
                recognizers.push(gr);
            }
        }
        if recognizers.is_empty() {
            return Self::default();
        }
        Self {
            recognizers,
            target: Some(target),
            scroll_delegate,
            transform_delegate,
        }
    }
}

/// Detaches all indirect trackpad gesture recognizers from `view` AFTER `cell.inner` has been
/// released so UIKit callbacks cannot double-borrow `ViewCell`.
///
/// # Safety
/// Must be called on UIKit's main thread with a live `RuneView` and unborrowed `cell.inner`.
pub(super) unsafe fn teardown(host_cell: &RefCell<TrackpadHost>, view: &AnyObject) {
    let detached = {
        let Ok(mut host) = host_cell.try_borrow_mut() else {
            return;
        };
        (
            std::mem::take(&mut host.recognizers),
            host.target.take(),
            host.scroll_delegate.take(),
            host.transform_delegate.take(),
        )
    };
    let (recognizers, target, scroll_delegate, transform_delegate) = detached;
    if recognizers.is_empty() {
        drop(target);
        drop(scroll_delegate);
        drop(transform_delegate);
        return;
    }
    // SAFETY: `view` is a live `RuneView` on the main thread.
    let has_remove_gr = unsafe { responds_to(ptr::from_ref(view), sel!(removeGestureRecognizer:)) };
    for (recognizer, action) in recognizers {
        // SAFETY: detach delegate, target, and view membership before releasing handles.
        unsafe {
            let () = msg_send![&*recognizer, setDelegate: ptr::null::<AnyObject>()];
            if let Some(ref target) = target
                && responds_to(recognizer.as_ptr(), sel!(removeTarget:action:))
            {
                let () = msg_send![&*recognizer, removeTarget: target.as_ptr(), action: action];
            }
            if has_remove_gr {
                let () = msg_send![view, removeGestureRecognizer: recognizer.as_ptr()];
            }
        }
    }
    drop(target);
    drop(scroll_delegate);
    drop(transform_delegate);
}