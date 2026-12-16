//! macOS appearance helpers: per-app/per-window `NSAppearance`, system dark-mode cache, and
//! `AppleInterfaceThemeChangedNotification` observer.
//!
//! `RuneWindowDelegate` handles `NSNull` in `effectiveAppearance` KVO dictionaries natively, so
//! no Objective-C method swizzle is needed.

#![allow(unsafe_code)]

use crate::window::{MacSystemDarkCache, resolve_macos_system_dark};
use rune_objc::app_kit::{NSAppearance, NSApplication};
use rune_objc::foundation::{
    NSArray, NSNotification, NSNotificationCenter, NSOperationQueue, NSThread, NSUserDefaults,
};
use rune_objc::{
    AnyObject, BOOL, Class, Imp, NSString, RcBlock, Retained, Sel, autoreleasepool, class,
    from_objc_bool, lookup_class, msg_send, register_once, sel,
};
use std::{
    cell::Cell,
    ffi::c_void,
    ptr::NonNull,
    sync::{Arc, Mutex, OnceLock, Weak},
};

/// Returns the existing `NSApplication` singleton on the main thread, or `None` if AppKit's
/// global `NSApp` has not been initialized yet.
// TODO(rune-objc): Return `Option<rune_objc::Retained<NSApplication>>` and drop `MainThreadMarker`
// once `quit/mac.rs`, `quit/tests.rs`, `taskbar/macos.rs`, and `rune-window` migrate.
pub(crate) fn existing_shared_app(
    mtm: objc2::MainThreadMarker,
) -> Option<objc2::rc::Retained<objc2_app_kit::NSApplication>> {
    if !winit::platform::macos::has_shared_application(mtm) {
        return None;
    }
    Some(objc2_app_kit::NSApplication::sharedApplication(mtm))
}

// TODO(rune-objc): Replace with `NSThread::is_main_thread()` + `has_shared_application()` once
// `rune-window` migrates.
fn rune_existing_shared_app() -> Option<Retained<NSApplication>> {
    let mtm = objc2::MainThreadMarker::new()?;
    let raw = objc2::rc::Retained::into_raw(existing_shared_app(mtm)?);
    // SAFETY: Transfers the `+1` retain count between align-1 opaque `NSApplication` wrappers.
    unsafe { Retained::from_retained(raw.cast()) }
}

/// Applies `scheme` to `NSApplication.sharedApplication.appearance` on the main thread:
/// `nil` for `System`, `NSAppearanceNameAqua` for `Light`, and `NSAppearanceNameDarkAqua`
/// for `Dark`. Native menus, open/save panels, traffic lights, system materials, and
/// windows without a per-window override follow it.
pub(crate) fn set_app_appearance(scheme: crate::ColorScheme) {
    let Some(app) = rune_existing_shared_app() else {
        return;
    };
    // Snapshot the live OS appearance before an app-wide override masks `NSApp.effectiveAppearance`,
    // so under Appearance -> Auto `Cx::system_dark()` preserves the true OS state instead of
    // falling back to a stale `AppleInterfaceStyle` entry.
    if scheme != crate::ColorScheme::System
        && let Some(dark) = live_app_effective_dark(&app)
        && SYSTEM_DARK.refresh(dark).1
    {
        redraw_theme_windows();
    }
    set_object_appearance(app.as_any_object(), scheme);
}

/// Applies `scheme` to an `NSWindow` (or `NSPanel`) on the main thread.
// TODO(rune-objc): Take `&rune_objc::app_kit::NSWindow` once `platform/macos.rs` migrates.
pub(crate) fn set_window_appearance(
    window: &objc2_app_kit::NSWindow,
    scheme: crate::ColorScheme,
) {
    if !NSThread::is_main_thread() {
        return;
    }
    // SAFETY: `objc2_app_kit::NSWindow` and `AnyObject` are both align-1 opaque wrappers.
    let target = unsafe { &*std::ptr::from_ref(window).cast::<AnyObject>() };
    set_object_appearance(target, scheme);
}

fn set_object_appearance(target: &AnyObject, scheme: crate::ColorScheme) {
    // SAFETY: `target` is a live ObjC instance; `respondsToSelector:` returns `BOOL`.
    let responds: BOOL = unsafe { msg_send![target, respondsToSelector: sel!(setAppearance:)] };
    if !from_objc_bool(responds) {
        return;
    }
    autoreleasepool(|| {
        let appearance = resolve_appearance(scheme);
        let ptr = appearance.as_ref().map_or(std::ptr::null(), |a| a.as_ptr());
        // SAFETY: `target` answered `respondsToSelector:@selector(setAppearance:)`; `ptr` is null
        // or a live `NSAppearance *`.
        unsafe {
            let _: () = msg_send![target, setAppearance: ptr];
        }
    });
}

fn resolve_appearance(scheme: crate::ColorScheme) -> Option<Retained<NSAppearance>> {
    resolve_appearance_named(scheme.macos_appearance_name())
}

fn resolve_appearance_named(name: Option<&str>) -> Option<Retained<NSAppearance>> {
    let name = match name? {
        "NSAppearanceNameAqua" => "NSAppearanceNameAqua",
        "NSAppearanceNameDarkAqua" => "NSAppearanceNameDarkAqua",
        _ => return None,
    };
    lookup_class(c"NSAppearance")?;
    let ns_name = NSString::from_str(name);
    NSAppearance::appearance_named(&ns_name)
}

static SYSTEM_DARK: MacSystemDarkCache = MacSystemDarkCache::new();
static THEME_WINDOWS: Mutex<Vec<Weak<winit::window::Window>>> = Mutex::new(Vec::new());

/// Resolves whether an AppKit `NSAppearance` matches dark mode (`NSAppearanceNameDarkAqua`) or
/// light mode (`NSAppearanceNameAqua`) via `bestMatchFromAppearancesWithNames:`.
fn appearance_is_dark(appearance: &NSAppearance) -> Option<bool> {
    autoreleasepool(|| {
        let aqua = NSString::from_str("NSAppearanceNameAqua");
        let dark = NSString::from_str("NSAppearanceNameDarkAqua");
        // SAFETY: Both `aqua` and `dark` are valid non-null toll-free bridged `NSString *`.
        let names = unsafe { NSArray::from_ptrs(&[aqua.as_objc_ptr(), dark.as_objc_ptr()]) };
        // SAFETY: `names` contains only `NSString` appearance identifiers.
        let best = unsafe { appearance.best_match_from_appearances(&names) }?;
        if best.is_equal_to_string(&dark) {
            Some(true)
        } else if best.is_equal_to_string(&aqua) {
            Some(false)
        } else {
            None
        }
    })
}

/// Returns whether `NSApplication.effectiveAppearance` is dark when no app-wide
/// `NSApplication.appearance` override is active (`NSApp.appearance == nil`).
///
/// Per-window `NSWindow.appearance` overrides do not affect `NSApp.effectiveAppearance`, so this
/// reflects the live OS appearance even under System Settings -> Appearance -> Auto where
/// `NSUserDefaults`'s `AppleInterfaceStyle` can stay stale.
fn live_app_effective_dark(app: &NSApplication) -> Option<bool> {
    autoreleasepool(|| {
        if !app.responds_to_selector(sel!(effectiveAppearance)) || app.appearance().is_some() {
            return None;
        }
        appearance_is_dark(&app.effective_appearance())
    })
}

fn live_app_effective_dark_on_main() -> Option<bool> {
    let app = rune_existing_shared_app()?;
    live_app_effective_dark(&app)
}

/// Reads the macOS OS dark-mode preference from `live_app_dark` (when `NSApp.appearance == nil`)
/// and `defaults` (`AppleInterfaceStyle` / `AppleInterfaceStyleSwitchesAutomatically`), preserving
/// `cached_dark` when Auto mode is active and an app-wide override masks `NSApp.effectiveAppearance`.
fn read_system_dark_with(
    defaults: &NSUserDefaults,
    live_app_dark: Option<bool>,
    cached_dark: Option<bool>,
) -> bool {
    if let Some(dark) = live_app_dark {
        return dark;
    }
    autoreleasepool(|| {
        let switches_key = NSString::from_str("AppleInterfaceStyleSwitchesAutomatically");
        let style_key = NSString::from_str("AppleInterfaceStyle");
        let switches_automatically = defaults.bool_for_key(&switches_key);
        let style = defaults.string_for_key(&style_key);
        resolve_macos_system_dark(
            None,
            style.map(|s| s.to_string_utf8()).as_deref(),
            switches_automatically,
            cached_dark,
        )
    })
}

fn sample_system_dark() -> bool {
    if let Some(dark) = live_app_effective_dark_on_main() {
        return dark;
    }
    read_system_dark_with(
        &NSUserDefaults::standard_user_defaults(),
        None,
        SYSTEM_DARK.get(),
    )
}

/// Returns the cached macOS OS dark-mode preference, sampling live `NSApp.effectiveAppearance`
/// (with `NSUserDefaults` fallback) on first read.
/// Under Appearance -> Auto with an app-wide `ColorScheme` override, holds the last cached OS dark state until the override is removed.
pub(crate) fn system_dark() -> bool {
    SYSTEM_DARK.get_or_init(sample_system_dark)
}

/// Re-samples the macOS OS dark-mode preference from live `NSApp.effectiveAppearance` (when no
/// app-wide `NSApplication.appearance` override is active) or `NSUserDefaults`, updates the
/// cache, and returns the current OS dark-mode preference.
pub(crate) fn reread_system_dark() -> bool {
    let dark = sample_system_dark();
    SYSTEM_DARK.refresh(dark).0
}

fn redraw_theme_windows() {
    let live: Vec<_> = {
        let mut windows = THEME_WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
        windows.retain(|w| w.strong_count() > 0);
        windows.iter().filter_map(Weak::upgrade).collect()
    };
    for window in live {
        window.request_redraw();
    }
}

fn refresh_system_dark_and_redraw() {
    let dark = sample_system_dark();
    if SYSTEM_DARK.refresh(dark).1 {
        redraw_theme_windows();
    }
}

struct ThemeObserver {
    center: Retained<NSNotificationCenter>,
    token: Retained<AnyObject>,
}

impl ThemeObserver {
    fn register(
        center: Retained<NSNotificationCenter>,
        queue: Option<&NSOperationQueue>,
        handler: impl Fn() + 'static,
    ) -> Self {
        let handler: Box<dyn Fn()> = Box::new(handler);
        let block = RcBlock::new(move |_: NonNull<NSNotification>| {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(&handler)).is_err() {
                eprintln!("rune: macOS appearance notification callback panicked");
            }
        });
        let name = NSString::from_str("AppleInterfaceThemeChangedNotification");
        let token = autoreleasepool(|| {
            // SAFETY: `center` is a live `NSNotificationCenter` (or `NSDistributedNotificationCenter`),
            // `queue` is `None` or a live `NSOperationQueue`, and `block` boxes the generic handler
            // (align <= 16) and catches panics before unwinding. The returned token is removed in `Drop`.
            unsafe { center.add_observer_for_name(Some(&name), None, queue, &block) }
        });
        Self { center, token }
    }
}

impl Drop for ThemeObserver {
    fn drop(&mut self) {
        self.center.remove_observer(&self.token);
    }
}

fn app_appearance_observer() -> Option<*mut AnyObject> {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    static OBSERVER: OnceLock<usize> = OnceLock::new();
    let made = *OBSERVER.get_or_init(|| {
        let class = register_once(
            &CLASS,
            class!(NSObject),
            c"RuneSystemAppearanceObserver",
            |builder| {
                // SAFETY: `on_app_effective_appearance_changed` has `C-unwind` ABI matching `v@:@@@^v`.
                let imp: Imp = unsafe {
                    std::mem::transmute::<
                        unsafe extern "C-unwind" fn(
                            *mut AnyObject,
                            Sel,
                            *mut AnyObject,
                            *mut AnyObject,
                            *mut AnyObject,
                            *mut c_void,
                        ),
                        Imp,
                    >(on_app_effective_appearance_changed)
                };
                // SAFETY: `imp` matches `observeValueForKeyPath:ofObject:change:context:` (`v@:@@@^v`).
                unsafe {
                    builder.add_method(
                        sel!(observeValueForKeyPath:ofObject:change:context:),
                        imp,
                        c"v@:@@@^v",
                    );
                }
            },
        );
        // SAFETY: `+new` on an `NSObject` subclass returns a retained instance kept for the process.
        let made: *mut AnyObject = unsafe { msg_send![class, new] };
        made as usize
    });
    (made != 0).then_some(made as *mut AnyObject)
}

static EFFECTIVE_APPEARANCE_KVO_CTX: u8 = 0;

fn effective_appearance_kvo_context() -> *mut c_void {
    (&raw const EFFECTIVE_APPEARANCE_KVO_CTX).cast_mut().cast()
}

unsafe extern "C-unwind" fn on_app_effective_appearance_changed(
    _: *mut AnyObject,
    _: Sel,
    _key: *mut AnyObject,
    _object: *mut AnyObject,
    _change: *mut AnyObject,
    context: *mut c_void,
) {
    if context != effective_appearance_kvo_context() {
        return;
    }
    if std::panic::catch_unwind(|| {
        if NSThread::is_main_thread() {
            refresh_system_dark_and_redraw();
        } else {
            crate::platform::main_queue::on_main(refresh_system_dark_and_redraw);
        }
    })
    .is_err()
    {
        eprintln!("rune: macOS effectiveAppearance KVO callback panicked");
    }
}

fn watch_app_effective_appearance() {
    thread_local! {
        static WATCHING_APP_APPEARANCE: Cell<bool> = const { Cell::new(false) };
    }
    if WATCHING_APP_APPEARANCE.get() {
        return;
    }
    let Some(app) = rune_existing_shared_app() else {
        return;
    };
    if !app.responds_to_selector(sel!(effectiveAppearance)) {
        WATCHING_APP_APPEARANCE.set(true);
        return;
    }
    let Some(observer) = app_appearance_observer() else {
        return;
    };
    WATCHING_APP_APPEARANCE.set(true);
    let context = effective_appearance_kvo_context();
    let key = NSString::from_str("effectiveAppearance");
    // SAFETY: main thread; `NSApplication` is KVO-compliant for `effectiveAppearance`, `context`
    // is a unique process-lifetime static address, and `observer` is a process-lifetime singleton
    // (`OnceLock`) so it is never removed or freed.
    unsafe {
        let _: () = msg_send![
            &*app,
            addObserver: observer,
            forKeyPath: key.as_objc_ptr(),
            options: 0usize,
            context: context
        ];
    }
}

/// Observes both `NSApplication.effectiveAppearance` (KVO, catching Appearance -> Auto flips even
/// when `AppleInterfaceStyle` stays stale) and `AppleInterfaceThemeChangedNotification` via
/// `NSDistributedNotificationCenter.defaultCenter` once per process on the main thread.
fn watch_system_dark() {
    thread_local! {
        static WATCHING: Cell<bool> = const { Cell::new(false) };
    }
    if !NSThread::is_main_thread() {
        return;
    }
    watch_app_effective_appearance();
    if WATCHING.replace(true) {
        return;
    }
    let distributed_center = autoreleasepool(|| {
        lookup_class(c"NSDistributedNotificationCenter").and_then(|cls| {
            // SAFETY: main thread checked above; `defaultCenter` is a Foundation singleton
            // subclass of `NSNotificationCenter`.
            let raw: *mut NSNotificationCenter = unsafe { msg_send![cls, defaultCenter] };
            // SAFETY: Retains the singleton pointer before the autorelease pool drains.
            unsafe { Retained::retain_raw(raw) }
        })
    });
    if let Some(center) = distributed_center {
        let main_queue = autoreleasepool(|| {
            lookup_class(c"NSOperationQueue").map(|_| NSOperationQueue::main_queue())
        });
        let observer =
            ThemeObserver::register(center, main_queue.as_deref(), refresh_system_dark_and_redraw);
        std::mem::forget(observer);
    }
    // Sample after installing observers so an OS theme flip racing startup is never missed.
    refresh_system_dark_and_redraw();
}

/// Registers `window` to redraw whenever macOS changes its OS appearance (via
/// `NSApp.effectiveAppearance` KVO or `AppleInterfaceThemeChangedNotification`).
pub(crate) fn follow_system_dark(window: &Arc<winit::window::Window>) {
    let weak = Arc::downgrade(window);
    {
        let mut windows = THEME_WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
        windows.retain(|w| w.strong_count() > 0);
        if !windows.iter().any(|w| w.ptr_eq(&weak)) {
            windows.push(weak);
        }
    }
    watch_system_dark();
}

#[cfg(test)]
#[path = "appearance_tests.rs"]
mod tests;
