//! Native iOS Look Up dictionary presentation (`UIReferenceLibraryViewController`).

#![allow(unsafe_code)]

use block2::Block;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{msg_send, sel};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::NSString;

use crate::LookUpRequest;
use crate::platform::ios::files::presenting_view_controller;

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
    let Some(cls) = AnyClass::get(c"UIReferenceLibraryViewController") else {
        return;
    };
    // SAFETY: verifying initializer availability on verified `UIReferenceLibraryViewController`.
    let has_init: bool = unsafe { msg_send![cls, instancesRespondToSelector: sel!(initWithTerm:)] };
    if !has_init {
        return;
    }
    autoreleasepool(|_| {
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
            let raw: *mut AnyObject = msg_send![alloc, initWithTerm: &*ns_term];
            let Some(controller) = Retained::from_raw(raw) else {
                return;
            };
            let has_style: bool =
                msg_send![&*controller, respondsToSelector: sel!(setModalPresentationStyle:)];
            if has_style {
                let _: () = msg_send![
                    &*controller,
                    setModalPresentationStyle: UI_MODAL_PRESENTATION_POPOVER
                ];
            }
            let popover: Option<Retained<AnyObject>> =
                msg_send![&*controller, popoverPresentationController];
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
                let _: () = msg_send![&*popover, setSourceView: view];
                let _: () = msg_send![&*popover, setSourceRect: rect];
                if !anchored {
                    let _: () = msg_send![&*popover, setPermittedArrowDirections: 0usize];
                }
            }
            let _: () = msg_send![
                presenter,
                presentViewController: &*controller,
                animated: Bool::YES,
                completion: None::<&Block<dyn Fn()>>
            ];
        }
    });
}