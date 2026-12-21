//! `-[NSApplication sendEvent:]` override for Fn/media/Command-Q keys, Cmd+`keyUp:`, and device
//! events without replacing the host application's `NSApplication` class.

#![allow(unsafe_code)]

use std::mem;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune_objc::app_kit::{NSApplication, NSEvent, NSEventModifierFlags, NSEventType};
use rune_objc::runtime::object_getClass;
use rune_objc::{Imp, Sel, msg_send, sel};

use super::app::RuneApplicationDelegate;
use super::view::RuneView;
use super::{MainThreadMarker, ffi};
use crate::event::{DeviceEvent, ElementState};

type SendEventFn = unsafe extern "C-unwind" fn(*mut NSApplication, Sel, *mut NSEvent);

static ORIG_SEND_EVENT: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C-unwind" fn send_event(app_ptr: *mut NSApplication, sel: Sel, ev_ptr: *mut NSEvent) {
    if !app_ptr.is_null()
        && !ev_ptr.is_null()
        && let Some(mtm) = MainThreadMarker::new()
    {
        // SAFETY: Both `app_ptr` and `ev_ptr` are non-null live AppKit instances passed by `objc_msgSend`.
        let (app, event) = unsafe { (&*app_ptr, &*ev_ptr) };

        // Track Fn (Globe) key transitions at app dispatch so hosted native first responders
        // cannot swallow `flagsChanged:` before `RuneView` sees it.
        if event.event_type() == NSEventType::FlagsChanged
            && event.key_code() == 0x3f
            && let Some(target_window) = event.window().or_else(|| app.key_window())
            && let Some(content_view) = target_window.content_view()
            && let Some(rune_view) = RuneView::downcast_ref(content_view.as_any_object())
        {
            rune_view.record_fn_flags_changed(event);
        }

        // Opt-in pre-menu Command-Q interception (runs before Cmd+keyUp forwarding and NSMenu).
        if super::quit_key::handle_send_event(mtm, app, event) {
            return;
        }

        // Hardware media keys (`NSEventType::SystemDefined`) route to the active RuneView when armed.
        if event.event_type() == NSEventType::SystemDefined
            && let Some(key_window) = app.key_window()
            && let Some(content_view) = key_window.content_view()
            && let Some(rune_view) = RuneView::downcast_ref(content_view.as_any_object())
            && rune_view.handle_system_defined_event(event)
        {
            return;
        }

        // AppKit suppresses `keyUp:` while Cmd is held; forward directly to the key window.
        if event.event_type() == NSEventType::KeyUp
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

        if let Some(delegate) = RuneApplicationDelegate::get(mtm) {
            maybe_dispatch_device_event(&delegate, event);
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

fn maybe_dispatch_device_event(delegate: &RuneApplicationDelegate, event: &NSEvent) {
    if !delegate.allows_device_events() {
        return;
    }
    match event.event_type() {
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
                button: event.button_number() as u32,
                state: ElementState::Pressed,
            });
        }
        NSEventType::LeftMouseUp | NSEventType::RightMouseUp | NSEventType::OtherMouseUp => {
            delegate.maybe_queue_device_event(DeviceEvent::Button {
                button: event.button_number() as u32,
                state: ElementState::Released,
            });
        }
        _ => {}
    }
}
