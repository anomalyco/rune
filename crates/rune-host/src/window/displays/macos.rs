//! AppKit display-change notification observer (`NSApplicationDidChangeScreenParametersNotification`)
//! so display additions, removals, scale, mode, and arrangement changes wake the event loop
//! without polling, even when no window is open.

#![allow(unsafe_code)]

use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rune_objc::app_kit::NSWorkspace;
use rune_objc::foundation::{NSNotification, NSNotificationCenter, NSThread};
use rune_objc::{AnyObject, NSString, RcBlock, Retained, autoreleasepool, lookup_class};

use crate::runtime::Waker;

/// Registered `NSNotificationCenter` observer token for screen parameter changes.
#[doc(hidden)] pub struct MacDisplayWatch {
    token: Retained<AnyObject>,
    queued: Arc<AtomicBool>,
}

impl MacDisplayWatch {
    #[doc(hidden)] pub fn new(wake: Waker) -> Option<Self> {
        if !NSThread::is_main_thread() {
            return None;
        }
        let queued = Arc::new(AtomicBool::new(false));
        let queued_cb = queued.clone();
        let block = RcBlock::new(move |_: NonNull<NSNotification>| {
            if !queued_cb.swap(true, Ordering::AcqRel) {
                wake();
            }
        });
        let name = NSString::from_str("NSApplicationDidChangeScreenParametersNotification");
        let token = autoreleasepool(|| {
            let center = NSNotificationCenter::default_center();
            // SAFETY: called on the main thread; `block` captures only `'static + Send + Sync`
            // state (`Arc<AtomicBool>` and `Waker`), and `add_observer_for_name` copies `block`
            // and retains the returned opaque observer token removed in `Drop`.
            unsafe { center.add_observer_for_name(Some(&name), None, None, &block) }
        });
        Some(Self { token, queued })
    }

    #[doc(hidden)] pub fn clear_queued(&self) {
        self.queued.store(false, Ordering::Release);
    }
}

impl Drop for MacDisplayWatch {
    fn drop(&mut self) {
        autoreleasepool(|| {
            NSNotificationCenter::default_center().remove_observer(&self.token);
        });
    }
}

/// Registered `NSWorkspace.sharedWorkspace.notificationCenter` observer token for active Space
/// changes (`NSWorkspaceActiveSpaceDidChangeNotification`), including fullscreen Space transitions.
#[doc(hidden)] pub struct MacActiveSpaceWatch {
    center: Retained<NSNotificationCenter>,
    token: Retained<AnyObject>,
    queued: Arc<AtomicBool>,
}

impl MacActiveSpaceWatch {
    #[doc(hidden)] pub fn new(wake: Waker) -> Option<Self> {
        if !NSThread::is_main_thread() {
            return None;
        }
        autoreleasepool(|| {
            let center = lookup_class(c"NSWorkspace")
                .map(|_| NSWorkspace::shared_workspace().notification_center())?;
            Some(Self::from_center(center, wake))
        })
    }

    #[doc(hidden)] pub fn from_center(center: Retained<NSNotificationCenter>, wake: Waker) -> Self {
        let queued = Arc::new(AtomicBool::new(false));
        let queued_cb = queued.clone();
        let block = RcBlock::new(move |_: NonNull<NSNotification>| {
            if !queued_cb.swap(true, Ordering::AcqRel)
                && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| wake())).is_err()
            {
                eprintln!("rune: active space notification callback panicked");
            }
        });
        let name = NSString::from_str("NSWorkspaceActiveSpaceDidChangeNotification");
        let token = autoreleasepool(|| {
            // SAFETY: `center` is a live `NSNotificationCenter`; `block` captures only
            // `'static + Send + Sync` state (`Arc<AtomicBool>` and `Waker`) and catches panics
            // before unwinding across the Objective-C ABI boundary. `add_observer_for_name` copies
            // `block` and retains the returned opaque observer token removed in `Drop`.
            unsafe { center.add_observer_for_name(Some(&name), None, None, &block) }
        });
        Self { center, token, queued }
    }

    #[doc(hidden)] pub fn clear_queued(&self) {
        self.queued.store(false, Ordering::Release);
    }
}

impl Drop for MacActiveSpaceWatch {
    fn drop(&mut self) {
        autoreleasepool(|| {
            self.center.remove_observer(&self.token);
        });
    }
}
