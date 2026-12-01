//! Capturing and restoring AppKit `NSWindow` restorable state (`NSKeyedArchiver` /
//! `NSKeyedUnarchiver` with `encodeRestorableStateWithCoder:` / `restoreStateWithCoder:`) so
//! macOS windows reopen on their saved Space while keeping Rune's explicit window bounds in
//! charge.

#![allow(unsafe_code)]

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, ClassType, MainThreadMarker, define_class, msg_send, sel};
use objc2_app_kit::{NSResponder, NSWindow, NSWindowCollectionBehavior, NSWindowLevel};
use objc2_core_foundation::CGFloat;
use objc2_foundation::{
    NSCoder, NSData, NSKeyedArchiver, NSKeyedArchiverDelegate, NSKeyedUnarchiver, NSObject,
    NSRect, NSSize, NSString,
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
    let is_responder: Bool = unsafe { msg_send![object, isKindOfClass: NSResponder::class()] };
    if is_responder.as_bool() {
        return false;
    }
    // SAFETY: `respondsToSelector:` is an `NSObject` method taking a selector and returning `BOOL`.
    let can_encode: Bool = unsafe { msg_send![object, respondsToSelector: sel!(encodeWithCoder:)] };
    if !can_encode.as_bool() {
        return false;
    }
    if archiver.requiresSecureCoding() {
        // SAFETY: `classForKeyedArchiver` returns an `Option<&AnyClass>` on any `NSObject`.
        let cls: Option<&AnyClass> = unsafe { msg_send![object, classForKeyedArchiver] };
        let cls = cls.unwrap_or_else(|| object.class());
        // SAFETY: Checking `+supportsSecureCoding` on the class before sending it.
        let has_sel: Bool = unsafe { msg_send![cls, respondsToSelector: sel!(supportsSecureCoding)] };
        if !has_sel.as_bool() {
            return false;
        }
        // SAFETY: `cls` answered `respondsToSelector:@selector(supportsSecureCoding)` above.
        let secure: Bool = unsafe { msg_send![cls, supportsSecureCoding] };
        if !secure.as_bool() {
            return false;
        }
    }
    true
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RuneRestorableStateArchiverDelegate"]
    struct ArchiverDelegate;

    // SAFETY: `ArchiverDelegate` inherits from `NSObject`, which implements `NSObjectProtocol`.
    unsafe impl NSObjectProtocol for ArchiverDelegate {}

    // SAFETY: Selector matches `-[NSKeyedArchiverDelegate archiver:willEncodeObject:]`.
    unsafe impl NSKeyedArchiverDelegate for ArchiverDelegate {
        #[unsafe(method(archiver:willEncodeObject:))]
        fn will_encode_object(
            &self,
            archiver: &NSKeyedArchiver,
            object: &AnyObject,
        ) -> *const AnyObject {
            if should_encode_object(archiver, object) {
                object as *const AnyObject
            } else {
                std::ptr::null()
            }
        }
    }
);

/// Abstraction over `NSWindow` so unit tests can exercise real `NSKeyedArchiver` /
/// `NSKeyedUnarchiver` round-trips and explicit-bounds re-application without a WindowServer.
trait RestorableTarget {
    fn frame(&self) -> NSRect;
    fn set_frame(&self, frame: NSRect);
    fn content_min_size(&self) -> NSSize;
    fn set_content_min_size(&self, size: NSSize);
    fn content_max_size(&self) -> NSSize;
    fn set_content_max_size(&self, size: NSSize);
    fn title(&self) -> Retained<NSString>;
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
    fn set_frame(&self, frame: NSRect) { self.setFrame_display(frame, false); }
    fn content_min_size(&self) -> NSSize { self.contentMinSize() }
    fn set_content_min_size(&self, size: NSSize) { self.setContentMinSize(size); }
    fn content_max_size(&self) -> NSSize { self.contentMaxSize() }
    fn set_content_max_size(&self, size: NSSize) { self.setContentMaxSize(size); }
    fn title(&self) -> Retained<NSString> { self.title() }
    fn set_title(&self, title: &NSString) { self.setTitle(title); }
    fn level(&self) -> NSWindowLevel { self.level() }
    fn set_level(&self, level: NSWindowLevel) { self.setLevel(level); }
    fn alpha_value(&self) -> CGFloat { self.alphaValue() }
    fn set_alpha_value(&self, alpha: CGFloat) { self.setAlphaValue(alpha); }
    fn collection_behavior(&self) -> NSWindowCollectionBehavior { self.collectionBehavior() }
    fn set_collection_behavior(&self, behavior: NSWindowCollectionBehavior) {
        self.setCollectionBehavior(behavior);
    }
    unsafe fn encode_restorable_state(&self, coder: &NSCoder) {
        // SAFETY: Caller guarantees `coder` is a valid writing `NSCoder` on the main thread.
        unsafe { self.encodeRestorableStateWithCoder(coder) };
    }
    unsafe fn restore_restorable_state(&self, coder: &NSCoder) {
        // SAFETY: Caller guarantees `coder` is a valid reading `NSCoder` on the main thread.
        unsafe { self.restoreStateWithCoder(coder) };
    }
}

/// Snapshot of Rune's explicit pre-restore window geometry and properties, re-applied right after
/// `restoreStateWithCoder:` so explicit `WindowOptions` / `App::window_placement` /
/// `App::logical_position` bounds win over archived geometry while preserving the restored Space.
struct SavedWindowState {
    frame: NSRect,
    content_min_size: NSSize,
    content_max_size: NSSize,
    title: Retained<NSString>,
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
    autoreleasepool(|_| {
        let archiver = NSKeyedArchiver::initRequiringSecureCoding(NSKeyedArchiver::alloc(), true);
        // SAFETY: `ArchiverDelegate` is a registered `NSObject` subclass; `+new` returns a
        // retained instance that stays alive until `setDelegate(None)` below.
        let delegate: Retained<ArchiverDelegate> = unsafe { msg_send![ArchiverDelegate::class(), new] };
        let proto = ProtocolObject::from_ref(&*delegate);
        // SAFETY: `delegate` outlives its unretained registration on `archiver`.
        unsafe { archiver.setDelegate(Some(proto)); }
        // SAFETY: `archiver` is an active `NSKeyedArchiver` (`NSCoder`) ready for encoding.
        unsafe { target.encode_restorable_state(&archiver); }
        archiver.finishEncoding();
        // SAFETY: Clear the unretained delegate pointer before `delegate` drops.
        unsafe { archiver.setDelegate(None); }
        let bytes = archiver.encodedData().to_vec();
        (!bytes.is_empty()).then_some(bytes)
    })
}

fn restore_with_target<T: RestorableTarget>(target: &T, bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    autoreleasepool(|_| {
        let data = NSData::with_bytes(bytes);
        // SAFETY: `initForReadingFromData_error` returns `Err` for invalid archives and enables
        // `requiresSecureCoding` and `NSDecodingFailurePolicy::SetErrorAndReturn`.
        let Ok(unarchiver) = (unsafe {
            NSKeyedUnarchiver::initForReadingFromData_error(NSKeyedUnarchiver::alloc(), &data)
        }) else {
            return false;
        };
        let saved = SavedWindowState::capture(target);
        // SAFETY: `unarchiver` is a valid reading `NSCoder` with `SetErrorAndReturn`.
        unsafe {
            target.restore_restorable_state(&unarchiver);
            unarchiver.finishDecoding();
        }
        saved.reapply(target);
        true
    })
}

/// Captures AppKit's opaque restorable state bytes for `window`. Must be called on the main thread.
pub(crate) fn capture(window: &winit::window::Window) -> Option<Vec<u8>> {
    MainThreadMarker::new()?;
    let ns = super::ns_window(window)?;
    capture_with_target(&*ns)
}

/// Restores previously archived AppKit state onto `window` before its first order-in, then
/// re-applies Rune's explicit bounds and window properties. Returns `true` if `bytes` decoded.
pub(crate) fn restore(window: &winit::window::Window, bytes: &[u8]) -> bool {
    if bytes.is_empty() || MainThreadMarker::new().is_none() {
        return false;
    }
    let Some(ns) = super::ns_window(window) else { return false };
    restore_ns_window(&ns, bytes)
}

/// Restores previously archived AppKit state directly onto `window` (an ordinary `NSWindow` or
/// adopted `NSPanel`) before its first order-in, then re-applies its pre-restore explicit bounds.
pub(crate) fn restore_ns_window(window: &NSWindow, bytes: &[u8]) -> bool {
    if bytes.is_empty() || MainThreadMarker::new().is_none() {
        return false;
    }
    restore_with_target(window, bytes)
}
