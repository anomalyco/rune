//! Pre-menu `KeyDown` monitor for `MenuItem::keys_first` items on macOS:
//! - Repeated navigation keys on enabled items reach the view before `NSMenu` flashes its
//!   menu-bar title (which can block each key equivalent for hundreds of milliseconds). Enabled
//!   printable shortcuts stay with AppKit, which owns keyboard-layout and user-equivalent matching.
//! - Disabled `keys_first` items reach the view with no fallback before `NSMenu` swallows their
//!   key equivalent without calling the item's action.
#![allow(unsafe_code)]

use std::{
    cell::Cell,
    ptr::{self, NonNull},
    sync::Arc,
};

use super::key_equivalent::{
    COMMAND, KeyPress, KeysFirstAction, MODIFIER_MASK, SHIFT, classify_keys_first, matches_event,
};
use rune_objc::app_kit::{
    NSApplication, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType, NSMenu,
    NSMenuDidBeginTrackingNotification, NSMenuDidEndTrackingNotification, NSMenuItem,
};
use rune_objc::foundation::{NSNotification, NSNotificationCenter, NSThread};
use rune_objc::{AnyObject, BOOL, NSString, RcBlock, Retained, from_objc_bool, msg_send, sel};

#[doc(hidden)] pub type ActionFn = Arc<dyn Fn() + Send + Sync>;
#[doc(hidden)] pub type Item = (Retained<NSMenuItem>, Option<ActionFn>);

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

pub(super) fn item_is_enabled(item: &NSMenuItem) -> bool {
    // SAFETY: `item` is a live `NSMenuItem`; `-isEnabled` returns `BOOL`.
    let ok: BOOL = unsafe { msg_send![item, isEnabled] };
    from_objc_bool(ok)
}

pub(super) fn item_is_hidden(item: &NSMenuItem) -> bool {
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

fn item_modifier_mask(item: &NSMenuItem) -> NSEventModifierFlags {
    // SAFETY: `item` is a live `NSMenuItem`; `-keyEquivalentModifierMask` returns `NSUInteger`.
    unsafe { msg_send![item, keyEquivalentModifierMask] }
}

pub(super) fn has_user_key_equivalent(item: &NSMenuItem) -> bool {
    // System Settings can replace an item's shortcut; AppKit owns those overrides.
    // SAFETY: `item` is a live `NSMenuItem`; `-userKeyEquivalent` returns `+0` `NSString *`.
    let raw_user_key: *const AnyObject = unsafe { msg_send![item, userKeyEquivalent] };
    // SAFETY: `raw_user_key` is null or a live `NSString *`.
    unsafe { NSString::retain_ptr(raw_user_key) }.is_some_and(|s| !s.is_empty())
}

/// Whether `item` and every enclosing menu item are visible (not hidden).
#[doc(hidden)] pub fn visible(item: &NSMenuItem) -> bool {
    if item_is_hidden(item) {
        return false;
    }
    let mut parent = item_parent(item);
    while let Some(item) = parent {
        if item_is_hidden(&item) {
            return false;
        }
        parent = item_parent(&item);
    }
    true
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

fn characters_by_applying_modifiers(event: &NSEvent, mods: NSEventModifierFlags) -> Option<String> {
    if !matches!(event.event_type(), NSEventType::KeyDown | NSEventType::KeyUp) {
        return None;
    }
    // SAFETY: `event` is a live key `NSEvent`; `respondsToSelector:` guards the macOS
    // 10.15+ `charactersByApplyingModifiers:` selector.
    let supported: BOOL =
        unsafe { msg_send![event, respondsToSelector: sel!(charactersByApplyingModifiers:)] };
    if !from_objc_bool(supported) {
        return None;
    }
    // SAFETY: verified above that `event` is a `KeyDown`/`KeyUp` `NSEvent` responding to
    // `charactersByApplyingModifiers:`, which returns a nullable `+0` `NSString *`.
    let raw: *const AnyObject = unsafe { msg_send![event, charactersByApplyingModifiers: mods] };
    // SAFETY: `raw` is null or a live `NSString *`.
    unsafe { NSString::retain_ptr(raw) }.map(|s| s.to_string_utf8())
}

/// Returns `event`'s shortcut-matching characters, honoring the active layout's `⌘` layer when
/// `Command` is held and changes the key's character (for example "Dvorak - QWERTY ⌘", Cyrillic,
/// Hebrew, Arabic, or Greek). Falls back to `charactersIgnoringModifiers` when the layout does
/// not switch the key under `⌘`, preserving shifted punctuation (such as `⌘⇧=` -> `"+"` on US)
/// and synthesized events.
pub(crate) fn command_aware_characters(event: &NSEvent) -> Option<String> {
    let flags = event.modifier_flags().0;
    if flags & COMMAND != 0 {
        let is_printable = |s: &str| !s.is_empty() && !s.chars().any(char::is_control);
        if let Some(cmd) =
            characters_by_applying_modifiers(event, NSEventModifierFlags(COMMAND))
                .filter(|s| is_printable(s))
        {
            let base = characters_by_applying_modifiers(event, NSEventModifierFlags::empty());
            if base.as_deref() != Some(cmd.as_str()) {
                if flags & SHIFT != 0
                    && let Some(shifted) = characters_by_applying_modifiers(
                        event,
                        NSEventModifierFlags(COMMAND | SHIFT),
                    )
                    .filter(|s| is_printable(s) && s.as_str() != cmd.as_str())
                {
                    return Some(shifted);
                }
                return Some(cmd);
            }
        }
    }
    event.characters_ignoring_modifiers().map(|s| s.to_string_utf8())
}

fn unshifted_characters(event: &NSEvent, flags: usize) -> Option<String> {
    if flags & SHIFT == 0 {
        return None;
    }
    // Keep Command so layouts that switch to QWERTY under ⌘ report the same base character
    // AppKit matches for the menu equivalent.
    characters_by_applying_modifiers(event, NSEventModifierFlags(flags & COMMAND))
}

enum Scan {
    Continue,
    EnabledBefore,
    ReachedTarget,
}

fn contains_item(menu: &NSMenu, target: &NSMenuItem) -> bool {
    let mut cur = item_parent(target);
    while let Some(parent) = cur {
        if parent.submenu().is_some_and(|sub| ptr::eq(sub.as_ptr(), menu.as_ptr())) {
            return true;
        }
        cur = item_parent(&parent);
    }
    false
}

/// Checks whether an enabled, visible item in `menu` matches `press` ahead of `target`, so a
/// disabled `keys_first` item never pre-empts an earlier enabled binding of the same shortcut.
fn scan_before(menu: &NSMenu, target: &NSMenuItem, press: KeyPress<'_>) -> Scan {
    for i in 0..menu.number_of_items() {
        let Some(item) = menu.item_at_index(i) else { continue };
        if item_is_hidden(&item) {
            continue;
        }
        if ptr::eq(item.as_ptr(), target.as_ptr()) {
            return Scan::ReachedTarget;
        }
        if let Some(submenu) = item.submenu() {
            if !item_is_enabled(&item) {
                if contains_item(&submenu, target) {
                    return Scan::ReachedTarget;
                }
                continue;
            }
            match scan_before(&submenu, target, press) {
                Scan::Continue => {}
                done => return done,
            }
        } else if item_is_enabled(&item) {
            let key = item.key_equivalent().to_string();
            let mask = item_modifier_mask(&item).0;
            if matches_event(&key, mask, press) {
                return Scan::EnabledBefore;
            }
        }
    }
    Scan::Continue
}

fn forward(items: &[Item], event: &NSEvent) -> bool {
    if TRACKING_DEPTH.with(|depth| depth.get() > 0) || !NSThread::is_main_thread() {
        return false;
    }
    // SAFETY: `NSThread::is_main_thread()` confirmed main-thread execution above.
    let app = unsafe { NSApplication::shared_application() };
    // SAFETY: `app` is a live `NSApplication` on the main thread; `-modalWindow` returns nullable `NSWindow *`.
    let modal: *mut AnyObject = unsafe { msg_send![&app, modalWindow] };
    if !modal.is_null() {
        return false;
    }
    let Some(chars) = command_aware_characters(event) else { return false };
    let flags = event.modifier_flags().0 & MODIFIER_MASK;
    let repeat = event.is_a_repeat().unwrap_or(false);
    let mut unshifted: Option<Option<String>> = None;
    let mut matched: Option<(&NSMenuItem, Option<&ActionFn>)> = None;
    for (item, run) in items {
        let item: &NSMenuItem = item;
        if !visible(item) {
            continue;
        }
        let enabled = run.is_some() && available(item);
        if enabled && !repeat {
            continue;
        }
        let has_user_override = has_user_key_equivalent(item);
        let item_key = item.key_equivalent().to_string();
        let item_mask = item_modifier_mask(item).0;
        let press = KeyPress {
            chars: &chars,
            unshifted: unshifted.as_ref().and_then(Option::as_deref),
            flags,
            repeat,
        };
        let mut action = classify_keys_first(enabled, has_user_override, &item_key, item_mask, press);
        if action == KeysFirstAction::PassToAppKit
            && !enabled
            && flags & SHIFT != 0
            && (item_mask & (MODIFIER_MASK & !SHIFT)) == (flags & !SHIFT)
            && unshifted.is_none()
        {
            let resolved = unshifted.insert(unshifted_characters(event, flags));
            let retry = KeyPress { chars: &chars, unshifted: resolved.as_deref(), flags, repeat };
            action = classify_keys_first(enabled, has_user_override, &item_key, item_mask, retry);
        }
        match action {
            KeysFirstAction::PassToAppKit => {}
            KeysFirstAction::DeferWithFallback => {
                if let Some(run) = run {
                    matched = Some((item, Some(run)));
                    break;
                }
            }
            KeysFirstAction::PassToWindow => {
                matched = Some((item, None));
                break;
            }
        }
    }
    let Some((item, run)) = matched else { return false };
    match run {
        Some(run) => super::standard_macos::defer_event(event, run.clone()),
        None => {
            let press = KeyPress {
                chars: &chars,
                unshifted: unshifted.as_ref().and_then(Option::as_deref),
                flags,
                repeat,
            };
            if let Some(main_menu) = app.main_menu()
                && matches!(scan_before(&main_menu, item, press), Scan::EnabledBefore)
            {
                return false;
            }
            super::standard_macos::pass_event(event)
        }
    }
}
