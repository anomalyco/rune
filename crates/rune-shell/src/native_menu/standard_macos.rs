//! Installs the standard items in `NSApp.mainMenu` (`default_macos::add_standard`) and wires
//! their responder callback onto `RuneView` natively (zero runtime `class_addMethod`), so a
//! focused Rune window answers them instead of AppKit swallowing the keys. Main thread only.

#![allow(unsafe_code)]

use std::{cell::Cell, ptr, sync::Arc};

use super::default_macos;
use super::standard::{self, KeyDown, Standard};
use crate::runtime::Unhandled;
use rune_objc::app_kit::{
    NSApplication, NSEvent, NSEventModifierFlags, NSEventType, NSView, NSWindow, NSWindowButton,
};
use rune_objc::foundation::{NSProcessInfo, NSThread};
use rune_objc::{
    AnyObject, BOOL, NSPoint, NSString, Retained, Sel, class, from_objc_bool, lookup_class,
    msg_send, objc_bool,
};

thread_local! {
    static INSTALLED: Cell<bool> = const { Cell::new(false) };
    /// Whether a window start has looked for winit's default menu yet.
    static CHECKED: Cell<bool> = const { Cell::new(false) };
    /// Whether the standard items wait for AppKit to finish launching the app (`settle`).
    static SETTLES: Cell<bool> = const { Cell::new(false) };
    /// What the key a menu item is handing Rune does if no handler takes it: a standard item's
    /// own ⌘-letter, or whatever key an app's `keys_first` item was picked by.
    static UNHANDLED: Cell<Option<(Option<char>, Unhandled)>> = const { Cell::new(None) };
}

/// At a window's start: the standard items, when the app asked (`App::standard_menus`) or the
/// menu bar is still winit's default for a regular app as the first window starts. Once per
/// process.
#[doc(hidden)] pub fn install(opt_in: bool) {
    if !NSThread::is_main_thread() {
        return;
    }
    if INSTALLED.with(Cell::get) {
        return;
    }
    // A launch's menu bar waits for the first frame: winit's default menu isn't there yet.
    if super::bar_state(|wait| wait.standard(opt_in)) {
        return;
    }
    // SAFETY: `NSThread::is_main_thread()` confirmed main-thread execution above.
    let app = unsafe { NSApplication::shared_application() };
    let default = !CHECKED.with(|c| c.replace(true)) && default_macos::is_winit_default_objc(&app);
    if !opt_in && !default {
        return;
    }
    INSTALLED.with(|i| i.set(true));
    default_macos::add_standard_objc(&app);
    SETTLES.with(|s| s.set(crate::platform::macos::launching()));
    winit::platform::macos::set_standard_menu_action_handler(Some(handle_standard_action));
    winit::platform::macos::set_standard_menu_validator(Some(validate_standard_item));
}

/// Each turn of the event loop. The standard items made while AppKit still launched the app
/// (its first window is made in `applicationWillFinishLaunching:`) settle once it has: AppKit
/// ends its launch by adding its own items to the Edit menu there is by then.
#[doc(hidden)] pub fn settle() {
    if !SETTLES.with(Cell::get) || crate::platform::macos::launching() {
        return;
    }
    SETTLES.with(|s| s.set(false));
    if !NSThread::is_main_thread() {
        return;
    }
    // SAFETY: `NSThread::is_main_thread()` confirmed main-thread execution above.
    let app = unsafe { NSApplication::shared_application() };
    default_macos::sync_standard_objc(&app);
}

/// The window host, for a key press it maps to `key`: what to do if no handler takes it, when
/// a menu item is handing Rune that very key.
#[doc(hidden)] pub fn take_unhandled(key: &crate::KeyEvent) -> Option<Unhandled> {
    let (c, then) = UNHANDLED.with(Cell::take)?;
    c.is_none_or(|c| key.key == crate::Key::Command(c) && !key.mods.alt && !key.mods.ctrl)
        .then_some(then)
}

/// An app's `keys_first` item picked by its key equivalent while a Rune window's view has the
/// keyboard: the key goes to that view, so the window's handlers see it first, and `run`
/// happens only if none takes it. False when a click picked the item, or the keyboard is
/// elsewhere (another view, an overlay panel): the caller runs it.
#[doc(hidden)] pub fn defer_key(run: Arc<dyn Fn() + Send + Sync>) -> bool {
    if !NSThread::is_main_thread() {
        return false;
    }
    // SAFETY: `NSThread::is_main_thread()` confirmed main-thread execution above.
    let app = unsafe { NSApplication::shared_application() };
    let Some(event) = app.current_event().filter(|e| e.event_type() == NSEventType::KeyDown) else {
        return false;
    };
    defer_event(&event, run)
}

/// A forwarding callback must not leave a fallback for an unrelated key if it unwinds.
struct UnhandledGuard;

impl Drop for UnhandledGuard {
    fn drop(&mut self) {
        UNHANDLED.with(|u| u.set(None));
    }
}

/// The same keys-first route, before NSMenu handles a repeated key equivalent.
#[doc(hidden)] pub fn defer_event(event: &NSEvent, run: Arc<dyn Fn() + Send + Sync>) -> bool {
    forward_event(event, Some(run))
}

/// Hands a disabled `keys_first` item's key equivalent directly to the key window's `RuneView`
/// before `NSMenu` swallows it, with no pending fallback (`Tx::key_fallback()` stays `None`).
#[doc(hidden)] pub fn pass_event(event: &NSEvent) -> bool {
    forward_event(event, None)
}

fn forward_event(event: &NSEvent, run: Option<Arc<dyn Fn() + Send + Sync>>) -> bool {
    if !NSThread::is_main_thread() {
        return false;
    }
    let Some(class) = lookup_class(c"RuneView") else { return false };
    // SAFETY: `NSThread::is_main_thread()` confirmed main-thread execution above.
    let app = unsafe { NSApplication::shared_application() };
    let Some(window) = app.key_window().filter(|w| !w.is_kind_of_class(class!(NSPanel))) else {
        return false;
    };
    let number = event.window_number();
    if number != 0 && number != window.window_number() {
        return false;
    }
    let Some(responder) = window.first_responder().filter(|r| r.is_kind_of_class(class)) else {
        return false;
    };
    // SAFETY: `RuneView` is a subclass of `NSView`, verified via `is_kind_of_class`.
    let view: Retained<NSView> = unsafe { responder.cast::<NSView>() };
    let _unhandled = UnhandledGuard;
    if let Some(run) = &run {
        UNHANDLED.with(|u| u.set(Some((None, Unhandled::Menu(run.clone())))));
        // SAFETY: main thread; `view` is a live `RuneView`.
        unsafe { commit_composition(&view) };
    } else {
        UNHANDLED.with(|u| u.set(None));
    }
    // SAFETY: main thread; `view` and `event` are live AppKit objects.
    unsafe {
        let (): () = msg_send![&view, keyDown: event.as_ptr()];
    }
    if let Some(run) = run
        && UNHANDLED.with(Cell::take).is_some()
    {
        run();
    }
    true
}

/// No-op: `RuneView` declares the standard responder selectors natively.
#[doc(hidden)] pub fn adopt() {}

fn handle_standard_action(view: &NSView, selector: Sel) {
    let Some(item) = selector.name().to_str().ok().and_then(standard::by_action) else { return };
    // SAFETY: AppKit sends menu actions on the main thread to a live `RuneView`.
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { perform(view, item) }))
        .is_err()
    {
        eprintln!("rune: standard menu action panicked");
    }
}

fn validate_standard_item(view: &NSView, item: &rune_objc::app_kit::NSMenuItem) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: AppKit invokes `validateMenuItem:` on the main thread with a live `NSMenuItem`.
        let action: Option<Sel> = unsafe { msg_send![item, action] };
        let Some(std_item) = action
            .and_then(|s| s.name().to_str().ok())
            .and_then(standard::by_action)
        else {
            return true;
        };
        let is_redo = match std_item.role {
            standard::Role::Undo => false,
            standard::Role::Redo => true,
            _ => return true,
        };
        let default_title = crate::labels::label(std_item.label());
        let view_addr = ptr::from_ref(view).addr();
        let (enabled, title) =
            crate::app::menu::undo::resolve_for_view(view_addr, is_redo, &default_title);
        item.set_title(&NSString::from_str(&title));
        enabled
    }))
    .unwrap_or(true)
}

unsafe fn perform(view: &NSView, item: &Standard) {
    let window = view.window();
    let (kind, then) = match item.role {
        standard::Role::Close => (Some(NSWindowButton::CloseButton), Some(Unhandled::Close)),
        standard::Role::Minimize => {
            (Some(NSWindowButton::MiniaturizeButton), Some(Unhandled::Minimize))
        }
        _ => (None, None),
    };
    // A titled panel can show an enabled miniaturize button, but Rune never minimizes one.
    let panel = window.as_ref().is_some_and(|w| w.is_kind_of_class(class!(NSPanel)));
    let button = !panel
        && window.as_ref().zip(kind).and_then(|(w, kind)| w.standard_window_button(kind)).is_some_and(
            |b| {
                // SAFETY: `b` is a live `NSButton` on the main thread; `-isEnabled` returns `BOOL`.
                let ok: BOOL = unsafe { msg_send![&b, isEnabled] };
                from_objc_bool(ok)
            },
        );
    // SAFETY: caller guarantees main-thread execution (menu action).
    let app = unsafe { NSApplication::shared_application() };
    let current = app.current_event().filter(|e| e.event_type() == NSEventType::KeyDown);
    let route = standard::route(item, button, current.as_deref().map(key_down).as_ref());
    // winit hands the press to the host synchronously, which takes this; clear it anyway.
    UNHANDLED.with(|u| u.set(then.filter(|_| route.then_button).map(|then| (Some(item.key), then))));
    // SAFETY: main thread; `view` is a live `RuneView`.
    unsafe { commit_composition(view) };
    match current.filter(|_| route.current) {
        Some(event) => {
            // SAFETY: main thread; `view` and `event` are live AppKit objects.
            unsafe {
                let (): () = msg_send![view, keyDown: event.as_ptr()];
            }
        }
        None => press(view, item, window.as_deref()),
    }
    UNHANDLED.with(|u| u.set(None));
}

/// An IME composition (or a dead key's accent) in the view ends before the command, as in an
/// NSTextView: the input method commits it (or `unmarkText` commits any remaining marked text),
/// so the text lands in the field first. Then the key reaches Rune instead of the input method,
/// which would otherwise swallow it as part of the composition.
unsafe fn commit_composition(view: &NSView) {
    // SAFETY: main thread; the view is a live WinitView, which implements NSTextInputClient.
    unsafe {
        let marked: BOOL = msg_send![view, hasMarkedText];
        if !from_objc_bool(marked) {
            return;
        }
        // The input method answers with `insertText:`, which winit reports as `Ime::Commit`.
        let context: *mut AnyObject = msg_send![view, inputContext];
        if !context.is_null() {
            let (): () = msg_send![context, discardMarkedText];
        }
        // Commit any marked text that `discardMarkedText` left active and return the view's IME
        // state to ground so the follow-up menu key is not dropped as part of the composition.
        let (): () = msg_send![view, unmarkText];
    }
}

fn key_down(event: &NSEvent) -> KeyDown {
    let flags = event.modifier_flags();
    KeyDown {
        chars: event.characters_ignoring_modifiers().map(|s| s.to_string()).unwrap_or_default(),
        cmd: flags.contains(NSEventModifierFlags::Command),
        shift: flags.contains(NSEventModifierFlags::Shift),
        alt: flags.contains(NSEventModifierFlags::Option),
        ctrl: flags.contains(NSEventModifierFlags::Control),
    }
}

/// A click picked the item (or its equivalent was remapped): press and release its ⌘-key in
/// the view, releasing with the modifiers actually held so Rune doesn't see ⌘ stuck down.
fn press(view: &NSView, item: &Standard, window: Option<&NSWindow>) {
    let number = window.map_or(0, |w| w.window_number());
    let key = if item.shift { item.key.to_ascii_uppercase() } else { item.key };
    let chars = NSString::from_str(&key.to_string());
    let time = NSProcessInfo::process_info().system_uptime();
    let event = |kind: NSEventType, flags: NSEventModifierFlags| -> Option<Retained<NSEvent>> {
        // SAFETY: all 10 arguments match `+[NSEvent keyEventWithType:...]` ABI; returns `+0` or null.
        let raw: *mut NSEvent = unsafe {
            msg_send![
                class!(NSEvent),
                keyEventWithType: kind,
                location: NSPoint::new(0.0, 0.0),
                modifierFlags: flags,
                timestamp: time,
                windowNumber: number,
                context: ptr::null::<AnyObject>(),
                characters: chars.as_objc_ptr(),
                charactersIgnoringModifiers: chars.as_objc_ptr(),
                isARepeat: objc_bool(false),
                keyCode: item.key_code
            ]
        };
        // SAFETY: `raw` is null or a live `NSEvent *`.
        unsafe { Retained::retain_raw(raw) }
    };
    let mut flags = NSEventModifierFlags::Command;
    if item.shift {
        flags |= NSEventModifierFlags::Shift;
    }
    if let Some(down) = event(NSEventType::KeyDown, flags) {
        // SAFETY: main thread; `view` and `down` are live AppKit objects.
        unsafe {
            let (): () = msg_send![view, keyDown: down.as_ptr()];
        }
    }
    // SAFETY: `+[NSEvent modifierFlags]` returns the currently held modifier flags (`NSUInteger`).
    let held_flags: NSEventModifierFlags = unsafe { msg_send![class!(NSEvent), modifierFlags] };
    if let Some(up) = event(NSEventType::KeyUp, held_flags) {
        // SAFETY: main thread; `view` and `up` are live AppKit objects.
        unsafe {
            let (): () = msg_send![view, keyUp: up.as_ptr()];
        }
    }
}
