//! Installs the standard items in `NSApp.mainMenu` (`default_macos::add_standard`) and wires
//! their responder callback onto `RuneView` natively (zero runtime `class_addMethod`), so a
//! focused Rune window answers them instead of AppKit swallowing the keys. Main thread only.

#![allow(unsafe_code)]

use std::{
    cell::{Cell, RefCell},
    ptr::{self, NonNull},
    sync::Arc,
};

use super::default_macos;
use super::standard::{self, ArmedRepeat, KeyDown, RepeatBypass, RepeatKeyDown, Standard};
use crate::runtime::Unhandled;
use rune_objc::app_kit::{
    NSApplication, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType, NSMenu,
    NSMenuDidBeginTrackingNotification, NSMenuDidEndTrackingNotification, NSView, NSWindow,
    NSWindowButton,
};
use rune_objc::foundation::{NSNotification, NSNotificationCenter, NSProcessInfo, NSThread};
use rune_objc::{
    AnyObject, BOOL, NSPoint, NSString, RcBlock, Retained, Sel, Weak, class, from_objc_bool,
    lookup_class, msg_send, objc_bool, sel,
};

const DID_RESIGN_ACTIVE: &str = "NSApplicationDidResignActiveNotification";

thread_local! {
    static INSTALLED: Cell<bool> = const { Cell::new(false) };
    /// Whether a window start has looked for winit's default menu yet.
    static CHECKED: Cell<bool> = const { Cell::new(false) };
    /// Whether the standard items wait for AppKit to finish launching the app (`settle`).
    static SETTLES: Cell<bool> = const { Cell::new(false) };
    /// What the key a menu item is handing Rune does if no handler takes it: a standard item's
    /// own ⌘-letter, or whatever key an app's `keys_first` item was picked by.
    static UNHANDLED: Cell<Option<(Option<char>, Unhandled)>> = const { Cell::new(None) };
    /// Held standard menu shortcut allowed to bypass `NSMenu::performKeyEquivalent:` on repeat.
    static ARMED_REPEAT: RefCell<RepeatBypass> = const { RefCell::new(RepeatBypass::Idle) };
    /// Weak handle to the `RuneView` that armed `ARMED_REPEAT`, preventing pointer-reuse ABA.
    static ARMED_VIEW: RefCell<Option<Weak<NSView>>> = const { RefCell::new(None) };
    /// Lazily installed pre-menu `KeyDown` monitor and tracking/resign-active observers.
    static REPEAT_MONITOR: RefCell<Option<StandardRepeatMonitor>> = const { RefCell::new(None) };
    /// Independent from `repeat_macos`'s tracking depth so dropping `Native::repeats` never resets it.
    static STANDARD_TRACKING_DEPTH: Cell<usize> = const { Cell::new(0) };
}

struct StandardRepeatMonitor {
    token: Retained<AnyObject>,
    observers: Vec<Retained<AnyObject>>,
}

impl StandardRepeatMonitor {
    fn new() -> Option<Self> {
        if !NSThread::is_main_thread() {
            return None;
        }
        let block = RcBlock::new(|event: NonNull<NSEvent>| -> *mut NSEvent {
            let raw = event.as_ptr();
            let handled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // SAFETY: AppKit supplies a live `NSEvent` for this main-thread callback.
                forward_standard_repeat(unsafe { event.as_ref() })
            }))
            .unwrap_or(false);
            if handled { ptr::null_mut() } else { raw }
        });
        // SAFETY: main thread; AppKit copies the block, returns a retained token removed in `Drop`,
        // and the handler returns either the incoming `NSEvent *` or null.
        let token = unsafe { NSEvent::add_local_monitor(NSEventMask::KeyDown, &block) }?;
        let mut monitor = Self { token, observers: Vec::new() };
        let center = NSNotificationCenter::default_center();
        // SAFETY: AppKit exports immutable, process-lifetime notification name `NSString *` globals.
        let tracking = unsafe {
            [
                (NSString::retain_ptr(NSMenuDidBeginTrackingNotification), true),
                (NSString::retain_ptr(NSMenuDidEndTrackingNotification), false),
            ]
        };
        for (name, begin) in tracking {
            let Some(name) = name else { continue };
            let block = RcBlock::new(move |_: NonNull<NSNotification>| {
                if !NSThread::is_main_thread() {
                    return;
                }
                STANDARD_TRACKING_DEPTH.with(|depth| {
                    depth.set(if begin {
                        depth.get().saturating_add(1)
                    } else {
                        depth.get().saturating_sub(1)
                    });
                });
            });
            // SAFETY: nil object/queue observes AppKit's synchronous tracking notifications; the
            // block captures only a bool and touches the main-thread cell there; removed in `Drop`.
            let observer = unsafe { center.add_observer_for_name(Some(&name), None, None, &block) };
            monitor.observers.push(observer);
        }
        let resign_name = NSString::from_str(DID_RESIGN_ACTIVE);
        let resign_block = RcBlock::new(|_: NonNull<NSNotification>| {
            if NSThread::is_main_thread() {
                disarm_repeat();
            }
        });
        // SAFETY: nil object/queue observes `NSApplicationDidResignActiveNotification`; the block
        // captures nothing and disarms only on the main thread; removed in `Drop`.
        let resign_observer =
            unsafe { center.add_observer_for_name(Some(&resign_name), None, None, &resign_block) };
        monitor.observers.push(resign_observer);
        Some(monitor)
    }
}

impl Drop for StandardRepeatMonitor {
    fn drop(&mut self) {
        if !NSThread::is_main_thread() {
            return;
        }
        // SAFETY: `self.token` came from `NSEvent::add_local_monitor` on the main thread.
        unsafe { NSEvent::remove_monitor(&self.token) };
        let center = NSNotificationCenter::default_center();
        for observer in &self.observers {
            center.remove_observer(observer);
        }
        STANDARD_TRACKING_DEPTH.try_with(|depth| depth.set(0)).ok();
    }
}

/// Clears any armed standard-menu repeat bypass (for example when the menu bar changes or the app
/// resigns active) so the next press routes through AppKit's `NSMenu` again.
#[doc(hidden)] pub fn disarm_repeat() {
    ARMED_REPEAT
        .try_with(|slot| {
            if let Ok(mut guard) = slot.try_borrow_mut() {
                guard.disarm();
            }
        })
        .ok();
    ARMED_VIEW
        .try_with(|slot| {
            if let Ok(mut guard) = slot.try_borrow_mut() {
                *guard = None;
            }
        })
        .ok();
}

/// Removes the lazily installed standard-menu repeat monitor and observers before process exit.
#[doc(hidden)] pub fn shutdown() {
    if !NSThread::is_main_thread() {
        return;
    }
    disarm_repeat();
    REPEAT_MONITOR
        .try_with(|slot| {
            if let Ok(mut guard) = slot.try_borrow_mut() {
                drop(guard.take());
            }
        })
        .ok();
}

fn is_repeat_armed() -> bool {
    ARMED_REPEAT.with(|slot| slot.try_borrow().is_ok_and(|g| g.is_armed()))
}

fn arm_repeat(
    view: &NSView,
    window_number: isize,
    role: standard::Role,
    key_code: u16,
    event: &NSEvent,
) {
    let has_monitor = REPEAT_MONITOR.with(|slot| {
        let mut guard = slot.borrow_mut();
        if guard.is_none() {
            *guard = StandardRepeatMonitor::new();
        }
        guard.is_some()
    });
    if !has_monitor {
        disarm_repeat();
        return;
    }
    let chars = event.characters_ignoring_modifiers().map(|s| s.to_string()).unwrap_or_default();
    let armed = ARMED_REPEAT.with(|slot| {
        slot.borrow_mut().arm(ArmedRepeat {
            role,
            window_number,
            view_addr: ptr::from_ref(view).addr(),
            key_code,
            flags: event.modifier_flags().0,
            chars,
        })
    });
    ARMED_VIEW.with(|slot| {
        *slot.borrow_mut() = armed.then(|| Weak::new(view));
    });
}

fn menu_has_available_responder_item(menu: &NSMenu, action: Sel) -> bool {
    for i in 0..menu.number_of_items() {
        let Some(item) = menu.item_at_index(i) else { continue };
        if super::repeat_macos::item_is_hidden(&item)
            || !super::repeat_macos::item_is_enabled(&item)
        {
            continue;
        }
        if let Some(submenu) = item.submenu() {
            if menu_has_available_responder_item(&submenu, action) {
                return true;
            }
            continue;
        }
        // SAFETY: `item` is a live `NSMenuItem` on the main thread; `-action` returns a nullable
        // `SEL` and `-target` returns a nullable `+0` `id`.
        let (item_action, target): (Option<Sel>, *mut AnyObject) =
            unsafe { (msg_send![&item, action], msg_send![&item, target]) };
        if item_action == Some(action)
            && target.is_null()
            && (!item.key_equivalent().is_empty()
                || super::repeat_macos::has_user_key_equivalent(&item))
        {
            return true;
        }
    }
    false
}

/// Whether `app.mainMenu` currently contains a visible, enabled, nil-target `NSMenuItem` for
/// `action` with a non-empty key equivalent (or System Settings user override).
#[doc(hidden)] pub fn has_available_responder_item(app: &NSApplication, action: Sel) -> bool {
    app.main_menu().is_some_and(|menu| menu_has_available_responder_item(&menu, action))
}

fn forward_standard_repeat(event: &NSEvent) -> bool {
    // Zero ObjC sends on the common path when no repeatable standard shortcut is armed.
    if !NSThread::is_main_thread() || !is_repeat_armed() {
        return false;
    }
    if !event.is_a_repeat().unwrap_or(false) || STANDARD_TRACKING_DEPTH.with(Cell::get) > 0 {
        disarm_repeat();
        return false;
    }
    // SAFETY: `NSThread::is_main_thread()` confirmed main-thread execution above.
    let app = unsafe { NSApplication::shared_application() };
    // SAFETY: `app` is a live `NSApplication` on the main thread; `-modalWindow` returns nullable `NSWindow *`.
    let modal: *mut AnyObject = unsafe { msg_send![&app, modalWindow] };
    if !modal.is_null() {
        disarm_repeat();
        return false;
    }
    let Some(window) = app.key_window() else {
        disarm_repeat();
        return false;
    };
    // SAFETY: `window` is a live `NSWindow` on the main thread; `-attachedSheet` returns nullable `NSWindow *`.
    let sheet: *mut NSWindow = unsafe { msg_send![window.as_objc_ptr(), attachedSheet] };
    if !sheet.is_null() {
        disarm_repeat();
        return false;
    }
    let Some(class) = lookup_class(c"RuneView") else {
        disarm_repeat();
        return false;
    };
    let Some(responder) = window.first_responder().filter(|r| r.is_kind_of_class(class)) else {
        disarm_repeat();
        return false;
    };
    // SAFETY: `RuneView` is a subclass of `NSView`, verified via `is_kind_of_class`.
    let view: Retained<NSView> = unsafe { responder.cast::<NSView>() };
    let same_live_view = ARMED_VIEW.with(|slot| {
        slot.borrow()
            .as_ref()
            .and_then(Weak::load)
            .is_some_and(|armed| ptr::eq(armed.as_ptr(), view.as_ptr()))
    });
    if !same_live_view {
        disarm_repeat();
        return false;
    }
    let chars = event.characters_ignoring_modifiers().map(|s| s.to_string()).unwrap_or_default();
    let press = RepeatKeyDown {
        repeat: true,
        key_code: event.key_code(),
        flags: event.modifier_flags().0,
        chars: &chars,
        event_window_number: event.window_number(),
        key_window_number: window.window_number(),
        responder_addr: ptr::from_ref::<NSView>(&view).addr(),
    };
    let Some(role) = ARMED_REPEAT.with(|slot| slot.borrow_mut().match_or_disarm(press)) else {
        ARMED_VIEW.with(|slot| *slot.borrow_mut() = None);
        return false;
    };
    let Some(item) = standard::by_role(role) else {
        disarm_repeat();
        return false;
    };
    let action = match role {
        standard::Role::Paste => sel!(paste:),
        _ => {
            disarm_repeat();
            return false;
        }
    };
    if !has_available_responder_item(&app, action) {
        disarm_repeat();
        return false;
    }
    // SAFETY: main thread; `view` is a live `RuneView` and `event` is the incoming `KeyDown`.
    unsafe { perform_with_event(&view, item, Some(event), false) };
    true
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
    // SAFETY: caller guarantees main-thread execution (menu action).
    let app = unsafe { NSApplication::shared_application() };
    let current = app.current_event().filter(|e| e.event_type() == NSEventType::KeyDown);
    // SAFETY: caller guarantees main-thread execution and a live `RuneView`.
    unsafe { perform_with_event(view, item, current.as_deref(), true) };
}

unsafe fn perform_with_event(
    view: &NSView,
    item: &Standard,
    current: Option<&NSEvent>,
    from_menu: bool,
) {
    let window = view.window();
    if from_menu {
        // Arm before forwarding `keyDown:` so a synchronous menu update or deactivation inside the
        // handler keeps the bypass disarmed instead of being overwritten on return.
        if item.role.bypasses_menu_flash_on_repeat()
            && let (Some(event), Some(win)) = (current, window.as_deref())
            && let Some(key_code) = event.key_code()
        {
            arm_repeat(view, win.window_number(), item.role, key_code, event);
        } else {
            disarm_repeat();
        }
    }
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
    let route = standard::route(item, button, current.map(key_down).as_ref());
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
/// NSTextView: the input method commits it, so the text lands in the field first; one that
/// doesn't is dropped. Then the key reaches Rune instead of the input method, which would
/// otherwise swallow it as part of the composition.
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
        // Back to winit's ground state whether or not it committed: right after a commit winit
        // treats the next key as part of it and drops it.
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
