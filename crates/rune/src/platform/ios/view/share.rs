//! Native iOS share sheet presentation (`UIActivityViewController`).

#![allow(unsafe_code)]

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;

use rune_objc::foundation::{NSMutableArray, NSString, NSURL};
use rune_objc::{
    AnyObject, BOOL, CGPoint, CGRect, CGSize, RcBlock, Retained, YES, autoreleasepool,
    from_objc_bool, lookup_class, msg_send,
};

use crate::platform::ios::files::presenting_view_controller;
use crate::platform::ios::host::objc::read_nsstring_opt;
use crate::share::{ShareError, Shown};

/// Presents a native `UIActivityViewController` over `view`'s topmost view controller.
///
/// Must be called on the UIKit main thread without holding `RuneView`'s `RefCell` borrow.
pub(super) unsafe fn present(view: &AnyObject, shown: Shown) {
    let Shown { share, anchor, reply } = shown;
    // SAFETY: caller guarantees the UIKit main thread and a live `RuneView` (`UIView`).
    let Some(presenter) = (unsafe { presenting_view_controller(view) }) else {
        reply.send(Err(ShareError::Failed("the view is on no screen".into())));
        return;
    };
    let Some(activity_cls) = lookup_class(c"UIActivityViewController") else {
        reply.send(Err(ShareError::Failed("UIActivityViewController unavailable".into())));
        return;
    };
    let done = RcBlock::new(
        move |activity: *mut AnyObject, completed: BOOL, _items: *mut AnyObject, error: *mut AnyObject| {
            let res = catch_unwind(AssertUnwindSafe(|| {
                // SAFETY: UIKit invokes `completionWithItemsHandler` on the main thread with an
                // optional `UIActivityType` (`NSString`) and optional `NSError` valid for the call.
                let result = unsafe {
                    if !error.is_null() {
                        let what: *const AnyObject = msg_send![error, localizedDescription];
                        Err(ShareError::Failed(read_nsstring_opt(what).unwrap_or_default()))
                    } else if from_objc_bool(completed) {
                        Ok(Some(read_nsstring_opt(activity).unwrap_or_default()))
                    } else {
                        Ok(None)
                    }
                };
                reply.send(result);
            }));
            if res.is_err() {
                rune_core::eprintln_lossy!("rune: share sheet completion handler panicked");
            }
        },
    );
    autoreleasepool(|| {
        let ns_text = share.text.as_deref().filter(|t| !t.is_empty()).map(NSString::from_str);
        let ns_url = share
            .url
            .as_deref()
            .and_then(|url| NSURL::with_string(&NSString::from_str(url)));
        let ns_files: Vec<Retained<NSURL>> = share
            .files
            .iter()
            .filter_map(|f| f.to_str())
            .filter_map(|file| NSURL::file_url_with_path(&NSString::from_str(file)))
            .collect();
        // SAFETY: main-thread UIKit presentation. `UIActivityViewController` copies `done` and
        // invokes it on dismissal or completion. On iPad, `popoverPresentationController` is
        // non-nil and anchored to `view` at `rect`.
        unsafe {
            let items = NSMutableArray::new();
            if let Some(ref item) = ns_text {
                let _: () = msg_send![&*items, addObject: item.as_objc_ptr()];
            }
            if let Some(ref item) = ns_url {
                let _: () = msg_send![&*items, addObject: item.as_objc_ptr()];
            }
            for item in &ns_files {
                let _: () = msg_send![&*items, addObject: item.as_objc_ptr()];
            }
            let alloc: *mut AnyObject = msg_send![activity_cls, alloc];
            let raw: *mut AnyObject = msg_send![
                alloc,
                initWithActivityItems: items.as_ptr(),
                applicationActivities: ptr::null::<AnyObject>()
            ];
            let Some(controller) = Retained::from_retained(raw) else {
                return;
            };
            let _: () = msg_send![&*controller, setCompletionWithItemsHandler: done.as_ptr()];
            let popover_raw: *mut AnyObject =
                msg_send![&*controller, popoverPresentationController];
            if let Some(popover) = Retained::retain_raw(popover_raw) {
                let bounds: CGRect = msg_send![view, bounds];
                let rect = match anchor {
                    Some([x, y, w, h]) => CGRect::new(
                        CGPoint::new(f64::from(x), f64::from(y)),
                        CGSize::new(f64::from(w), f64::from(h)),
                    ),
                    None => CGRect::new(
                        CGPoint::new(bounds.size.width / 2.0, bounds.size.height / 2.0),
                        CGSize::new(0.0, 0.0),
                    ),
                };
                let _: () = msg_send![&*popover, setSourceView: ptr::from_ref(view)];
                let _: () = msg_send![&*popover, setSourceRect: rect];
                if anchor.is_none() {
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
