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

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, AnyProtocol, Bool, NSObject, Sel};
use objc2::{AnyThread, DefinedClass, define_class, msg_send, sel};
use objc2_core_foundation::{CGFloat, CGPoint};
use objc2_foundation::NSArray;

use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::host::objc::rune_subclass;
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

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RuneIosTrackpadTarget"]
    #[ivars = TrackpadTargetIvars]
    struct TrackpadTarget;

    impl TrackpadTarget {
        #[unsafe(method(handleContinuousScroll:))]
        fn handle_continuous_scroll(&self, recognizer: *mut AnyObject) {
            let caught = catch_unwind(AssertUnwindSafe(|| {
                self.handle_scroll_inner(recognizer, true);
            }));
            if caught.is_err() {
                eprintln!("rune: RuneIosTrackpadTarget handleContinuousScroll: panicked");
            }
        }

        #[unsafe(method(handleDiscreteScroll:))]
        fn handle_discrete_scroll(&self, recognizer: *mut AnyObject) {
            let caught = catch_unwind(AssertUnwindSafe(|| {
                self.handle_scroll_inner(recognizer, false);
            }));
            if caught.is_err() {
                eprintln!("rune: RuneIosTrackpadTarget handleDiscreteScroll: panicked");
            }
        }

        #[unsafe(method(handlePinch:))]
        fn handle_pinch(&self, recognizer: *mut AnyObject) {
            let caught = catch_unwind(AssertUnwindSafe(|| {
                self.handle_pinch_inner(recognizer);
            }));
            if caught.is_err() {
                eprintln!("rune: RuneIosTrackpadTarget handlePinch: panicked");
            }
        }

        #[unsafe(method(handleRotate:))]
        fn handle_rotate(&self, recognizer: *mut AnyObject) {
            let caught = catch_unwind(AssertUnwindSafe(|| {
                self.handle_rotate_inner(recognizer);
            }));
            if caught.is_err() {
                eprintln!("rune: RuneIosTrackpadTarget handleRotate: panicked");
            }
        }
    }
);

impl TrackpadTarget {
    fn new(slot: Arc<WakeSlot>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(TrackpadTargetIvars { slot });
        // SAFETY: `NSObject`'s `init` initializes a freshly allocated instance.
        unsafe { msg_send![super(this), init] }
    }

    fn handle_scroll_inner(&self, recognizer: *mut AnyObject, continuous: bool) {
        if recognizer.is_null() {
            return;
        }
        let Some(view) = self.ivars().slot.upgrade() else {
            return;
        };
        let view_ptr = Retained::as_ptr(&view).cast_mut();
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
        let Some(view) = self.ivars().slot.upgrade() else {
            return;
        };
        let view_ptr = Retained::as_ptr(&view).cast_mut();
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
        let Some(view) = self.ivars().slot.upgrade() else {
            return;
        };
        let view_ptr = Retained::as_ptr(&view).cast_mut();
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
    let has_mods: bool = unsafe { msg_send![recognizer, respondsToSelector: sel!(modifierFlags)] };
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

fn trackpad_delegate_class() -> &'static AnyClass {
    static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneIosTrackpadDelegate", c"NSObject", |builder| {
        builder.add_ivar::<*mut c_void>(DELEGATE_STATE_IVAR);
        if let Some(proto) = AnyProtocol::get(c"UIGestureRecognizerDelegate") {
            if !builder.add_protocol(proto) {
                // Protocol already conformed on this class.
            }
        }
        // SAFETY: method encodings and signatures match `UIGestureRecognizerDelegate` ABI.
        unsafe {
            builder.add_method(
                sel!(gestureRecognizer:shouldReceiveTouch:),
                gr_should_receive_touch
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> Bool,
            );
            builder.add_method(
                sel!(gestureRecognizer:shouldReceivePress:),
                gr_should_receive_press
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> Bool,
            );
            builder.add_method(
                sel!(gestureRecognizer:shouldReceiveEvent:),
                gr_should_receive_event
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> Bool,
            );
            builder.add_method(
                sel!(gestureRecognizer:shouldRecognizeSimultaneouslyWithGestureRecognizer:),
                gr_should_recognize_simultaneously
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> Bool,
            );
            builder.add_method(
                sel!(dealloc),
                gr_dealloc as extern "C" fn(*mut AnyObject, Sel),
            );
        }
    })
}

unsafe fn delegate_state_ptr(obj: &AnyObject) -> *mut TrackpadDelegateState {
    let Some(ivar) = obj.class().instance_variable(DELEGATE_STATE_IVAR) else {
        return ptr::null_mut();
    };
    // SAFETY: `_runeTrackpadDelegateState` was registered as `*mut c_void`.
    let raw: *mut c_void = unsafe { ivar.load_ptr::<*mut c_void>(obj).read() };
    raw.cast::<TrackpadDelegateState>()
}

unsafe fn set_delegate_state_ptr(obj: &AnyObject, ptr: *mut TrackpadDelegateState) {
    if let Some(ivar) = obj.class().instance_variable(DELEGATE_STATE_IVAR) {
        // SAFETY: `_runeTrackpadDelegateState` was registered as `*mut c_void`.
        unsafe { ivar.load_ptr::<*mut c_void>(obj).write(ptr.cast::<c_void>()) };
    }
}

extern "C" fn gr_should_receive_touch(
    _this: *mut AnyObject,
    _cmd: Sel,
    _recognizer: *mut AnyObject,
    _touch: *mut AnyObject,
) -> Bool {
    Bool::NO
}

extern "C" fn gr_should_receive_press(
    _this: *mut AnyObject,
    _cmd: Sel,
    _recognizer: *mut AnyObject,
    _press: *mut AnyObject,
) -> Bool {
    Bool::NO
}

extern "C" fn gr_should_receive_event(
    this: *mut AnyObject,
    _cmd: Sel,
    _recognizer: *mut AnyObject,
    event: *mut AnyObject,
) -> Bool {
    catch_unwind(AssertUnwindSafe(|| {
        if this.is_null() || event.is_null() {
            return Bool::NO;
        }
        // SAFETY: UIKit invokes `UIGestureRecognizerDelegate` on the main thread with live `this`
        // and `event`.
        let ptr = unsafe { delegate_state_ptr(&*this) };
        if ptr.is_null() {
            return Bool::NO;
        }
        // SAFETY: `ptr` points to a live `TrackpadDelegateState` owned by `this` until `dealloc`.
        let state = unsafe { &*ptr };
        if !state.slot.is_alive() {
            return Bool::NO;
        }
        // SAFETY: `UIEvent.type` (`UIEventType` / `NSInteger`) is available on every iOS version.
        let event_type: isize = unsafe { msg_send![event, type] };
        Bool::new(trackpad::should_receive_event_type(state.kind, event_type))
    }))
    .unwrap_or_else(|_| {
        eprintln!("rune: RuneIosTrackpadDelegate shouldReceiveEvent: panicked");
        Bool::NO
    })
}

extern "C" fn gr_should_recognize_simultaneously(
    _this: *mut AnyObject,
    _cmd: Sel,
    _recognizer: *mut AnyObject,
    _other: *mut AnyObject,
) -> Bool {
    Bool::YES
}

extern "C" fn gr_dealloc(this: *mut AnyObject, _cmd: Sel) {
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
        eprintln!("rune: RuneIosTrackpadDelegate dealloc state drop panicked");
    }
    let super_caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `dealloc` finishes with superclass teardown.
        unsafe {
            if let Some(superclass) = AnyClass::get(c"NSObject") {
                let () = msg_send![super(&*this, superclass), dealloc];
            }
        }
    }));
    if super_caught.is_err() {
        eprintln!("rune: RuneIosTrackpadDelegate super dealloc panicked");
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
        Retained::from_raw(raw)
    }?;
    let state = Box::into_raw(Box::new(TrackpadDelegateState { slot, kind }));
    // SAFETY: `delegate` is a freshly allocated `RuneIosTrackpadDelegate`.
    unsafe { set_delegate_state_ptr(&delegate, state) };
    Some(delegate)
}

unsafe fn configure_indirect_only(
    recognizer: &AnyObject,
    delegate: &AnyObject,
    empty: &NSArray<AnyObject>,
) {
    // SAFETY: all selectors are guarded by `respondsToSelector:` on a live `UIGestureRecognizer`.
    unsafe {
        let has_touch_types: bool =
            msg_send![recognizer, respondsToSelector: sel!(setAllowedTouchTypes:)];
        if has_touch_types {
            let () = msg_send![recognizer, setAllowedTouchTypes: empty];
        }
        let has_press_types: bool =
            msg_send![recognizer, respondsToSelector: sel!(setAllowedPressTypes:)];
        if has_press_types {
            let () = msg_send![recognizer, setAllowedPressTypes: empty];
        }
        let has_cancels: bool =
            msg_send![recognizer, respondsToSelector: sel!(setCancelsTouchesInView:)];
        if has_cancels {
            let () = msg_send![recognizer, setCancelsTouchesInView: false];
        }
        let has_delay_began: bool =
            msg_send![recognizer, respondsToSelector: sel!(setDelaysTouchesBegan:)];
        if has_delay_began {
            let () = msg_send![recognizer, setDelaysTouchesBegan: false];
        }
        let has_delay_ended: bool =
            msg_send![recognizer, respondsToSelector: sel!(setDelaysTouchesEnded:)];
        if has_delay_ended {
            let () = msg_send![recognizer, setDelaysTouchesEnded: false];
        }
        let () = msg_send![recognizer, setDelegate: delegate];
    }
}

unsafe fn attach_scroll_pan(
    view: &AnyObject,
    target: &TrackpadTarget,
    delegate: &AnyObject,
    empty: &NSArray<AnyObject>,
    scroll_mask: isize,
    action: Sel,
) -> Option<(Retained<AnyObject>, Sel)> {
    let cls = AnyClass::get(c"UIPanGestureRecognizer")?;
    // SAFETY: `UIPanGestureRecognizer.alloc.initWithTarget:action:` returns a +1 retained instance.
    let recognizer: Retained<AnyObject> = unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        let raw: *mut AnyObject = msg_send![alloc, initWithTarget: target, action: action];
        Retained::from_raw(raw)?
    };
    // SAFETY: verify `setAllowedScrollTypesMask:` (iOS 13.4+) BEFORE attaching so older OS versions
    // never receive a touch-intercepting pan recognizer.
    let has_mask: bool = unsafe {
        msg_send![
            &*recognizer,
            respondsToSelector: sel!(setAllowedScrollTypesMask:)
        ]
    };
    if !has_mask {
        return None;
    }
    // SAFETY: selector verified above; `UIScrollTypeMask` is `NS_OPTIONS(NSInteger, ...)`.
    unsafe {
        let () = msg_send![&*recognizer, setAllowedScrollTypesMask: scroll_mask];
        configure_indirect_only(&recognizer, delegate, empty);
        let () = msg_send![view, addGestureRecognizer: &*recognizer];
    }
    Some((recognizer, action))
}

unsafe fn attach_transform_recognizer(
    view: &AnyObject,
    class_name: &CStr,
    target: &TrackpadTarget,
    delegate: &AnyObject,
    empty: &NSArray<AnyObject>,
    action: Sel,
) -> Option<(Retained<AnyObject>, Sel)> {
    let cls = AnyClass::get(class_name)?;
    // SAFETY: `UIPinchGestureRecognizer` / `UIRotationGestureRecognizer` `initWithTarget:action:`
    // returns a +1 retained instance on the main thread.
    let recognizer: Retained<AnyObject> = unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        let raw: *mut AnyObject = msg_send![alloc, initWithTarget: target, action: action];
        Retained::from_raw(raw)?
    };
    // SAFETY: configure indirect-only filters before attaching to `view`.
    unsafe {
        configure_indirect_only(&recognizer, delegate, empty);
        let () = msg_send![view, addGestureRecognizer: &*recognizer];
    }
    Some((recognizer, action))
}

/// Owns the indirect trackpad scroll, pinch, and rotation recognizers attached to one `RuneView`.
#[derive(Default)]
pub(super) struct TrackpadHost {
    recognizers: Vec<(Retained<AnyObject>, Sel)>,
    target: Option<Retained<TrackpadTarget>>,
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
        let target = TrackpadTarget::new(Arc::clone(&slot));
        // SAFETY: main-thread allocation of `RuneIosTrackpadDelegate` instances.
        let scroll_delegate =
            unsafe { create_delegate(Arc::clone(&slot), TrackpadRecognizerKind::Scroll) };
        // SAFETY: main-thread allocation of `RuneIosTrackpadDelegate` instances.
        let transform_delegate =
            unsafe { create_delegate(slot, TrackpadRecognizerKind::Transform) };
        let empty = NSArray::<AnyObject>::array();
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
    let has_remove_gr: bool = unsafe {
        msg_send![view, respondsToSelector: sel!(removeGestureRecognizer:)]
    };
    for (recognizer, action) in recognizers {
        // SAFETY: detach delegate, target, and view membership before releasing handles.
        unsafe {
            let () = msg_send![&*recognizer, setDelegate: ptr::null::<AnyObject>()];
            if let Some(ref target) = target {
                let has_remove_target: bool = msg_send![
                    &*recognizer,
                    respondsToSelector: sel!(removeTarget:action:)
                ];
                if has_remove_target {
                    let () = msg_send![&*recognizer, removeTarget: &**target, action: action];
                }
            }
            if has_remove_gr {
                let () = msg_send![view, removeGestureRecognizer: &*recognizer];
            }
        }
    }
    drop(target);
    drop(scroll_delegate);
    drop(transform_delegate);
}