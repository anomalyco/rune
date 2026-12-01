//! macOS: shows the chosen icon in the Dock and swaps a light/dark pair when the app's
//! `effectiveAppearance` changes, with or without a window open.

#![allow(unsafe_code)]

use super::{CURRENT, LAUNCHED, decode};
use objc2::{ClassType, MainThreadMarker, msg_send, rc::autoreleasepool, sel};
use objc2::runtime::{AnyClass, AnyObject, ClassBuilder, Sel};
use objc2_app_kit::NSApplication;
use objc2_foundation::{NSArray, NSObject, NSString, ns_string};
use std::{cell::Cell, ffi::c_void, sync::{OnceLock, atomic::Ordering}};

/// What the Dock shows, so a repeated call or an Appearance change that doesn't change the
/// side sets nothing: which request it came from, and for a pair whether it's the dark side.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Shown { asked: u64, dark: Option<bool> }

thread_local! {
    static SHOWN: Cell<Option<Shown>> = const { Cell::new(None) };
    static WATCHING: Cell<bool> = const { Cell::new(false) };
}

/// Shows the icon the app asked for as the app's Appearance draws it. Main thread.
pub(super) fn apply() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let app = NSApplication::sharedApplication(mtm);
    autoreleasepool(|_| {
        // Only the bytes are copied under the lock, so `set_app_icon_choice` on another thread
        // never waits for a decode.
        let (shown, bytes) = {
            let current = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
            let Some((asked, icon)) = current.as_ref() else { return };
            let follows = icon.follows_appearance();
            let dark = follows && is_dark(&app);
            let shown = Shown { asked: *asked, dark: follows.then_some(dark) };
            if SHOWN.get() == Some(shown) { return; }
            (shown, icon.shown(dark).map(<[u8]>::to_vec))
        };
        if shown.dark.is_some() { watch(&app); }
        let image = match bytes {
            None => None,
            Some(bytes) => match decode(&bytes) { Some(image) => Some(image), None => return },
        };
        SHOWN.set(Some(shown));
        // SAFETY: on the main thread, with an image AppKit decoded or nil for the bundle's icon.
        unsafe { app.setApplicationIconImage(image.as_deref()) };
    });
}

/// Whether the app's effective appearance is dark: the app's own `appearance` when it forces
/// Light or Dark, else the system's.
fn is_dark(app: &NSApplication) -> bool {
    let names = NSArray::from_slice(&[ns_string!("NSAppearanceNameAqua"), ns_string!("NSAppearanceNameDarkAqua")]);
    // SAFETY: main thread; `effectiveAppearance` returns an `NSAppearance`, and
    // `bestMatchFromAppearancesWithNames:` takes an array of names and returns one of them or nil.
    unsafe {
        let appearance: *mut AnyObject = msg_send![app, effectiveAppearance];
        let Some(appearance) = appearance.as_ref() else { return false };
        let best: *mut NSString = msg_send![appearance, bestMatchFromAppearancesWithNames: &*names];
        best.as_ref().is_some_and(|name| name.to_string() == "NSAppearanceNameDarkAqua")
    }
}

/// Observes `NSApp.effectiveAppearance` (KVO on the application, not a window), once per
/// process, so a pair follows the Appearance with no window open.
fn watch(app: &NSApplication) {
    if WATCHING.replace(true) { return; }
    let Some(observer) = observer() else { return };
    // SAFETY: main thread; `NSApplication` is KVO-compliant for `effectiveAppearance`, and the
    // observer lives for the process, so it is never removed.
    unsafe {
        let _: () = msg_send![app, addObserver: observer, forKeyPath: ns_string!("effectiveAppearance"),
            options: 0usize, context: std::ptr::null_mut::<c_void>()];
    }
}

fn observer() -> Option<*mut AnyObject> {
    static OBSERVER: OnceLock<usize> = OnceLock::new();
    let made = *OBSERVER.get_or_init(|| {
        const NAME: &std::ffi::CStr = c"RuneAppIconAppearanceObserver";
        let class = AnyClass::get(NAME).or_else(|| {
            let mut builder = ClassBuilder::new(NAME, NSObject::class())?;
            // SAFETY: `changed` matches `observeValueForKeyPath:ofObject:change:context:` (three
            // objects and a pointer, void).
            unsafe {
                builder.add_method(sel!(observeValueForKeyPath:ofObject:change:context:), changed as extern "C" fn(_, _, _, _, _, _));
            }
            Some(builder.register())
        });
        let Some(class) = class else { return 0 };
        // SAFETY: `new` on an NSObject subclass; the +1 reference is kept for the process.
        let made: *mut AnyObject = unsafe { msg_send![class, new] };
        made as usize
    });
    (made != 0).then_some(made as *mut AnyObject)
}

/// The app's appearance changed. Reads it again rather than the change dictionary, whose values
/// can be `NSNull` while AppKit rebuilds.
extern "C" fn changed(_: &AnyObject, _: Sel, _key: *mut AnyObject, _object: *mut AnyObject, _change: *mut AnyObject, _context: *mut c_void) {
    // A panic must not unwind into AppKit.
    drop(std::panic::catch_unwind(|| {
        if MainThreadMarker::new().is_some() { apply() } else { crate::platform::main_queue::on_main(apply) }
    }));
}

static LAUNCH_OBSERVER: OnceLock<usize> = OnceLock::new();

fn launch_observer() -> Option<*mut AnyObject> {
    let made = *LAUNCH_OBSERVER.get_or_init(|| {
        const NAME: &std::ffi::CStr = c"RuneAppIconLaunchObserver";
        let class = AnyClass::get(NAME).or_else(|| {
            let mut builder = ClassBuilder::new(NAME, NSObject::class())?;
            // SAFETY: `did_finish_launching` matches `didFinishLaunching:` (one object, void).
            unsafe {
                builder.add_method(sel!(didFinishLaunching:), did_finish_launching as extern "C" fn(_, _, _));
            }
            Some(builder.register())
        });
        let Some(class) = class else { return 0 };
        // SAFETY: `new` on an NSObject subclass; the +1 reference is kept for the process.
        let made: *mut AnyObject = unsafe { msg_send![class, new] };
        made as usize
    });
    (made != 0).then_some(made as *mut AnyObject)
}

fn remove_launch_observer() {
    let Some(&made) = LAUNCH_OBSERVER.get() else { return };
    if made == 0 { return; }
    let observer = made as *mut AnyObject;
    autoreleasepool(|_| {
        let Some(center_cls) = AnyClass::get(c"NSNotificationCenter") else { return };
        // SAFETY: Foundation call on the main thread; `observer` is the process-lifetime singleton.
        unsafe {
            let center: *mut AnyObject = msg_send![center_cls, defaultCenter];
            if let Some(center) = center.as_ref() {
                let name = ns_string!("NSApplicationDidFinishLaunchingNotification");
                let _: () = msg_send![center, removeObserver: observer, name: name, object: std::ptr::null_mut::<AnyObject>()];
            }
        }
    });
}

/// Waits for `NSApplicationDidFinishLaunchingNotification` before applying a pre-`run` icon so
/// `setApplicationIconImage` runs after AppKit finishes launching (and after winit's
/// `applicationDidFinishLaunching:` sets `Regular` activation policy for bare executables).
pub(super) fn observe_launch() {
    if LAUNCHED.load(Ordering::Acquire) {
        crate::platform::main_queue::on_main(apply);
        return;
    }
    if MainThreadMarker::new().is_none() { return; }
    let Some(observer) = launch_observer() else { return };
    autoreleasepool(|_| {
        let Some(center_cls) = AnyClass::get(c"NSNotificationCenter") else { return };
        // SAFETY: Foundation calls on the main thread; remove any prior registration on this
        // singleton before adding it so repeated calls never double-register.
        unsafe {
            let center: *mut AnyObject = msg_send![center_cls, defaultCenter];
            if let Some(center) = center.as_ref() {
                let name = ns_string!("NSApplicationDidFinishLaunchingNotification");
                let _: () = msg_send![center, removeObserver: observer, name: name, object: std::ptr::null_mut::<AnyObject>()];
                let _: () = msg_send![center, addObserver: observer, selector: sel!(didFinishLaunching:), name: name, object: std::ptr::null_mut::<AnyObject>()];
            }
        }
    });
}

/// Marks launch complete, unregisters the one-shot launch observer, and queues `apply` on the
/// main queue if an icon is waiting so `setApplicationIconImage` runs once
/// `-[NSApplication finishLaunching]` returns.
pub(super) fn finish_launch() {
    if LAUNCHED.swap(true, Ordering::SeqCst) {
        return;
    }
    remove_launch_observer();
    if CURRENT.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
        crate::platform::main_queue::on_main(apply);
    }
}

extern "C" fn did_finish_launching(_: &AnyObject, _: Sel, _notification: *mut AnyObject) {
    // A panic must not unwind into AppKit.
    drop(std::panic::catch_unwind(finish_launch));
}
