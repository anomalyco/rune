//! macOS pre-menu Command-Q interception wired into `-[NSApplication sendEvent:]`.
//!
//! Remains completely idle (a single thread-local `Cell<bool>` read) until a live Rune host
//! registers `App::on_quit_key` or `WindowSpec::on_quit_key` and calls [`set_armed`]`(true)`.
//! Menu tracking depth is observed via `NSMenuDidBeginTrackingNotification` /
//! `NSMenuDidEndTrackingNotification` while armed, with retained observer tokens unregistered via
//! `removeObserver:` when interception is disabled or the app exits.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ptr::NonNull;

use rune_objc::app_kit::{
    NSApplication, NSEvent, NSEventModifierFlags, NSEventType, NSMenuDidBeginTrackingNotification,
    NSMenuDidEndTrackingNotification, NSWindow,
};
use rune_objc::foundation::{NSNotification, NSNotificationCenter, NSThread};
use rune_objc::{AnyObject, NSString, RcBlock, Retained, msg_send};

use super::MainThreadMarker;
use super::app::RuneApplicationDelegate;
use super::hooks::has_shared_application;
use super::view::RuneView;
use crate::event::Event;
use crate::platform::macos::{
    QuitKeyAction, QuitKeyInput, QuitKeyPhase, QuitKeyTracker, is_command_only, is_quit_key_chars,
};
use crate::window::WindowId;

struct MenuObservers {
    center: Retained<NSNotificationCenter>,
    tokens: Vec<Retained<AnyObject>>,
}

impl Drop for MenuObservers {
    fn drop(&mut self) {
        for token in &self.tokens {
            self.center.remove_observer(token);
        }
        MENU_TRACKING_DEPTH.set(0);
    }
}

thread_local! {
    static ARMED: Cell<bool> = const { Cell::new(false) };
    static OBSERVERS: RefCell<Option<MenuObservers>> = const { RefCell::new(None) };
    static MENU_TRACKING_DEPTH: Cell<usize> = const { Cell::new(0) };
    static TRACKER: Cell<QuitKeyTracker> = const { Cell::new(QuitKeyTracker::new()) };
    static PENDING: RefCell<VecDeque<(WindowId, QuitKeyPhase)>> = const { RefCell::new(VecDeque::new()) };
    static CONSUMED: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn set_armed(enabled: bool) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    ARMED.set(enabled);
    if enabled {
        ensure_menu_observers();
    } else {
        let mut tracker = TRACKER.get();
        tracker.reset();
        TRACKER.set(tracker);
        // Keep menu-tracking observers installed while the public-AppKit Ctrl+Tab bypass in
        // `send_event` relies on `is_blocked`; `teardown()` removes them on exit.
        #[cfg(feature = "apple-private-apis")]
        remove_menu_observers();
    }
}

pub(crate) fn teardown() {
    if MainThreadMarker::new().is_none() {
        return;
    }
    ARMED.set(false);
    let mut tracker = TRACKER.get();
    tracker.reset();
    TRACKER.set(tracker);
    PENDING.with(|q| {
        if let Ok(mut guard) = q.try_borrow_mut() {
            guard.clear();
        }
    });
    CONSUMED.set(false);
    remove_menu_observers();
}

pub(crate) fn pop_pending() -> Option<(WindowId, QuitKeyPhase)> {
    PENDING.with(|q| q.try_borrow_mut().ok()?.pop_front())
}

pub(crate) fn set_consumed(consumed: bool) {
    CONSUMED.set(consumed);
}

pub(super) fn ensure_menu_observers() {
    let already = OBSERVERS.with(|o| o.try_borrow().is_ok_and(|g| g.is_some()));
    if already || !has_shared_application() {
        return;
    }
    let center = NSNotificationCenter::default_center();
    // SAFETY: AppKit exports immutable, process-lifetime notification name `NSString *` globals.
    let names = unsafe {
        [
            (
                NSString::retain_ptr(NSMenuDidBeginTrackingNotification),
                true,
            ),
            (
                NSString::retain_ptr(NSMenuDidEndTrackingNotification),
                false,
            ),
        ]
    };
    let mut tokens = Vec::with_capacity(2);
    for (name, begin) in names {
        let Some(name) = name else {
            continue;
        };
        let block = RcBlock::new(move |_: NonNull<NSNotification>| {
            if !NSThread::is_main_thread() {
                return;
            }
            MENU_TRACKING_DEPTH.set(if begin {
                MENU_TRACKING_DEPTH.get().saturating_add(1)
            } else {
                MENU_TRACKING_DEPTH.get().saturating_sub(1)
            });
            if begin {
                cancel_active();
            }
        });
        // SAFETY: Main-thread synchronous observer with nil object and queue; the block only
        // touches main-thread cells after checking `NSThread::is_main_thread()`. Tokens are
        // retained in `MenuObservers` and unregistered via `remove_observer` in `Drop`.
        tokens.push(unsafe { center.add_observer_for_name(Some(&name), None, None, &block) });
    }
    if tokens.is_empty() {
        return;
    }
    let installed = MenuObservers { center, tokens };
    OBSERVERS.with(|o| {
        if let Ok(mut guard) = o.try_borrow_mut() {
            *guard = Some(installed);
        }
    });
}

fn remove_menu_observers() {
    OBSERVERS.with(|o| {
        if let Ok(mut guard) = o.try_borrow_mut() {
            *guard = None;
        }
    });
}

fn key_rune_window_id(app: &NSApplication) -> Option<WindowId> {
    let key_window = app.key_window()?;
    let content_view = key_window.content_view()?;
    let rune_view = RuneView::downcast_ref(content_view.as_any_object())?;
    Some(rune_view.window()?.id())
}

pub(super) fn is_blocked(app: &NSApplication) -> bool {
    if MENU_TRACKING_DEPTH.get() > 0 {
        return true;
    }
    // SAFETY: `app` is the live `NSApplication` singleton on the main thread; `-modalWindow`
    // returns a nullable `NSWindow *`.
    let modal: *mut NSWindow = unsafe { msg_send![app.as_objc_ptr(), modalWindow] };
    !modal.is_null()
}

fn is_quit_key_event(event: &NSEvent) -> bool {
    let Some(key_code) = event.key_code() else { return false };
    // Always consult the ⌘ layer (including on `KeyUp` after `⌘` is released) so layouts like
    // "Dvorak - QWERTY ⌘" track the physical key that actually fired ⌘Q.
    if let Some(cmd_chars) = super::keyboard::command_layer_char(key_code) {
        return is_quit_key_chars(Some(cmd_chars.as_str()), key_code);
    }
    let chars = event
        .characters_ignoring_modifiers()
        .map(|s| s.to_string_utf8());
    is_quit_key_chars(chars.as_deref(), key_code)
}

fn dispatch_pressed_sync(mtm: MainThreadMarker, window_id: WindowId) -> bool {
    let Some(delegate) = RuneApplicationDelegate::get(mtm) else {
        return false;
    };
    if delegate.event_handler_in_use() {
        return false;
    }
    CONSUMED.set(false);
    PENDING.with(|q| {
        if let Ok(mut guard) = q.try_borrow_mut() {
            guard.push_back((window_id, QuitKeyPhase::Pressed));
        }
    });
    delegate.handle_event(Event::UserEvent(()));
    CONSUMED.replace(false)
}

fn enqueue_and_dispatch(mtm: MainThreadMarker, window_id: WindowId, phase: QuitKeyPhase) {
    let Some(delegate) = RuneApplicationDelegate::get(mtm) else {
        return;
    };
    PENDING.with(|q| {
        if let Ok(mut guard) = q.try_borrow_mut() {
            guard.push_back((window_id, phase));
        }
    });
    delegate.maybe_queue_event(Event::UserEvent(()));
}

pub(crate) fn on_window_resign_key(window_id: WindowId) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let mut tracker = TRACKER.get();
    if !tracker.is_active() {
        return;
    }
    let action = tracker.step(QuitKeyInput::ResignKey(window_id));
    TRACKER.set(tracker);
    if let QuitKeyAction::Emit { window, phase, .. } = action {
        enqueue_and_dispatch(mtm, window, phase);
    }
}

pub(crate) fn cancel_active() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let mut tracker = TRACKER.get();
    if !tracker.is_active() {
        return;
    }
    let action = tracker.step(QuitKeyInput::Cancel);
    TRACKER.set(tracker);
    if let QuitKeyAction::Emit { window, phase, .. } = action {
        enqueue_and_dispatch(mtm, window, phase);
    }
}

/// Inspects an incoming `NSApplication::sendEvent:` event when pre-menu Command-Q interception is
/// armed. Returns `true` when the event was swallowed and must not be forwarded to AppKit.
pub(crate) fn handle_send_event(
    mtm: MainThreadMarker,
    app: &NSApplication,
    event: &NSEvent,
    event_type: NSEventType,
) -> bool {
    if !ARMED.get() {
        return false;
    }
    let mut tracker = TRACKER.get();
    let active = tracker.is_active();
    let input = match event_type {
        NSEventType::KeyDown => {
            if is_command_only(event.modifier_flags().bits()) && is_quit_key_event(event) {
                QuitKeyInput::QuitKeyDown {
                    window: key_rune_window_id(app),
                    is_repeat: event.is_a_repeat().unwrap_or(false),
                    blocked: is_blocked(app),
                }
            } else if active {
                QuitKeyInput::OtherKeyDown
            } else {
                return false;
            }
        }
        NSEventType::KeyUp if tracker.needs_events() && is_quit_key_event(event) => {
            QuitKeyInput::QuitKeyUp
        }
        NSEventType::FlagsChanged if active => QuitKeyInput::FlagsChanged {
            command_held: event
                .modifier_flags()
                .contains(NSEventModifierFlags::Command),
        },
        _ => return false,
    };

    let action = tracker.step(input);
    // Commit tracker state BEFORE synchronously invoking `Pressed` or emitting follow-up events so
    // any reentrant resign-key, deactivation, menu tracking, key-up, or disarm sees the real state
    // and cannot be overwritten on return.
    TRACKER.set(tracker);
    match action {
        QuitKeyAction::PassThrough => false,
        QuitKeyAction::Swallow => true,
        QuitKeyAction::DispatchPressed { window, generation } => {
            let consumed = dispatch_pressed_sync(mtm, window);
            let mut after = TRACKER.get();
            let swallow = after.finish_press(generation, consumed);
            TRACKER.set(after);
            swallow
        }
        QuitKeyAction::Emit {
            window,
            phase,
            swallow,
        } => {
            enqueue_and_dispatch(mtm, window, phase);
            swallow
        }
    }
}
