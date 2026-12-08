//! iOS push clipboard watcher over `NSNotificationCenter.defaultCenter` observing
//! `UIPasteboardChangedNotification` and `UIPasteboardRemovedNotification` (metadata-only; never
//! reads pasteboard contents or triggers the iOS 16+ paste banner).

#![allow(unsafe_code)]

use std::panic::{AssertUnwindSafe, catch_unwind};

use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_foundation::NSString;

use super::EmitFn;

struct SendObservers {
    center: Retained<AnyObject>,
    tokens: Vec<Retained<AnyObject>>,
}

// SAFETY: Foundation's `NSNotificationCenter` and opaque observer tokens returned by
// `addObserverForName:object:queue:usingBlock:` are documented thread-safe for removal from any
// thread on iOS 9+.
unsafe impl Send for SendObservers {}

/// Active iOS `UIPasteboard` notification observers, removed on `Drop`.
pub(super) struct IosClipboardWatch {
    observers: SendObservers,
}

impl IosClipboardWatch {
    pub(super) fn start(emit: EmitFn) -> Option<(Self, Option<u64>)> {
        let cls = AnyClass::get(c"NSNotificationCenter")?;
        // SAFETY: `defaultCenter` is a Foundation singleton that lives for the process lifetime.
        let center: Option<Retained<AnyObject>> = unsafe { msg_send![cls, defaultCenter] };
        let center = center?;
        let mut tokens = Vec::new();
        for name in ["UIPasteboardChangedNotification", "UIPasteboardRemovedNotification"] {
            let emit = emit.clone();
            if let Some(token) = add_observer(&center, name, move || {
                emit(crate::clipboard::ios::revision());
            }) {
                tokens.push(token);
            }
        }
        if tokens.is_empty() {
            return None;
        }
        let initial = crate::clipboard::ios::revision();
        Some((Self { observers: SendObservers { center, tokens } }, initial))
    }
}

fn add_observer(
    center: &AnyObject,
    name: &str,
    handler: impl Fn() + 'static,
) -> Option<Retained<AnyObject>> {
    let block = block2::RcBlock::new(move |_: *mut AnyObject| {
        if catch_unwind(AssertUnwindSafe(&handler)).is_err() {
            eprintln!("rune: iOS clipboard notification callback panicked");
        }
    });
    let ns_name = NSString::from_str(name);
    // SAFETY: `center` is a live `NSNotificationCenter`; `addObserverForName:object:queue:usingBlock:`
    // copies `block` and returns a retained opaque observer token removed in `Drop`.
    unsafe {
        msg_send![
            center,
            addObserverForName: &*ns_name,
            object: std::ptr::null::<AnyObject>(),
            queue: std::ptr::null::<AnyObject>(),
            usingBlock: &*block
        ]
    }
}

impl Drop for IosClipboardWatch {
    fn drop(&mut self) {
        for token in self.observers.tokens.drain(..) {
            // SAFETY: `token` was returned by `self.observers.center`'s
            // `addObserverForName:object:queue:usingBlock:`.
            unsafe {
                let _: () = msg_send![&*self.observers.center, removeObserver: &*token];
            }
        }
    }
}
