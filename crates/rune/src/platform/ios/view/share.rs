//! Native iOS share sheet presentation (`UIActivityViewController`).

#![allow(unsafe_code)]

use std::panic::{AssertUnwindSafe, catch_unwind};

use block2::{Block, RcBlock};
use objc2::rc::{Allocated, Retained, autoreleasepool};
use objc2::runtime::{AnyObject, Bool};
use objc2::{class, msg_send};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSString, NSURL};

use crate::platform::ios::files::presenting_view_controller;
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
    let done = RcBlock::new(
        move |activity: *mut NSString, completed: Bool, _items: *mut AnyObject, error: *mut AnyObject| {
            let res = catch_unwind(AssertUnwindSafe(|| {
                // SAFETY: UIKit invokes `completionWithItemsHandler` on the main thread with an
                // optional `UIActivityType` (`NSString`) and optional `NSError` valid for the call.
                let result = unsafe {
                    if let Some(error) = error.as_ref() {
                        let what: Retained<NSString> = msg_send![error, localizedDescription];
                        Err(ShareError::Failed(what.to_string()))
                    } else if completed.as_bool() {
                        Ok(Some(activity.as_ref().map_or_else(String::new, |a| a.to_string())))
                    } else {
                        Ok(None)
                    }
                };
                reply.send(result);
            }));
            if res.is_err() {
                eprintln!("rune: share sheet completion handler panicked");
            }
        },
    );
    autoreleasepool(|_| {
        let ns_text = share.text.as_deref().filter(|t| !t.is_empty()).map(NSString::from_str);
        let ns_url = share
            .url
            .as_deref()
            .and_then(|url| NSURL::URLWithString(&NSString::from_str(url)));
        let ns_files: Vec<Retained<NSURL>> = share
            .files
            .iter()
            .filter_map(|f| f.to_str())
            .map(|file| NSURL::fileURLWithPath(&NSString::from_str(file)))
            .collect();
        // SAFETY: main-thread UIKit presentation. `applicationActivities:` is passed as typed
        // `None::<&AnyObject>` (not a raw null pointer) so `objc2`'s type encoding matches `@`.
        // `UIActivityViewController` copies `done` and invokes it on dismissal or completion. On
        // iPad, `popoverPresentationController` is non-nil and anchored to `view` at `rect`.
        unsafe {
            let items: Retained<AnyObject> = msg_send![class!(NSMutableArray), array];
            if let Some(ref item) = ns_text {
                let _: () = msg_send![&*items, addObject: &**item];
            }
            if let Some(ref item) = ns_url {
                let _: () = msg_send![&*items, addObject: &**item];
            }
            for item in &ns_files {
                let _: () = msg_send![&*items, addObject: &**item];
            }
            let controller: Allocated<AnyObject> = msg_send![class!(UIActivityViewController), alloc];
            let controller: Retained<AnyObject> = msg_send![
                controller,
                initWithActivityItems: &*items,
                applicationActivities: None::<&AnyObject>
            ];
            let _: () = msg_send![&*controller, setCompletionWithItemsHandler: &*done];
            let popover: Option<Retained<AnyObject>> = msg_send![&*controller, popoverPresentationController];
            if let Some(popover) = popover {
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
                let _: () = msg_send![&*popover, setSourceView: view];
                let _: () = msg_send![&*popover, setSourceRect: rect];
                if anchor.is_none() {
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
