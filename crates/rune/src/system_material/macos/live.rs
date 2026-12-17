//! `CATransaction` scoping and the live-resize observer for [`super::Materials`].

use crate::system_material::PresentFlag;
use rune_objc::foundation::{NSNotification, NSNotificationCenter};
use rune_objc::{
    AnyObject, Class, NSString, RcBlock, Retained, Weak, YES, autoreleasepool, lookup_class,
    msg_send, objc_bool,
};
use std::ptr::NonNull;
use std::{cell::Cell, rc::Rc};

/// An open `CATransaction`, committed once: by `commit`, or on drop when `sync` or the present
/// panics, so `begin` is always balanced.
pub(super) struct Transaction(Option<&'static Class>);

impl Transaction {
    pub(super) fn begin(class: Option<&'static Class>) -> Self {
        if let Some(t) = class {
            // SAFETY: CATransaction class methods on the main thread, balanced by `commit`.
            unsafe {
                let (): () = msg_send![t, begin];
                let (): () = msg_send![t, setDisableActions: YES];
            }
        }
        Self(class)
    }

    pub(super) fn commit(&mut self) {
        if let Some(t) = self.0.take() {
            // SAFETY: closes the transaction `begin` opened.
            unsafe {
                let (): () = msg_send![t, commit];
            }
        }
    }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        self.commit();
    }
}

fn watch_live_end_inner(
    window: &AnyObject,
    layer: &Retained<AnyObject>,
    flag: Rc<Cell<PresentFlag>>,
) -> Option<Retained<AnyObject>> {
    let _ = lookup_class(c"NSNotificationCenter")?;
    let weak = Weak::from_retained(layer);
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        let mut f = flag.get();
        let change = f.live(false);
        flag.set(f);
        if let (Some(on), Some(layer)) = (change, weak.load()) {
            // SAFETY: a live CAMetalLayer on the main thread.
            unsafe {
                let (): () = msg_send![&layer, setPresentsWithTransaction: objc_bool(on)];
            }
        }
    });
    let name = NSString::from_str("NSWindowDidEndLiveResizeNotification");
    autoreleasepool(|| {
        let center = NSNotificationCenter::default_center();
        // SAFETY: main thread; AppKit posts `NSWindowDidEndLiveResizeNotification` on the main
        // thread for `window`, so captured `Rc` and `Weak` stay on the main thread.
        // `add_observer_for_name` copies `block` and retains the returned `+0` observer token
        // before the pool drains, and `Materials::drop` removes it via `unwatch_live_end`.
        Some(unsafe { center.add_observer_for_name(Some(&name), Some(window), None, &block) })
    })
}

fn unwatch_live_end_inner(token: &AnyObject) {
    if lookup_class(c"NSNotificationCenter").is_none() {
        return;
    }
    NSNotificationCenter::default_center().remove_observer(token);
}

/// Turns `presentsWithTransaction` off when AppKit ends the user's live resize: winit sends
/// no event for `windowDidEndLiveResize:`, so an idle window draws no frame after mouse-up.
pub(in crate::system_material) fn watch_live_end(
    window: &AnyObject,
    layer: &Retained<AnyObject>,
    flag: Rc<Cell<PresentFlag>>,
) -> Option<Retained<AnyObject>> {
    watch_live_end_inner(window, layer, flag)
}

pub(in crate::system_material) fn unwatch_live_end(token: &AnyObject) {
    unwatch_live_end_inner(token);
}
