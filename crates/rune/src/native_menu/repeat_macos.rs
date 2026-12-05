//! Repeated navigation must reach the view before NSMenu flashes its menu-bar title.
//! AppKit's flash can block each key equivalent for hundreds of milliseconds. Printable
//! shortcuts stay with AppKit, which owns keyboard-layout and user-equivalent matching.
#![allow(unsafe_code)]

use std::sync::Arc;
use objc2::{ClassType, MainThreadMarker, class, msg_send, rc::Retained, runtime::AnyObject};
use objc2_app_kit::{NSEvent, NSMenuItem};
use objc2_foundation::{NSObject, NSString};

pub(super) type Item = (Retained<NSMenuItem>, Arc<dyn Fn() + Send + Sync>);

pub(super) struct Monitor {
    token: Retained<NSObject>,
}

impl Monitor {
    pub(super) fn new(items: Vec<Item>) -> Option<Self> {
        if items.is_empty() { return None; }
        let block = block2::RcBlock::new(move |event: *mut NSEvent| -> *mut NSEvent {
            // SAFETY: AppKit supplies a live event for this main-thread callback.
            let handled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                unsafe { event.as_ref() }.is_some_and(|event| forward(&items, event))
            })).unwrap_or(false);
            if handled { std::ptr::null_mut() } else { event }
        });
        let _mtm = MainThreadMarker::new()?;
        // SAFETY: main thread; AppKit copies the block, and Drop removes the returned token.
        let token: Option<Retained<NSObject>> = unsafe {
            msg_send![NSEvent::class(), addLocalMonitorForEventsMatchingMask: 1usize << 10, handler: &*block]
        };
        Some(Self { token: token? })
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        // SAFETY: this token came from addLocalMonitorForEventsMatchingMask on this thread.
        unsafe { let _: () = msg_send![NSEvent::class(), removeMonitor: &*self.token]; }
    }
}

fn forward(items: &[Item], event: &NSEvent) -> bool {
    if !event.isARepeat() { return false; }
    // Menu tracking and modal loops own their keys, even if the document remains first responder.
    // SAFETY: local event monitors run on AppKit\'s main thread; Foundation returns retained objects.
    let mode: Option<Retained<NSString>> = unsafe {
        let run_loop: Retained<AnyObject> = msg_send![class!(NSRunLoop), currentRunLoop];
        msg_send![&*run_loop, currentMode]
    };
    if mode.is_some_and(|m| m.to_string() != "kCFRunLoopDefaultMode") { return false; }
    let Some(chars) = event.charactersIgnoringModifiers() else { return false };
    let chars = chars.to_string();
    // Named navigation keys have layout-independent characters. Leave printable
    // equivalents (including shifted punctuation) to AppKit's layout translation.
    if !matches!(chars.as_str(), "\t" | "\u{f700}" | "\u{f701}" | "\u{f702}" | "\u{f703}" | "\u{f729}" | "\u{f72b}" | "\u{f72c}" | "\u{f72d}") {
        return false;
    }
    let mask = super::key_equivalent::SHIFT | super::key_equivalent::CONTROL
        | super::key_equivalent::OPTION | super::key_equivalent::COMMAND;
    let flags = event.modifierFlags().0 & mask;
    let Some((_, run)) = items.iter().find(|(item, _)| {
        // System Settings can replace an item\'s shortcut; AppKit owns those overrides.
        // SAFETY: a retained NSMenuItem on the main thread, returning an NSString or nil.
        let custom: Option<Retained<NSString>> = unsafe { msg_send![&**item, userKeyEquivalent] };
        if custom.is_some_and(|s| !s.to_string().is_empty()) { return false; }
        item.isEnabled() && !item.isHidden()
            && item.keyEquivalentModifierMask().0 & mask == flags
            && item.keyEquivalent().to_string() == chars
    }) else { return false };
    super::standard_macos::defer_event(event, run.clone())
}
