//! Repeated navigation must reach the view before NSMenu flashes its menu-bar title.
//! AppKit's flash can block each key equivalent for hundreds of milliseconds. Printable
//! shortcuts stay with AppKit, which owns keyboard-layout and user-equivalent matching.
#![allow(unsafe_code)]

use std::{cell::Cell, ptr::NonNull, sync::Arc};

use rune_objc::app_kit::{
    NSApplication, NSEvent, NSEventMask, NSEventModifierFlags, NSMenuDidBeginTrackingNotification,
    NSMenuDidEndTrackingNotification, NSMenuItem,
};
use rune_objc::foundation::{NSNotification, NSNotificationCenter, NSThread};
use rune_objc::{AnyObject, BOOL, NSString, RcBlock, Retained, from_objc_bool, msg_send};

#[doc(hidden)] pub type Item = (Retained<NSMenuItem>, Arc<dyn Fn() + Send + Sync>);

thread_local! {
    // AppKit can nest submenu tracking. currentMode is already nil when sendEvent calls us.
    static TRACKING_DEPTH: Cell<usize> = const { Cell::new(0) };
}

#[doc(hidden)] pub struct Monitor {
    token: Retained<AnyObject>,
    observers: Vec<Retained<AnyObject>>,
}

impl Monitor {
    #[doc(hidden)] pub fn new(items: Vec<Item>) -> Option<Self> {
        if items.is_empty() || !NSThread::is_main_thread() {
            return None;
        }
        let block = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
            let raw = event.as_ptr();
            let handled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // SAFETY: AppKit supplies a live event for this main-thread callback.
                forward(&items, unsafe { event.as_ref() })
            }))
            .unwrap_or(false);
            if handled { std::ptr::null_mut() } else { raw }
        });
        // SAFETY: main thread; AppKit copies the block, returns a retained token removed in `Drop`,
        // and the handler returns either the incoming `NSEvent *` or null.
        let token = unsafe { NSEvent::add_local_monitor(NSEventMask::KeyDown, &block) }?;
        let mut monitor = Self { token, observers: Vec::new() };
        let center = NSNotificationCenter::default_center();
        // SAFETY: AppKit exports immutable, process-lifetime notification name `NSString *` globals.
        let names = unsafe {
            [
                (NSString::retain_ptr(NSMenuDidBeginTrackingNotification), true),
                (NSString::retain_ptr(NSMenuDidEndTrackingNotification), false),
            ]
        };
        for (name, begin) in names {
            let Some(name) = name else { continue };
            let block = RcBlock::new(move |_: NonNull<NSNotification>| {
                if !NSThread::is_main_thread() {
                    return;
                }
                TRACKING_DEPTH.with(|depth| {
                    depth.set(if begin {
                        depth.get().saturating_add(1)
                    } else {
                        depth.get().saturating_sub(1)
                    });
                });
            });
            // SAFETY: nil object/queue observes AppKit's synchronous tracking notifications.
            // The sendable block captures only a bool and touches the main-thread cell there;
            // the returned token is owned by this monitor and removed in `Drop`.
            let observer = unsafe { center.add_observer_for_name(Some(&name), None, None, &block) };
            monitor.observers.push(observer);
        }
        Some(monitor)
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        // SAFETY: this token came from `NSEvent::add_local_monitor` on this thread.
        unsafe { NSEvent::remove_monitor(&self.token) };
        let center = NSNotificationCenter::default_center();
        for observer in &self.observers {
            center.remove_observer(observer);
        }
        TRACKING_DEPTH.with(|depth| depth.set(0));
    }
}

fn item_is_enabled(item: &NSMenuItem) -> bool {
    // SAFETY: `item` is a live `NSMenuItem`; `-isEnabled` returns `BOOL`.
    let ok: BOOL = unsafe { msg_send![item, isEnabled] };
    from_objc_bool(ok)
}

fn item_is_hidden(item: &NSMenuItem) -> bool {
    // SAFETY: `item` is a live `NSMenuItem`; `-isHidden` returns `BOOL`.
    let ok: BOOL = unsafe { msg_send![item, isHidden] };
    from_objc_bool(ok)
}

fn item_parent(item: &NSMenuItem) -> Option<Retained<NSMenuItem>> {
    // SAFETY: the owning native menu keeps the hierarchy alive on the main thread;
    // `-parentItem` returns a nullable `+0` `NSMenuItem *`.
    let raw: *mut NSMenuItem = unsafe { msg_send![item, parentItem] };
    // SAFETY: `raw` is null or a live `NSMenuItem *`.
    unsafe { Retained::retain_raw(raw) }
}

/// A native submenu can be disabled or hidden after the menu was installed.
#[doc(hidden)] pub fn available(item: &NSMenuItem) -> bool {
    if !item_is_enabled(item) || item_is_hidden(item) {
        return false;
    }
    let mut parent = item_parent(item);
    while let Some(item) = parent {
        if !item_is_enabled(&item) || item_is_hidden(&item) {
            return false;
        }
        parent = item_parent(&item);
    }
    true
}

fn forward(items: &[Item], event: &NSEvent) -> bool {
    if !event.is_a_repeat().unwrap_or(false) || TRACKING_DEPTH.with(|depth| depth.get() > 0) {
        return false;
    }
    if !NSThread::is_main_thread() {
        return false;
    }
    // SAFETY: `NSThread::is_main_thread()` confirmed main-thread execution above.
    let app = unsafe { NSApplication::shared_application() };
    // SAFETY: `app` is a live `NSApplication` on the main thread; `-modalWindow` returns nullable `NSWindow *`.
    let modal: *mut AnyObject = unsafe { msg_send![&app, modalWindow] };
    if !modal.is_null() {
        return false;
    }
    let Some(chars) = event.characters_ignoring_modifiers() else { return false };
    let chars = chars.to_string();
    // AppKit reports Shift-Tab as NSBackTabCharacter; menu equivalents still store Tab.
    let chars = if chars == "\u{19}" { "\t" } else { chars.as_str() };
    // Named navigation keys have layout-independent characters. Leave printable
    // equivalents (including shifted punctuation) to AppKit's layout translation.
    if !matches!(
        chars,
        "\t" | "\u{f700}" | "\u{f701}" | "\u{f702}" | "\u{f703}" | "\u{f729}" | "\u{f72b}"
            | "\u{f72c}" | "\u{f72d}"
    ) {
        return false;
    }
    let mask = super::key_equivalent::SHIFT
        | super::key_equivalent::CONTROL
        | super::key_equivalent::OPTION
        | super::key_equivalent::COMMAND;
    let flags = event.modifier_flags().0 & mask;
    let Some((_, run)) = items.iter().find(|(item, _)| {
        // System Settings can replace an item's shortcut; AppKit owns those overrides.
        // SAFETY: `item` is a live `NSMenuItem`; `-userKeyEquivalent` returns `+0` `NSString *`.
        let raw_user_key: *const AnyObject = unsafe { msg_send![item, userKeyEquivalent] };
        // SAFETY: `raw_user_key` is null or a live `NSString *`.
        if unsafe { NSString::retain_ptr(raw_user_key) }.is_some_and(|s| !s.is_empty()) {
            return false;
        }
        // SAFETY: `item` is a live `NSMenuItem`; `-keyEquivalentModifierMask` returns `NSUInteger`.
        let item_mask: NSEventModifierFlags = unsafe { msg_send![item, keyEquivalentModifierMask] };
        available(item)
            && item_mask.0 & mask == flags
            && item.key_equivalent().to_string() == chars
    }) else {
        return false;
    };
    super::standard_macos::defer_event(event, run.clone())
}
