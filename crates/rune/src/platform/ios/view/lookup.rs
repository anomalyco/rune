//! Native iOS Look Up dictionary presentation (`UIReferenceLibraryViewController`).

#![allow(unsafe_code)]

use std::ptr;

use rune_objc::{
    AnyObject, BOOL, CGPoint, CGRect, CGSize, NSString, Retained, YES, autoreleasepool,
    from_objc_bool, lookup_class, msg_send, sel,
};

use crate::LookUpRequest;
use crate::platform::ios::files::presenting_view_controller;
use crate::platform::ios::host::objc::responds_to;

/// `UIModalPresentationPopover` (`7`): presents as a popover on iPad (making
/// `popoverPresentationController` non-nil) and adapts to a modal sheet on iPhone.
const UI_MODAL_PRESENTATION_POPOVER: isize = 7;

/// Presents a native `UIReferenceLibraryViewController` over `view`'s topmost view controller.
///
/// Must be called on the UIKit main thread without holding `RuneView`'s `RefCell` borrow.
pub(super) unsafe fn present(view: &AnyObject, request: LookUpRequest) {
    let Some(term) = crate::look_up::sanitize_term(request.term()) else {
        return;
    };
    // SAFETY: caller guarantees the UIKit main thread and a live `RuneView` (`UIView`).
    let Some(presenter) = (unsafe { presenting_view_controller(view) }) else {
        return;
    };
    let Some(cls) = lookup_class(c"UIReferenceLibraryViewController") else {
        return;
    };
    // SAFETY: verifying initializer availability on verified `UIReferenceLibraryViewController`.
    let has_init: BOOL = unsafe { msg_send![cls, instancesRespondToSelector: sel!(initWithTerm:)] };
    if !from_objc_bool(has_init) {
        return;
    }
    autoreleasepool(|| {
        let ns_term = NSString::from_str(&term);
        // SAFETY: main-thread UIKit presentation. `alloc`/`initWithTerm:` returns a +1 owned
        // `UIReferenceLibraryViewController` or nil. On iPad, `popoverPresentationController` is
        // configured with `sourceView`, a non-zero `sourceRect`, and `permittedArrowDirections = 0`
        // when unanchored, matching `platform/ios/view/share.rs`.
        unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            if alloc.is_null() {
                return;
            }
            let raw: *mut AnyObject = msg_send![alloc, initWithTerm: ns_term.as_objc_ptr()];
            let Some(controller) = Retained::from_retained(raw) else {
                return;
            };
            if responds_to(controller.as_ptr(), sel!(setModalPresentationStyle:)) {
                let _: () = msg_send![
                    &*controller,
                    setModalPresentationStyle: UI_MODAL_PRESENTATION_POPOVER
                ];
            }
            let popover_raw: *mut AnyObject =
                msg_send![&*controller, popoverPresentationController];
            let popover = Retained::retain_raw(popover_raw);
            if let Some(popover) = popover {
                let bounds: CGRect = msg_send![view, bounds];
                let (rect, anchored) = match request.rect() {
                    Some([x, y, w, h])
                        if x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() =>
                    {
                        (
                            CGRect::new(
                                CGPoint::new(f64::from(x), f64::from(y)),
                                CGSize::new(f64::from(w.max(1.0)), f64::from(h.max(1.0))),
                            ),
                            true,
                        )
                    }
                    _ => (
                        CGRect::new(
                            CGPoint::new(bounds.size.width / 2.0, bounds.size.height / 2.0),
                            CGSize::new(1.0, 1.0),
                        ),
                        false,
                    ),
                };
                let _: () = msg_send![&*popover, setSourceView: ptr::from_ref(view)];
                let _: () = msg_send![&*popover, setSourceRect: rect];
                if !anchored {
                    let _: () = msg_send![&*popover, setPermittedArrowDirections: 0usize];
                }
            }
            let _: () = msg_send![
                presenter,
                presentViewController: controller.as_ptr(),
                animated: YES,
                completion: ptr::null::<AnyObject>()
            ];
        }
    });
}