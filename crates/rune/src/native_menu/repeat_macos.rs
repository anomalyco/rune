//! Repeated navigation must reach the view before NSMenu flashes its menu-bar title.
//! AppKit's flash can block each key equivalent for hundreds of milliseconds. Printable
//! shortcuts stay with AppKit, which owns keyboard-layout and user-equivalent matching.
#![allow(unsafe_code)]

use std::{cell::Cell, ptr::NonNull, sync::Arc};
use objc2::{ClassType, MainThreadMarker, msg_send, rc::Retained, runtime::ProtocolObject};
use objc2_app_kit::{NSApplication, NSEvent, NSMenuDidBeginTrackingNotification, NSMenuDidEndTrackingNotification, NSMenuItem};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSObject, NSObjectProtocol};

pub(super) type Item = (Retained<NSMenuItem>, Arc<dyn Fn() + Send + Sync>);

thread_local! {
    // AppKit can nest submenu tracking. currentMode is already nil when sendEvent calls us.
    static TRACKING_DEPTH: Cell<usize> = const { Cell::new(0) };
}

pub(super) struct Monitor {
    token: Retained<NSObject>,
    observers: Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
}

impl Monitor {
    pub(super) fn new(items: Vec<Item>) -> Option<Self> {
        if items.is_empty() { return None; }
        let _mtm = MainThreadMarker::new()?;
        let block = block2::RcBlock::new(move |event: *mut NSEvent| -> *mut NSEvent {
            let handled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // SAFETY: AppKit supplies a live event for this main-thread callback.
                unsafe { event.as_ref() }.is_some_and(|event| forward(&items, event))
            })).unwrap_or(false);
            if handled { std::ptr::null_mut() } else { event }
        });
        // SAFETY: main thread; AppKit copies the block, and Drop removes the returned token.
        let token: Option<Retained<NSObject>> = unsafe {
            msg_send![NSEvent::class(), addLocalMonitorForEventsMatchingMask: 1usize << 10, handler: &*block]
        };
        let mut monitor = Self { token: token?, observers: Vec::new() };
        let center = NSNotificationCenter::defaultCenter();
        // SAFETY: AppKit exports immutable, process-lifetime notification names.
        let names = unsafe { [(NSMenuDidBeginTrackingNotification, true), (NSMenuDidEndTrackingNotification, false)] };
        for (name, begin) in names {
            let block = block2::RcBlock::new(move |_: NonNull<NSNotification>| {
                if MainThreadMarker::new().is_none() { return; }
                TRACKING_DEPTH.with(|depth| {
                    depth.set(if begin { depth.get().saturating_add(1) } else { depth.get().saturating_sub(1) });
                });
            });
            // SAFETY: nil object/queue observes AppKit's synchronous tracking notifications.
            // The sendable block captures only a bool and touches the main-thread cell there;
            // the returned token is owned by this monitor and removed in Drop.
            let observer = unsafe { center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block) };
            monitor.observers.push(observer);
        }
        Some(monitor)
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        // SAFETY: this token came from addLocalMonitorForEventsMatchingMask on this thread.
        unsafe { let _: () = msg_send![NSEvent::class(), removeMonitor: &*self.token]; }
        let center = NSNotificationCenter::defaultCenter();
        for observer in &self.observers {
            // SAFETY: each token was registered with this notification center above.
            unsafe { center.removeObserver((**observer).as_ref()); }
        }
        TRACKING_DEPTH.with(|depth| depth.set(0));
    }
}

/// A native submenu can be disabled or hidden after the menu was installed.
pub(super) fn available(item: &NSMenuItem) -> bool {
    if !item.isEnabled() || item.isHidden() { return false; }
    // SAFETY: the owning native menu keeps the hierarchy alive; traversal is on its main thread.
    let mut parent = unsafe { item.parentItem() };
    while let Some(item) = parent {
        if !item.isEnabled() || item.isHidden() { return false; }
        // SAFETY: the same live menu hierarchy; no callbacks or mutations during traversal.
        parent = unsafe { item.parentItem() };
    }
    true
}

fn forward(items: &[Item], event: &NSEvent) -> bool {
    if !event.isARepeat() || TRACKING_DEPTH.with(|depth| depth.get() > 0) { return false; }
    let Some(mtm) = MainThreadMarker::new() else { return false };
    if NSApplication::sharedApplication(mtm).modalWindow().is_some() { return false; }
    let Some(chars) = event.charactersIgnoringModifiers() else { return false };
    let chars = chars.to_string();
    // AppKit reports Shift-Tab as NSBackTabCharacter; menu equivalents still store Tab.
    let chars = if chars == "\u{19}" { "\t" } else { chars.as_str() };
    // Named navigation keys have layout-independent characters. Leave printable
    // equivalents (including shifted punctuation) to AppKit's layout translation.
    if !matches!(chars, "\t" | "\u{f700}" | "\u{f701}" | "\u{f702}" | "\u{f703}" | "\u{f729}" | "\u{f72b}" | "\u{f72c}" | "\u{f72d}") {
        return false;
    }
    let mask = super::key_equivalent::SHIFT | super::key_equivalent::CONTROL
        | super::key_equivalent::OPTION | super::key_equivalent::COMMAND;
    let flags = event.modifierFlags().0 & mask;
    let Some((_, run)) = items.iter().find(|(item, _)| {
        // System Settings can replace an item's shortcut; AppKit owns those overrides.
        if !item.userKeyEquivalent().is_empty() { return false; }
        available(item)
            && item.keyEquivalentModifierMask().0 & mask == flags
            && item.keyEquivalent().to_string() == chars
    }) else { return false };
    super::standard_macos::defer_event(event, run.clone())
}
