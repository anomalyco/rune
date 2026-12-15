//! Dynamic `NSWindow` focus-forwarder helper for windowing backends that focus the window rather
//! than its content view.

#![allow(unsafe_code)]

use std::ffi::CString;
use std::ptr::null_mut;

use objc2::encode::{Encode, EncodeArguments, EncodeReturn, Encoding};
use objc2::ffi::class_addMethod;
use objc2::runtime::{AnyClass, AnyObject, MethodImplementation, Sel};
use objc2::{Message, msg_send, sel};
use objc2_app_kit::NSWindow;

extern "C" fn focus_forwarder(this: &NSWindow, _cmd: Sel) -> *mut AnyObject {
    this.contentView().map_or_else(null_mut, |view| {
        // SAFETY: `view` is the window's live content `NSView`; `accessibilityFocusedUIElement`
        // takes no arguments and returns an autoreleased `id` (or nil).
        unsafe { msg_send![&*view, accessibilityFocusedUIElement] }
    })
}

/// Modifies the specified `NSWindow` subclass to forward `accessibilityFocusedUIElement` to its
/// content view.
///
/// # Safety
///
/// The caller must ensure this crate is never unloaded from the process (as `class_addMethod` is
/// irreversible) and that `class_name` names a registered `NSWindow` subclass.
pub unsafe fn add_focus_forwarder_to_window_class(class_name: &str) {
    let class_name = CString::new(class_name).unwrap();
    let class = AnyClass::get(&class_name).unwrap();
    // SAFETY: caller guarantees `class` is a valid `NSWindow` subclass and the IMP stays resident.
    unsafe {
        add_method(
            class as *const AnyClass as *mut AnyClass,
            sel!(accessibilityFocusedUIElement),
            focus_forwarder as unsafe extern "C" fn(_, _) -> _,
        );
    }
}

unsafe fn add_method<T, F>(class: *mut AnyClass, sel: Sel, func: F)
where
    T: Message + ?Sized,
    F: MethodImplementation<Callee = T>,
{
    let encs = F::Arguments::ENCODINGS;
    let sel_args = count_args(sel);
    assert_eq!(
        sel_args,
        encs.len(),
        "Selector {:?} accepts {} arguments, but function accepts {}",
        sel,
        sel_args,
        encs.len(),
    );

    let types = method_type_encoding(&F::Return::ENCODING_RETURN, encs);
    // SAFETY: `class` is a valid Objective-C class, `sel` matches `F`'s argument count, and
    // `types` is a valid NUL-terminated Objective-C type encoding string.
    let success = unsafe { class_addMethod(class, sel, func.__imp(), types.as_ptr()) };
    assert!(success.as_bool(), "Failed to add method {sel:?}");
}

fn count_args(sel: Sel) -> usize {
    sel.name().to_bytes().iter().filter(|&&b| b == b':').count()
}

fn method_type_encoding(ret: &Encoding, args: &[Encoding]) -> CString {
    use core::fmt::Write;
    let mut types = format!("{}{}{}", ret, <*mut AnyObject>::ENCODING, Sel::ENCODING);
    for enc in args {
        write!(&mut types, "{enc}").unwrap();
    }
    CString::new(types).unwrap()
}