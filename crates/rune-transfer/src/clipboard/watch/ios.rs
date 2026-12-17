//! iOS push clipboard watcher over `NSNotificationCenter.defaultCenter` observing
//! `UIPasteboardChangedNotification` and `UIPasteboardRemovedNotification` (metadata-only; never
//! reads pasteboard contents or triggers the iOS 16+ paste banner).

#![allow(unsafe_code)]

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::NonNull;

use rune_objc::foundation::{NSNotification, NSNotificationCenter};
use rune_objc::{AnyObject, NSString, RcBlock, Retained, autoreleasepool};

use super::EmitFn;

struct SendObservers {
    center: Retained<NSNotificationCenter>,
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
        autoreleasepool(|| {
            let center = NSNotificationCenter::default_center();
            let mut tokens = Vec::with_capacity(2);
            for name in ["UIPasteboardChangedNotification", "UIPasteboardRemovedNotification"] {
                let emit = emit.clone();
                tokens.push(add_observer(&center, name, move || {
                    emit(crate::clipboard::ios::revision());
                }));
            }
            let initial = crate::clipboard::ios::revision();
            Some((Self { observers: SendObservers { center, tokens } }, initial))
        })
    }
}

fn add_observer(
    center: &NSNotificationCenter,
    name: &str,
    handler: impl Fn() + Send + Sync + 'static,
) -> Retained<AnyObject> {
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        if catch_unwind(AssertUnwindSafe(&handler)).is_err() {
            eprintln!("rune: iOS clipboard notification callback panicked");
        }
    });
    let ns_name = NSString::from_str(name);
    // SAFETY: `center` is a live `NSNotificationCenter`, `block` captures only `Send + Sync`
    // state (`EmitFn`), nil object/queue delivers notifications synchronously on the posting
    // thread, and the returned opaque observer token is removed in `Drop`.
    unsafe { center.add_observer_for_name(Some(&ns_name), None, None, &block) }
}

impl Drop for IosClipboardWatch {
    fn drop(&mut self) {
        for token in self.observers.tokens.drain(..) {
            self.observers.center.remove_observer(&token);
        }
    }
}
