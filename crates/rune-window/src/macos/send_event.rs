//! `-[NSApplication sendEvent:]` override for Fn/media/Command-Q keys, Cmd+`keyUp:`, and device
//! events without replacing the host application's `NSApplication` class.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::mem;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

use rune_objc::app_kit::{NSApplication, NSEvent, NSEventModifierFlags, NSEventType};
#[cfg(not(feature = "apple-private-apis"))]
use rune_objc::app_kit::NSWindow;
use rune_objc::runtime::object_getClass;
#[cfg(not(feature = "apple-private-apis"))]
use rune_objc::{BOOL, Retained, from_objc_bool};
use rune_objc::{Imp, Sel, msg_send, sel};

use super::app::RuneApplicationDelegate;
use super::view::RuneView;
use super::{MainThreadMarker, ffi};
use crate::event::{DeviceEvent, DeviceEvents, ElementState};

type SendEventFn = unsafe extern "C-unwind" fn(*mut NSApplication, Sel, *mut NSEvent);

static ORIG_SEND_EVENT: AtomicUsize = AtomicUsize::new(0);

const DEVICE_EVENTS_NEVER: u8 = 0;
const DEVICE_EVENTS_WHEN_FOCUSED: u8 = 1;
const DEVICE_EVENTS_ALWAYS: u8 = 2;
const DEVICE_EVENTS_DEFAULT: u8 = DEVICE_EVENTS_WHEN_FOCUSED;

/// Lock-free mirror of the active delegate's [`DeviceEvents`] policy. Initialized to
/// `WhenFocused` (matching [`DeviceEvents::default`], fail-open) so `sendEvent:` skips
/// `RuneApplicationDelegate::get` only while explicitly set to [`DeviceEvents::Never`].
static DEVICE_EVENTS_MODE: AtomicU8 = AtomicU8::new(DEVICE_EVENTS_DEFAULT);

#[inline]
const fn encode_device_events(mode: DeviceEvents) -> u8 {
    match mode {
        DeviceEvents::Never => DEVICE_EVENTS_NEVER,
        DeviceEvents::WhenFocused => DEVICE_EVENTS_WHEN_FOCUSED,
        DeviceEvents::Always => DEVICE_EVENTS_ALWAYS,
    }
}

#[inline]
const fn decode_device_events(raw: u8) -> DeviceEvents {
    match raw {
        DEVICE_EVENTS_NEVER => DeviceEvents::Never,
        DEVICE_EVENTS_ALWAYS => DeviceEvents::Always,
        _ => DeviceEvents::WhenFocused,
    }
}

#[inline]
fn store_device_events_in(slot: &AtomicU8, mode: DeviceEvents) {
    slot.store(encode_device_events(mode), Ordering::Release);
}

#[inline]
fn load_device_events_in(slot: &AtomicU8) -> DeviceEvents {
    decode_device_events(slot.load(Ordering::Acquire))
}

#[inline]
pub(super) fn store_device_events_mode(mode: DeviceEvents) {
    store_device_events_in(&DEVICE_EVENTS_MODE, mode);
}

#[inline]
fn load_device_events_mode() -> DeviceEvents {
    load_device_events_in(&DEVICE_EVENTS_MODE)
}

thread_local! {
    /// Whether the innermost active `-[NSApplication sendEvent:]` call on this thread is
    /// dispatching an `NSEventType::ScrollWheel` event. Unlike `NSApp.currentEvent`, this resets
    /// as soon as `sendEvent:` returns (or unwinds), so between-event cursor and tracking-area
    /// hit-tests never see a stale scroll event.
    static DISPATCHING_SCROLL_WHEEL: Cell<bool> = const { Cell::new(false) };
}

struct ScrollDispatchGuard(bool);

impl Drop for ScrollDispatchGuard {
    fn drop(&mut self) {
        DISPATCHING_SCROLL_WHEEL.set(self.0);
    }
}

#[inline]
fn enter_scroll_dispatch(is_scroll_wheel: bool) -> ScrollDispatchGuard {
    ScrollDispatchGuard(DISPATCHING_SCROLL_WHEEL.replace(is_scroll_wheel))
}

#[inline]
pub(crate) fn is_dispatching_scroll_wheel() -> bool {
    DISPATCHING_SCROLL_WHEEL.get()
}

unsafe extern "C-unwind" fn send_event(app_ptr: *mut NSApplication, sel: Sel, ev_ptr: *mut NSEvent) {
    let mut _dispatch_guard = None;
    if !app_ptr.is_null()
        && !ev_ptr.is_null()
        && let Some(mtm) = MainThreadMarker::new()
    {
        // SAFETY: Both `app_ptr` and `ev_ptr` are non-null live AppKit instances passed by `objc_msgSend`.
        let (app, event) = unsafe { (&*app_ptr, &*ev_ptr) };
        let event_type = event.event_type();
        _dispatch_guard = Some(enter_scroll_dispatch(event_type == NSEventType::ScrollWheel));

        // Track Fn (Globe) key transitions at app dispatch so hosted native first responders
        // cannot swallow `flagsChanged:` before `RuneView` sees it.
        if event_type == NSEventType::FlagsChanged
            && event.key_code() == Some(0x3f)
            && let Some(target_window) = event.window().or_else(|| app.key_window())
            && let Some(content_view) = target_window.content_view()
            && let Some(rune_view) = RuneView::downcast_ref(content_view.as_any_object())
        {
            rune_view.record_fn_flags_changed(event);
        }

        // Opt-in pre-menu Command-Q interception (runs before Cmd+keyUp forwarding and NSMenu).
        if super::quit_key::handle_send_event(mtm, app, event, event_type) {
            return;
        }

        // Hardware media keys (`NSEventType::SystemDefined`) route to the active RuneView when armed.
        if event_type == NSEventType::SystemDefined
            && let Some(key_window) = app.key_window()
            && let Some(content_view) = key_window.content_view()
            && let Some(rune_view) = RuneView::downcast_ref(content_view.as_any_object())
            && rune_view.handle_system_defined_event(event)
        {
            return;
        }

        // AppKit suppresses `keyUp:` while Cmd is held; forward directly to the key window.
        if event_type == NSEventType::KeyUp
            && event.modifier_flags().contains(NSEventModifierFlags::Command)
        {
            if let Some(key_window) = app.key_window() {
                // SAFETY: `key_window` and `event` are live AppKit objects on the main thread.
                unsafe {
                    let (): () = msg_send![&*key_window, sendEvent: ev_ptr];
                }
            }
            return;
        }

        if load_device_events_mode() != DeviceEvents::Never
            && let Some(delegate) = RuneApplicationDelegate::get(mtm)
        {
            maybe_dispatch_device_event(&delegate, event, event_type);
        }
    }

    let orig_addr = ORIG_SEND_EVENT.load(Ordering::Acquire);
    if orig_addr != 0 {
        // SAFETY: `ORIG_SEND_EVENT` was populated from `NSApplication`'s `sendEvent:` IMP before
        // installing `send_event`, sharing the exact `SendEventFn` ABI.
        unsafe {
            let original: SendEventFn = mem::transmute(orig_addr);
            original(app_ptr, sel, ev_ptr);
        }
    }
}

/// Overrides `-[NSApplication sendEvent:]` once per process to fix Cmd+`keyUp:` and emit device
/// events without replacing the user's `NSApplication` class.
pub(crate) fn override_send_event(global_app: &NSApplication) {
    #[cfg(not(feature = "apple-private-apis"))]
    super::quit_key::ensure_menu_observers();
    if ORIG_SEND_EVENT.load(Ordering::Acquire) != 0 {
        return;
    }
    // SAFETY: `global_app` is the live `NSApplication` singleton.
    let class = unsafe { object_getClass(global_app.as_objc_ptr()) };
    if class.is_null() {
        return;
    }
    // SAFETY: `class` is a valid registered class descriptor.
    let method = unsafe { ffi::class_getInstanceMethod(class, sel!(sendEvent:)) };
    if method.is_null() {
        return;
    }
    // SAFETY: `send_event` matches `-[NSApplication sendEvent:]` ABI (`void (*)(id, SEL, id)`).
    let overridden = unsafe { mem::transmute::<SendEventFn, Imp>(send_event) };
    // SAFETY: Swapping `sendEvent:` on the main thread and recording the previous IMP atomically.
    let original = unsafe { ffi::method_setImplementation(method, overridden) };
    ORIG_SEND_EVENT.store(original as usize, Ordering::Release);
}

#[cfg(any(test, not(feature = "apple-private-apis")))]
const VK_TAB: u16 = 0x30;
#[cfg(any(test, not(feature = "apple-private-apis")))]
const VK_ESCAPE: u16 = 0x35;

/// Returns `true` for `KeyDown` chords with `Control` (and without `Command`) that AppKit's
/// `-[NSWindow sendEvent:]` routes into keyboard-UI handling before `keyDown:` unless the view
/// opts in via the private key-down hook gated behind `apple-private-apis`.
///
/// Callers must pass `charactersIgnoringModifiers` (not `characters`) so `Ctrl+I`, `Ctrl+[`,
/// and `Ctrl+Y` — whose control characters are `\t`, `\u{1b}`, and `\u{19}` — do not false-match.
#[cfg(any(test, not(feature = "apple-private-apis")))]
pub(super) fn is_appkit_swallowed_ctrl_key_down(
    event_type: NSEventType,
    flags: NSEventModifierFlags,
    key_code: u16,
    chars_ignoring_mods: Option<&str>,
) -> bool {
    if event_type != NSEventType::KeyDown
        || !flags.contains(NSEventModifierFlags::Control)
        || flags.contains(NSEventModifierFlags::Command)
    {
        return false;
    }
    matches!(key_code, VK_TAB | VK_ESCAPE)
        || matches!(chars_ignoring_mods, Some("\t" | "\u{19}" | "\u{1b}"))
}

/// Forwards AppKit-swallowed `Ctrl+Tab`/`Ctrl+Shift+Tab`/`Ctrl+Escape` `KeyDown` events directly
/// to a focused `RuneView` from `-[NSWindow sendEvent:]` (after `NSApplication::sendEvent:` has
/// updated `currentEvent` and run `NSEvent` local monitors). Returns `true` when handled and
/// `super sendEvent:` must be skipped.
#[cfg(not(feature = "apple-private-apis"))]
pub(crate) fn handle_window_ctrl_key_down(window: &NSWindow, event: &NSEvent) -> bool {
    let Some((app, rune_view, is_active)) = match_window_ctrl_key_target(window, event) else {
        return false;
    };
    dispatch_ctrl_key_to_target(&app, window, &rune_view, event, is_active);
    true
}

#[cfg(not(feature = "apple-private-apis"))]
pub(super) fn match_window_ctrl_key_target(
    window: &NSWindow,
    event: &NSEvent,
) -> Option<(Retained<NSApplication>, Retained<RuneView>, bool)> {
    let event_type = event.event_type();
    if event_type != NSEventType::KeyDown {
        return None;
    }
    let flags = event.modifier_flags();
    if !flags.contains(NSEventModifierFlags::Control)
        || flags.contains(NSEventModifierFlags::Command)
    {
        return None;
    }
    let key_code = event.key_code()?;
    let chars = (!matches!(key_code, VK_TAB | VK_ESCAPE))
        .then(|| event.characters_ignoring_modifiers().map(|s| s.to_string_utf8()))
        .flatten();
    if !is_appkit_swallowed_ctrl_key_down(event_type, flags, key_code, chars.as_deref()) {
        return None;
    }
    if !super::hooks::has_shared_application() {
        return None;
    }
    // SAFETY: `has_shared_application()` verified main-thread execution and initialized `NSApp`.
    let app = unsafe { NSApplication::shared_application() };
    if super::quit_key::is_blocked(&app) || !window.is_visible() || !window.is_key_window() {
        return None;
    }
    let is_active = app.is_active();
    // SAFETY: `window` is a live `NSWindow` on the main thread; `-attachedSheet` returns a
    // nullable `NSWindow *`.
    let sheet: *mut NSWindow = unsafe { msg_send![window.as_objc_ptr(), attachedSheet] };
    if !sheet.is_null() {
        return None;
    }
    let responder = window.first_responder()?;
    let rune_view = RuneView::downcast_ref(responder.as_any_object())?.retain();
    Some((app, rune_view, is_active))
}

#[cfg(not(feature = "apple-private-apis"))]
pub(super) fn dispatch_ctrl_key_to_target(
    app: &NSApplication,
    target_window: &NSWindow,
    rune_view: &RuneView,
    event: &NSEvent,
    check_main_menu: bool,
) {
    let ev_ptr = event.as_ptr();
    // SAFETY: `target_window` and `ev_ptr` are live AppKit objects on the main thread;
    // `-performKeyEquivalent:` returns `BOOL`.
    let handled_by_window: BOOL =
        unsafe { msg_send![target_window.as_objc_ptr(), performKeyEquivalent: ev_ptr] };
    if from_objc_bool(handled_by_window) {
        return;
    }
    if check_main_menu && let Some(menu) = app.main_menu() {
        // SAFETY: `menu` and `ev_ptr` are live AppKit objects on the main thread;
        // `-performKeyEquivalent:` returns `BOOL`.
        let handled_by_menu: BOOL =
            unsafe { msg_send![menu.as_objc_ptr(), performKeyEquivalent: ev_ptr] };
        if from_objc_bool(handled_by_menu) {
            return;
        }
    }
    // SAFETY: `rune_view` is a live `RuneView` retained by the caller and `ev_ptr` is a live
    // `NSEvent` on the main thread.
    unsafe {
        let (): () = msg_send![rune_view.as_objc_ptr(), keyDown: ev_ptr];
    }
}

fn maybe_dispatch_device_event(
    delegate: &RuneApplicationDelegate,
    event: &NSEvent,
    event_type: NSEventType,
) {
    if !delegate.allows_device_events() {
        return;
    }
    match event_type {
        NSEventType::MouseMoved
        | NSEventType::LeftMouseDragged
        | NSEventType::OtherMouseDragged
        | NSEventType::RightMouseDragged => {
            // SAFETY: `event` is a live mouse event; `deltaX`/`deltaY` return `CGFloat` (`f64`).
            let (delta_x, delta_y): (f64, f64) =
                unsafe { (msg_send![event, deltaX], msg_send![event, deltaY]) };
            if delta_x != 0.0 {
                delegate.maybe_queue_device_event(DeviceEvent::Motion { axis: 0, value: delta_x });
            }
            if delta_y != 0.0 {
                delegate.maybe_queue_device_event(DeviceEvent::Motion { axis: 1, value: delta_y });
            }
            if delta_x != 0.0 || delta_y != 0.0 {
                delegate.maybe_queue_device_event(DeviceEvent::MouseMotion {
                    delta: (delta_x, delta_y),
                });
            }
        }
        NSEventType::LeftMouseDown | NSEventType::RightMouseDown | NSEventType::OtherMouseDown => {
            delegate.maybe_queue_device_event(DeviceEvent::Button {
                button: event.button_number().unwrap_or(0) as u32,
                state: ElementState::Pressed,
            });
        }
        NSEventType::LeftMouseUp | NSEventType::RightMouseUp | NSEventType::OtherMouseUp => {
            delegate.maybe_queue_device_event(DeviceEvent::Button {
                button: event.button_number().unwrap_or(0) as u32,
                state: ElementState::Released,
            });
        }
        _ => {}
    }
}

#[cfg(test)]
#[path = "send_event_fast_tests.rs"]
mod fast_tests;
