//! Capturing and restoring AppKit `NSWindow` restorable state (`NSKeyedArchiver` /
//! `NSKeyedUnarchiver` with `encodeRestorableStateWithCoder:` / `restoreStateWithCoder:`) so
//! macOS windows reopen on their saved Space while keeping Rune's explicit window bounds in
//! charge.

#![allow(unsafe_code)]

use std::sync::OnceLock;

use rune_objc::app_kit::{NSWindow, NSWindowCollectionBehavior, NSWindowLevel};
use rune_objc::foundation::{
    NSCoder, NSData, NSKeyedArchiver, NSKeyedUnarchiver, NSThread,
};
use rune_objc::runtime::{objc_getProtocol, object_getClass};
use rune_objc::{
    AnyObject, BOOL, CGFloat, Class, Imp, NSRect, NSSize, NSString, Retained, Sel,
    autoreleasepool, class, from_objc_bool, msg_send, register_once, sel,
};

#[cfg(test)]
#[path = "restorable_state_tests.rs"]
mod tests;

/// Returns whether `object` is safe to encode in a secure keyed archive for window restoration.
///
/// `-[NSWindow encodeRestorableStateWithCoder:]` can attempt to encode `NSResponder` instances
/// (such as the window itself when it is first responder, or its content `NSView`). `NSWindow`
/// does not implement `NSCoding`, and live views do not conform to `NSSecureCoding`; skipping
/// responders and non-secure-coding objects keeps AppKit's Space and window metadata intact
/// without raising an Objective-C exception.
fn should_encode_object(archiver: &NSKeyedArchiver, object: &AnyObject) -> bool {
    // SAFETY: `object` is a live ObjC instance passed by `NSKeyedArchiver`.
    let is_responder: BOOL = unsafe { msg_send![object, isKindOfClass: class!(NSResponder)] };
    if from_objc_bool(is_responder) {
        return false;
    }
    // SAFETY: `respondsToSelector:` is an `NSObject` method taking a selector and returning `BOOL`.
    let can_encode: BOOL = unsafe { msg_send![object, respondsToSelector: sel!(encodeWithCoder:)] };
    if !from_objc_bool(can_encode) {
        return false;
    }
    if archiver.requires_secure_coding() {
        // SAFETY: `classForKeyedArchiver` returns a nullable `Class` pointer on any `NSObject`.
        let cls_ptr: *const Class = unsafe { msg_send![object, classForKeyedArchiver] };
        let cls_ptr = if cls_ptr.is_null() {
            // SAFETY: `object` is a live ObjC instance.
            unsafe { object_getClass(std::ptr::from_ref(object)) }
        } else {
            cls_ptr
        };
        if cls_ptr.is_null() {
            return false;
        }
        // SAFETY: Checking `+supportsSecureCoding` on the class before sending it.
        let has_sel: BOOL = unsafe { msg_send![cls_ptr, respondsToSelector: sel!(supportsSecureCoding)] };
        if !from_objc_bool(has_sel) {
            return false;
        }
        // SAFETY: `cls_ptr` answered `respondsToSelector:@selector(supportsSecureCoding)` above.
        let secure: BOOL = unsafe { msg_send![cls_ptr, supportsSecureCoding] };
        if !from_objc_bool(secure) {
            return false;
        }
    }
    true
}

unsafe extern "C-unwind" fn archiver_will_encode_object(
    _this: *mut AnyObject,
    _cmd: Sel,
    archiver: *mut NSKeyedArchiver,
    object: *mut AnyObject,
) -> *mut AnyObject {
    if archiver.is_null() || object.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: AppKit/Foundation guarantees `archiver` and `object` are valid non-null instances
    // for the duration of `-[NSKeyedArchiverDelegate archiver:willEncodeObject:]`.
    let (archiver_ref, object_ref) = unsafe { (&*archiver, &*object) };
    if should_encode_object(archiver_ref, object_ref) {
        object
    } else {
        std::ptr::null_mut()
    }
}

fn archiver_delegate_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    register_once(&CLASS, class!(NSObject), c"RuneRestorableStateArchiverDelegate", |builder| {
        // SAFETY: `NSKeyedArchiverDelegate` is a valid Foundation protocol name.
        let proto = unsafe { objc_getProtocol(c"NSKeyedArchiverDelegate".as_ptr()) };
        // SAFETY: `proto` is either null or a static Foundation `Protocol` descriptor.
        if let Some(proto) = unsafe { proto.as_ref() } {
            builder.add_protocol(proto);
        }
        // SAFETY: `archiver_will_encode_object` has `C-unwind` ABI matching `@@:@@`.
        let imp: Imp = unsafe {
            std::mem::transmute::<
                unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSKeyedArchiver, *mut AnyObject) -> *mut AnyObject,
                Imp,
            >(archiver_will_encode_object)
        };
        // SAFETY: `imp` matches `-[NSKeyedArchiverDelegate archiver:willEncodeObject:]` (`@@:@@`).
        unsafe {
            builder.add_method(sel!(archiver:willEncodeObject:), imp, c"@@:@@");
        }
    })
}

/// Abstraction over `NSWindow` so unit tests can exercise real `NSKeyedArchiver` /
/// `NSKeyedUnarchiver` round-trips and explicit-bounds re-application without a WindowServer.
trait RestorableTarget {
    fn frame(&self) -> NSRect;
    fn set_frame(&self, frame: NSRect);
    fn content_min_size(&self) -> NSSize;
    fn set_content_min_size(&self, size: NSSize);
    fn content_max_size(&self) -> NSSize;
    fn set_content_max_size(&self, size: NSSize);
    fn title(&self) -> NSString;
    fn set_title(&self, title: &NSString);
    fn level(&self) -> NSWindowLevel;
    fn set_level(&self, level: NSWindowLevel);
    fn alpha_value(&self) -> CGFloat;
    fn set_alpha_value(&self, alpha: CGFloat);
    fn collection_behavior(&self) -> NSWindowCollectionBehavior;
    fn set_collection_behavior(&self, behavior: NSWindowCollectionBehavior);
    /// # Safety
    /// `coder` must be a valid `NSCoder` initialized for writing.
    unsafe fn encode_restorable_state(&self, coder: &NSCoder);
    /// # Safety
    /// `coder` must be a valid `NSCoder` initialized for reading.
    unsafe fn restore_restorable_state(&self, coder: &NSCoder);
}

impl RestorableTarget for NSWindow {
    fn frame(&self) -> NSRect { self.frame() }
    fn set_frame(&self, frame: NSRect) { self.set_frame(frame, false); }
    fn content_min_size(&self) -> NSSize {
        // SAFETY: `self` is a live `NSWindow` on the main thread; returns `NSSize`.
        unsafe { msg_send![self, contentMinSize] }
    }
    fn set_content_min_size(&self, size: NSSize) { self.set_content_min_size(size); }
    fn content_max_size(&self) -> NSSize {
        // SAFETY: `self` is a live `NSWindow` on the main thread; returns `NSSize`.
        unsafe { msg_send![self, contentMaxSize] }
    }
    fn set_content_max_size(&self, size: NSSize) { self.set_content_max_size(size); }
    fn title(&self) -> NSString { self.title() }
    fn set_title(&self, title: &NSString) { self.set_title(title); }
    fn level(&self) -> NSWindowLevel { self.level() }
    fn set_level(&self, level: NSWindowLevel) { self.set_level(level); }
    fn alpha_value(&self) -> CGFloat { self.alpha_value() }
    fn set_alpha_value(&self, alpha: CGFloat) { self.set_alpha_value(alpha); }
    fn collection_behavior(&self) -> NSWindowCollectionBehavior { self.collection_behavior() }
    fn set_collection_behavior(&self, behavior: NSWindowCollectionBehavior) {
        self.set_collection_behavior(behavior);
    }
    unsafe fn encode_restorable_state(&self, coder: &NSCoder) {
        // SAFETY: Caller guarantees `coder` is a valid writing `NSCoder` on the main thread.
        unsafe {
            let _: () = msg_send![self, encodeRestorableStateWithCoder: coder.as_ptr()];
        }
    }
    unsafe fn restore_restorable_state(&self, coder: &NSCoder) {
        // SAFETY: Caller guarantees `coder` is a valid reading `NSCoder` on the main thread.
        unsafe {
            let _: () = msg_send![self, restoreStateWithCoder: coder.as_ptr()];
        }
    }
}

/// Snapshot of Rune's explicit pre-restore window geometry and properties, re-applied right after
/// `restoreStateWithCoder:` so explicit `WindowOptions` / `App::window_placement` /
/// `App::logical_position` bounds win over archived geometry while preserving the restored Space.
struct SavedWindowState {
    frame: NSRect,
    content_min_size: NSSize,
    content_max_size: NSSize,
    title: NSString,
    level: NSWindowLevel,
    alpha_value: CGFloat,
    collection_behavior: NSWindowCollectionBehavior,
}

impl SavedWindowState {
    fn capture<T: RestorableTarget>(target: &T) -> Self {
        Self {
            frame: target.frame(),
            content_min_size: target.content_min_size(),
            content_max_size: target.content_max_size(),
            title: target.title(),
            level: target.level(),
            alpha_value: target.alpha_value(),
            collection_behavior: target.collection_behavior(),
        }
    }

    fn reapply<T: RestorableTarget>(self, target: &T) {
        if target.frame() != self.frame {
            target.set_frame(self.frame);
        }
        if target.content_min_size() != self.content_min_size {
            target.set_content_min_size(self.content_min_size);
        }
        if target.content_max_size() != self.content_max_size {
            target.set_content_max_size(self.content_max_size);
        }
        if target.title() != self.title {
            target.set_title(&self.title);
        }
        if target.level() != self.level {
            target.set_level(self.level);
        }
        if target.alpha_value().to_bits() != self.alpha_value.to_bits() {
            target.set_alpha_value(self.alpha_value);
        }
        if target.collection_behavior() != self.collection_behavior {
            target.set_collection_behavior(self.collection_behavior);
        }
    }
}

fn capture_with_target<T: RestorableTarget>(target: &T) -> Option<Vec<u8>> {
    autoreleasepool(|| {
        let archiver = NSKeyedArchiver::new_requiring_secure_coding(true);
        // SAFETY: `archiver_delegate_class` is a registered `NSObject` subclass; `+new` returns
        // a `+1` instance that stays alive until `set_delegate(None)` below.
        let delegate_raw: *mut AnyObject = unsafe { msg_send![archiver_delegate_class(), new] };
        // SAFETY: `delegate_raw` is `+1` retained per the `new` method family.
        let delegate = unsafe { Retained::from_retained(delegate_raw) }?;
        // SAFETY: `delegate` implements `NSKeyedArchiverDelegate` and outlives registration.
        unsafe { archiver.set_delegate(Some(&delegate)) };
        // SAFETY: `archiver` is an active `NSKeyedArchiver` (`NSCoder`) ready for encoding.
        unsafe { target.encode_restorable_state(&archiver) };
        archiver.finish_encoding();
        // SAFETY: Clear the unretained delegate pointer before `delegate` drops.
        unsafe { archiver.set_delegate(None) };
        let bytes = archiver.encoded_data().to_vec();
        (!bytes.is_empty()).then_some(bytes)
    })
}

fn restore_with_target<T: RestorableTarget>(target: &T, bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    autoreleasepool(|| {
        let data = NSData::with_bytes(bytes);
        let Ok(unarchiver) = NSKeyedUnarchiver::for_reading_from_data(&data) else {
            return false;
        };
        let saved = SavedWindowState::capture(target);
        // SAFETY: `unarchiver` is a valid reading `NSCoder` with `SetErrorAndReturn`.
        unsafe { target.restore_restorable_state(&unarchiver) };
        unarchiver.finish_decoding();
        saved.reapply(target);
        true
    })
}

/// Captures AppKit's opaque restorable state bytes for `window`. Must be called on the main thread.
pub(crate) fn capture(window: &winit::window::Window) -> Option<Vec<u8>> {
    if !NSThread::is_main_thread() {
        return None;
    }
    let ns = super::geometry::rune_ns_window(window)?;
    capture_with_target(&*ns)
}

/// Restores previously archived AppKit state onto `window` before its first order-in, then
/// re-applies Rune's explicit bounds and window properties. Returns `true` if `bytes` decoded.
pub(crate) fn restore(window: &winit::window::Window, bytes: &[u8]) -> bool {
    if bytes.is_empty() || !NSThread::is_main_thread() {
        return false;
    }
    let Some(ns) = super::geometry::rune_ns_window(window) else { return false };
    restore_with_target(&*ns, bytes)
}

/// Restores previously archived AppKit state directly onto `window` (an ordinary `NSWindow` or
/// adopted `NSPanel`) before its first order-in, then re-applies its pre-restore explicit bounds.
// TODO(rune-objc): Take `&rune_objc::app_kit::NSWindow` once `platform/macos.rs` migrates.
pub(crate) fn restore_ns_window(window: &objc2_app_kit::NSWindow, bytes: &[u8]) -> bool {
    if bytes.is_empty() || !NSThread::is_main_thread() {
        return false;
    }
    // SAFETY: Both `NSWindow` types are align-1 zero-sized opaque wrappers around `NSWindow *`.
    let window = unsafe { &*std::ptr::from_ref(window).cast::<NSWindow>() };
    restore_with_target(window, bytes)
}
