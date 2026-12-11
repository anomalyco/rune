//! `CATransaction` scoping and the live-resize observer for [`super::Materials`].

use crate::system_material::PresentFlag;
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use std::{cell::Cell, rc::Rc};

/// An open `CATransaction`, committed once: by `commit`, or on drop when `sync` or the present
/// panics, so `begin` is always balanced.
pub(super) struct Transaction(Option<&'static AnyClass>);

impl Transaction {
    pub(super) fn begin(class: Option<&'static AnyClass>) -> Self {
        if let Some(t) = class {
            // SAFETY: CATransaction class methods on the main thread, balanced by `commit`.
            unsafe { let _: () = msg_send![t, begin]; let _: () = msg_send![t, setDisableActions: true]; }
        }
        Self(class)
    }

    pub(super) fn commit(&mut self) {
        if let Some(t) = self.0.take() {
            // SAFETY: closes the transaction `begin` opened.
            unsafe { let _: () = msg_send![t, commit]; }
        }
    }
}

impl Drop for Transaction {
    fn drop(&mut self) { self.commit(); }
}

/// Turns `presentsWithTransaction` off when AppKit ends the user's live resize: winit sends
/// no event for `windowDidEndLiveResize:`, so an idle window draws no frame after mouse-up.
pub(in crate::system_material) fn watch_live_end(window: &AnyObject, layer: &Retained<AnyObject>, flag: Rc<Cell<PresentFlag>>) -> Option<Retained<AnyObject>> {
    let center = AnyClass::get(c"NSNotificationCenter")?;
    let weak = objc2::rc::Weak::from_retained(layer);
    let block = block2::RcBlock::new(move |_: *mut AnyObject| {
        let mut f = flag.get();
        let change = f.live(false);
        flag.set(f);
        if let (Some(on), Some(layer)) = (change, weak.load()) {
            // SAFETY: a live CAMetalLayer on the main thread.
            unsafe { let _: () = msg_send![&*layer, setPresentsWithTransaction: Bool::new(on)]; }
        }
    });
    let name = objc2_foundation::NSString::from_str("NSWindowDidEndLiveResizeNotification");
    // SAFETY: main thread; `Materials::drop` removes the returned observer token.
    unsafe {
        let center: Retained<AnyObject> = msg_send![center, defaultCenter];
        msg_send![&*center, addObserverForName: &*name, object: window,
            queue: std::ptr::null::<AnyObject>(), usingBlock: &*block]
    }
}

pub(in crate::system_material) fn unwatch_live_end(token: &AnyObject) {
    let Some(center) = AnyClass::get(c"NSNotificationCenter") else { return };
    // SAFETY: removes an observer `watch_live_end` added on the main thread.
    unsafe {
        let center: Retained<AnyObject> = msg_send![center, defaultCenter];
        let _: () = msg_send![&*center, removeObserver: token];
    }
}
