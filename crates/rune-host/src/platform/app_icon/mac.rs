//! macOS: shows the chosen icon in the Dock and swaps a light/dark pair when the app's
//! `effectiveAppearance` changes, with or without a window open.

#![allow(unsafe_code)]

use super::{CURRENT, LAUNCHED, decode_image};
use rune_objc::app_kit::NSApplication;
use rune_objc::foundation::{NSArray, NSNotificationCenter, NSThread};
use rune_objc::{
    AnyObject, ClassBuilder, Imp, NSString, Sel, autoreleasepool, class, lookup_class, msg_send,
    sel,
};
use std::{cell::Cell, ffi::c_void, mem, sync::{OnceLock, atomic::Ordering}};

/// What the Dock shows, so a repeated call or an Appearance change that doesn't change the
/// side sets nothing: which request it came from, and for a pair whether it's the dark side.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Shown { asked: u64, dark: Option<bool> }

thread_local! {
    static SHOWN: Cell<Option<Shown>> = const { Cell::new(None) };
    static WATCHING: Cell<bool> = const { Cell::new(false) };
}

/// Shows the icon the app asked for as the app's Appearance draws it. Main thread.
#[doc(hidden)] pub fn apply() {
    if !NSThread::is_main_thread() { return; }
    // SAFETY: verified main thread above.
    let app = unsafe { NSApplication::shared_application() };
    autoreleasepool(|| {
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
            Some(bytes) => match decode_image(&bytes) { Some(image) => Some(image), None => return },
        };
        SHOWN.set(Some(shown));
        app.set_application_icon_image(image.as_deref());
    });
}

/// Whether the app's effective appearance is dark: the app's own `appearance` when it forces
/// Light or Dark, else the system's.
fn is_dark(app: &NSApplication) -> bool {
    let aqua = NSString::from_str("NSAppearanceNameAqua");
    let dark = NSString::from_str("NSAppearanceNameDarkAqua");
    // SAFETY: `aqua` and `dark` are live non-null `NSString` pointers.
    let names = unsafe { NSArray::from_ptrs(&[aqua.as_objc_ptr(), dark.as_objc_ptr()]) };
    // SAFETY: main thread; `effectiveAppearance` returns an `NSAppearance`, and
    // `bestMatchFromAppearancesWithNames:` takes an array of names and returns one of them or nil.
    unsafe {
        let appearance: *mut AnyObject = msg_send![app, effectiveAppearance];
        if appearance.is_null() { return false; }
        let best: *const AnyObject =
            msg_send![appearance, bestMatchFromAppearancesWithNames: names.as_ptr()];
        !best.is_null() && NSString::read_ptr(best) == "NSAppearanceNameDarkAqua"
    }
}

/// Observes `NSApp.effectiveAppearance` (KVO on the application, not a window), once per
/// process, so a pair follows the Appearance with no window open.
fn watch(app: &NSApplication) {
    if WATCHING.replace(true) { return; }
    let Some(observer) = observer() else { return };
    let key_path = NSString::from_str("effectiveAppearance");
    // SAFETY: main thread; `NSApplication` is KVO-compliant for `effectiveAppearance`, and the
    // observer lives for the process, so it is never removed.
    unsafe {
        let (): () = msg_send![app, addObserver: observer, forKeyPath: key_path.as_objc_ptr(),
            options: 0usize, context: std::ptr::null_mut::<c_void>()];
    }
}

fn observer() -> Option<*mut AnyObject> {
    static OBSERVER: OnceLock<usize> = OnceLock::new();
    let made = *OBSERVER.get_or_init(|| {
        const NAME: &std::ffi::CStr = c"RuneAppIconAppearanceObserver";
        let class = lookup_class(NAME).or_else(|| {
            let mut builder = ClassBuilder::new(class!(NSObject), NAME)?;
            // SAFETY: `changed` matches `observeValueForKeyPath:ofObject:change:context:` (three
            // objects and a pointer, void).
            let imp = unsafe {
                mem::transmute::<
                    unsafe extern "C-unwind" fn(
                        *mut AnyObject,
                        Sel,
                        *mut AnyObject,
                        *mut AnyObject,
                        *mut AnyObject,
                        *mut c_void,
                    ),
                    Imp,
                >(changed)
            };
            // SAFETY: `v@:@@@^v` matches the registered function pointer and KVO selector ABI.
            unsafe {
                builder.add_method(
                    sel!(observeValueForKeyPath:ofObject:change:context:),
                    imp,
                    c"v@:@@@^v",
                );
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
unsafe extern "C-unwind" fn changed(_: *mut AnyObject, _: Sel, _key: *mut AnyObject, _object: *mut AnyObject, _change: *mut AnyObject, _context: *mut c_void) {
    // A panic must not unwind into AppKit.
    drop(std::panic::catch_unwind(|| {
        if NSThread::is_main_thread() { apply() } else { crate::platform::main_queue::on_main(apply) }
    }));
}

static LAUNCH_OBSERVER: OnceLock<usize> = OnceLock::new();

fn launch_observer() -> Option<*mut AnyObject> {
    let made = *LAUNCH_OBSERVER.get_or_init(|| {
        const NAME: &std::ffi::CStr = c"RuneAppIconLaunchObserver";
        let class = lookup_class(NAME).or_else(|| {
            let mut builder = ClassBuilder::new(class!(NSObject), NAME)?;
            // SAFETY: `did_finish_launching` matches `didFinishLaunching:` (one object, void).
            let imp = unsafe {
                mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject),
                    Imp,
                >(did_finish_launching)
            };
            // SAFETY: `v@:@` matches the registered function pointer and notification selector ABI.
            unsafe {
                builder.add_method(sel!(didFinishLaunching:), imp, c"v@:@");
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
    autoreleasepool(|| {
        if lookup_class(c"NSNotificationCenter").is_none() { return; }
        let center = NSNotificationCenter::default_center();
        let name = NSString::from_str("NSApplicationDidFinishLaunchingNotification");
        // SAFETY: `observer` is the live non-null process-lifetime singleton.
        let obs = unsafe { &*observer };
        center.remove_observer_name_object(obs, Some(&name), None);
    });
}

/// Waits for `NSApplicationDidFinishLaunchingNotification` before applying a pre-`run` icon so
/// `setApplicationIconImage` runs after AppKit finishes launching (and after winit's
/// `applicationDidFinishLaunching:` sets `Regular` activation policy for bare executables).
#[doc(hidden)] pub fn observe_launch() {
    if LAUNCHED.load(Ordering::Acquire) {
        crate::platform::main_queue::on_main(apply);
        return;
    }
    if !NSThread::is_main_thread() { return; }
    let Some(observer) = launch_observer() else { return };
    autoreleasepool(|| {
        if lookup_class(c"NSNotificationCenter").is_none() { return; }
        let center = NSNotificationCenter::default_center();
        let name = NSString::from_str("NSApplicationDidFinishLaunchingNotification");
        // SAFETY: `observer` is the live non-null process-lifetime singleton implementing
        // `didFinishLaunching:`; remove any prior registration before adding it so repeated
        // calls never double-register.
        let obs = unsafe { &*observer };
        center.remove_observer_name_object(obs, Some(&name), None);
        // SAFETY: `obs` implements `didFinishLaunching:` with `void (NSNotification *)` ABI.
        unsafe { center.add_observer_selector(obs, sel!(didFinishLaunching:), Some(&name), None) };
    });
}

/// Marks launch complete, unregisters the one-shot launch observer, and queues `apply` on the
/// main queue if an icon is waiting so `setApplicationIconImage` runs once
/// `-[NSApplication finishLaunching]` returns.
#[doc(hidden)] pub fn finish_launch() {
    if LAUNCHED.swap(true, Ordering::SeqCst) {
        return;
    }
    remove_launch_observer();
    if CURRENT.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
        crate::platform::main_queue::on_main(apply);
    }
}

unsafe extern "C-unwind" fn did_finish_launching(_: *mut AnyObject, _: Sel, _notification: *mut AnyObject) {
    // A panic must not unwind into AppKit.
    drop(std::panic::catch_unwind(finish_launch));
}
